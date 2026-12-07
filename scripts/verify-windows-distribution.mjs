import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { lstatSync, readdirSync, readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

const manifestName = 'bundle-manifest.json';
const reservedName = /^(?:con|prn|aux|nul|com[1-9¹²³]|lpt[1-9¹²³])(?:\.|$)/i;

function isWindowsPathSegment(segment) {
  return segment.length > 0 && !/[<>:"/\\|?*\x00-\x1f]/u.test(segment)
    && !/[. ]$/u.test(segment) && !reservedName.test(segment);
}

export function verifyWindowsDistribution(folder, { sourceCommit } = {}) {
  const root = resolve(folder);
  assert(lstatSync(root).isDirectory(), 'Windows distribution root must be a directory');

  const manifestPath = join(root, manifestName);
  assert(lstatSync(manifestPath).isFile(), 'Windows distribution manifest must be a regular file');
  const manifest = JSON.parse(readFileSync(manifestPath, 'utf8'));
  assert.equal(manifest.formatVersion, 1, 'Windows distribution manifest version');
  assert.equal(manifest.sourceRepository, 'pitapa79/DIY_IME', 'Windows distribution source repository');
  if (sourceCommit !== undefined) {
    assert.match(sourceCommit, /^[0-9a-f]{40}$/u, 'expected source commit must be a full SHA');
    assert.equal(manifest.sourceKind, 'pinned-pipeline', 'pinned distribution required');
    assert.equal(manifest.sourceCommit, sourceCommit, 'Windows distribution source commit');
  }
  assert(Array.isArray(manifest.files) && manifest.files.length > 0, 'empty Windows distribution inventory');

  const remaining = new Map();
  for (const entry of manifest.files) {
    assert(typeof entry?.path === 'string' && entry.path.split('/').every(isWindowsPathSegment), 'invalid Windows distribution path');
    assert(Number.isSafeInteger(entry.bytes) && entry.bytes >= 0, `invalid size for ${entry.path}`);
    assert(typeof entry.sha256 === 'string' && /^[0-9a-f]{64}$/u.test(entry.sha256), `invalid SHA-256 for ${entry.path}`);
    const key = entry.path.toLowerCase();
    assert(key !== manifestName && !remaining.has(key), `duplicate distribution path: ${entry.path}`);
    remaining.set(key, entry);
  }

  function verifyDirectory(directory, parentPath = '') {
    const names = new Set();
    for (const name of readdirSync(directory)) {
      assert(isWindowsPathSegment(name), `invalid Windows distribution name: ${name}`);
      const nameKey = name.toLowerCase();
      assert(!names.has(nameKey), `duplicate Windows distribution name: ${name}`);
      names.add(nameKey);
      const relativePath = parentPath + name;
      if (relativePath === manifestName) continue;

      const fullPath = join(directory, name);
      const metadata = lstatSync(fullPath);
      if (metadata.isDirectory()) {
        verifyDirectory(fullPath, `${relativePath}/`);
        continue;
      }
      assert(metadata.isFile(), `distribution entry must be a regular file: ${relativePath}`);
      const entry = remaining.get(relativePath.toLowerCase());
      assert(entry?.path === relativePath, `distribution file missing from manifest: ${relativePath}`);
      assert.equal(metadata.size, entry.bytes, `size mismatch for ${relativePath}`);
      const hash = createHash('sha256').update(readFileSync(fullPath)).digest('hex');
      assert.equal(hash, entry.sha256, `SHA-256 mismatch for ${relativePath}`);
      remaining.delete(relativePath.toLowerCase());
    }
  }

  verifyDirectory(root);
  const firstMissing = remaining.values().next().value;
  assert(!firstMissing, `manifest files missing from distribution (${remaining.size}), starting with ${firstMissing?.path}`);
  return manifest;
}
