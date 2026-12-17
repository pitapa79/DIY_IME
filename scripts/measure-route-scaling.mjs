// #413: アプリで分岐する枝の数を増やしたとき、準備・有効化・メモリ・変換時間がどう増えるかを測る。
// 各本数で「ローマ字→かな → アプリで分岐 → 枝ごとに辞書検索 → 合流 → 候補選択 → 文字列化」の
// グラフを作り、一度だけ許可を保存してから、新しい Host で準備と有効化を計測する。
// 枝の本数 0 は分岐・合流を置かない従来のグラフ。
// Usage: node scripts/measure-route-scaling.mjs HOST_EXE HOST_CONFIG [ROUNDS] [BRANCHES]
// BRANCHES はカンマ区切りの「条件つきの枝の数」。既定 0,0r,1,3,7（既定の枝を含めた本数は +1）。
// 0r は条件なしの分岐・合流だけを置いたグラフ（固定公式経路から外れるだけの影響を見る）。
import {spawn, execFileSync} from 'node:child_process';
import {createInterface} from 'node:readline';
import {performance} from 'node:perf_hooks';

const [hostExe, hostConfig, roundsText = '3', branchesText = '0,0r,1,3,7'] = process.argv.slice(2);
if (!hostConfig) throw Error('usage: HOST_EXE HOST_CONFIG [ROUNDS] [BRANCHES]');

class Client {
  constructor(exe, config) {
    this.child = spawn(exe, [config], {stdio: 'pipe', windowsHide: true});
    this.stderr = [];
    this.child.stderr.on('data', b => this.stderr.push(b));
    this.serial = 0;
    this.pending = new Map();
    this.ended = new Promise(resolve => this.child.on('close', code => {
      for (const p of this.pending.values()) p.reject(Error('Host ended ' + code + ' ' + Buffer.concat(this.stderr)));
      resolve(code);
    }));
    createInterface({input: this.child.stdout}).on('line', line => {
      const reply = JSON.parse(line), waiter = this.pending.get(reply.id);
      if (waiter) { this.pending.delete(reply.id); waiter.resolve(reply); }
    });
  }
  async call(operation) {
    const id = String(++this.serial), body = Buffer.from(JSON.stringify({id, operation})), header = Buffer.alloc(12);
    header.writeUInt32LE(body.length);
    header.writeBigUInt64LE(0n, 4);
    const reply = new Promise((resolve, reject) => this.pending.set(id, {resolve, reject}));
    this.child.stdin.write(Buffer.concat([header, body]));
    const r = await reply;
    if (!r.ok) throw Error(JSON.stringify(r.error));
    return r.data;
  }
  async close() { this.child.stdin.end(); return this.ended; }
}

const ROUTES = ['route1', 'route2', 'route3', 'route4', 'route5', 'route6', 'route7'];

function graph(branches, wrapped) {
  const nodes = [
    {id: 'input', kind: 'input.text', version: 1},
    {id: 'hiragana', kind: 'text.romaji-to-hiragana', version: 1},
    {id: 'select', kind: 'text.select-candidates', version: 1},
    {id: 'result', kind: 'text.stringify', version: 1},
  ];
  const edges = [
    {from: {node: 'input', port: 'out'}, to: {node: 'hiragana', port: 'in'}},
    {from: {node: 'select', port: 'out'}, to: {node: 'result', port: 'in'}},
  ];
  if (branches === 0 && !wrapped) {
    nodes.push({id: 'dictionary', kind: 'text.dictionary-exact', version: 1});
    edges.push({from: {node: 'hiragana', port: 'out'}, to: {node: 'dictionary', port: 'in'}},
      {from: {node: 'dictionary', port: 'out'}, to: {node: 'select', port: 'in'}});
    return {version: 1, nodes, edges};
  }
  const ports = ['default', ...ROUTES.slice(0, branches)];
  nodes.push(
    {id: 'route', kind: 'route.app', version: 1,
      config: {routes: ROUTES.slice(0, branches).map((port, i) => ({port, condition: 'cond' + (i + 1)}))}},
    {id: 'merge', kind: 'route.merge', version: 1});
  edges.push({from: {node: 'hiragana', port: 'out'}, to: {node: 'route', port: 'in'}},
    {from: {node: 'merge', port: 'out'}, to: {node: 'select', port: 'in'}});
  for (const port of ports) {
    const id = 'dictionary-' + port;
    nodes.push({id, kind: 'text.dictionary-exact', version: 1});
    edges.push({from: {node: 'route', port}, to: {node: id, port: 'in'}},
      {from: {node: id, port: 'out'}, to: {node: 'merge', port}});
  }
  return {version: 1, nodes, edges};
}

// Host とその子孫プロセスの数と、作業セット・コミットの合計（MB）。
function processTree(rootPid) {
  const script = `$all=Get-CimInstance Win32_Process|Select-Object ProcessId,ParentProcessId,Name,WorkingSetSize,PrivatePageCount;` +
    `$set=@{${rootPid}=$true};do{$n=$set.Count;foreach($p in $all){if($set.ContainsKey([int]$p.ParentProcessId)){$set[[int]$p.ProcessId]=$true}}}while($set.Count -ne $n);` +
    `$t=$all|Where-Object{$set.ContainsKey([int]$_.ProcessId)};` +
    `[pscustomobject]@{count=@($t).Count;workers=@($t|Where-Object Name -like '*worker*').Count;` +
    `ws=[math]::Round((($t|Measure-Object WorkingSetSize -Sum).Sum)/1MB,1);` +
    `commit=[math]::Round((($t|Measure-Object PrivatePageCount -Sum).Sum)/1MB,1)}|ConvertTo-Json -Compress`;
  return JSON.parse(execFileSync('powershell', ['-NoProfile', '-Command', script], {encoding: 'utf8'}));
}

async function convert(host, plan, revision, text, route) {
  const started = performance.now();
  await host.call({method: 'invalidateInput', expectedPlanVersion: plan.version, revision});
  const input = {revision, text, mode: 'compose', ...(route ? {route} : {})};
  const receipt = await host.call({method: 'run', request: {
    startKey: String(revision), expectedPlanVersion: plan.version,
    targets: [{node: 'result', port: 'out'}], input,
  }});
  const key = receipt.receipt.key;
  for (;;) {
    const {snapshot} = await host.call({method: 'getRun', key});
    const idle = ['running', 'cancelRequested', 'stalled', 'queued'].every(f => snapshot.physical[f] === 0);
    if (snapshot.state === 'terminal' && idle) return performance.now() - started;
    await new Promise(r => setTimeout(r, 1));
  }
}

const median = values => [...values].sort((a, b) => a - b)[Math.floor(values.length / 2)];
const round = v => Math.round(v * 10) / 10;

for (const spec of branchesText.split(',')) {
  const branches = parseInt(spec, 10), wrapped = spec.endsWith('r');
  const g = graph(branches, wrapped);
  const setup = new Client(hostExe, hostConfig);
  const review = await setup.call({method: 'prepare', graph: g});
  if (review.missing.length) {
    await setup.call({method: 'approve', reviewId: review.reviewId, ids: review.missing.map(r => r.id), save: true});
  }
  await setup.close();
  const samples = {prepareMs: [], activateMs: [], firstConvertMs: [], convertMs: [], processes: [], workers: [], workingSetMb: [], commitMb: []};
  for (let i = 0; i < Number(roundsText); i++) {
    const host = new Client(hostExe, hostConfig);
    await host.call({method: 'definitions'});
    let t = performance.now();
    const again = await host.call({method: 'prepare', graph: g});
    samples.prepareMs.push(performance.now() - t);
    if (again.missing.length) throw Error('permissions were not saved');
    t = performance.now();
    const active = await host.call({method: 'activate', reviewId: again.reviewId});
    samples.activateMs.push(performance.now() - t);
    const plan = {version: active.state.activePlanVersion};
    // 最後の条件つきの枝（枝なしなら既定）を選んで変換する。
    const route = branches ? ROUTES[branches - 1] : undefined;
    samples.firstConvertMs.push(await convert(host, plan, 1, 'kousui', route));
    const later = [];
    for (let r = 2; r < 12; r++) later.push(await convert(host, plan, r, 'kousui', route));
    samples.convertMs.push(median(later));
    if (process.env.DIY_ROUTE_STATUS && i === 0) {
      const status = await host.call({method: 'status'});
      console.log(JSON.stringify({branches: spec, s1: status.s1 ?? null}));
    }
    const tree = processTree(host.child.pid);
    samples.processes.push(tree.count);
    samples.workers.push(tree.workers);
    samples.workingSetMb.push(tree.ws);
    samples.commitMb.push(tree.commit);
    await host.close();
  }
  const summary = {conditionalBranches: branches, routeNodes: branches > 0 || wrapped, dictionaryNodes: branches + 1, rounds: Number(roundsText)};
  for (const [k, v] of Object.entries(samples)) summary[k] = round(median(v));
  console.log(JSON.stringify(summary));
}
