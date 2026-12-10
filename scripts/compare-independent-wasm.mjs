import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { cpus, release, tmpdir, totalmem } from 'node:os';
import { join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as delay } from 'node:timers/promises';

const [bundleArg, trialArg, pin, outputArg, samplesArg = '100', variantArg, modeArg = 'both'] = process.argv.slice(2);
assert(outputArg && /^[a-f0-9]{64}$/.test(pin),
  'usage: node scripts/compare-independent-wasm.mjs BUNDLE TRIAL TRIAL_INDEX_SHA256 OUTPUT [SAMPLES] [shared|pack|independent] [s0|s1|both]');
assert(!variantArg || ['shared', 'pack', 'independent'].includes(variantArg));
assert(['s0', 's1', 'both'].includes(modeArg));
assert(process.platform === 'win32', 'This comparison requires the Windows isolation Host');
const samples = Number(samplesArg);
assert(Number.isInteger(samples) && samples > 0 && samples <= 1000);
const [bundle, trial, output] = [bundleArg, trialArg, outputArg].map((value) => resolve(value));
const digest = (bytes) => createHash('sha256').update(bytes).digest('hex');
const load = (file) => JSON.parse(readFileSync(file));
const trialBytes = readFileSync(join(trial, 'trial-index.json'));
assert.equal(digest(trialBytes), pin);
const index = JSON.parse(trialBytes);
assert.equal(index.trialOnly, true);
assert.equal(index.sourceRepository, 'pitapa79/DIY_IME_node');
assert.match(index.sourceCommit, /^[a-f0-9]{40}$/);
for (const notice of index.noticeFiles) {
  assert(notice.path.split('/').every((part) => /^[a-zA-Z0-9_.-]+$/.test(part) && !['.', '..'].includes(part)));
  assert.equal(digest(readFileSync(join(trial, 'notices', notice.path))), notice.sha256);
}
const bundleIndex = load(join(bundle, 'bundle-manifest.json'));
assert.match(bundleIndex.sourceCommit, /^[a-f0-9]{40}$/);
const file = (relative) => {
  const entry = bundleIndex.files.find((item) => item.path.replaceAll('\\', '/') === relative);
  assert(entry, relative);
  const absolute = join(bundle, relative);
  const bytes = readFileSync(absolute);
  assert.equal(bytes.length, entry.bytes);
  assert.equal(digest(bytes), entry.sha256);
  return absolute;
};
const worker = file('bin/diy-ime2-wasm-worker.exe');
const managerExe = file('bin/diy-ime2-node-manager.exe');
const hostExe = file('bin/diy-ime2-external-host.exe');
const runtimeDll = file('runtime/wasmtime.dll');
const dictionaryGraph = load(file('examples/graphs/official-dictionary.json'));
const romajiGraph = load(file('examples/graphs/runtime-romaji.json'));

class Client {
  constructor(exe, config) {
    this.serial = 0;
    this.pending = new Map();
    this.process = spawn(exe, [config], { windowsHide: true, stdio: 'pipe' });
    this.process.stderr.resume();
    this.process.stdin.on('error', (error) => this.fail(error));
    this.process.on('error', (error) => this.fail(error));
    this.ended = new Promise((done) => this.process.once('close', (code) => {
      this.fail(new Error(`Host closed with code ${code}`));
      done(code);
    }));
    createInterface({ input: this.process.stdout }).on('line', (line) => {
      try {
        const value = JSON.parse(line);
        const pending = this.pending.get(value.id);
        assert(pending, 'unexpected reply');
        this.pending.delete(value.id);
        pending.resolve(value);
      } catch (error) {
        this.fail(error);
      }
    });
  }
  fail(error) {
    for (const pending of this.pending.values()) pending.reject(error);
    this.pending.clear();
  }
  send(operation, payload = Buffer.alloc(0)) {
    const id = String(++this.serial);
    const message = Buffer.from(JSON.stringify({ id, operation }));
    const header = Buffer.alloc(12);
    header.writeUInt32LE(message.length);
    header.writeBigUInt64LE(BigInt(payload.length), 4);
    let deadline;
    return new Promise((resolve, reject) => {
      deadline = setTimeout(() => reject(new Error(`Host deadline: ${operation.method}`)), 120_000);
      this.pending.set(id, { resolve, reject });
      this.process.stdin.write(Buffer.concat([header, message, payload]));
    }).finally(() => {
      clearTimeout(deadline);
      this.pending.delete(id);
    });
  }
  async call(operation, payload) {
    const reply = await this.send(operation, payload);
    assert(reply.ok, JSON.stringify(reply.error));
    return reply.data;
  }
  async close() {
    this.process.stdin.end();
    assert.equal(await this.ended, 0);
  }
}

function importBatch(frames) {
  const count = Buffer.alloc(4);
  count.writeUInt32LE(frames.length);
  return Buffer.concat([count, ...frames.flatMap((frame) => {
    const length = Buffer.alloc(8);
    length.writeBigUInt64LE(BigInt(frame.length));
    return [length, frame];
  })]);
}

function packages(label) {
  assert.match(label, /^[a-z0-9.-]+$/);
  const record = index.modules.find((item) => item.label === label);
  assert(record);
  const module = readFileSync(join(trial, label, 'guest.wasm'));
  assert.equal(module.length, record.moduleBytes);
  assert.equal(digest(module), record.moduleSha256);
  return record.packages.map((entry) => {
    assert.match(entry.kind, /^[a-z0-9.-]+$/);
    assert.equal(entry.file, `${entry.kind}.diynode`);
    const frame = readFileSync(join(trial, label, entry.file));
    assert.equal(frame.length, entry.bytes);
    assert.equal(digest(frame), entry.sha256);
    assert.equal(frame.subarray(0, 8).toString(), 'DIY2NODE');
    assert.equal(frame.readUInt32LE(8), 1);
    const end = 24 + frame.readUInt32LE(12);
    assert.deepEqual(frame.subarray(end), module);
    assert.equal(frame.readBigUInt64LE(16), BigInt(module.length));
    const manifestBytes = frame.subarray(24, end);
    assert.equal(digest(manifestBytes), entry.manifestSha256);
    const manifest = JSON.parse(manifestBytes);
    assert.equal(manifest.node.kind, entry.kind);
    assert.equal(manifest.packageId, entry.packageId);
    assert.equal(manifest.node.version, entry.nodeVersion);
    assert.equal(manifest.moduleSha256, record.moduleSha256);
    return { frame, entry, label };
  });
}

const variants = {
  shared: packages('shared'),
  pack: ['primitives', 'japanese', 'optional'].flatMap((name) => packages(`pack-${name}`)),
  independent: index.modules.filter((item) => item.label.startsWith('node-')).flatMap((item) => packages(item.label)),
};
const kindSet = (entries) => entries.map((item) => item.entry.kind).sort();
for (const entries of Object.values(variants)) assert.deepEqual(kindSet(entries), kindSet(variants.shared));
assert.equal(new Set(kindSet(variants.shared)).size, variants.shared.length);
const resourcePolicy = {
  maxActiveRuns: 4, maxPhysicalJobs: 24, maxObservers: 16, maxQueuedJobs: 64,
  maxQueuedInputBytes: 1048576, maxRetainedRuns: 16, maxRetainedBytes: 33554432,
  maxResultBytesPerRun: 1048576, retentionMs: 60000, cancelGraceMs: 5,
  maxDedupeEntries: 128, maxTombstones: 128, queueWaitMs: null,
};
const root = mkdtempSync(join(tmpdir(), 'diyime-independent-trial-'));
const resources = join(root, 'resources');
mkdirSync(resources);
writeFileSync(join(resources, 'dictionary.tsv'), 'reading\tsurface\tweight\nこうすい\t降水\t90\nこうすい\t香水\t30\n');

async function withClient(exe, config, fn) {
  const client = new Client(exe, config);
  try {
    return await fn(client);
  } finally {
    await client.close();
  }
}

const kana = structuredClone(romajiGraph);
kana.nodes.push(
  { id: 'katakana', kind: 'experimental.hiragana-katakana', version: 1 },
  { id: 'width', kind: 'experimental.text-kana-width', version: 1, config: { mode: 'halfwidth' } },
);
kana.edges.push(
  { from: { node: 'romaji', port: 'out' }, to: { node: 'katakana', port: 'in' } },
  { from: { node: 'katakana', port: 'out' }, to: { node: 'width', port: 'in' } },
);
const identityGraph = structuredClone(romajiGraph);
identityGraph.nodes[1].kind = 'demo.identity';
const branch = structuredClone(kana);
branch.nodes.push(
  { id: 'gate', kind: 'demo.branch', version: 1, config: { take: 'yes' } },
  { id: 'identity', kind: 'demo.identity', version: 1 },
);
branch.edges.push(
  { from: { node: 'width', port: 'out' }, to: { node: 'gate', port: 'in' } },
  { from: { node: 'gate', port: 'yes' }, to: { node: 'identity', port: 'in' } },
);
const skipped = structuredClone(branch);
skipped.nodes.find((item) => item.id === 'gate').config.take = 'no';
const graphCases = [
  { name: 'romaji', graph: romajiGraph, target: { node: 'romaji', port: 'out' }, expected: [['ka', 'か'], ['kya', 'きゃ'], ['😀', '😀'], ['', '']] },
  { name: 'kana-width', graph: kana, target: { node: 'width', port: 'out' }, expected: [['kana', 'ｶﾅ'], ['ka', 'ｶ'], ['😀', '😀'], ['', '']] },
  { name: 'branch', graph: branch, target: { node: 'identity', port: 'out' }, expected: [['kana', 'ｶﾅ'], ['kya', 'ｷｬ']] },
  { name: 'skipped-branch', graph: skipped, target: { node: 'identity', port: 'out' }, expected: [['kana', null]] },
  { name: 'dictionary', graph: dictionaryGraph, target: { node: 'result', port: 'out' }, expected: [['kousui', '降水'], ['ka', 'か'], ['😀', '😀'], ['', '']] },
];

async function until(check, label) {
  const deadline = performance.now() + 30_000;
  do {
    const value = await check();
    if (value) return value;
    await delay(2);
  } while (performance.now() < deadline);
  throw new Error(`did not settle: ${label}`);
}

async function checkAuthority(host, scenario, plan) {
  const run = (number) => ({ method: 'run', request: {
    startKey: String(number), expectedPlanVersion: plan, targets: [scenario.target],
    input: { revision: number, text: 'kousui', mode: 'compose' },
  } });
  const running = () => until(async () => (await host.call({ method: 'status' })).workerProcesses > 0, 'Worker start');
  const drained = () => until(async () => {
    const status = await host.call({ method: 'status' });
    return status.workerProcesses === 0 && status.physical.physicalJobs === 0 ? status : null;
  }, 'physical ending');
  const start = async (number) => {
    if (number > 1) await host.call({ method: 'invalidateInput', expectedPlanVersion: plan, revision: number });
    const { receipt } = await host.call(run(number));
    await running();
    return receipt;
  };
  const cancelled = await start(1);
  await host.call({ method: 'cancelRun', key: cancelled.key });
  await drained();
  const { snapshot } = await host.call({ method: 'getRun', key: cancelled.key });
  assert.equal(snapshot.result?.reason, 'cancelled');
  assert(Object.values(snapshot.physical).every((count) => count === 0));
  const fenced = await start(2);
  await host.call({ method: 'protection', enabled: true });
  assert.equal((await drained()).phase, 'protected');
  assert.equal((await host.send({ method: 'getRun', key: fenced.key })).error?.code, 'external-protected');
  assert.equal((await host.send(run(3))).error?.code, 'external-protected');
  await host.call({ method: 'protection', enabled: false });
  const restored = await host.call({ method: 'prepare', graph: scenario.graph });
  assert.equal(restored.missing.length, 0);
  await host.call({ method: 'activate', reviewId: restored.reviewId });
  const execute = restored.requests.find((request) => request.kind === 'execute');
  assert(execute);
  await host.call({ method: 'revoke', id: execute.id });
  assert.equal((await drained()).phase, 'empty');
  const after = await host.call({ method: 'prepare', graph: scenario.graph });
  assert(after.missing.some((request) => request.id === execute.id));
  // Keep the now-revoked test user's permission state for inspection.
  return { cancelled: true, fenced: true, drained: true, revoked: true };
}

async function measure(host, scenario, s1) {
  const started = performance.now();
  const review = await host.call({ method: 'prepare', graph: scenario.graph });
  const prepareMs = performance.now() - started;
  if (review.missing.length) {
    if (scenario.name === 'dictionary') assert(review.missing.some((item) => item.kind === 'resourceRead'));
    const denied = await host.send({ method: 'activate', reviewId: review.reviewId });
    assert.equal(denied.error?.code, 'permission-required');
    const pending = await host.call({ method: 'prepare', graph: scenario.graph });
    await host.call({ method: 'approve', reviewId: pending.reviewId, ids: pending.missing.map((item) => item.id), save: true });
    await host.call({ method: 'activate', reviewId: pending.reviewId });
  } else {
    await host.call({ method: 'activate', reviewId: review.reviewId });
  }
  const status = await host.call({ method: 'status' });
  const plan = status.state.activePlanVersion;
  const measurements = [];
  for (let i = 0; i <= samples; i++) {
    const revision = i + 1;
    const [text, expected] = scenario.expected[i % scenario.expected.length];
    if (i > 0) await host.call({ method: 'invalidateInput', expectedPlanVersion: plan, revision });
    const sent = performance.now();
    const { receipt } = await host.call({ method: 'run', request: {
      startKey: String(revision), expectedPlanVersion: plan, targets: [scenario.target],
      input: { revision, text, mode: 'compose' },
    } });
    let snapshot;
    let resultMs;
    do {
      ({ snapshot } = await host.call({ method: 'getRun', key: receipt.key }));
      if (snapshot.state === 'terminal') resultMs ??= performance.now() - sent;
      if (snapshot.state === 'terminal' && Object.values(snapshot.physical).every((count) => count === 0)) break;
      assert(performance.now() - sent < 60_000, 'run or physical owner did not settle');
      await delay(2);
    } while (true);
    const value = snapshot.result?.ports?.find((item) => item.endpoint.node === scenario.target.node
      && item.endpoint.port === scenario.target.port)?.value;
    const outcome = snapshot.result?.reason ?? 'no-result';
    const correct = snapshot.current === true && (expected === null
      ? value?.status === 'no-output' : value?.status === 'data' && value.packet.root.text === expected);
    measurements.push({ outcome, correct,
      resultMs, physicalEndMs: performance.now() - sent });
  }
  const warm = measurements.slice(1).filter((item) => item.correct).map((item) => item.resultMs).sort((a, b) => a - b);
  const pct = (p) => warm[Math.ceil(warm.length * p) - 1] ?? null;
  const warmStarted = performance.now();
  const warmReview = await host.call({ method: 'prepare', graph: scenario.graph });
  const warmPrepareMs = performance.now() - warmStarted;
  assert.equal(warmReview.missing.length, 0);
  let authority = null;
  if (!s1 && scenario.name === 'dictionary') {
    const activated = await host.call({ method: 'activate', reviewId: warmReview.reviewId });
    authority = await checkAuthority(host, scenario, activated.state.activePlanVersion);
  }
  if (s1 && scenario.name === 'dictionary') {
    assert(status.s1.refused.some((entry) => entry.nodeId === 'dictionary' && entry.reason === 'resource-capability'));
  }
  return { name: scenario.name, prepareMs, warmPrepareMs, authority, requests: review.requests, first: measurements[0], measurements,
    warm: { correct: warm.length, attempted: samples, p50: pct(0.50), p95: pct(0.95), p99: pct(0.99) },
    s1: status.s1 ?? null };
}

async function independentUpdates(managerConfig, hostConfig) {
  const prepare = (host, graph) => host.call({ method: 'prepare', graph });
  const subjects = (review) => review.requests.map((item) => item.id).sort();
  const identity = await withClient(hostExe, hostConfig, async (host) => {
    const review = await prepare(host, identityGraph);
    assert(review.missing.length > 0);
    await host.call({ method: 'approve', reviewId: review.reviewId, ids: subjects(review), save: true });
    return subjects(review);
  });
  const before = await withClient(hostExe, hostConfig, async (host) => {
    const review = await prepare(host, romajiGraph);
    if (review.missing.length) {
      await host.call({ method: 'approve', reviewId: review.reviewId,
        ids: review.missing.map((item) => item.id), save: true });
    }
    return subjects(review);
  });
  await withClient(hostExe, hostConfig, async (host) => {
    const review = await prepare(host, romajiGraph);
    assert.deepEqual(subjects(review), before);
    assert.equal(review.missing.length, 0);
  });
  const [update] = packages('updated-demo.identity');
  const [addition] = packages('added-demo.uppercase');
  await withClient(managerExe, managerConfig, async (manager) => {
    const snapshot = async () => (await manager.call({ method: 'list' })).catalog;
    const initial = await snapshot();
    const review = () => manager.call({ method: 'review' }, importBatch([update.frame, addition.frame]));
    const first = await review();
    assert.equal(first.executionPermissionGranted, false);
    assert.deepEqual(first.review.changes.map((change) => change.change).sort(), ['new', 'sameVersionRebuild']);
    const reject = await manager.send({ method: 'commit', reviewId: first.reviewId, allowDowngrade: false,
      allowSameVersionRebuild: false });
    assert.equal(reject.ok, false);
    assert.deepEqual(await snapshot(), initial);
    const again = await review();
    const committed = await manager.call({ method: 'commit', reviewId: again.reviewId, allowDowngrade: false,
      allowSameVersionRebuild: true });
    assert.equal(committed.executionPermissionGranted, false);
    for (const prior of initial.entries.filter((entry) => entry.manifest.node.kind !== update.entry.kind)) {
      assert.deepEqual(committed.catalog.entries.find((entry) => entry.manifest.packageId === prior.manifest.packageId), prior);
    }
  });
  return withClient(hostExe, hostConfig, async (host) => {
    const unchanged = await prepare(host, romajiGraph);
    assert.deepEqual(subjects(unchanged), before);
    assert.equal(unchanged.missing.length, 0);
    const changed = await prepare(host, identityGraph);
    assert(changed.missing.length > 0);
    assert(changed.missing.every((item) => !identity.includes(item.id)));
    assert.equal((await host.send({ method: 'activate', reviewId: changed.reviewId })).error?.code, 'permission-required');
    return { unchangedPermissionIds: before, priorPermissionIds: identity, changedPermissionIds: subjects(changed) };
  });
}

async function compare(name, s1) {
  const folder = join(root, `${name}-${s1 ? 's1' : 's0'}`);
  mkdirSync(folder);
  const config = {
    dataRoot: join(folder, 'catalog'), workspace: join(folder, 'workers'), worker, runtimeDll,
    policy: { processMemoryBytes: 536870912, wasmMemoryBytes: 134217728, fuelPerCall: 50000000,
      walltimeMs: 30000, terminationGraceMs: 5 },
  };
  const managerConfig = join(folder, 'manager.json');
  writeFileSync(managerConfig, JSON.stringify(config));
  const installMs = await withClient(managerExe, managerConfig, async (manager) => {
    const frames = variants[name].map((item) => item.frame);
    const corrupted = Buffer.from(frames[0]);
    corrupted[corrupted.length - 1] ^= 1;
    assert.equal((await manager.send({ method: 'review' }, importBatch([corrupted]))).ok, false);
    assert.equal((await manager.call({ method: 'list' })).catalog.entries.length, 0);
    const started = performance.now();
    const review = await manager.call({ method: 'review' }, importBatch(frames));
    assert.equal(review.executionPermissionGranted, false);
    await manager.call({ method: 'commit', reviewId: review.reviewId, allowDowngrade: false,
      allowSameVersionRebuild: false });
    return performance.now() - started;
  });
  const hostConfig = join(folder, 'host.json');
  writeFileSync(hostConfig, JSON.stringify({
    packageManager: { ...config, dictionaryBindings: { dictionary: { root: resources,
      referencePointer: '/path', maxFileBytes: 1048576, maxTotalBytes: 1048576, maxFiles: 4, budgetMs: 1000 } } },
    permissionRoot: join(folder, 'permissions'), resourcePolicy, requestBytes: 1048576, responseBytes: 16777216,
    ...(s1 ? { s1Retention: { maxWorkers: 20 } } : {}),
  }));
  const scenarios = [];
  for (const scenario of graphCases) {
    const result = await withClient(hostExe, hostConfig, (host) => measure(host, scenario, s1));
    scenarios.push(result);
    console.log(`${name} ${s1 ? 'S1' : 'S0'} ${scenario.name}: ${result.warm.correct}/${result.warm.attempted}`);
  }
  const updates = name === 'independent' && !s1 ? await independentUpdates(managerConfig, hostConfig) : null;
  return { name, s1, installMs, scenarios, updates };
}

const records = [];
for (const s1 of [false, true].filter((value) => modeArg === 'both' || modeArg === (value ? 's1' : 's0'))) {
  const order = s1 ? ['independent', 'pack', 'shared'] : ['shared', 'pack', 'independent'];
  for (const name of order.filter((variant) => !variantArg || variantArg === variant)) {
    records.push(await compare(name, s1));
  }
}
writeFileSync(output, JSON.stringify({
  formatVersion: 1, mainSha: bundleIndex.sourceCommit, trialSha: index.sourceCommit, trialIndexSha256: pin,
  machine: { windows: release(), cpu: cpus()[0]?.model, logicalCpuCount: cpus().length, bytes: totalmem() },
  cache: 'off',
  distribution: Object.fromEntries(Object.entries(variants).map(([name, entries]) => {
    const labels = new Set(entries.map((item) => item.label));
    const modules = index.modules.filter((item) => labels.has(item.label));
    const unique = new Map(modules.map((item) => [item.moduleSha256, item.moduleBytes]));
    return [name, { packageBytes: entries.reduce((sum, item) => sum + item.frame.length, 0),
      distinctModuleBytes: [...unique.values()].reduce((sum, bytes) => sum + bytes, 0),
      distinctModules: unique.size, buildMs: modules.reduce((sum, item) => sum + item.buildMs, 0) }];
  })),
  records,
}, null, 2) + '\n', { flag: 'wx' });
assert(records.every((record) => record.scenarios.every((scenario) =>
  scenario.measurements.every((item) => item.correct && item.outcome === 'completed'))),
'incomplete or wrong outputs in the recorded comparison');
