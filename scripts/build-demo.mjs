import {build} from '../web/node_modules/esbuild/lib/main.js';
import {execFileSync} from 'node:child_process';
import {cp,mkdir,mkdtemp,readdir,readFile,rm} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import path from 'node:path';
import {fileURLToPath} from 'node:url';
const root=fileURLToPath(new URL('../',import.meta.url));
const temp=await mkdtemp(path.join(tmpdir(),'mcu-sdk-consumer-'));
try {
  const {name,version}=JSON.parse(await readFile(path.join(root,'web/package.json'),'utf8'));
  const pkg=path.join(root,'dist',name.slice(1).replace('/','-')+'-'+version+'.tgz');
  execFileSync('npm',['install','--no-audit','--no-fund','--ignore-scripts','--prefix',temp,pkg],{stdio:'inherit'});
  const destination=path.join(root,'dist/site');
  await mkdir(destination,{recursive:true});
  await rm(path.join(destination,'wasm_exec.js'),{force:true});
  await rm(path.join(destination,'licenses/Go-LICENSE'),{force:true});
  const notices=path.join(destination,'licenses');
  await mkdir(notices,{recursive:true});
  const sdk=path.join(temp,'node_modules',name,'dist');
  for(const asset of ['core-worker.js','core.wasm']){
    await cp(path.join(sdk,asset),path.join(destination,asset));
  }
  await cp(path.join(sdk,'licenses'),notices,{recursive:true});
  const webAdbModules=path.join(temp,'node_modules','@yume-chan');
  for(const library of await readdir(webAdbModules))
    await cp(path.join(webAdbModules,library,'LICENSE'),path.join(notices,`yume-chan-${library}.txt`));
  for(const name of ['atob-lite','esptool-js','pako','spark-md5'])
    await rm(path.join(notices,name+'.txt'),{force:true});
  for(const page of ['index','arduino','recamera'])
    await cp(path.join(root,'examples',page+'.html'),path.join(destination,page+'.html'));
  for(const script of ['app','arduino','recamera'])
    await build({entryPoints:[path.join(root,'examples',script+'.js')],bundle:true,format:'esm',
      nodePaths:[path.join(temp,'node_modules')],outfile:path.join(destination,script+'.js')});
} finally {await rm(temp,{recursive:true,force:true});}
