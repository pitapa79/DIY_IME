import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as delay } from 'node:timers/promises';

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

const approvedElsewhere = ({ ids }, used) => ids.find(id => !used.some(request => request.id === id));
// Runs inside the built-application canary's synthetic app and user roots.
export async function checkImeProfileHandoff({ folder, data, url, key, connection, graph, checkInteractive = true }) {
  const executable = join(folder, 'bin', 'diy-ime2-external-host.exe');
  const launch = () => {
    const child = spawn(executable, ['--installed-ime', data], {
      stdio: ['pipe', 'pipe', 'inherit'], windowsHide: true,
    });
    child.stdin.on('error', () => {}); // A refused Host can close before the next frame.
    return { child, ended: once(child, 'close') };
  };
  const frame = (id, operation) => {
    const body = Buffer.from(JSON.stringify({ id, operation }));
    const header = Buffer.alloc(12);
    header.writeUInt32LE(body.length);
    return Buffer.concat([header, body]);
  };
  const contend = launch();
  contend.child.stdin.write(frame('1', { method: 'status' }));
  const greeting = await Promise.race([
    once(createInterface({ input: contend.child.stdout }), 'line'),
    contend.ended,
  ]);
  assert.equal(JSON.parse(greeting[0]).ok, true, 'the IME Host must run beside the connected Editor');
  contend.child.stdin.end();
  assert.equal((await contend.ended)[0], 0);

  const settings = {
    version: 2,
    graph: withImeOutput({
      version: 1,
      nodes: graph.nodes.filter(node => ['input', 'hiragana'].includes(node.id)),
      edges: graph.edges.filter(edge => edge.from.node === 'input' && edge.to.node === 'hiragana'),
    }, { node: 'hiragana', port: 'out' }),
    keys: { preedit: [
      { key: 'up', command: 'convert' },
      { key: 'down', command: 'commit' },
      { key: 'backspace', command: 'deleteLastGrapheme' },
    ], candidates: [] },
  };
  const headers = { 'Content-Type': 'application/json', Origin: url.slice(0, -1), 'X-DIY-IME-Key': key };
  const profileUrl = url + 'api/ime/profile';
  const saveProfile = async (profile = settings) => {
    const saved = await fetch(profileUrl, { method: 'PUT', headers, body: JSON.stringify(profile) });
    assert.equal(saved.status, 200);
    assert.deepEqual(await saved.json(), { profile });
  };
  const resetProfile = async () => {
    const restored = await fetch(profileUrl, { method: 'DELETE', headers, body: '{}' });
    assert.equal(restored.status, 200);
    assert.deepEqual(await restored.json(), { profile: null });
  };
  await saveProfile();
  const stale = await fetch(url + 'api/external/connections/' + connection + '/request', {
    method: 'POST', headers, body: JSON.stringify({ method: 'status' }),
  });
  assert.equal(stale.status, 409, 'saving must retire the Editor connection');
  const saved = JSON.parse(await readFile(join(data, 'ime-profile.json'), 'utf8'));
  assert.deepEqual(saved, settings);

  const { child, ended } = launch();
  const lines = createInterface({ input: child.stdout });
  const replies = lines[Symbol.asyncIterator]();
  let sequence = 0;
  const watchdog = setTimeout(() => child.kill(), 60000);
  const send = async operation => {
    const id = String(++sequence);
    child.stdin.write(frame(id, operation));
    const line = await replies.next();
    assert(!line.done, 'the installed IME Host ended before replying');
    const response = JSON.parse(line.value);
    assert.equal(response.id, id);
    return response;
  };
  const call = async operation => {
    const response = await send(operation);
    assert.equal(response.ok, true, JSON.stringify(response.error));
    return response.data;
  };

  try {
    assert.equal((await call({ method: 'definitions' })).definitions.length, 72);
    const textEndpoint = saved.graph.edges.find(edge => edge.to.node === 'ime-output' && edge.to.port === 'text').from;
    const reviewed = await call({ method: 'prepare', graph: saved.graph });
    assert.deepEqual(reviewed.missing, [], 'the installed IME must reuse only saved Editor consent');
    const active = await call({ method: 'activate', reviewId: reviewed.reviewId });
    const { receipt } = await call({ method: 'run', request: {
      startKey: '1', expectedPlanVersion: active.state.activePlanVersion, targets: [textEndpoint],
      input: { revision: 1, text: 'kana', mode: 'compose' },
    } });
    for (;;) {
      const { snapshot } = await call({ method: 'getRun', key: receipt.key });
      if (snapshot.state === 'terminal' && Object.values(snapshot.physical).every(value => value === 0)) {
        const selected = snapshot.result.ports.find(({ endpoint }) =>
          endpoint.node === textEndpoint.node && endpoint.port === textEndpoint.port);
        assert.deepEqual(selected?.value, {
          status: 'data', packet: { version: 1, root: { type: 'text', text: 'かな' } },
        });
        break;
      }
      await delay(20);
    }
    // Both Hosts run at once (#344): the Editor connects while the IME Host is active.
    const post = async (path, operation) => {
      const response = await fetch(url + 'api/external/connections' + path, { method: 'POST', headers, body: JSON.stringify(operation) });
      const reply = await response.json();
      assert(response.ok && reply.ok, JSON.stringify(reply));
      return reply.data;
    };
    const { connectionId } = await post('', {});
    const editor = operation => post('/' + connectionId + '/request', operation);
    // One-time consent, protection and unrelated withdrawals of the Editor stay its own.
    await editor({ method: 'protection', enabled: true });
    assert.equal((await call({ method: 'status' })).phase, 'ready', 'Editor protection must not stop the IME Host');
    await editor({ method: 'protection', enabled: false });
    const epoch = (await call({ method: 'status' })).sessionEpoch;
    const other = approvedElsewhere(await editor({ method: 'saved' }), reviewed.requests);
    assert(other, 'the fixture must hold a saved consent the IME graph does not use');
    assert.deepEqual(await editor({ method: 'revoke', id: other }), { revoked: true, complete: true });
    const kept = await call({ method: 'status' });
    assert.deepEqual([kept.phase, kept.sessionEpoch], ['ready', epoch], 'an unrelated withdrawal must not stop the IME Host');
    // A withdrawal is complete only after the IME Host has really dropped it.
    const consent = reviewed.requests.find(request => request.kind === 'execute' && request.nodes.includes('hiragana'));
    assert.deepEqual(await editor({ method: 'revoke', id: consent.id }), { revoked: true, complete: true });
    const withdrawn = await call({ method: 'status' });
    assert.deepEqual([withdrawn.phase, withdrawn.workerProcesses], ['empty', 0]);
    const refused = await send({ method: 'run', request: {
      startKey: '2', expectedPlanVersion: active.state.activePlanVersion, targets: [textEndpoint],
      input: { revision: 2, text: 'kana', mode: 'compose' },
    } });
    assert.equal(refused.ok, false, 'a withdrawn consent must never run again');
    assert((await call({ method: 'prepare', graph: saved.graph })).missing.some(request => request.id === consent.id));
    // Consent saved again by the Editor reaches the running IME Host on its next start.
    for (const restored of [saved.graph, graph]) {
      const again = await editor({ method: 'prepare', graph: restored });
      if (again.missing.length) await editor({ method: 'approve', reviewId: again.reviewId, ids: again.missing.map(request => request.id), save: true });
    }
    const released = await fetch(url + 'api/external/connections/' + connectionId, { method: 'DELETE', headers });
    assert.equal(released.status, 200);
  } finally {
    child.stdin.end();
    const [exit] = await ended;
    clearTimeout(watchdog);
    assert.equal(exit, 0);
  }
  const checkTsf = async (testExecutable, test, source) => {
    if (!testExecutable) return;
    const probe = spawn(testExecutable, [
      '--ignored', '--exact', test,
    ], {
      stdio: 'inherit', windowsHide: true,
      env: { ...process.env, DIY_IME_TEST_STAGE_C_HOST: executable,
        DIY_IME_TEST_STAGE_C_ROOT: data, DIY_IME_TEST_STAGE_C_SOURCE: source },
    });
    assert.equal((await once(probe, 'close'))[0], 0, 'TSF bridge must use the ' + source + ' profile');
  };
  const bridge = process.env.DIY_IME_TSF_SAVED_PROFILE_PROBE;
  const bridgeTest = 'host::tests::editor_profile_is_applied_by_the_tsf_bridge';
  await checkTsf(bridge, bridgeTest, 'saved');
  if (checkInteractive) {
    await checkTsf(process.env.DIY_IME_TSF_SAVED_PROFILE_INTERACTIVE_PROBE,
      'interactive_app_uses_saved_editor_profile', 'saved');
  }
  if (bridge) {
    await saveProfile({
      ...settings,
      graph: withImeOutput(graph, { node: 'hiragana', port: 'out' }, { node: 'dictionary', port: 'out' }),
      keys: {
        preedit: settings.keys.preedit,
        candidates: [{ key: 'up', command: 'nextCandidate' }],
      },
    });
    await checkTsf(bridge, bridgeTest, 'candidates');
  }
  await resetProfile();
  await checkTsf(bridge, bridgeTest, 'default');

  if (bridge) {
    const connections = url + 'api/external/connections';
    const editorCall = async (endpoint, operation) => {
      const response = await fetch(endpoint, { method: 'POST', headers, body: JSON.stringify(operation) });
      const reply = await response.json();
      assert(response.ok && reply.ok, JSON.stringify(reply));
      return reply.data;
    };
    const reopen = async () => {
      const { connectionId } = await editorCall(connections, {});
      return operation => editorCall(connections + '/' + connectionId + '/request', operation);
    };
    const editor = await reopen();
    const approved = await editor({ method: 'prepare', graph: saved.graph });
    assert.deepEqual(approved.missing, []);
    const revoked = approved.requests.find(request => request.kind === 'execute' && request.nodes.includes('hiragana'));
    assert(revoked, 'the selected graph must require consent for hiragana conversion');
    await editor({ method: 'revoke', id: revoked.id });
    const afterRevoke = await editor({ method: 'prepare', graph: saved.graph });
    assert(afterRevoke.missing.some(request => request.id === revoked.id));
    await saveProfile();
    await checkTsf(bridge, bridgeTest, 'revoked');

    const recovery = await reopen();
    const review = await recovery({ method: 'prepare', graph: saved.graph });
    await recovery({ method: 'approve', reviewId: review.reviewId, ids: review.missing.map(request => request.id), save: true });
    await resetProfile();
    await checkTsf(bridge, bridgeTest, 'default');

    // #408: the installed bundle alone can prepare and reopen a dictionary set.
    const set = JSON.parse(await readFile(new URL('../tests/contracts/dictionary_set_auto.json', import.meta.url), 'utf8'));
    set.resourceSets.find(s => s.id === 'choice').selected = 'slot1';
    for (const [slot, word, weight] of [['G','香水',9],['S','降水',5]]) {
      const file = 'set-' + slot + '.tsv';
      set.resources.find(r => r.id === slot).reference = file;
      await writeFile(join(data, 'dictionaries', file),
        'reading\tsurface\tweight\nこうすい\t' + word + '\t' + weight + '\n', { flag: 'wx' });
    }
    set.nodes.push({ id: 'pick', kind: 'text.select-candidates', version: 1 },
      { id: 'render', kind: 'text.stringify', version: 1 });
    for (const [from,to] of [['merge','pick'],['pick','render']]) {
      set.edges.push({ from: { node: from, port: 'out' }, to: { node: to, port: 'in' } });
    }
    const profile = { ...settings, graph: withImeOutput(set, { node: 'render', port: 'out' }, { node: 'merge', port: 'out' }) };
    const prepareSet = { method: 'prepare', graph: profile.graph };
    const setup = await reopen();
    const needed = await setup(prepareSet);
    const reads = needed.missing.filter(r => r.kind === 'resourceRead');
    assert.equal(reads.length, 2);
    assert(needed.missing.some(r => r.kind === 'execute' && r.nodes.includes('merge')));
    await setup({ method: 'approve', reviewId: needed.reviewId, ids: needed.missing.map(r => r.id), save: true });
    await saveProfile(profile);
    await checkTsf(bridge, bridgeTest, 'set');
    const withdraw = await reopen();
    const complete = await withdraw(prepareSet);
    assert.deepEqual(complete.missing, []);
    await withdraw({ method: 'revoke', id: reads[1].id });
    assert((await withdraw(prepareSet)).missing.some(r => r.id === reads[1].id));
    await checkTsf(bridge, bridgeTest, 'set-revoked');
    await resetProfile();
  }
  console.log(JSON.stringify({ kind: 'installed-ime-profile-handoff', sharedCatalog: true, savedConsent: true, cleanEditorRelease: true, concurrentHosts: true, sharedWithdrawal: true, bundledDictionarySet: Boolean(bridge), selectedCandidatePort: Boolean(bridge), revokedConsentRefused: Boolean(bridge) }));
}
