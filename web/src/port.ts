import {hostFailure} from './errors.js';
const owners = new WeakSet<SerialPort>();
export function claim(port: SerialPort) {
  if (owners.has(port)) throw hostFailure('transport.busy','connect','Port already in use');
  owners.add(port);
}
export function release(port: SerialPort) { owners.delete(port); }

/**
 * 判断 port.open() 的失败是不是「串口已被占用」。
 *
 * Web Serial 只给 DOMException 名称，不给系统错误码：
 * - InvalidStateError：本页面已经打开过这个口（上一次烧录没关、别的模块占着）。
 * - NetworkError：系统拒绝打开，最常见是别的程序（串口助手、IDE 串口监视器）占着。
 *   设备在选择后被拔掉也会走这里，但概率远低于被占用。
 * 只看异常名称，不解析 message，和 SDK 约定一致。
 *
 * @param cause port.open() 抛出的异常
 * @returns true 表示应报 transport.busy
 */
export function openBusy(cause: unknown): boolean {
  return cause instanceof DOMException && (cause.name === 'InvalidStateError' || cause.name === 'NetworkError');
}

/**
 * 判断一次已打开串口上的读写失败是不是「设备已经掉线」。
 *
 * 拔 USB 后浏览器常见三种信号：
 * - 读流结束，绑定层抛 `Serial port disconnected`
 * - 读写抛 `NetworkError`（设备句柄已经失效）
 * - `The device has been lost`
 *
 * `port.open()` 上的 `NetworkError` 仍按占用处理，不能算中途掉线：
 * 选口后立刻打开失败，更常见的是别的程序占着口。
 *
 * @param cause 读/写/关口抛出的异常
 * @returns true 表示应报 transport.disconnected
 */
export function isSerialDisconnect(cause: unknown): boolean {
  if (cause instanceof DOMException && cause.name === 'NetworkError') return true;
  if (!(cause instanceof Error)) return false;
  return /Serial port disconnected|The device has been lost|device has been lost|\bdevice lost\b/i.test(cause.message);
}
