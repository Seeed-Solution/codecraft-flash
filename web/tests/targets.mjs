import test from 'node:test';
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {device,BrowserWorker} from './fixtures/rom-fixture.mjs';
globalThis.Worker=BrowserWorker;
import {targets,buildPlan,parseDeployment,verifyArtifact,flash,verify,FlashError,describeTarget,targetProfile,validateValues} from '../dist/index.js';

/** 写入一份带段表和 checksum 的最小 ESP 镜像，避免只填 0xE9 头被完整性校验拒绝。 */
function writeEspImage(bytes, offset, chipId){
  const payload=16;
  const img=[];
  const header=new Uint8Array(24);
  header[0]=0xe9;header[1]=1;header[12]=chipId&0xff;header[13]=(chipId>>8)&0xff;
  // 与旧夹具一致：max_chip_rev_full=65535，修订检查走区间而不是 max=0 的宽松路径。
  header[17]=0xff;header[18]=0xff;
  img.push(...header);
  const seg=new Uint8Array(8);new DataView(seg.buffer).setUint32(4,payload,true);
  img.push(...seg);
  const data=new Uint8Array(payload);data.fill(0xa5);img.push(...data);
  let checksum=0xef;for(const b of data)checksum^=b;
  while(img.length%16!==15)img.push(0);
  img.push(checksum);
  bytes.set(img, offset);
}
const image=new Uint8Array(65536+96);
image.fill(255);writeEspImage(image,0,9);writeEspImage(image,65536,9);
const entry=new DataView(image.buffer,32768,32);
entry.setUint16(0,0x50aa,true);entry.setUint8(2,0);entry.setUint32(4,65536,true);entry.setUint32(8,1048576,true);
const hash=(algo,bytes)=>createHash(algo).update(bytes).digest('hex');
function manifest(profile){return {version:1,target:profile.id,format:profile.format,address:0,sizeBytes:image.length,
  sha256:hash('sha256',image),baud:profile.defaultBaud,writePolicy:'full-image',erasePolicy:'touched-sectors',
  ...(profile.variants.length?{variant:profile.variants[0]}:{})};}
function imageFor(profile){
  const bytes=image.slice();
  bytes.fill(255);
  writeEspImage(bytes, profile.bootOffset, profile.chipId);
  writeEspImage(bytes, 65536, profile.chipId);
  const table=new DataView(bytes.buffer,32768,32);
  table.setUint16(0,0x50aa,true);table.setUint8(2,0);table.setUint32(4,65536,true);table.setUint32(8,1048576,true);
  return bytes;
}
for(const profile of targets)test(profile.id+' simulated ROM write and verify',async()=>{
  const bytes=imageFor(profile);
  const m={...manifest(profile),sha256:hash('sha256',bytes)};
  const fake=device(profile,(profile.physicalBytes ?? 4194304)/1048576);
  const r=await flash(fake.port,m,bytes,{readback:true});
  assert.equal(r.chip,profile.chip);assert.equal(r.target,profile.id);
  assert.equal(r.status,'verified');assert.equal(r.writeBytes,bytes.length);
  assert.equal(r.readbackBytes,bytes.length);assert.equal(fake.writes(),1);
  assert.equal(r.digests[0].md5,hash('md5',bytes));
});
test('generic profiles reject mismatched ROM, partition capacity and boot header before writing',async()=>{
  const c3=targets.find(p=>p.id==='esp/esp32c3');
  const c6=targets.find(p=>p.id==='esp/esp32c6');
  const bytes=imageFor(c3),m={...manifest(c3),sha256:hash('sha256',bytes)};
  const wrong=device(c3,4,false,"",c6);
  await assert.rejects(flash(wrong.port,m,bytes),e=>e instanceof FlashError && e.code==='chip.mismatch' && e.stage==='connect');assert.equal(wrong.writes(),0);
  const small=device(c3,1);
  await assert.rejects(flash(small.port,m,bytes),/capacity/);assert.equal(small.writes(),0);
  const constrained=bytes.slice();
  // Require ECO 3.0 in the app header; the emulated C3 is ECO 0.
  new DataView(constrained.buffer).setUint16(65536+15,300,true);
  const older=device(c3,4);
  await assert.rejects(flash(older.port,{...m,sha256:hash('sha256',constrained)},constrained),/revision/);
  assert.equal(older.writes(),0);
  const bad=imageFor(c6);
  // 文案已改为 factory BIN 说明；仍须在写 flash 前拒绝（兼容旧 /layout/ 断言）
  await assert.rejects(
    flash(small.port,{...m,sha256:hash('sha256',bad)},bad),
    (e)=>e instanceof FlashError && (
      e.code==='image.factory_layout_mismatch' || /layout|factory BIN|bootloader/i.test(e.message)
    ),
  );
  assert.equal(small.writes(),0);
});
for(const revision of [200,301,302])test('P4 selects the revision-specific RAM stub '+revision,async()=>{
  const p=targets.find(p=>p.id==='esp/esp32p4'),bytes=imageFor(p);
  const result=await flash(device(p,4,false,"",p,revision).port,{...manifest(p),sha256:hash('sha256',bytes)},bytes);
  assert.equal(result.programmedBytes,bytes.length);
});
test('Espressif programming presets are available on every ESP target and 230400 reaches the serial port',async()=>{
  for(const profile of targets){
    for(const baud of [115200,230400,460800,921600]){
      assert.equal(buildPlan({...manifest(profile),baud}).baud,baud);
    }
  }
  const profile=targets.find(p=>p.id==='esp-idf/wio-tracker-l2');
  const {port}=device(profile,profile.physicalBytes/1048576);
  const rates=[];
  const open=port.open.bind(port);
  port.open=async options=>{rates.push(options.baudRate);return open(options);};
  const result=await flash(port,{...manifest(profile),baud:230400},image,{readback:true});
  assert.equal(result.status,'verified');
  assert.ok(rates.includes(230400));
});
test('Physical size mismatch stops before erase or write',async t=>{
  const p=targets.find(x=>x.id.endsWith('reterminal-sticky'));
  assert.equal(p.layoutBytes,16*1048576);assert.equal(p.physicalBytes,32*1048576);
  const fake=device(p,16);
  await assert.rejects(flash(fake.port,manifest(p),image),/capacity mismatch/);
  assert.equal(fake.writes(),0);
});
// 镜像超出板型布局 = 设备放不下，Hub 要展示「设备存储空间不足」；
// 而安装包本身损坏（sha/地址/大小过小等）仍须是 manifest.invalid，两者不能混用。
const failureCode=fn=>{try{fn();}catch(e){return e instanceof FlashError?e.code:`non-FlashError:${e}`;}return 'no-error';};
test('Oversize image reports flash.capacity_mismatch, other bad manifests stay manifest.invalid',()=>{
  for(const p of targets){
    const m=manifest(p);
    // address=0：恰好超出 1 字节、以及 Sticky 测试固件那样的 33 MiB
    assert.equal(failureCode(()=>buildPlan({...m,sizeBytes:p.layoutBytes+1})),'flash.capacity_mismatch',p.id);
    assert.equal(failureCode(()=>buildPlan({...m,sizeBytes:33*1048576})),'flash.capacity_mismatch',p.id);
    // 恰好等于布局上限仍合法
    assert.equal(failureCode(()=>buildPlan({...m,sizeBytes:p.layoutBytes})),'no-error',p.id);
    // address≠0：4KiB 对齐但 address+size 越界
    assert.equal(failureCode(()=>buildPlan({...m,address:4096,sizeBytes:p.layoutBytes})),'flash.capacity_mismatch',p.id);
    // 以下都不是「放不下」，必须继续报 manifest.invalid
    assert.equal(failureCode(()=>buildPlan({...m,address:100,sizeBytes:p.layoutBytes})),'manifest.invalid',p.id);
    assert.equal(failureCode(()=>buildPlan({...m,sizeBytes:23})),'manifest.invalid',p.id);
    assert.equal(failureCode(()=>buildPlan({...m,sizeBytes:p.layoutBytes+0.5})),'manifest.invalid',p.id);
    assert.equal(failureCode(()=>buildPlan({...m,sizeBytes:p.layoutBytes+1,sha256:'x'.repeat(64)})),'manifest.invalid',p.id);
    assert.equal(failureCode(()=>buildPlan({...m,sizeBytes:p.layoutBytes+1,baud:12345})),'manifest.invalid',p.id);
  }
});
test('Sticky oversize image stops at prepare with capacity code before touching the device',async()=>{
  const p=targets.find(x=>x.id.endsWith('reterminal-sticky'));
  const fake=device(p,p.physicalBytes/1048576);
  const err=await flash(fake.port,{...manifest(p),sizeBytes:33*1048576},image).then(()=>null,e=>e);
  assert.ok(err instanceof FlashError);
  assert.equal(err.code,'flash.capacity_mismatch');assert.equal(err.stage,'prepare');
  assert.equal(fake.writes(),0);
});
test('Reject conflicting SKU, variant, high speed and application-only input',async()=>{
  const p=targets.find(x=>x.id.endsWith('sensecap-indicator'));
  const m=manifest(p);
  assert.throws(()=>buildPlan({...m,baud:3000000}));
  assert.throws(()=>buildPlan({...m,variant:'unknown'}));
  assert.throws(()=>parseDeployment({type:'flash-firmware',config:{
    mcu_target:p.id,device_id:'113991315',flash_mode:'bin',flash_address:'0x0',write_policy:'full_image',
    firmware_size:String(m.sizeBytes),firmware_sha256:m.sha256,flash_baud_rate:115200}}));
  const app=image.slice(65536);
  await assert.rejects(verifyArtifact(buildPlan({...m,sizeBytes:app.length,sha256:hash('sha256',app)}),app),/merged factory BIN/);
});

test('Byte readback rejects corrupted data even after a matching device MD5',async()=>{
  const p=targets.find(x=>x.id.endsWith('wio-tracker-l2'));
  const fake=device(p,16,true);
  const events=[],logs=[];
  await assert.rejects(flash(fake.port,manifest(p),image,{readback:true,onProgress:e=>events.push(e),onLog:e=>logs.push(e)}),/byte readback mismatch|read stream digest mismatch/);
  assert.ok(events.some(e=>e.stage==='readback'));
  assert.equal(logs.at(-1).code,'operation.failed');assert.equal(logs.at(-1).stage,'readback');
  assert.match(logs.at(-1).message,/mismatch/);assert.equal(logs.filter(e=>e.level==='error').length,1);
  assert.ok(events.every(e=>e.percent<100 && e.stage!=='done'));
  assert.equal(fake.writes(),1);
});

test('Watcher retries a truncated read at the same baud with a smaller packet, without rewriting flash', async()=>{
  const profile=targets.find(board=>board.id.endsWith('sensecap-watcher'));
  const fake=device(profile,32,'truncate-once');
  const events=[], logs=[];
  const result=await flash(fake.port,{...manifest(profile),baud:3000000,maxRetries:1},image,{readback:true,onProgress:e=>events.push(e),onLog:e=>logs.push(e)});
  const warning=logs.find(e=>e.code==='readback.retry');
  assert.equal(warning.level,'warn');assert.equal(warning.address,0);assert.equal(warning.stage,'readback');
  assert.match(warning.message,/incorrect read packet length/);
  assert.equal(logs[0].code,'operation.started');assert.equal(logs.at(-1).code,'operation.completed');
  assert.ok(logs.every(e=>e.operation==='flash' && Number.isSafeInteger(e.timestampMs)));
  const retry=events.findIndex(e=>e.stage==='readback-retry');
  assert.ok(retry>0);
  assert.equal(events[retry].percent,events[retry-1].percent);
  assert.equal(events[retry].stageBytes,0);
  assert.equal(events.at(-1).retries,1);
  assert.deepEqual(result.readbackBauds,[3000000]);
  assert.deepEqual(result.readbackBlockBytes,[512,256]);
  assert.equal(result.readbackRetries,1);
  assert.equal(result.readbackBytes,image.length);
  assert.equal(fake.writes(),1);
});

test('Watcher ROM RAM checksum recovery verifies chip identity before starting a NOR write',async()=>{
  const p=targets.find(t=>t.id.endsWith('sensecap-watcher'));
  const stable=device(p,p.physicalBytes/1048576,false,'reject-once');
  const logs=[];
  const result=await flash(stable.port,manifest(p),image,{onLog:e=>logs.push(e)});
  const warning=logs.find(e=>e.code==='connect.stub_retry');
  assert.equal(warning.stage,'connect');assert.equal(warning.address,undefined);assert.equal(warning.level,'warn');
  assert.equal(result.connectionRetries,1);
  assert.equal(result.backend,'rust-wasm-esp32s3');
  assert.equal(stable.writes(),1);
  const switched=device(p,p.physicalBytes/1048576,false,'swap-after-reject');
  await assert.rejects(flash(switched.port,manifest(p),image),/identity changed/);
  assert.equal(switched.writes(),0);
});

test('Full flash reports acknowledged frames before confirming a write interval', async()=>{
  const profile=targetProfile('esp-idf/wio-tracker-l2');
  const bytes=new Uint8Array(256*1024);
  bytes.set(image);
  let seed=17;
  for(let i=image.length;i<bytes.length;i++){
    seed=(Math.imul(seed,1664525)+1013904223)>>>0;
    bytes[i]=seed>>>24;
  }
  const m={...manifest(profile),sizeBytes:bytes.length,sha256:hash('sha256',bytes)};
  const events=[];
  const result=await flash(device(profile,16).port,m,bytes,{onProgress:e=>events.push(e)});
  const writing=events.filter(e=>e.stage==='write');
  const frames=writing.filter(e=>e.percent>0 && e.completedBytes===0);
  assert.ok(frames.length>10);
  assert.ok(frames.every((e,i)=>e.stageBytes===0 && (!i || e.percent>frames[i-1].percent)));
  assert.equal(writing.at(-1).completedBytes,bytes.length);
  assert.equal(writing.at(-1).percent,85);
  assert.deepEqual(events.filter(e=>e.stage==='verify').map(e=>e.percent),[85,99]);
  assert.deepEqual(events.slice(-2).map(e=>[e.stage,e.percent]),[['reset',99],['done',100]]);
  assert.equal(result.digests[0].md5,hash('md5',bytes));
});

test('Selected ranges report confirmed phase bytes and finish only after reset',async()=>{
  const profile=targets.find(p=>p.id.endsWith('wio-tracker-l2'));
  const fake=device(profile,16);
  const ranges=[{offset:0,length:4096},{offset:65536,length:96}];
  const m={...manifest(profile),writePolicy:'selected-ranges',ranges};
  const total=4192;
  for(const verifyOnly of [false,true]){
    const events=[];
    const result=await (verifyOnly?verify:flash)(fake.port,m,image,{readback:!verifyOnly,onProgress:e=>events.push(e)});
    assert.equal(result.programmedBytes,verifyOnly?0:total);
    assert.equal(events[0].stage,'prepare');
    assert.equal(events.at(-2).stage,'reset');
    assert.equal(events.at(-1).stage,'done');
    assert.equal(events.at(-1).percent,100);
    for(const [i,e] of events.entries()){
      assert.ok(e.percent >= (events[i-1]?.percent??0));
      if(e.stage!=='done')assert.ok(e.percent<100);
      if(verifyOnly)assert.equal(e.completedBytes,0);
    }
    for(const phase of (verifyOnly?['verify']:['write','verify','readback'])){
      const samples=events.filter(e=>e.stage===phase);
      assert.deepEqual(samples.map(e=>e.stageBytes),[0,4096,total]);
      assert.ok(samples.every(e=>e.totalBytes===total));
    }
    if(verifyOnly)assert.ok(events.every(e=>!['write','readback'].includes(e.stage)));
  }
});

test('Aborting during preparation delivers no successful completion event',async()=>{
  const profile=targets.find(p=>p.id.endsWith('wio-tracker-l2'));
  const fake=device(profile,16);
  const controller=new AbortController();
  const events=[],logs=[];
  await assert.rejects(flash(fake.port,manifest(profile),image,{
    onLog:e=>logs.push(e),
    signal:controller.signal,
    onProgress(e){
      events.push(e);
      if(e.stage==='prepare')controller.abort(new Error('cancelled by SDK consumer'));
    },
  }),e=>e instanceof FlashError && e.code==='operation.cancelled' && e.cause===controller.signal.reason);
  assert.deepEqual(events.map(e=>e.stage),['prepare']);
  assert.equal(logs.at(-1).code,'operation.cancelled');assert.equal(logs.at(-1).level,'warn');
  assert.equal(fake.writes(),0);
});

for(const profile of targets.filter(p=>p.id.startsWith('esp/') || p.id==='esp-idf/reterminal-sticky'))
test(profile.id+' quick upgrade writes changed partitions, skips matches and preserves user state',async()=>{
  const bytes=Buffer.alloc(0x15000,0xff);
  const headers=Buffer.from(imageFor(profile));
  headers.copy(bytes,profile.bootOffset,profile.bootOffset,profile.bootOffset+80);
  headers.copy(bytes,0x10000,0x10000,0x10000+80);
  const table=0x8000;
  const entries=[[0,0,0x10000],[1,2,0x11000],[1,0x82,0x12000]];
  entries.forEach(([type,subtype,offset],i)=>{
    const at=table+i*32;
    bytes.writeUInt16LE(0x50aa,at);bytes[at+2]=type;bytes[at+3]=subtype;
    bytes.writeUInt32LE(offset,at+4);bytes.writeUInt32LE(4096,at+8);
  });
  const footer=table+entries.length*32;
  bytes.writeUInt16LE(0xebeb,footer);
  createHash('md5').update(bytes.subarray(table,footer)).digest().copy(bytes,footer+16);
  bytes[0x11000]=37;
  const upgradeRanges=[{offset:0x10000,length:4096},{offset:0x12000,length:4096}];
  const manifestFor=(buf,policy='full-image')=>({...manifest(profile),sizeBytes:buf.length,sha256:hash('sha256',buf),upgradeRanges,writePolicy:policy});
  const {port,writes}=device(profile,32);
  await flash(port,manifestFor(bytes),bytes);
  const upgrade=Buffer.from(bytes);upgrade[0x10020]=7;upgrade[0x11000]=255;
  const m=manifestFor(upgrade,'quick-upgrade');
  const before=writes();
  const first=await flash(port,m,upgrade);
  assert.equal(first.programmedBytes,4096);assert.equal(first.skippedBytes,4096);
  assert.equal(first.skippedRanges[0].offset,0x12000);assert.equal(first.preservedBytes,bytes.length-8192);
  assert.equal(writes(),before+1);
  await verify(port,{...manifestFor(bytes),writePolicy:'selected-ranges',ranges:[{offset:0x11000,length:4096}]},bytes);
  const repeat=await flash(port,m,upgrade,{readback:true});
  assert.equal(repeat.programmedBytes,0);assert.equal(repeat.skippedBytes,8192);assert.equal(repeat.readbackBytes,8192);
  await assert.rejects(flash(port,{...m,upgradeRanges:[{offset:0x11000,length:4096}]},upgrade),/upgrade ranges/);
  const bad=Buffer.from(upgrade);bad[table+4095]^=1;
  await assert.rejects(flash(port,manifestFor(bad,'quick-upgrade'),bad),/installed partition table/);
  assert.equal(writes(),before+1);
});

test('ESP32-C2 ECO0 stops before RAM upload or flash',async()=>{
  const p=targets.find(p=>p.id==='esp/esp32c2'),bytes=imageFor(p);
  const fake=device(p,4,false,"",p,0);
  await assert.rejects(flash(fake.port,{...manifest(p),sha256:hash('sha256',bytes)},bytes),/ECO0/);
  assert.equal(fake.writes(),0);
});

test('write disconnect reports the active interval and matches the terminal log',async()=>{
  const p=targets.find(p=>p.id==='esp-idf/wio-tracker-l2');
  const fake=device(p,16,false,'',p,300,op=>{
    if(op===0x11)throw Error('private transport detail');
  });
  const logs=[];
  await assert.rejects(flash(fake.port,{...manifest(p),maxRetries:0},image,{onLog:e=>logs.push(e)}),e=>{
    assert.ok(e instanceof FlashError);
    assert.equal(e.code,'transport.io');assert.equal(e.stage,'write');assert.equal(e.address,0);
    assert.equal(e.message.includes('private transport detail'),false);
    return true;
  });
  assert.equal(logs.at(-1).failureCode,'transport.io');
  assert.equal(logs.at(-1).address,0);
});

test('verify preserves a device MD5 mismatch when the reset command also fails',async()=>{
  const p=targets.find(p=>p.id==='esp-idf/wio-tracker-l2');
  let verified=false;
  const fake=device(p,16,false,'',p,300,op=>{
    if(op===0x13)verified=true;
    if(verified && op===9)throw Error('reset transport failed');
  });
  await assert.rejects(verify(fake.port,manifest(p),image),e=>{
    assert.ok(e instanceof FlashError);assert.equal(e.code,'verify.md5_mismatch');
    assert.equal(e.stage,'verify');assert.equal(e.address,0);
    assert.equal(e.cleanup?.code,'reset.failed');assert.equal(e.cleanup?.stage,'reset');
    return true;
  });
});

test('Offline entry points report typed preparation failures',async()=>{
  const expectFailure = code => e => e instanceof FlashError && e.code===code && e.stage==='prepare';
  for(const call of [()=>buildPlan({}),()=>parseDeployment({deployment:{blocks:[]}}),()=>targetProfile('unknown')]){
    assert.throws(call,expectFailure('manifest.invalid'));
  }
  assert.throws(()=>validateValues([],null),expectFailure('config.invalid'));
  await assert.rejects(describeTarget('esp/esp32s3',new Uint8Array([0])),expectFailure('image.factory_layout_mismatch'));
  const p=targets.find(p=>p.id==='esp-idf/wio-tracker-l2');
  // 体积先于哈希/布局检查，短缓冲命中 size_mismatch
  await assert.rejects(verifyArtifact(buildPlan(manifest(p)),new Uint8Array([0])),expectFailure('image.size_mismatch'));
});

test('an unconfirmed write replays its range once and verifies all bytes through Rust',async()=>{
  const profile=targets.find(p=>p.id==='esp-idf/wio-tracker-l2');
  const fake=device(profile,16);
  const getWritable=Object.getOwnPropertyDescriptor(fake.port,'writable').get;
  let dropped=false;
  Object.defineProperty(fake.port,'writable',{get(){
    const underlying=getWritable.call(this);
    return new WritableStream({async write(frame){
      const writer=underlying.getWriter();
      try{await writer.write(frame);}finally{writer.releaseLock();}
      if(!dropped && frame[0]===0xc0 && frame[2]===0x11){
        dropped=true;
        throw Error('Injected link loss after accepting the data frame');
      }
    }});
  }});
  const result=await flash(fake.port,{...manifest(profile),maxRetries:1},image,{readback:true});
  assert.equal(dropped,true);
  assert.equal(result.rangeReplays,1);
  assert.equal(fake.writes(),2);
  assert.equal(result.status,'verified');
  assert.equal(result.readbackBytes,image.length);
  assert.equal(result.digests[0].md5,hash('md5',image));
});

test('Rust refuses protected ESP devices before loading a stub or writing data',async()=>{
  const profile=targets.find(p=>p.id==='esp-idf/wio-tracker-l2');
  for(const security of [{flags:1},{crypt:1}]){
    const commands=[];
    const fake=device(profile,16,false,'',profile,300,op=>commands.push(op),security);
    await assert.rejects(flash(fake.port,manifest(profile),image),
      e=>e instanceof FlashError && e.code==='chip.protected' && e.stage==='connect');
    assert.equal(commands.includes(5),false);
    assert.equal(fake.writes(),0);
  }
});
