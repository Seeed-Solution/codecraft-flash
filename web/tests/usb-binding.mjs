// APPLICA-41：E1001 与 Sticky 同为 ESP32-S3 / 32MB，芯片和容量分不开，
// 靠各自 USB 转串口芯片的 VID/PID 在连接前拦截错板（transport.bridge_mismatch）。
// 注意：USB 编号只代表串口芯片；E1002、Indicator 与 E1001 同为 CH340，本机制拦不住，这里不假装能拦。
import test from 'node:test';
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {device,BrowserWorker} from './fixtures/rom-fixture.mjs';
globalThis.Worker=BrowserWorker;
import {targets,flash,flashSegmentsCore,FlashError} from '../dist/index.js';

const E1001='esp-idf/reterminal-e1001',STICKY='esp-idf/reterminal-sticky';
const profileOf=id=>targets.find(p=>p.id===id);
// 真机实测：E1001 = CH340 1a86:7523，Sticky = 1a86:55d3
const USB={[E1001]:{usbVendorId:0x1a86,usbProductId:0x7523},[STICKY]:{usbVendorId:0x1a86,usbProductId:0x55d3}};

function imageFor(profile){
  const bytes=new Uint8Array(65536+96).fill(255);
  for(const at of [profile.bootOffset,65536]){bytes[at]=233;bytes[at+12]=profile.chipId;bytes[at+13]=0;bytes.fill(0,at+14,at+17);}
  const entry=new DataView(bytes.buffer,32768,32);
  entry.setUint16(0,0x50aa,true);entry.setUint8(2,0);entry.setUint32(4,65536,true);entry.setUint32(8,1048576,true);
  return bytes;
}
function manifestFor(profile,bytes){
  return {version:1,target:profile.id,format:profile.format,address:0,sizeBytes:bytes.length,
    sha256:createHash('sha256').update(bytes).digest('hex'),baud:profile.defaultBaud,
    writePolicy:'full-image',erasePolicy:'touched-sectors'};
}
/** 造一个 target 对应的模拟设备，但对外报告 `reportAs` 的 USB 编号；记录 open 次数。 */
function fakeOn(target,reportAs){
  const profile=profileOf(target);
  const fake=device(profile,profile.physicalBytes/1048576);
  fake.port.getInfo=()=>USB[reportAs];
  let opens=0;
  const open=fake.port.open.bind(fake.port);
  fake.port.open=async o=>{opens++;return open(o);};
  return {...fake,opens:()=>opens};
}

test('E1001 and Sticky are bound to their own measured USB bridge ids',()=>{
  assert.deepEqual(profileOf(E1001).usb,USB[E1001]);
  assert.deepEqual(profileOf(STICKY).usb,USB[STICKY]);
  assert.notDeepEqual(profileOf(E1001).usb,profileOf(STICKY).usb);
});

for(const [firmware,plugged] of [[E1001,STICKY],[STICKY,E1001]])
test(`${firmware} firmware on a ${plugged} port is rejected before the port is opened`,async()=>{
  const profile=profileOf(firmware),bytes=imageFor(profile);
  const fake=fakeOn(firmware,plugged),logs=[];
  await assert.rejects(flash(fake.port,manifestFor(profile,bytes),bytes,{onLog:e=>logs.push(e)}),e=>{
    assert.ok(e instanceof FlashError);
    assert.equal(e.code,'transport.bridge_mismatch');assert.equal(e.stage,'connect');
    return true;
  });
  assert.equal(fake.opens(),0,'拦截必须发生在打开串口之前');
  assert.equal(fake.writes(),0);
  assert.equal(logs.at(-1).failureCode,'transport.bridge_mismatch');
});

for(const target of [E1001,STICKY])
test(`${target} firmware on its own board still flashes`,async()=>{
  const profile=profileOf(target),bytes=imageFor(profile);
  const fake=fakeOn(target,target);
  const result=await flash(fake.port,manifestFor(profile,bytes),bytes);
  assert.equal(result.status,'verified');
  assert.equal(fake.writes(),1);
});

test('multi-segment flash applies the same board check',async()=>{
  const profile=profileOf(E1001),bytes=imageFor(profile);
  const fake=fakeOn(E1001,STICKY);
  await assert.rejects(flashSegmentsCore(fake.port,{segments:[{manifest:manifestFor(profile,bytes),offset:0,length:bytes.length}]},bytes),
    e=>e instanceof FlashError && e.code==='transport.bridge_mismatch');
  assert.equal(fake.opens(),0);
  assert.equal(fake.writes(),0);
});

test('boards sharing the same bridge chip are not claimed to be distinguishable',()=>{
  // 记录已知局限：E1002 没有 USB 绑定，仍和 E1001 一样放行 CH340。若以后补了 E1002 的区分手段，请改这条断言。
  assert.equal(profileOf('esp-idf/reterminal-e1002').usb,undefined);
});
