// Local inference end to end (#310): a Wasm Node declares inference.use, the user approves the
// separate inferenceUse request, and the isolated inference worker converts a reading with a
// user-registered zenz model. Requires DIY_IME_ZENZ_MODEL (the model is user-provided, so CI
// does not run this script).
// usage: node scripts/check-wasm-inference.mjs HOST PRODUCER WORKER DLL WASM RESOURCE_CONTRACT INFERENCE_WORKER LLAMA_RUNTIME
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {copyFileSync,mkdirSync,mkdtempSync,readFileSync,writeFileSync,rmSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {createHash} from 'node:crypto';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';

const [exe,producer,worker,dll,wasm,policyFile,inferenceWorker,runtime]=process.argv.slice(2);
if(!runtime)throw Error('usage: HOST PRODUCER WORKER DLL WASM RESOURCE_CONTRACT INFERENCE_WORKER LLAMA_RUNTIME');
const modelPath=process.env.DIY_IME_ZENZ_MODEL;
if(!modelPath)throw Error('DIY_IME_ZENZ_MODEL is required');
const root=mkdtempSync(join(tmpdir(),'diyime-inference-host-'));
const module=readFileSync(wasm);
const policy=JSON.parse(readFileSync(policyFile,'utf8')).resourceProfiles.bounded;
Object.assign(policy,{retentionMs:60000,maxPhysicalJobs:1,maxQueuedJobs:0});

// Register the model the same way crates/inference/src/registry.rs does.
const appData=join(root,'appdata'),models=join(appData,'models');mkdirSync(models,{recursive:true});
const sha=createHash('sha256').update(readFileSync(modelPath)).digest('hex');
copyFileSync(modelPath,join(models,`${sha}.gguf`));
writeFileSync(join(models,'models.json'),JSON.stringify({version:1,models:[{sha256:sha,profile:'zenz',name:'zenz-v3',bytes:readFileSync(modelPath).length,note:''}]}));

const limits={maxCalls:2,maxRequestBytes:4096,maxContinuationBytes:1024,requestMs:2000,budgetMs:10000};
const config={packageManager:{dataRoot:join(root,'data'),workspace:join(root,'workers'),worker,runtimeDll:dll,policy:{processMemoryBytes:536870912,wasmMemoryBytes:134217728,fuelPerCall:null,walltimeMs:null,terminationGraceMs:5}},
 permissionRoot:join(root,'permissions'),resourcePolicy:policy,requestBytes:1048576,responseBytes:16777216,
 inference:{bindings:{zenz:{model:sha,threads:4,context:512,memoryBytes:1073741824}},limits,workspace:join(root,'workers'),data:appData,worker:resolve(inferenceWorker),runtime:resolve(runtime)}};
const configPath=join(root,'host.json');writeFileSync(configPath,JSON.stringify(config));
function command(args,success=true){const r=spawnSync(producer,args,{windowsHide:true,encoding:'utf8'});if(success)assert.equal(r.status,0,r.stderr);else assert.notEqual(r.status,0);return r;}
class Client{
 constructor(){this.child=spawn(exe,[configPath],{stdio:'pipe',windowsHide:true});this.errors=[];this.child.stderr.on('data',b=>this.errors.push(b));this.pending=new Map();this.serial=0;
  this.ended=new Promise(resolve=>this.child.on('close',code=>{for(const p of this.pending.values())p.reject(Error('Host ended '+code+': '+Buffer.concat(this.errors)));this.pending.clear();resolve(code);}));
  createInterface({input:this.child.stdout}).on('line',line=>{const reply=JSON.parse(line),p=this.pending.get(reply.id);if(p){this.pending.delete(reply.id);p.resolve(reply);}});}
 send(operation){const id=String(++this.serial),json=Buffer.from(JSON.stringify({id,operation})),header=Buffer.alloc(12);header.writeUInt32LE(json.length);header.writeBigUInt64LE(0n,4);const promise=new Promise((resolve,reject)=>this.pending.set(id,{resolve,reject}));this.child.stdin.write(Buffer.concat([header,json]));return promise;}
 async call(operation){const r=await this.send(operation);assert(r.ok,JSON.stringify(r.error));return r.data;}
 async close(){this.child.stdin.end();assert.equal(await this.ended,0,Buffer.concat(this.errors).toString());}
}
async function until(check){const end=Date.now()+60000;for(;;){const value=await check();if(value)return value;if(Date.now()>end)throw Error('inference Host did not settle');await delay(20);}}
const reading='キョウハイイテンキデスネ';let host,sequence=0,revision=1;
const graph={version:1,nodes:[{id:'source',kind:'input.text',version:1},{id:'node',kind:'fixture.wasm',version:1,config:{mode:'inference'}}],edges:[{from:{node:'source',port:'out'},to:{node:'node',port:'in'}}]};
async function run(){const {receipt}=await host.call({method:'run',request:{startKey:String(++sequence),expectedPlanVersion:'1',targets:[{node:'node',port:'out'}],input:{revision:revision++,text:reading,mode:'compose'}}});
 return until(async()=>{const {snapshot}=await host.call({method:'getRun',key:receipt.key});return snapshot.state==='terminal'&&Object.values(snapshot.physical).every(n=>n===0)?snapshot:null;});}
try{
 const definition={kind:'fixture.wasm',version:1,inputs:[{port:{id:'in',dataType:{id:'text-packet',version:1},language:'ja-Latn',root:'text'},required:true}],outputs:[{id:'out',dataType:{id:'text-packet',version:1},language:null,root:'text'}],configSchema:{type:'object'},defaultConfig:{mode:'echo'}};
 const manifest=join(root,'manifest.json'),packed=join(root,'fixture.diynode');
 writeFileSync(manifest,JSON.stringify({packageId:'test.inference',version:'1.0.0',displayName:'Inference fixture',runtime:'wasm32',guestApiVersion:1,node:definition,moduleSha256:createHash('sha256').update(module).digest('hex'),capabilities:[{id:'inference.use',binding:'zenz'}]}));
 command(['pack',manifest,wasm,packed]);command(['import',config.packageManager.dataRoot,join(root,'install'),worker,dll,packed,'--commit']);
 host=new Client();
 const review=await host.call({method:'prepare',graph});
 assert.deepEqual(review.requests.map(r=>r.kind).sort(),['execute','inferenceUse','inputFlow']);
 const inference=review.requests.find(r=>r.kind==='inferenceUse');
 assert.equal(inference.inference.model,sha);assert.equal(inference.inference.binding,'zenz');assert.equal(inference.inference.profile,'zenz');
 // Without the separate inference consent the plan cannot activate.
 await host.call({method:'approve',reviewId:review.reviewId,ids:review.missing.filter(r=>r.kind!=='inferenceUse').map(r=>r.id),save:false});
 assert.equal((await host.send({method:'activate',reviewId:review.reviewId})).error.code,'permission-required');
 const second=await host.call({method:'prepare',graph});
 await host.call({method:'approve',reviewId:second.reviewId,ids:second.missing.map(r=>r.id),save:false});
 assert.equal((await host.call({method:'activate',reviewId:second.reviewId})).phase,'ready');
 const started=performance.now();const first=await run();const firstMs=performance.now()-started;
 const output=first.result.ports.find(p=>p.endpoint.node==='node').value;
 assert.equal(output.status,'data',JSON.stringify(first));
 assert.equal(output.packet.root.text,'今日はいい天気ですね');
 const again=performance.now();const second_run=await run();const warmMs=performance.now()-again;
 assert.equal(second_run.result.ports.find(p=>p.endpoint.node==='node').value.packet.root.text,'今日はいい天気ですね');
 const status=await host.call({method:'status'});assert.equal(status.workerProcesses,0);
 console.log(JSON.stringify({kind:'local-inference-e2e',firstMs:Math.round(firstMs),warmMs:Math.round(warmMs)}));
 console.log('Local inference: separate consent, isolated worker conversion and Wasm continuation passed.');
}finally{
 if(host)await host.close();
 if(dirname(root)!==resolve(tmpdir())||!root.startsWith(join(tmpdir(),'diyime-inference-host-')))throw Error('unexpected cleanup root');
 rmSync(root,{recursive:true,force:true,maxRetries:20,retryDelay:250});
}
