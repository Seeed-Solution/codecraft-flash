//! Identity-bound application configuration, shared by both SDK bindings.
use crate::error;
use crate::{
    host,
    plan::{profile, Plan, Provision},
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::{
    io::{ErrorKind, Read, Write},
    time::{Duration, Instant},
};

fn values(plan: &Plan, input: &Value) -> Result<Map<String, Value>> {
    let submitted = input
        .as_object()
        .context("configuration must be an object")?;
    ensure!(
        submitted
            .keys()
            .all(|k| plan.fields.iter().any(|f| f.key == *k)),
        "unknown configuration key"
    );
    let mut typed = Map::new();
    for f in &plan.fields {
        let required = f.required.unwrap_or(false);
        let Some(v) = submitted.get(&f.key).or(f.default.as_ref()) else {
            ensure!(!required, "missing required field {}", f.key);
            continue;
        };
        ensure!(
            match f.kind.as_str() {
                "string" => v.as_str().is_some_and(|s| !required || !s.is_empty()),
                "integer" => v
                    .as_i64()
                    .is_some_and(|n| n.unsigned_abs() <= 9_007_199_254_740_991),
                _ => false,
            },
            "invalid field {}",
            f.key
        );
        typed.insert(f.key.clone(), v.clone());
    }
    Ok(typed)
}
/// Watcher 开口后把 DTR/RTS 放回空闲电平。
///
/// 浏览器 open() 可能默认拉高 DTR/RTS；Watcher 上 DTR=IO0、RTS=EN，拉着会让应用停在复位或下载态。
/// 这只是回到空闲电平，不是复位脉冲（写参阶段不额外做硬复位）。尽力而为：个别平台不支持改信号线时
/// 只记日志继续写参，不能因为这一步让原本能成功的写参失败。
fn release_lines(port: &mut host::Port) {
    if let Err(e) = host::lines(port, false, false) {
        crate::diagnostics::retry(
            "connect",
            "config.lines_release_failed",
            None,
            format_args!("Watcher 释放 DTR/RTS 失败，继续写参：{e}"),
        );
    }
}

/// 单次请求、5 秒内等回复。用于 `config.set` 等不应重发的请求。
fn exchange<P: Read + Write + ?Sized>(
    port: &mut P,
    id: &str,
    op: &'static str,
    vals: Option<&Map<String, Value>>,
) -> Result<Value> {
    exchange_with(port, id, op, vals, Duration::from_secs(5), None)
}

/// Watcher 等应用控制台的总时长。实测：开口即复位，应用约 1.5s 后才响应；
/// 留到 20s 是给黑屏挂死后被 EN 拉起、Wi-Fi 初始化拖慢启动等慢路径留余量。
const WATCHER_INFO_WAIT: Duration = Duration::from_secs(20);
/// 重发间隔：重启过程中发出的请求会被 ROM / bootloader 吞掉，只能靠重发。
const WATCHER_INFO_RESEND: Duration = Duration::from_secs(1);

/// 发送 `config.info`。Watcher 每隔 1s 重发、最多等 20s；其它板子保持单次 5s 不变。
///
/// `config.info` 只读、同一 id 重发是幂等的：多出来的同 id 回复会在后续请求里因 id 不匹配被丢弃。
fn config_info<P: Read + Write + ?Sized>(port: &mut P, id: &str, watcher: bool) -> Result<Value> {
    if !watcher {
        return exchange(port, id, "config.info", None);
    }
    exchange_with(
        port,
        id,
        "config.info",
        None,
        WATCHER_INFO_WAIT,
        Some(WATCHER_INFO_RESEND),
    )
}

/// 发送一条 serial-json-v2 请求并等待同 id 的回复。
///
/// 参数：`total` 为总等待时长；`resend` 为 Some 时每隔该间隔重发同一请求（只用于幂等请求）。
/// 返回：设备回复的 JSON；`ok` 不为 true 时报 REJECTED，超时报 TIMEOUT，缓冲超过 32KiB 报 PROTOCOL。
fn exchange_with<P: Read + Write + ?Sized>(
    port: &mut P,
    id: &str,
    op: &'static str,
    vals: Option<&Map<String, Value>>,
    total: Duration,
    resend: Option<Duration>,
) -> Result<Value> {
    crate::diagnostics::stage(op, op);
    let mut req = json!({"id":id,"op":op});
    if let Some(v) = vals {
        req["values"] = json!(v);
    }
    let mut raw = serde_json::to_vec(&req)?;
    ensure!(raw.len() <= 8192, error::CONFIG_INPUT.failure());
    raw.push(b'\n');
    port.write_all(&raw)?;
    let started = Instant::now();
    let end = started + total;
    let mut sent = 1usize;
    let mut next_send = resend.map(|gap| started + gap);
    let mut buf = Vec::new();
    let mut chunk = [0; 4096];
    while Instant::now() < end {
        crate::monitor::poll()?;
        if let (Some(at), Some(gap)) = (next_send, resend) {
            if Instant::now() >= at {
                // 启动日志若没以换行结尾，会和回复拼成一行解析失败；这次回复丢了也没关系，下一次重发会再拿到。
                port.write_all(&raw)?;
                sent += 1;
                // 从「现在」起算而不是 at+gap：调度被拖慢时按 at+gap 会连着补发好几次
                next_send = Some(Instant::now() + gap);
            }
        }
        let n = match port.read(&mut chunk) {
            Ok(n) => n,
            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::Interrupted) => continue,
            Err(e) => return Err(e.into()),
        };
        buf.extend_from_slice(&chunk[..n]);
        while let Some(newline) = buf.iter().position(|b| *b == b'\n') {
            let reply = serde_json::from_slice::<Value>(&buf[..newline]);
            buf.drain(..=newline);
            if let Ok(v) = reply {
                if v["id"] == id {
                    ensure!(v["ok"] == true, error::REJECTED.failure());
                    if sent > 1 {
                        crate::diagnostics::info(
                            op,
                            "config.reply_after_resend",
                            None,
                            format_args!(
                                "{op} 第 {sent} 次发送后收到回复，耗时 {}ms",
                                started.elapsed().as_millis()
                            ),
                        );
                    }
                    return Ok(v);
                }
            }
        }
        ensure!(buf.len() <= 32768, error::PROTOCOL.failure());
    }
    crate::diagnostics::retry(
        op,
        "config.no_reply",
        None,
        format_args!(
            "{op} 共发送 {sent} 次，{}ms 内未收到回复",
            total.as_millis()
        ),
    );
    bail!(error::TIMEOUT.failure())
}
fn identity(v: &Value, s: &Provision) -> Result<String> {
    ensure!(
        v["app_id"] == s.app_id
            && v["protocol"] == s.protocol
            && v["schema_version"] == s.schema_version,
        error::CONFIG_ID.failure()
    );
    Ok(v["boot_id"].as_str().unwrap_or("").to_owned())
}
pub(crate) fn configure(
    plan: &Plan,
    path: &str,
    input: &Value,
    nonce: &str,
    reboot: bool,
) -> Result<Value> {
    let s = plan
        .config
        .as_ref()
        .with_context(|| error::CONFIG_INPUT.failure())?;
    ensure!(
        (16..=64).contains(&nonce.len())
            && nonce.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'),
        error::CONFIG_INPUT.failure()
    );
    let typed = values(plan, input).with_context(|| error::CONFIG_INPUT.failure())?;
    let profile = profile(plan.target())?;
    crate::diagnostics::stage("connect", "Open the application serial port");
    let (mut port, usb) = host::open(path, &profile, s.baud_rate)?;
    let watcher = profile.transport == "watcher-bottom";
    if watcher {
        release_lines(&mut port);
    }
    let info = config_info(&mut port, &format!("{nonce}-1"), watcher)?;
    let first = identity(&info, s)?;
    if reboot {
        ensure!(!first.is_empty(), error::CONFIG_ID.failure());
    }
    let ack = exchange(&mut port, &format!("{nonce}-2"), "config.set", Some(&typed))?;
    ensure!(ack["saved"] == true, error::CONFIG_SAVE.failure());
    if !reboot {
        return Ok(json!({"status":"saved","fields":typed.len(),"rebootVerified":false}));
    }
    crate::diagnostics::stage("reset", "Restart the application to verify persistence");
    host::lines(&mut port, false, true)?;
    std::thread::sleep(Duration::from_millis(120));
    host::lines(&mut port, false, false)?;
    drop(port);
    std::thread::sleep(Duration::from_secs(1));
    let (mut port, next_usb) = host::open(path, &profile, s.baud_rate)?;
    ensure!(usb == next_usb, error::IDENTITY.failure());
    if watcher {
        release_lines(&mut port);
    }
    let next = identity(&config_info(&mut port, &format!("{nonce}-3"), watcher)?, s)?;
    ensure!(
        !next.is_empty() && first != next,
        error::CONFIG_REBOOT.failure()
    );
    let got = exchange(&mut port, &format!("{nonce}-4"), "config.get", None)?;
    ensure!(
        got["values"] == Value::Object(typed.clone()),
        error::CONFIG_VERIFY.failure()
    );
    Ok(json!({"status":"saved","fields":typed.len(),"rebootVerified":true}))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::FlashError;
    use std::collections::VecDeque;
    use std::io;

    /// 模拟应用控制台：前 `ignore` 条请求落在重启过程中被吞掉，之后才按 id 回复。
    struct BootingApp {
        ignore: usize,
        received: usize,
        line: Vec<u8>,
        out: VecDeque<u8>,
    }
    impl BootingApp {
        fn new(ignore: usize) -> Self {
            Self {
                ignore,
                received: 0,
                line: Vec::new(),
                out: VecDeque::new(),
            }
        }
    }
    impl Write for BootingApp {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            for &b in bytes {
                if b != b'\n' {
                    self.line.push(b);
                    continue;
                }
                let req: Value = serde_json::from_slice(&self.line).unwrap();
                self.line.clear();
                self.received += 1;
                // 重启中：串口上只有 ROM 日志，请求没人处理
                self.out
                    .extend(b"ESP-ROM:esp32s3-20210327\nI (24) boot: ESP-IDF\n");
                if self.received > self.ignore {
                    let reply = json!({"id":req["id"],"ok":true,"protocol":"serial-json-v2"});
                    self.out.extend(serde_json::to_vec(&reply).unwrap());
                    self.out.push_back(b'\n');
                }
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl Read for BootingApp {
        fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
            if self.out.is_empty() {
                // 模拟原生串口 150ms 读超时，缩短到 5ms 让测试跑得快
                std::thread::sleep(Duration::from_millis(5));
                return Err(io::ErrorKind::TimedOut.into());
            }
            let n = dst.len().min(self.out.len());
            for (d, b) in dst.iter_mut().zip(self.out.drain(..n)) {
                *d = b;
            }
            Ok(n)
        }
    }

    #[test]
    fn watcher_info_resends_until_app_finishes_booting() {
        let mut app = BootingApp::new(1);
        let v = config_info(&mut app, "n-1", true).unwrap();
        assert_eq!(v["id"], "n-1");
        assert_eq!(app.received, 2);
    }

    #[test]
    fn resend_stops_at_total_deadline_with_timeout() {
        let mut app = BootingApp::new(usize::MAX);
        let e = exchange_with(
            &mut app,
            "n-1",
            "config.info",
            None,
            Duration::from_millis(350),
            Some(Duration::from_millis(100)),
        )
        .unwrap_err();
        assert_eq!(FlashError::classify(&e).code, "transport.timeout");
        assert!((3..=5).contains(&app.received), "sent {}", app.received);
    }

    #[test]
    fn single_shot_request_is_never_resent() {
        let mut app = BootingApp::new(1);
        let e = exchange_with(
            &mut app,
            "n-2",
            "config.set",
            None,
            Duration::from_millis(300),
            None,
        )
        .unwrap_err();
        assert_eq!(FlashError::classify(&e).code, "transport.timeout");
        assert_eq!(app.received, 1);
    }

    #[test]
    fn stale_reply_with_other_id_is_ignored() {
        let mut app = BootingApp::new(0);
        // 上一条 config.info 重发产生的多余回复还留在缓冲里
        app.out.extend(b"{\"id\":\"n-1\",\"ok\":true}\n");
        let v = exchange_with(
            &mut app,
            "n-2",
            "config.set",
            None,
            Duration::from_secs(2),
            None,
        )
        .unwrap();
        assert_eq!(v["id"], "n-2");
    }
}
