import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { once } from 'node:events';
import { join } from 'node:path';
import { verifyOptionalNodePackages } from './verify-optional-node-packages.mjs';

// 版2のIME構成: 出口はグラフ内のIME出力ノードへのつなぎで表す（設計思想 9）。
const withImeOutput = (graph, text, candidates = null) => ({
  ...graph,
  nodes: [...graph.nodes, { id: 'ime-output', kind: 'ime.output', version: 1 }],
  edges: [
    ...graph.edges,
    { from: text, to: { node: 'ime-output', port: 'text' } },
    ...(candidates ? [{ from: candidates, to: { node: 'ime-output', port: 'candidates' } }] : []),
  ],
});

function reviewBody(files) {
  const count = Buffer.alloc(4);
  count.writeUInt32LE(files.length);
  const parts = [count];
  for (const file of files) {
    const size = Buffer.alloc(8);
    size.writeBigUInt64LE(BigInt(file.length));
    parts.push(size, file);
  }
  return Buffer.concat(parts);
}

function previousVersion({ manifest, bytes }) {
  const info = Buffer.from(JSON.stringify({ ...manifest, version: '0.0.0' }));
  const header = Buffer.from(bytes.subarray(0, 24));
  header.writeUInt32LE(info.length, 12);
  return Buffer.concat([header, info, bytes.subarray(24 + bytes.readUInt32LE(12))]);
}

const graph = {
  version: 1,
  nodes: [
    { id: 'input', kind: 'input.text', version: 1 },
    { id: 'hiragana', kind: 'text.romaji-to-hiragana', version: 1 },
    { id: 'replace', kind: 'experimental.text-regex-replace', version: 1, config: { pattern: 'かな', replacement: 'カナ', mode: 'all' } },
    { id: 'width', kind: 'experimental.text-kana-width', version: 1, config: { mode: 'halfwidth' } },
  ],
  edges: [
    { from: { node: 'input', port: 'out' }, to: { node: 'hiragana', port: 'in' } },
    { from: { node: 'hiragana', port: 'out' }, to: { node: 'replace', port: 'in' } },
    { from: { node: 'replace', port: 'out' }, to: { node: 'width', port: 'in' } },
  ],
};
const text = { node: 'width', port: 'out' };
// The optional Node of the graph; the last one (kana width) is bundled since #292.
const optionalNode = graph => graph.nodes.find(({ id }) => id === 'replace');

function readIndependentTrial(artifact, indexSha256) {
  const hash = bytes => createHash('sha256').update(bytes).digest('hex');
  const indexBytes = readFileSync(join(artifact, 'trial-index.json'));
  assert.match(indexSha256, /^[a-f0-9]{64}$/);
  assert.equal(hash(indexBytes), indexSha256);
  const index = JSON.parse(indexBytes);
  assert.equal(index.trialOnly, true);
  assert.equal(index.sourceRepository, 'pitapa79/DIY_IME_node');
  assert.match(index.sourceCommit, /^[a-f0-9]{40}$/);
  // This trial kind can enter the ordinary Editor flow without replacing
  // any of the 57 official packages installed by application bootstrap.
  const kinds = ['experimental.text-regex-replace'];
  return kinds.map(kind => {
    const label = `node-${kind}`;
    const record = index.modules.find(item => item.label === label);
    assert.equal(record?.packages.length, 1, kind);
    const [entry] = record.packages;
    assert.equal(entry.kind, kind);
    assert.equal(entry.file, kind + '.diynode');
    const bytes = readFileSync(join(artifact, label, entry.file));
    assert.equal(bytes.length, entry.bytes);
    assert.equal(hash(bytes), entry.sha256);
    assert.equal(bytes.subarray(0, 8).toString(), 'DIY2NODE');
    assert.equal(bytes.readUInt32LE(8), 1);
    const end = 24 + bytes.readUInt32LE(12);
    const rawManifest = bytes.subarray(24, end);
    assert.equal(hash(rawManifest), entry.manifestSha256);
    assert.equal(hash(bytes.subarray(end)), record.moduleSha256);
    assert.equal(bytes.readBigUInt64LE(16), BigInt(bytes.length - end));
    const manifest = JSON.parse(rawManifest);
    assert.equal(manifest.node.kind, kind);
    assert.equal(manifest.packageId, entry.packageId);
    assert.equal(manifest.moduleSha256, record.moduleSha256);
    return { bytes, entry, manifest };
  });
}

export async function checkOptionalNodeIntegration({ artifact, trialIndexSha256, folder, data, url, key, connection, manifest, call, request, until }) {
  const packages = trialIndexSha256
    ? readIndependentTrial(artifact, trialIndexSha256)
    : await verifyOptionalNodePackages(artifact);
  // Optional packages are separate per-Node files (#288), never part of the application bundle.
  const optionalFiles = new Set(packages.map(item => item.entry.file));
  assert(!manifest.files.some(file => optionalFiles.has(file.path.split('/').at(-1))), 'optional packages must remain separate from the application bundle');
  const session = connectionId => {
    const path = 'api/external/connections/' + connectionId;
    const endpoint = path + '/request';
    return {
      host: operation => call(endpoint, operation),
      close: () => call(path, undefined, 'DELETE'),
      refuse: async (operation, code) => {
        const { response, value } = await request(endpoint, operation);
        assert(!response.ok && value.ok === false, JSON.stringify(value));
        assert.equal(value.error.code, code);
      },
    };
  };
  const editor = async () => session((await call('api/external/connections', {})).connectionId);
  const catalog = async () => (await call('api/node-packages', undefined, 'GET')).catalog;
  const before = await catalog();
  assert.equal(before.entries.length, 57);
  const initial = session(connection);
  await initial.refuse({ method: 'prepare', graph }, 'external-package-missing');
  assert.deepEqual(await initial.close(), { closed: true });

  const reviewFiles = async files => {
    const response = await fetch(url + 'api/node-packages/review', {
      method: 'POST',
      headers: { 'Content-Type': 'application/octet-stream', Origin: url.slice(0, -1), 'X-DIY-IME-Key': key },
      body: reviewBody(files),
    });
    return { response, value: await response.json() };
  };
  const optional = packages.find(item => item.entry.kind === optionalNode(graph).kind);
  const corrupt = Buffer.from(optional.bytes);
  corrupt[corrupt.length - 1] ^= 1;
  const damaged = await reviewFiles([corrupt]);
  assert(!damaged.response.ok && damaged.value.ok === false);
  assert.equal(damaged.value.error.code, 'package-digest');
  assert.deepEqual(await catalog(), before);

  const reviewed = await reviewFiles(packages.map(({ bytes }) => bytes));
  assert(reviewed.response.ok && reviewed.value.ok, JSON.stringify(reviewed.value));
  assert.equal(reviewed.value.data.executionPermissionGranted, false);
  const changes = reviewed.value.data.review.changes;
  assert.deepEqual(changes.map(change => change.packageId).sort(), packages.map(item => item.entry.packageId).sort());
  assert(changes.every(change => change.change === 'new'));
  const installed = await call('api/node-packages/commit', {
    reviewId: reviewed.value.data.reviewId, allowDowngrade: false, allowSameVersionRebuild: false,
  });
  assert.equal(installed.executionPermissionGranted, false);
  assert.equal(installed.catalog.entries.length, before.entries.length + packages.length);
  for (const old of before.entries) {
    assert.deepEqual(installed.catalog.entries.find(item => item.manifest.packageId === old.manifest.packageId), old);
  }
  for (const { entry, manifest } of packages) {
    const added = installed.catalog.entries.find(item => item.manifest.packageId === entry.packageId);
    assert.deepEqual(added.manifest, manifest);
    assert.equal(added.packageSha256, entry.sha256);
  }

  const older = await reviewFiles([previousVersion(optional)]);
  assert(older.response.ok && older.value.ok, JSON.stringify(older.value));
  assert.equal(older.value.data.review.changes[0].change, 'downgrade');
  const rejectedDowngrade = await request('api/node-packages/commit', {
    reviewId: older.value.data.reviewId, allowDowngrade: false, allowSameVersionRebuild: false,
  });
  assert(!rejectedDowngrade.response.ok && rejectedDowngrade.value.ok === false);
  assert.deepEqual(await catalog(), installed.catalog);

  const { host, refuse } = await editor();
  const definitions = (await host({ method: 'definitions' })).definitions;
  // 4 original system nodes + 3 added by the IME output/candidate display work (main: 71 = 57 + 14, see check-official-bootstrap).
  assert.equal(definitions.length, before.entries.length + 15 + packages.length);
  for (const { manifest } of packages) {
    assert.deepEqual(definitions.find(definition => definition.kind === manifest.node.kind), manifest.node);
  }
  const wrongVersion = structuredClone(graph);
  optionalNode(wrongVersion).version = 2;
  await refuse({ method: 'prepare', graph: wrongVersion }, 'external-package-version');
  const reviewedGraph = await host({ method: 'prepare', graph });
  const consent = reviewedGraph.missing.find(item => item.kind === 'execute' && item.nodes.includes('replace'));
  const flow = reviewedGraph.missing.find(item => item.kind === 'inputFlow' && item.nodes.includes('replace'));
  assert(consent, 'installation must leave optional execution approval missing');
  assert(flow, 'installation must leave optional input-flow approval missing');
  await refuse({ method: 'activate', reviewId: reviewedGraph.reviewId }, 'permission-required');
  const again = await host({ method: 'prepare', graph });
  await host({ method: 'approve', reviewId: again.reviewId, ids: again.missing.map(item => item.id), save: true });
  const active = await host({ method: 'activate', reviewId: again.reviewId });
  const { receipt } = await host({ method: 'run', request: {
    startKey: '1', expectedPlanVersion: active.state.activePlanVersion, targets: [text],
    input: { revision: 1, text: 'kana', mode: 'compose' },
  } });
  const done = await until(async () => {
    const { snapshot } = await host({ method: 'getRun', key: receipt.key });
    return snapshot.state === 'terminal' && Object.values(snapshot.physical).every(value => value === 0) ? snapshot : null;
  });
  assert.deepEqual(done.result.ports.find(port => port.endpoint.node === text.node)?.value, {
    status: 'data', packet: { version: 1, root: { type: 'text', text: 'ｶﾅ' } },
  });
  await host({ method: 'invalidateInput', expectedPlanVersion: active.state.activePlanVersion, revision: 2 });
  const { receipt: running } = await host({ method: 'run', request: {
    startKey: '2', expectedPlanVersion: active.state.activePlanVersion, targets: [text],
    input: { revision: 2, text: 'kana', mode: 'compose' },
  } });
  await host({ method: 'cancelRun', key: running.key });
  await until(async () => {
    const { snapshot } = await host({ method: 'getRun', key: running.key });
    if (snapshot.state !== 'terminal' || !Object.values(snapshot.physical).every(value => value === 0)) return false;
    assert.equal(snapshot.result?.reason, 'cancelled');
    return true;
  });
  await host({ method: 'protection', enabled: true });
  await refuse({ method: 'run', request: {
    startKey: '3', expectedPlanVersion: active.state.activePlanVersion, targets: [text],
    input: { revision: 3, text: 'synthetic-protected', mode: 'compose' },
  } }, 'external-protected');
  await host({ method: 'protection', enabled: false });
  const changed = structuredClone(graph);
  optionalNode(changed).config.mode = 'first';
  const differentConfig = await host({ method: 'prepare', graph: changed });
  assert(differentConfig.missing.some(item => item.kind === 'inputFlow' && item.nodes.includes('replace') && item.id !== flow.id));
  assert(!differentConfig.missing.some(item => item.id === consent.id), 'the same implementation still has execution consent');
  await refuse({ method: 'activate', reviewId: differentConfig.reviewId }, 'permission-required');

  const profile = {
    version: 2, graph: withImeOutput(graph, text),
    keys: { preedit: [
      { key: 'up', command: 'convert' },
      { key: 'down', command: 'commit' },
      { key: 'backspace', command: 'deleteLastGrapheme' },
    ], candidates: [] },
  };
  const save = async () => {
    const response = await request('api/ime/profile', profile, 'PUT');
    assert.equal(response.response.status, 200);
    assert.deepEqual(response.value, { profile });
  };
  const checkTsf = async (probe, test, source) => {
    if (!probe) return;
    const child = spawn(probe, ['--ignored', '--exact', test], {
      stdio: 'inherit', windowsHide: true,
      env: { ...process.env,
        DIY_IME_TEST_STAGE_C_HOST: join(folder, 'bin', 'diy-ime2-external-host.exe'),
        DIY_IME_TEST_STAGE_C_ROOT: data, DIY_IME_TEST_STAGE_C_SOURCE: source },
    });
    assert.equal((await once(child, 'close'))[0], 0, 'TSF optional profile ' + source);
  };
  const bridge = process.env.DIY_IME_TSF_SAVED_PROFILE_PROBE;
  const interactive = process.env.DIY_IME_TSF_SAVED_PROFILE_INTERACTIVE_PROBE;
  const bridgeTest = 'host::tests::editor_profile_is_applied_by_the_tsf_bridge';
  await save();
  await checkTsf(bridge, bridgeTest, 'optional');
  await checkTsf(interactive, 'interactive_app_uses_saved_editor_profile', 'optional');
  const reopened = await editor();
  const savedApproval = await reopened.host({ method: 'prepare', graph });
  assert.deepEqual(savedApproval.missing, []);
  await reopened.host({ method: 'revoke', id: consent.id });
  const revoked = await reopened.host({ method: 'prepare', graph });
  assert(revoked.missing.some(item => item.id === consent.id));
  await save();
  await checkTsf(bridge, bridgeTest, 'optional-revoked');
  const restored = await fetch(url + 'api/ime/profile', {
    method: 'DELETE',
    headers: { 'Content-Type': 'application/json', Origin: url.slice(0, -1), 'X-DIY-IME-Key': key },
    body: '{}',
  });
  assert.equal(restored.status, 200);
  assert.deepEqual(await restored.json(), { profile: null });
  await checkTsf(bridge, bridgeTest, 'default');
  console.log(JSON.stringify({
    kind: trialIndexSha256 ? 'independent-trial-editor-integration' : 'approved-optional-node-integration',
    imported: packages.length, bundled: before.entries.length,
    corruptRefused: true, downgradeRefused: true, configNeedsNewInputFlowConsent: true,
    cancelledAndDrained: true, protectedInputRefused: true,
    tsfBridge: Boolean(bridge), interactiveTsf: Boolean(interactive), revokedRefused: true,
  }));
}
