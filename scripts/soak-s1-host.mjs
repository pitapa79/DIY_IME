// #109 long-run check: S1 on the actual ordinary Host for a fixed duration.
// Mixes paced bursts (20/100 ms), cancellations, Worker crashes, idle periods
// longer than the 60 s Worker idle limit, plan replacements and protection.
// Every latest input must be correct; Host memory, Worker count and physical
// reservations are sampled; at the end every Worker process must be gone.
//
// usage: node soak-s1-host.mjs HOST MANAGER WORKER DLL OFFICIAL OUT_JSON [--minutes N]
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {createInterface} from 'node:readline';
import {readFileSync,writeFileSync,mkdtempSync,rmSync,existsSync,readdirSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {setTimeout as delay} from 'node:timers/promises';
const argv=process.argv.slice(2);
const [hostExe,managerExe,worker,dll,official,out]=argv;
if(!out)throw Error('usage: HOST MANAGER WORKER DLL OFFICIAL OUT_JSON [--minutes N]');
const minutes=Number(argv[argv.indexOf('--minutes')+1]||30);
// --s0: the same workload with S1 off, as a Host memory baseline.
const s0=argv.includes('--s0');
const root=mkdtempSync(join(tmpdir(),'diyime-s1-soak-'));
class Client {
 constructor(exe,config){this.serial=0;this.pending=new Map();this.child=spawn(exe,[config],{windowsHide:true,stdio:'pipe'});this.stderr=[];this.child.stderr.on('data',d=>this.stderr.push(d));this.ended=new Promise(r=>this.child.on('close',code=>{for(const p of this.pending.values())p.reject(Error('Host ended '+code));r(code);}));createInterface({input:this.child.stdout}).on('line',line=>{const v=JSON.parse(line),p=this.pending.get(v.id);if(p){this.pending.delete(v.id);p.resolve(v);}});}
 send(operation,payload=Buffer.alloc(0)){const id=String(++this.serial),json=Buffer.from(JSON.stringify({id,operation})),header=Buffer.alloc(12);header.writeUInt32LE(json.length);header.writeBigUInt64LE(BigInt(payload.length),4);const a=new Promise((res,rej)=>this.pending.set(id,{resolve:res,reject:rej}));this.child.stdin.write(Buffer.concat([header,json,payload]));return a;}
 async call(operation,payload){const r=await this.send(operation,payload);assert.equal(r.ok,true,JSON.stringify(r.error));return r.data;}
 async close(){this.child.stdin.end();assert.equal(await this.ended,0,Buffer.concat(this.stderr).toString());}
}
async function until(check,ms=60000){const end=performance.now()+ms;for(;;){const v=await check();if(v)return v;if(performance.now()>end)throw Error('did not settle');await delay(2);}}
// The Host-wide runtime store (verified worker.exe/wasmtime.dll copies) and
// the empty AppContainer probe directory persist by design; anything else
// left in the Worker workspace after Host exit is a leftover.
const leftover=dir=>existsSync(dir)?readdirSync(dir,{recursive:true}).map(n=>String(n).replaceAll('\\','/')).filter(n=>n!=='target'&&n!=='target/appcontainer-probes'&&n!=='target/runtime-store'&&!n.startsWith('target/runtime-store/')):[];
const alive=pid=>{try{process.kill(pid,0);return true;}catch(e){return e.code==='EPERM';}};
const kinds=['demo.identity','demo.uppercase','demo.branch','experimental.text-concat','text.romaji-to-hiragana','experimental.hiragana-katakana','experimental.text-prefix'];
const packageManager={officialRoot:official,dataRoot:join(root,'data'),workspace:join(root,'workers'),worker,runtimeDll:dll,policy:{processMemoryBytes:536870912,wasmMemoryBytes:134217728,fuelPerCall:50000000,walltimeMs:30000,terminationGraceMs:5}};
const resourcePolicy={maxActiveRuns:4,maxPhysicalJobs:24,maxObservers:16,maxQueuedJobs:64,maxQueuedInputBytes:1048576,maxRetainedRuns:16,maxRetainedBytes:33554432,maxResultBytesPerRun:1048576,retentionMs:60000,cancelGraceMs:5,maxDedupeEntries:128,maxTombstones:128,queueWaitMs:null};
writeFileSync(join(root,'manager.json'),JSON.stringify(packageManager));
const hostPath=join(root,'host.json');writeFileSync(hostPath,JSON.stringify({packageManager,resourcePolicy,permissionRoot:join(root,'permissions'),requestBytes:1048576,responseBytes:16777216,...(s0?{}:{s1Retention:{maxWorkers:20}})}));
const ids=[...Array(20)].map((_,i)=>'n'+i);
const serial={graph:{version:1,nodes:[{id:'input',kind:'input.text',version:1},...ids.map((id,i)=>({id,kind:i%2?'demo.identity':'demo.uppercase',version:1}))],edges:ids.map((id,i)=>({from:{node:i?ids[i-1]:'input',port:'out'},to:{node:id,port:'in'}}))},target:{node:'n19',port:'out'},text:i=>'soak'+i,expect:t=>t.toUpperCase()};
const kana={か:'カ',き:'キ',く:'ク',け:'ケ',こ:'コ'},rom={ka:'か',ki:'き',ku:'く',ke:'け',ko:'こ'};
const merge={graph:{version:1,nodes:[{id:'input',kind:'input.text',version:1},{id:'kana',kind:'text.romaji-to-hiragana',version:1},{id:'kata',kind:'experimental.hiragana-katakana',version:1},{id:'head',kind:'experimental.text-prefix',version:1,config:{count:1}},{id:'join',kind:'experimental.text-concat',version:1,config:{separator:'-'}},{id:'gate',kind:'demo.branch',version:1,config:{take:'yes'}},{id:'never',kind:'demo.uppercase',version:1}],
 edges:[{from:{node:'input',port:'out'},to:{node:'kana',port:'in'}},{from:{node:'kana',port:'out'},to:{node:'kata',port:'in'}},{from:{node:'kana',port:'out'},to:{node:'head',port:'in'}},{from:{node:'kata',port:'out'},to:{node:'join',port:'a'}},{from:{node:'head',port:'out'},to:{node:'join',port:'b'}},{from:{node:'join',port:'out'},to:{node:'gate',port:'in'}},{from:{node:'gate',port:'no'},to:{node:'never',port:'in'}}]},
 target:{node:'gate',port:'yes'},text:i=>Object.keys(rom)[i%5],expect:t=>kana[rom[t]]+'-'+rom[t]};
let manager,host,plan,revision=0,start=0,active=serial;
const log={events:{},latest:{correct:0,wrong:0,other:{}},samples:[],errors:[]};
const bump=(k,n=1)=>log.events[k]=(log.events[k]??0)+n;
async function activate(config){const review=await host.call({method:'prepare',graph:config.graph});if(review.missing.length)await host.call({method:'approve',reviewId:review.reviewId,ids:review.missing.map(r=>r.id),save:false});await host.call({method:'activate',reviewId:review.reviewId});plan=(await host.call({method:'status'})).state.activePlanVersion;active=config;bump('activations');}
async function issue(i){revision++;const text=active.text(i);await host.call({method:'invalidateInput',expectedPlanVersion:plan,revision});const t=performance.now();const r=await host.send({method:'run',request:{startKey:String(++start),expectedPlanVersion:plan,targets:[active.target],input:{revision,text,mode:'compose'}}});return {t,text,ok:r.ok,key:r.ok?r.data.receipt.key:null,error:r.ok?null:r.error?.code,config:active};}
async function settle(e){if(!e.ok)return 'rejected-'+e.error;const s=await until(async()=>{const {snapshot}=await host.call({method:'getRun',key:e.key});return snapshot.state==='terminal'?snapshot:null;});const p=s.result?.ports?.find(x=>x.endpoint.node===e.config.target.node&&x.endpoint.port===e.config.target.port);const r=s.result?.reason;return r==='completed'?(p?.value?.packet?.root?.text===e.config.expect(e.text)?'correct':'wrong'):r;}
async function burst(interval,n){const issued=[];for(let i=0;i<n;i++){const t0=performance.now();issued.push(await issue(start+1));const w=interval-(performance.now()-t0);if(i<n-1&&w>0)await delay(w);}let last;for(const e of issued)last=await settle(e);if(last==='correct')log.latest.correct++;else if(last==='wrong')log.latest.wrong++;else log.latest.other[last]=(log.latest.other[last]??0)+1;bump('inputs',n);}
function hostMemory(){const r=spawnSync('powershell.exe',['-NoProfile','-Command',`(Get-Process -Id ${host.child.pid}).PrivateMemorySize64`],{encoding:'utf8',windowsHide:true});return Number(r.stdout.trim())||null;}
async function sample(){const s=await host.call({method:'status'});log.samples.push({atS:Math.round(performance.now()/1000),hostPrivateBytes:hostMemory(),s1Workers:s.s1?s.s1.workers.filter(w=>w.processId).length:0,physicalJobs:s.physical.physicalJobs,workerProcesses:s.workerProcesses});assert(s.physical.physicalJobs<=resourcePolicy.maxPhysicalJobs);}
try{
 manager=new Client(managerExe,join(root,'manager.json'));
 const frames=kinds.map(kind=>{const manifest=readFileSync(join(official,kind+'.manifest.json')),module=readFileSync(join(official,'official.wasm')),header=Buffer.alloc(24);header.write('DIY2NODE');header.writeUInt32LE(1,8);header.writeUInt32LE(manifest.length,12);header.writeBigUInt64LE(BigInt(module.length),16);const frame=Buffer.concat([header,manifest,module]),size=Buffer.alloc(8);size.writeBigUInt64LE(BigInt(frame.length));return Buffer.concat([size,frame]);});
 const c=Buffer.alloc(4);c.writeUInt32LE(frames.length);const review=await manager.call({method:'review'},Buffer.concat([c,...frames]));await manager.call({method:'commit',reviewId:review.reviewId,allowDowngrade:false,allowSameVersionRebuild:false});await manager.close();manager=undefined;
 host=new Client(hostExe,hostPath);await activate(serial);
 const end=performance.now()+minutes*60000;let round=0;const seen=new Set();
 while(performance.now()<end){
  round++;
  try{
   await burst(20,10);await burst(100,5);
   if(round%3===0){const e=await issue(start+1);if(e.ok)await host.send({method:'cancelRun',key:e.key});await settle(e);bump('cancellations');await burst(20,3);}
   if(round%5===0&&!s0){const s=await host.call({method:'status'});const w=s.s1.workers.find(x=>x.processId);if(w){spawnSync('taskkill.exe',['/F','/PID',String(w.processId)],{windowsHide:true});bump('workerCrashes');}await burst(20,3);}
   if(round%7===0){await activate(active===serial?merge:serial);await burst(20,3);}
   if(round%11===0){await host.call({method:'protection',enabled:true});await until(async()=>{const s=await host.call({method:'status'});return s.workerProcesses===0&&s.physical.physicalJobs===0;});await host.call({method:'protection',enabled:false});await activate(active);bump('protections');await burst(20,3);}
   if(round%13===0){await delay(65000);bump('idlePeriods');await burst(20,3);}
   const s=await host.call({method:'status'});for(const w of s.s1?.workers??[])if(w.processId)seen.add(w.processId);
   if(round%4===0)await sample();
  }catch(error){log.errors.push(String(error?.message??error));if(log.errors.length>20)throw error;}
 }
 await sample();
 const finalPids=[...seen];await host.close();host=undefined;
 const workerAlive=()=>{const live=finalPids.filter(alive);if(!live.length)return [];const r=spawnSync('powershell.exe',['-NoProfile','-Command',`Get-Process -Id ${live.join(',')} -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Id) $($_.ProcessName)" }`],{encoding:'utf8',windowsHide:true});return r.stdout.trim().split(/\r?\n/).filter(l=>/ (worker|diy-ime2-wasm-worker)$/i.test(l));};
 // PIDs are reused over a long run: a live PID is a leftover only while it is still a Worker image.
 await until(async()=>workerAlive().length===0,15000).then(()=>log.reclaimed=true,()=>{log.reclaimed=false;log.liveWorkers=workerAlive();});
 log.workspaceLeftover=leftover(packageManager.workspace).slice(0,50);log.workspaceEmpty=log.workspaceLeftover.length===0;
 log.rounds=round;log.minutes=minutes;log.distinctWorkerProcesses=finalPids.length;
 const commit=spawnSync('git',['rev-parse','HEAD'],{encoding:'utf8'}).stdout.trim();
 writeFileSync(out,JSON.stringify({format:'s1-host-soak-v1',issue:109,mode:s0?'s0':'s1',commit,date:new Date().toISOString(),...log},null,1));
 console.log(`soak ${minutes} min: ${round} rounds, latest correct ${log.latest.correct}, wrong ${log.latest.wrong}, other ${JSON.stringify(log.latest.other)}, errors ${log.errors.length}, reclaimed ${log.reclaimed}, events ${JSON.stringify(log.events)}`);
 assert.equal(log.latest.wrong,0);assert.equal(log.reclaimed,true);
}finally{if(manager)await manager.close().catch(()=>{});if(host)await host.close().catch(()=>{});if(dirname(root)!==resolve(tmpdir())||!root.startsWith(join(tmpdir(),'diyime-s1-soak-')))throw Error('unexpected cleanup root');rmSync(root,{recursive:true,force:true,maxRetries:20,retryDelay:250});}
