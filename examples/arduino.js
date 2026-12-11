import {
  inspectArduino,
  requestArduinoPort,
  flashArduino
} from '@seeed-studio/codecraft-flash';
const el = (id) => document.getElementById(id);
let image, controller, resume;
function controls() {
  for (const id of ['file', 'board']) el(id).disabled = !!controller;
  el('inspect').disabled = !!controller || !el('file').files.length;
  el('flash').disabled = !!controller || !image;
  el('cancel').disabled = !controller;
  el('reselect').hidden = !resume;
}
function clear() {
  image = undefined;
  el('summary').textContent = '';
  el('logs').textContent = '';
  el('progress').value = 0;
  el('status').textContent = '等待校验应用固件';
  controls();
}
function boardChanged() {
  const wio = el('board').value === 'arduino/wio-terminal';
  el('file').value = '';
  el('file').accept = wio ? '.bin' : '.hex';
  el('guide').textContent = wio
    ? '选择编译得到的 .ino.bin。运行中的 Wio 会切换到 bootloader；也可先连续拨动两次复位开关，再选择下载串口。'
    : '选择应用 .ino.hex。请核对实际连接的是 Grove Beginner Kit，烧录会覆盖当前应用。';
  clear();
}
function failure(e) {
  el('status').textContent = (e.code ? e.code + ' · ' : '') + e.message;
}
el('board').onchange = boardChanged;
el('file').onchange = clear;
el('cancel').onclick = () => controller?.abort();
el('inspect').onclick = async () => {
  clear();
  controller = new AbortController();
  controls();
  try {
    const bytes = new Uint8Array(await el('file').files[0].arrayBuffer());
    const p = await inspectArduino(el('board').value, bytes, {
      signal: controller.signal
    });
    image = bytes;
    el('summary').textContent =
      p.chip +
      ' · 应用 ' +
      p.firmwareBytes +
      ' B · 起始地址 0x' +
      p.address.toString(16) +
      ' · SHA-256 ' +
      p.sha256;
    el('status').textContent = '固件通过校验';
  } catch (e) {
    failure(e);
  } finally {
    controller = undefined;
    controls();
  }
};
function onBootloaderPort(select) {
  el('status').textContent =
    '设备正在重新枚举。请在下载串口出现后，再次选择同一台 Wio。';
  return new Promise((resolve, reject) => {
    resume = async () => {
      resume = undefined;
      controls();
      try {
        resolve(await select());
      } catch (e) {
        reject(e);
      }
    };
    controls();
  });
}
el('reselect').onclick = () => resume?.();
el('flash').onclick = async () => {
  controller = new AbortController();
  controls();
  el('logs').textContent = '';
  el('progress').value = 0;
  try {
    const board = el('board').value;
    const port = await requestArduinoPort(board);
    const r = await flashArduino(port, board, image, {
      signal: controller.signal,
      onBootloaderPort,
      onLog: (e) => (el('logs').textContent += JSON.stringify(e) + '\n'),
      onProgress: (p) => {
        el('status').textContent =
          p.stage + ' · ' + p.stageBytes + '/' + p.totalBytes + ' B';
        el('progress').value = p.percent;
      }
    });
    el('status').textContent =
      '读回校验通过，已请求复位。写入 ' +
      r.programmedBytes +
      ' B，写入 ' +
      r.writeMs +
      ' ms，校验 ' +
      r.verifyMs +
      ' ms，总耗时 ' +
      r.elapsedMs +
      ' ms。';
  } catch (e) {
    failure(e);
  } finally {
    controller = undefined;
    resume = undefined;
    controls();
  }
};
boardChanged();
