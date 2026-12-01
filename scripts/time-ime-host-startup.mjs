// Times each step of an IME Host start as the TSF bridge performs it:
// process launch, official IME preparation, activation and conversions.
// Usage: node scripts/time-ime-host-startup.mjs HOST_EXE HOST_CONFIG [ROUNDS]
import {spawn} from 'node:child_process';
import {createInterface} from 'node:readline';
import {readFileSync} from 'node:fs';
import {fileURLToPath} from 'node:url';
import {performance} from 'node:perf_hooks';

const [hostExe, hostConfig, roundsText = '1'] = process.argv.slice(2);
if (!hostConfig) throw Error('usage: HOST_EXE HOST_CONFIG [ROUNDS]');
const graph = JSON.parse(readFileSync(fileURLToPath(new URL('../examples/graphs/official-dictionary.json', import.meta.url)), 'utf8'));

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

async function convert(host, plan, revision, text, mode) {
  const started = performance.now();
  await host.call({method: 'invalidateInput', expectedPlanVersion: plan.version, revision});
  const receipt = await host.call({method: 'run', request: {
    startKey: String(revision), expectedPlanVersion: plan.version,
    targets: [{node: 'result', port: 'out'}, {node: 'dictionary', port: 'out'}],
    input: {revision, text, mode},
  }});
  const key = receipt.receipt.key;
  for (;;) {
    const {snapshot} = await host.call({method: 'getRun', key});
    const idle = ['running', 'cancelRequested', 'stalled', 'queued'].every(f => snapshot.physical[f] === 0);
    if (snapshot.state === 'terminal' && idle) return performance.now() - started;
    await new Promise(r => setTimeout(r, 1));
  }
}

for (let round = 0; round < Number(roundsText); round++) {
  const t0 = performance.now();
  const host = new Client(hostExe, hostConfig);
  const marks = {};
  await host.call({method: 'definitions'});
  marks.firstReplyMs = performance.now() - t0;
  let t = performance.now();
  const review = await host.call({method: 'prepareOfficialIme', graph});
  marks.prepareMs = performance.now() - t;
  t = performance.now();
  const active = await host.call({method: 'activate', reviewId: review.reviewId});
  marks.activateMs = performance.now() - t;
  marks.readyMs = performance.now() - t0;
  const plan = {version: active.state.activePlanVersion};
  // Optional idle gap, like a user typing before the first conversion.
  const gap = Number(process.env.DIY_TIME_GAP_MS || 0);
  if (gap) await new Promise(r => setTimeout(r, gap));
  marks.firstConvertMs = await convert(host, plan, 1, 'n', 'finalize');
  marks.secondConvertMs = await convert(host, plan, 2, 'kousui', 'compose');
  for (const k of Object.keys(marks)) marks[k] = Math.round(marks[k] * 10) / 10;
  await host.close();
  console.log(JSON.stringify(marks));
  const diagnostics = Buffer.concat(host.stderr).toString().trim();
  if (process.env.DIY_TIME_STDERR && diagnostics) console.log(diagnostics);
}
