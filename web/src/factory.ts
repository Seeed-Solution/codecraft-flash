import {hostFailure} from './errors.js';
// ESP-IDF gen_esp32part.py, PartitionDefinition (32-byte little-endian entries).
// Walk sector starts because PARTITION_TABLE_OFFSET is a build setting.
export function hasFactoryLayout(bytes: Uint8Array, layoutBytes: number, chipId=9, bootOffset=0): boolean {
  const header = (offset: number) => offset+24 <= bytes.length && bytes[offset]===0xe9 &&
    (bytes[offset+12] | bytes[offset+13]<<8)===chipId;
  if (!header(bootOffset)) return false;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  for (let table=bootOffset+4096; table+32<=bytes.length; table+=4096) {
    let app=false;
    for (let entry=table; entry+32<=Math.min(bytes.length,table+0xc00); entry+=32) {
      if (view.getUint16(entry,true)!==0x50aa) break;

      const start=view.getUint32(entry+4,true), size=view.getUint32(entry+8,true);
      if (!size || start<table+4096 || start+size>layoutBytes) { app=false; break; }
      if (bytes[entry+2]===0 && size>=24 && header(start)) app=true;
    }
    if (app) return true;
  }
  return false;
}

/**
 * 校验 ESP 应用/引导镜像是否完整。
 * 只看 0xE9 头不够：测试夹具会截断 Arduino bin，文件头还在，写入后 MD5 仍能对上。
 * 这里按 esptool 规则走段表、XOR checksum，以及可选的尾部 SHA-256。
 */
export function espImageComplete(bytes: Uint8Array, chipId: number): boolean {
  if (bytes.length < 24 || bytes[0] !== 0xe9 || (bytes[12] | (bytes[13] << 8)) !== chipId) {
    return false;
  }
  const segments = bytes[1];
  // ESP 镜像至少 1 段，上限与 esptool 一致。
  if (segments < 1 || segments > 16) return false;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  let offset = 24;
  let checksum = 0xef;
  for (let i = 0; i < segments; i++) {
    if (offset + 8 > bytes.length) return false;
    const length = view.getUint32(offset + 4, true);
    offset += 8;
    if (length > bytes.length - offset) return false;
    for (let j = 0; j < length; j++) checksum ^= bytes[offset + j];
    offset += length;
  }
  // checksum 落在 16 字节对齐块的最后一个字节。
  while (offset % 16 !== 15) {
    if (offset >= bytes.length) return false;
    offset += 1;
  }
  if (offset >= bytes.length || bytes[offset] !== checksum) return false;
  offset += 1;
  // hash_appended=1 时，checksum 后面必须还有完整 SHA-256。
  if (bytes[23] === 1 && offset + 32 > bytes.length) return false;
  return true;
}

/**
 * 分段写入时，按芯片地址判断这一段是不是合法的 boot / 分区表 / 应用镜像。
 * ota、phy、nvs 等数据段没有镜像头，不能按应用镜像拒绝。
 * 0x10000 既可能是 Muse 分区表，也可能是厂测应用，两种头都接受。
 */
export function segmentImageOk(bytes: Uint8Array, address: number, chipId: number, bootOffset: number): boolean {
  const image = espImageComplete(bytes, chipId);
  const table = bytes.length >= 32 && bytes[0] === 0xaa && bytes[1] === 0x50;
  if (address === bootOffset) return image;
  if (address === 0x8000) return table;
  if (address === 0x10000) return table || image;
  if (address === 0x20000 || address === 0x90000 || address === 0x110000) return image;
  return true;
}

export async function imageSha256(bytes: Uint8Array<ArrayBuffer>): Promise<string> {
  if (!globalThis.crypto?.subtle) throw hostFailure('core.unavailable','prepare','Web Crypto is unavailable');
  try {
    const hash = new Uint8Array(await crypto.subtle.digest('SHA-256',bytes));
    return Array.from(hash,b=>b.toString(16).padStart(2,'0')).join('');
  } catch (cause) {
    throw hostFailure('core.internal','prepare','Could not hash the firmware image',cause);
  }
}
