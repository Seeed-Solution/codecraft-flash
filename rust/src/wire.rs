//! SLIP transport with bounded reads and CH342F transmit pacing.
use crate::error;
use crate::plan::Profile;
use anyhow::{anyhow, bail, ensure, Context, Result};
#[cfg(all(test, unix))]
use serialport::SerialPort;
#[cfg(target_arch = "wasm32")]
use std::io::Read;
use std::{
    io::ErrorKind,
    thread::sleep,
    time::{Duration, Instant},
};

pub(crate) fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}
pub(crate) fn xor(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0xef, |s, b| s ^ b)
}
pub(crate) fn slip(raw: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.push(0xc0);
    let mut start = 0;
    for i in memchr::memchr2_iter(0xc0, 0xdb, raw) {
        out.extend_from_slice(&raw[start..i]);
        out.extend_from_slice(&[0xdb, if raw[i] == 0xc0 { 0xdc } else { 0xdd }]);
        start = i + 1;
    }
    out.extend_from_slice(&raw[start..]);
    out.push(0xc0);
}
pub(crate) struct Session {
    pub(crate) port: crate::host::Port,
    pub(crate) baud: u32,
    pub(crate) usb: (u16, u16),
    pub(crate) watcher: bool,
    pub(crate) stub: bool,
    pub(crate) silicon_id: u16,
    pub(crate) conservative: bool,
    /// 仅首次进下载时打一次 UsbJtagSerialReset；写中重连必须为 false。
    pub(crate) usb_jtag_enter: bool,
    /// 片上 USB 路径（PID 1001 或 xiao-s3-147 等板型）；会话内保持，避免 getInfo 丢 PID。
    pub(crate) on_chip_usb: bool,
    buffer: [u8; 4096],
    pos: usize,
    end: usize,
    tx: Vec<u8>,
}
impl Session {
    pub(crate) fn open(path: &str, profile: &Profile) -> Result<Self> {
        let (port, usb) = crate::host::open(path, profile, 115200)?;
        Ok(Self {
            port,
            baud: 115200,
            usb,
            watcher: profile.transport == "watcher-bottom",
            stub: false,
            silicon_id: 0,
            conservative: false,
            usb_jtag_enter: false,
            on_chip_usb: usb == (0x303a, 0x1001) || profile.id == "esp-idf/xiao-s3-147",
            buffer: [0; 4096],
            pos: 0,
            end: 0,
            tx: Vec::with_capacity(8192),
        })
    }
    pub(crate) fn signals(&mut self, dtr: bool, rts: bool, ms: u64) -> Result<()> {
        crate::host::lines(&mut self.port, dtr, rts)?;
        if ms > 0 {
            sleep(Duration::from_millis(ms));
        }
        Ok(())
    }
    fn send(&mut self, raw: &[u8]) -> Result<()> {
        slip(raw, &mut self.tx);
        crate::monitor::poll()?;
        #[cfg(target_arch = "wasm32")]
        {
            let pace = self.watcher && self.tx.len() > 64;
            let fast = self.baud >= 2_000_000;
            let (burst, gap) = if !pace {
                (0, 0)
            } else if fast {
                (256, 250)
            } else {
                (64, 1500)
            };
            self.port.frame(&self.tx, burst, gap, 100)?;
            Ok(())
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !self.watcher || self.tx.len() <= 64 {
                self.port.write_all(&self.tx)?;
                return Ok(());
            }
            let fast = self.baud >= 2_000_000;
            // Watcher CH342F measurements are retained in reports/hardware.json.
            // After a lost DATA acknowledgement, use the previously qualified margin.
            let (size, wire_percent) = match (fast, self.conservative) {
                (true, false) => (384, 85),
                (true, true) => (256, 100),
                (false, _) => (64, 100),
            };
            for burst in self.tx.chunks(size) {
                self.port.write_all(burst)?;
                let wait = Duration::from_nanos(
                    burst.len() as u64 * 100_000_000 * wire_percent / self.baud as u64,
                ) + Duration::from_micros(if fast { 250 } else { 1500 });
                if fast {
                    self.port.flush()?;
                }
                sleep(wait);
            }
            Ok(())
        }
    }
    pub(crate) fn raw_ack(&mut self, n: usize) -> Result<()> {
        self.send(&(n as u32).to_le_bytes())
    }
    pub(crate) fn packet(&mut self, until: Instant) -> Result<Vec<u8>> {
        let mut payload = Vec::new();
        let (mut started, mut escape) = (false, false);
        loop {
            ensure!(Instant::now() < until, error::TIMEOUT.failure());
            if self.pos == self.end {
                crate::monitor::poll()?;
                match self.port.read(&mut self.buffer) {
                    Ok(n) => {
                        self.pos = 0;
                        self.end = n;
                    }
                    Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::Interrupted) => {
                        continue
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            while self.pos < self.end {
                let b = self.buffer[self.pos];
                self.pos += 1;
                if b == 0xc0 {
                    ensure!(!escape, error::PROTOCOL.failure());
                    if started && !payload.is_empty() {
                        return Ok(payload);
                    }
                    started = true;
                    continue;
                }
                if !started {
                    continue;
                }
                if escape {
                    payload.push(match b {
                        0xdc => 0xc0,
                        0xdd => 0xdb,
                        _ => bail!(error::PROTOCOL.failure()),
                    });
                    escape = false;
                } else if b == 0xdb {
                    escape = true
                } else {
                    payload.push(b);
                }
                ensure!(payload.len() <= 131100, error::PROTOCOL.failure());
            }
        }
    }
    pub(crate) fn cmd(
        &mut self,
        op: u8,
        data: &[u8],
        sum: u8,
        timeout: Duration,
    ) -> Result<(u32, Vec<u8>)> {
        let len = u16::try_from(data.len())?;
        let mut packet = Vec::with_capacity(8 + data.len());
        packet.extend_from_slice(&[0, op]);
        packet.extend_from_slice(&len.to_le_bytes());
        packet.extend_from_slice(&[sum, 0, 0, 0]);
        packet.extend_from_slice(data);
        self.send(&packet)?;
        let until = Instant::now() + timeout;
        loop {
            let reply = self
                .packet(until)
                .with_context(|| format!("ESP opcode {op:#04x}"))?;
            if reply.len() < 8 || reply[..2] != [1, op] {
                continue;
            }
            return parse_reply(op, &reply, self.stub);
        }
    }
    pub(crate) fn ack(&mut self, op: u8, data: &[u8], sum: u8) -> Result<()> {
        self.cmd(op, data, sum, Duration::from_secs(5))?;
        Ok(())
    }
    pub(crate) fn sync(&mut self) -> Result<()> {
        let mut sync = vec![7, 7, 18, 32];
        sync.extend([0x55; 32]);
        let mut last = anyhow!("sync failed");
        // 303A:1001（USB Serial/JTAG，如 XIAO 1.47 / D1001）：
        // - 首次进下载：最多打一轮 UsbJtagSerialReset（对齐 esptool），再 SYNC。
        // - 写中重连 / 多段同会话：usb_jtag_enter=false，只 SYNC（no-reset），
        //   禁止再抖线，否则 USB_UART_CHIP_RESET → invalid_response / timeout。
        let (outer, sync_ms) = if self.on_chip_usb {
            (8usize, 500u64)
        } else {
            (5usize, 400u64)
        };
        for attempt in 0..outer {
            if self.on_chip_usb {
                if self.usb_jtag_enter && attempt == 0 {
                    // 必须与 esptool-js UsbJtagSerialReset 逐步一致（先前合并成 3 步会进不了下载）
                    // setRTS(0); setDTR(0); sleep 100
                    self.signals(false, false, 100)?;
                    // setDTR(1); setRTS(0); sleep 100
                    self.signals(true, false, 100)?;
                    // setRTS(1); setDTR(0); setRTS(1); sleep 100 — 中间不能合成一次 setSignals
                    self.signals(true, true, 0)?;
                    self.signals(false, true, 100)?;
                    // setRTS(0); setDTR(0)
                    self.signals(false, false, 0)?;
                    self.drain_boot_noise(300);
                    self.usb_jtag_enter = false;
                }
            } else {
                self.signals(false, true, 100)?;
                self.signals(true, false, 50)?;
                self.signals(false, false, 0)?;
            }
            self.pos = self.end;
            for _ in 0..5 {
                match self.cmd(8, &sync, 0, Duration::from_millis(sync_ms)) {
                    Ok(_) => return Ok(()),
                    Err(e) if error::cancelled(&e) => return Err(e),
                    Err(e) => last = e,
                }
            }
        }
        Err(last.context("ROM sync"))
    }

    /// 复位后丢掉 ROM 启动日志，避免 SYNC 读到 ASCII → invalid_response / timeout
    fn drain_boot_noise(&mut self, ms: u64) {
        let until = Instant::now() + Duration::from_millis(ms);
        self.pos = self.end;
        while Instant::now() < until {
            match self.port.read(&mut self.buffer) {
                Ok(n) if n > 0 => {
                    self.pos = 0;
                    self.end = 0;
                }
                Ok(_) => sleep(Duration::from_millis(10)),
                Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::Interrupted) => {
                    sleep(Duration::from_millis(10))
                }
                Err(_) => break,
            }
        }
        self.pos = self.end;
    }
}
/// The pinned v2.0.0 stub rejects a compressed DATA checksum before scheduling decompression.
#[derive(Debug)]
pub(crate) struct RejectedChecksum;
impl std::fmt::Display for RejectedChecksum {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FLASH_DEFL_DATA checksum rejected before programming (C1/00)")
    }
}
impl std::error::Error for RejectedChecksum {}
#[derive(Debug)]
pub(crate) struct RamChecksum;
impl std::fmt::Display for RamChecksum {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ROM RAM DATA checksum rejected (01/07)")
    }
}
impl std::error::Error for RamChecksum {}
fn parse_reply(op: u8, reply: &[u8], stub: bool) -> Result<(u32, Vec<u8>)> {
    ensure!(reply.len() >= 8, error::PROTOCOL.failure());
    let n = u16::from_le_bytes([reply[2], reply[3]]) as usize;
    let payload = match op {
        0x14 if !stub && matches!(n, 14 | 16) => 12,
        0x14 => 20,
        0x13 => 16,
        _ => 0,
    };
    ensure!(
        reply.len() == n + 8 && (n == payload + 2 || (!stub && n == payload + 4)),
        error::PROTOCOL.failure()
    );
    if !stub && op == 7 && reply[8..10] == [1, 7] {
        return Err(RamChecksum.into());
    }
    if stub && op == 0x11 && reply[8 + payload..] == [0xc1, 0x00] {
        return Err(RejectedChecksum.into());
    }
    if reply[8 + payload] != 0 {
        let mut failure = error::REJECTED.failure();
        failure.message = format!(
            "Device rejected opcode {op:#04x}, status {:02x}/{:02x}",
            reply[8 + payload],
            reply[9 + payload]
        );
        return Err(failure.into());
    }
    Ok((
        u32::from_le_bytes(reply[4..8].try_into()?),
        reply[8..8 + payload].to_vec(),
    ))
}
#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    proptest! {#[test]fn slip_round_trip(bytes in proptest::collection::vec(any::<u8>(),0..5000)){let mut output=Vec::new();slip(&bytes,&mut output);let mut it=output[1..output.len()-1].iter().copied();let mut got=Vec::new();while let Some(b)=it.next(){got.push(if b==219{match it.next(){Some(220)=>192,Some(221)=>219,_=>panic!("bad escape")}}else{b});}prop_assert_eq!(got,bytes);}}
    #[test]
    fn only_rom_ram_data_checksum_qualifies_for_stub_reload() {
        let rom = [1, 7, 4, 0, 0, 0, 0, 0, 1, 7, 0, 0];
        assert!(parse_reply(7, &rom, false).unwrap_err().is::<RamChecksum>());
        assert!(!parse_reply(7, &rom, true).unwrap_err().is::<RamChecksum>());
        assert!(!parse_reply(0x11, &rom, false)
            .unwrap_err()
            .is::<RamChecksum>());
    }
    #[test]
    fn rejects_forged_length_or_error() {
        assert!(parse_reply(9, &[1, 9, 2, 0, 0, 0, 0, 0, 0], true).is_err());
        assert!(parse_reply(9, &[1, 9, 2, 0, 0, 0, 0, 0, 1, 7], true).is_err());
    }
}

#[cfg(all(test, unix))]
#[path = "../tests/support/stream.rs"]
mod stream_tests;
