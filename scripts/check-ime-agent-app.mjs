import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { mkdirSync, mkdtempSync, readdirSync, writeFileSync, readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as delay } from 'node:timers/promises';
import { verifyWindowsDistribution } from './verify-windows-distribution.mjs';

const bundle = resolve(process.argv[2]);
const manifest = verifyWindowsDistribution(bundle);
assert(manifest.files.some(entry => entry.path === 'bin/diy_ime2_tsf_stage_c.dll'));
const base = mkdtempSync(resolve('target/agent-smoke-'));
const human = join(base, 'DIY_IME2');
mkdirSync(human);
writeFileSync(join(human, 'ime-profile.json'), 'sentinel');
const exe = join(bundle, 'DIY_IME2.exe');
const options = { windowsHide: true, env: { ...process.env, LOCALAPPDATA: base } };
const refused = spawnSync(exe, ['--no-browser', '--data-root', human], { ...options, timeout: 10000 });
assert.equal(refused.status, 1);
const child = spawn(exe, ['--no-browser', '--port', '0'], options);
const closed = once(child, 'close');
child.stderr.pipe(process.stderr);
try {
  const lines = createInterface({ input: child.stdout });
  const [line] = await Promise.race([
    once(lines, 'line', { signal: AbortSignal.timeout(20000) }),
    closed.then(() => { throw Error('Launcher stopped before startup'); }),
  ]);
  const { url, key } = JSON.parse(line);
  const access = { 'X-DIY-IME-Key': key };
  assert.match(url, /^http:\/\/127\.0\.0\.1:\d+\/$/);
  const post = async path => {
    const response = await fetch(url + 'api/app/' + path, {
      method: 'POST', headers: { ...access, Origin: url.slice(0, -1), 'Content-Type': 'application/json' }, body: '{}',
      signal: AbortSignal.timeout(5000),
    });
    assert(response.ok);
  };
  assert.equal((await fetch(url + 'api/app')).status, 403);
  const deadline = Date.now() + 120000;
  for (;;) {
    await post('heartbeat');
    const state = await (await fetch(url + 'api/app', { headers: access, signal: AbortSignal.timeout(5000) })).json();
    assert.notEqual(state.phase, 'failed');
    if (state.phase === 'ready') {
      assert.equal(state.prepared, 57);
      break;
    }
    assert(Date.now() < deadline, 'Editor initialization timed out');
    await delay(500);
  }
  await post('close');
  assert.equal((await closed)[0], 0);
  assert.deepEqual(readdirSync(human), ['ime-profile.json']);
  assert.equal(readFileSync(join(human, 'ime-profile.json'), 'utf8'), 'sentinel');
  assert(readdirSync(join(base, 'DIY_IME_Agent')).length > 0);
  console.log('Agent editor initialized 57 components and closed. Human fixture unchanged.');
} finally {
  if (child.exitCode === null) child.kill();
}
