import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { on, once } from 'node:events';
import { access, mkdir, mkdtemp, readFile, readdir, realpath, rename } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve, sep } from 'node:path';
import { performance } from 'node:perf_hooks';
import { createInterface } from 'node:readline';
import { setTimeout as delay } from 'node:timers/promises';
import { parseArgs } from 'node:util';
import { removePrivateAppFixture } from '../../scripts/private-app-cleanup.mjs';

const sourceCommit = '924df4fdaae9f91368eb342ee5deb4a061a9b4de';
const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    'check-owned-runtime': { type: 'boolean' },
    'check-port-collision': { type: 'boolean' },
    'crash-launcher': { type: 'boolean' },
    'crash-window': { type: 'boolean' },
    'editor-ui': { type: 'boolean' },
    'graph-io': { type: 'boolean' },
    'measure-startup': { type: 'boolean' },
    'measure-tray-memory': { type: 'boolean' },
    'owned-launcher': { type: 'boolean' },
    tray: { type: 'boolean' },
  },
});
const [bundlePath, probePath = 'target/debug/diy-ime-desktop-editor-probe.exe'] = positionals;
assert(bundlePath && positionals.length <= 2,
  'usage: node check-bundle.mjs [--measure-startup] [--measure-tray-memory] [--check-port-collision] [--crash-window | --crash-launcher] [--owned-launcher [--check-owned-runtime] | --graph-io | [--editor-ui] [--tray]] BUNDLE_FOLDER [PROBE_EXE]');
assert(!(values['graph-io'] && (values.tray || values['editor-ui'])), '--graph-io is a separate fixture mode');
assert(!(values['crash-launcher'] && values['crash-window']), 'choose one process to terminate');
assert(!values['owned-launcher'] || !['editor-ui', 'graph-io', 'tray', 'crash-window'].some(option => values[option]),
  '--owned-launcher is a separate fixture mode');
assert(!values['check-owned-runtime'] || values['owned-launcher'], '--check-owned-runtime requires --owned-launcher');
assert(!values['measure-tray-memory'] || (values.tray && !values['editor-ui']),
  '--measure-tray-memory requires the tray lifecycle fixture');
const bundle = await realpath(bundlePath);
const probe = await realpath(probePath);
const launcherArgs = data => ['--no-browser', '--data-root', data];

const receipt = JSON.parse(await readFile(join(bundle, 'bundle-manifest.json'), 'utf8'));
assert.equal(receipt.sourceRepository, 'pitapa79/DIY_IME');
assert.equal(receipt.sourceCommit, sourceCommit);
assert.equal(receipt.sourceKind, 'pinned-pipeline');
assert(receipt.files.some(file => file.path === 'DIY_IME2.exe'), 'launcher missing from manifest');
for (const file of receipt.files) {
  const path = await realpath(resolve(bundle, file.path));
  assert(path.startsWith(bundle + sep), 'manifest path escapes bundle');
  const bytes = await readFile(path);
  assert.equal(bytes.length, file.bytes, file.path);
  assert.equal(createHash('sha256').update(bytes).digest('hex'), file.sha256, file.path);
}

const root = await mkdtemp(join(tmpdir(), 'diyime-app-smoke-305-'));
const data = join(root, 'data');
const profile = join(root, 'webview');
const exportDir = join(root, 'exports');
const processes = [];
function launch(executable, args, env = process.env) {
  const child = spawn(executable, args, { env, windowsHide: true, stdio: ['pipe', 'pipe', 'inherit'] });
  const ended = once(child, 'close');
  void ended.catch(() => {});
  child.stdin.on('error', () => {}); // A rejected launcher may exit before the test closes stdin.
  const lines = createInterface({ input: child.stdout });
  const process = { child, ended, lines, browserPid: undefined };
  processes.push(process);
  return process;
}

async function bounded(promise, label, milliseconds = 25_000) {
  const abort = AbortSignal.timeout(milliseconds);
  return Promise.race([
    promise,
    once(abort, 'abort').then(() => { throw Error(label); }),
  ]);
}

async function until(check, label, milliseconds = 150_000) {
  const deadline = Date.now() + milliseconds;
  while (Date.now() < deadline) {
    const value = await check();
    if (value) return value;
    await delay(200);
  }
  throw Error(label);
}

async function checkOwnedRuntime() {
  const runtime = join(root, 'empty-runtime');
  const runtimeData = join(root, 'unavailable-runtime-data');
  await mkdir(runtime);
  const rejected = launch(probe, [
    '--owned-launcher', join(bundle, 'DIY_IME2.exe'), runtimeData, '0', join(root, 'unavailable-runtime-view'),
  ], { ...process.env, WEBVIEW2_BROWSER_EXECUTABLE_FOLDER: runtime });
  const output = [];
  rejected.lines.on('line', line => output.push(line));
  assert.deepEqual(await bounded(rejected.ended, 'desktop probe did not reject the unavailable Runtime'), [1, null]);
  assert.deepEqual(output, [], 'unavailable Runtime reached the launcher ready state');
  await assert.rejects(access(runtimeData), { code: 'ENOENT' });
  console.log('unavailable-runtime-refused-before-launcher-initialized');
}

async function start(port, mode = []) {
  const executable = join(bundle, 'DIY_IME2.exe');
  const ownsLauncher = values['owned-launcher'];
  const started = performance.now();
  const source = ownsLauncher
    ? launch(probe, ['--owned-launcher', executable, data, port, profile])
    : launch(executable, [...launcherArgs(data), '--port', port]);
  const [line] = await bounded(Promise.race([
    once(source.lines, 'line'),
    source.ended.then(([code]) => { throw Error('launcher quit before ready: ' + code); }),
  ]), 'launcher ready timeout');
  const listenerReady = performance.now();
  if (ownsLauncher) assert(line.startsWith('launcher-ready:'), 'missing native launcher-ready event');
  const url = ownsLauncher ? line.slice('launcher-ready:'.length) : JSON.parse(line).url;
  assert.match(url, /^http:\/\/127\.0\.0\.1:[1-9][0-9]*\/$/);
  const origin = new URL(url);
  if (port !== '0') assert.equal(origin.port, port);
  const window = ownsLauncher ? source : launch(probe, [origin.port, profile, ...mode]);
  let editorDocuments = 0;
  let firstEditorDocument;
  let serverReady;
  let trayReady = false;
  let trayState;
  window.lines.on('line', line => {
    if (line === 'editor-document-loaded') {
      editorDocuments++;
      firstEditorDocument ??= performance.now();
    }
    if (line.startsWith('browser-pid:')) window.browserPid = Number(line.slice('browser-pid:'.length));
    if (line === 'tray-installed') trayReady = true;
    if (line.startsWith('tray-state:')) trayState = { value: line.slice('tray-state:'.length) };
    console.log(line);
  });

  const request = async (path, body, method = body === undefined ? 'GET' : 'POST') => {
    const response = await fetch(new URL(path, url), {
      method,
      headers: { Origin: origin.origin, 'Content-Type': 'application/json' },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(30_000),
    });
    return { status: response.status, value: await response.json() };
  };
  await until(async () => {
    assert.equal(window.child.exitCode, null, 'desktop probe exited before editor document');
    const { status, value } = await request('api/app');
    assert.equal(status, 200);
    assert.notEqual(value.phase, 'failed', JSON.stringify(value));
    if (value.phase !== 'ready') return false;
    serverReady ??= performance.now();
    if (!editorDocuments || (mode.includes('--tray') && !trayReady)) return false;
    assert.equal(value.prepared, 48);
    return true;
  }, 'editor document did not load in the desktop window');
  const { browserPid } = window;
  assert(Number.isInteger(browserPid) && browserPid > 0 && browserPid !== window.child.pid);
  if (values['measure-startup']) {
    console.log(JSON.stringify({
      kind: 'desktop-startup',
      launcher: ownsLauncher ? 'desktop-owned' : 'separate',
      profile: port === '0' ? 'fresh' : 'reused',
      listenerMs: Math.round(listenerReady - started),
      serverReadyMs: Math.round(serverReady - started),
      editorDocumentMs: Math.round(firstEditorDocument - started),
    }));
  }
  async function setTrayState(command, expected) {
    if (command) window.child.stdin.write(command + '\n');
    await until(async () => {
      assert.equal(window.child.exitCode, null, 'tray window exited before reporting state');
      const previous = trayState;
      window.child.stdin.write('status\n');
      const current = await until(() => trayState !== previous && trayState,
        'tray window did not report state', 3_000);
      return current.value === expected;
    }, 'tray window did not reach ' + expected, 8_000);
  }
  return {
    launcher: ownsLauncher ? null : source, window, request, port: origin.port, browserPid, setTrayState,
    editorDocuments: () => editorDocuments,
  };
}

async function stop({ launcher, window, request, browserPid }) {
  const closed = await request('api/app/close', {});
  assert.equal(closed.status, 200);
  assert.equal(closed.value.closed, true);
  if (launcher) {
    assert.deepEqual(await bounded(launcher.ended, 'launcher did not exit'), [0, null]);
    window.child.stdin.end();
  }
  assert.deepEqual(await bounded(window.ended, 'desktop probe did not exit'), [0, null]);
  await waitForBrowserExit(browserPid);
}

async function waitForBrowserExit(browserPid) {
  await until(() => {
    try { process.kill(browserPid, 0); }
    catch (error) {
      if (error.code !== 'ESRCH') throw error;
      return true;
    }
    return false;
  }, 'dedicated WebView browser process did not exit', 10_000);
}

async function crashWindow({ launcher, window, browserPid }) {
  assert(window.child.kill(), 'failed to terminate the test-owned desktop probe');
  assert.notDeepEqual(await bounded(window.ended, 'terminated desktop probe did not exit'), [0, null]);
  await waitForBrowserExit(browserPid);
  // The browser is the sole heartbeat producer. The unchanged server should
  // drain after its heartbeat lease expires.
  assert.deepEqual(await bounded(launcher.ended, 'launcher did not drain after loss of its view', 85_000),
    [0, null]);
  console.log('desktop-and-server-exited-after-forced-window-termination');
}

async function crashLauncher({ launcher, window, browserPid, request }) {
  if (launcher) {
    assert(launcher.child.kill(), 'failed to terminate the test-owned launcher');
    assert.notDeepEqual(await bounded(launcher.ended, 'terminated launcher did not exit'), [0, null]);
  } else {
    window.child.stdin.write('crash-launcher\n');
    assert.deepEqual(await bounded(window.ended, 'desktop window did not follow the launcher exit'), [1, null]);
  }
  await until(async () => {
    try {
      await request('api/app');
      return false;
    } catch (error) {
      if (error.cause?.code === 'ECONNREFUSED') return true;
      if (error.cause?.code === 'ECONNRESET') return false;
      throw error;
    }
  }, 'server still accepted requests after loss of its launcher', 10_000);
  const windowAlreadyExited = window.child.exitCode !== null || window.child.signalCode !== null;
  if (!windowAlreadyExited) {
    window.child.stdin.end();
    assert.deepEqual(await bounded(window.ended, 'desktop probe did not exit'), [0, null]);
  }
  await waitForBrowserExit(browserPid);
  console.log(JSON.stringify({ serverStoppedAfterLauncherCrash: true, windowAlreadyExited }));
}

async function runGraph({ request }, returning) {
  const call = async (path, operation) => {
    const { status, value } = await request(path, operation);
    assert.equal(status, 200, JSON.stringify(value));
    assert.equal(value.ok, true, JSON.stringify(value));
    return value.data;
  };
  const { connectionId } = await call('api/external/connections', {});
  const endpoint = 'api/external/connections/' + connectionId + '/request';
  const host = operation => call(endpoint, operation);
  const graph = await call('api/examples/official-dictionary');
  let review = await host({ method: 'prepare', graph });
  if (returning) {
    assert.equal(review.missing.length, 0, 'saved grants did not reopen after restart');
  } else {
    assert(review.missing.length > 0, 'fresh data root unexpectedly had grants');
    const denied = await request(endpoint, { method: 'activate', reviewId: review.reviewId });
    assert.equal(denied.value.error?.code, 'permission-required');
    review = await host({ method: 'prepare', graph });
    await host({
      method: 'approve', reviewId: review.reviewId,
      ids: review.missing.map(item => item.id), save: true,
    });
  }
  const activated = await host({ method: 'activate', reviewId: review.reviewId });
  const { receipt } = await host({
    method: 'run',
    request: {
      startKey: '1', expectedPlanVersion: activated.state.activePlanVersion,
      targets: [{ node: 'result', port: 'out' }],
      input: { revision: 1, text: 'kousui', mode: 'compose' },
    },
  });
  const snapshot = await until(async () => {
    const { snapshot } = await host({ method: 'getRun', key: receipt.key });
    return snapshot.state === 'terminal' && Object.values(snapshot.physical).every(count => count === 0)
      ? snapshot : undefined;
  }, 'graph did not finish and release its workers', 45_000);
  const result = snapshot.result?.ports.find(item => item.endpoint.node === 'result')?.value;
  assert.deepEqual(result, {
    status: 'data', packet: { version: 1, root: { type: 'text', text: '降水' } },
  });
  return connectionId;
}

async function exerciseTray(app, connectionId) {
  const released = await app.request('api/external/connections/' + connectionId, undefined, 'DELETE');
  assert.equal(released.status, 200);
  assert.deepEqual(released.value, { ok: true, data: { closed: true } });
  const documents = app.editorDocuments();
  await app.setTrayState('minimize', 'true:true');
  await app.setTrayState('show', 'true:false');
  if (values['measure-tray-memory']) {
    await measureTrayIdle(app.window, 'visible');
  }
  await app.setTrayState('close', 'false:false');
  // Longer than the server's 60-second page heartbeat lease.
  if (values['measure-tray-memory']) await measureTrayIdle(app.window, 'hidden');
  else await delay(70_000);
  assert.equal((await app.request('api/app')).value.phase, 'ready');
  await app.setTrayState(undefined, 'false:false');
  await app.setTrayState('show', 'true:false');
  assert.equal(app.editorDocuments(), documents, 'restoring the tray reloaded the editor');
  const status = await app.request('api/external/connections/' + connectionId + '/request',
    { method: 'status' });
  assert.equal(status.status, 409, 'released trial connection became valid again');
  const state = await app.request('api/app');
  assert.equal(state.value.phase, 'ready');
  await runGraph(app, true);
  console.log('tray-minimized-hidden-for-70s-restored-and-converted');
}

async function sampleTrayUsage(window) {
  const lines = on(window.lines, 'line', { signal: AbortSignal.timeout(5_000) });
  window.child.stdin.write('memory\n');
  for await (const [line] of lines) {
    if (line.startsWith('tray-memory-error:')) throw Error(line);
    const sample = /^tray-memory:(\d+):(\d+):(\d+):(\d+):(\d+):(\d+):([\d/,]+)$/.exec(line);
    if (!sample) continue;
    const [webviewProcesses, missedProcesses, webviewPrivateBytes, desktopPrivateBytes,
      webviewCpuTicks, desktopCpuTicks] = sample.slice(1, 7).map(Number);
    assert(webviewProcesses > missedProcesses && webviewPrivateBytes > 0 && desktopPrivateBytes > 0);
    return { webviewProcesses, missedProcesses, webviewPrivateBytes, desktopPrivateBytes,
      webviewCpuTicks, desktopCpuTicks, identities: sample[7], atMs: performance.now() };
  }
}

async function measureTrayIdle(window, state) {
  const before = await sampleTrayUsage(window);
  await delay(70_000);
  const after = await sampleTrayUsage(window);
  const { webviewProcesses, missedProcesses, webviewPrivateBytes, desktopPrivateBytes } = after;
  // Compare cumulative CPU time only for an unchanged set of sampled Windows process instances.
  const webviewCpuMs = before.missedProcesses || missedProcesses || before.identities !== after.identities
    ? null : (after.webviewCpuTicks - before.webviewCpuTicks) / 10_000;
  const desktopCpuMs = (after.desktopCpuTicks - before.desktopCpuTicks) / 10_000;
  assert(webviewCpuMs === null || webviewCpuMs >= 0);
  assert(desktopCpuMs >= 0);
  console.log(JSON.stringify({
    kind: 'desktop-tray-idle-usage', state, idleMs: Math.round(after.atMs - before.atMs),
    webviewProcesses, missedProcesses, webviewPrivateBytes, desktopPrivateBytes, webviewCpuMs, desktopCpuMs,
  }));
}

async function fixtureCommand(window, control, expected, timeout = 30_000) {
  const lines = on(window.lines, 'line', { signal: AbortSignal.timeout(timeout) });
  window.child.stdin.write(control + '\n');
  try {
    for await (const [state] of lines) {
      if (state === expected) return;
      if (state.startsWith('graph-fixture-error:') || state.startsWith('editor-ui:error:')
        || state === 'graph-download-finished:false') {
        throw Error(state);
      }
    }
  } catch (error) {
    if (error.name !== 'AbortError') throw error;
  }
  throw Error('desktop fixture did not report ' + expected);
}

async function exerciseGraphIo({ window }, allowExport) {
  if (!allowExport) {
    await fixtureCommand(window, 'edit-and-try-save', 'graph-download-denied');
    assert.deepEqual(await readdir(exportDir), [], 'unarmed graph export wrote a file');
    console.log('editor-graph-export-denied-without-fixture-grant');
    return;
  }

  await fixtureCommand(window, 'edit-and-save-once', 'graph-download-finished:true');
  await fixtureCommand(window, 'save-permission', 'graph-save-armed:false');
  const expected = {
    version: 1,
    nodes: [{ id: 'probe-edited', kind: 'demo.identity', version: 1 }],
    edges: [],
  };
  assert.deepEqual(await readdir(exportDir), ['probe-graph.json']);
  const path = join(exportDir, 'probe-graph.json');
  const saved = await readFile(path, 'utf8');
  assert.deepEqual(JSON.parse(saved), expected);
  await rename(path, join(root, 'verified-graph.json'));
  console.log('editor-graph-imported-edited-and-exported');
}

async function exerciseEditorUi({ window, request }) {
  assert.deepEqual(await request('api/ime/profile'), { status: 200, value: { profile: null } });
  const sample = await request('api/examples/official-dictionary');
  assert.equal(sample.status, 200);
  const graph = sample.value.data;
  await fixtureCommand(window, 'verify-editor-ui', 'editor-ui:profile-saved', 150_000);
  const saved = await request('api/ime/profile');
  assert.equal(saved.status, 200);
  const { profile: imeProfile } = saved.value;
  assert.equal(imeProfile.version, 2);
  assert.deepEqual(imeProfile.graph, {
    ...graph,
    nodes: [...graph.nodes.filter(node => node.id === 'input' || node.id === 'hiragana'),
      { id: 'ime-output', kind: 'ime.output', version: 1 }],
    edges: [...graph.edges.filter(edge => edge.from.node === 'input' && edge.to.node === 'hiragana'),
      { from: { node: 'hiragana', port: 'out' }, to: { node: 'ime-output', port: 'text' } }],
  });
  const bindings = new Map(imeProfile.keys.preedit.map(({ key, command }) => [key, command]));
  assert(!bindings.has('space'));
  assert(!bindings.has('enter'));
  assert.equal(bindings.get('up'), 'convert');
  assert.equal(bindings.get('down'), 'commit');
  assert.deepEqual(JSON.parse(await readFile(join(data, 'ime-profile.json'), 'utf8')), imeProfile);
  return imeProfile;
}

async function verifySavedProfileCanary(executable, test, phase) {
  if (!executable) return false;

  const probe = launch(await realpath(executable), ['--ignored', '--exact', test], {
    ...process.env,
    DIY_IME_TEST_STAGE_C_HOST: join(bundle, 'bin', 'diy-ime2-external-host.exe'),
    DIY_IME_TEST_STAGE_C_ROOT: data,
    DIY_IME_TEST_STAGE_C_SOURCE: 'saved',
  });
  const output = [];
  probe.lines.on('line', line => output.push(line));
  assert.deepEqual(await bounded(probe.ended, 'TSF canary did not exit', 100_000), [0, null], output.join('\n'));
  assert(output.some(line => line === `test ${test} ... ok`), 'TSF canary was not executed: ' + test);
  console.log(`editor-saved-profile:${phase}:${test}`);
  return true;
}

try {
  if (values['check-owned-runtime']) await checkOwnedRuntime();
  if (values['graph-io']) await mkdir(exportDir);
  const mode = values['graph-io'] ? ['--graph-io', exportDir]
    : [...(values['editor-ui'] ? ['--editor-ui'] : []), ...(values.tray ? ['--tray'] : [])];
  const first = await start('0', mode);
  if (values['graph-io']) await exerciseGraphIo(first, true);
  const imeProfile = values['editor-ui'] ? await exerciseEditorUi(first) : null;
  const bridge = process.env.DIY_IME_TSF_SAVED_PROFILE_PROBE;
  const bridgeTest = 'host::tests::editor_profile_is_applied_by_the_tsf_bridge';
  let tsfTrayVerified = false;
  if (imeProfile && values.tray) {
    const documents = first.editorDocuments();
    await first.setTrayState('close', 'false:false');
    tsfTrayVerified = await verifySavedProfileCanary(bridge, bridgeTest, 'tray-hidden');
    assert.deepEqual(await first.request('api/ime/profile'), { status: 200, value: { profile: imeProfile } });
    await first.setTrayState(undefined, 'false:false');
    await first.setTrayState('show', 'true:false');
    assert.equal(first.editorDocuments(), documents, 'restoring the tray reloaded the editor');
  }
  if (!imeProfile) {
    const connection = await runGraph(first, false);
    if (values.tray) await exerciseTray(first, connection);
  }
  if (values['crash-window']) await crashWindow(first);
  else if (values['crash-launcher']) await crashLauncher(first);
  else await stop(first);

  let tsfBridgeVerified = false;
  let tsfWindowVerified = false;
  if (imeProfile) {
    tsfBridgeVerified = await verifySavedProfileCanary(bridge, bridgeTest, 'editor-exited');
    tsfWindowVerified = await verifySavedProfileCanary(process.env.DIY_IME_TSF_SAVED_PROFILE_INTERACTIVE_PROBE,
      'interactive_app_uses_saved_editor_profile', 'editor-exited');
  }
  const reopened = await start(first.port, mode);
  try {
    if (values['graph-io']) await exerciseGraphIo(reopened, false);
    if (imeProfile) {
      assert.deepEqual(await reopened.request('api/ime/profile'), { status: 200, value: { profile: imeProfile } });
    }
    await runGraph(reopened, true);
    console.log(JSON.stringify({
      sourceCommit, desktopEditorDocument: true,
      ...(imeProfile ? { uiConsentRequired: true, uiImeProfileRetained: true } : { missingConsentRefused: true }),
      ...(tsfTrayVerified ? { tsfBridgeUsedSavedProfileWhileEditorHidden: true } : {}),
      ...(tsfBridgeVerified ? { tsfBridgeUsedSavedProfileAfterEditorExit: true } : {}),
      ...(tsfWindowVerified ? { processLocalTsfUsedSavedProfileAfterEditorExit: true } : {}),
      savedConsentReused: true, isolatedResult: '降水',
    }));
    if (values['check-port-collision']) {
      const executable = join(bundle, 'DIY_IME2.exe');
      const collisionData = join(root, 'collision');
      const collision = values['owned-launcher']
        ? launch(probe, ['--owned-launcher', executable, collisionData, reopened.port, join(root, 'collision-webview')])
        : launch(executable, [...launcherArgs(collisionData), '--port', reopened.port]);
      await bounded(Promise.race([
        once(collision.lines, 'line').then(() => { throw Error('second launcher announced ready on the occupied port'); }),
        collision.ended.then(([code]) => {
          assert.equal(code, 1, 'second launcher did not report an ordinary startup failure');
        }),
      ]), 'second launcher sent no ready reply and did not exit after a port collision');
      assert.equal((await reopened.request('api/app')).value.phase, 'ready');
      console.log('occupied-port-refused');
    }
  } finally {
    await stop(reopened);
    console.log('launcher-and-webview-exited');
  }
} catch (error) {
  console.error('Bundle check failed:', error);
  process.exitCode = 1;
} finally {
  for (const { child, ended, lines, browserPid } of processes.reverse()) {
    lines.close();
    if (child.pid && child.exitCode === null && child.signalCode === null) {
      child.stdin.end();
      await bounded(ended, 'test process did not stop after closing stdin', 3_000).catch(async () => {
        child.kill();
        await bounded(ended, 'test process cleanup timed out');
      });
    }
    if (Number.isInteger(browserPid) && browserPid > 0 && browserPid !== child.pid) {
      await waitForBrowserExit(browserPid);
    }
  }
  removePrivateAppFixture(root);
}
