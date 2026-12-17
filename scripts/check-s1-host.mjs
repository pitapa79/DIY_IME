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
function controlTestWorker(pid,action){
 const script=`
 $ErrorActionPreference='Stop'
 $testWorker=Get-Process -Id ([int]$env:DIY_S1_TEST_PID)
 $testHandle=$testWorker.Handle
 $testRoot=[IO.Path]::GetFullPath($env:DIY_S1_TEST_ROOT)+[IO.Path]::DirectorySeparatorChar
 if(-not $testWorker.Path.StartsWith($testRoot,[StringComparison]::OrdinalIgnoreCase)){throw 'Unexpected test Worker path'}
 if($env:DIY_S1_TEST_ACTION -eq 'kill'){
   $testWorker.Kill()
   $testWorker.WaitForExit()
 } else {
   Add-Type @'
 using System;
 using System.Runtime.InteropServices;
 public static class TestWorkerControl {
   [DllImport("ntdll.dll")] public static extern int NtSuspendProcess(IntPtr process);
   [DllImport("ntdll.dll")] public static extern int NtResumeProcess(IntPtr process);
 }
'@
   $status = if($env:DIY_S1_TEST_ACTION -eq 'pause'){
     [TestWorkerControl]::NtSuspendProcess($testHandle)
   } elseif($env:DIY_S1_TEST_ACTION -eq 'resume'){
     [TestWorkerControl]::NtResumeProcess($testHandle)
   } else {throw 'Unexpected test operation'}
   if($status -ne 0){throw "Test Worker control failed ($status)"}
 }
 `;
 const result=spawnSync('powershell.exe',['-NoProfile','-NonInteractive','-EncodedCommand',Buffer.from(script,'utf16le').toString('base64')],
  {encoding:'utf8',windowsHide:true,env:{...process.env,DIY_S1_TEST_PID:String(pid),DIY_S1_TEST_ROOT:packageManager.workspace,DIY_S1_TEST_ACTION:action}});
 assert.equal(result.status,0,result.stderr);
}
const kinds=['demo.identity','demo.uppercase','demo.branch','experimental.text-concat','text.romaji-to-hiragana','experimental.hiragana-katakana','experimental.text-prefix','text.dictionary-exact','text.select-candidates','text.stringify'];
const packageManager={officialRoot:official,dataRoot:join(root,'data'),workspace:join(root,'workers'),worker,runtimeDll:dll,policy:{processMemoryBytes:536870912,wasmMemoryBytes:134217728,fuelPerCall:50000000,walltimeMs:30000,terminationGraceMs:5},dictionaryBindings:{dictionary:{root:root,referencePointer:'/path',maxFileBytes:1048576,maxTotalBytes:1048576,maxFiles:4,budgetMs:1000}}};
const resourcePolicy={maxActiveRuns:4,maxPhysicalJobs:24,maxObservers:16,maxQueuedJobs:32,maxQueuedInputBytes:1048576,maxRetainedRuns:8,maxRetainedBytes:33554432,maxResultBytesPerRun:1048576,retentionMs:60000,cancelGraceMs:5,maxDedupeEntries:64,maxTombstones:64,queueWaitMs:null};
const managerPath=join(root,'manager.json');writeFileSync(managerPath,JSON.stringify(packageManager));
function hostConfig(name,s1){const path=join(root,name+'.json');writeFileSync(path,JSON.stringify({packageManager,resourcePolicy,permissionRoot:join(root,'permissions-'+name),requestBytes:1048576,responseBytes:16777216,...(s1?{s1Retention:s1}:{})}));return path;}
const chain=(n,first='input')=>{const ids=[...Array(n)].map((_,i)=>'n'+i);return {ids,graph:{version:1,nodes:[{id:'input',kind:'input.text',version:1},...ids.map((id,i)=>({id,kind:i%2?'demo.identity':'demo.uppercase',version:1}))],edges:ids.map((id,i)=>({from:{node:i?ids[i-1]:first,port:'out'},to:{node:id,port:'in'}}))},target:ids.at(-1)};};
let manager,host,plan=0,revision=0,start=0,routes;
async function activate(graph){const review=await host.call({method:'prepare',graph});if(review.missing.length)await host.call({method:'approve',reviewId:review.reviewId,ids:review.missing.map(r=>r.id),save:false});await host.call({method:'activate',reviewId:review.reviewId});plan=(await host.call({method:'status'})).state.activePlanVersion;return review;}
async function issue(text,targets){
 revision++;
 await host.call({method:'invalidateInput',expectedPlanVersion:plan,revision});
 const began=performance.now();
 const {receipt}=await host.call({method:'run',request:{startKey:String(++start),expectedPlanVersion:plan,targets,input:{revision,text,mode:'compose',...(routes?{routes}:{})}}});
 return {began,key:receipt.key};
}
function settle(key){return until(async()=>{const {snapshot}=await host.call({method:'getRun',key});return snapshot.state==='terminal'?snapshot:null;});}
async function runTargets(text,targets){
 const {began,key}=await issue(text,targets);
 const snapshot=await settle(key);
 assert.equal(snapshot.result.reason,'completed',JSON.stringify(snapshot.result));
 const packets=targets.map(({node,port})=>{
  const packet=snapshot.result.ports.find(p=>p.endpoint.node===node&&p.endpoint.port===port)?.value?.packet;
  assert(packet,'missing output '+JSON.stringify(snapshot.result).slice(0,1500));
  return packet.root;
 });
 return {packets,elapsed:performance.now()-began,key};
}
async function run(text,target,port='out'){
 const result=await runTargets(text,[{node:target,port}]);
 return {...result,text:result.packets[0].text};
}
const ready=n=>until(async()=>{const s=await host.call({method:'status'});return s.s1.workers.length===n&&s.s1.workers.every(w=>w.ready&&w.processId)?s:null;});
async function measureDictionary(convert,expected){
 const timings=[];
 let latest;
 for(let sample=0;sample<20;sample++){
  await host.call({method:'traceStart'});
  latest=await convert();
  assert.deepEqual(latest.packets,expected);
  const {trace}=await host.call({method:'traceRead',after:'0',limit:256});
  assert.equal(trace.dropped,0);
  assert.equal(trace.events.filter(e=>e.event==='run-accepted').length,1);
  const events=trace.events.filter(e=>e.nodeKind==='text.dictionary-exact');
  const started=events.find(e=>e.event==='node-ready');
  const resolved=events.find(e=>e.event==='node-resolved');
  assert(started&&resolved&&started.node===resolved.node,'missing dictionary ready/resolved timestamps');
  const elapsed=(Number(resolved.atUs)-Number(started.atUs))/1000;
  assert(elapsed>=0);
  timings.push(elapsed);
  await host.call({method:'traceClear'});
 }
 return {timings,key:latest.key};
}
try {
 manager=new Client(managerExe,managerPath);
 const frames=kinds.map(kind=>{const frame=readFileSync(join(official,'packages',kind+'.diynode')),size=Buffer.alloc(8);size.writeBigUInt64LE(BigInt(frame.length));return Buffer.concat([size,frame]);});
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

 // Capacity: excess Nodes keep S0.
 await host.close();host=new Client(hostExe,hostConfig('small',{maxWorkers:2}));
 {const {graph,target}=chain(4);await activate(graph);const s=await host.call({method:'status'});assert.equal(s.s1.qualified.length,2);assert.deepEqual(s.s1.refused.map(r=>r.reason),['worker-capacity','worker-capacity']);assert.equal((await run('ab',target)).text,'AB');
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

 // #472: Nodes inside application routes start their Worker with their first
 // input. With a bound of 2, four route Nodes are installed but at most two
 // Workers live; the others answer on the ordinary path.
 {const branch=(id,kind)=>({id,kind,version:1});
  const ports=['default','route1','route2','route3'],ids={default:'nd',route1:'n1',route2:'n2',route3:'n3'};
  const graph={version:1,nodes:[{id:'input',kind:'input.text',version:1},
    {id:'app',kind:'route.app',version:1,config:{routes:['route1','route2','route3'].map((port,i)=>({port,condition:'c'+i}))}},
    branch('nd','demo.identity'),branch('n1','demo.uppercase'),branch('n2','demo.uppercase'),branch('n3','demo.uppercase'),
    {id:'merge',kind:'route.merge',version:1}],
   edges:[{from:{node:'input',port:'out'},to:{node:'app',port:'in'}},
    ...ports.flatMap(port=>[{from:{node:'app',port},to:{node:ids[port],port:'in'}},{from:{node:ids[port],port:'out'},to:{node:'merge',port}}])]};
  const workers=async()=>Object.fromEntries((await host.call({method:'status'})).s1.workers.map(w=>[w.nodeId,w]));
  const live=async()=>Object.values(await workers()).filter(w=>w.processId).map(w=>w.nodeId).sort();
  const through=async(port,text)=>{routes=port==='default'?undefined:{app:port};try{return (await run(text,'merge')).text;}finally{routes=undefined;}};
  await activate(graph);const s=await host.call({method:'status'});
  assert.deepEqual(s.s1.qualified.map(r=>r.nodeId).sort(),['n1','n2','n3','nd']);assert.deepEqual(s.s1.refused,[]);
  assert(s.s1.workers.every(w=>w.onFirstInput&&!w.processId&&w.physicalJobs===0),'no route Worker before its first input');
  assert.equal(s.workerProcesses,0);
  assert.equal(await through('route1','abc'),'ABC');await until(async()=>(await workers()).n1.ready);assert.deepEqual(await live(),['n1']);
  assert.equal(await through('route2','abc'),'ABC');await until(async()=>(await workers()).n2.ready);assert.deepEqual(await live(),['n1','n2']);
  // The pool is full: a third route answers on the ordinary path, no Worker.
  assert.equal(await through('route3','abc'),'ABC');assert.equal(await through('default','abc'),'abc');assert.deepEqual(await live(),['n1','n2']);
  assert.equal((await workers()).n3.decodedReplies,0);
  // Warm reuse of a used route.
  const pid1=(await workers()).n1.processId;assert.equal(await through('route1','xyz'),'XYZ');assert.equal((await workers()).n1.processId,pid1);
  console.log('S1 Host: route Nodes started on first input only; the pool kept live Workers within the bound');
  const used=Object.values(await workers()).filter(w=>w.processId).map(w=>w.processId);
  await host.call({method:'protection',enabled:true});await until(async()=>{const st=await host.call({method:'status'});return st.workerProcesses===0&&st.physical.physicalJobs===0;});await until(async()=>used.every(pid=>!alive(pid)));
  await host.call({method:'protection',enabled:false});const review=await activate(graph);
  assert.deepEqual(await live(),[],'a new plan starts no route Worker');
  // Slots returned with the old plan: route3 now claims one.
  assert.equal(await through('route3','abc'),'ABC');await until(async()=>(await workers()).n3.ready);assert.deepEqual(await live(),['n3']);
  const pid3=(await workers()).n3.processId;const {graph:g2,target:t2}=chain(2);await activate(g2);await until(async()=>!alive(pid3));assert.equal((await run('ab',t2)).text,'AB');
  await activate(graph);assert.equal(await through('route2','q'),'Q');await until(async()=>(await workers()).n2.ready);const pid2=(await workers()).n2.processId;
  await host.call({method:'revoke',id:review.requests[0].id});await until(async()=>!alive(pid2));const revoked=await host.call({method:'status'});assert.equal(revoked.physical.physicalJobs,0);assert.equal(revoked.workerProcesses,0);
  console.log('S1 Host: protection, plan replacement and revocation ended every route Worker and returned its slot');}
 await host.close();host=undefined;

 // #273: an ordinary graph with a pinned dictionary Node, outside the fixed
 // official topology. Run the exact same graph with and without S1.
 const path=join(root,'dictionary.tsv');
 const initial='reading\tsurface\tweight\nこうすい\t降水\t90\nこうすい\t香水\t30\nこうすい\t洪水\t90\n';
 writeFileSync(path,initial);
 const dictKinds=['input.text','text.romaji-to-hiragana','text.dictionary-exact','text.select-candidates','text.stringify','demo.identity'];
 const dictIds=['input','kana','dictionary','select','result','tail'];
 const dictGraph={version:1,nodes:dictKinds.map((kind,i)=>({kind,id:dictIds[i],version:1})),
  edges:dictIds.slice(1).map((node,i)=>({from:{node:dictIds[i],port:'out'},to:{node,port:'in'}}))};
 const targets=[{node:'dictionary',port:'out'},{node:'tail',port:'out'}];
 const convert=(text='kousui')=>runTargets(text,targets);

 host=new Client(hostExe,hostConfig('dictionary-s0',null));
 await activate(dictGraph);
 const s0=await convert();
 assert.deepEqual(s0.packets[0].options.map(o=>[o.value.text,o.score]),[['降水',90],['香水',30],['洪水',90]]);
 assert.equal(s0.packets[1].text,'降水');
 const baseline=await measureDictionary(convert,s0.packets);
 await host.close();host=undefined;

 host=new Client(hostExe,hostConfig('dictionary-s1',{maxWorkers:5}));
 const unapproved=await host.call({method:'prepare',graph:dictGraph});
 await host.call({method:'approve',reviewId:unapproved.reviewId,
  ids:unapproved.missing.filter(r=>r.kind!=='resourceRead').map(r=>r.id),save:false});
 assert.equal((await host.send({method:'activate',reviewId:unapproved.reviewId})).ok,false);
 assert.equal((await host.call({method:'status'})).physical.physicalJobs,0);
 const reviewDictionary=await activate(dictGraph);
 const qualification=(await host.call({method:'status'})).s1.qualified.find(entry=>entry.nodeId==='dictionary');
 assert.deepEqual(qualification.capabilities,['resourceRead']);
 assert.equal(qualification.runtime.split(':').at(-1),qualification.moduleSha256);
 const cold=await convert();
 assert.deepEqual(cold.packets,s0.packets);
 const dictionaryWorker=async()=> (await host.call({method:'status'})).s1.workers.find(w=>w.nodeId==='dictionary');
 const pidBefore=(await ready(5)).s1.workers.find(w=>w.nodeId==='dictionary').processId;
 const repliesBefore=(await dictionaryWorker()).decodedReplies;
 const measured=await measureDictionary(convert,s0.packets);
 assert.equal((await dictionaryWorker()).processId,pidBefore);
 assert.equal((await dictionaryWorker()).decodedReplies,repliesBefore+20);
 console.log(JSON.stringify({dictionary:{
  s0:{firstMs:s0.elapsed,readyToResolvedMs:baseline.timings},
  s1:{firstMs:cold.elapsed,readyToResolvedMs:measured.timings}
 }}));

 // The active Worker owns the captured version even if the source changes.
 writeFileSync(path,'reading\tsurface\tweight\nこうすい\t香水\t99\n');
 assert.deepEqual((await convert()).packets,s0.packets);
 await activate(dictGraph);
 await until(async()=>!alive(pidBefore));
 assert.equal((await host.send({method:'getRun',key:measured.key})).ok,false);
 assert.equal((await convert()).packets[1].text,'香水');

 // Hold the fixture process so the cancellation can only occur after the
 // dictionary Worker owns the input. Its short lookup would otherwise race
 // the Host status and cancel round trips.
 const original=(await ready(5)).s1.workers.find(w=>w.nodeId==='dictionary').processId;
 controlTestWorker(original,'pause');
 try {
  const pending=await issue('kousui',targets);
  await until(async()=>{const w=await dictionaryWorker();return w.processId===original&&w.activeInput;},5000);
  const cancelAt=performance.now();
  await host.call({method:'cancelRun',key:pending.key});
  const response=await settle(pending.key);
  assert.equal(response.result.reason,'cancelled');
  assert.equal(response.result.delivery,'cancelled');
  assert(response.result.ports.every(port=>port.value.status==='discarded'&&!port.value.packet));
  await until(async()=>!alive(original),5000);
  const recovered=await convert();
  assert.equal(recovered.packets[1].text,'香水');
  console.log(JSON.stringify({dictionaryCancelRecoveryMs:performance.now()-cancelAt}));
 } finally {
  if(alive(original))controlTestWorker(original,'resume');
 }

 const faulted=(await ready(5)).s1.workers.find(w=>w.nodeId==='dictionary').processId;
 controlTestWorker(faulted,'kill');
 await until(async()=>{const w=await dictionaryWorker();return w.ready&&w.processId&&w.processId!==faulted;});
 assert.equal((await convert()).packets[1].text,'香水');

 const protectedPid=(await dictionaryWorker()).processId;
 await host.call({method:'protection',enabled:true});
 await until(async()=>!alive(protectedPid));
 assert.equal((await host.call({method:'status'})).physical.physicalJobs,0);
 await host.call({method:'protection',enabled:false});
 await activate(dictGraph);
 const beforeRevoke=await convert();
 const revokedPid=(await dictionaryWorker()).processId;
 await host.call({method:'revoke',id:reviewDictionary.requests.find(r=>r.kind==='resourceRead').id});
 await until(async()=>!alive(revokedPid));
 assert.equal((await host.send({method:'getRun',key:beforeRevoke.key})).ok,false);
 assert.equal((await host.call({method:'status'})).physical.physicalJobs,0);

 // Implementations are shared per kind while grants and Workers are per Node.
 writeFileSync(join(root,'other.tsv'),initial);
 const multi=structuredClone(dictGraph);
 multi.nodes.splice(3,0,
  {id:'other',kind:'text.dictionary-exact',version:1,config:{path:'other.tsv'}},
  {id:'same',kind:'text.dictionary-exact',version:1,config:{path:'dictionary.tsv'}});
 for(const node of ['other','same'])multi.edges.push({from:{node:'kana',port:'out'},to:{node,port:'in'}});
 await activate(multi);
 const outputs=(await runTargets('kousui',['dictionary','other','same'].map(node=>({node,port:'out'})))).packets;
 assert.deepEqual(outputs.map(root=>root.options.map(o=>o.value.text)),[['香水'],['降水','香水','洪水'],['香水']]);
 const workers=(await ready(5)).s1.workers.filter(w=>['dictionary','other','same'].includes(w.nodeId));
 assert.equal(new Set(workers.map(w=>w.processId)).size,3);
 assert(workers.every(w=>w.decodedReplies===1));
 await host.close();host=undefined;
 console.log('S1 Host: dictionary parity, immutable snapshot, and cancellation/fault/protection/revocation cleanup passed');
 console.log('S1 Host: all checks passed; Host exited');
}finally{if(manager)await manager.close().catch(()=>{});if(host)await host.close().catch(()=>{});if(dirname(root)!==resolve(tmpdir())||!root.startsWith(join(tmpdir(),'diyime-s1-host-')))throw Error('unexpected cleanup root');rmSync(root,{recursive:true,force:true,maxRetries:20,retryDelay:250});}
