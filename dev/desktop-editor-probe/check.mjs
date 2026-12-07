import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdir, mkdtemp, realpath, rm } from 'node:fs/promises';
import { createServer } from 'node:http';
import { tmpdir } from 'node:os';
import { basename, dirname, join, resolve } from 'node:path';
import { createInterface } from 'node:readline';
import { parseArgs } from 'node:util';

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: { crash: { type: 'boolean' }, 'invalid-runtime': { type: 'boolean' } },
});
assert(positionals.length <= 1 && !(values.crash && values['invalid-runtime']),
  'usage: node check.mjs [--crash | --invalid-runtime] [PROBE_EXE]');
const timeoutMs = 30_000;
const profilePrefix = 'diy-ime-305-webview-';
const temporaryRoot = await realpath(tmpdir());
const profile = await mkdtemp(join(temporaryRoot, profilePrefix));
const launchStarted = process.hrtime.bigint();
const marks = new Map();
const seen = new Set();
let browserPid;
const offOrigin = createServer((request, response) => {
  seen.add('unexpected-origin-request');
  console.error('unexpected off-origin request', request.method, request.url);
  response.writeHead(204).end();
});
const main = createServer((request, response) => {
  const route = request.url;
  seen.add(route);
  response.setHeader('Cache-Control', 'no-store');
  if (route === '/' || route === '/?continue=1') {
    response.setHeader('Content-Type', 'text/html; charset=utf-8');
    const foreign = `http://127.0.0.1:${offOrigin.address().port}`;
    response.setHeader('Content-Security-Policy',
      `default-src 'self'; connect-src 'self' ${foreign}; frame-src 'none'; frame-ancestors 'none'`);
    response.end('<!doctype html><meta charset="utf-8"><title>DIY IME loopback fixture</title><p>Desktop editor probe</p><script src="/fixture.js"></script>');
    return;
  }
  if (route === '/fixture.js') {
    response.setHeader('Content-Type', 'text/javascript; charset=utf-8');
    response.end(`
      async function run() {
        let webMessageMethod = 'unavailable';
        try {
          if (typeof window.chrome?.webview?.postMessage === 'function') {
            window.chrome.webview.postMessage('diy-ime-desktop-probe');
            webMessageMethod = 'returned';
          }
        } catch {
          webMessageMethod = 'threw';
        }
        await fetch('/web-message-' + webMessageMethod);
        if (location.search) {
          try { await fetch('http://127.0.0.1:${offOrigin.address().port}/resource'); } catch {}
          location.href = 'http://127.0.0.1:${offOrigin.address().port}/';
          return;
        }
        window.open('/popup');
        document.addEventListener('securitypolicyviolation', event => {
          if (event.effectiveDirective === 'frame-src') void fetch('/frame-rejected-by-csp');
        });
        const frame = document.createElement('iframe');
        frame.src = '/frame';
        document.body.append(frame);
        setTimeout(() => { location.href = 'diyime-fixture-305:launch-test'; }, 200);
        setTimeout(() => { location.href = '/?continue=1'; }, 700);
      }
      void run();
    `);
    return;
  }
  response.writeHead(204).end();
});

async function checkActiveWindow(child, exited) {
  const expected = [
    'restrictions-installed',
    'fixture-loaded',
    'blocked-popup',
    'blocked-other-loopback-resource',
    'blocked-other-loopback',
  ];
  while (!expected.every(mark => marks.has(mark))
    || !seen.has('/?continue=1') || !seen.has('/frame-rejected-by-csp')
    || (!marks.has('blocked-external-fixture-navigation') && !marks.has('blocked-external-scheme'))) {
    if (child.exitCode !== null) throw Error(`probe exited early: ${child.exitCode}`);
    const elapsedMs = Number(process.hrtime.bigint() - launchStarted) / 1e6;
    if (elapsedMs > timeoutMs) throw Error(`timed out; events: ${[...marks.keys()]}; routes: ${[...seen]}`);
    await new Promise(accept => setTimeout(accept, 100));
  }
  assert(seen.has('/?continue=1'), 'same-origin continuation was not loaded');
  const postMessageResults = ['returned', 'threw', 'unavailable']
    .filter(result => seen.has('/web-message-' + result));
  assert(postMessageResults.length, 'the page did not report exercising the WebView message API');
  // Observe native delivery, regardless of how the JavaScript binding reports the call.
  await new Promise(accept => setTimeout(accept, 1000));
  assert(!marks.has('unexpected-web-message'), 'a page message reached the host');
  for (const route of ['/frame', '/popup', 'unexpected-origin-request']) {
    assert(!seen.has(route), `unexpected request: ${route}`);
  }
  assert(marks.get('restrictions-installed') <= marks.get('fixture-loaded'));
  assert(Number.isInteger(browserPid) && browserPid > 0 && browserPid !== child.pid);
  if (values.crash) {
    assert(child.kill(), 'failed to terminate the test-owned probe');
  } else {
    child.stdin.end();
  }
  const endBy = Date.now() + 10_000;
  while (child.exitCode === null && child.signalCode === null && Date.now() < endBy) {
    await new Promise(accept => setTimeout(accept, 100));
  }
  assert(child.exitCode !== null || child.signalCode !== null, 'probe did not exit');
  const status = await exited;
  if (values.crash) assert.notDeepEqual(status, [0, null], 'terminated probe reported a normal exit');
  else assert.deepEqual(status, [0, null]);
  for (;;) {
    try {
      process.kill(browserPid, 0);
    } catch (error) {
      if (error.code !== 'ESRCH') throw error;
      break;
    }
    assert(Date.now() < endBy, 'dedicated WebView browser process did not exit');
    await new Promise(accept => setTimeout(accept, 100));
  }
  console.log(JSON.stringify({
    firstLoadMs: Math.round(marks.get('fixture-loaded')),
    postMessageResults,
    externalSchemeBlock: marks.has('blocked-external-scheme') ? 'launcher-hook' : 'navigation-guard',
    exitMode: values.crash ? 'forced' : 'normal',
    checksPassed: true,
  }));
}

let child;
let exited;
try {
  for (const server of [offOrigin, main]) {
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
  }
  const env = { ...process.env };
  if (values['invalid-runtime']) {
    const emptyRuntime = join(profile, 'empty-runtime');
    await mkdir(emptyRuntime);
    env.WEBVIEW2_BROWSER_EXECUTABLE_FOLDER = emptyRuntime;
  }
  const executable = resolve(positionals[0] ?? 'target/debug/diy-ime-desktop-editor-probe.exe');
  const started = process.hrtime.bigint();
  child = spawn(executable, [String(main.address().port), profile], {
    stdio: ['pipe', 'pipe', 'inherit'],
    windowsHide: true,
    env,
  });
  exited = once(child, 'exit');
  // Prevent a denied spawn from becoming an unhandled rejection while polling.
  void exited.catch(() => {});
  const lines = createInterface({ input: child.stdout });
  lines.on('line', line => {
    console.log(line);
    const atMs = Number(process.hrtime.bigint() - started) / 1e6;
    if (!marks.has(line)) marks.set(line, atMs);
    if (line.startsWith('browser-pid:')) browserPid = Number(line.slice('browser-pid:'.length));
  });
  if (values['invalid-runtime']) {
    const abort = AbortSignal.timeout(timeoutMs);
    const status = await Promise.race([
      exited,
      once(abort, 'abort').then(() => { throw Error('invalid Runtime startup did not exit'); }),
    ]);
    assert.deepEqual(status, [1, null]);
    assert.equal(seen.size, 0, 'invalid Runtime startup reached a fixture server');
    assert(!marks.has('restrictions-installed'));
    console.log(JSON.stringify({ invalidRuntimeOverride: true, exitCode: 1, loopbackRequests: 0 }));
  } else {
    await checkActiveWindow(child, exited);
  }
} finally {
  if (child?.pid && child.exitCode === null && child.signalCode === null) {
    child.kill();
    await exited;
  }
  // A crashed WebView can still be releasing its profile when the fixture exits.
  for (const server of [main, offOrigin]) server.close();
  const resolvedProfile = await realpath(profile);
  assert.equal(dirname(resolvedProfile), temporaryRoot);
  assert(basename(resolvedProfile).startsWith(profilePrefix));
  await rm(resolvedProfile, { recursive: true, force: true, maxRetries: 6, retryDelay: 250 });
}
