// One reader per open session. A timed-out call leaves its pending read for
// the next call, so bytes received across deadline boundaries are preserved.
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
   // 即使本会话未标记 opened，也要释放 leave-open / 上次失败留下的流，否则再次 open 必失败
   try{if(this.reader){try{await this.reader.cancel();}finally{this.reader.releaseLock();}}}
   catch{/* */}
   this.reader=undefined;this.pending=undefined;
   if(this.port.readable||this.port.writable||this.opened){
     try{await this.port.close();}catch{/* already closed */}
   }
   this.opened=false;
 }
 async open(rate:number){
   // Hub 可能已打开口或流锁定：先关再开，避免 transport.open_failed
   if(this.opened||this.port.readable||this.port.writable){
     await this.close();
     await new Promise(r=>setTimeout(r,80));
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
