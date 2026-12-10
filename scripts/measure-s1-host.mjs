// #109 measurement: S1 (Host-qualified per-Node retained Workers) against the
// ordinary S0 path, same binaries, same machine, on the actual ordinary Host.
// Records every sample with its outcome; nothing missing is counted as zero.
//
// usage: node measure-s1-host.mjs HOST MANAGER WORKER DLL OFFICIAL OUT_JSON [--samples N] [--quick]
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {createInterface} from 'node:readline';
import {createHash} from 'node:crypto';
import {readFileSync,writeFileSync,mkdtempSync,rmSync,readdirSync,existsSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir,cpus,totalmem,release} from 'node:os';
import {setTimeout as delay} from 'node:timers/promises';
const argv=process.argv.slice(2);
const [hostExe,managerExe,worker,dll,official,out]=argv;
if(!out)throw Error('usage: HOST MANAGER WORKER DLL OFFICIAL OUT_JSON [--samples N] [--quick]');
const option=name=>{const i=argv.indexOf(name);return i<0?undefined:argv[i+1];};
const quick=argv.includes('--quick');
const SAMPLES=Number(option('--samples')??(quick?30:200)),WARMUP=8,BURSTS=quick?3:10,BURST_INPUTS=10,TRIALS=quick?3:10;
const STAGES=quick?[1,4,20]:[1,2,4,8,16,20];
const root=mkdtempSync(join(tmpdir(),'diyime-s1-measure-'));
const sha=file=>createHash('sha256').update(readFileSync(file)).digest('hex');
class Client {
 constructor(exe,config){this.serial=0;this.pending=new Map();this.child=spawn(exe,[config],{windowsHide:true,stdio:'pipe'});this.stderr=[];this.child.stderr.on('data',d=>this.stderr.push(d));this.ended=new Promise(r=>this.child.on('close',code=>{for(const p of this.pending.values())p.reject(Error('Host ended '+code));r(code);}));createInterface({input:this.child.stdout}).on('line',line=>{const v=JSON.parse(line),p=this.pending.get(v.id);if(p){this.pending.delete(v.id);p.resolve(v);}});}
 send(operation,payload=Buffer.alloc(0)){const id=String(++this.serial),json=Buffer.from(JSON.stringify({id,operation})),header=Buffer.alloc(12);header.writeUInt32LE(json.length);header.writeBigUInt64LE(BigInt(payload.length),4);const a=new Promise((res,rej)=>this.pending.set(id,{resolve:res,reject:rej}));this.child.stdin.write(Buffer.concat([header,json,payload]));return a;}
 async call(operation,payload){const r=await this.send(operation,payload);assert.equal(r.ok,true,JSON.stringify(r.error));return r.data;}
 async close(){this.child.stdin.end();assert.equal(await this.ended,0,Buffer.concat(this.stderr).toString());}
}
async function until(check,ms=60000){const end=performance.now()+ms;for(;;){const v=await check();if(v)return v;if(performance.now()>end)throw Error('did not settle');await delay(1);}}
// The Host-wide runtime store (verified worker.exe/wasmtime.dll copies) and
// the empty AppContainer probe directory persist by design; anything else
// left in the Worker workspace after Host exit is a leftover.
const leftover=dir=>existsSync(dir)?readdirSync(dir,{recursive:true}).map(n=>String(n).replaceAll('\\','/')).filter(n=>n!=='target'&&n!=='target/appcontainer-probes'&&n!=='target/runtime-store'&&!n.startsWith('target/runtime-store/')):[];
const alive=pid=>{try{process.kill(pid,0);return true;}catch(e){return e.code==='EPERM';}};
const pct=(values,p)=>{if(!values.length)return null;const s=[...values].sort((a,b)=>a-b);return s[Math.min(s.length-1,Math.max(0,Math.ceil(p/100*s.length)-1))];};
const summary=values=>({n:values.length,p50:pct(values,50),p95:pct(values,95),p99:pct(values,99),max:values.length?Math.max(...values):null});
const round=v=>v==null?v:Math.round(v*1000)/1000;
const kinds=['demo.identity','demo.uppercase','demo.branch','experimental.text-concat','text.romaji-to-hiragana','experimental.hiragana-katakana','experimental.text-prefix'];
const packageManager={officialRoot:official,dataRoot:join(root,'data'),workspace:join(root,'workers'),worker,runtimeDll:dll,policy:{processMemoryBytes:536870912,wasmMemoryBytes:134217728,fuelPerCall:50000000,walltimeMs:30000,terminationGraceMs:5}};
const resourcePolicy={maxActiveRuns:4,maxPhysicalJobs:24,maxObservers:16,maxQueuedJobs:64,maxQueuedInputBytes:1048576,maxRetainedRuns:16,maxRetainedBytes:33554432,maxResultBytesPerRun:1048576,retentionMs:60000,cancelGraceMs:5,maxDedupeEntries:128,maxTombstones:128,queueWaitMs:null};
function hostConfig(name,s1){const path=join(root,name+'.json');writeFileSync(path,JSON.stringify({packageManager,resourcePolicy,permissionRoot:join(root,'permissions-'+name),requestBytes:1048576,responseBytes:16777216,...(s1?{s1Retention:{maxWorkers:20}}:{})}));return path;}
// Serial chains alternate uppercase/identity: the result is the uppercased input.
function chain(n){const ids=[...Array(n)].map((_,i)=>'n'+i);return {name:`serial-${n}`,nodes:n,graph:{version:1,nodes:[{id:'input',kind:'input.text',version:1},...ids.map((id,i)=>({id,kind:i%2?'demo.identity':'demo.uppercase',version:1}))],edges:ids.map((id,i)=>({from:{node:i?ids[i-1]:'input',port:'out'},to:{node:id,port:'in'}}))},target:{node:ids.at(-1),port:'out'},executed:n,expect:t=>t.toUpperCase()};}
const branchMerge={name:'branch-merge',nodes:6,graph:{version:1,nodes:[{id:'input',kind:'input.text',version:1},{id:'kana',kind:'text.romaji-to-hiragana',version:1},{id:'kata',kind:'experimental.hiragana-katakana',version:1},{id:'head',kind:'experimental.text-prefix',version:1,config:{count:1}},{id:'join',kind:'experimental.text-concat',version:1,config:{separator:'-'}},{id:'gate',kind:'demo.branch',version:1,config:{take:'yes'}},{id:'never',kind:'demo.uppercase',version:1}],
 edges:[{from:{node:'input',port:'out'},to:{node:'kana',port:'in'}},{from:{node:'kana',port:'out'},to:{node:'kata',port:'in'}},{from:{node:'kana',port:'out'},to:{node:'head',port:'in'}},{from:{node:'kata',port:'out'},to:{node:'join',port:'a'}},{from:{node:'head',port:'out'},to:{node:'join',port:'b'}},{from:{node:'join',port:'out'},to:{node:'gate',port:'in'}},{from:{node:'gate',port:'no'},to:{node:'never',port:'in'}}]},
 target:{node:'gate',port:'yes'},executed:5,expect:null};
const romaji=['ka','ki','ku','ke','ko','sa','shi','su','se','so'],kanaOf={ka:'か',ki:'き',ku:'く',ke:'け',ko:'こ',sa:'さ',shi:'し',su:'す',se:'せ',so:'そ'},kataOf={か:'カ',き:'キ',く:'ク',け:'ケ',こ:'コ',さ:'サ',し:'シ',す:'ス',せ:'セ',そ:'ソ'};
branchMerge.expect=t=>{const k=kanaOf[t];return kataOf[k]+'-'+k;};
// Session state for one Host and one active plan.
class Session {
 constructor(host,config){this.host=host;this.config=config;this.revision=0;this.start=0;this.trace='0';this.dropped=0;this.events=[];}
 async activate(){const review=await this.host.call({method:'prepare',graph:this.config.graph});if(review.missing.length)await this.host.call({method:'approve',reviewId:review.reviewId,ids:review.missing.map(r=>r.id),save:false});await this.host.call({method:'activate',reviewId:review.reviewId});this.plan=(await this.host.call({method:'status'})).state.activePlanVersion;}
 text(i){return this.config.name==='branch-merge'?romaji[i%romaji.length]:'s1'+'abcdefghij'[i%10]+i;}
 // Issue one input: invalidate the previous revision, then run. Returns the
 // receipt and the issue time (client clock) without waiting for the result.
 async issue(i){this.revision++;const text=this.text(i);await this.host.call({method:'invalidateInput',expectedPlanVersion:this.plan,revision:this.revision});const issued=performance.now();const reply=await this.host.send({method:'run',request:{startKey:String(++this.start),expectedPlanVersion:this.plan,targets:[this.config.target],input:{revision:this.revision,text,mode:'compose'}}});return {issued,text,revision:this.revision,ok:reply.ok,error:reply.ok?null:reply.error?.code,key:reply.ok?reply.data.receipt.key:null};}
 async settle(entry){if(!entry.ok)return {...entry,outcome:'rejected-'+entry.error};const snapshot=await until(async()=>{const {snapshot}=await this.host.call({method:'getRun',key:entry.key});return snapshot.state==='terminal'?snapshot:null;});const observed=performance.now();const port=snapshot.result?.ports?.find(p=>p.endpoint.node===this.config.target.node&&p.endpoint.port===this.config.target.port);const text=port?.value?.packet?.root?.text;let outcome=snapshot.result?.reason??(snapshot.current===false?'superseded-not-current':'no-result-'+snapshot.result?.delivery);if(outcome==='completed')outcome=text===this.config.expect(entry.text)?'correct':'wrong';return {...entry,observed,elapsed:observed-entry.issued,outcome,delivery:snapshot.result?.delivery,current:snapshot.current};}
 async readTrace(){for(;;){const {trace}=await this.host.call({method:'traceRead',after:this.trace,limit:256});this.dropped=Math.max(this.dropped,trace.dropped);this.events.push(...trace.events);if(trace.nextSequence===this.trace||!trace.events.length){this.trace=trace.nextSequence;return;}this.trace=trace.nextSequence;}}
}
// Per-node ready→resolved (µs) and per-run accepted→core-result-ready from
// the Host trace. ready→resolved bounds the S1 base overhead from above: it
// also contains the guest's own (trivial) processing.
function traceSummary(events,runs){const byRun=new Map();for(const e of events){if(!runs.has(e.run))continue;let r=byRun.get(e.run);if(!r){r={nodes:new Map()};byRun.set(e.run,r);}const at=Number(e.atUs);if(e.event==='run-accepted')r.accepted=at;if(e.event==='core-result-ready')r.ready??=at;if(e.node){let n=r.nodes.get(e.node);if(!n){n={};r.nodes.set(e.node,n);}if(e.nodeKind)n.kind=e.nodeKind;if(e.event==='node-ready')n.ready??=at;if(e.event==='node-resolved')n.resolved??=at;}}
 const node=[],run=[];let unmatched=0;for(const id of runs){const r=byRun.get(id);if(!r||r.accepted==null||r.ready==null){unmatched++;continue;}run.push((r.ready-r.accepted)/1000);for(const n of r.nodes.values()){if(n.kind!=='input.text'&&n.ready!=null&&n.resolved!=null)node.push((n.resolved-n.ready)/1000);}}
 return {nodeReadyToResolvedMs:summary(node),runAcceptedToCoreResultMs:summary(run),unmatchedRuns:unmatched};}
function memoryOf(pids){if(!pids.length)return null;const r=spawnSync('powershell.exe',['-NoProfile','-Command',`Get-Process -Id ${pids.join(',')} -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Id) $($_.PrivateMemorySize64) $($_.WorkingSet64)" }`],{encoding:'utf8',windowsHide:true});const rows=r.stdout.trim().split(/\r?\n/).filter(Boolean).map(l=>l.split(' ').map(Number));return {processes:rows.length,privateBytes:summary(rows.map(r=>r[1])),workingSetBytes:summary(rows.map(r=>r[2])),note:'per-process values; working sets share pages and are not summed as RAM'};}
const runId=key=>Number(key.runId);
async function measure(mode,config){
 const host=new Client(hostExe,hostConfig(`${mode}-${config.name}`,mode==='s1'));
 const result={mode,config:config.name,nodes:config.nodes};
 try{
  const s=new Session(host,config);await s.activate();await host.call({method:'traceStart'});
  // Cold: the first input right after activation (S1 Workers still starting).
  const cold=await s.settle(await s.issue(0));result.cold={elapsedMs:round(cold.elapsed),outcome:cold.outcome};
  let status=await host.call({method:'status'});
  if(mode==='s1'){status=await until(async()=>{const st=await host.call({method:'status'});return st.s1.workers.every(w=>w.ready&&w.processId)?st:null;});result.qualification={qualified:status.s1.qualified.length,refused:status.s1.refused};}
  const pids=mode==='s1'?status.s1.workers.map(w=>w.processId):[];
  // Warm sequential.
  for(let i=0;i<WARMUP;i++){await s.settle(await s.issue(i+1));await s.readTrace();}s.events=[];const droppedBefore=s.dropped;
  const warm=[];for(let i=0;i<SAMPLES;i++){warm.push(await s.settle(await s.issue(i+100)));await s.readTrace();}await s.readTrace();
  const traced=traceSummary(s.events,new Set(warm.filter(w=>w.key).map(w=>runId(w.key))));result.warm={outcomes:count(warm.map(w=>w.outcome)),expectedNodeSamples:warm.filter(w=>w.key).length*config.executed,clientMs:summary(warm.filter(w=>w.outcome==='correct').map(w=>w.elapsed)),trace:traced,traceDroppedBeforeSamples:droppedBefore,traceDropped:s.dropped};
  if(mode==='s1'){const st=await host.call({method:'status'});result.warm.sameWorkers=JSON.stringify(st.s1.workers.map(w=>w.processId))===JSON.stringify(pids);result.memory=memoryOf(pids);}
  // Paced bursts: inputs every 100 ms / 20 ms; only the latest must be correct.
  result.paced={};for(const interval of [100,20]){const latest=[],all=[];for(let b=0;b<BURSTS;b++){const issued=[];for(let i=0;i<BURST_INPUTS;i++){const t0=performance.now();issued.push(await s.issue(1000+b*BURST_INPUTS+i));const wait=interval-(performance.now()-t0);if(i<BURST_INPUTS-1&&wait>0)await delay(wait);}const settled=[];for(const e of issued)settled.push(await s.settle(e));all.push(...settled);latest.push(settled.at(-1));await delay(150);}
   result.paced[interval+'ms']={inputs:all.length,outcomes:count(all.map(e=>e.outcome)),latestOutcomes:count(latest.map(e=>e.outcome)),latestRecoveryMs:summary(latest.filter(e=>e.outcome==='correct').map(e=>e.elapsed))};}
  // Cancellation, then the next input's recovery.
  {const rec=[],cancelled=[];for(let t=0;t<TRIALS;t++){const e=await s.issue(2000+t);if(e.ok)await host.send({method:'cancelRun',key:e.key});cancelled.push((await s.settle(e)).outcome);const next=await s.settle(await s.issue(2100+t));rec.push(next);}result.cancelRecovery={cancelled:count(cancelled),nextOutcomes:count(rec.map(r=>r.outcome)),nextMs:summary(rec.filter(r=>r.outcome==='correct').map(r=>r.elapsed))};}
  // Fault: terminate one S1 Worker externally, then the next input.
  if(mode==='s1'){const rec=[];for(let t=0;t<TRIALS;t++){let phase='ready';try{const st=await until(async()=>{const x=await host.call({method:'status'});return x.s1.workers.every(w=>w.ready&&w.processId)?x:null;},15000);const victim=st.s1.workers[t%st.s1.workers.length];phase='kill';const killed=spawnSync('taskkill.exe',['/F','/PID',String(victim.processId)],{encoding:'utf8',windowsHide:true});phase='exit '+killed.status+' '+(killed.stderr||'').trim();await until(async()=>!alive(victim.processId),15000);var victimId=victim.nodeId;}catch(e){throw Error('fault phase '+phase+': '+e.message+' '+JSON.stringify((await host.call({method:'status'})).s1.workers));}const next=await s.settle(await s.issue(3000+t));rec.push({...next,victim:victimId});}
   result.faultRecovery={nextOutcomes:count(rec.map(r=>r.outcome)),nextMs:summary(rec.filter(r=>r.outcome==='correct').map(r=>r.elapsed))};}
  // Final reclamation: close the Host; every Worker process must be gone.
  const finalPids=mode==='s1'?(await host.call({method:'status'})).s1.workers.map(w=>w.processId).filter(Boolean):[];
  await host.close();
  await until(async()=>finalPids.every(p=>!alive(p)),10000).then(()=>result.reclaimed=true,()=>result.reclaimed=false);
  result.workspaceLeftover=leftover(packageManager.workspace).slice(0,20);result.workspaceEmpty=result.workspaceLeftover.length===0;
 }catch(error){result.error=String(error?.stack??error);try{await host.close();}catch{}}
 result.stderr=Buffer.concat(host.stderr).toString().slice(0,6000);
 return result;
}
function count(values){const c={};for(const v of values)c[v]=(c[v]??0)+1;return c;}
function roundAll(v){if(typeof v==='number')return round(v);if(Array.isArray(v))return v.map(roundAll);if(v&&typeof v==='object')return Object.fromEntries(Object.entries(v).map(([k,x])=>[k,roundAll(x)]));return v;}
let manager;
writeFileSync(join(root,'manager.json'),JSON.stringify(packageManager));
try{
 manager=new Client(managerExe,join(root,'manager.json'));
 const frames=kinds.map(kind=>{const manifest=readFileSync(join(official,kind+'.manifest.json')),module=readFileSync(join(official,'official.wasm')),header=Buffer.alloc(24);header.write('DIY2NODE');header.writeUInt32LE(1,8);header.writeUInt32LE(manifest.length,12);header.writeBigUInt64LE(BigInt(module.length),16);const frame=Buffer.concat([header,manifest,module]),size=Buffer.alloc(8);size.writeBigUInt64LE(BigInt(frame.length));return Buffer.concat([size,frame]);});
 const c=Buffer.alloc(4);c.writeUInt32LE(frames.length);const review=await manager.call({method:'review'},Buffer.concat([c,...frames]));await manager.call({method:'commit',reviewId:review.reviewId,allowDowngrade:false,allowSameVersionRebuild:false});await manager.close();manager=undefined;
 const only=option('--configs')?.split(',');const configs=[...STAGES.map(chain),branchMerge].filter(c=>!only||only.includes(c.name));const results=[];
 // Alternate the order of S1 and S0 per configuration.
 for(const [i,config] of configs.entries()){for(const mode of i%2?['s0','s1']:['s1','s0']){const r=await measure(mode,config);results.push(roundAll(r));console.log(`${mode} ${config.name}: cold ${r.cold?.elapsedMs?.toFixed?.(1)} ms; warm P95 ${r.warm?.clientMs?.p95?.toFixed?.(2)} ms; node ready→resolved P95/P99 ${r.warm?.trace?.nodeReadyToResolvedMs?.p95?.toFixed?.(3)}/${r.warm?.trace?.nodeReadyToResolvedMs?.p99?.toFixed?.(3)} ms; 20ms latest P95 ${r.paced?.['20ms']?.latestRecoveryMs?.p95?.toFixed?.(1)} ms${r.error?' ERROR '+r.error.split('\n')[0]:''}`);}}
 const commit=spawnSync('git',['rev-parse','HEAD'],{encoding:'utf8'}).stdout.trim();
 writeFileSync(out,JSON.stringify({format:'s1-host-measurement-v1',issue:109,commit,date:new Date().toISOString(),environment:{os:release(),cpu:cpus()[0]?.model,logicalCpus:cpus().length,memoryBytes:totalmem(),node:process.version},binaries:{host:sha(hostExe),worker:sha(worker),runtimeDll:sha(dll),officialWasm:sha(join(official,'official.wasm'))},parameters:{samples:SAMPLES,warmup:WARMUP,bursts:BURSTS,burstInputs:BURST_INPUTS,trials:TRIALS,policy:packageManager.policy,resourcePolicy},
  notes:['client latency = run issue to terminal getRun observation (includes stdio polling)','node ready→resolved is an upper bound of the per-node base overhead: it also contains the guest processing of these trivial Nodes','S0 rows use the same binaries with S1 off','percentiles are nearest-rank over the recorded samples of one machine; not a general guarantee'],results},null,1));
 console.log('wrote '+out);
}finally{if(manager)await manager.close().catch(()=>{});if(dirname(root)!==resolve(tmpdir())||!root.startsWith(join(tmpdir(),'diyime-s1-measure-')))throw Error('unexpected cleanup root');rmSync(root,{recursive:true,force:true,maxRetries:20,retryDelay:250});}
