import {FlashError,hostFailure} from './errors.js';
import {withOperationLog, type FlashLogEvent, type Diagnostic} from './log.js';
import {buildPlan,withResolvedVariant,type Manifest} from './plan.js';
import {espProfile} from './targets.js';
import {matchesPort} from './transport.js';
import {claim,isSerialDisconnect,openBusy,release} from './port.js';
import {BrowserLink} from './serial-link.js';

export interface FlashProgress {
    stage: 'prepare' | 'connect' | 'compare' | 'write' | 'retry' | 'verify' | 'readback' | 'readback-retry' | 'reset' | 'done';
    /** Cumulative confirmed image bytes written. Zero for verify-only operations. */
    completedBytes: number;
    /** Confirmed bytes within the active phase, including on retry events. */
    stageBytes: number;
    /** Selected image bytes for a metered phase. Zero for phases without byte counts. */
    totalBytes: number;
    /** Estimated work percentage including acknowledged frames in the active interval. Reaches 100 after successful reset. */
    percent: number;
    /** Cumulative connection, write and readback retries in this operation. */
    retries: number;
}
export interface FlashOptions{
  signal?:AbortSignal;
  onLog?:(event:FlashLogEvent)=>void;
  onProgress?:(e:FlashProgress)=>void;
  readback?:boolean;
  workerURL?:URL;
  writeBlockBytes?:number;
  /** 写完是否 hard_reset；默认 true。多段同会话由 flashSegments 控制。 */
  afterReset?:boolean;
  /**
   * 仅 Watcher（1a86:55d2）且 afterReset 生效：烧录成功复位后不关串口，口停在 115200、DTR/RTS 释放。
   * 用途：紧接着 configure() 时直接复用这个口，避免 CH342 重新开口把刚启动的应用又复位一次。
   * 默认 false：开着的口会让调用方之后的 port.open() 报 InvalidStateError，所以必须由调用方显式要求，
   * 并在写参完成（configure 会自行关口）或放弃写参时自己 port.close()。失败时一律照常关口。
   */
  keepPortOpen?:boolean;
}
export type FlashResult=ReturnType<typeof buildPlan>&{status:'verified';chip:string;backend:string;operation:'flash'|'verify';programmedBytes:number;skippedBytes:number;preservedBytes:number;compareMs:number;skippedRanges:{offset:number;length:number;md5:string}[];connectionRetries:number;frameRetries:number;rangeReplays:number;digests:{offset:number;length:number;md5:string}[];
 compressedBytes:number;retries:number;connectMs:number;writeMs:number;verifyMs:number;elapsedMs:number;readbackBytes:number;readbackMs:number;readbackRetries:number;readbackBauds?:number[];readbackBlockBytes?:number[];capacityBytes:number;effectiveBlockBytes:number};
export function flash(port:SerialPort,manifest:Manifest,input:Uint8Array,opts:FlashOptions={}):Promise<FlashResult>{
 return execute(port,manifest,input,opts,false);
}
export function verify(port:SerialPort,manifest:Manifest,input:Uint8Array,opts:FlashOptions={}):Promise<FlashResult>{
 return execute(port,manifest,input,opts,true);
}
async function execute(port:SerialPort,manifest:Manifest,input:Uint8Array,opts:FlashOptions,verifyOnly:boolean):Promise<FlashResult>{
 const op=verifyOnly?'verify':'flash';
 return withOperationLog(op,opts.onLog,opts.signal,async emit=>{
   // 传入 WASM 的 manifest 也必须带上解析后的 variant，不能只在 JS buildPlan 返回值里补。
   const normalized = withResolvedVariant(manifest);
   const plan = buildPlan(normalized);
   if(input.length!==plan.sizeBytes)throw hostFailure('image.size_mismatch','prepare','Image size mismatch');
   if(!matchesPort(espProfile(plan.target),port))throw hostFailure('transport.bridge_mismatch','connect','Serial bridge mismatch');
   const request={
     op,
     port:'web-serial',
     manifest:normalized,
     readback:!!opts.readback,
     writeBlockBytes:opts.writeBlockBytes,
     afterReset:opts.afterReset!==false,
     keepPortOpen:!!opts.keepPortOpen,
   };
   return runCore<FlashResult>(port, request, input, opts, emit);
 });
}

/** 多段同会话 WASM 回执（results 为每段 receipt）。 */
export type FlashSegmentsCoreResult = {
  status:'verified';
  chip:string;
  backend:string;
  results:FlashResult[];
  elapsedMs:number;
  segmentCount:number;
};

/**
 * 一次 WASM 会话写多段（连接一次、段间不复位）。
 * `image` 为各段 data 按序拼接；`segments` 给出每段在拼接缓冲中的 offset/length + manifest。
 */
export function flashSegmentsCore(
  port:SerialPort,
  request:{
    segments:{manifest:Manifest;offset:number;length:number}[];
    afterReset?:boolean;
    writeBlockBytes?:number;
  },
  image:Uint8Array,
  opts:FlashOptions={},
):Promise<FlashSegmentsCoreResult>{
  return withOperationLog('flash',opts.onLog,opts.signal,async emit=>{
    if(!request.segments?.length){
      throw hostFailure('manifest.invalid','prepare','flashSegmentsCore requires segments');
    }
    const first=withResolvedVariant(request.segments[0].manifest);
    if(!matchesPort(espProfile(first.target),port)){
      throw hostFailure('transport.bridge_mismatch','connect','Serial bridge mismatch');
    }
    const payload={
      op:'flashSegments',
      port:'web-serial',
      afterReset:request.afterReset!==false,
      keepPortOpen:!!opts.keepPortOpen,
      writeBlockBytes:request.writeBlockBytes??opts.writeBlockBytes,
      segments:request.segments.map(s=>({
        manifest:withResolvedVariant(s.manifest),
        offset:s.offset,
        length:s.length,
      })),
    };
    return runCore<FlashSegmentsCoreResult>(port, payload, image, opts, emit);
  });
}
export async function runCore<T>(port:SerialPort|undefined,request:Record<string,unknown>,input:Uint8Array,opts:FlashOptions={},emit?:(event:Diagnostic)=>void):Promise<T>{
 const operation=request.op;
 if(opts.onLog && !emit && (operation==='flash' || operation==='verify' || operation==='config')){
   return withOperationLog(operation,opts.onLog,opts.signal,observer=>runCore<T>(port,request,input,opts,observer));
 }
 let stage='prepare';
 const cancelled=()=>hostFailure('operation.cancelled',stage,'Operation cancelled',opts.signal?.reason);
 if(opts.signal?.aborted)throw cancelled();
 if(port)claim(port);
 let link: BrowserLink | undefined;
 let worker:Worker|undefined,abort:(()=>void)|undefined;
 let primary: FlashError | undefined;
 let inFlight:Promise<unknown>=Promise.resolve();
 // Rust 核心只能看到「打开失败」，看不到浏览器的异常类型；由绑定层记住是否是占口，
 // 收到 transport.open_failed 时再改成 transport.busy。
 let portBusy=false;
 // JSPI 把串口异常收成 -1，Rust 只能报 transport.io / timeout。绑定层记住拔线，
 // 结束时再改成 transport.disconnected，页面才能稳定提示「设备连接已断开」。
 let portLost=false;
 const lostRewrite=new Set(['transport.io','transport.timeout','transport.open_failed','chip.not_detected']);
 // 只有 Rust 成功收尾并确实保留了口（未发 close）时才保口；任何失败都走原来的关口逻辑。
 let succeeded=false;
 try{
   const transport = port?new BrowserLink(port,request.op!=='config'):undefined;
   link = transport;
   worker=new Worker(opts.workerURL??new URL('./core-worker.js',import.meta.url),{type:'module'});
   const w=worker,bytes=Uint8Array.from(input),info=port?.getInfo()??{};
   return await new Promise<T>((resolve,reject)=>{
     abort=()=>{w.terminate();reject(cancelled());};
     opts.signal?.addEventListener('abort',abort,{once:true});
     if(opts.signal?.aborted){abort();return;}
     w.onerror = event => reject(hostFailure('core.internal',stage,'WebAssembly worker failed',event));
     w.onmessageerror = () => reject(hostFailure('core.internal',stage,'Worker message decoding failed'));
     w.onmessage = ({data}) => {
       if(data.type === 'log'){
         stage = data.event.stage;
         emit?.(data.event);
         return;
       }
       if(data.type === 'progress'){
         if(data.value.stage !== 'retry' && data.value.stage !== 'readback-retry') stage = data.value.stage;
         try { opts.onProgress?.(data.value); } catch(cause) { reject(cause); }
         return;
       }
       if(data.type === 'finish'){
         if(data.failure) {
           let failure=data.failure;
           if(portBusy && failure.code==='transport.open_failed')
             failure={...failure,code:'transport.busy',message:'Serial port is in use by another connection'};
           // 占口优先：open 阶段的 NetworkError 仍是占用，不能改成掉线。
           else if(portLost && lostRewrite.has(failure.code))
             failure={...failure,code:'transport.disconnected',message:'Serial port disconnected'};
           reject(new FlashError(failure));
         } else {
           try { const parsed=JSON.parse(data.result);succeeded=true;resolve(parsed); }
           catch(cause) { reject(hostFailure('core.internal',stage,'Invalid Rust result',cause)); }
         }
         return;
       }
       if(!transport){reject(hostFailure('core.internal',stage,'Unexpected offline serial request'));return;}
       inFlight=transport.dispatch(data.op,data.args).then(value=>{
         const copy=value?Uint8Array.from(value):undefined;
         w.postMessage({type:'reply',id:data.id,value:copy},copy?[copy.buffer]:[]);
       }).catch(cause=>{
         if(data.op==='open' && openBusy(cause))portBusy=true;
         // 打开失败里的 NetworkError 继续走占用；读写阶段的掉线才记下来。
         else if(data.op!=='open' && isSerialDisconnect(cause))portLost=true;
         w.postMessage({type:'reply',id:data.id,error:'Serial input/output failed'});
       });
     };
     w.postMessage({type:'start',request,bytes,logs:!!emit || (operation==='config' && !!opts.signal),vid:info.usbVendorId??0,pid:info.usbProductId??0},[bytes.buffer]);
   });
 }catch(cause){
   primary=cause instanceof FlashError ? cause : hostFailure('core.internal',stage,'Flash operation failed',cause);
   throw primary;
 }finally{
   if(abort)opts.signal?.removeEventListener('abort',abort);
   if(worker){worker.onmessage=null;worker.terminate();}
   try{
     await inFlight;
     if(succeeded && request.keepPortOpen===true && link?.isOpen)await link.retain();
     else await link?.close();
   }catch(cause){
     const cleanup=hostFailure('transport.close_failed','reset','Could not close the serial port',cause);
     if(!primary)throw cleanup;
     primary.cleanup ??= cleanup;
   }finally{if(port)release(port);}
 }
}
