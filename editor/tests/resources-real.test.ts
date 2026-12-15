import { createServer } from 'node:http';
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync, rmSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { expect, it } from 'vitest';
import { createApiMiddleware } from '../server/bridge';
import { createExternalApi } from '../src/externalApi';
import { parseGraph, type Graph } from '../src/model';
import { expand } from '../src/resources';

it('reviews a shared dictionary through the Editor bridge and preserves the previous snapshot on failure', async () => {
  const root = resolve('..'), bin = join(root,'target/debug'), officialRoot = join(root,'distribution/official');
  const folder = mkdtempSync(join(tmpdir(),'diyime-resource-editor-'));
  const resources = join(folder,'resources'), file = join(resources,'shared/words.tsv');
  const manager = join(folder,'manager.json'), host = join(folder,'host.json');
  const packageManager = {
    officialRoot, dataRoot:join(folder,'data'), workspace:join(folder,'workers'), worker:join(bin,'diy-ime2-wasm-worker.exe'),
    runtimeDll: process.env.DIYIME2_TEST_WASMTIME_DLL ?? join(root,'target/tools/wasmtime50/wasmtime-v50.0.1-x86_64-windows-c-api/lib/wasmtime.dll'),
    policy:{processMemoryBytes:536870912,wasmMemoryBytes:134217728,fuelPerCall:50000000,walltimeMs:30000,terminationGraceMs:5},
    dictionaryBindings:{dictionary:{root:resources,referencePointer:'/path',maxFileBytes:1048576,maxTotalBytes:1048576,maxFiles:4,budgetMs:1000}},
  };
  const resourcePolicy = JSON.parse(readFileSync(join(root,'tests/contracts/execution_control.json'),'utf8')).resourceProfiles.bounded;
  Object.assign(resourcePolicy,{maxPhysicalJobs:8,maxQueuedJobs:8,retentionMs:60000});
  mkdirSync(dirname(file),{recursive:true});
  writeFileSync(manager,JSON.stringify(packageManager));
  writeFileSync(host,JSON.stringify({packageManager,permissionRoot:join(folder,'permissions'),resourcePolicy,requestBytes:1048576,responseBytes:16777216}));
  const middleware = createApiMiddleware({packages:{executable:join(bin,'diy-ime2-node-manager.exe'),config:manager},
    external:{executable:join(bin,'diy-ime2-external-host.exe'),config:host}});
  const server = createServer((req,res) => middleware(req,res,() => {res.statusCode=404;res.end();}));
  let id = '';
  await new Promise<void>(done => server.listen(0,'127.0.0.1',done));
  const address = server.address();
  if (!address || typeof address === 'string') throw Error('listen');
  const origin = 'http://127.0.0.1:' + address.port;
  const api = createExternalApi((path,init) => fetch(origin+path,init));
  const guest = process.env.DIYIME_SET_GUEST;
  async function install() {
    const kinds = ['text.romaji-to-hiragana','text.dictionary-exact','text.select-candidates','text.stringify'];
    if (guest) kinds.push('merge');
    const count = Buffer.alloc(4);
    count.writeUInt32LE(kinds.length);
    const frames = kinds.flatMap(kind => {
      const bytes = readFileSync(kind==='merge' ? guest! : join(officialRoot,'packages',kind+'.diynode')), size = Buffer.alloc(8);
      size.writeBigUInt64LE(BigInt(bytes.length));
      return [size,bytes];
    });
    const res = await fetch(origin+'/api/node-packages/review',{method:'POST',headers:{'Content-Type':'application/octet-stream'},
      body:new Uint8Array(Buffer.concat([count,...frames]))});
    expect(res.status).toBe(200);
    const {reviewId} = (await res.json()).data;
    const committed = await fetch(origin+'/api/node-packages/commit',{method:'POST',headers:{'Content-Type':'application/json'},
      body:JSON.stringify({reviewId,allowDowngrade:false,allowSameVersionRebuild:false})});
    expect(committed.status).toBe(200);
  }
  async function activate(g: Graph) {
    const r = await api.prepare(id,g);
    if (r.missing.length) await api.approve(id,r,r.missing.map(m => m.id),false);
    return api.activate(id,r.reviewId);
  }
  async function results(startKey: string, group=false, text='kousui', branch?: 'a'|'b') {
    const targets=branch ? [branch] : group ? ['merge'] : ['a','b'];
    const {key} = await api.start(id,{startKey,expectedPlanVersion:'1',targets:targets.map(node => ({node,port:'out'})),
      input:{revision:Number(startKey),text,mode:'compose'}});
    const deadline = Date.now()+30000;
    while (Date.now() < deadline) {
      const {snapshot} = await api.getRun(id,key);
      if (snapshot.state === 'terminal' && Object.values(snapshot.physical).every(n => n === 0)) {
        expect(snapshot.result?.reason).toBe('completed');
        const outputs = targets.map(node => snapshot.result!.ports.find(p => p.endpoint.node === node)!.value);
        expect(outputs[0],JSON.stringify(outputs[0])).toMatchObject({status:'data'});
        if (targets.length === 2) expect(outputs[0]).toEqual(outputs[1]);
        return outputs[0];
      }
      await new Promise(done => setTimeout(done,10));
    }
    throw Error('run timeout');
  }
  try {
    await install();
    id = (await api.open()).connectionId;
    const g = parseGraph(JSON.stringify(JSON.parse(readFileSync(join(root,'tests/contracts/dictionary_resource_graph.json'),'utf8')).F01));
    const r = await api.prepare(id,g);
    expect(r.missing.filter(m => m.kind === 'resourceRead').map(m => m.nodes)).toEqual([['a'],['b']]);
    expect(JSON.stringify(r)).not.toContain(resources);
    await api.approve(id,r,r.missing.filter(m => m.kind !== 'resourceRead' || m.nodes[0] !== 'b').map(m => m.id),false);
    await expect(api.activate(id,r.reviewId)).rejects.toMatchObject({code:'permission-required'});
    writeFileSync(file,readFileSync(join(root,'examples/nodes/dictionary_exact/dictionary.tsv')));
    await activate(expand(g));
    const expected = await results('1');
    const active = await activate(g);
    expect(await results('1')).toEqual(expected);
    writeFileSync(file,'invalid');
    await expect(activate(g)).rejects.toThrow();
    expect((await api.status(id)).sessionEpoch).toBe(active.sessionEpoch);
    expect(await results('2')).toEqual(expected);

    // #396: the old JSON byte array exceeded the fixed fuel budget. Both
    // forms must now work even without retention or a third-party guest.
    const rows = Array.from({length:8999}, (_,i) => 'かな'+i+'\t語'+i+'\t1\n').join('');
    writeFileSync(file,'reading\tsurface\tweight\nこうすい\t香水\t1\n'+rows);
    await activate(expand(g));
    const large = await results('1');
    expect(JSON.stringify(large)).toContain('香水');
    await activate(g);
    expect(await results('1')).toEqual(large);
    // Nonblocking traces may drop events from concurrent branches. Exercise
    // each branch separately and read its own page before the next run.
    const ownersByEvent = new Map<string, Set<unknown>>();
    let revision = 1;
    for (const branch of ['a','b','a','b'] as const) {
      await api.traceStartDetailed(id);
      expect(await results(String(++revision),false,'kousui',branch)).toEqual(large);
      const trace = await api.traceRead(id,'0',256);
      await api.traceStop(id);
      for (const e of trace.events) {
        if (!e.node) continue;
        const owners = ownersByEvent.get(e.event) ?? new Set();
        owners.add(e.node);
        ownersByEvent.set(e.event,owners);
      }
    }
    for (const phase of ['worker-staging','worker-process','worker-cleanup']) {
      for (const boundary of ['started','finished']) {
        const event = phase+'-'+boundary;
        expect(ownersByEvent.get(event)?.size,event).toBe(3);
      }
    }
    writeFileSync(file,'invalid');
    await expect(activate(expand(g))).rejects.toThrow();
    expect(await results(String(++revision))).toEqual(large);

    // The set declarations may coexist with single-file consumers. The
    // extra files don't exist and must not generate grants or be opened.
    const sets = parseGraph(readFileSync(join(root,'tests/contracts/dictionary_sets.json'),'utf8'));
    const mixed: Graph = {...g,version:3,resourceSets:sets.resourceSets,
      resources:[...g.resources!,...sets.resources!],resourceEdges:[...g.resourceEdges!,...sets.resourceEdges!]};
    writeFileSync(file,readFileSync(join(root,'examples/nodes/dictionary_exact/dictionary.tsv')));
    const reviewed = await api.prepare(id,mixed);
    const grants = reviewed.requests.filter(m => m.kind==='resourceRead');
    expect(grants.map(m => m.nodes)).toEqual([['a'],['b']]);
    const live = await activate(mixed);
    expect(await results('1')).toEqual(expected);
    const unsupported = structuredClone(mixed);
    unsupported.resourceEdges![0].from.node='choice';
    await expect(api.prepare(id,unsupported)).rejects.toMatchObject({code:'unsupported-set-consumer'});
    expect((await api.status(id)).sessionEpoch).toBe(live.sessionEpoch);
    expect(await results('2')).toEqual(expected);
    await api.revoke(id,grants[0].id);
    expect((await api.status(id)).phase).not.toBe('ready');
    expect((await api.prepare(id,mixed)).missing.map(r => r.id)).toContain(grants[0].id);
    if (guest) {
      const search = parseGraph(readFileSync(join(root,'tests/contracts/dictionary_set_search.json'),'utf8'));
      const gFile = join(resources,'G.tsv'), sFile = join(resources,'S.tsv');
      const header = 'reading\tsurface\tweight\n';
      writeFileSync(gFile,header+'こうすい\t香水\t1\n');
      writeFileSync(sFile,header+'こうすい\t香水\t8\nこうすい\t降水\t5\n');
      const auto = parseGraph(readFileSync(join(root,'tests/contracts/dictionary_set_auto.json'),'utf8'));
      const choice = auto.resourceSets!.find(s=>s.id==='choice')!;
      // M and E do not exist. Only G must be requested and opened.
      const one = await api.prepare(id,auto);
      expect(one.requests.filter(m=>m.kind==='resourceRead').map(m=>m.nodes)).toEqual([['merge__exact_a']]);
      await activate(auto);
      expect(JSON.stringify(await results('1',true)).match(/香水|降水/g)).toEqual(['香水']);
      choice.selected='slot1';
      const pair = await api.prepare(id,auto);
      const pairReads = pair.requests.filter(m=>m.kind==='resourceRead');
      expect(pairReads).toHaveLength(2);
      await api.approve(id,pair,pair.missing.filter(m=>m.id!==pairReads[1].id).map(m=>m.id),false);
      await expect(api.activate(id,pair.reviewId)).rejects.toMatchObject({code:'permission-required'});
      await activate(auto);
      const automaticPair = await results('1',true);
      expect(JSON.stringify(await results('2',true,'sora')).match(/そら/g)).toEqual(['そら']);
      choice.selected='slot2';
      await expect(activate(auto)).rejects.toThrow();
      expect(await results('3',true)).toEqual(automaticPair);
      await api.revoke(id,pairReads[1].id);
      expect((await api.status(id)).phase).not.toBe('ready');
      const review = await api.prepare(id,search);
      const reads = review.requests.filter(m => m.kind==='resourceRead');
      expect(reads.map(m => m.nodes)).toEqual([['a'],['b']]);
      await api.approve(id,review,review.missing.filter(m=>m.id!==reads[1].id).map(m=>m.id),false);
      await expect(api.activate(id,review.reviewId)).rejects.toMatchObject({code:'permission-required'});
      await activate(search);
      const result = JSON.stringify(await results('1',true));
      expect(JSON.stringify(automaticPair)).toBe(result);
      if (process.env.DIYIME_SET_STRESS === '1') {
        for (let revision=2; revision<=102; revision++) {
          expect(JSON.stringify(await results(String(revision),true))).toBe(result);
        }
      }
      expect(result.match(/香水|降水/g)).toEqual(['香水','降水']);
      expect(JSON.stringify(await results('103',true,'sora')).match(/そら/g)).toEqual(['そら']);
      writeFileSync(sFile,header+'こうすい\t硬水\t7\n');
      await activate(search);
      expect(JSON.stringify(await results('1',true)).match(/香水|硬水|降水/g)).toEqual(['香水','硬水']);
      writeFileSync(sFile,'invalid');
      await expect(activate(search)).rejects.toThrow();
      expect(JSON.stringify(await results('2',true)).match(/香水|硬水/g)).toEqual(['香水','硬水']);
      await api.revoke(id,reads[1].id);
      expect((await api.status(id)).phase).not.toBe('ready');
      // Exercise nested declarations and selection with all four live grants.
      const four = structuredClone(search);
      four.resources = sets.resources;
      four.resourceSets = structuredClone(sets.resourceSets!);
      const work = four.resourceSets.find(s => s.id==='work')!;
      work.slots.push('slot3');
      four.resourceEdges = [...sets.resourceEdges!,
        {from:{node:'S',port:'out'},to:{node:'work',port:'slot3'}},
        {from:{node:'choice',port:'out'},to:{node:'merge',port:'dictionary'}}];
      for (const branch of ['c','d']) {
        four.nodes.push({id:branch,kind:'text.dictionary-exact',version:1});
        four.resourceInputs!.push({node:branch,port:'dictionary'});
        four.edges.push({from:{node:'kana',port:'out'},to:{node:branch,port:'in'}},
          {from:{node:branch,port:'out'},to:{node:'merge',port:branch}});
      }
      for (const [name,word] of [['M','硬水'],['E','降水'],['S','香水']]) {
        writeFileSync(join(resources,name+'.tsv'),header+'こうすい\t'+word+'\t3\n');
      }
      await activate(auto);
      const automaticFour = await results('1',true);
      choice.selected='slot3';
      await activate(auto);
      expect(JSON.stringify(await results('1',true)).match(/香水|硬水|降水/g)).toEqual(['香水']);
      await activate(parseGraph(JSON.stringify(four)));
      expect(await results('1',true)).toEqual(automaticFour);
      // Re-prepare the manual plan from the saved document after switching.
      await activate(parseGraph(JSON.stringify(four)));
      expect(JSON.stringify(await results('1',true)).match(/香水|硬水|降水/g)).toEqual(['香水','硬水','降水']);
    }
  } finally {
    if (id) await api.close(id);
    await middleware.close();
    server.closeAllConnections();
    await new Promise<void>(done => server.close(() => done()));
    if (dirname(folder) !== resolve(tmpdir()) || !folder.startsWith(join(tmpdir(),'diyime-resource-editor-'))) throw Error('fixture scope');
    rmSync(folder,{recursive:true});
  }
},180000);
