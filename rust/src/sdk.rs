//! Versioned JSON boundary shared by the in-process native and WebAssembly bindings.
use crate::{error, execute, plan, provision};
use anyhow::{bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
fn default_true() -> bool {
    true
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SegmentRef {
    manifest: Value,
    offset: usize,
    length: usize,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    op: String,
    port: String,
    manifest: Option<Value>,
    target: Option<String>,
    #[serde(default)]
    readback: bool,
    write_block_bytes: Option<usize>,
    values: Option<Value>,
    nonce: Option<String>,
    #[serde(default)]
    verify_reboot: bool,
    /// 写完是否 hard_reset；多段同会话中间段/USB-JTAG 可由调用方关。
    #[serde(default = "default_true")]
    after_reset: bool,
    /// 成功复位后保留串口给调用方写参（仅 Watcher + 浏览器生效；默认 false，其它调用方行为不变）。
    #[serde(default)]
    keep_port_open: bool,
    /// `flashSegments`：拼接镜像内各段的 offset/length + manifest。
    #[serde(default)]
    segments: Vec<SegmentRef>,
}
pub fn dispatch(request: &[u8], image: &[u8]) -> Result<Value> {
    error::scope(|| dispatch_inner(request, image))
}
fn dispatch_inner(request: &[u8], image: &[u8]) -> Result<Value> {
    let q: Request =
        serde_json::from_slice(request).with_context(|| error::INVALID_REQUEST.failure())?;
    ensure!(
        !q.port.is_empty() && !q.port.contains("://"),
        error::INVALID_REQUEST.failure()
    );
    if q.op.starts_with("arduino-") {
        return crate::arduino::run(&q.op, q.target.as_deref().unwrap_or(""), &q.port, image);
    }
    let (chip_name, mut result) = if q.op == "probe" {
        let chip_name = plan::chip_name(q.target.as_deref().unwrap_or(""))?;
        crate::diagnostics::stage("connect", "Identify device");
        let (capacity, (vid, pid), retries) =
            execute::probe_details(&q.port, q.target.as_deref().unwrap_or(""))?;
        (
            chip_name.clone(),
            json!({"status":"identified","chip":chip_name,"capacityBytes":capacity,"connectionRetries":retries,"usb":{"usbVendorId":vid,"usbProductId":pid}}),
        )
    } else if q.op == "flashSegments" {
        ensure!(!q.segments.is_empty(), error::INVALID_REQUEST.failure());
        let mut items = Vec::with_capacity(q.segments.len());
        for seg in &q.segments {
            ensure!(
                seg.length > 0
                    && seg
                        .offset
                        .checked_add(seg.length)
                        .is_some_and(|end| end <= image.len()),
                error::INVALID_REQUEST.failure()
            );
            let mut p = plan::parse(&serde_json::to_vec(&seg.manifest)?)?;
            if let Some(n) = q.write_block_bytes {
                p = p.with_native_write_block(n)?;
            }
            let data = &image[seg.offset..seg.offset + seg.length];
            ensure!(data.len() == p.size_bytes, error::INVALID_REQUEST.failure());
            items.push((p, data));
        }
        let chip_name = plan::chip_name(items[0].0.target())?;
        let outcomes =
            execute::run_bytes_segments(&items, &q.port, q.after_reset, q.keep_port_open, 4)?;
        let mut results = Vec::with_capacity(outcomes.len());
        let mut elapsed_ms = 0.;
        for ((plan, _), outcome) in items.iter().zip(outcomes.into_iter()) {
            let result = serde_json::to_value(&outcome)?;
            if let Some(ms) = result.get("elapsedMs").and_then(|v| v.as_f64()) {
                elapsed_ms = ms;
            }
            let mut receipt = serde_json::to_value(plan)?;
            receipt
                .as_object_mut()
                .unwrap()
                .extend(result.as_object().unwrap().clone());
            receipt["retries"] = result["writeRetries"].clone();
            results.push(receipt);
        }
        (
            chip_name,
            json!({
                "status": "verified",
                "results": results,
                "elapsedMs": elapsed_ms,
                "segmentCount": items.len(),
            }),
        )
    } else {
        let mut p = plan::parse(&serde_json::to_vec(&q.manifest)?)?;
        let chip_name = plan::chip_name(p.target())?;
        if let Some(n) = q.write_block_bytes {
            p = p.with_native_write_block(n)?;
        }
        let body = match q.op.as_str() {
            "config" => provision::configure(
                &p,
                &q.port,
                &q.values.unwrap_or_default(),
                q.nonce.as_deref().unwrap_or(""),
                q.verify_reboot,
            )?,
            "flash" | "verify" => {
                let mode = if q.op == "flash" {
                    execute::Operation::Flash
                } else {
                    execute::Operation::Verify
                };
                let result = serde_json::to_value(execute::run_bytes_with(
                    &p,
                    image,
                    &q.port,
                    mode,
                    q.readback,
                    4,
                    q.after_reset,
                    q.keep_port_open,
                )?)?;
                let mut receipt = serde_json::to_value(&p)?;
                receipt
                    .as_object_mut()
                    .unwrap()
                    .extend(result.as_object().unwrap().clone());
                receipt["retries"] = result["writeRetries"].clone();
                receipt
            }
            _ => bail!(error::INVALID_REQUEST.failure()),
        };
        (chip_name, body)
    };
    let engine = if cfg!(target_arch = "wasm32") {
        "wasm"
    } else {
        "native"
    };
    result["backend"] = json!(format!(
        "rust-{engine}-{}",
        chip_name.to_ascii_lowercase().replace('-', "")
    ));
    result["chip"] = json!(chip_name);
    Ok(result)
}
