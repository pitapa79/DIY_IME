import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

// The approved optional Nodes (#292, #311) are per-Node packages (#288) from the
// same DIY_IME_node release as the bundled 54. Each package carries only its own
// Wasm, so adding one never changes another package or its approval.
// Only the local LLM conversion requests authority: local inference on `zenz` (#310).
const CAPABILITIES = { 'text.zenzai-convert': [{ id: 'inference.use', binding: 'zenz' }] };
const pin = JSON.parse(await readFile(new URL('../distribution/optional/pin.json', import.meta.url)));
const officialPin = JSON.parse(await readFile(new URL('../distribution/official/pin.json', import.meta.url)));
const bundled = JSON.parse(await readFile(new URL('../distribution/official/bundled.json', import.meta.url)));
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');

async function readPinned(path, expectedHash) {
  const bytes = await readFile(path);
  assert.equal(sha256(bytes), expectedHash, 'pinned SHA-256 for ' + path);
  return bytes;
}

/** `folder` holds the two artifacts named by the pin, as `gh run download` writes them. */
export async function verifyOptionalNodePackages(folder) {
  assert.equal(pin.formatVersion, 2);
  assert.equal(pin.packages.length, 3);
  // Same release as the bundled packages: one source, one index, one receipt.
  for (const key of ['sourceRepository', 'sourceCommit', 'githubRunId', 'indexSha256', 'receiptSha256']) {
    assert.equal(pin[key], officialPin[key], key);
  }
  assert.equal(pin.packagesArtifact, 'node-releases-' + pin.sourceCommit);
  assert.equal(pin.noticesArtifact, 'optional-nodes-' + pin.sourceCommit);
  const bundledKinds = new Set(bundled.packages.map(({ kind }) => kind));
  assert(pin.packages.every(({ kind }) => !bundledKinds.has(kind)), 'optional Nodes are not bundled');

  const releases = join(folder, pin.packagesArtifact);
  const index = JSON.parse(await readPinned(join(releases, 'node-releases', 'node-release-index.json'), pin.indexSha256));
  const receipt = JSON.parse(await readPinned(join(releases, 'node-releases.build-receipt.json'), pin.receiptSha256));
  assert.equal(index.formatVersion, 2);
  assert.equal(index.source.repository, pin.sourceRepository);
  assert.equal(index.source.commit, pin.sourceCommit);
  assert.equal(receipt.sourceRepository, pin.sourceRepository);
  assert.equal(receipt.sourceCommit, pin.sourceCommit);
  assert.equal(receipt.indexSha256, pin.indexSha256);
  assert.equal(receipt.githubRunId, pin.githubRunId);
  assert.equal(receipt.isolatedProof, true);
  assert.equal(receipt.packages, index.packages.length);
  assert.deepEqual(
    index.packages.filter(({ kind, status }) => status === 'adopted' && !bundledKinds.has(kind)).map(({ kind }) => kind),
    pin.packages.map(({ kind }) => kind),
  );

  const notices = JSON.parse(await readPinned(join(folder, pin.noticesArtifact, 'notices', 'provenance.json'), pin.noticesSha256));
  for (const { crate, version, files } of notices.dependencies) {
    assert.match(crate, /^[a-z][a-z0-9_-]*$/);
    assert.match(version, /^[0-9][a-zA-Z0-9.+-]*$/);
    for (const { file, sha256: hash } of files) {
      assert.match(file, /^[A-Za-z0-9][A-Za-z0-9._-]*$/);
      await readPinned(join(folder, pin.noticesArtifact, 'notices', crate + '-' + version, file), hash);
    }
  }

  const packages = [];
  const modules = new Set();
  for (const expected of pin.packages) {
    const entry = index.packages.find(({ kind }) => kind === expected.kind);
    assert.equal(entry.file, entry.kind + '.diynode');
    assert.equal(entry.packageId, expected.packageId);
    assert.equal(entry.packageId, 'official.' + entry.kind);
    assert.equal(entry.version, expected.version);
    assert.equal(entry.sha256, expected.sha256);
    assert.equal(entry.module.sha256, expected.moduleSha256);
    assert.equal(entry.module.guestApiVersion, 1);
    assert.equal(entry.nodeVersion, 1);
    const bytes = await readPinned(join(releases, 'node-releases', entry.file), expected.sha256);
    assert.equal(bytes.length, entry.bytes);
    assert.equal(bytes.toString('ascii', 0, 8), 'DIY2NODE');
    assert.equal(bytes.readUInt32LE(8), 1);
    const manifestEnd = 24 + bytes.readUInt32LE(12);
    const module = bytes.subarray(manifestEnd);
    assert.equal(bytes.readBigUInt64LE(16), BigInt(module.length));
    assert.equal(module.length, entry.module.bytes);
    assert.equal(sha256(module), expected.moduleSha256, 'embedded Wasm for ' + entry.kind);
    assert(!modules.has(expected.moduleSha256), 'each optional Node has its own Wasm');
    modules.add(expected.moduleSha256);
    const manifest = JSON.parse(bytes.subarray(24, manifestEnd));
    assert.equal(manifest.packageId, entry.packageId);
    assert.equal(manifest.version, expected.version);
    assert.equal(manifest.runtime, 'wasm32');
    assert.equal(manifest.guestApiVersion, 1);
    assert.equal(manifest.moduleSha256, expected.moduleSha256);
    assert.equal(manifest.node.kind, entry.kind);
    assert.equal(manifest.node.version, entry.nodeVersion);
    assert.deepEqual(manifest.capabilities, CAPABILITIES[entry.kind] ?? [], 'requested authority of ' + entry.kind);
    packages.push({ entry, manifest, bytes });
  }
  return packages;
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  const [, , folder, ...extra] = process.argv;
  if (!folder || extra.length) throw new Error('usage: node scripts/verify-optional-node-packages.mjs DOWNLOAD_FOLDER');
  const packages = await verifyOptionalNodePackages(folder);
  console.log(JSON.stringify({ sourceCommit: pin.sourceCommit, packages: packages.map(({ entry }) => entry.kind) }));
}
