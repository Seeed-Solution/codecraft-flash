import {FlashError,hostFailure} from './errors.js';
import {withOperationLog, type FlashLogEvent, type Diagnostic} from './log.js';
import {buildPlan,withResolvedVariant,type Manifest} from './plan.js';
import {espProfile} from './targets.js';
import {matchesPort} from './transport.js';
import {claim,release} from './port.js';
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
         if(data.failure) reject(new FlashError(data.failure));
         else {
           try { resolve(JSON.parse(data.result)); }
           catch(cause) { reject(hostFailure('core.internal',stage,'Invalid Rust result',cause)); }
         }
         return;
       }
       if(!transport){reject(hostFailure('core.internal',stage,'Unexpected offline serial request'));return;}
       inFlight=transport.dispatch(data.op,data.args).then(value=>{
         const copy=value?Uint8Array.from(value):undefined;
         w.postMessage({type:'reply',id:data.id,value:copy},copy?[copy.buffer]:[]);
       }).catch(()=>w.postMessage({type:'reply',id:data.id,error:'Serial input/output failed'}));
     };
     w.postMessage({type:'start',request,bytes,logs:!!emit || (operation==='config' && !!opts.signal),vid:info.usbVendorId??0,pid:info.usbProductId??0},[bytes.buffer]);
   });
 }catch(cause){
   primary=cause instanceof FlashError ? cause : hostFailure('core.internal',stage,'Flash operation failed',cause);
   throw primary;
 }finally{
   if(abort)opts.signal?.removeEventListener('abort',abort);
   if(worker){worker.onmessage=null;worker.terminate();}
   try{await inFlight;await link?.close();}catch(cause){
     const cleanup=hostFailure('transport.close_failed','reset','Could not close the serial port',cause);
     if(!primary)throw cleanup;
     primary.cleanup ??= cleanup;
   }finally{if(port)release(port);}
 }
}
