// Exercise the real Windows broker with the shared #381 graph and pinned packages.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {createInterface} from 'node:readline';
import {readFileSync,writeFileSync,mkdtempSync,mkdirSync,rmSync} from 'node:fs';
import {join} from 'node:path';
import {tmpdir} from 'node:os';
import {setTimeout as delay} from 'node:timers/promises';
const [hostExe,managerExe,worker,dll,official,option]=process.argv.slice(2);
const retain=option==='--s1';
assert(!option||retain);
if(!official) throw Error('usage: HOST MANAGER WORKER DLL OFFICIAL_DIRECTORY [--s1]');
const root=mkdtempSync(join(tmpdir(),'diyime-resource-graph-'));
class Client {
  constructor(exe, config) {
    this.serial = 0;
    this.pending = new Map();
    this.child = spawn(exe, [config], {windowsHide: true, stdio: 'pipe'});
    this.stderr = [];
    this.child.stderr.on('data', data => this.stderr.push(data));
    this.ended = new Promise(resolve => this.child.on('close', code => {
      for (const p of this.pending.values()) p.reject(Error('Host ended ' + code));
      this.pending.clear();
      resolve(code);
    }));
    createInterface({input: this.child.stdout}).on('line', line => {
      const value = JSON.parse(line);
      const p = this.pending.get(value.id);
      assert(p, 'response must name an outstanding request');
      this.pending.delete(value.id);
      p.resolve(value);
    });
  }
  send(operation, payload = Buffer.alloc(0)) {
    const id = String(++this.serial);
    const json = Buffer.from(JSON.stringify({id, operation}));
    const header = Buffer.alloc(12);
    header.writeUInt32LE(json.length);
    header.writeBigUInt64LE(BigInt(payload.length), 4);
    const answer = new Promise((resolve, reject) => this.pending.set(id, {resolve, reject}));
    this.child.stdin.write(Buffer.concat([header, json, payload]));
    answer.id = id;
    return answer;
  }
  async call(operation, payload) {
    const reply = await this.send(operation, payload);
    assert.equal(reply.ok, true, JSON.stringify(reply.error));
    return reply.data;
  }
  async close() {
    this.child.stdin.end();
    assert.equal(await this.ended, 0, Buffer.concat(this.stderr).toString());
  }
}
async function until(check) {
  const end = performance.now() + 60000;
  while (performance.now() < end) {
    const value = await check();
    if (value) return value;
    await delay(2);
  }
  throw Error('Host did not settle');
}
const kinds=['text.romaji-to-hiragana','text.dictionary-exact','text.select-candidates','text.stringify'];
const resources=join(root,'resources');
mkdirSync(join(resources,'shared'),{recursive:true});
const graph=JSON.parse(readFileSync(new URL('../tests/contracts/dictionary_resource_graph.json',import.meta.url))).F01;
const file=join(resources,graph.resources[0].reference);
const source='reading\tsurface\tweight\nこうすい\t降水\t90\nこうすい\t香水\t30\n';
const legacy={version:1,edges:graph.edges,nodes:graph.nodes.map(n=>n.kind===kinds[1]?{...n,config:{path:graph.resources[0].reference}}:n)};
const targets=['a','b'].map(node=>({node,port:'out'}));
let sequence=0, lastKey;
async function query(expected, outputs=targets, text='kousui') {
 const start=performance.now();
 const {receipt}=await host.call({method:'run',request:{startKey:String(++sequence),expectedPlanVersion:'1',targets:outputs,input:{revision:sequence,text,mode:'compose'}}});
 lastKey=receipt.key;
 const snapshot=await until(async()=>{
   const {snapshot}=await host.call({method:'getRun',key:receipt.key});
   return snapshot.state==='terminal'&&Object.values(snapshot.physical).every(n=>n===0)?snapshot:null;
 });
 assert.equal(snapshot.result.reason,'completed',JSON.stringify(snapshot.result));
 const values=outputs.map(t=>snapshot.result.ports.find(p=>p.endpoint.node===t.node).value);
 if(outputs.length===2) assert.deepEqual(values[0],values[1]);
 assert.equal(values[0].status,'data',JSON.stringify(values[0]));
 const options=values[0].packet.root.options;
 if(typeof expected==='string') assert.deepEqual(options.map(o=>o.value.text),[expected,'香水']);
 else assert.deepEqual(options.map(o=>[o.value.text,o.score]),expected);
 return performance.now()-start;
}
async function prepare(g=graph) {
 const r=await host.call({method:'prepare',graph:g});
 assert(!JSON.stringify(r).includes(resources));
 return r;
}
async function approve(r,missing=r.missing) {
 if(missing.length) await host.call({method:'approve',reviewId:r.reviewId,ids:missing.map(m=>m.id),save:true});
}
async function activate(r) {
 await approve(r);
 const response=await host.call({method:'activate',reviewId:r.reviewId});
 assert.equal(response.phase,'ready');
 sequence=0;
 return response.sessionEpoch;
}
async function compare(g) {
 const start=performance.now();
 const r=await prepare(g);
 await activate(r);
 const prepareMs=performance.now()-start;
 if(retain) await until(async()=>{
   const {s1}=await host.call({method:'status'});
   assert.deepEqual(s1.workers.map(w=>w.nodeId).sort(),['a','b','kana']);
   return s1.workers.every(w=>w.ready);
 });
 const firstMs=await query('降水');
 const samples=[];
 for(let i=0;i<20;i++) samples.push(await query('降水'));
 samples.sort((a,b)=>a-b);
 console.log(JSON.stringify({retain,sourceBytes:readFileSync(file).length,version:g.version,prepareMs,firstMs,
   warmMedianMs:(samples[9]+samples[10])/2,p95Ms:samples[18],maximumMs:samples[19]}));
}
const packageManager={officialRoot:official,dataRoot:join(root,'data'),workspace:join(root,'workers'),
   worker,runtimeDll:dll,
   policy:{processMemoryBytes:536870912,wasmMemoryBytes:134217728,
   fuelPerCall:50000000,walltimeMs:30000,terminationGraceMs:5},
   dictionaryBindings:{dictionary:{root:resources,
   referencePointer:'/path',maxFileBytes:1048576,maxTotalBytes:1048576,maxFiles:4,budgetMs:1000}}};
const resourcePolicy={maxActiveRuns:4,maxPhysicalJobs:8,maxObservers:16,maxQueuedJobs:8,
   maxQueuedInputBytes:1048576,maxRetainedRuns:8,maxRetainedBytes:8388608,
   maxResultBytesPerRun:1048576,retentionMs:60000,cancelGraceMs:5,
   maxDedupeEntries:64,maxTombstones:64,queueWaitMs:null};
const managerPath=join(root,'manager.json'),hostPath=join(root,'host.json');
 writeFileSync(managerPath,JSON.stringify(packageManager));
 writeFileSync(hostPath,JSON.stringify({packageManager,resourcePolicy,...(retain?{s1Retention:{maxWorkers:4}}:{}),permissionRoot:join(root,'permissions'),
   requestBytes:1048576,responseBytes:16777216}));
let manager,host;
try {
 manager=new Client(managerExe,managerPath);
 const frames=kinds.map(kind=>{const frame=readFileSync(join(official,'packages',kind+'.diynode')),size=Buffer.alloc(8);
 size.writeBigUInt64LE(BigInt(frame.length));
 return Buffer.concat([size,frame]);});
 const count=Buffer.alloc(4);
 count.writeUInt32LE(frames.length);
 const review=await manager.call({method:'review'},Buffer.concat([count,...frames]));
 await manager.call({method:'commit',reviewId:review.reviewId,
   allowDowngrade:false,allowSameVersionRebuild:false});
 await manager.close();
 manager=undefined;
 host=new Client(hostExe,hostPath);
 // No file exists. A partial approval must stop before the broker asks for it.
 const invalid=structuredClone(graph);
 invalid.resourceEdges.pop();
 assert.equal((await host.send({method:'prepare',graph:invalid})).error.code,'missing-resource');
 const partial=await prepare();
 assert.deepEqual(partial.dictionaryInputs,graph.resourceInputs.map(consumer=>({declaration:'g',consumer})));
 const reads=partial.requests.filter(r=>r.kind==='resourceRead');
 assert.deepEqual(reads.map(r=>r.nodes),[['a'],['b']]);
 assert.notEqual(reads[0].id,reads[1].id);
 await approve(partial,partial.missing.filter(r=>r.id!==reads[1].id));
 const denied=await host.send({method:'activate',reviewId:partial.reviewId});
 assert.equal(denied.ok,false);
 assert.equal(denied.error.code,'permission-required');
 for(const kind of ['execute','inputFlow','resourceRead']) {
   const selected=partial.requests.filter(r=>r.kind===kind&&r.nodes.some(n=>n==='a'||n==='b'));
   assert.equal(selected.length,2);
   assert.notEqual(selected[0].id,selected[1].id);
 }
 writeFileSync(file,source);
 const second=await prepare();
 assert.deepEqual(second.missing.map(r=>r.id),[reads[1].id]);
 const epoch=await activate(second);
 const rewired=structuredClone(graph);
 rewired.resources[0].id='new';
 for(const e of rewired.resourceEdges)e.from.node='new';
 const preview=await prepare(rewired);
 assert.equal(preview.missing.filter(r=>r.kind==='resourceRead').length,2);
 assert.equal((await host.send({method:'activate',reviewId:preview.reviewId})).error.code,'permission-required');
 assert.equal((await host.call({method:'status'})).sessionEpoch,epoch);
 await query('降水');
 // Cancel before the new index is published. The previous session stays usable.
 const pending=await prepare();
 const work=host.send({method:'activate',reviewId:pending.reviewId});
 await host.call({method:'cancel',requestId:work.id});
 assert.equal((await work).ok,false);
 assert.equal((await host.call({method:'status'})).sessionEpoch,epoch);
 await query('降水');
 // Only the second file is malformed; the valid first index must not leak through.
 const split=structuredClone(graph);
 split.resources.push({...graph.resources[0],id:'h',reference:'other.tsv'});
 split.resourceEdges[1].from.node='h';
 writeFileSync(join(resources,'other.tsv'),'invalid');
 writeFileSync(file,source.replace('降水','洪水'));
 const mixed=await prepare(split);
 await approve(mixed);
 assert.equal((await host.send({method:'activate',reviewId:mixed.reviewId})).ok,false);
 assert.equal((await host.call({method:'status'})).sessionEpoch,epoch);
 await query('降水');
 for(const bad of ['invalid dictionary','x'.repeat(1048577)]) {
    writeFileSync(file,bad);
    const pending=await prepare();
    assert.equal((await host.send({method:'activate',reviewId:pending.reviewId})).ok,false);
    assert.equal((await host.call({method:'status'})).sessionEpoch,epoch);
    await query('降水');
 }
 writeFileSync(file,source.replace('降水','洪水'));
 await query('降水');
 assert.notEqual(await activate(await prepare()),epoch);
 await query('洪水');
 const old=lastKey;
 await host.call({method:'revoke',id:reads[0].id});
 await until(async()=>{
    const s=await host.call({method:'status'});
    return s.workerProcesses===0 && s.physical.physicalJobs===0;
 });
 assert.equal((await host.send({method:'getRun',key:old})).ok,false);
 assert.notEqual((await host.call({method:'status'})).phase,'ready');
 const after=await prepare();
 assert.deepEqual(after.missing.map(r=>r.id),[reads[0].id]);
 await activate(after);
 await query('洪水');
 const protectedKey=lastKey;
 await host.call({method:'protection',enabled:true});
 assert.equal((await host.call({method:'status'})).phase,'protected');
 await host.call({method:'protection',enabled:false});
 assert.equal((await host.send({method:'getRun',key:protectedKey})).ok,false);
 assert.notEqual((await host.call({method:'status'})).phase,'ready');
 writeFileSync(file,source);
 await compare(legacy);
 await compare(graph);
 if(retain){
   const rows=Array.from({length:5000},(_,i)=>'追加'+i+'\t表記'+i+'\t1\n');
   writeFileSync(file,source+rows.join(''));
   await compare(graph);
   await compare(legacy);
 }
 // Verify both formats against the same repository fixture, including ties.
 writeFileSync(file,readFileSync(new URL('../examples/nodes/dictionary_exact/dictionary.tsv',import.meta.url)));
 for(const g of [legacy,graph]) {
   await activate(await prepare(g));
   await query([['降水',90],['香水',30],['洪水',90]]);
   await query([['本日',100],['本実',20]],targets,'honjitsu');
   await query([['30%',undefined]],targets,'30%');
   await query([['',undefined]],targets,'');
 }
 writeFileSync(file,source);
 // The pinned single-consumer chain also accepts the same declaration.
 const fixed=JSON.parse(readFileSync(new URL('../examples/graphs/official-dictionary.json',import.meta.url)));
 const consumer={node:'dictionary',port:'dictionary'};
 const wired={...fixed,version:2,resources:graph.resources,resourceInputs:[consumer],
   resourceEdges:[{from:graph.resourceEdges[0].from,to:consumer}]};
 const reviewFixed=await host.call({method:'prepareOfficialIme',graph:wired});
 await activate(reviewFixed);
 await query('降水',[{node:'dictionary',port:'out'}]);
 console.log('PASS: independent approvals, immutable fan-out, rollback, cancellation, revocation, protection and official pipeline');
} finally {
 if(manager) await manager.close();
 if(host) await host.close();
 rmSync(root,{recursive:true,force:true});
}
