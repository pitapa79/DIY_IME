import {spawn,spawnSync} from 'node:child_process';
import {once} from 'node:events';
import {createInterface} from 'node:readline';
import {OwnedLauncherJob} from './owned-launcher-job.mjs';
import {removePrivateAppFixture} from './private-app-cleanup.mjs';
import {checkImeProfileHandoff} from './check-ime-profile-handoff.mjs';
import {checkOptionalNodeIntegration} from './check-optional-node-integration.mjs';
import {readFileSync,mkdtempSync} from 'node:fs';
import {resolve,join,dirname} from 'node:path';
import {tmpdir} from 'node:os';
import {verifyWindowsDistribution} from './verify-windows-distribution.mjs';
import {setTimeout as delay} from 'node:timers/promises';
import assert from 'node:assert/strict';
import {parseArgs} from 'node:util';
const {values,positionals}=parseArgs({allowPositionals:true,options:{
 'authority-regression':{type:'boolean'},'optional-nodes':{type:'string'},
 'independent-trial':{type:'string'},'trial-index-sha':{type:'string'},
}});
const [inputFolder]=positionals;
if(!inputFolder||positionals.length!==1)throw Error('usage: BUILT_APPLICATION_FOLDER [--authority-regression] [--optional-nodes ARTIFACT_FOLDER | --independent-trial TRIAL_FOLDER --trial-index-sha SHA256]');
const trial=values['independent-trial'];
const trialIndexSha256=values['trial-index-sha'];
assert.equal(Boolean(trial),Boolean(trialIndexSha256),'provide both trial arguments');
assert(!(trial&&values['optional-nodes']),'use one optional package source');
const optional=trial??values['optional-nodes'];
const folder=resolve(inputFolder);
const manifest=verifyWindowsDistribution(folder);
const root=mkdtempSync(join(tmpdir(),'diyime-app-smoke-')),data=join(root,'data');
// Local inference (#310): when the pinned llama.cpp runtime ships, the shipped worker must load it.
if(manifest.llamaCppRelease!==null&&manifest.llamaCppRelease!==undefined){
 for(const name of ['bin/diy-ime2-inference-worker.exe','llama/llama.dll','notices/llama.cpp-LICENSE.txt','notices/LLVM-OpenMP-LICENSE.txt'])assert(manifest.files.some(file=>file.path===name),name);
 const check=spawnSync(join(folder,'bin/diy-ime2-inference-worker.exe'),['--runtime',join(folder,'llama'),'--self-check'],{windowsHide:true});
 assert.equal(check.status,0,'shipped inference worker self-check');
}
let child,url,key,beat,closed,ownedCrash;
async function until(test,ms=240000){const end=Date.now()+ms;while(Date.now()<end){const value=await test();if(value)return value;await delay(30);}throw Error('application check timed out');}
async function request(path,operation,method='POST'){const response=await fetch(url+path,{method,headers:{'Content-Type':'application/json',Origin:url.slice(0,-1),...(key?{'X-DIY-IME-Key':key}:{})},body:method==='GET'||method==='DELETE'?undefined:JSON.stringify(operation??{})});return {response,value:await response.json()};}
async function call(path,operation,method){const {response,value}=await request(path,operation,method);assert(response.ok,JSON.stringify(value));assert.equal(value.ok,true);return value.data;}
async function start(){const t=performance.now();child=spawn(join(folder,'DIY_IME2.exe'),['--no-browser','--data-root',data,'--port','0'],{stdio:'pipe',windowsHide:true,env:{...process.env,PATH:''}});child.stderr.on('data',()=>{});closed=new Promise(resolve=>child.once('close',code=>resolve(code)));const lines=createInterface({input:child.stdout});url=await new Promise((resolve,reject)=>{lines.once('line',line=>{const ready=JSON.parse(line);assert.match(ready.key,/^[A-Za-z0-9_-]{43}$/);assert.notEqual(ready.key,key,'a new key for every launch');key=ready.key;resolve(ready.url);});child.once('close',code=>reject(Error('launcher exited '+code)));child.once('error',reject);});beat=setInterval(()=>{void request('api/app/heartbeat',{}).catch(()=>{});},1000);const first=await until(async()=>{const {value:state}=await request('api/app',undefined,'GET');if(state.phase==='failed')throw Error('application setup failed');return state.phase==='ready'?state:null;});assert.equal(first.prepared,57);return Math.round(performance.now()-t);}
async function stop(){clearInterval(beat);const {response,value}=await request('api/app/close',{});assert(response.ok);assert.equal(value.closed,true);assert.equal(await closed,0);child=undefined;}
// Without this launch's key no API answers, whatever the Origin (#524).
async function checkAccessKey() {
 for (const given of [undefined, 'A'.repeat(43)]) {
  for (const [method, path] of [['GET', 'api/app'], ['POST', 'api/app/heartbeat'], ['POST', 'api/app/close'],
   ['GET', 'api/ime/profile'], ['DELETE', 'api/ime/profile'], ['GET', 'api/node-packages'], ['POST', 'api/external/connections']]) {
   const response = await fetch(url + path, {
    method, headers: { 'Content-Type': 'application/json', Origin: url.slice(0, -1), ...(given ? { 'X-DIY-IME-Key': given } : {}) },
    body: method === 'GET' ? undefined : '{}',
   });
   assert.equal(response.status, 403, method + ' ' + path);
   assert.deepEqual(await response.json(), { error: 'access' });
  }
 }
}
async function checkDesktop() {
 assert.equal(manifest.desktopWebview, 'webview2-evergreen');
 for (const name of ['bin/diy-ime2-desktop-editor.exe', 'notices/desktop/dependencies.json']) {
  assert(manifest.files.some(file => file.path === name), name);
 }
 const desktopData = join(root, 'desktop');
 for (const crash of [false, true]) {
  const application = new OwnedLauncherJob([
   resolve(folder, 'DIY_IME2.exe'), '--data-root', desktopData, '--port', '0',
  ]);
  try {
   const started = await application.started;
   // Only the window receives the key, so this check cannot use the API either.
   assert.deepEqual(Object.keys(started.startup), ['url']);
   url = started.startup.url;
   const launched = performance.now();
   assert.match(url, /^http:\/\/127\.0\.0\.1:\d+\/$/);
   const owned = await until(async () => {
    const state = await application.call('members');
    const image = wanted => state.members.some(member => member.image?.toLowerCase() === wanted);
    return image('diy-ime2-desktop-editor.exe') && image('msedgewebview2.exe') && image('node.exe') ? state : null;
   }, 30000);
   if (crash) {
    assert.equal((await application.call('crash')).originalHandleSignalled, true);
   } else {
    await checkAccessKey();
    // The server ends itself 60 seconds after the last authorized heartbeat.
    // Outliving that proves the real window sends the key with its requests.
    await delay(Math.max(0, 80000 - (performance.now() - launched)));
    assert.equal((await fetch(url)).status, 200, 'the window must keep the application alive');
    assert.equal((await application.call('closeWindow')).posted, 1);
   }
   await until(async () => (await application.call('members')).active === 0, 30000);
   assert.equal((await application.call('assertEmpty')).emptyBeforeJobClose, true);
   console.log(JSON.stringify({kind:'native-editor-owned-processes', crash, processes:owned.members.length, ended:true}));
  } finally {
   await application.close();
  }
 }
}
async function checkOccupiedPort() {
 const collision = spawn(join(folder, 'DIY_IME2.exe'), [
  '--no-browser', '--data-root', join(root, 'collision'), '--port', new URL(url).port,
 ], { stdio: 'pipe', windowsHide: true, env: { ...process.env, PATH: '' } });
 const ended = once(collision, 'close');
 const stdout = [];
 collision.stdout.on('data', chunk => stdout.push(chunk));
 collision.stderr.resume();
 const deadline = new AbortController();
 try {
  // Keep launcher stdin open to exercise the parent/child exit ordering.
  const result = await Promise.race([
   ended,
   delay(10_000, undefined, { signal: deadline.signal }).then(() => {
    throw Error('the second launcher did not exit after a port conflict');
   }),
  ]);
  assert.deepEqual(result, [1, null], 'occupied port should fail promptly');
  assert.equal(Buffer.concat(stdout).length, 0, 'failed launch must not announce a listener');
  const { response, value } = await request('api/app', undefined, 'GET');
  assert.equal(response.status, 200);
  assert.equal(value.phase, 'ready');
  console.log('Occupied port refused; the original application remains ready.');
 } finally {
  deadline.abort();
  if (collision.exitCode === null && collision.signalCode === null) collision.kill();
  await ended;
 }
}
try{
 const firstBootMs=await start();await checkOccupiedPort();assert((await(await fetch(url)).text()).includes('/assets/'));assert.equal((await request('api/nodes',undefined,'GET')).response.status,403);await checkAccessKey();let connection=(await call('api/external/connections',{})).connectionId;
 const host=operation=>call('api/external/connections/'+connection+'/request',operation);
 const definitions=(await host({method:'definitions'})).definitions;assert.equal(definitions.length,72);
 assert(!manifest.files.some(file=>file.path.includes('test-host')), 'synthetic Host must never ship');
 const inventory=JSON.parse(readFileSync(new URL('../docs/node-migration-inventory.json',import.meta.url),'utf8'));
 const expectedDefinitions=inventory.nodes.filter(node=>node.registered).map(node=>node.definition).concat(JSON.parse(readFileSync(new URL('../tests/contracts/bundled_additions.json',import.meta.url),'utf8')).definitions).concat(JSON.parse(readFileSync(new URL('../tests/contracts/dictionary_merge_definition.json',import.meta.url),'utf8'))).concat(JSON.parse(readFileSync(new URL('../tests/contracts/learning_rerank_definition.json',import.meta.url),'utf8'))).concat(JSON.parse(readFileSync(new URL('../tests/contracts/dictionary_lattice_definition.json',import.meta.url),'utf8'))).concat(JSON.parse(readFileSync(new URL('../tests/contracts/system_routes.json',import.meta.url),'utf8')).definitions).concat(JSON.parse(readFileSync(new URL('../tests/contracts/system_learning.json',import.meta.url),'utf8')).definitions).concat(JSON.parse(readFileSync(new URL('../tests/contracts/system_personal.json',import.meta.url),'utf8')).definitions).concat(JSON.parse(readFileSync(new URL('../tests/contracts/system_bias.json',import.meta.url),'utf8')).definitions);
 for(const definition of definitions)assert.deepEqual(definition,expectedDefinitions.find(expected=>expected.kind===definition.kind),'captured definition '+definition.kind);
 const graph=await call('api/examples/official-dictionary',undefined,'GET'),first=await host({method:'prepare',graph});assert.equal(first.requests.length,9);assert.equal(first.missing.length,9);
 await host({method:'approve',reviewId:first.reviewId,ids:first.missing.filter(r=>r.kind!=='resourceRead').map(r=>r.id),save:true});const denied=await request('api/external/connections/'+connection+'/request',{method:'activate',reviewId:first.reviewId});assert.equal(denied.value.error.code,'permission-required');
 const review=await host({method:'prepare',graph});assert.deepEqual(review.missing.map(r=>r.kind),['resourceRead']);await host({method:'approve',reviewId:review.reviewId,ids:review.missing.map(r=>r.id),save:true});await host({method:'activate',reviewId:review.reviewId});
 const runMs=[];
 for(const [text,expected,revision] of [['kousui','降水',1],['honjitudesu','ほんじつです',2],['30%','30%',3],['','',4]]){if(revision>1)await host({method:'invalidateInput',expectedPlanVersion:'1',revision});const t=performance.now(),{receipt}=await host({method:'run',request:{startKey:String(revision),expectedPlanVersion:'1',targets:[{node:'result',port:'out'}],input:{revision,text,mode:'compose'}}});const snapshot=await until(async()=>{const {snapshot}=await host({method:'getRun',key:receipt.key});return snapshot.state==='terminal'&&Object.values(snapshot.physical).every(n=>n===0)?snapshot:null;});const value=snapshot.result?.ports.find(p=>p.endpoint.node==='result')?.value;assert.equal(value?.status,'data',JSON.stringify(snapshot));assert.deepEqual(value.packet,{version:1,root:{type:'text',text:expected}});runMs.push(Math.round(performance.now()-t));}
 // Preserve saved demo/E2E/practical graphs through the actual official module, not Native test fixtures.
 let compatibilityRuns=0;
 async function activateSample(name,mutate){
  const candidate=await call('api/examples/'+name,undefined,'GET');if(mutate)mutate(candidate);
  const review=await host({method:'prepare',graph:candidate});
  if(review.missing.length)await host({method:'approve',reviewId:review.reviewId,ids:review.missing.map(item=>item.id),save:false});
  const activated=await host({method:'activate',reviewId:review.reviewId});assert.equal(activated.state.activePlanVersion,'1');return candidate;
 }
 async function compatibilityRun(targets,text='',revision=1,mode='finalize'){
  if(revision>1)await host({method:'invalidateInput',expectedPlanVersion:'1',revision});
  const {receipt}=await host({method:'run',request:{startKey:String(++compatibilityRuns),expectedPlanVersion:'1',targets,input:{revision,text,mode}}});
  const snapshot=await until(async()=>{const {snapshot}=await host({method:'getRun',key:receipt.key});return snapshot.state==='terminal'&&Object.values(snapshot.physical).every(value=>value===0)?snapshot:null;});
  assert(snapshot.result,JSON.stringify(snapshot));return snapshot.result;
 }
 const port=(result,node,id='out')=>{const value=result.ports.find(port=>port.endpoint.node===node&&port.endpoint.port===id)?.value;assert(value,JSON.stringify(result));return value;};
 const textPacket=(result,node,expected,id='out')=>assert.deepEqual(port(result,node,id),{status:'data',packet:{version:1,root:{type:'text',text:expected}}});
 await activateSample('hello');textPacket(await compatibilityRun([{node:'result',port:'out'}]),'result','HELLO 𠮷');
 await activateSample('branch');const branch=await compatibilityRun([{node:'selected',port:'out'},{node:'inactive',port:'out'}]);textPacket(branch,'selected','HELLO');assert.deepEqual(port(branch,'inactive'),{status:'no-output'});
 for(const [name,expected]of [['weather','本日の降水確率は30%です'],['weather-negative','本日の降水率は30%です'],['stringify','本日の降水確率は30%です']]){
  await activateSample(name);textPacket(await compatibilityRun([{node:'output',port:'out'},{node:'result',port:'out'}]),'result',expected);
 }
 await activateSample('practical-pipeline');textPacket(await compatibilityRun([{node:'result',port:'out'}],'honjitunokousuikakurituha30%desu'),'result','本日の降水確率は30%です');
 await activateSample('runtime-romaji');let revision=0;
 for(const [text,mode,out,pending]of [['k','compose','','k'],['ky','compose','','ky'],['kya','compose','きゃ',''],['ky','compose','','ky'],['','compose','',''],['n','compose','','n'],['n','finalize','ん',''],['𠮷30%desu','finalize','𠮷30%です','']]){
  const result=await compatibilityRun([{node:'romaji',port:'out'},{node:'romaji',port:'pending'}],text,++revision,mode);textPacket(result,'romaji',out);textPacket(result,'romaji',pending,'pending');assert.equal((await host({method:'status'})).state.activePlanVersion,'1');
 }
 await activateSample('dictionary-exact');revision=0;
 for(const [text,expected]of [['kousui','降水'],['honjitudesu','ほんじつです'],['30%','30%'],['','']])textPacket(await compatibilityRun([{node:'result',port:'out'}],text,++revision),'result',expected);
 await activateSample('runtime-romaji',candidate=>{candidate.nodes.find(node=>node.id==='romaji').config={overrides:[],unknown:'error'};});
 const failure=await compatibilityRun([{node:'romaji',port:'out'}],'q');assert.equal(port(failure,'romaji').status,'error');assert(failure.causes.length>0);
 console.log(JSON.stringify({kind:'official-wasm-cutover-compatibility',definitions:71,compatibilityRuns,legacyGraphs:true,romajiSnapshots:8,dictionarySnapshots:4,noOutput:true,error:true,physicalEnding:true}));
 await checkImeProfileHandoff({folder:resolve(folder),data,url,key,connection,graph,checkInteractive:!optional});
 await stop();
 const restartMs=await start();connection=(await call('api/external/connections',{})).connectionId;const reopened=await host({method:'prepare',graph});assert.equal(reopened.missing.length,0);await host({method:'activate',reviewId:reopened.reviewId});
 if(values['authority-regression']){
  const endpoint='api/external/connections/'+connection+'/request';
  const startRequest=(startKey,revision)=>({method:'run',request:{startKey:String(startKey),expectedPlanVersion:'1',targets:[{node:'result',port:'out'}],input:{revision,text:'kousui',mode:'compose'}}});
  const workerRunning=()=>until(async()=> (await host({method:'status'})).workerProcesses>0,10000);
  const drained=()=>until(async()=>{const status=await host({method:'status'});return status.workerProcesses===0&&status.physical.physicalJobs===0?status:null;},10000);
  const refused=async (operation,code)=>{const {response,value}=await request(endpoint,operation);assert(!response.ok);assert.equal(value.ok,false);assert.equal(value.error?.code,code);};
  const cancelled=(await host(startRequest(1,1))).receipt;
  await workerRunning();
  await host({method:'cancelRun',key:cancelled.key});
  await drained();
  const {snapshot}=await host({method:'getRun',key:cancelled.key});
  assert.equal(snapshot.state,'terminal');
  assert(Object.values(snapshot.physical).every(value=>value===0));
  assert.equal(snapshot.result?.reason,'cancelled');
  await host({method:'invalidateInput',expectedPlanVersion:'1',revision:2});
  const protectedRun=(await host(startRequest(2,2))).receipt;
  await workerRunning();
  await host({method:'protection',enabled:true});
  assert.equal((await drained()).phase,'protected');
  await refused({method:'getRun',key:protectedRun.key},'external-protected');
  await refused(startRequest(3,3),'external-protected');
  await host({method:'protection',enabled:false});
  const restored=await host({method:'prepare',graph});
  assert.equal(restored.missing.length,0);
  await host({method:'activate',reviewId:restored.reviewId});
  const revokedRun=(await host(startRequest(1,1))).receipt;
  await workerRunning();
  const subject=restored.requests.find(item=>item.kind==='execute');
  assert(subject);
  await host({method:'revoke',id:subject.id});
  assert.equal((await drained()).phase,'empty');
  await refused({method:'getRun',key:revokedRun.key},'external-not-ready');
  await refused(startRequest(2,2),'external-not-ready');
  console.log(JSON.stringify({kind:'built-windows-authority-regression',cancelDuringWorker:true,protectDuringWorker:true,revokeDuringWorker:true,physicalEnding:true}));
 }
 if(optional){
  await checkOptionalNodeIntegration({artifact:resolve(optional),trialIndexSha256,folder:resolve(folder),data,url,key,connection,manifest,request,call,until});
 }
 await stop();
 // A crashed launcher must not orphan the privileged server/Host or isolated Workers.
 const crashData=join(root,'crash-data');
 ownedCrash=new OwnedLauncherJob([resolve(folder,'DIY_IME2.exe'),'--no-browser','--data-root',crashData,'--port','0']);
 const crashStart=await ownedCrash.started;url=crashStart.startup.url;assert.equal(typeof url,'string');
 const observed=await until(async()=>{const current=await ownedCrash.call('members');return current.members.some(p=>p.image==='worker.exe')?current:null;},30000);
 assert(observed.members.some(p=>p.image==='node.exe'));assert(observed.members.some(p=>p.image==='diy-ime2-node-manager.exe'));
 assert(observed.members.some(p=>p.pid===crashStart.pid),'original launcher must remain in its Job');
 assert.equal((await ownedCrash.call('crash')).originalHandleSignalled,true);
 await until(async()=>{const current=await ownedCrash.call('members');return current.active===0&&current.listed===0&&current.members.length===0?current:null;},30000);
 const ownership=await ownedCrash.call('assertEmpty');assert.equal(ownership.emptyBeforeJobClose,true);
 await ownedCrash.close();ownedCrash=undefined;
 console.log(JSON.stringify({kind:'launcher-crash-job-proof',observedMembers:observed.members.length,originalHandleSignalled:true,emptyBeforeJobClose:true,pidAncestryUsed:false}));
 if (manifest.desktopWebview !== undefined) await checkDesktop();
 console.log(JSON.stringify({kind:'built-windows-application',files:manifest.files.length,firstBootMs,restartMs,runMs,officialPackages:57,definitions:71,explicitConsent:true,partialConsentRefused:true,savedReopen:true,unicodeTieUnknownEmpty:true,noPathToolchain:true,trueClose:true,launcherCrashChildrenEnded:true}));
}finally{clearInterval(beat);if(ownedCrash)await ownedCrash.close();if(child){try{await stop();}catch{child.kill();await closed;}}if(dirname(root)!==resolve(tmpdir())||!root.startsWith(join(tmpdir(),'diyime-app-smoke-')))throw Error('unsafe cleanup');removePrivateAppFixture(root);}
