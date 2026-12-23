//! Browser serial imports. The worker copies every borrowed buffer before the import returns.
use std::io::{self, Read, Write};

#[link(wasm_import_module = "mcu_serial")]
extern "C" {
    fn usb_id() -> u32;
    fn open_port(baud: u32) -> i32;
    fn drain_port() -> i32;
    fn close_port() -> i32;
    fn change_rate(baud: u32) -> i32;
    fn set_lines(dtr: u32, rts: u32) -> i32;
    fn receive(dst: *mut u8, capacity: usize) -> i32;
    fn transmit(src: *const u8, len: usize, burst: usize, gap_us: u32, wire_percent: u32) -> i32;
}
fn status(value: i32) -> io::Result<usize> {
    usize::try_from(value).map_err(|_| io::Error::other("Web Serial operation failed"))
}
pub fn usb() -> (u16, u16) {
    let id = unsafe { usb_id() };
    ((id >> 16) as u16, id as u16)
}
pub struct Port {
    /// true 时 Drop 不发 close_port：串口交给 JS 调用方继续用（Watcher 烧录后紧接着写参）。
    retained: bool,
}
impl Port {
    pub fn open(rate: u32) -> io::Result<Self> {
        status(unsafe { open_port(rate) })?;
        Ok(Self { retained: false })
    }
    /// 会话结束时保留串口不关；是否真正保留由 JS 侧按操作结果决定，失败时 JS 仍会关口。
    pub fn retain(&mut self) {
        self.retained = true;
    }
    pub fn set_baud_rate(&mut self, rate: u32) -> io::Result<()> {
        status(unsafe { change_rate(rate) })?;
        Ok(())
    }
    pub fn lines(&mut self, d: bool, r: bool) -> io::Result<()> {
        status(unsafe { set_lines(d as u32, r as u32) })?;
        Ok(())
    }
    pub fn frame(&mut self, bytes: &[u8], burst: usize, gap: u32, percent: u32) -> io::Result<()> {
        status(unsafe { transmit(bytes.as_ptr(), bytes.len(), burst, gap, percent) })?;
        Ok(())
    }
}
impl Read for Port {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        let n = status(unsafe { receive(dst.as_mut_ptr(), dst.len()) })?;
        if n > dst.len() {
            return Err(io::Error::other("invalid host read count"));
        }
        Ok(n)
    }
}
impl Write for Port {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.frame(bytes, 0, 0, 100)?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        status(unsafe { drain_port() })?;
        Ok(())
    }
}
impl Drop for Port {
    fn drop(&mut self) {
        if self.retained {
            return;
        }
        unsafe { close_port() };
    }
}
