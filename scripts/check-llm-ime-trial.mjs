// Check an installed (or built) DIY IME the way the IME uses LLM conversion (#309), without
// touching the IME registration: official setup, node import, model registration, LLM selection,
// saved consent, then a fresh `--installed-ime` Host (as the IME starts it) converting a reading.
// It uses a temporary data folder, never %LOCALAPPDATA%\DIY_IME2.
// usage: node scripts/check-llm-ime-trial.mjs APP_FOLDER NODE_PACKAGE
//   APP_FOLDER: e.g. "C:\Program Files\DIY IME Developer\versions\<version>" (developer MSI, #306/#320)
//   NODE_PACKAGE: the experimental text.zenzai-convert .diynode
// environment: DIY_IME_ZENZ_MODEL=<zenz-v3 gguf>
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {mkdtempSync,readFileSync,writeFileSync,rmSync,mkdirSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';

const [appFolder,nodePackage]=process.argv.slice(2);
if(!appFolder||!nodePackage)throw Error('usage: APP_FOLDER NODE_PACKAGE');
const app=resolve(appFolder),bin=join(app,'bin');
const graphPath=new URL('../docs/examples/llm-zenzai-ime-graph.json',import.meta.url);
const modelPath=process.env.DIY_IME_ZENZ_MODEL;if(!modelPath)throw Error('DIY_IME_ZENZ_MODEL is required');
const data=mkdtempSync(join(tmpdir(),'diyime-llm-trial-'));
for(const name of ['nodes','workers','permissions','secrets','dictionaries'])mkdirSync(join(data,name));

// Framed request/response client used by the node manager and the Host.
class Framed{
 constructor(exe,args){this.child=spawn(exe,args,{stdio:'pipe',windowsHide:true,cwd:dirname(exe)});this.errors=[];this.child.stderr.on('data',b=>this.errors.push(b));this.pending=new Map();this.serial=0;
  this.ended=new Promise(r=>this.child.on('close',code=>{for(const p of this.pending.values())p.reject(Error('ended '+code+': '+Buffer.concat(this.errors)));this.pending.clear();r(code);}));
  createInterface({input:this.child.stdout}).on('line',line=>{const reply=JSON.parse(line),p=this.pending.get(reply.id);if(p){this.pending.delete(reply.id);p.resolve(reply);}});}
 send(operation,payload=Buffer.alloc(0)){const id=String(++this.serial),json=Buffer.from(JSON.stringify({id,operation})),header=Buffer.alloc(12);header.writeUInt32LE(json.length);header.writeBigUInt64LE(BigInt(payload.length),4);const p=new Promise((resolve,reject)=>this.pending.set(id,{resolve,reject}));this.child.stdin.write(Buffer.concat([header,json,payload]));return p;}
 async call(operation,payload){const r=await this.send(operation,payload);assert(r.ok,JSON.stringify(r.error));return r.data;}
 async close(){this.child.stdin.end();assert.equal(await this.ended,0,Buffer.concat(this.errors).toString());}
}
async function until(check){const end=Date.now()+90000;for(;;){const v=await check();if(v)return v;if(Date.now()>end)throw Error('did not settle');await delay(25);}}

try{
 // 1. Official setup, node import and model registration through the shipped node manager
 //    (the same configuration shape the Editor writes for its manager).
 const managerConfig={officialRoot:join(app,'official'),dataRoot:join(data,'nodes'),workspace:join(data,'workers'),worker:join(bin,'diy-ime2-wasm-worker.exe'),runtimeDll:join(app,'runtime','wasmtime.dll'),
  policy:{processMemoryBytes:536870912,wasmMemoryBytes:134217728,fuelPerCall:50000000,walltimeMs:30000,terminationGraceMs:5},modelData:data};
 writeFileSync(join(data,'manager.json'),JSON.stringify(managerConfig));
 const manager=new Framed(join(bin,'diy-ime2-node-manager.exe'),[join(data,'manager.json')]);
 let setup;for(let round=0;round<20;round++){setup=await manager.call({method:'bootstrap'});if(setup.complete)break;}assert(setup.complete,JSON.stringify(setup).slice(0,300));
 const review=await manager.call({method:'review'},(()=>{const pkg=readFileSync(resolve(nodePackage)),count=Buffer.alloc(4),len=Buffer.alloc(8);count.writeUInt32LE(1);len.writeBigUInt64LE(BigInt(pkg.length));return Buffer.concat([count,len,pkg]);})());
 await manager.call({method:'commit',reviewId:review.reviewId,allowDowngrade:false,allowSameVersionRebuild:false});
 const model=(await manager.call({method:'modelRegister',profile:'zenz',note:'trial check'},readFileSync(modelPath))).model;
 await manager.close();
 // 2. LLM selection exactly as the Editor's "LLM変換に使う" writes it.
 writeFileSync(join(data,'settings.json'),JSON.stringify({inference:{bindings:{zenz:{model:model.sha256,threads:4,context:512,memoryBytes:1073741824}},limits:{maxCalls:2,maxRequestBytes:4096,maxContinuationBytes:4096,requestMs:3000,budgetMs:10000}}}));
 const graph=JSON.parse(readFileSync(graphPath,'utf8'));
 const run=async(host,text)=>{const started=performance.now();
  const {receipt}=await host.call({method:'run',request:{startKey:'1',expectedPlanVersion:'1',targets:[{node:'convert',port:'out'},{node:'convert',port:'candidates'},{node:'hiragana',port:'out'}],input:{revision:1,text,mode:'finalize'}}});
  const snapshot=await until(async()=>{const {snapshot}=await host.call({method:'getRun',key:receipt.key});return snapshot.state==='terminal'&&Object.values(snapshot.physical).every(n=>n===0)?snapshot:null;});
  if(process.env.DIY_IME_TRIAL_DEBUG)console.error(JSON.stringify(snapshot.result.ports));const out=snapshot.result.ports.find(p=>p.endpoint.node==='convert'&&p.endpoint.port==='out').value;assert.equal(out.status,'data',JSON.stringify(snapshot).slice(0,600));
  return {text:out.packet.root.text,ms:Math.round(performance.now()-started)};};
 // 3. Consent saved once (the Editor's "選択した操作の許可を保存").
 let host=new Framed(join(bin,'diy-ime2-external-host.exe'),['--installed-ime',data]);
 const first=await host.call({method:'prepare',graph});
 assert(first.requests.some(r=>r.kind==='inferenceUse'&&r.inference.model===model.sha256),'inference consent requested');
 await host.call({method:'approve',reviewId:first.reviewId,ids:first.missing.map(r=>r.id),save:true});
 assert.equal((await host.call({method:'activate',reviewId:first.reviewId})).phase,'ready');
 const editor=await run(host,'kyouhaiitenkidesune');
 await host.close();
 // 4. A fresh Host, as the IME starts it, must need no new consent and convert.
 host=new Framed(join(bin,'diy-ime2-external-host.exe'),['--installed-ime',data]);
 const again=await host.call({method:'prepare',graph});
 assert.deepEqual(again.missing,[],'the IME reuses only saved consent');
 assert.equal((await host.call({method:'activate',reviewId:again.reviewId})).phase,'ready');
 const cold=await run(host,'kyouhaiitenkidesune');
 assert.equal(cold.text,'今日はいい天気ですね');
 await host.close();
 assert.equal(editor.text,'今日はいい天気ですね');
 console.log(JSON.stringify({kind:'llm-ime-trial',editorMs:editor.ms,imeColdMs:cold.ms,model:model.sha256}));
 console.log('LLM IME trial: setup, import, model, selection, saved consent and installed-IME conversion passed.');
}finally{
 if(dirname(data)!==resolve(tmpdir())||!data.startsWith(join(tmpdir(),'diyime-llm-trial-')))throw Error('unexpected cleanup root');
 try{rmSync(data,{recursive:true,force:true,maxRetries:20,retryDelay:250});}catch(error){console.warn("cleanup deferred: "+error.message);}
}
