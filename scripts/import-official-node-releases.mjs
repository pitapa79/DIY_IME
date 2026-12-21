// Import a verified per-Node release artifact (DIY_IME_node #136) as the
// standard bundle (#291). Usage:
//   node scripts/import-official-node-releases.mjs ARTIFACT_DIRECTORY GITHUB_RUN_ID
// ARTIFACT_DIRECTORY is the downloaded `node-releases-<commit>` artifact of a
// DIY_IME_node main CI run: node-releases/ and node-releases.build-receipt.json.
// The bundled kinds are those of the frozen shared-Wasm index (legacy/) plus
// the six added in #292, the separate exact-result merger (#408) and the
// learning reorder (#416) and the sentence conversion (#424), whose modules that
// build and search the index are imported next to the packages.
import { createHash } from 'node:crypto';
import { copyFileSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const official = join(root, 'distribution/official');
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');
const hash = value => typeof value === 'string' && /^[0-9a-f]{64}$/.test(value);

// Optional until #292; the two regular-expression Nodes stay optional.
const added = ['flow-branch', 'flow-input-select', 'text-compare', 'text-kana-width', 'text-mapping', 'text-unicode-normalize'].map(name => `experimental.${name}`);

const COMPANIONS = ['lattice-dictionary-consumer.wasm', 'lattice-dictionary-producer.wasm'];

export function verifyRelease(directory) {
  const indexBytes = readFileSync(join(directory, 'node-releases/node-release-index.json'));
  const receiptBytes = readFileSync(join(directory, 'node-releases.build-receipt.json'));
  const index = JSON.parse(indexBytes), receipt = JSON.parse(receiptBytes);
  assert.equal(index.formatVersion, 2);
  assert.equal(index.source.repository, 'pitapa79/DIY_IME_node');
  assert.match(index.source.commit, /^[0-9a-f]{40}$/);
  assert.equal(receipt.sourceCommit, index.source.commit);
  assert.equal(receipt.indexSha256, sha256(indexBytes));
  assert.equal(receipt.isolatedProof, true);
  assert.equal(receipt.packages, index.packages.length);
  let total = 0, prior = '';
  for (const entry of index.packages) {
    assert(entry.file > prior && entry.file === `${entry.kind}.diynode`);
    prior = entry.file;
    assert.equal(entry.packageId, `official.${entry.kind}`);
    assert(hash(entry.sha256) && hash(entry.module.sha256));
    const frame = readFileSync(join(directory, 'node-releases', entry.file));
    assert.equal(frame.length, entry.bytes);
    assert.equal(sha256(frame), entry.sha256);
    assert.equal(frame.subarray(0, 8).toString('latin1'), 'DIY2NODE');
    assert.equal(frame.readUInt32LE(8), 1);
    const manifestLength = frame.readUInt32LE(12), moduleLength = Number(frame.readBigUInt64LE(16));
    assert.equal(24 + manifestLength + moduleLength, frame.length);
    const manifest = JSON.parse(frame.subarray(24, 24 + manifestLength));
    const module = frame.subarray(24 + manifestLength);
    assert.equal(module.length, entry.module.bytes);
    assert.equal(sha256(module), entry.module.sha256);
    assert.equal(manifest.moduleSha256, entry.module.sha256);
    assert.equal(manifest.packageId, entry.packageId);
    assert.equal(manifest.version, entry.version);
    assert.equal(manifest.node.kind, entry.kind);
    assert.equal(manifest.node.version, entry.nodeVersion);
    if (entry.kind === 'experimental.dictionary-exact-merge') {
      assert.deepEqual(manifest.capabilities, []);
      assert.equal(manifest.guestApiVersion, 1);
      assert.deepEqual(manifest.node, JSON.parse(readFileSync(join(root, 'tests/contracts/dictionary_merge_definition.json'))));
    }
    if (entry.kind === 'experimental.learning-rerank') {
      assert.deepEqual(manifest.capabilities, []);
      assert.equal(manifest.guestApiVersion, 1);
      assert.deepEqual(manifest.node, JSON.parse(readFileSync(join(root, 'tests/contracts/learning_rerank_definition.json'))));
    }
    if (entry.kind === 'text.dictionary-lattice') {
      assert.deepEqual(manifest.capabilities, [{ id: 'dictionary.read', binding: 'lattice' }]);
      assert.equal(manifest.guestApiVersion, 1);
      assert.deepEqual(manifest.node, JSON.parse(readFileSync(join(root, 'tests/contracts/dictionary_lattice_definition.json'))));
    }
    total += frame.length;
  }
  assert.equal(total, index.packageBytes);
  assert.deepEqual(receipt.companions?.map(c => [c.kind, c.file]), COMPANIONS.map(file => ['text.dictionary-lattice', file]));
  const companions = receipt.companions.map(({ file, bytes, sha256: hash }) => {
    const module = readFileSync(join(directory, 'node-releases.companions', file));
    assert.equal(module.length, bytes);
    assert.equal(sha256(module), hash);
    return { file, module };
  });
  return { index, indexBytes, receiptBytes, companions };
}

function main([directory, runId]) {
  if (!directory || !/^\d+$/.test(runId ?? '')) throw Error('usage: ARTIFACT_DIRECTORY GITHUB_RUN_ID');
  const { index, indexBytes, receiptBytes, companions } = verifyRelease(directory);
  assert.equal(JSON.parse(receiptBytes).githubRunId, runId);
  const legacy = JSON.parse(readFileSync(join(official, 'legacy/official-index.json')));
  const select = [...legacy.packages, ...added.map(kind => ({ kind, nodeVersion: 1, classification: 'primitive', status: 'adopted' })),
    { kind: 'experimental.dictionary-exact-merge', nodeVersion: 1, classification: 'service', status: 'adopted' },
    { kind: 'experimental.learning-rerank', nodeVersion: 1, classification: 'service', status: 'adopted' },
    { kind: 'text.dictionary-lattice', nodeVersion: 1, classification: 'service', status: 'adopted' }]
    .sort((a, b) => a.kind < b.kind ? -1 : 1);
  const bundled = select.map(old => {
    const entry = index.packages.find(p => p.kind === old.kind);
    assert(entry, `missing bundled kind ${old.kind}`);
    assert.equal(entry.nodeVersion, old.nodeVersion);
    assert.equal(entry.classification, old.classification);
    assert.equal(entry.status, old.status);
    return { packageId: entry.packageId, kind: entry.kind, version: entry.version, sha256: entry.sha256 };
  });
  rmSync(join(official, 'packages'), { recursive: true, force: true });
  mkdirSync(join(official, 'packages'));
  for (const entry of bundled) copyFileSync(join(directory, 'node-releases', `${entry.kind}.diynode`), join(official, 'packages', `${entry.kind}.diynode`));
  for (const { file, module } of companions) writeFileSync(join(official, file), module);
  writeFileSync(join(official, 'node-release-index.json'), indexBytes);
  writeFileSync(join(official, 'node-releases.build-receipt.json'), receiptBytes);
  const list = Buffer.from(JSON.stringify({ formatVersion: 1, packages: bundled }, null, 1) + '\n');
  writeFileSync(join(official, 'bundled.json'), list);
  const pin = {
    formatVersion: 2,
    sourceRepository: index.source.repository,
    sourceCommit: index.source.commit,
    githubRunId: runId,
    indexSha256: sha256(indexBytes),
    receiptSha256: sha256(receiptBytes),
    bundledSha256: sha256(list),
  };
  writeFileSync(join(official, 'pin.json'), JSON.stringify(pin, null, 2) + '\n');
  assert.deepEqual(readdirSync(join(official, 'packages')).length, bundled.length);
  console.log(`Imported ${bundled.length} bundled packages from ${index.source.commit} (run ${runId})`);
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main(process.argv.slice(2));
