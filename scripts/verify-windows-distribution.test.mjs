import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { verifyWindowsDistribution } from './verify-windows-distribution.mjs';

function distribution(t) {
  const directory = mkdtempSync(join(tmpdir(), 'diy-ime-distribution-test-'));
  t.after(() => rmSync(directory, { recursive: true, force: true }));
  const bytes = Buffer.from('file');
  const file = {
    path: 'Editor.exe',
    bytes: bytes.length,
    sha256: createHash('sha256').update(bytes).digest('hex'),
  };
  const commit = 'a'.repeat(40);
  const writeManifest = (files = [file]) => writeFileSync(join(directory, 'bundle-manifest.json'), JSON.stringify({
    formatVersion: 1,
    sourceRepository: 'pitapa79/DIY_IME',
    sourceKind: 'pinned-pipeline',
    sourceCommit: commit,
    files,
  }));
  writeFileSync(join(directory, file.path), bytes);
  writeManifest();
  return { directory, file, commit, writeManifest };
}

test('checks pinned provenance and file content', t => {
  const { directory, file, commit } = distribution(t);
  assert.deepEqual(verifyWindowsDistribution(directory, { sourceCommit: commit }).files, [file]);
  assert.throws(() => verifyWindowsDistribution(directory, { sourceCommit: 'b'.repeat(40) }), /source commit/);

  writeFileSync(join(directory, file.path), 'swap');
  assert.throws(() => verifyWindowsDistribution(directory), /SHA-256 mismatch/);
});

test('rejects extra files and absent inventory entries', t => {
  const { directory, file, writeManifest } = distribution(t);
  writeManifest([file, { ...file, path: 'missing.dll' }]);
  assert.throws(() => verifyWindowsDistribution(directory), /manifest files missing/);

  writeManifest();
  writeFileSync(join(directory, 'unlisted.dll'), 'extra');
  assert.throws(() => verifyWindowsDistribution(directory), /file missing from manifest/);
});

test('rejects manifest paths with traversal or Windows aliases', t => {
  const { directory, file, writeManifest } = distribution(t);
  for (const path of ['../Editor.exe', 'other/../../Editor.exe', 'Editor.exe:alt', 'con.txt', 'Editor.exe.']) {
    writeManifest([file, { ...file, path }]);
    assert.throws(() => verifyWindowsDistribution(directory), /invalid Windows distribution path/);
  }
  writeManifest([file, { ...file, path: 'editor.exe' }]);
  assert.throws(() => verifyWindowsDistribution(directory), /duplicate distribution path/);
});
