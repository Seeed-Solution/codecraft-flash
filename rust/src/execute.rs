//! Identity-bound full programming, independent device digest and optional complete byte comparison.
use crate::error;
use crate::{
    chip::Chip,
    image::{self, Chunk},
    plan::{profile, Plan},
    wire::words,
};
use anyhow::{ensure, Context, Result};
use md5::{Digest, Md5};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    path::Path,
    thread::sleep,
    time::{Duration, Instant},
};

/// Factory programming or read-only verification.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Flash,
    Verify,
}
/// Completed timings in milliseconds. Elapsed includes host preparation.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    status: &'static str,
    operation: &'static str,
    sha256: String,
    baud: u32,
    capacity_bytes: usize,
    effective_block_bytes: usize,
    covered_bytes: usize,
    erased_only_bytes: usize,
    skipped_bytes: usize,
    preserved_bytes: usize,
    skipped_ranges: Vec<RegionDigest>,
    compare_ms: f64,
    programmed_bytes: usize,
    compressed_bytes: usize,
    readback_bytes: usize,
    write_retries: usize,
    connection_retries: usize,
    frame_retries: usize,
    range_replays: usize,
    readback_retries: usize,
    readback_bauds: Vec<u32>,
    readback_block_bytes: Vec<usize>,
    digests: Vec<RegionDigest>,
    prepare_ms: f64,
    connect_ms: f64,
    write_ms: f64,
    verify_ms: f64,
    readback_ms: f64,
    reset_ms: f64,
    elapsed_ms: f64,
}
#[derive(Serialize)]
struct RegionDigest {
    offset: usize,
    length: usize,
    md5: String,
}
fn device_md5(chip: &mut Chip, offset: usize, length: usize) -> Result<Vec<u8>> {
    let timeout = Duration::from_secs(5 + (length as u64 * 12).div_ceil(1048576));
    Ok(chip
        .wire
        .cmd(
            0x13,
            &words(&[offset as u32, length as u32, 0, 0]),
            0,
            timeout,
        )
        .map_err(|err| error::at(err, offset))?
        .1)
}

fn milliseconds(at: Instant) -> f64 {
    at.elapsed().as_secs_f64() * 1000.
}
pub(crate) fn write_chunk(
    chip: &mut Chip,
    c: &Chunk,
    budget: &mut usize,
    frame_retries: &mut usize,
) -> Result<()> {
    let block = chip.block;
    let s = &mut chip.wire;
    s.ack(
        0x10,
        &words(&[
            c.len.next_multiple_of(4) as u32,
            c.compressed.len().div_ceil(block) as u32,
            block as u32,
            c.flash_offset as u32,
        ]),
        0,
    )?;
    for (i, data) in c.compressed.chunks(block).enumerate() {
        loop {
            match s.data_command(0x11, i, data) {
                Ok(()) => break,
                Err(e) if *budget > 0 && e.is::<crate::wire::RejectedChecksum>() => {
                    // Espressif esp-flasher-stub v2.0.0, src/command_handler.c s_flash_defl_data:
                    // C1/00 returns before s_pending_post_process is set. The stream has not advanced.
                    *budget -= 1;
                    *frame_retries += 1;
                    crate::diagnostics::retry(
                        "write",
                        "write.frame_retry",
                        Some(c.flash_offset),
                        format_args!("Retry compressed frame {i}: {e:#}"),
                    );
                    crate::monitor::retry()?;
                    s.conservative = true;
                }
                Err(e) => return Err(e),
            }
        }
        // 对齐 Hub esploaderWriteFlashFastPatch：stub ACK 后若解压量偏大，给扇区擦除留空档，
        // 避免无流控的 USB-JTAG 上「擦的时候再灌下一包」把应答冲掉。
        if s.usb == (0x303a, 0x1001) && s.stub && !c.compressed.is_empty() {
            let est_unc = (data.len() as u64)
                .saturating_mul(c.len as u64)
                .checked_div(c.compressed.len() as u64)
                .unwrap_or(0) as usize;
            if est_unc > 0x4000 {
                let ms = ((est_unc + 0xfff) / 0x1000) as u64 * 60;
                sleep(Duration::from_millis(ms));
            }
        }
        crate::monitor::write_frame(i * block + data.len(), c.compressed.len(), c.len)?;
    }
    s.ack(0x12, &words(&[1]), 0)
}
fn read_chunk(c: &mut Chip, offset: usize, bytes: &[u8], block: usize) -> Result<()> {
    let got = crate::read::receive(c, offset, bytes.len(), block)?;
    if let Some(i) = got.iter().zip(bytes).position(|(a, b)| a != b) {
        anyhow::bail!(error::BYTE_MISMATCH.failure().at(offset + i));
    }
    Ok(())
}
/// Identify the selected chip, check its JEDEC size and return it to the application.
pub fn probe(port: &str, target: &str) -> Result<usize> {
    Ok(probe_details(port, target)?.0)
}
/// Qualified flash capacity, USB bridge and RAM upload retry count.
pub fn probe_details(port: &str, target: &str) -> Result<(usize, (u16, u16), usize)> {
    let mut chip = Chip::connect(port, &profile(target)?, 115200, 4096, None)?;
    let n = chip.capacity;
    crate::diagnostics::stage("reset", "Reset the device");
    chip.wire.reset().with_context(|| error::RESET.failure())?;
    Ok((n, chip.wire.usb, chip.connection_retries))
}
/// Execute a validated deployment. Validate the input file before touching the serial port.
/// A lost acknowledgement replays the same interval after checking chip identity again.
pub fn run(
    plan: &Plan,
    path: &Path,
    port: &str,
    mode: Operation,
    readback: bool,
    jobs: usize,
    erase_padding: bool,
) -> Result<Outcome> {
    let start = Instant::now();
    crate::diagnostics::stage("prepare", "Validate and prepare the firmware image");
    crate::monitor::begin(plan.write_bytes(), mode == Operation::Flash, readback)?;
    let data = image::load(path, plan)?;
    execute_bytes(
        plan,
        &data,
        port,
        mode,
        readback,
        jobs,
        erase_padding,
        true,
        false,
        start,
    )
}
/// Validate caller-supplied bytes before opening the transport.
pub fn run_bytes(
    plan: &Plan,
    data: &[u8],
    port: &str,
    mode: Operation,
    readback: bool,
    jobs: usize,
) -> Result<Outcome> {
    run_bytes_with(plan, data, port, mode, readback, jobs, true, false)
}

/// 与 [`run_bytes`] 相同，可跳过写完后的 hard_reset（多段同会话的中间段用）。
///
/// `keep_port_open`：成功复位后保留串口给调用方（仅 Watcher + 浏览器生效，见 [`finish_session`]）。
#[allow(clippy::too_many_arguments)]
pub fn run_bytes_with(
    plan: &Plan,
    data: &[u8],
    port: &str,
    mode: Operation,
    readback: bool,
    jobs: usize,
    after_reset: bool,
    keep_port_open: bool,
) -> Result<Outcome> {
    let start = Instant::now();
    crate::diagnostics::stage("prepare", "Validate and prepare the firmware image");
    crate::monitor::begin(plan.write_bytes(), mode == Operation::Flash, readback)?;
    image::validate(data, plan)?;
    execute_bytes(
        plan,
        data,
        port,
        mode,
        readback,
        jobs,
        false,
        after_reset,
        keep_port_open,
        start,
    )
}

/// Muse / 多段：同一串口会话顺序写入。只 connect 一次；段间不复位；最后按 after_reset 决定是否复位。
/// 避免 USB Serial/JTAG（303A:1001）上每段重连触发 USB_UART_CHIP_RESET。
pub fn run_bytes_segments(
    items: &[(Plan, &[u8])],
    port: &str,
    after_reset: bool,
    keep_port_open: bool,
    jobs: usize,
) -> Result<Vec<Outcome>> {
    ensure!(!items.is_empty(), error::INVALID_REQUEST.failure());
    let start = Instant::now();
    crate::diagnostics::stage("prepare", "Validate and prepare multi-segment firmware");
    let total_write: usize = items.iter().map(|(p, _)| p.write_bytes()).sum();
    crate::monitor::begin(total_write, true, false)?;
    for (plan, data) in items {
        image::validate(data, plan)?;
    }
    let first = &items[0].0;
    let profile0 = profile(&first.target)?;
    let at = Instant::now();
    crate::diagnostics::stage(
        "connect",
        "Identify the chip and qualify the Flash capacity",
    );
    crate::monitor::stage("connect", 0)?;
    let mut chip = Chip::connect(port, &profile0, first.baud, first.block_bytes, None)?;
    let (identity, capacity, block) = (chip.identity, chip.capacity, chip.block);
    crate::diagnostics::info(
        "connect",
        "device.identified",
        None,
        format_args!(
            "{}, {capacity} flash bytes, {} baud, {block}-byte write blocks ({} segments)",
            profile0.chip,
            first.baud,
            items.len()
        ),
    );
    let mut connection_retries = chip.connection_retries;
    let connect_ms = milliseconds(at);
    let mut outcomes = Vec::with_capacity(items.len());
    let mut write_done = 0usize;
    let mut verify_done = 0usize;
    for (seg_i, (plan, data)) in items.iter().enumerate() {
        let p = profile(&plan.target)?;
        ensure!(
            p.id == profile0.id,
            error::INVALID_REQUEST.failure()
        );
        if plan
            .address
            .checked_add(plan.size_bytes)
            .is_none_or(|end| end > capacity)
        {
            return Err(error::INCOMPATIBLE
                .failure()
                .and_reset(chip.wire.reset())
                .into());
        }
        // 同会话内若波特变化（少见），按段切换。
        // 片上 USB-JTAG：connect 已限 115200，禁止段间再抬到 Hub 传入的 921600。
        let want_baud = if chip.wire.usb == (0x303a, 0x1001) {
            plan.baud.min(115200)
        } else {
            plan.baud
        };
        if want_baud != chip.wire.baud {
            chip.wire
                .ack(0x0f, &words(&[want_baud, chip.wire.baud]), 0)?;
            chip.wire.port.set_baud_rate(want_baud)?;
            chip.wire.baud = want_baud;
            sleep(Duration::from_millis(50));
        }
        let seg_start = Instant::now();
        let prepare_at = Instant::now();
        let chunks = image::prepare(data, plan, jobs)?;
        let prepare_ms = milliseconds(prepare_at);
        let write_at = Instant::now();
        let (mut programmed, mut compressed, mut range_replays, mut frame_retries) =
            (0usize, 0usize, 0usize, 0usize);
        let mut conservative_session = false;
        crate::diagnostics::stage(
            "write",
            "Program the selected Flash ranges",
        );
        if seg_i == 0 {
            crate::monitor::stage("write", 0)?;
        }
        for chunk in chunks {
            let mut budget = plan.max_retries;
            chip.wire.conservative = conservative_session;
            loop {
                match write_chunk(&mut chip, &chunk, &mut budget, &mut frame_retries) {
                    Ok(()) => break,
                    Err(e) if budget == 0 || error::cancelled(&e) => {
                        return Err(error::at(e, chunk.flash_offset))
                    }
                    Err(e) => {
                        crate::diagnostics::retry(
                            "write",
                            "write.range_retry",
                            Some(chunk.flash_offset),
                            format_args!("Replay write interval: {e:#}"),
                        );
                        range_replays += 1;
                        crate::monitor::retry()?;
                        budget -= 1;
                        conservative_session = true;
                        // 写失败后 stub 可能已半状态：不能「软重试」整块 FLASH_BEGIN。
                        // 关口重连会 USB 复位进下载；重连 sync 为 SYNC-only（不再 UsbJtagSerialReset）；
                        // 波特仍由 Chip::connect 对 303A:1001 限到 115200。
                        drop(chip);
                        sleep(Duration::from_millis(200));
                        chip = Chip::connect(
                            port,
                            &p,
                            plan.baud,
                            plan.block_bytes,
                            Some(identity),
                        )
                        .map_err(|err| error::at(err, chunk.flash_offset))?;
                        connection_retries += chip.connection_retries;
                        chip.wire.conservative = true;
                        chip.wire.discard_rx();
                    }
                }
            }
            programmed += chunk.len;
            compressed += chunk.compressed.len();
            write_done += chunk.len;
            crate::monitor::stage("write", write_done)?;
        }
        let write_ms = milliseconds(write_at);
        let verify_at = Instant::now();
        crate::diagnostics::stage("verify", "Compare device MD5 for the selected ranges");
        if seg_i == 0 {
            crate::monitor::stage("verify", 0)?;
        }
        let mut digests = Vec::new();
        for r in &plan.ranges {
            let flash_at = plan.address + r.offset;
            let expected = Md5::digest(&data[r.offset..r.offset + r.length]);
            let actual = device_md5(&mut chip, flash_at, r.length)?;
            if actual[..] != expected[..] {
                return Err(error::MD5.failure().at(flash_at).into());
            }
            let md5 = hex::encode(actual);
            crate::diagnostics::info(
                "verify",
                "verify.md5_matched",
                Some(flash_at),
                format_args!("Device MD5 matched {md5} for {} bytes", r.length),
            );
            digests.push(RegionDigest {
                offset: flash_at,
                length: r.length,
                md5,
            });
            verify_done += r.length;
            crate::monitor::stage("verify", verify_done)?;
        }
        let verify_ms = milliseconds(verify_at);
        outcomes.push(Outcome {
            status: "verified",
            operation: "flash",
            sha256: plan.sha256.clone(),
            baud: plan.baud,
            capacity_bytes: capacity,
            effective_block_bytes: block,
            covered_bytes: programmed,
            erased_only_bytes: 0,
            skipped_bytes: 0,
            preserved_bytes: 0,
            skipped_ranges: Vec::new(),
            compare_ms: 0.,
            programmed_bytes: programmed,
            compressed_bytes: compressed,
            readback_bytes: 0,
            write_retries: frame_retries + range_replays,
            connection_retries,
            frame_retries,
            range_replays,
            readback_retries: 0,
            readback_bauds: Vec::new(),
            readback_block_bytes: Vec::new(),
            digests,
            prepare_ms,
            connect_ms: if seg_i == 0 { connect_ms } else { 0. },
            write_ms,
            verify_ms,
            readback_ms: 0.,
            reset_ms: 0.,
            elapsed_ms: milliseconds(seg_start),
        });
        // 仅首段计入 connection_retries 汇总后清零增量，避免重复累加展示
        connection_retries = 0;
    }
    let reset_at = Instant::now();
    finish_session(&mut chip, after_reset, keep_port_open)?;
    crate::monitor::stage("done", 0)?;
    let reset_ms = milliseconds(reset_at);
    let elapsed_ms = milliseconds(start);
    if let Some(last) = outcomes.last_mut() {
        last.reset_ms = reset_ms;
        last.elapsed_ms = elapsed_ms;
    }
    Ok(outcomes)
}

/// 写入并校验成功后的收尾：按 `after_reset` 复位；Watcher 且调用方要求保口时保留串口。
///
/// 为什么要保口：Watcher 的 CH342 每次开口都会把应用复位一次（实测每次开口 boot_id 都变），
/// 烧录后关口再由写参重新开口，等于刚拉起的应用又被复位，写参的第一条 `config.info` 就落在重启过程中。
/// 复位完成后再把主机波特率切回 115200（应用控制台波特率），调用方拿到的是已启动的应用。
///
/// 只对 Watcher 且 `after_reset=true` 生效：其它板子行为不变；不复位时芯片还在 stub 里，保口没有意义。
/// 失败路径不会走到这里，仍按原逻辑关口。
fn finish_session(chip: &mut Chip, after_reset: bool, keep_port_open: bool) -> Result<()> {
    if !after_reset {
        crate::diagnostics::info(
            "reset",
            "reset.skipped",
            None,
            format_args!("afterReset=false; leave device in flasher stub/download"),
        );
        return Ok(());
    }
    crate::diagnostics::stage("reset", "Reset the device");
    crate::monitor::stage("reset", 0)?;
    let retain = keep_port_open && chip.wire.watcher;
    // 必须先复位再切主机波特率：复位第一步要给 stub 发 set_reg 命令，此时 stub 还在烧录波特率上，
    // 主机若先切到 115200 就和 stub 对不上、命令超时。复位后芯片跑的是应用（115200），再切主机侧即可，
    // 不需要再通知 stub。
    chip.wire.reset().with_context(|| error::RESET.failure())?;
    if retain {
        // 浏览器没有 setBaudRate 时这里是 close/open，应用可能因此再被复位一次；调用方写参会重发
        // config.info 兜住这种情况。切换失败不能让已经成功的烧录整体报错，只记录；JS 侧发现波特率
        // 不一致时会在下次开口时重新开口。
        if let Err(e) = chip.wire.host_baud(115200) {
            crate::diagnostics::retry(
                "reset",
                "reset.host_baud_failed",
                None,
                format_args!("烧录成功，但主机波特率切回 115200 失败，调用方将重新开口：{e}"),
            );
        }
    }
    if retain {
        chip.wire.retain_port();
        crate::diagnostics::info(
            "reset",
            "reset.port_retained",
            None,
            format_args!(
                "Watcher 已复位，串口保持打开（115200，DTR/RTS 释放），由调用方写参后关闭"
            ),
        );
    } else if keep_port_open {
        crate::diagnostics::info(
            "reset",
            "reset.port_retain_ignored",
            None,
            format_args!("keepPortOpen 仅对 Watcher 生效，本设备按原逻辑关口"),
        );
    }
    Ok(())
}
#[allow(clippy::too_many_arguments)]
fn execute_bytes(
    plan: &Plan,
    data: &[u8],
    port: &str,
    mode: Operation,
    readback: bool,
    jobs: usize,
    erase_padding: bool,
    after_reset: bool,
    keep_port_open: bool,
    start: Instant,
) -> Result<Outcome> {
    let p = profile(&plan.target)?;
    let quick = plan.write_policy == "quick-upgrade";
    let table = if quick {
        Some(image::upgrade_table(data, plan).with_context(|| error::UPGRADE_RANGES.failure())?)
    } else {
        None
    };
    let mut chunks = if mode == Operation::Flash && !quick {
        image::prepare(data, plan, jobs)?
    } else {
        Vec::new()
    };
    let mut prepare_ms = milliseconds(start);
    let at = Instant::now();
    crate::diagnostics::stage(
        "connect",
        "Identify the chip and qualify the Flash capacity",
    );
    crate::monitor::stage("connect", 0)?;
    let mut chip = Chip::connect(port, &p, plan.baud, plan.block_bytes, None)?;
    // 非 0 地址小包跳过厂测布局校验；仅 address=0 的合并 BIN 才比对芯片 revision/布局。
    if plan.address == 0
        && p.id.starts_with("esp/")
        && !image::factory(data, chip.capacity, &p, chip.revision)
    {
        return Err(error::INCOMPATIBLE
            .failure()
            .and_reset(chip.wire.reset())
            .into());
    }
    // 越界保护：写入终点不得超过芯片容量。
    if plan
        .address
        .checked_add(plan.size_bytes)
        .is_none_or(|end| end > chip.capacity)
    {
        return Err(error::INCOMPATIBLE
            .failure()
            .and_reset(chip.wire.reset())
            .into());
    }
    let (identity, capacity, block) = (chip.identity, chip.capacity, chip.block);
    crate::diagnostics::info(
        "connect",
        "device.identified",
        None,
        format_args!(
            "{}, {capacity} flash bytes, {} baud, {block}-byte write blocks",
            p.chip, plan.baud
        ),
    );
    let mut connection_retries = chip.connection_retries;
    let connect_ms = milliseconds(at);
    let mut skipped = BTreeMap::new();
    let mut compare_ms = 0.;
    if let Some(table) = table {
        let at = Instant::now();
        crate::monitor::stage("compare", 0)?;
        crate::diagnostics::stage(
            "compare",
            "Check installed partition table and compare upgrade partitions",
        );
        let preflight = (|| -> Result<()> {
            if device_md5(&mut chip, table, 4096)?[..]
                != Md5::digest(&data[table..table + 4096])[..]
            {
                anyhow::bail!(error::UPGRADE_TABLE.failure().at(table));
            }
            if mode == Operation::Flash {
                for r in &plan.ranges {
                    let actual = device_md5(&mut chip, r.offset, r.length)?;
                    if actual[..] == Md5::digest(&data[r.offset..r.offset + r.length])[..] {
                        crate::diagnostics::info(
                            "compare",
                            "upgrade.skipped",
                            Some(r.offset),
                            format_args!("Matched {} bytes; skip write", r.length),
                        );
                        skipped.insert(r.offset, actual);
                    }
                }
            }
            Ok(())
        })();
        if let Err(error) = preflight {
            let failure = error::FlashError::classify(&error).and_reset(chip.wire.reset());
            return Err(error.context(failure));
        }
        compare_ms = milliseconds(at);
        if mode == Operation::Flash {
            let at = Instant::now();
            let mut changed = plan.clone();
            changed.ranges.retain(|r| !skipped.contains_key(&r.offset));
            chunks = image::prepare(data, &changed, jobs)?;
            crate::monitor::write_total(changed.ranges.iter().map(|r| r.length).sum())?;
            prepare_ms += milliseconds(at);
        }
    }
    let at = Instant::now();
    let mut erased_only = 0;
    let (mut programmed, mut compressed, mut range_replays, mut frame_retries) = (0, 0, 0, 0);
    let mut conservative_session = false;
    if mode == Operation::Flash {
        crate::diagnostics::stage("write", "Program the selected Flash ranges");
        crate::monitor::stage("write", 0)?;
    }
    for chunk in chunks {
        let erase_only = erase_padding
            && erase_eligible(
                chunk.flash_offset,
                &data[chunk.offset..chunk.offset + chunk.len],
            );
        let mut budget = plan.max_retries;
        chip.wire.conservative = conservative_session;
        loop {
            let result = if erase_only {
                // Espressif RAM stub ERASE_REGION takes offset and size. Only whole sectors in the image qualify.
                chip.wire
                    .cmd(
                        0xd1,
                        &words(&[chunk.flash_offset as u32, chunk.len as u32]),
                        0,
                        Duration::from_secs(30),
                    )
                    .map(|_| ())
            } else {
                write_chunk(&mut chip, &chunk, &mut budget, &mut frame_retries)
            };
            match result {
                Ok(()) => break,
                Err(e) if budget == 0 || error::cancelled(&e) => {
                    return Err(error::at(e, chunk.flash_offset))
                }
                Err(e) => {
                    crate::diagnostics::retry(
                        "write",
                        "write.range_retry",
                        Some(chunk.flash_offset),
                        format_args!("Replay write interval: {e:#}"),
                    );
                    range_replays += 1;
                    crate::monitor::retry()?;
                    budget -= 1;
                    conservative_session = true;
                    // 半状态 stub 不能软重试整块；关口重连后 SYNC-only（usb_jtag_enter=false）。
                    drop(chip);
                    sleep(Duration::from_millis(200));
                    chip = Chip::connect(port, &p, plan.baud, plan.block_bytes, Some(identity))
                        .map_err(|err| error::at(err, chunk.flash_offset))?;
                    connection_retries += chip.connection_retries;
                    chip.wire.conservative = true;
                    chip.wire.discard_rx();
                }
            }
        }
        if erase_only {
            erased_only += chunk.len;
        } else {
            programmed += chunk.len;
            compressed += chunk.compressed.len();
        }
        crate::monitor::stage("write", programmed + erased_only)?;
    }
    let write_ms = milliseconds(at);
    let at = Instant::now();
    crate::diagnostics::stage("verify", "Compare device MD5 for the selected ranges");
    crate::monitor::stage("verify", 0)?;
    let mut verified = 0;
    let mut digests = Vec::new();
    for r in &plan.ranges {
        let flash_at = plan.address + r.offset;
        let expected = Md5::digest(&data[r.offset..r.offset + r.length]);
        let actual = match skipped.get(&r.offset) {
            Some(matched) => matched.clone(),
            None => device_md5(&mut chip, flash_at, r.length)?,
        };
        if actual[..] != expected[..] {
            let mut failure = error::MD5.failure().at(flash_at);
            if mode == Operation::Verify {
                failure = failure.and_reset(chip.wire.reset());
            }
            return Err(failure.into());
        }
        let md5 = hex::encode(actual);
        crate::diagnostics::info(
            "verify",
            "verify.md5_matched",
            Some(flash_at),
            format_args!("Device MD5 matched {md5} for {} bytes", r.length),
        );
        digests.push(RegionDigest {
            offset: flash_at,
            length: r.length,
            md5,
        });
        verified += r.length;
        crate::monitor::stage("verify", verified)?;
    }
    let verify_ms = milliseconds(at);
    let at = Instant::now();
    let (mut read_bytes, mut read_retries) = (0, 0);
    let mut baud = plan.baud;
    let default_packet = if chip.wire.watcher { 512 } else { 4096 };
    let mut packet = block.min(plan.native_read_block.unwrap_or(default_packet));
    let (mut bauds, mut packets) = (Vec::new(), Vec::new());
    if readback {
        crate::diagnostics::stage("readback", "Read back and compare the selected bytes");
        crate::monitor::stage("readback", 0)?;
        bauds.push(baud);
        packets.push(packet);
        for r in &plan.ranges {
            for file_offset in (r.offset..r.offset + r.length).step_by(plan.range_bytes) {
                let bytes =
                    &data[file_offset..(file_offset + plan.range_bytes).min(r.offset + r.length)];
                let flash_at = plan.address + file_offset;
                for attempt in 0..=plan.max_retries {
                    match read_chunk(&mut chip, flash_at, bytes, packet) {
                        Ok(()) => break,
                        Err(e) if attempt == plan.max_retries || error::cancelled(&e) => {
                            return Err(error::at(e, flash_at))
                        }
                        Err(e) => {
                            read_retries += 1;
                            crate::monitor::retry()?;
                            crate::diagnostics::retry(
                                "readback",
                                "readback.retry",
                                Some(flash_at),
                                format_args!("Retry readback interval: {e:#}"),
                            );
                            if chip.wire.watcher {
                                if packet > 128 {
                                    packet /= 2;
                                    packets.push(packet);
                                } else if baud > 115200 {
                                    baud = if baud > 2000000 { 2000000 } else { 115200 };
                                    bauds.push(baud);
                                }
                            }
                            drop(chip);
                            sleep(Duration::from_millis(200));
                            chip = Chip::connect(port, &p, baud, plan.block_bytes, Some(identity))
                                .map_err(|err| error::at(err, flash_at))?;
                            connection_retries += chip.connection_retries;
                        }
                    }
                }
                read_bytes += bytes.len();
                crate::monitor::stage("readback", read_bytes)?;
            }
        }
    }
    let readback_ms = if readback { milliseconds(at) } else { 0. };
    let at = Instant::now();
    finish_session(&mut chip, after_reset, keep_port_open)?;
    crate::monitor::stage("done", 0)?;
    Ok(Outcome {
        status: "verified",
        operation: if mode == Operation::Flash {
            "flash"
        } else {
            "verify"
        },
        sha256: plan.sha256.clone(),
        baud: plan.baud,
        capacity_bytes: capacity,
        effective_block_bytes: block,
        covered_bytes: programmed + erased_only,
        erased_only_bytes: erased_only,
        skipped_bytes: plan
            .ranges
            .iter()
            .filter(|r| skipped.contains_key(&r.offset))
            .map(|r| r.length)
            .sum(),
        preserved_bytes: if quick {
            plan.size_bytes - plan.write_bytes()
        } else {
            0
        },
        skipped_ranges: plan
            .ranges
            .iter()
            .filter_map(|r| {
                skipped.get(&r.offset).map(|digest| RegionDigest {
                    offset: plan.address + r.offset,
                    length: r.length,
                    md5: hex::encode(digest),
                })
            })
            .collect(),
        compare_ms,
        programmed_bytes: programmed,
        compressed_bytes: compressed,
        readback_bytes: read_bytes,
        write_retries: frame_retries + range_replays,
        connection_retries,
        frame_retries,
        range_replays,
        readback_retries: read_retries,
        readback_bauds: bauds,
        readback_block_bytes: packets,
        digests,
        prepare_ms,
        connect_ms,
        write_ms,
        verify_ms,
        readback_ms,
        reset_ms: if after_reset { milliseconds(at) } else { 0. },
        elapsed_ms: milliseconds(start),
    })
}

fn erase_eligible(offset: usize, data: &[u8]) -> bool {
    offset.is_multiple_of(4096)
        && !data.is_empty()
        && data.len().is_multiple_of(4096)
        && data.iter().all(|b| *b == 255)
}
#[cfg(test)]
mod erased_sectors {
    use super::*;
    #[test]
    fn require_complete_aligned_erased_bytes() {
        let mut b = vec![255; 4096];
        assert!(erase_eligible(4096, &b));
        assert!(!erase_eligible(1, &b));
        assert!(!erase_eligible(0, &b[..4095]));
        b[4095] = 254;
        assert!(!erase_eligible(0, &b));
    }
}
