// Fixed official bootstrap and registered graph integration; no cross-repository fetch.
import {spawn} from 'node:child_process';import {createInterface} from 'node:readline';import {readFileSync,writeFileSync,mkdtempSync,mkdirSync,rmSync,existsSync} from 'node:fs';import {join,dirname,resolve} from 'node:path';import {tmpdir} from 'node:os';import {createHash} from 'node:crypto';import {setTimeout as delay} from 'node:timers/promises';import assert from 'node:assert/strict';
const keepStageBFixture=process.argv[2]==='--stage-b-fixture';
const [managerExe,hostExe,worker,dll,packages,policyFile,imeProbe,tsfProbe]=process.argv.slice(keepStageBFixture?3:2);if(!policyFile)throw Error('usage: [--stage-b-fixture] MANAGER HOST WORKER DLL OFFICIAL_DIRECTORY RESOURCE_CONTRACT [IME_PROBE] [TSF_PROBE]');
const fixtureParent=resolve((keepStageBFixture && process.env.DIY_IME_STAGE_B_FIXTURE_PARENT) || tmpdir());
const root=mkdtempSync(join(fixtureParent,'diyime-official-host-')),releases=JSON.parse(readFileSync(join(packages,'node-release-index.json'),'utf8')),bundled=JSON.parse(readFileSync(join(packages,'bundled.json'),'utf8')).packages,index={source:releases.source,packages:releases.packages.filter(p=>bundled.some(b=>b.kind===p.kind&&b.sha256===p.sha256))};assert.equal(index.packages.length,57);assert.equal(bundled.length,57);
class Client {
 constructor(exe,config){this.child=spawn(exe,[config],{stdio:'pipe',windowsHide:true});this.stderr=[];this.child.stderr.on('data',b=>this.stderr.push(b));this.serial=0;this.pending=new Map();this.ended=new Promise(resolve=>this.child.on('close',code=>{for(const p of this.pending.values())p.reject(Error('Host ended '+code));resolve(code);}));createInterface({input:this.child.stdout}).on('line',line=>{const r=JSON.parse(line),p=this.pending.get(r.id);if(p){this.pending.delete(r.id);p.resolve(r);}});}
 send(operation,payload=Buffer.alloc(0)){const id=String(++this.serial),body=Buffer.from(JSON.stringify({id,operation})),header=Buffer.alloc(12);header.writeUInt32LE(body.length);header.writeBigUInt64LE(BigInt(payload.length),4);const promise=new Promise((resolve,reject)=>this.pending.set(id,{resolve,reject}));this.child.stdin.write(Buffer.concat([header,body,payload]));return promise;}
 async call(operation,payload){const r=await this.send(operation,payload);assert(r.ok,JSON.stringify(r.error));return r.data;}
 async close(){this.child.stdin.end();assert.equal(await this.ended,0,Buffer.concat(this.stderr).toString());}
}
const managerConfig={officialRoot:packages,dataRoot:join(root,'data'),workspace:join(root,'workers'),worker,runtimeDll:dll,policy:{processMemoryBytes:536870912,wasmMemoryBytes:134217728,fuelPerCall:null,walltimeMs:null,terminationGraceMs:5}};
const managerPath=join(root,'manager.json'),hostPath=join(root,'host.json');writeFileSync(managerPath,JSON.stringify(managerConfig));
let manager,host,stageBFixtureReady=false;
async function probe(executable,args,env=process.env) {
 const child=spawn(executable,args,{stdio:'inherit',env,windowsHide:true});
 const code=await new Promise((resolve,reject)=>{child.once('error',reject);child.once('exit',resolve);});
 assert.equal(code,0,'IME probe must succeed');
}
async function until(check){const end=Date.now()+60000;for(;;){const value=await check();if(value)return value;if(Date.now()>end)throw Error('Official Host did not settle');await delay(20);}}
try {
 manager=new Client(managerExe,managerPath);
 const before=(await manager.call({method:'list'})).catalog;assert.equal(before.entries.length,0);
 const bad=await manager.send({method:'bootstrap'},Buffer.from('not-an-upload'));assert.equal(bad.ok,false);assert.equal(bad.error.code,'manager-frame');assert.equal(await manager.ended,0);manager=new Client(managerExe,managerPath);
 for(let offset=0;offset<57;offset+=16){const step=Math.min(16,57-offset);const report=await manager.call({method:'bootstrap'});assert.equal(report.sourceCommit,index.source.commit);assert.equal(report.installed.length,step);assert.equal(report.present.length,offset);assert.equal(report.pending.length,57-offset-step);assert.equal(report.conflicts.length,0);assert.equal(report.executionPermissionGranted,false);assert.equal(report.complete,offset===48);console.log('Official bootstrap '+(offset+step)+'/57 passed');if(offset===0){await manager.close();manager=new Client(managerExe,managerPath);}}
 const revision=(await manager.call({method:'list'})).catalog.revision,repeated=await manager.call({method:'bootstrap'});assert.equal(repeated.installed.length,0);assert.equal(repeated.present.length,57);assert.equal(repeated.complete,true);assert.equal((await manager.call({method:'list'})).catalog.revision,revision);
 const stored=(await manager.call({method:'list'})).catalog.entries[0],objectPath=join(managerConfig.dataRoot,'objects',stored.packageSha256+'.diynode'),original=readFileSync(objectPath),altered=Buffer.from(original);altered[altered.length-1]^=1;writeFileSync(objectPath,altered);const corrupt=await manager.send({method:'bootstrap'});assert.equal(corrupt.ok,false);writeFileSync(objectPath,original);assert.equal((await manager.call({method:'bootstrap'})).complete,true);
 // An older same-ID package remains installed; official setup is never implicit upgrade consent.
 // #291: only the exact frozen shared-Wasm package is offered for the explicit update; a person's own import is not.
 const conflictConfig={...managerConfig,dataRoot:join(root,'conflict-data')},conflictPath=join(root,'conflict-manager.json');writeFileSync(conflictPath,JSON.stringify(conflictConfig));let conflict=new Client(managerExe,conflictPath);
 const frame=(manifestBytes,module)=>{const header=Buffer.alloc(24);header.write('DIY2NODE');header.writeUInt32LE(1,8);header.writeUInt32LE(manifestBytes.length,12);header.writeBigUInt64LE(BigInt(module.length),16);return Buffer.concat([header,manifestBytes,module]);};
 const upload=frames=>{const count=Buffer.alloc(4);count.writeUInt32LE(frames.length);return Buffer.concat([count,...frames.flatMap(f=>{const length=Buffer.alloc(8);length.writeBigUInt64LE(BigInt(f.length));return [length,f];})]);};
 // Upgrade an existing independent-package installation without granting execution.
 const prior=bundled.filter(p=>p.kind!=='text.dictionary-lattice');
 assert.equal(prior.length,56);
 const upgradePath=join(root,'upgrade-manager.json');
 writeFileSync(upgradePath,JSON.stringify({...managerConfig,dataRoot:join(root,'upgrade-data')}));
 const upgrade=new Client(managerExe,upgradePath);
 try {
  for(let i=0;i<prior.length;i+=16){
   const frames=prior.slice(i,i+16).map(p=>readFileSync(join(packages,'packages',p.kind+'.diynode')));
   const review=await upgrade.call({method:'review'},upload(frames));
   await upgrade.call({method:'commit',reviewId:review.reviewId,allowDowngrade:false,allowSameVersionRebuild:false});
  }
  const added=await upgrade.call({method:'bootstrap'});
  assert.deepEqual(added.installed,['official.text.dictionary-lattice']);
  assert.equal(added.present.length,56);
  assert.equal(added.complete,true);
  assert.equal(added.executionPermissionGranted,false);
  const current=(await upgrade.call({method:'list'})).catalog.entries;
  assert.equal(current.length,57);
  for(const p of bundled) assert.equal(current.find(e=>e.manifest.node.kind===p.kind).packageSha256,p.sha256);
 } finally {await upgrade.close();}
 try{const legacyModule=readFileSync(join(packages,'legacy','official.wasm')),frozenKinds=['text.stringify','text.romaji-to-hiragana'],frozen=frozenKinds.map(kind=>frame(readFileSync(join(packages,'legacy',kind+'.manifest.json')),legacyModule));
  const own=JSON.parse(readFileSync(join(packages,'legacy','demo.identity.manifest.json'),'utf8'));own.version='0.0.0';const ownFrame=frame(Buffer.from(JSON.stringify(own)),legacyModule);
  const review=await conflict.call({method:'review'},upload([...frozen,ownFrame]));await conflict.call({method:'commit',reviewId:review.reviewId,allowDowngrade:false,allowSameVersionRebuild:false});
  let report;for(let i=0;i<4;i++){report=await conflict.call({method:'bootstrap'});assert.equal(report.conflicts.length,3);assert.deepEqual([...report.upgradable].sort(),frozenKinds.map(k=>'official.'+k).sort());assert.equal(report.executionPermissionGranted,false);}assert.equal(report.pending.length,0);assert.equal(report.complete,false);
  let snapshot=(await conflict.call({method:'list'})).catalog;assert.equal(snapshot.entries.length,57);for(const [i,kind] of frozenKinds.entries())assert.equal(snapshot.entries.find(e=>e.manifest.node.kind===kind).packageSha256,createHash('sha256').update(frozen[i]).digest('hex'));
  // Reviewing the update changes nothing; a discarded review keeps the frozen packages.
  const update=await conflict.call({method:'updateReview'});assert.equal(update.remaining,0);assert.equal(update.executionPermissionGranted,false);assert.deepEqual(update.review.changes.map(c=>[c.nodeKind,c.change,c.requiresPermissionReview]).sort(),frozenKinds.map(k=>[k,'upgrade',true]).sort());
  assert.equal((await conflict.call({method:'list'})).catalog.revision,snapshot.revision);await conflict.call({method:'discard',reviewId:update.reviewId});assert.equal((await conflict.send({method:'commit',reviewId:update.reviewId,allowDowngrade:false,allowSameVersionRebuild:false})).ok,false);
  const confirmed=await conflict.call({method:'updateReview'});await conflict.call({method:'commit',reviewId:confirmed.reviewId,allowDowngrade:false,allowSameVersionRebuild:false});
  snapshot=(await conflict.call({method:'list'})).catalog;for(const kind of frozenKinds)assert.equal(snapshot.entries.find(e=>e.manifest.node.kind===kind).packageSha256,index.packages.find(p=>p.kind===kind).sha256);
  assert.equal(snapshot.entries.find(e=>e.manifest.node.kind==='demo.identity').manifest.version,'0.0.0');
  const none=await conflict.call({method:'updateReview'});assert.equal(none.reviewId,null);
  report=await conflict.call({method:'bootstrap'});assert.deepEqual(report.conflicts.map(c=>c.nodeKind),['demo.identity']);assert.deepEqual(report.upgradable,[]);assert.equal(report.complete,false);
  console.log('Official bootstrap kept frozen and own packages; the explicit update replaced only the frozen ones');}finally{await conflict.close();}
 const cancelConfig={...managerConfig,dataRoot:join(root,'cancel-data')},cancelPath=join(root,'cancel-manager.json');writeFileSync(cancelPath,JSON.stringify(cancelConfig));const cancelling=new Client(managerExe,cancelPath);try{const pending=cancelling.send({method:'bootstrap'}),requestId=String(cancelling.serial);const cancellation=await cancelling.call({method:'cancel',requestId});assert.equal(cancellation.cancelRequested,true);assert.equal((await pending).ok,false);assert.equal((await cancelling.call({method:'list'})).catalog.entries.length,0);console.log('Official bootstrap cancellation published no catalog entry');}finally{await cancelling.close();}
 await manager.close();manager=undefined;
 const resources=join(root,'resources');mkdirSync(resources);writeFileSync(join(resources,'dictionary.tsv'),'reading\tsurface\tweight\nこうすい\t降水\t90\nこうすい\t香水\t30\nこうすい\t洪水\t90\n');
 const resourcePolicy=JSON.parse(readFileSync(policyFile,'utf8')).resourceProfiles.bounded;Object.assign(resourcePolicy,{retentionMs:60000,maxPhysicalJobs:2,maxQueuedJobs:4});
 writeFileSync(hostPath,JSON.stringify({packageManager:{...managerConfig,dictionaryBindings:{dictionary:{root:resources,referencePointer:'/path',maxFileBytes:1048576,maxTotalBytes:1048576,maxFiles:4,budgetMs:1000}}},permissionRoot:join(root,'permissions'),resourcePolicy,requestBytes:1048576,responseBytes:16777216}));host=new Client(hostExe,hostPath);
 const definitions=(await host.call({method:'definitions'})).definitions;assert.equal(definitions.length,72);for(const p of index.packages)assert(definitions.some(d=>d.kind===p.kind&&d.version===p.nodeVersion));assert.deepEqual(definitions.map(d=>d.kind).sort(),['input.text','demo.packet','e2e.input','e2e.output','ime.output','ime.output.horizontal-list','ime.output.segment-tree','route.app','route.merge','learn.commit','learn.store','learn.lookup','personal.lookup','personal.adjust','search.bias',...index.packages.map(p=>p.kind)].sort());
 const kinds=['text.romaji-to-hiragana','text.dictionary-exact','text.select-candidates','text.stringify'];const ids=['hiragana','dictionary','select','result'];
 const graph={version:1,nodes:[{id:'input',kind:'input.text',version:1},...kinds.map((kind,i)=>({id:ids[i],kind,version:1}))],edges:[{from:{node:'input',port:'out'},to:{node:'hiragana',port:'in'}},...ids.slice(0,-1).map((id,i)=>({from:{node:id,port:'out'},to:{node:ids[i+1],port:'in'}}))]};
 const first=await host.call({method:'prepare',graph});assert.equal(first.requests.filter(r=>r.kind==='execute').length,4);assert.equal(first.requests.filter(r=>r.kind==='inputFlow').length,4);assert.equal(first.requests.filter(r=>r.kind==='resourceRead').length,1);assert(!first.requests.some(r=>r.kind==='networkUse'||r.kind==='secretUse'));
 await host.call({method:'approve',reviewId:first.reviewId,ids:first.missing.filter(r=>r.kind!=='resourceRead').map(r=>r.id),save:true});assert.equal((await host.send({method:'activate',reviewId:first.reviewId})).error.code,'permission-required');
 const review=await host.call({method:'prepare',graph});assert.deepEqual(review.missing.map(r=>r.kind),['resourceRead']);await host.call({method:'approve',reviewId:review.reviewId,ids:review.missing.map(r=>r.id),save:true});await host.call({method:'activate',reviewId:review.reviewId});
 async function run(text,revision,startKey){const {receipt}=await host.call({method:'run',request:{startKey:String(startKey),expectedPlanVersion:'1',targets:[{node:'result',port:'out'}],input:{revision,text,mode:'compose'}}});return until(async()=>{const {snapshot}=await host.call({method:'getRun',key:receipt.key});return snapshot.state==='terminal'&&Object.values(snapshot.physical).every(n=>n===0)?snapshot:null;});}
 for(const [text,expected,i] of [['kousui','降水',1],['honjitudesu','ほんじつです',2],['30%','30%',3],['','',4]]){if(i>1)await host.call({method:'invalidateInput',expectedPlanVersion:'1',revision:i});const snapshot=await run(text,i,i),value=snapshot.result.ports.find(p=>p.endpoint.node==='result').value;assert.equal(value.status,'data',JSON.stringify(snapshot));assert.deepEqual(value.packet,{version:1,root:{type:'text',text:expected}});}
 // A failed successor must not discard the approved plan or its immutable TSV.
 const originalActive=await host.call({method:'status'}),dictionaryPath=join(resources,'dictionary.tsv'),originalDictionary=readFileSync(dictionaryPath);
 const cancelledPreparation=host.send({method:'prepare',graph}),cancelledPreparationId=String(host.serial);await host.call({method:'cancel',requestId:cancelledPreparationId});assert.equal((await cancelledPreparation).ok,false);assert.equal((await host.call({method:'status'})).sessionEpoch,originalActive.sessionEpoch);
 writeFileSync(dictionaryPath,'reading\tsurface\tweight\nこうすい\t不正\t99\nzzz\t末尾不正\tnot-a-number\n');
 const broken=await host.call({method:'prepare',graph});assert.equal(broken.missing.length,0);assert.notEqual(broken.sessionEpoch,originalActive.sessionEpoch);
 assert.equal((await host.call({method:'status'})).sessionEpoch,originalActive.sessionEpoch);
 assert.equal((await host.send({method:'activate',reviewId:broken.reviewId})).ok,false);
 assert.equal((await host.call({method:'status'})).sessionEpoch,originalActive.sessionEpoch);
 await host.call({method:'invalidateInput',expectedPlanVersion:'1',revision:5});const preserved=await run('kousui',5,5);assert.equal(preserved.result.ports.find(p=>p.endpoint.node==='result').value.packet.root.text,'降水');
 const invalidGraph=structuredClone(graph);invalidGraph.version=2;assert.equal((await host.send({method:'prepare',graph:invalidGraph})).ok,false);
 assert.equal((await host.call({method:'status'})).sessionEpoch,originalActive.sessionEpoch);
 await host.call({method:'invalidateInput',expectedPlanVersion:'1',revision:6});const stillPreserved=await run('kousui',6,6);assert.equal(stillPreserved.result.ports.find(p=>p.endpoint.node==='result').value.packet.root.text,'降水');
 writeFileSync(dictionaryPath,'reading\tsurface\tweight\nこうすい\t香水\t99\n');
 const successor=await host.call({method:'prepare',graph});assert.equal(successor.missing.length,0);assert.equal((await host.call({method:'status'})).sessionEpoch,originalActive.sessionEpoch);
 const replaced=await host.call({method:'activate',reviewId:successor.reviewId});assert.equal(replaced.sessionEpoch,successor.sessionEpoch);assert.notEqual(replaced.sessionEpoch,originalActive.sessionEpoch);
 const fresh=await run('kousui',1,1);assert.equal(fresh.result.ports.find(p=>p.endpoint.node==='result').value.packet.root.text,'香水');assert.equal((await host.send({method:'getRun',key:stillPreserved.key})).ok,false);
 writeFileSync(dictionaryPath,originalDictionary);
 const again=await host.call({method:'prepare',graph});assert.equal(again.missing.length,0);await host.call({method:'activate',reviewId:again.reviewId});const recovered=await run('kousui',1,1);assert.equal(recovered.result.ports.find(p=>p.endpoint.node==='result').value.packet.root.text,'降水');
 console.log('Official successor transaction: invalid TSV/Graph retained the original Session and bytes; successful preparation atomically replaced it and refused old run keys');
 const revokedPending=await host.call({method:'prepare',graph});await host.call({method:'revoke',id:revokedPending.requests.find(r=>r.kind==='resourceRead').id});assert.equal((await host.send({method:'getRun',key:recovered.key})).ok,false);const revokedState=await host.call({method:'status'});assert.equal(revokedState.phase,'empty');assert.equal(revokedState.reviewId,null);assert.equal(revokedState.workerProcesses,0);
 console.log('Official successor cancellation retained the old plan; explicit revocation invalidated both active and pending owners');
 const tsfHostProbe=process.env.DIY_IME_TSF_HOST_PROBE;
 const imeHostTestProbe=process.env.DIY_IME_HOST_TEST_PROBE;
 if(imeProbe||tsfProbe||tsfHostProbe||imeHostTestProbe||keepStageBFixture){
  const nonOfficial=await host.send({method:'prepareOfficialIme',graph:{version:1,nodes:[graph.nodes[0]],edges:[]}});
  assert.equal(nonOfficial.error?.code,'external-official');
  const imeReview=await host.call({method:'prepareOfficialIme',graph});
  await host.call({method:'approve',reviewId:imeReview.reviewId,ids:imeReview.missing.map(r=>r.id),save:true});
  assert.equal((await host.call({method:'prepareOfficialIme',graph})).missing.length,0);
  await host.close();host=null;
  // IME Hosts run with the standard bundled-app caps, the only policy for which
  // the official pipeline reuses compiled code and retained Workers (#240), and
  // with the bundled app's resource policy (editor/server/application.ts POLICY):
  // the small test profile cannot retain a prepared dictionary index of a few
  // thousand entries, so every conversion would start fresh Workers (#246).
  const imeConfig=JSON.parse(readFileSync(hostPath,'utf8'));Object.assign(imeConfig.packageManager.policy,{fuelPerCall:50000000,walltimeMs:30000});const appPolicy=/const POLICY = (\{[^}]*\});/.exec(readFileSync(new URL('../editor/server/application.ts',import.meta.url),'utf8'));assert(appPolicy,'bundled app resource policy not found');imeConfig.resourcePolicy=JSON.parse(appPolicy[1].replace(/(\w+):/g,'"$1":'));assert.equal(imeConfig.resourcePolicy.maxRetainedBytes>=1048576,true);writeFileSync(hostPath,JSON.stringify(imeConfig));
  if(imeProbe)await probe(imeProbe,[hostExe,hostPath]);
  if(imeHostTestProbe){
   await probe(imeHostTestProbe,['--ignored','--exact','external::tests::selected_graph_uses_granted_input_flow_through_the_real_host'],
    {...process.env,DIY_IME_TEST_HOST:hostExe,DIY_IME_TEST_HOST_CONFIG:hostPath});
   // 変換中の単語登録（#420）：IME の Host 接続から個人辞書へ入れた語が次の変換に出る。
   await probe(imeHostTestProbe,['--ignored','--exact','external::tests::a_word_registered_while_converting_appears_from_the_next_conversion'],
    {...process.env,DIY_IME_TEST_HOST:hostExe,DIY_IME_TEST_HOST_CONFIG:hostPath});
  }
  if(tsfHostProbe){
   const env={...process.env,DIY_IME_TEST_HOST:hostExe,DIY_IME_TEST_HOST_CONFIG:hostPath};
   await probe(tsfHostProbe,['--ignored','--exact','host::tests::live_display_uses_its_own_output_through_the_tsf_bridge'],env);
   await probe(tsfHostProbe,['--ignored','--exact','host::tests::delayed_host_response_cannot_reach_the_next_document'],env);
   const emptyCatalogPath=join(root,'empty-catalog-host.json');
   const config=JSON.parse(readFileSync(hostPath,'utf8'));
   config.packageManager.dataRoot=join(root,'empty-catalog');
   writeFileSync(emptyCatalogPath,JSON.stringify(config));
   await probe(tsfHostProbe,['--ignored','--exact','host::tests::clean_host_failure_recovers_only_on_a_new_request'],
    {...env,DIY_IME_TEST_EMPTY_CATALOG_CONFIG:emptyCatalogPath});
  }
  if(tsfProbe){
   const env={...process.env,DIY_IME_TEST_HOST:hostExe,DIY_IME_TEST_HOST_CONFIG:hostPath};
   for(const test of ['interactive_app_converts_through_official_host','interactive_app_discards_pending_finalize_after_window_switch','interactive_app_enforces_protection']){
    await probe(tsfProbe,['--ignored','--exact',test],env);
   }
  }
 }
 // #424: one role set of several files converts a whole reading, next to exact lookup in the same plan.
 // Wired dictionaries need bounded Workers, so this Host runs with the bundled app's limits and policy.
 if(host){await host.close();host=null;}
 const latticePath=join(root,'lattice-host.json'),latticeConfig=JSON.parse(readFileSync(hostPath,'utf8')),bundledPolicy=/const POLICY = (\{[^}]*\});/.exec(readFileSync(new URL('../editor/server/application.ts',import.meta.url),'utf8'));assert(bundledPolicy,'bundled app resource policy not found');
 Object.assign(latticeConfig.packageManager.policy,{fuelPerCall:50000000,walltimeMs:30000});latticeConfig.resourcePolicy=JSON.parse(bundledPolicy[1].replace(/(\w+):/g,'"$1":'));latticeConfig.permissionRoot=join(root,'lattice-permissions');
 latticeConfig.packageManager.dictionaryBindings.lattice={root:resources,referencePointer:'/sources',referenceList:true,maxFileBytes:1048576,maxTotalBytes:1048576,maxFiles:16,budgetMs:1000};
 writeFileSync(latticePath,JSON.stringify(latticeConfig));host=new Client(hostExe,latticePath);
 mkdirSync(join(resources,'mini'));
 const mini={'words.txt':'まほう\t1\t1\t3000\t魔法\nけん\t1\t1\t3000\t剣\nけん\t1\t1\t2800\t県\nを\t2\t2\t100\tを\nつかう\t3\t3\t2000\t使う\n',
  'connection.txt':[4,0,100,2000,500,100,300,50,2000,2000,2000,2000,50,0,2000,2000,2000].join('\n')+'\n',
  'id.def':'0 BOS/EOS,*,*,*,*,*,*\n1 名詞,一般,*,*,*,*,*\n2 助詞,格助詞,一般,*,*,*,を\n3 動詞,自立,*,*,五段・ワ行促音便,基本形,使う\n',
  'game.tsv':'reading\tsurface\tweight\nまほうけん\t魔法剣\t0\n'};
 // Many words at every position: this reading needs more than the ordinary 50 million fuel, like long real sentences.
 const dense='か'.repeat(30),denseWhole='束0'.repeat(10);
 mini['words.txt']+=[1,2,3].flatMap(n=>[...Array(40)].map((_,i)=>`${'か'.repeat(n)}\t1\t1\t${3000+i}\t${n===3?'束':'語'+n}${i}\n`)).join('');
 for(const [name,text] of Object.entries(mini))writeFileSync(join(resources,'mini',name),text);
 const link=(from,to,port)=>({from:{node:from,port:'out'},to:{node:to,port}}),latticeGraph=(roles)=>({version:roles?3:2,
  nodes:[...graph.nodes,{id:'sentence',kind:'text.dictionary-lattice',version:1},{id:'pick',kind:'text.select-candidates',version:1},{id:'whole',kind:'text.stringify',version:1}],
  edges:[...graph.edges,link('hiragana','sentence','in'),link('sentence','pick','in'),link('pick','whole','in')],
  resources:[...Object.keys(mini).map((name,i)=>({id:'f'+i,kind:'dictionary.file',version:1,reference:'mini/'+name})),{id:'tsv',kind:'dictionary.file',version:1,reference:'dictionary.tsv'}],
  resourceInputs:[{node:'dictionary',port:'dictionary'},...(roles?[{node:'sentence',port:'dictionary'}]:[])],
  ...(roles?{resourceSets:[{id:'all',kind:'dictionary.set',version:1,slots:['slot1','slot2','slot3','slot4'],roles:{slot1:'words',slot2:'connection',slot3:'posNames',slot4:'list'}}]}:{}),
  resourceEdges:[link('tsv','dictionary','dictionary'),...(roles?[0,1,2,3].map(i=>link('f'+i,'all','slot'+(i+1))).concat(link('all','sentence','dictionary')):[])]});
 async function activateLattice(value,files){
  const asked=await host.call({method:'prepare',graph:value});assert.equal(asked.requests.filter(r=>r.kind==='resourceRead').length,files);
  await host.call({method:'approve',reviewId:asked.reviewId,ids:asked.missing.filter(r=>r.kind!=='resourceRead').map(r=>r.id),save:true});
  let reads=await host.call({method:'prepare',graph:value});if(reads.missing.length){assert(reads.missing.every(r=>r.kind==='resourceRead'));assert.equal((await host.send({method:'activate',reviewId:reads.reviewId})).error.code,'permission-required');reads=await host.call({method:'prepare',graph:value});await host.call({method:'approve',reviewId:reads.reviewId,ids:reads.missing.map(r=>r.id),save:true});}
  const ready=await host.call({method:'prepare',graph:value});assert.equal(ready.missing.length,0);await host.call({method:'activate',reviewId:ready.reviewId});
 }
 async function runBoth(text,startKey){const {receipt}=await host.call({method:'run',request:{startKey:String(startKey),expectedPlanVersion:'1',targets:[{node:'result',port:'out'},{node:'whole',port:'out'}],input:{revision:startKey,text,mode:'compose'}}});
  const snapshot=await until(async()=>{const {snapshot}=await host.call({method:'getRun',key:receipt.key});return snapshot.state==='terminal'&&Object.values(snapshot.physical).every(n=>n===0)?snapshot:null;});
  return id=>snapshot.result.ports.find(p=>p.endpoint.node===id).value;}
 await activateLattice(latticeGraph(true),5);
 for(const [text,exact,whole,i] of [['mahoukenwotukau','まほうけんをつかう','魔法剣を使う',1],['kousui','降水','こうすい',2],['ka'.repeat(30),dense,denseWhole,3]]){
  if(i>1)await host.call({method:'invalidateInput',expectedPlanVersion:'1',revision:i});
  const value=await runBoth(text,i);assert.equal(value('result').packet?.root.text,exact,JSON.stringify(value('result')));assert.equal(value('whole').packet?.root.text,whole,JSON.stringify(value('whole')));
 }
 // Without its set the Node's own package refuses activation, and the running plan stays.
 const unwired=latticeGraph(false),asked=await host.call({method:'prepare',graph:unwired});await host.call({method:'approve',reviewId:asked.reviewId,ids:asked.missing.map(r=>r.id),save:true});
 const refused=await host.call({method:'prepare',graph:unwired});assert.equal(refused.missing.length,0);assert.equal((await host.send({method:'activate',reviewId:refused.reviewId})).error.code,'lattice-not-prepared');
 await host.call({method:'invalidateInput',expectedPlanVersion:'1',revision:4});assert.equal((await runBoth('mahoukenwotukau',4))('whole').packet.root.text,'魔法剣を使う');
 await host.close();host=null;
 console.log('Official lattice: a consented role set of four files converted a whole sentence beside exact lookup; the unwired Node was refused');
 stageBFixtureReady=keepStageBFixture;
 console.log('Official bootstrap + production Main: all isolated installation proofs, exact 72-definition catalog, per-flow/resource consent and registered dictionary pipeline Unicode/tie/unknown/empty/saved-reopen compatibility passed.');
}finally{if(manager)await manager.close();if(host)await host.close();if(dirname(root)!==fixtureParent||!root.startsWith(join(fixtureParent,'diyime-official-host-')))throw Error('unexpected cleanup root');if(stageBFixtureReady)console.log('Stage B Host configuration: '+hostPath);else rmSync(root,{recursive:true,maxRetries:20,retryDelay:250});}
