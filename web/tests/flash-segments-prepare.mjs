/**
 * Muse 多段 prepare：@0 boot 不得按厂测 full-image layout 拒绝；只验对齐/size/sha。
 */
import test from 'node:test';
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {
  buildPlan,
  verifyArtifact,
  withResolvedVariant,
  espProfile,
  flashSegments,
  resolveFlashSegmentsAfterReset,
  targets,
} from '../dist/index.js';
import {device, BrowserWorker} from './fixtures/rom-fixture.mjs';

globalThis.Worker = BrowserWorker;

const E1001 = 'esp-idf/reterminal-e1001';
const INDICATOR = 'esp-idf/sensecap-indicator';
const XIAO147 = 'esp-idf/xiao-s3-147';
/** 片上 USB Serial/JTAG（XIAO 1.47 / D1001） */
const USB_JTAG = {usbVendorId: 0x303a, usbProductId: 0x1001};

function sha256Hex(bytes) {
  return createHash('sha256').update(bytes).digest('hex');
}

/**
 * 构造一份带段表和 checksum 的最小 ESP 镜像。
 * 只填 0xE9 头已经不够：插件会拒绝截断或 checksum 对不上的文件。
 */
function espImage(size, chipId = 9) {
  const payload = 16;
  const bytes = [];
  const header = new Uint8Array(24);
  header[0] = 0xe9;
  header[1] = 1;
  header[12] = chipId & 0xff;
  header[13] = (chipId >> 8) & 0xff;
  bytes.push(...header);
  const seg = new Uint8Array(8);
  new DataView(seg.buffer).setUint32(4, payload, true);
  bytes.push(...seg);
  const data = new Uint8Array(payload);
  data.fill(0xa5);
  bytes.push(...data);
  let checksum = 0xef;
  for (const b of data) checksum ^= b;
  while (bytes.length % 16 !== 15) bytes.push(0);
  bytes.push(checksum);
  while (bytes.length < size) bytes.push(0xff);
  return Uint8Array.from(bytes);
}

/** 分区表魔数 AA 50。Muse 表在 0x10000，E100x 出厂表在 0x8000。 */
function partitionTable(size = 4096) {
  const bytes = new Uint8Array(Math.max(size, 32));
  bytes[0] = 0xaa;
  bytes[1] = 0x50;
  return bytes;
}

/** 与 flashSegments 相同的段 manifest 形状（selected-ranges 整段文件）。 */
function segmentManifest(target, address, data, variant) {
  const profile = espProfile(target);
  return withResolvedVariant({
    version: 1,
    target,
    ...(variant ? {variant} : {}),
    format: profile.format,
    address,
    sizeBytes: data.length,
    sha256: sha256Hex(data),
    baud: profile.defaultBaud,
    writePolicy: 'selected-ranges',
    erasePolicy: 'touched-sectors',
    ranges: [{offset: 0, length: data.length}],
  });
}

test('Muse 五段 prepare：@0 boot 用 selected-ranges 可通过 buildPlan/verifyArtifact', async () => {
  // boot 只需合法镜像头，不要求整包里同时带分区表。分区表和应用区仍要有对应头。
  const boot = espImage(4096);
  const table = partitionTable();
  const ota = new Uint8Array(8192);
  const phy = new Uint8Array(4096);
  const app = espImage(16384);

  const segments = [
    {address: 0x0, data: boot},
    {address: 0x8000, data: table},
    {address: 0xd000, data: ota},
    {address: 0xf000, data: phy},
    {address: 0x90000, data: app},
  ];

  for (const seg of segments) {
    const m = segmentManifest(E1001, seg.address, seg.data);
    assert.equal(m.writePolicy, 'selected-ranges');
    const plan = buildPlan(m);
    assert.equal(plan.address, seg.address);
    assert.equal(plan.writePolicy, 'selected-ranges');
    await verifyArtifact(plan, seg.data);
  }
});

test('address===0 + full-image 仍要求厂测 layout，且错误码为 factory_layout_mismatch', async () => {
  const bytes = new Uint8Array(4096);
  bytes[0] = 0x11;
  const profile = espProfile(E1001);
  const m = {
    version: 1,
    target: E1001,
    format: profile.format,
    address: 0,
    sizeBytes: bytes.length,
    sha256: sha256Hex(bytes),
    baud: profile.defaultBaud,
    writePolicy: 'full-image',
    erasePolicy: 'touched-sectors',
  };
  const plan = buildPlan(m);
  await assert.rejects(
    verifyArtifact(plan, bytes),
    (err) => err?.code === 'image.factory_layout_mismatch',
  );
});

test('verifyArtifact：size / sha256 分码', async () => {
  const bytes = new Uint8Array(4096);
  bytes[0] = 0x22;
  const profile = espProfile(E1001);
  const base = {
    version: 1,
    target: E1001,
    format: profile.format,
    address: 0x90000,
    sizeBytes: bytes.length,
    sha256: sha256Hex(bytes),
    baud: profile.defaultBaud,
    writePolicy: 'full-image',
    erasePolicy: 'touched-sectors',
  };
  await assert.rejects(
    verifyArtifact(buildPlan({...base, sizeBytes: 8192}), bytes),
    (err) => err?.code === 'image.size_mismatch',
  );
  await assert.rejects(
    verifyArtifact(buildPlan({...base, sha256: 'ab'.repeat(32)}), bytes),
    (err) => err?.code === 'image.sha256_mismatch',
  );
});

test('flashSegments：E1001 Muse 形请求 prepare 不因 layout 在连口前失败', async () => {
  const boot = espImage(4096);
  const app = espImage(8192);
  // 无真串口：非法 variant 仍同步拒；合法请求会卡在 open，但 prepare 拼装不得因 layout 抛 image.invalid。
  await assert.rejects(
    () =>
      flashSegments(
        /** @type {any} */ ({
          getInfo: () => ({usbVendorId: 0x1a86, usbProductId: 0x55d2}),
          open: async () => {
            throw new Error('open-not-available-in-unit-test');
          },
        }),
        {
          target: E1001,
          segments: [
            {address: 0x0, data: boot},
            {address: 0x90000, data: app},
          ],
        },
      ),
    (err) => {
      const msg = String(err?.message ?? err);
      // prepare 已过：失败应来自串口/open，而非 factory layout / image.invalid
      assert.equal(/factory layout|merged factory|image\.invalid/i.test(msg), false, msg);
      return true;
    },
  );
});

test('flashSegments：Indicator 缺 variant 时补 gx，且 @0 段不走厂测 layout', async () => {
  const boot = espImage(4096);
  const m = segmentManifest(INDICATOR, 0, boot);
  assert.equal(m.variant, 'gx');
  await verifyArtifact(buildPlan(m), boot);
});

test('resolveFlashSegmentsAfterReset：默认 true（含 USB-JTAG）；显式 false 可关', () => {
  // 黑屏根因曾是 USB-JTAG 默认跳过复位；缺省必须 hard_reset。
  assert.equal(resolveFlashSegmentsAfterReset(undefined), true);
  assert.equal(resolveFlashSegmentsAfterReset(true), true);
  assert.equal(resolveFlashSegmentsAfterReset(false), false);
});

test('flashSegments：303A:1001 默认走 reset，不出现 reset.skipped', async () => {
  const profile = targets.find((p) => p.id === XIAO147);
  assert.ok(profile, 'xiao-s3-147 target missing');
  const boot = espImage(4096);
  const app = espImage(8192);
  const fake = device(profile, (profile.physicalBytes ?? 16777216) / 1048576);
  // 模拟片上 USB-JTAG 口：旧逻辑会因此默认 afterReset=false → 黑屏
  fake.port.getInfo = () => ({...USB_JTAG});
  const logs = [];
  const result = await flashSegments(
    fake.port,
    {
      target: XIAO147,
      segments: [
        {address: 0x0, data: boot},
        {address: 0x10000, data: app},
      ],
    },
    {onLog: (e) => logs.push(e)},
  );
  assert.equal(result.results.length, 2);
  assert.equal(
    logs.some((e) => e.code === 'reset.skipped'),
    false,
    'USB-JTAG 默认不应跳过 hard_reset',
  );
  assert.equal(
    logs.some(
      (e) =>
        e.stage === 'reset' &&
        e.code === 'stage.started' &&
        /Reset the device/i.test(e.message),
    ),
    true,
    '应发出 reset stage（WDT hard_reset）',
  );
});

test('flashSegments：显式 afterReset:false 时仍可跳过复位（Hub 写 token）', async () => {
  const profile = targets.find((p) => p.id === XIAO147);
  assert.ok(profile, 'xiao-s3-147 target missing');
  const boot = espImage(4096);
  const app = espImage(4096);
  const fake = device(profile, (profile.physicalBytes ?? 16777216) / 1048576);
  fake.port.getInfo = () => ({...USB_JTAG});
  const logs = [];
  await flashSegments(
    fake.port,
    {
      target: XIAO147,
      afterReset: false,
      segments: [
        {address: 0x0, data: boot},
        {address: 0x10000, data: app},
      ],
    },
    {onLog: (e) => logs.push(e)},
  );
  assert.equal(
    logs.some((e) => e.code === 'reset.skipped'),
    true,
    '显式 afterReset:false 必须跳过复位',
  );
});

test('flashSegments：E1001 应用区写入非 ESP 镜像时 prepare 拒绝，且不打开串口', async () => {
  // APPLICA-53：809 字节垃圾文件没有 0xE9 头。MD5 对上也会写成功，所以必须在连口前失败。
  const boot = espImage(4096);
  const table = partitionTable();
  const junk = new Uint8Array(809);
  junk.fill(0x5a);
  let opened = false;
  await assert.rejects(
    () =>
      flashSegments(
        /** @type {any} */ ({
          getInfo: () => ({usbVendorId: 0x1a86, usbProductId: 0x55d2}),
          open: async () => {
            opened = true;
            throw new Error('open-should-not-run');
          },
        }),
        {
          target: E1001,
          segments: [
            {address: 0x0, data: boot},
            {address: 0x8000, data: table},
            {address: 0x90000, data: junk},
          ],
        },
      ),
    (err) => err?.code === 'image.factory_layout_mismatch',
  );
  assert.equal(opened, false);
});

test('verifyArtifact：合法应用镜像、分区表、ota 数据段分别放行', async () => {
  const app = espImage(4096);
  await verifyArtifact(buildPlan(segmentManifest(E1001, 0x90000, app)), app);

  const table = partitionTable();
  await verifyArtifact(buildPlan(segmentManifest(E1001, 0x8000, table)), table);

  // Muse 分区表也在 0x10000，和厂测应用共用这个地址
  await verifyArtifact(buildPlan(segmentManifest(E1001, 0x10000, table)), table);
  await verifyArtifact(buildPlan(segmentManifest(E1001, 0x10000, app)), app);

  const ota = new Uint8Array(4096);
  ota[0] = 0x01;
  await verifyArtifact(buildPlan(segmentManifest(E1001, 0x17000, ota)), ota);
});

test('verifyArtifact：应用区 chip id 不匹配时拒绝', async () => {
  const wrongChip = espImage(4096, 5);
  await assert.rejects(
    verifyArtifact(buildPlan(segmentManifest(E1001, 0x90000, wrongChip)), wrongChip),
    (err) => err?.code === 'image.factory_layout_mismatch',
  );
});

test('flashSegments：E1001 截断应用镜像在连口前拒绝', async () => {
  // APPLICA-53：Arduino bin 被截断后仍保留 0xE9 头。只看头会写成功，MD5 也会对上。
  const boot = espImage(4096);
  const table = partitionTable();
  const truncated = espImage(4096).slice(0, 40);
  truncated[0] = 0xe9;
  truncated[12] = 9;
  let opened = false;
  await assert.rejects(
    () =>
      flashSegments(
        /** @type {any} */ ({
          getInfo: () => ({usbVendorId: 0x1a86, usbProductId: 0x55d2}),
          open: async () => {
            opened = true;
            throw new Error('open-should-not-run');
          },
        }),
        {
          target: E1001,
          segments: [
            {address: 0x0, data: boot},
            {address: 0x8000, data: table},
            {address: 0x90000, data: truncated},
          ],
        },
      ),
    (err) => err?.code === 'image.factory_layout_mismatch',
  );
  assert.equal(opened, false);
});
