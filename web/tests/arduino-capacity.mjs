import test from 'node:test';
import assert from 'node:assert/strict';
import {BrowserWorker} from './fixtures/rom-fixture.mjs';
globalThis.Worker=BrowserWorker;
import {inspectArduino,FlashError} from '../dist/index.js';

// 生成 0~size 连续数据的 Intel HEX（每行 16 字节，跨 64 KiB 时插入 04 记录）。
function groveHex(size){
  const record=(kind,addr,data)=>{
    const r=[data.length,addr>>8&255,addr&255,kind,...data];
    r.push((256-r.reduce((a,b)=>a+b,0)%256)%256);
    return ':'+r.map(b=>b.toString(16).padStart(2,'0')).join('').toUpperCase()+'\n';
  };
  let out='',upper=0;
  for(let at=0;at<size;at+=16){
    if(at>>16!==upper){upper=at>>16;out+=record(4,0,[upper>>8,upper&255]);}
    out+=record(0,at&0xffff,new Array(Math.min(16,size-at)).fill(0x0c));
  }
  return new TextEncoder().encode(out+record(1,0,[]));
}
function wioBin(size){
  const bin=new Uint8Array(size).fill(0x31),v=new DataView(bin.buffer);
  v.setUint32(0,0x20030000,true);v.setUint32(4,0x4101,true);
  return bin;
}
const failure=p=>p.then(()=>null,e=>e instanceof FlashError?`${e.code}/${e.stage}`:`non-FlashError:${e}`);

// APPLICA-51：超出板子 Flash 的合法镜像须返回 flash.capacity_mismatch（Hub 提示「设备存储空间不足」），
// 包本身有问题仍是 arduino.image_invalid；检查发生在 prepare，不会连接设备。
test('Arduino oversize image reports flash.capacity_mismatch in WASM, bad packages stay arduino.image_invalid',async()=>{
  const grove='arduino/grove-beginner-kit',wio='arduino/wio-terminal';
  assert.equal((await inspectArduino(grove,groveHex(0x7e00))).status,'validated');
  assert.equal(await failure(inspectArduino(grove,groveHex(64*1024))),'flash.capacity_mismatch/prepare');
  assert.equal(await failure(inspectArduino(grove,groveHex(0x8000+1))),'flash.capacity_mismatch/prepare');
  assert.equal(await failure(inspectArduino(grove,groveHex(0x8000))),'arduino.image_invalid/prepare');
  assert.equal((await inspectArduino(wio,wioBin(0x7c000))).status,'validated');
  assert.equal(await failure(inspectArduino(wio,wioBin(0x7c000+1))),'flash.capacity_mismatch/prepare');
});
