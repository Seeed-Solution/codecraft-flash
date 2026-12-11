import http from 'node:http';
import {createReadStream} from 'node:fs';
import {fileURLToPath} from 'node:url';
const root=new URL('../dist/site/',import.meta.url);
const assets=new Map([['/','index.html'],['/index.html','index.html'],['/app.js','app.js'],['/arduino.html','arduino.html'],['/arduino.js','arduino.js'],['/recamera.html','recamera.html'],['/recamera.js','recamera.js'],['/core-worker.js','core-worker.js'],['/core.wasm','core.wasm']]);
const server=http.createServer((req,res)=>{
 const name=assets.get(new URL(req.url,'http://localhost').pathname);
 if(!name){res.writeHead(404).end();return;}
 res.setHeader('Content-Type',name.endsWith('.js')?'text/javascript':name.endsWith('.wasm')?'application/wasm':'text/html; charset=utf-8');
 const stream=createReadStream(fileURLToPath(new URL(name,root)));
 stream.on('error',()=>res.writeHead(404).end());stream.pipe(res);
});
server.listen(18765,'127.0.0.1',()=>console.log('http://127.0.0.1:18765/'));
