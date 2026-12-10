// S1 (#109 / #255): actual ordinary Host with Host-qualified per-Node retained
// Workers. Functional, qualification and lifecycle proof; not a latency verdict.
import assert from 'node:assert/strict';
import {spawn,spawnSync} from 'node:child_process';
import {createInterface} from 'node:readline';
import {readFileSync,writeFileSync,mkdtempSync,rmSync} from 'node:fs';
import {join,resolve,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {setTimeout as delay} from 'node:timers/promises';
const [hostExe,managerExe,worker,dll,official]=process.argv.slice(2);
if(!official)throw Error('usage: HOST MANAGER WORKER DLL OFFICIAL_DIRECTORY');
const root=mkdtempSync(join(tmpdir(),'diyime-s1-host-'));
class Client {
 constructor(exe,config){this.serial=0;this.pending=new Map();this.child=spawn(exe,[config],{windowsHide:true,stdio:'pipe'});this.stderr=[];this.child.stderr.on('data',data=>this.stderr.push(data));this.ended=new Promise(resolve=>this.child.on('close',code=>{for(const p of this.pending.values())p.reject(Error('Host ended '+code));resolve(code);}));createInterface({input:this.child.stdout}).on('line',line=>{const value=JSON.parse(line),p=this.pending.get(value.id);if(p){this.pending.delete(value.id);p.resolve(value);}});}
 send(operation,payload=Buffer.alloc(0)){const id=String(++this.serial),json=Buffer.from(JSON.stringify({id,operation})),header=Buffer.alloc(12);header.writeUInt32LE(json.length);header.writeBigUInt64LE(BigInt(payload.length),4);const answer=new Promise((resolve,reject)=>this.pending.set(id,{resolve,reject}));this.child.stdin.write(Buffer.concat([header,json,payload]));return answer;}
 async call(operation,payload){const reply=await this.send(operation,payload);assert.equal(reply.ok,true,JSON.stringify(reply.error));return reply.data;}
 async close(){this.child.stdin.end();assert.equal(await this.ended,0,Buffer.concat(this.stderr).toString());}
}
async function until(check,ms=60000){const end=performance.now()+ms;for(;;){const value=await check();if(value)return value;if(performance.now()>end)throw Error('S1 Host did not settle');await delay(2);}}
function alive(pid){try{process.kill(pid,0);return true;}catch(e){return e.code==='EPERM';}}
const kinds=['demo.identity','demo.uppercase','demo.branch','experimental.text-concat','text.romaji-to-hiragana','experimental.hiragana-katakana','experimental.text-prefix','text.dictionary-exact'];
const packageManager={officialRoot:official,dataRoot:join(root,'data'),workspace:join(root,'workers'),worker,runtimeDll:dll,policy:{processMemoryBytes:536870912,wasmMemoryBytes:134217728,fuelPerCall:50000000,walltimeMs:30000,terminationGraceMs:5},dictionaryBindings:{dictionary:{root:root,referencePointer:'/path',maxFileBytes:1048576,maxTotalBytes:1048576,maxFiles:4,budgetMs:1000}}};
const resourcePolicy={maxActiveRuns:4,maxPhysicalJobs:24,maxObservers:16,maxQueuedJobs:32,maxQueuedInputBytes:1048576,maxRetainedRuns:8,maxRetainedBytes:33554432,maxResultBytesPerRun:1048576,retentionMs:60000,cancelGraceMs:5,maxDedupeEntries:64,maxTombstones:64,queueWaitMs:null};
const managerPath=join(root,'manager.json');writeFileSync(managerPath,JSON.stringify(packageManager));
function hostConfig(name,s1){const path=join(root,name+'.json');writeFileSync(path,JSON.stringify({packageManager,resourcePolicy,permissionRoot:join(root,'permissions-'+name),requestBytes:1048576,responseBytes:16777216,...(s1?{s1Retention:s1}:{})}));return path;}
const chain=(n,first='input')=>{const ids=[...Array(n)].map((_,i)=>'n'+i);return {ids,graph:{version:1,nodes:[{id:'input',kind:'input.text',version:1},...ids.map((id,i)=>({id,kind:i%2?'demo.identity':'demo.uppercase',version:1}))],edges:ids.map((id,i)=>({from:{node:i?ids[i-1]:first,port:'out'},to:{node:id,port:'in'}}))},target:ids.at(-1)};};
let manager,host,plan=0,revision=0,start=0;
async function activate(graph){const review=await host.call({method:'prepare',graph});if(review.missing.length)await host.call({method:'approve',reviewId:review.reviewId,ids:review.missing.map(r=>r.id),save:false});await host.call({method:'activate',reviewId:review.reviewId});plan=(await host.call({method:'status'})).state.activePlanVersion;return review;}
async function run(text,target,port='out'){revision++;await host.call({method:'invalidateInput',expectedPlanVersion:plan,revision});const began=performance.now();const {receipt}=await host.call({method:'run',request:{startKey:String(++start),expectedPlanVersion:plan,targets:[{node:target,port}],input:{revision,text,mode:'compose'}}});const snapshot=await until(async()=>{const {snapshot}=await host.call({method:'getRun',key:receipt.key});return snapshot.state==='terminal'?snapshot:null;});const elapsed=performance.now()-began;assert.equal(snapshot.result.reason,'completed',JSON.stringify(snapshot.result));const found=snapshot.result.ports.find(p=>p.endpoint.node===target&&p.endpoint.port===port);if(!found?.value?.packet)throw Error('missing output '+JSON.stringify(snapshot.result).slice(0,1500));return {text:found.value.packet.root.text,elapsed,key:receipt.key};}
const ready=n=>until(async()=>{const s=await host.call({method:'status'});return s.s1.workers.length===n&&s.s1.workers.every(w=>w.ready&&w.processId)?s:null;});
try {
 manager=new Client(managerExe,managerPath);
 const frames=kinds.map(kind=>{const manifest=readFileSync(join(official,kind+'.manifest.json')),module=readFileSync(join(official,'official.wasm')),header=Buffer.alloc(24);header.write('DIY2NODE');header.writeUInt32LE(1,8);header.writeUInt32LE(manifest.length,12);header.writeBigUInt64LE(BigInt(module.length),16);const frame=Buffer.concat([header,manifest,module]),size=Buffer.alloc(8);size.writeBigUInt64LE(BigInt(frame.length));return Buffer.concat([size,frame]);});
 const count=Buffer.alloc(4);count.writeUInt32LE(frames.length);const review=await manager.call({method:'review'},Buffer.concat([count,...frames]));await manager.call({method:'commit',reviewId:review.reviewId,allowDowngrade:false,allowSameVersionRebuild:false});await manager.close();manager=undefined;

 // Default OFF: no S1 status, no S1 Worker, the ordinary path answers.
 host=new Client(hostExe,hostConfig('off',null));
 {const {graph,target}=chain(4);await activate(graph);assert.equal((await host.call({method:'status'})).s1,undefined);assert.equal((await run('abc',target)).text,'ABC');}
 await host.close();host=undefined;
 console.log('S1 Host: absent configuration keeps S1 off and the ordinary path correct');

 host=new Client(hostExe,hostConfig('on',{maxWorkers:20}));
 // 20 serial Nodes on the same Wasm: one qualification, Owner, Worker and
 // AppContainer per Node; all records bind the Host-captured hashes.
 {const {graph,ids,target}=chain(20);await activate(graph);const s=await host.call({method:'status'});assert.deepEqual(s.s1.qualified.map(r=>r.nodeId),ids);assert.deepEqual(s.s1.refused,[]);
  for(const r of s.s1.qualified){assert.match(r.moduleSha256,/^[0-9a-f]{64}$/);assert.equal(r.runtime.split(':').at(-1),r.moduleSha256);assert.deepEqual(r.capabilities,[]);assert.equal(r.fuelPerCall,50000000);}
  const first=await run('abc',target);assert.equal(first.text,'abc'.toUpperCase());
  const st=await ready(20);const pids=st.s1.workers.map(w=>w.processId);assert.equal(new Set(pids).size,20,'one Worker process per Node');
  const second=await run('xyz',target);assert.equal(second.text,'XYZ');
  const after=await host.call({method:'status'});assert.deepEqual(after.s1.workers.map(w=>w.processId),pids,'warm input reused the qualified Workers');assert(after.s1.workers.every(w=>w.decodedReplies===2));
  console.log(`S1 Host: 20 Nodes qualified, 20 distinct Worker processes; first ${first.elapsed.toFixed(1)} ms, warm ${second.elapsed.toFixed(1)} ms`);
  // A new plan requalifies; the previous Workers actually end first.
  const {graph:g4,target:t4}=chain(4);await activate(g4);await until(async()=>pids.every(pid=>!alive(pid)));const s4=await host.call({method:'status'});assert.equal(s4.s1.qualified.length,4);assert.equal((await run('abc',t4)).text,'ABC');
  console.log('S1 Host: plan replacement ended all 20 previous Workers before the 4-Node plan answered');}

 // Branch and merge, plus a registered Node that is never executed.
 {const graph={version:1,nodes:[{id:'input',kind:'input.text',version:1},{id:'kana',kind:'text.romaji-to-hiragana',version:1},{id:'kata',kind:'experimental.hiragana-katakana',version:1},{id:'head',kind:'experimental.text-prefix',version:1,config:{count:1}},{id:'join',kind:'experimental.text-concat',version:1,config:{separator:'-'}},{id:'gate',kind:'demo.branch',version:1,config:{take:'yes'}},{id:'never',kind:'demo.uppercase',version:1}],
  edges:[{from:{node:'input',port:'out'},to:{node:'kana',port:'in'}},{from:{node:'kana',port:'out'},to:{node:'kata',port:'in'}},{from:{node:'kana',port:'out'},to:{node:'head',port:'in'}},{from:{node:'kata',port:'out'},to:{node:'join',port:'a'}},{from:{node:'head',port:'out'},to:{node:'join',port:'b'}},{from:{node:'join',port:'out'},to:{node:'gate',port:'in'}},{from:{node:'gate',port:'no'},to:{node:'never',port:'in'}}]};
  await activate(graph);const s=await host.call({method:'status'});assert.equal(s.s1.qualified.length,6);
  const answer=await run('kana','gate','yes');assert.equal(answer.text,'カナ-か');
  const after=await host.call({method:'status'});assert.equal(after.s1.workers.find(w=>w.nodeId==='never').decodedReplies,0,'unexecuted Node received no input');
  console.log('S1 Host: branch/merge correct; the registered unexecuted Node received no input');}

 // Capacity and capability: excess Nodes and capability Nodes keep S0.
 await host.close();host=new Client(hostExe,hostConfig('small',{maxWorkers:2}));
 {const {graph,target}=chain(4);await activate(graph);const s=await host.call({method:'status'});assert.equal(s.s1.qualified.length,2);assert.deepEqual(s.s1.refused.map(r=>r.reason),['worker-capacity','worker-capacity']);assert.equal((await run('ab',target)).text,'AB');
  writeFileSync(join(root,'dictionary.tsv'),'reading\tsurface\tweight\nか\t可\t1\n');const dict={version:1,nodes:[{id:'input',kind:'input.text',version:1},{id:'kana',kind:'text.romaji-to-hiragana',version:1},{id:'d',kind:'text.dictionary-exact',version:1,config:{path:'dictionary.tsv'}}],edges:[{from:{node:'input',port:'out'},to:{node:'kana',port:'in'}},{from:{node:'kana',port:'out'},to:{node:'d',port:'in'}}]};
  const reviewed=await host.send({method:'prepare',graph:dict});
  assert.equal(reviewed.ok,true,JSON.stringify(reviewed.error));if(reviewed.data.missing.length)await host.call({method:'approve',reviewId:reviewed.data.reviewId,ids:reviewed.data.missing.map(r=>r.id),save:false});await host.call({method:'activate',reviewId:reviewed.data.reviewId});plan=(await host.call({method:'status'})).state.activePlanVersion;const d=await host.call({method:'status'});assert.deepEqual(d.s1.refused,[{nodeId:'d',reason:'resource-capability'}]);assert.deepEqual(d.s1.qualified.map(r=>r.nodeId),['kana']);console.log('S1 Host: dictionary Node kept S0 for its resource capability; the capability-free Node qualified');
  console.log('S1 Host: Worker bound refused excess Nodes; mixed S1/S0 answered correctly');}

 // Cancellation of an active input, protection and revocation.
 {const {graph,target}=chain(4);await activate(graph);await run('a',target);const st=await ready((await host.call({method:'status'})).s1.workers.length);const pids=st.s1.workers.map(w=>w.processId);
  revision++;await host.call({method:'invalidateInput',expectedPlanVersion:plan,revision});const {receipt}=await host.call({method:'run',request:{startKey:String(++start),expectedPlanVersion:plan,targets:[{node:target,port:'out'}],input:{revision,text:'a'.repeat(4096),mode:'compose'}}});
  await host.call({method:'cancelRun',key:receipt.key});const cancelled=await until(async()=>{const {snapshot}=await host.call({method:'getRun',key:receipt.key});return snapshot.state==='terminal'?snapshot:null;});
  assert(['cancelled','completed'].includes(cancelled.result.reason));assert.equal((await run('ok',target)).text,'OK');
  console.log(`S1 Host: cancellation (${cancelled.result.reason}) then the latest input recovered correctly`);
  await host.call({method:'protection',enabled:true});const stopped=await until(async()=>{const s=await host.call({method:'status'});return s.workerProcesses===0&&s.physical.physicalJobs===0?s:null;});assert.equal(stopped.phase,'protected');await until(async()=>pids.every(pid=>!alive(pid)));
  await host.call({method:'protection',enabled:false});const review=await activate(graph);assert.equal((await run('b',target)).text,'B');
  const again=await host.call({method:'prepare',graph});await host.call({method:'revoke',id:again.requests[0].id});const revoked=await host.call({method:'status'});assert.equal(revoked.phase,'empty');assert.equal(revoked.physical.physicalJobs,0);assert.equal(revoked.workerProcesses,0);void review;
  console.log('S1 Host: protection and revocation ended every S1 Worker and reservation');}
 await host.close();host=undefined;
 console.log('S1 Host: all checks passed; Host exited');
}finally{if(manager)await manager.close().catch(()=>{});if(host)await host.close().catch(()=>{});if(dirname(root)!==resolve(tmpdir())||!root.startsWith(join(tmpdir(),'diyime-s1-host-')))throw Error('unexpected cleanup root');rmSync(root,{recursive:true,force:true,maxRetries:20,retryDelay:250});}
