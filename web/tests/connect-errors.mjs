// 连接阶段的错误归类：占口报 transport.busy，首次握不上 ROM 报 chip.not_detected。
// 调用方（Hub 烧录弹窗）按 code 查推荐文案，所以这里只断言 code/stage，不断言英文原文。
import test from 'node:test';
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {device,BrowserWorker} from './fixtures/rom-fixture.mjs';
globalThis.Worker=BrowserWorker;
import {targets,flash,FlashError} from '../dist/index.js';

const profile=targets.find(p=>p.id==='esp-idf/reterminal-sticky');
const image=new Uint8Array(65536+96);
image.fill(255);image[0]=image[65536]=233;image[12]=image[65536+12]=9;image[13]=image[65536+13]=0;
const entry=new DataView(image.buffer,32768,32);
entry.setUint16(0,0x50aa,true);entry.setUint8(2,0);entry.setUint32(4,65536,true);entry.setUint32(8,1048576,true);
const manifest={version:1,target:profile.id,format:profile.format,address:0,sizeBytes:image.length,
  sha256:createHash('sha256').update(image).digest('hex'),baud:profile.defaultBaud,
  writePolicy:'full-image',erasePolicy:'touched-sectors'};

/** 断言失败的 code/stage，并且终止日志里的 failureCode 与抛出的 code 一致。 */
async function expectFailure(port,code,stage,opts={}){
  const logs=[];
  await assert.rejects(flash(port,manifest,image,{...opts,onLog:e=>logs.push(e)}),e=>{
    assert.ok(e instanceof FlashError);
    assert.equal(e.code,code);assert.equal(e.stage,stage);
    return true;
  });
  assert.equal(logs.at(-1).code,'operation.failed');
  assert.equal(logs.at(-1).failureCode,code);
}

/** 不回任何字节的口：设备没进下载模式，或者根本不是 ESP。 */
function silentPort(){
  return {getInfo:()=>({}),async open(){this.readable=new ReadableStream({});},async close(){},
    async setSignals(){},get writable(){return new WritableStream({write(){}});}};
}
/** 一直在吐应用日志、从不回 ROM 帧的口：跑着别家固件且没被复位进 ROM。 */
function chattyPort(){
  let timer;
  return {getInfo:()=>({}),
    async open(){this.readable=new ReadableStream({start(c){
      timer=setInterval(()=>c.enqueue(new TextEncoder().encode('GxI (1234) app: heartbeat\r\n')),20);
    },cancel(){clearInterval(timer);}});},
    async close(){clearInterval(timer);},async setSignals(){},
    get writable(){return new WritableStream({write(){}});}};
}

for(const name of ['InvalidStateError','NetworkError'])
test('open rejected with '+name+' reports transport.busy before any write',async()=>{
  const fake=device(profile,32);
  fake.port.open=async()=>{throw new DOMException('private browser detail',name);};
  await expectFailure(fake.port,'transport.busy','connect');
  assert.equal(fake.writes(),0);
});

test('other open failures keep transport.open_failed',async()=>{
  for(const cause of [new DOMException('denied','SecurityError'),new Error('boom')]){
    const fake=device(profile,32);
    fake.port.open=async()=>{throw cause;};
    await expectFailure(fake.port,'transport.open_failed','connect');
  }
});

test('busy port does not leak into the next operation on a healthy port',async()=>{
  const fake=device(profile,32);
  const open=fake.port.open.bind(fake.port);
  fake.port.open=async()=>{throw new DOMException('busy','NetworkError');};
  await expectFailure(fake.port,'transport.busy','connect');
  fake.port.open=open;
  const result=await flash(fake.port,manifest,image);
  assert.equal(result.status,'verified');
});

test('a silent device is reported as chip.not_detected',async()=>{
  await expectFailure(silentPort(),'chip.not_detected','connect');
});

test('a device printing its own firmware logs is reported as chip.not_detected',async()=>{
  await expectFailure(chattyPort(),'chip.not_detected','connect');
});

test('losing the device after it was detected stays a serial timeout, not chip.not_detected',async()=>{
  const fake=device(profile,32);
  const getWritable=Object.getOwnPropertyDescriptor(fake.port,'writable').get;
  let lost=false;
  // 第一个 DATA 帧之后设备不再收任何字节：写中重连会握手失败，但芯片之前已经识别过。
  Object.defineProperty(fake.port,'writable',{get(){
    const underlying=getWritable.call(this);
    return new WritableStream({async write(frame){
      if(!lost && frame[0]===0xc0 && frame[2]===0x11)lost=true;
      if(lost)return;
      const writer=underlying.getWriter();
      try{await writer.write(frame);}finally{writer.releaseLock();}
    }});
  }});
  await assert.rejects(flash(fake.port,{...manifest,maxRetries:1},image),e=>{
    assert.ok(e instanceof FlashError);
    assert.equal(lost,true);
    assert.notEqual(e.code,'chip.not_detected');
    assert.equal(e.code,'transport.timeout');
    return true;
  });
});

/** 写入阶段拔线：页面要靠稳定掉线码，不能再看到通用 transport.io。 */
async function expectWriteDisconnect(cause){
  const fake=device(profile,32,false,'',profile,300,op=>{
    if(op===0x11)throw cause;
  });
  const logs=[];
  await assert.rejects(flash(fake.port,{...manifest,maxRetries:0},image,{onLog:e=>logs.push(e)}),e=>{
    assert.ok(e instanceof FlashError);
    assert.equal(e.code,'transport.disconnected');
    assert.equal(e.stage,'write');
    assert.equal(e.message,'Serial port disconnected');
    return true;
  });
  assert.equal(logs.at(-1).failureCode,'transport.disconnected');
}

test('write disconnect via Serial port disconnected reports transport.disconnected',async()=>{
  await expectWriteDisconnect(new Error('Serial port disconnected'));
});

test('write disconnect via NetworkError reports transport.disconnected',async()=>{
  await expectWriteDisconnect(new DOMException('The device has been lost.','NetworkError'));
});

test('generic write IO stays transport.io and is not rewritten as disconnect',async()=>{
  const fake=device(profile,32,false,'',profile,300,op=>{
    if(op===0x11)throw new Error('private transport detail');
  });
  await expectFailure(fake.port,'transport.io','write',{maxRetries:0});
});
