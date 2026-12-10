// Measures how plan preparation grows with the number of distinct Node kinds.
// Each count builds a chain input.text -> N single-input official text kinds,
// approves it once (saved), then times preparation in fresh Host processes.
// Usage: node scripts/measure-prepare-scaling.mjs HOST_EXE HOST_CONFIG [ROUNDS] [COUNTS]
// COUNTS is a comma list, default 1,2,4,8,16,32.
import {spawn} from 'node:child_process';
import {createInterface} from 'node:readline';
import {readFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
import {performance} from 'node:perf_hooks';

const [hostExe, hostConfig, roundsText = '3', countsText = '1,2,4,8,16,32'] = process.argv.slice(2);
if (!hostConfig) throw Error('usage: HOST_EXE HOST_CONFIG [ROUNDS] [COUNTS]');
const official = fileURLToPath(new URL('../distribution/official/', import.meta.url));
const index = JSON.parse(readFileSync(official + 'bundled.json', 'utf8'));
// Each bundled package carries its own manifest (#291): read the Node definition from the frame.
const definition = kind => {
  const frame = readFileSync(`${official}packages/${kind}.diynode`);
  return JSON.parse(frame.subarray(24, 24 + frame.readUInt32LE(12)).toString('utf8')).node;
};

// Single-input kinds that keep a Japanese text packet: text -> text first,
// then any -> any, so every edge in the chain is compatible.
const single = index.packages
  .map(p => definition(p.kind))
  .filter(n => n.inputs.length === 1 && n.inputs[0].port.id === 'in'
    && n.inputs[0].port.language === 'ja' && n.inputs[0].port.dataType.id === 'text-packet');
const keeps = root => n => n.inputs[0].port.root === root
  && n.outputs.some(o => o.id === 'out' && o.root === root && o.language === 'ja');
// input.text emits romaji (ja-Latn): the chain starts with its converter.
const chainable = [{kind: 'text.romaji-to-hiragana', version: 1},
  ...[...single.filter(keeps('text')), ...single.filter(keeps('any'))]
    .map(n => ({kind: n.kind, version: n.version}))];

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

function graph(count) {
  const nodes = [{id: 'input', kind: 'input.text', version: 1}];
  const edges = [];
  let previous = 'input';
  for (const [i, node] of chainable.slice(0, count).entries()) {
    const id = 'n' + i;
    nodes.push({id, kind: node.kind, version: node.version});
    edges.push({from: {node: previous, port: 'out'}, to: {node: id, port: 'in'}});
    previous = id;
  }
  return {version: 1, nodes, edges};
}

const counts = countsText.split(',').map(Number).filter(n => n <= chainable.length);
console.log(JSON.stringify({chainableKinds: chainable.length}));
for (const count of counts) {
  const g = graph(count);
  // Approve once and save, so later Hosts prepare without new consent.
  const setup = new Client(hostExe, hostConfig);
  const review = await setup.call({method: 'prepare', graph: g});
  if (review.missing.length) {
    await setup.call({method: 'approve', reviewId: review.reviewId, ids: review.missing.map(r => r.id), save: true});
  }
  await setup.close();
  const samples = [];
  for (let round = 0; round < Number(roundsText); round++) {
    const host = new Client(hostExe, hostConfig);
    await host.call({method: 'definitions'});
    const started = performance.now();
    const again = await host.call({method: 'prepare', graph: g});
    samples.push(Math.round((performance.now() - started) * 10) / 10);
    if (again.missing.length) throw Error('permissions were not saved');
    await host.close();
  }
  samples.sort((a, b) => a - b);
  console.log(JSON.stringify({kinds: count, prepareMs: samples, median: samples[Math.floor(samples.length / 2)]}));
}
