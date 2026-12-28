// One reader per open session. A timed-out call leaves its pending read for
// the next call, so bytes received across deadline boundaries are preserved.
import {isSerialDisconnect} from './port.js';

/** 拔线后的读写失败统一收成这一句，页面现有映射靠它识别掉线。 */
function disconnectError(cause?: unknown): Error {
  return cause instanceof Error && cause.message === 'Serial port disconnected'
    ? cause
    : new Error('Serial port disconnected', {cause});
}

/**
 * 上一次操作成功后按 keepPortOpen 保留下来的口：当时的波特率，以及（仅旧版 Chrome 降级时）仍被锁住的 reader。
 * 下一次 BrowserLink 开口时同波特率直接接管，不再 close/open：Watcher 的 CH342 开口可能复位应用。
 * 用 WeakMap 是为了口被页面丢弃后自动回收，不需要调用方额外清理。
 */
type Kept={rate:number;reader?:ReadableStreamDefaultReader<Uint8Array>;pending?:Promise<ReadableStreamReadResult<Uint8Array>>};
const retained=new WeakMap<SerialPort,Kept>();
export class BrowserLink {
 private reader?:ReadableStreamDefaultReader<Uint8Array>;
 private pending?:Promise<ReadableStreamReadResult<Uint8Array>>;
 private opened=false;
 private rate=0;
 private drainWrites:boolean;
 constructor(private port:SerialPort,drain=true){
   const info=port.getInfo();
   this.drainWrites=drain && info.usbVendorId===0x1a86 && info.usbProductId===0x55d2;
 }
 async close(){
   if(!this.opened)return;
   try{if(this.reader){try{await this.reader.cancel();}finally{this.reader.releaseLock();}}}
   finally{this.reader=undefined;this.pending=undefined;await this.port.close();this.opened=false;}
 }
 get isOpen(){return this.opened;}
 /**
  * 结束会话但不关口，让调用方可以直接 port.close() 或交给下一次操作接管。
  * 只释放 reader 的锁，不 cancel：cancel 会终结读流，部分浏览器里 port.readable 随之失效，接管就必须重新开口。
  * 旧版 Chrome 在有挂起的 read 时 releaseLock 会抛错，此时保留 reader 交给下一次操作，调用方需通过它关口。
  */
 async retain(){
   if(!this.opened)return;
   const reader=this.reader,pending=this.pending;
   this.reader=undefined;this.pending=undefined;this.opened=false;
   let kept:Kept={rate:this.rate};
   if(reader){
     pending?.catch(()=>{});
     try{reader.releaseLock();}catch{kept={rate:this.rate,reader,pending};}
   }
   retained.set(this.port,kept);
 }
 async open(rate:number){
   const kept=retained.get(this.port);
   if(kept){
     retained.delete(this.port);
     const readable=this.port.readable;
     if(kept.rate===rate && readable && (kept.reader || !readable.locked)){
       this.opened=true;this.rate=rate;
       this.reader=kept.reader??readable.getReader();this.pending=kept.pending;
       return;
     }
     // 波特率不同（Web Serial 不能直接改）、readable 已失效或调用方已经关过：按普通流程重新开口；已关的口 close 会抛，忽略。
     if(kept.reader){try{await kept.reader.cancel();}catch{/* 流已结束 */}try{kept.reader.releaseLock();}catch{/* 已释放 */}}
     if(this.port.readable||this.port.writable){try{await this.port.close();}catch{/* 已关闭 */}}
   }
   await this.port.open({baudRate:rate,bufferSize:65536});this.opened=true;this.rate=rate;
   this.reader=this.port.readable!.getReader();
 }
 async dispatch(op:string,args:any[]):Promise<Uint8Array|undefined>{
   switch(op){
   case 'open': await this.open(args[0]);return;
   case 'baud': {
     const p=this.port as SerialPort & {setBaudRate?:(baud:number)=>Promise<void>};
     if(p.setBaudRate){await p.setBaudRate(args[0]);this.rate=args[0];return;}
     await this.close();
     if(this.drainWrites)await new Promise(r=>setTimeout(r,50));
     await this.open(args[0]);return;
   }
   case 'drain':{const writer=this.port.writable!.getWriter();try{await writer.close();}finally{writer.releaseLock();}return;}
   case 'close': await this.close();return;
   case 'signals':await this.port.setSignals({dataTerminalReady:args[0],requestToSend:args[1]});return;
   case 'read':{
     // 拔线后 reader 可能已经没了；继续读会变成普通 IO 失败，页面就认不出掉线。
     if(!this.reader)throw disconnectError();
     this.pending??=this.reader.read();
     let timer:ReturnType<typeof setTimeout>|undefined;
     try{
       const result=await Promise.race([this.pending,new Promise<undefined>(r=>{timer=setTimeout(r,args[0]);})]);
       if(!result)return new Uint8Array();
       this.pending=undefined;if(result.done)throw disconnectError();return result.value;
     }catch(cause){
       if(isSerialDisconnect(cause))throw disconnectError(cause);
       throw cause;
     }finally{clearTimeout(timer);}
   }
   case 'write':{
     const [frame,burst,gap,percent=100]=args as [Uint8Array<ArrayBuffer>,number,number,number?];
     const step=burst||frame.length;
     if(!this.port.writable)throw disconnectError();
     try{
       for(let pos=0;pos<frame.length;pos+=step){
         const part=frame.subarray(pos,pos+step),writer=this.port.writable.getWriter();
         try{await writer.write(part);if(burst || this.drainWrites)await writer.close();}finally{writer.releaseLock();}
         if(burst){
           const until=performance.now()+part.length*10000/this.rate*percent/100+gap;
           while(performance.now()<until){/* measured CH342F inter-burst interval */}
         }
       }
     }catch(cause){
       // 写入中途拔线时 Chrome 常抛 NetworkError，不能再交给上层收成 transport.io。
       if(isSerialDisconnect(cause))throw disconnectError(cause);
       throw cause;
     }
     return;
   }
   default:throw Error('Invalid serial operation');
   }
 }
}
