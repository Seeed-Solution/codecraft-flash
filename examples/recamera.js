import {FlashError, installReCameraApp} from '@seeed-studio/codecraft-flash';

const app = document.querySelector('#package');
const signature = document.querySelector('#signature');
const form = document.querySelector('#files');
const install = document.querySelector('#install');
const progress = document.querySelector('#progress');
const status = document.querySelector('#status');
const supported = !!navigator.usb;

const messages = {
  'recamera.invalid_package': '请选择有效的 reCamera Pro .tar.gz 应用包。',
  'recamera.invalid_signature': '请选择内容有效且文件名匹配的 .tar.gz.sig 文件。',
  'recamera.selection_cancelled': '未选择设备。可以再次点击选择。',
  'recamera.device_busy': 'USB ADB 正被占用。请退出使用该设备的本机 ADB 客户端后重试。',
  'recamera.connect_failed': 'USB 连接失败。请检查数据线、ADB 开关和设备授权。',
  'recamera.staging_failed': '无法在设备上创建暂存目录。',
  'recamera.stage_failed': '无法在设备上创建暂存目录。',
  'recamera.upload_failed': '应用传输失败。请检查 USB 连接和设备存储空间。',
  'recamera.signature_rejected': '设备验签失败。请确认设备已登记签名者的公钥，并确认 .sig 对应当前应用包。',
  'recamera.install_rejected': 'AppMgr 拒绝安装。请检查应用包与固件是否兼容，以及设备上是否已安装更新版本。',
  'recamera.install_status_unknown': '未收到安装结果。请先在设备上查看应用状态，再决定是否重试。',
};

function showStatus(message, failed = false) {
  status.textContent = message;
  status.toggleAttribute('data-error', failed);
}

function validateSelection() {
  install.disabled = true;
  if (!supported) {
    showStatus('请使用支持 WebUSB 的 Chrome，并通过 HTTPS 或本机地址打开页面。', true);
    return;
  }
  const bundle = app.files[0];
  const sidecar = signature.files[0];
  if (!bundle || !sidecar) {
    showStatus('选择应用包及其同名的 .sig 文件。');
  } else if (!bundle.name.endsWith('.tar.gz') || sidecar.name !== bundle.name + '.sig') {
    showStatus('签名文件名需要与应用包一致，末尾再加 .sig。', true);
  } else {
    showStatus('文件已就绪。');
    install.disabled = false;
  }
}

form.addEventListener('change', validateSelection);
validateSelection();
install.addEventListener('click', async () => {
  form.disabled = true;
  progress.hidden = true;
  try {
    const result = await installReCameraApp(app.files[0], signature.files[0], {
      onProgress(event) {
        if (event.stage === 'connect') showStatus('正在连接 reCamera Pro…');
        if (event.stage === 'upload') {
          progress.hidden = false;
          progress.max = event.totalBytes;
          progress.value = event.uploadedBytes;
          showStatus('正在通过 USB 传输签名应用…');
        }
        if (event.stage === 'install') showStatus('设备正在验签并安装…');
      },
    });
    const detail = result.restarted ? '应用已重启。' : '';
    const warning = result.cleanupWarning ? '设备暂存文件或 USB 连接可能需要清理。' : '';
    showStatus(`${result.appId} ${result.version} 已安装。${detail}${warning}`);
  } catch (error) {
    const message = error instanceof FlashError ? messages[error.code] ?? error.message : '安装失败。';
    showStatus(message, true);
  } finally {
    form.disabled = false;
  }
});
