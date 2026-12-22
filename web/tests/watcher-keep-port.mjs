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
 * 模拟真实 Web Serial 语义的口：已打开时再 open() 抛 InvalidStateError；reader 取消后 readable 会重新生成。
 * `app=true` 之后串口上跑的是应用：按行解析 serial-json-v2 请求并回复（模拟烧录复位后应用已启动）。
 */
function serialPort(profile,fault){
  const rom=device(profile,32,false,'',profile,300,fault);
  const state={opened:false,opens:0,closes:0,signals:[],app:false,requests:[]};
  let appStream=null,appRx=null,line=[];
  const reply=v=>appRx?.enqueue(new TextEncoder().encode(JSON.stringify(v)+'\n'));
  function handle(text){
    const req=JSON.parse(text);state.requests.push(req.op);
    if(req.op==='config.info')reply({id:req.id,ok:true,protocol:provision.protocol,app_id:provision.app_id,schema_version:1,boot_id:'b1'});
    else if(req.op==='config.set')reply({id:req.id,ok:true,saved:true,config_revision:1});
  }
  const port={
    getInfo:()=>rom.port.getInfo(),
    async open(opts){
      if(state.opened)throw new DOMException('The port is already open.','InvalidStateError');
      state.opened=true;state.opens++;state.baud=opts.baudRate;appStream=null;
      if(!state.app)await rom.port.open(opts);
    },
    async close(){
      if(!state.opened)throw new DOMException('The port is already closed.','InvalidStateError');
      state.opened=false;state.closes++;appStream=null;await rom.port.close();
    },
    async setSignals(s){state.signals.push(s);},
    get readable(){
      if(!state.opened)return null;
      if(!state.app)return rom.port.readable;
      appStream??=new ReadableStream({start(c){appRx=c;},cancel(){appStream=null;appRx=null;}});
      return appStream;
    },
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
