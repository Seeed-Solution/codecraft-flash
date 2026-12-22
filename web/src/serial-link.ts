// One reader per open session. A timed-out call leaves its pending read for
// the next call, so bytes received across deadline boundaries are preserved.

/**
 * 上一次操作成功后按 keepPortOpen 保留下来的口 → 当时的波特率。
 * 下一次 BrowserLink 开口时同波特率直接接管，不再 close/open：Watcher 的 CH342 每次开口都会复位应用。
 * 用 WeakMap 是为了口被页面丢弃后自动回收，不需要调用方额外清理。
 */
const retained=new WeakMap<SerialPort,number>();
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
 /** 结束会话但不关口：释放 reader 让调用方或下一次操作接管，记下波特率供下次开口判断。 */
 async retain(){
   if(!this.opened)return;
   try{if(this.reader){try{await this.reader.cancel();}finally{this.reader.releaseLock();}}}
   finally{this.reader=undefined;this.pending=undefined;this.opened=false;retained.set(this.port,this.rate);}
 }
 async open(rate:number){
   const kept=retained.get(this.port);
   if(kept!==undefined){
     retained.delete(this.port);
     if(kept===rate && this.port.readable && !this.port.readable.locked){
       this.opened=true;this.rate=rate;this.reader=this.port.readable.getReader();return;
     }
     // 波特率不同（Web Serial 不能直接改）或调用方已经关过：按普通流程重新开口；已关的口 close 会抛，忽略。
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
     this.pending??=this.reader!.read();
     let timer:ReturnType<typeof setTimeout>|undefined;
     try{
       const result=await Promise.race([this.pending,new Promise<undefined>(r=>{timer=setTimeout(r,args[0]);})]);
       if(!result)return new Uint8Array();
       this.pending=undefined;if(result.done)throw Error('Serial port disconnected');return result.value;
     }finally{clearTimeout(timer);}
   }
   case 'write':{
     const [frame,burst,gap,percent=100]=args as [Uint8Array<ArrayBuffer>,number,number,number?];
     const step=burst||frame.length;
     for(let pos=0;pos<frame.length;pos+=step){
       const part=frame.subarray(pos,pos+step),writer=this.port.writable!.getWriter();
       try{await writer.write(part);if(burst || this.drainWrites)await writer.close();}finally{writer.releaseLock();}
       if(burst){
         const until=performance.now()+part.length*10000/this.rate*percent/100+gap;
         while(performance.now()<until){/* measured CH342F inter-burst interval */}
       }
     }
     return;
   }
   default:throw Error('Invalid serial operation');
   }
 }
}
