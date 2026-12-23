import {hostFailure, invalidManifest} from './errors.js';
import {hasFactoryLayout,imageSha256,segmentImageOk} from './factory.js';
import {espProfile, resolveBoardVariant, type EspProfile, type TargetID} from './targets.js';
export type ProgrammingBaud = EspProfile['bauds'][number];
export interface Region { offset: number; length: number }
/**
 * 烧录后应用配置表单项；未知键由 object() 白名单拒绝。
 * tooltip：Hub 展示文案；max_bytes/minimum/maximum：硬件 app-config 约束（与 Go/Rust/CLI 透传对齐）。
 */
export interface Field {
  key: string; name: string; type: 'string' | 'integer';
  required?: boolean; secret?: boolean; default?: string | number; tooltip?: string;
  max_bytes?: number; minimum?: number; maximum?: number;
}
export type SerialJsonProtocol = 'serial-json-v1' | 'serial-json-v2';
export interface Provision { protocol: SerialJsonProtocol; app_id: string; schema_version: number; baud_rate: number }
export interface Manifest {
  version: 1; target: TargetID; variant?: string; format: EspProfile['format'];
  address: number; sizeBytes: number; sha256: string; baud: ProgrammingBaud;
  writePolicy: 'full-image' | 'selected-ranges' | 'quick-upgrade'; erasePolicy: 'touched-sectors';
  upgradeRanges?: Region[]; ranges?: Region[]; rangeBytes?: number; blockBytes?: number; maxRetries?: number;
  post_flash_config?: Provision; precheck_fields?: Field[];
}
const sector = 4096;
const allowed = ['version','target','variant','format','address','sizeBytes','sha256','baud','writePolicy','erasePolicy','upgradeRanges','ranges','rangeBytes','blockBytes','maxRetries','post_flash_config','precheck_fields'];
function object(v: unknown, keys: readonly string[]) {
  if (!v || typeof v !== 'object' || Array.isArray(v) || Object.keys(v).some(k => !keys.includes(k))) throw invalidManifest('Unknown or invalid field');
}
function integer(v: unknown, min: number, max: number): v is number {
  return Number.isSafeInteger(v) && Number(v) >= min && Number(v) <= max;
}
function checkProvision(p: Provision | undefined, fields: Field[] | undefined) {
  if (p === undefined && fields === undefined) return;
  object(p,['protocol','app_id','schema_version','baud_rate']);
  // v1 留给 Muse 存量；当前 CodeCraft 固件走 serial-json-v2，握手时必须原样带回。
  if (!p || (p.protocol !== 'serial-json-v1' && p.protocol !== 'serial-json-v2') || typeof p.app_id !== 'string' || !/^[\w.-]{1,96}$/.test(p.app_id) ||
      !integer(p.schema_version,1,65535) || !integer(p.baud_rate,9600,921600) || !Array.isArray(fields) || !fields.length || fields.length>64)
    throw invalidManifest('Invalid application configuration declaration');
  const seen = new Set<string>();
  for (const f of fields) {
    // tooltip / max_bytes / minimum / maximum 为可选；其它未知键仍拒绝，与 deny_unknown_fields 对齐
    object(f,['key','name','type','required','secret','default','tooltip','max_bytes','minimum','maximum']);
    if (typeof f.key !== 'string' || !/^[a-zA-Z][a-zA-Z0-9_]{0,63}$/.test(f.key) || ['constructor','prototype','__proto__'].includes(f.key) || seen.has(f.key) ||
        typeof f.name !== 'string' || !f.name.trim() || !['string','integer'].includes(f.type) ||
        [f.required,f.secret].some(v => v !== undefined && typeof v !== 'boolean') ||
        (f.tooltip !== undefined && typeof f.tooltip !== 'string') ||
        [f.max_bytes,f.minimum,f.maximum].some(v => v !== undefined && !Number.isSafeInteger(v)) ||
        (f.default !== undefined && (f.secret || (f.type === 'integer' ? !Number.isSafeInteger(f.default) : typeof f.default !== 'string'))))
      throw invalidManifest('Invalid or duplicate application field');
    seen.add(f.key);
  }
}
export function buildPlan(input: unknown) {
  object(input,allowed);
  const m = input as Manifest;
  const profile = espProfile(m.target);
  // Indicator 等有 variants 的板：缺省补 gx（或列表首项）；非法值仍拒绝。variants=[] 的板不得带 variant。
  const variant = resolveBoardVariant(profile, m.variant);
  if (m.version !== 1 || m.format !== profile.format) throw invalidManifest('Unsupported target or image format');
  if (m.erasePolicy !== 'touched-sectors') throw invalidManifest('Unsupported erase policy');
  // address=0：厂测合并包；address≠0：应用/分区小包，须 4KiB 对齐且不越出板型布局。
  if (!Number.isSafeInteger(m.address) || m.address < 0) throw invalidManifest('Invalid flash address');
  // 「镜像超出板型布局」是设备放不下（flash.capacity_mismatch），不是安装包损坏（manifest.invalid）。
  // Hub 会把这两个码映射成不同文案，混用会让用户看到「安装包不完整」的误导提示。
  // 因此只记录 oversize，等其它字段都校验通过后在函数末尾再抛；其它字段本身非法时仍报 manifest.invalid。
  let oversize = false;
  if (m.address === 0) {
    if (Number.isSafeInteger(m.sizeBytes) && m.sizeBytes > profile.layoutBytes) oversize = true;
    else if (!integer(m.sizeBytes,24,profile.layoutBytes)) throw invalidManifest('Invalid image size or SHA-256');
  } else {
    if (m.address % sector !== 0) throw invalidManifest('Non-zero flash address must be sector-aligned and inside the layout');
    if (Number.isSafeInteger(m.sizeBytes) && m.sizeBytes >= 1 && m.sizeBytes > profile.layoutBytes - m.address) oversize = true;
    else if (!integer(m.sizeBytes,1,profile.layoutBytes - m.address))
      throw invalidManifest('Non-zero flash address must be sector-aligned and inside the layout');
  }
  if (m.address !== 0 && m.writePolicy === 'quick-upgrade') throw invalidManifest('quick-upgrade requires address 0');
  if (!(profile.bauds as readonly number[]).includes(m.baud)) throw invalidManifest('Unsupported baud rate');
  if (typeof m.sha256 !== 'string' || m.sha256.length !== 64 || !/^[a-f0-9]{64}$/.test(m.sha256)) throw invalidManifest('Invalid image size or SHA-256');
  checkProvision(m.post_flash_config,m.precheck_fields);
  const rangeBytes = m.rangeBytes === undefined ? 262144 : m.rangeBytes;
  const blockBytes = m.blockBytes === undefined ? 4096 : m.blockBytes;
  const maxRetries = m.maxRetries === undefined ? 2 : m.maxRetries;
  if (![65536,131072,262144,524288].includes(rangeBytes) || ![1024,2048,4096].includes(blockBytes) || !integer(maxRetries,0,3)) throw invalidManifest('Unsupported transport settings');
  if (m.upgradeRanges !== undefined) {
    if (!Array.isArray(m.upgradeRanges) || !m.upgradeRanges.length || m.upgradeRanges.length > 256) throw invalidManifest('Invalid upgrade range count');
    let end = 0;
    for (const r of m.upgradeRanges) {
      object(r,['offset','length']);
      if (!integer(r.offset,end,m.sizeBytes-1) || r.offset % sector || !integer(r.length,sector,m.sizeBytes-r.offset) || r.length % sector) throw invalidManifest('Invalid upgrade sector range');
      end = r.offset + r.length;
    }
  }
  let regions: Region[];
  if (m.writePolicy === 'full-image' && m.ranges === undefined) regions=[{offset:0,length:m.sizeBytes}];
  else if (m.writePolicy === 'quick-upgrade' && m.ranges === undefined && m.upgradeRanges) regions=m.upgradeRanges;
  else if (m.writePolicy === 'selected-ranges' && Array.isArray(m.ranges) && m.ranges.length && m.ranges.length<=256) regions=m.ranges;
  else throw invalidManifest('Write policy and regions disagree');
  let previousEnd = 0;
  const ranges = regions.map(r => {
    object(r,['offset','length']);
    const end = r.offset + r.length;
    if (!integer(r.offset,0,m.sizeBytes-1) || !integer(r.length,1,m.sizeBytes) || r.offset % sector ||
        r.offset < previousEnd || end > m.sizeBytes || (end !== m.sizeBytes && end % sector))
      throw invalidManifest('Ranges must be ordered, disjoint, sector aligned and inside the BIN');
    previousEnd = end;
    return { offset:r.offset, length:r.length, eraseEnd:Math.ceil(end/sector)*sector };
  });
  // 其它字段全部合法，唯独镜像超出板型布局：此时才返回容量不足，供 Hub 展示「设备存储空间不足」。
  if (oversize)
    throw hostFailure('flash.capacity_mismatch','prepare',`Image (${m.sizeBytes} bytes at ${m.address}) exceeds the ${profile.layoutBytes}-byte flash layout of ${m.target}`);
  return {target:m.target, ...(variant ? {variant} : {}), address:m.address, sizeBytes:m.sizeBytes, baud:m.baud, sha256:m.sha256, writePolicy:m.writePolicy,
    writeBytes:ranges.reduce((n,r)=>n+r.length,0),rangeBytes,blockBytes,maxRetries,ranges};
}

/**
 * 把缺省/显式 variant 写回 Manifest，供传入 WASM 的原始 manifest 与 buildPlan 结果一致。
 * 无 variants 的板型原样返回（不写入 variant 键）。
 */
export function withResolvedVariant(manifest: Manifest): Manifest {
  const profile = espProfile(manifest.target);
  const variant = resolveBoardVariant(profile, manifest.variant);
  if (variant === undefined) return manifest;
  return {...manifest, variant};
}
export async function verifyArtifact(plan: ReturnType<typeof buildPlan>, bytes: Uint8Array<ArrayBuffer>) {
  // 体积 / 哈希 / 厂测布局分码，与 Rust validate 对齐，便于主机区分回退与硬错误。
  if (bytes.length !== plan.sizeBytes)
    throw hostFailure('image.size_mismatch','prepare','Image size mismatch');
  if (await imageSha256(bytes) !== plan.sha256)
    throw hostFailure('image.sha256_mismatch','prepare','Firmware SHA-256 mismatch');
  const board = espProfile(plan.target);
  // 仅「address===0 + full-image」厂测合并包才校验 boot/分区表/app 布局。
  // Muse flashSegments 的 @0 boot 段是 selected-ranges，不要求像整包，但仍须是合法 boot 镜像。
  if (plan.address === 0 && plan.writePolicy === 'full-image') {
    if (!hasFactoryLayout(bytes,board.layoutBytes,board.chipId,board.bootOffset))
      throw hostFailure('image.factory_layout_mismatch','prepare','Expected a merged factory BIN containing a partition table and application');
    return;
  }
  // 应用区若不是 ESP 镜像，写进去 MD5 仍可能一致，页面会误报成功。非法段在连设备前拒绝。
  if (!segmentImageOk(bytes, plan.address, board.chipId, board.bootOffset))
    throw hostFailure('image.factory_layout_mismatch','prepare','Segment is not a valid bootloader, partition table or application image');
}
