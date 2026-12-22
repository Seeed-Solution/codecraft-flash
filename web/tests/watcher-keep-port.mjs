// Watcher 烧录后保口（keepPortOpen）与写参复用同一个口。
// 背景：Watcher 的 CH342 每次 open() 都会把应用复位一次，烧录后关口再由 configure() 重新开口，
// 刚拉起的应用又被复位，第一条 config.info 落在重启过程中。所以：
// - 显式 keepPortOpen 时，成功烧录后口不关、DTR/RTS 释放，configure() 直接接管，不再 open()；
// - 默认（不传）行为与以前完全一致：烧录结束即关口；
// - 非 Watcher 或烧录失败时，即使传了 keepPortOpen 也照常关口。
import test from 'node:test';
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {device,BrowserWorker} from './fixtures/rom-fixture.mjs';
globalThis.Worker=BrowserWorker;
import {targets,flash,configure,FlashError} from '../dist/index.js';

const watcher=targets.find(p=>p.id==='esp-idf/sensecap-watcher');
const sticky=targets.find(p=>p.id==='esp-idf/reterminal-sticky');
const image=new Uint8Array(65536+96);
image.fill(255);image[0]=image[65536]=233;image[12]=image[65536+12]=9;image[13]=image[65536+13]=0;
const entry=new DataView(image.buffer,32768,32);
entry.setUint16(0,0x50aa,true);entry.setUint8(2,0);entry.setUint32(4,65536,true);entry.setUint32(8,1048576,true);
const provision={protocol:'serial-json-v2',app_id:'watcher.test.app',schema_version:1,baud_rate:115200};
const fields=[{key:'wifi_ssid',name:'Wi-Fi',type:'string'},{key:'api_key',name:'Key',type:'string',secret:true,required:true}];
const manifestFor=profile=>({version:1,target:profile.id,format:profile.format,address:0,sizeBytes:image.length,
  sha256:createHash('sha256').update(image).digest('hex'),baud:921600,
  writePolicy:'full-image',erasePolicy:'touched-sectors',post_flash_config:provision,precheck_fields:fields});

/**
 * 模拟 Web Serial 的口，比之前更贴近真实：
 * - 已打开时再 open() 抛 InvalidStateError；没有 setBaudRate（Chrome 现状），改波特率只能 close/open。
 * - 主机波特率和 stub 波特率必须一致才能发命令：stub 只在收到 0x0f(改波特率) 后才切，
 *   不一致时记入 state.baudMismatch（真实设备上这些命令会超时）。
 * - 只有一条读流：烧录阶段转发模拟 ROM 的输出，`app=true` 之后同一条流里回应用的 serial-json-v2 回复。
 * - `dropReadable=true` 模拟「reader 被取消后 port.readable 变成 null」的浏览器行为，用于验证接管失败时的降级。
 */
function serialPort(profile,fault){
  let stubBaud=115200;
  const state={opened:false,opens:0,closes:0,signals:[],app:false,requests:[],baudMismatch:[],dropReadable:false,baud:0};
  const rom=device(profile,32,false,'',profile,300,(op,body)=>{
    if(op!==0x0f&&state.baud!==stubBaud)state.baudMismatch.push({op,host:state.baud,stub:stubBaud});
    if(op===0x0f)stubBaud=body.readUInt32LE(0);
    fault?.(op,body);
  });
  let out=null,outRx=null,line=[];
  const reply=v=>outRx?.enqueue(new TextEncoder().encode(JSON.stringify(v)+'\n'));
  function handle(text){
    const req=JSON.parse(text);state.requests.push(req.op);
    if(req.op==='config.info')reply({id:req.id,ok:true,protocol:provision.protocol,app_id:provision.app_id,schema_version:1,boot_id:'b1'});
    else if(req.op==='config.set')reply({id:req.id,ok:true,saved:true,config_revision:1});
  }
  async function pump(source){
    const r=source.getReader();
    try{for(;;){const {done,value}=await r.read();if(done)return;outRx?.enqueue(value);}}catch{/* 口已关闭 */}
  }
  const port={
    getInfo:()=>rom.port.getInfo(),
    async open(opts){
      if(state.opened)throw new DOMException('The port is already open.','InvalidStateError');
      state.opened=true;state.opens++;state.baud=opts.baudRate;state.dropReadable=false;
      await rom.port.open(opts);
      out=new ReadableStream({start(c){outRx=c;}});
      void pump(rom.port.readable);
    },
    async close(){
      if(!state.opened)throw new DOMException('The port is already closed.','InvalidStateError');
      if(out?.locked)throw new DOMException('Streams are locked.','InvalidStateError');
      state.opened=false;state.closes++;out=null;outRx=null;await rom.port.close();
    },
    async setSignals(s){state.signals.push(s);},
    get readable(){return state.opened&&!state.dropReadable?out:null;},
    get writable(){
      if(!state.opened)return null;
      if(!state.app)return rom.port.writable;
      return new WritableStream({write(data){for(const b of data){if(b===10){handle(new TextDecoder().decode(Uint8Array.from(line)));line=[];}else line.push(b);}}});
    },
  };
  return {port,state};
}

test('Watcher + keepPortOpen：成功后口不关，configure 直接接管不再 open()',async()=>{
  const {port,state}=serialPort(watcher);
  const logs=[];
  const result=await flash(port,manifestFor(watcher),image,{keepPortOpen:true,onLog:e=>logs.push(e)});
  assert.equal(result.status,'verified');
  assert.deepEqual(state.baudMismatch,[],'主机与 stub 波特率不一致时发了命令（真机会超时）');
  assert.equal(state.baud,115200,'保口后主机应已切回应用控制台波特率');
  assert.equal(state.opened,true,'烧录成功后口应保持打开');
  assert.equal(state.baud!==undefined,true);
  assert.ok(logs.some(e=>e.code==='reset.watcher_en'),'应走 Watcher EN 复位序列');
  assert.ok(logs.some(e=>e.code==='reset.port_retained'));
  assert.deepEqual(state.signals.at(-1),{dataTerminalReady:false,requestToSend:false},'保口时 DTR/RTS 必须释放');
  const opensBefore=state.opens;
  state.app=true;
  const saved=await configure(port,manifestFor(watcher),{wifi_ssid:'test-ssid',api_key:'test-fake-key'});
  assert.equal(saved.status,'saved');
  assert.equal(state.opens,opensBefore,'configure 不应重新 open()（会复位 Watcher）');
  assert.equal(state.closes,state.opens,'configure 结束后口必须关闭');
  assert.deepEqual(state.requests,['config.info','config.set']);
  assert.equal(state.opened,false,'configure 结束后由插件关口');
});

test('Watcher 默认不保口：行为与以前一致，烧录结束即关口',async()=>{
  const {port,state}=serialPort(watcher);
  await flash(port,manifestFor(watcher),image);
  assert.equal(state.opened,false);
  const opensBefore=state.opens;
  state.app=true;
  const saved=await configure(port,manifestFor(watcher),{api_key:'test-fake-key'});
  assert.equal(saved.status,'saved');
  assert.equal(state.opens,opensBefore+1);
});

test('非 Watcher 传 keepPortOpen 被忽略，照常关口',async()=>{
  const {port,state}=serialPort(sticky);
  const logs=[];
  await flash(port,manifestFor(sticky),image,{keepPortOpen:true,onLog:e=>logs.push(e)});
  assert.equal(state.opened,false);
  assert.ok(logs.some(e=>e.code==='reset.port_retain_ignored'));
  assert.ok(!logs.some(e=>e.code==='reset.watcher_en'),'其它板子不走 Watcher EN 序列');
});

test('烧录失败时即使传 keepPortOpen 也关口',async()=>{
  // 已连上芯片、写完后在 MD5 校验时串口写失败：走失败复位路径，口必须关掉
  const {port,state}=serialPort(watcher,op=>{if(op===0x13)throw new Error('injected write failure');});
  await assert.rejects(flash(port,manifestFor(watcher),image,{keepPortOpen:true}),e=>e instanceof FlashError);
  assert.ok(state.opens>0,'失败应发生在开口之后');
  assert.equal(state.opened,false);
});

test('保口后调用方自己 close() 了，下一次操作照常 open()',async()=>{
  const {port,state}=serialPort(watcher);
  await flash(port,manifestFor(watcher),image,{keepPortOpen:true});
  await port.close();
  state.app=true;
  const opensBefore=state.opens;
  const saved=await configure(port,manifestFor(watcher),{api_key:'test-fake-key'});
  assert.equal(saved.status,'saved');
  assert.equal(state.opens,opensBefore+1);
});

test('保口后 port.readable 已失效（reader 被浏览器取消）：configure 降级为重新开口仍能成功',async()=>{
  const {port,state}=serialPort(watcher);
  await flash(port,manifestFor(watcher),image,{keepPortOpen:true});
  state.dropReadable=true;
  state.app=true;
  const saved=await configure(port,manifestFor(watcher),{api_key:'test-fake-key'});
  assert.equal(saved.status,'saved');
});

test('保口后调用方不写参，直接 port.close() 不会因为 reader 还锁着而失败',async()=>{
  const {port,state}=serialPort(watcher);
  await flash(port,manifestFor(watcher),image,{keepPortOpen:true});
  await port.close();
  assert.equal(state.opened,false);
});
