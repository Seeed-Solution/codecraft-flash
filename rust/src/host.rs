//! One qualified port per operation. The wire protocol is shared across transports.
use crate::error;
use crate::plan::Profile;
use anyhow::{ensure, Context, Result};

#[cfg(not(target_arch = "wasm32"))]
pub(crate) type Port = Box<dyn serialport::SerialPort>;
#[cfg(target_arch = "wasm32")]
pub(crate) type Port = mcu_browser_port::Port;

pub(crate) fn open(path: &str, profile: &Profile, rate: u32) -> Result<(Port, (u16, u16))> {
    let usb = usb_identity(path)?.0;
    if let Some(u) = &profile.usb {
        ensure!(
            usb == (u.usb_vendor_id, u.usb_product_id),
            error::BRIDGE.failure()
        );
    }
    Ok((open_serial(path, rate)?, usb))
}
pub(crate) fn usb_identity(path: &str) -> Result<((u16, u16), Option<String>)> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        Ok(serialport::available_ports()?
            .into_iter()
            .find(|p| p.port_name == path)
            .and_then(|p| match p.port_type {
                serialport::SerialPortType::UsbPort(u) => Some(((u.vid, u.pid), u.serial_number)),
                _ => None,
            })
            .unwrap_or_default())
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = path;
        Ok((mcu_browser_port::usb(), None))
    }
}
pub(crate) fn open_serial(path: &str, rate: u32) -> Result<Port> {
    #[cfg(not(target_arch = "wasm32"))]
    let port = serialport::new(path, rate)
        .dtr_on_open(false)
        .timeout(std::time::Duration::from_millis(150))
        .open()
        .with_context(|| error::PORT_OPEN.failure())?;
    #[cfg(target_arch = "wasm32")]
    let port = {
        let _ = path;
        Port::open(rate).with_context(|| error::PORT_OPEN.failure())?
    };
    Ok(port)
}
/// 本次操作结束时不关闭串口，由调用方接管（浏览器里是同一个 SerialPort，调用方写参后再关）。
///
/// 原生端每次 SDK 调用都独占一个文件句柄，调用结束不关会泄漏句柄，所以原生端忽略该请求。
pub(crate) fn retain(port: &mut Port) {
    #[cfg(target_arch = "wasm32")]
    port.retain();
    #[cfg(not(target_arch = "wasm32"))]
    let _ = port;
}
pub(crate) fn lines(port: &mut Port, d: bool, r: bool) -> Result<()> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        port.write_data_terminal_ready(d)?;
        port.write_request_to_send(r)?;
    }
    #[cfg(target_arch = "wasm32")]
    port.lines(d, r)?;
    Ok(())
}
