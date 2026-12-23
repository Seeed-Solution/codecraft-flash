//! ESP ROM qualification, revision-specific RAM loading and SPI flash detection.
use crate::error;
use crate::{
    plan::Profile,
    silicon::Silicon,
    wire::{words, xor, Session},
};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use std::{
    thread::sleep,
    time::{Duration, Instant},
};
#[derive(Deserialize)]
struct Stub {
    entry: u32,
    text_start: u32,
    data_start: u32,
    text: String,
    data: String,
}
pub(crate) struct Chip {
    pub wire: Session,
    pub identity: (u32, u32),
    pub capacity: usize,
    pub revision: Option<u32>,
    pub block: usize,
    pub connection_retries: usize,
}
impl Session {
    fn reg(&mut self, addr: u32) -> Result<u32> {
        Ok(self
            .cmd(0x0a, &words(&[addr]), 0, Duration::from_secs(2))?
            .0)
    }
    fn set_reg(&mut self, addr: u32, value: u32, mask: u32) -> Result<()> {
        self.ack(9, &words(&[addr, value, mask, 0]), 0)
    }
    fn qualify(&mut self, chip: &Silicon) -> Result<()> {
        // S2 returns a 12-byte security report with no chip ID. Original ESP32
        // has no GET_SECURITY_INFO and uses ROM magic and read-only eFuse fields.
        if chip.id == 0 {
            ensure!(self.reg(0x40001000)? == 0x00f01d83, error::CHIP.failure());
            let crypt = self.reg(0x3ff5a000)? & (0x7f << 20);
            ensure!(
                crypt == 0 && self.reg(0x3ff5a018)? & 0x30 == 0,
                error::PROTECTED.failure()
            );
            return Ok(());
        }
        let report = self.cmd(0x14, &[], 0, Duration::from_secs(2))?.1;
        if chip.id == 2 {
            ensure!(
                report.len() == 12 && self.reg(0x40001000)? == 0x000007c6,
                error::CHIP.failure()
            );
        } else {
            ensure!(
                report.len() == 20
                    && u32::from_le_bytes(report[12..16].try_into()?) == chip.id as u32,
                error::CHIP.failure()
            );
        }
        ensure!(
            u32::from_le_bytes(report[..4].try_into()?) & 5 == 0 && report[4] == 0,
            error::PROTECTED.failure()
        );
        Ok(())
    }
    // Espressif v5.7.0 targets/*: get_major_chip_version/get_minor_chip_version.
    fn revision(&mut self, chip: &Silicon) -> Result<u32> {
        let base = chip.mac_reg;
        let (major, minor) = match chip.id {
            0 => {
                let a = self.reg(0x3ff5a00c)?;
                let b = self.reg(0x3ff5a014)?;
                let date = self.reg(0x3ff6607c)?;
                let bits = ((date >> 31) << 2) | (((b >> 20) & 1) << 1) | ((a >> 15) & 1);
                let major = match bits {
                    1 => 1,
                    3 => 2,
                    7 => 3,
                    _ => 0,
                };
                (major, (b >> 24) & 3)
            }
            2 => {
                let a = self.reg(base + 12)?;
                (
                    (a >> 18) & 3,
                    (((a >> 20) & 1) << 3) | ((self.reg(base + 16)? >> 4) & 7),
                )
            }
            5 | 9 => {
                let a = self.reg(base + 20)?;
                let b = self.reg(base + 12)?;
                let minor = (((a >> 23) & 1) << 3) | ((b >> 18) & 7);
                if chip.id == 9
                    && minor & 7 == 0
                    && (b >> 24) & 7 == 1
                    && self.reg(base + 40)? & 3 == 1
                {
                    (0, 0)
                } else {
                    ((a >> 24) & 3, minor)
                }
            }
            12 => {
                let w = self.reg(base + 4)?;
                ((w >> 20) & 3, (w >> 16) & 15)
            }
            13 | 28 | 32 => {
                let w = self.reg(base + 12)?;
                ((w >> 22) & 3, (w >> 18) & 15)
            }
            16 => {
                let w = self.reg(base + 12)?;
                ((w >> 21) & 3, (w >> 18) & 7)
            }
            25 => {
                let w = self.reg(base + 20)?;
                ((w >> 8) & 3, (w >> 4) & 15)
            }
            20 | 23 => {
                let w = self.reg(base + 8)?;
                ((w >> 4) & 3, w & 15)
            }
            18 => {
                let w = self.reg(base + 8)?;
                ((((w >> 23) & 1) << 2) | ((w >> 4) & 3), w & 15)
            }
            _ => bail!("missing chip revision decoder"),
        };
        Ok(major * 100 + minor)
    }
    // esptool v5.7.0 ESP32P4ROM.get_chip_revision and power_on_flash.
    fn prepare_p4(&mut self, revision: u32) -> Result<()> {
        if revision < 301 {
            return Ok(());
        }
        const DATE: u32 = 0x501153fc;
        const LDO: u32 = 0x501151b8;
        const ANA: u32 = 0x501151bc;
        if revision == 302 && self.reg(0x5012d034)? & (1 << 16) != 0 {
            if self.reg(DATE)? & 3 == 3 {
                self.set_reg(DATE, 0, 3)?;
            }
            return Ok(());
        }
        self.set_reg(0x5011010c, 1, u32::MAX)?;
        sleep(Duration::from_millis(10));
        self.set_reg(ANA, 1 << 27, 1 << 27)?;
        self.set_reg(LDO, 1 << 7, 1 << 7)?;
        self.set_reg(DATE, 3, 3)?;
        sleep(Duration::from_micros(50));
        self.set_reg(ANA, 0, 1 << 27)?;
        self.set_reg(LDO, 0, 0xff << 23)?;
        self.set_reg(LDO, 0x80, 0x80)?;
        self.set_reg(LDO, 0, 1 << 7)?;
        sleep(Duration::from_micros(1800));
        Ok(())
    }
    fn upload(&mut self, block: usize, program: &str) -> Result<()> {
        let stub: Stub = serde_json::from_str(program)?;
        for (start, b64) in [(stub.text_start, stub.text), (stub.data_start, stub.data)] {
            let bytes = STANDARD.decode(b64)?;
            self.ack(
                5,
                &words(&[
                    bytes.len() as u32,
                    bytes.len().div_ceil(block) as u32,
                    block as u32,
                    start,
                ]),
                0,
            )?;
            for (i, data) in bytes.chunks(block).enumerate() {
                self.data_command(7, i, data)?;
            }
        }
        self.ack(6, &words(&[0, stub.entry]), 0)?;
        ensure!(
            self.packet(Instant::now() + Duration::from_secs(3))? == b"OHAI",
            error::PROTOCOL.failure()
        );
        self.stub = true;
        Ok(())
    }
    pub(crate) fn data_command(&mut self, op: u8, seq: usize, data: &[u8]) -> Result<()> {
        let mut b = words(&[data.len() as u32, seq as u32, 0, 0]);
        b.extend_from_slice(data);
        self.ack(op, &b, xor(data))
    }
    fn capacity(&mut self, chip: &Silicon) -> Result<usize> {
        let spi = chip.spi_base;
        let (usr, usr2) = (spi + chip.usr, spi + chip.usr2);
        let (old, old2) = (self.reg(usr)?, self.reg(usr2)?);
        let read = (|| {
            for (a, v) in [
                (spi + chip.miso_len, 23),
                (usr, 1 << 31 | 1 << 28),
                (usr2, 7 << 28 | 0x9f),
                (spi + chip.w0, 0),
                (spi, 1 << 18),
            ] {
                self.set_reg(a, v, u32::MAX)?;
            }
            for _ in 0..10 {
                if self.reg(spi)? & (1 << 18) == 0 {
                    let mut code = self.reg(spi + chip.w0)? >> 16 & 255;
                    if (0x34..=0x3a).contains(&code) {
                        code -= 0x20
                    }
                    if (0x20..=0x22).contains(&code) {
                        code -= 6
                    }
                    ensure!((0x14..=0x1c).contains(&code), error::CAPACITY.failure());
                    return Ok(1usize << code);
                }
            }
            bail!(error::TIMEOUT.failure())
        })();
        let restore = self.set_reg(usr, old, u32::MAX);
        let restore2 = self.set_reg(usr2, old2, u32::MAX);
        restore?;
        restore2?;
        read
    }
    pub(crate) fn reset(&mut self) -> Result<()> {
        // S3 keeps FORCE_DOWNLOAD_BOOT set on some USB reset paths.
        if self.silicon_id == 9 {
            self.set_reg(0x6000812c, 0, 1)?;
        }
        // esptool v5.7.0 ESP32S2/P4/S3 ROM.hard_reset：
        // - USB-OTG：PID 常等于 silicon_id（P4 → 0x0012）
        // - USB Serial/JTAG：PID 固定 0x1001，不能只用 PID==silicon_id，否则 P4 错落到 RTS
        //   （D1001 上 RTS 不复位；关口后再抖 DTR/RTS 会掉进崩溃固件）
        let usb_espressif = self.usb.0 == 0x303a;
        let usb_serial_jtag = self.usb == (0x303a, 0x1001);
        let usb_otg_pid_matches_chip = self.usb == (0x303a, self.silicon_id);
        if usb_espressif && (usb_otg_pid_matches_chip || usb_serial_jtag) {
            let id = self.silicon_id;
            let watchdog = match id {
                2 if self.reg(0x3f404038)? & (1 << 3) == 0 && self.reg(0x3f408128)? & 1 == 0 => {
                    Some((0x3f4080ac, 0x3f408094))
                }
                18 => Some((0x50116018, 0x50116000)),
                32 => Some((0x20801018, 0x20801000)),
                // USB-Serial/JTAG 常见 silicon：与 connect() 喂狗表对齐
                9 => Some((0x600080b0, 0x60008098)),
                12 => Some((0x6000809c, 0x60008084)),
                5 => Some((0x600080a8, 0x60008090)),
                23 | 20 => Some((0x600b1c18, 0x600b1c00)),
                _ => None,
            };
            if let Some((protect, config)) = watchdog {
                self.set_reg(protect, 0x50d83aa1, u32::MAX)?;
                self.set_reg(config + 4, 2000, u32::MAX)?;
                self.set_reg(config, (1 << 31) | (5 << 28) | (1 << 8) | 2, u32::MAX)?;
                self.set_reg(protect, 0, u32::MAX)?;
                sleep(Duration::from_millis(500));
                return Ok(());
            }
            // 无 WDT 表项的 303A:1001：勿 RTS
            if usb_serial_jtag {
                sleep(Duration::from_millis(100));
                return Ok(());
            }
        }
        if self.watcher {
            return self.watcher_app_boot();
        }
        // 外置 USB-UART：RTS 硬复位
        self.signals(false, true, 100)?;
        self.signals(false, false, 0)
    }
    /// Watcher（CH342 Dual_Serial）烧录后把应用拉起来的 EN 序列，与 Hub `pulseWatcherEnForAppBoot` 一致。
    ///
    /// 通用的 100ms RTS 在 CH342 上常出现「烧录成功但黑屏、按复位键才亮」，500ms 接近手按复位的时长，
    /// 连打几次是为了从下载态 / 挂死态里拉起来。DTR(IO0) 全程释放，否则 EN 抬起时会再次进入下载模式。
    /// 最后等应用启动，调用方（写参 / 保口）拿到的就是已在运行的应用。
    ///
    /// 返回：信号线操作失败时返回错误；失败前会尽力把 DTR/RTS 释放，不把芯片留在复位态。
    fn watcher_app_boot(&mut self) -> Result<()> {
        const ASSERT_MS: u64 = 500;
        const GAP_MS: u64 = 100;
        const PULSES: usize = 3;
        const BOOT_MS: u64 = 2000;
        crate::diagnostics::info(
            "reset",
            "reset.watcher_en",
            None,
            format_args!(
                "Watcher 复位：DTR 释放，EN(RTS) {ASSERT_MS}ms x{PULSES}（间隔 {GAP_MS}ms）+ 补 1 次，之后等 {BOOT_MS}ms 应用启动"
            ),
        );
        let pulses = (|| -> Result<()> {
            self.signals(false, false, 0)?;
            for i in 0..PULSES {
                if i > 0 {
                    sleep(Duration::from_millis(GAP_MS));
                }
                self.signals(false, true, ASSERT_MS)?;
                self.signals(false, false, 0)?;
            }
            sleep(Duration::from_millis(GAP_MS));
            self.signals(false, true, ASSERT_MS)?;
            self.signals(false, false, 0)
        })();
        if let Err(e) = pulses {
            crate::diagnostics::retry(
                "reset",
                "reset.watcher_en_failed",
                None,
                format_args!("Watcher EN 序列失败，尝试释放 DTR/RTS：{e}"),
            );
            let _ = self.signals(false, false, 0);
            return Err(e);
        }
        sleep(Duration::from_millis(BOOT_MS));
        Ok(())
    }
    /// 成功烧录复位后保留串口不关（仅 WASM 生效），供调用方紧接着写参，避免 Watcher 重新开口再被复位一次。
    pub(crate) fn retain_port(&mut self) {
        crate::host::retain(&mut self.port);
    }
    /// 保口前把主机侧波特率切回应用控制台的 115200，否则调用方拿到的口还停在烧录波特率。
    pub(crate) fn host_baud(&mut self, rate: u32) -> Result<()> {
        if rate != self.baud {
            self.port.set_baud_rate(rate)?;
            self.baud = rate;
        }
        Ok(())
    }
}
impl Chip {
    pub(crate) fn connect(
        path: &str,
        p: &Profile,
        baud: u32,
        block: usize,
        expected: Option<(u32, u32)>,
    ) -> Result<Self> {
        let mut pinned = expected;
        let mut retries = 0;
        let (mut s, identity, flash_block, revision) = loop {
            let mut s = Session::open(path, p)?;
            // 仅首次 connect（expected=None）对片上 USB-JTAG 进一次下载；写中重连不抖线。
            s.usb_jtag_enter = expected.is_none() && s.usb == (0x303a, 0x1001);
            // 写中重连（expected=Some）和 Watcher stub 重试（retries>0）前面已经握上过同一颗芯片，
            // 再失败仍按串口超时报；只有第一次握不上才说明「没识别到可用的 ESP 设备」。
            s.sync().map_err(|e| {
                if expected.is_none() && retries == 0 {
                    error::not_detected(e)
                } else {
                    e
                }
            })?;
            let chip = Silicon::for_name(&p.chip)?;
            s.qualify(chip)?;
            let revision = if p.id.starts_with("esp/") || matches!(chip.id, 12 | 18) {
                Some(s.revision(chip)?)
            } else {
                None
            };
            ensure!(
                chip.id != 12 || revision != Some(0),
                error::UNSUPPORTED.failure()
            );
            if chip.id == 18 {
                s.prepare_p4(revision.context("missing P4 revision")?)?;
            }
            s.silicon_id = chip.id;
            let identity = (s.reg(chip.mac_reg)?, s.reg(chip.mac_reg + 4)? & 0xffff);
            ensure!(
                pinned.is_none_or(|id| id == identity),
                error::IDENTITY.failure()
            );
            pinned = Some(identity);
            let otg_capable = matches!(chip.id, 2 | 9 | 18 | 32);
            let usb_otg = otg_capable && (s.usb == (0x303a, chip.id) || s.usb == (0, 0));
            // 片上 USB Serial/JTAG（303A:1001，如 XIAO 1.47）：
            // Hub 侧 esptool-js 对 ESP32-S3 的 FLASH_WRITE_SIZE=0x400（1024），
            // 大块（2048/4096）在 Web Serial 上易把擦扇区期间的应答冲掉 → transport.timeout。
            let usb_serial_jtag = s.usb == (0x303a, 0x1001);
            let flash_block = if usb_serial_jtag {
                block.min(1024)
            } else if usb_otg {
                block.min(2048)
            } else {
                block
            };
            let ram_block = if s.watcher {
                if retries == 0 {
                    64
                } else {
                    32
                }
            } else if usb_serial_jtag {
                1024
            } else if usb_otg {
                2048
            } else {
                0x1800
            };
            match s.upload(ram_block, chip.stub(revision.unwrap_or(0))?) {
                Ok(()) => break (s, identity, flash_block, revision),
                Err(e) if s.watcher && retries < 2 && e.is::<crate::wire::RamChecksum>() => {
                    retries += 1;
                    crate::diagnostics::retry(
                        "connect",
                        "connect.stub_retry",
                        None,
                        format_args!("Retry RAM stub upload: {e:#}"),
                    );
                    crate::monitor::retry()?;
                    drop(s);
                    sleep(Duration::from_millis(200));
                }
                Err(e) => return Err(e.context("upload RAM stub")),
            }
        };
        // 片上 USB Serial/JTAG（303A:1001，如 XIAO 1.47 / D1001）：Web Serial 上
        // 921600 易写到中途 transport.timeout；与 Hub D1001_FLASH_BAUD=115200 对齐。
        let baud = if s.usb == (0x303a, 0x1001) && baud > 115200 {
            crate::diagnostics::info(
                "connect",
                "connect.usb_jtag_baud_cap",
                None,
                format_args!("USB Serial/JTAG: cap flash baud {baud} → 115200"),
            );
            115200
        } else {
            baud
        };
        if baud != s.baud {
            s.ack(0x0f, &words(&[baud, s.baud]), 0)?;
            s.port.set_baud_rate(baud)?;
            s.baud = baud;
            sleep(Duration::from_millis(50));
        }
        let silicon = Silicon::for_name(&p.chip)?;
        if silicon.id != 9 {
            s.ack(0x0d, &words(&[0]), 0)?;
        }
        // espflash Esp32Target::begin: the RTC watchdog can interrupt a long
        // programming session on the integrated USB Serial/JTAG interface.
        if s.usb == (0x303a, 0x1001) {
            let regs = match silicon.id {
                12 => Some((0x6000809c, 0x60008084)),
                5 => Some((0x600080a8, 0x60008090)),
                23 | 20 => Some((0x600b1c18, 0x600b1c00)),
                18 => Some((0x50116018, 0x50116000)),
                9 => Some((0x600080b0, 0x60008098)),
                32 => Some((0x20801018, 0x20801000)),
                _ => None,
            };
            if let Some((protect, config)) = regs {
                s.set_reg(protect, 0x50d83aa1, u32::MAX)?;
                s.set_reg(config, 0, u32::MAX)?;
                s.set_reg(protect, 0, u32::MAX)?;
            }
        }
        let capacity = s
            .capacity(silicon)
            .or_else(|err| {
                if silicon.id != 0 {
                    return Err(err);
                }
                // espflash SpiAttachParams::esp32_pico_d4, CLK/Q/D/HD/CS = 6/17/8/11/16.
                s.ack(
                    0x0d,
                    &words(&[(11 << 24) | (16 << 18) | (8 << 12) | (17 << 6) | 6]),
                    0,
                )?;
                s.capacity(silicon)
            })
            .context("JEDEC capacity")?;
        ensure!(
            (p.id.starts_with("esp/") || capacity >= p.layout_bytes)
                && p.physical_bytes.is_none_or(|n| capacity == n),
            error::CAPACITY.failure()
        );
        s.ack(
            0x0b,
            &words(&[0, capacity as u32, 65536, 4096, 256, 65535]),
            0,
        )?;
        Ok(Self {
            wire: s,
            revision,
            identity,
            capacity,
            block: flash_block,
            connection_retries: retries,
        })
    }
}
