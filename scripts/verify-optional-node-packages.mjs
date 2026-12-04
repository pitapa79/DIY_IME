import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const pin = JSON.parse(await readFile(new URL('../distribution/optional/pin.json', import.meta.url)));
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');

async function readPinned(path, expectedHash) {
  const bytes = await readFile(path);
  assert.equal(sha256(bytes), expectedHash, 'pinned SHA-256 for ' + path);
  return bytes;
}

export async function verifyOptionalNodePackages(folder) {
  const index = JSON.parse(await readPinned(join(folder, 'optional-index.json'), pin.indexSha256));
  assert.equal(index.formatVersion, 1);
  assert.equal(index.source.repository, pin.sourceRepository);
  assert.equal(index.source.commit, pin.sourceCommit);
  assert.equal(index.module.sha256, pin.moduleSha256);
  assert.equal(index.module.guestApiVersion, 1);
  assert.deepEqual(index.packages.map(({ kind }) => kind), pin.nodeKinds);

  const receipt = JSON.parse(await readPinned(join(folder, 'build-receipt.json'), pin.receiptSha256));
  assert.equal(receipt.sourceRepository, pin.sourceRepository);
  assert.equal(receipt.sourceCommit, pin.sourceCommit);
  assert.equal(receipt.indexSha256, pin.indexSha256);
  assert.equal(receipt.moduleSha256, pin.moduleSha256);
  assert.equal(receipt.noticesSha256, pin.noticesSha256);
  assert.equal(receipt.isolatedProof, true);
  assert.equal(receipt.actualDefinitionProof, pin.nodeKinds.length);
  assert.deepEqual(receipt.features, ['adopted-optional']);
  await readPinned(join(folder, 'adoption-candidates-report.json'), receipt.boundaryReportSha256);

  const module = await readPinned(join(folder, 'optional.wasm'), pin.moduleSha256);
  assert.equal(module.length, index.module.bytes);
  assert.equal(module.length, receipt.moduleBytes);
  const notices = JSON.parse(await readPinned(join(folder, 'notices', 'provenance.json'), pin.noticesSha256));
  for (const { crate, version, files } of notices.dependencies) {
    assert.match(crate, /^[a-z][a-z0-9_-]*$/);
    assert.match(version, /^[0-9][a-zA-Z0-9.+-]*$/);
    for (const { file, sha256: hash } of files) {
      assert.match(file, /^[A-Za-z0-9][A-Za-z0-9._-]*$/);
      await readPinned(join(folder, 'notices', crate + '-' + version, file), hash);
    }
  }
  const packages = [];
  for (const entry of index.packages) {
    assert.equal(entry.file, entry.kind + '.diynode');
    assert.equal(entry.packageId, 'official.' + entry.kind);
    assert.equal(entry.nodeVersion, 1);
    const bytes = await readPinned(join(folder, entry.file), entry.sha256);
    assert.equal(bytes.length, entry.bytes);
    assert.equal(bytes.toString('ascii', 0, 8), 'DIY2NODE');
    assert.equal(bytes.readUInt32LE(8), 1);
    const manifestEnd = 24 + bytes.readUInt32LE(12);
    assert.equal(bytes.readBigUInt64LE(16), BigInt(module.length));
    assert.equal(bytes.length, manifestEnd + module.length);
    assert(bytes.subarray(manifestEnd).equals(module), 'embedded Wasm differs for ' + entry.kind);
    const manifest = JSON.parse(bytes.subarray(24, manifestEnd));
    assert.equal(manifest.packageId, entry.packageId);
    assert.equal(manifest.version, '0.1.0+g' + pin.sourceCommit);
    assert.equal(manifest.runtime, 'wasm32');
    assert.equal(manifest.guestApiVersion, 1);
    assert.equal(manifest.moduleSha256, pin.moduleSha256);
    assert.equal(manifest.node.kind, entry.kind);
    assert.equal(manifest.node.version, entry.nodeVersion);
    assert.deepEqual(manifest.capabilities, []);
    packages.push({ entry, manifest, bytes });
  }
  assert.equal(packages.reduce((total, { bytes }) => total + bytes.length, 0), index.packageBytes);
  return packages;
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  const [, , folder, ...extra] = process.argv;
  if (!folder || extra.length) throw new Error('usage: node scripts/verify-optional-node-packages.mjs ARTIFACT_FOLDER');
  const packages = await verifyOptionalNodePackages(folder);
  console.log(JSON.stringify({ sourceCommit: pin.sourceCommit, packages: packages.map(({ entry }) => entry.kind) }));
}
