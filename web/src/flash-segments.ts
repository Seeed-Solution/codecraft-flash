import {hostFailure} from './errors.js';
import {imageSha256, segmentImageOk} from './factory.js';
import {
  flashSegmentsCore,
  type FlashOptions,
  type FlashResult,
} from './esp-rom.js';
import {estimateFlashDuration, type FlashDurationEstimate} from './estimate.js';
import {buildPlan, withResolvedVariant, type Manifest, type ProgrammingBaud} from './plan.js';
import {espProfile, resolveBoardVariant, type TargetID} from './targets.js';

export interface FlashSegmentInput {
  /** 芯片绝对写入地址（须 4KiB 对齐） */
  address: number;
  /** 段数据；与 sha256+sizeBytes 二选一（有 data 时优先） */
  data?: Uint8Array;
  sha256?: string;
  sizeBytes?: number;
}

export interface FlashSegmentsRequest {
  target: TargetID;
  /**
   * 板型变体（如 Indicator 的 dx/gx）。可选：有 variants 的 target 缺省补 defaultBoardVariant（优先 gx）。
   * 写入每段 manifest，避免 Muse flashSegments prepare 因缺 variant 失败。
   */
  variant?: string;
  baud?: ProgrammingBaud;
  segments: FlashSegmentInput[];
  /** 整片擦除：本 API 不支持，传入 true 会拒绝（请走设备 full_flash 产品路径） */
  eraseChip?: boolean;
  /**
   * 全部段写完后是否 hard_reset。
   * 默认 true（含片上 USB-JTAG / XIAO 1.47）：走芯片 WDT 复位，避免停在下载态黑屏。
   * Hub 若需写完先写 token 再自行复位，可显式传 false。
   */
  afterReset?: boolean;
}

/**
 * 解析 flashSegments 写完是否复位。
 * 默认 true：含 303A:1001，避免 Muse 多段成功后设备停在下载态需拔插。
 * 仅当调用方显式传 afterReset 时覆盖。
 *
 * @param requestAfterReset 请求里的 afterReset（可缺省）
 * @returns 是否在全部段写完后 hard_reset
 */
export function resolveFlashSegmentsAfterReset(
  requestAfterReset: boolean | undefined,
): boolean {
  return requestAfterReset !== undefined ? requestAfterReset : true;
}

export interface FlashSegmentsResult {
  results: FlashResult[];
  totalBytes: number;
  estimate: FlashDurationEstimate;
  /** 整次同会话墙钟耗时（毫秒），来自 WASM */
  elapsedMs?: number;
}

/**
 * 同端口按顺序写入多段（Muse / E100x 全量等）。
 * **同会话**：只 connect 一次，段间不复位、不关口；避免 USB Serial/JTAG
 * （303A:1001）每段重连触发 USB_UART_CHIP_RESET → transport.timeout。
 */
export async function flashSegments(
  port: SerialPort,
  request: FlashSegmentsRequest,
  opts: FlashOptions = {},
): Promise<FlashSegmentsResult> {
  if (request.eraseChip) {
    throw hostFailure(
      'manifest.invalid',
      'prepare',
      'flashSegments does not support eraseChip; use the product full_flash path',
    );
  }
  if (!Array.isArray(request.segments) || request.segments.length === 0) {
    throw hostFailure('manifest.invalid', 'prepare', 'flashSegments requires at least one segment');
  }
  const profile = espProfile(request.target);
  // 先解析 variant 再拼段：Indicator Muse 等必须写入每段 manifest，否则 WASM/buildPlan 仍会拒。
  const variant = resolveBoardVariant(profile, request.variant);
  const portInfo = typeof port.getInfo === 'function' ? port.getInfo() : undefined;
  const usbJtag =
    Number(portInfo?.usbVendorId) === 0x303a && Number(portInfo?.usbProductId) === 0x1001;
  // 片上 USB-JTAG / XIAO 1.47：忽略 Hub 仍可能传入的 921600（与 rust connect 限速一致）
  const baud = (
    usbJtag || request.target === 'esp-idf/xiao-s3-147'
      ? 115200
      : (request.baud ?? profile.defaultBaud)
  ) as ProgrammingBaud;
  const prepared: {manifest: Manifest; data: Uint8Array}[] = [];
  let totalBytes = 0;
  for (const [i, seg] of request.segments.entries()) {
    if (!Number.isSafeInteger(seg.address) || seg.address < 0 || seg.address % 4096 !== 0) {
      throw hostFailure('manifest.invalid', 'prepare', `segment[${i}] address must be 4KiB-aligned`);
    }
    let data: Uint8Array;
    let sha256: string;
    if (seg.data) {
      data = seg.data;
      sha256 = seg.sha256 ?? (await imageSha256(data as Uint8Array<ArrayBuffer>));
      if (seg.sizeBytes !== undefined && seg.sizeBytes !== data.length) {
        throw hostFailure('image.size_mismatch', 'prepare', `segment[${i}] sizeBytes mismatch`);
      }
      if (seg.sha256 && seg.sha256 !== sha256) {
        throw hostFailure('image.sha256_mismatch', 'prepare', `segment[${i}] sha256 mismatch`);
      }
    } else {
      throw hostFailure(
        'manifest.invalid',
        'prepare',
        `segment[${i}] requires data bytes (sha256+sizeBytes-only planning is not executable)`,
      );
    }
    // Muse 多段不是厂测合并包：用 selected-ranges 写整段文件，避免 @0 boot 被当成 full-image
    // 去跑 hasFactoryLayout（否则 boot 单段必然 image.invalid）。
    // ranges 是 BIN 内偏移；整段即为 {offset:0,length:size}，address 才是芯片起始地址。
    const manifest = withResolvedVariant({
      version: 1,
      target: request.target,
      ...(variant ? {variant} : {}),
      format: profile.format,
      address: seg.address,
      sizeBytes: data.length,
      sha256,
      baud,
      writePolicy: 'selected-ranges',
      erasePolicy: 'touched-sectors',
      ranges: [{offset: 0, length: data.length}],
    });
    // 提前 buildPlan，非法地址/越界在连口前失败。
    buildPlan(manifest);
    // 应用段必须是完整 ESP 镜像。截断文件仍可能带 0xE9 头，写完 MD5 也会一致。
    if (!segmentImageOk(data, seg.address, profile.chipId, profile.bootOffset))
      throw hostFailure('image.factory_layout_mismatch', 'prepare', `segment[${i}] is not a valid bootloader, partition table or application image`);
    prepared.push({manifest, data});
    totalBytes += data.length;
  }
  const estimate = estimateFlashDuration({totalBytes, baud});

  // 拼成单一镜像缓冲，一次 WASM 会话写完（段间不复位）。
  const blob = new Uint8Array(totalBytes);
  const layout: {manifest: Manifest; offset: number; length: number}[] = [];
  let cursor = 0;
  for (const item of prepared) {
    blob.set(item.data, cursor);
    layout.push({manifest: item.manifest, offset: cursor, length: item.data.length});
    cursor += item.data.length;
  }

  // 默认写完 hard_reset（含 USB-JTAG）：S3 等走 WDT，避免停下载态黑屏；Hub 可显式 false。
  const afterReset = resolveFlashSegmentsAfterReset(request.afterReset);
  const core = await flashSegmentsCore(
    port,
    {segments: layout, afterReset, writeBlockBytes: opts.writeBlockBytes},
    blob,
    opts,
  );

  return {
    results: Array.isArray(core.results) ? core.results : [],
    totalBytes,
    estimate,
    ...(typeof core.elapsedMs === 'number' && core.elapsedMs > 0
      ? {elapsedMs: Math.round(core.elapsedMs)}
      : {}),
  };
}
