import { mkdtemp, mkdir, writeFile, readFile, readdir, rm } from 'node:fs/promises';
import { join, resolve, sep } from 'node:path';
import { tmpdir } from 'node:os';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ACCESS_HEADER, startApplication, type SetupTransport } from '../server/application';
import { defaultImeBindings } from '../src/imeProfile';
const roots: string[] = [], apps: Awaited<ReturnType<typeof startApplication>>[] = [];
// The dedicated window adds this launch's key to its own requests (#524).
const fetch = (url: string, init: RequestInit = {}) => globalThis.fetch(url, { ...init,
  headers: { [ACCESS_HEADER]: apps.find(app => url.startsWith(app.url))?.key ?? '', ...init.headers as Record<string, string> } });
const ids = Array.from({ length: 57 }, (_, i) => 'official.test.' + i);
const complete = { installed: [], present: ids, pending: [], conflicts: [], upgradable: [], complete: true, executionPermissionGranted: false };
async function fixture(setup?: SetupTransport, leaseMs?: number, settings?: unknown) {
  const root = await mkdtemp(join(tmpdir(), 'diyime-application-test-'));roots.push(root);
  const applicationRoot = join(root, 'app'), dataRoot = join(root, 'user');
  for (const dir of ['web/assets', 'defaults', 'examples/graphs']) await mkdir(join(applicationRoot, dir), { recursive: true });
  await writeFile(join(applicationRoot, 'web/index.html'), '<!doctype html><p>BUILT APPLICATION</p>');
  await writeFile(join(applicationRoot, 'web/assets/test.js'), 'export const test = true;');
  await writeFile(join(applicationRoot, 'defaults/dictionary.tsv'), 'reading\tsurface\tweight\nこうすい\t降水\t90\n');
  await writeFile(join(applicationRoot, 'examples/graphs/official-dictionary.json'), '{"version":1,"nodes":[{"id":"dictionary","kind":"text.dictionary-exact","version":1}],"edges":[]}');
  if (settings !== undefined) {
    await mkdir(dataRoot);
    await writeFile(join(dataRoot, 'settings.json'), JSON.stringify(settings));
  }
  const transport = setup ?? { call: vi.fn(async () => complete), cancelCurrent: vi.fn(), close: vi.fn(async () => {}) };
  const app = await startApplication({ applicationRoot, dataRoot, port: 0, leaseMs, setupTransport: () => transport });apps.push(app);
  return { app, root, applicationRoot, dataRoot, transport };
}
async function ready(app: Awaited<ReturnType<typeof startApplication>>) { await vi.waitFor(() => expect(app.state().phase).not.toBe('preparing')); }
afterEach(async () => { for (const app of apps.splice(0)) await app.close();for (const root of roots.splice(0)) { const p = resolve(root);if (!p.startsWith(resolve(tmpdir()) + sep) || !p.split(/[\\/]/).at(-1)?.startsWith('diyime-application-test-')) throw Error('unsafe test cleanup');await rm(p, { recursive: true, force: true }); } });
describe('offline application boundary', () => {
  it('serves built assets and fixed samples, rejects legacy execution and foreign origins', async () => {
    const { app } = await fixture();await ready(app);
    expect(await (await fetch(app.url)).text()).toContain('BUILT APPLICATION');
    const script = await fetch(app.url + 'assets/test.js');expect(script.status).toBe(200);expect(script.headers.get('content-type')).toContain('javascript');
    expect(script.headers.get('content-security-policy')).toContain("frame-ancestors 'none'");
    expect(script.headers.get('content-security-policy')).toContain("frame-src 'none'");
    expect((await fetch(app.url + 'api/examples/official-dictionary')).status).toBe(200);
    expect((await fetch(app.url + 'api/nodes')).status).toBe(403);
    expect((await fetch(app.url + 'api/v3/sessions', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' })).status).toBe(403);
    expect((await fetch(app.url + 'api/app', { headers: { Origin: 'https://unrelated.example' } })).status).toBe(403);
    expect((await fetch(app.url + 'api/app/close', { method: 'POST', headers: { 'Content-Type': 'text/plain' }, body: '{}' })).status).toBe(400);
    expect((await fetch(app.url + 'api/app/close', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{"root":"elsewhere"}' })).status).toBe(400);
    for (const path of ['settings.json', 'runtime/server.mjs', 'assets/%2e%2e/settings.json', 'assets/test.js%00', 'assets/sub/file.js', 'assets/test.js/..%5csettings.json']) expect((await fetch(app.url + path)).status).not.toBe(200);
  });
  it('answers no API without the key of this launch (#524)', async () => {
    const { app, dataRoot, transport } = await fixture();await ready(app);
    const other = (await fixture()).app;
    expect(app.key).toMatch(/^[A-Za-z0-9_-]{43}$/);expect(other.key).not.toBe(app.key);
    const wrong = [undefined, '', 'A'.repeat(43), app.key.slice(1), app.key + 'A', other.key];
    for (const key of wrong) for (const [method, path] of [['GET', 'app'], ['POST', 'app/heartbeat'], ['POST', 'app/close'], ['GET', 'ime/profile'], ['PUT', 'ime/profile'], ['DELETE', 'ime/profile'],
      ['GET', 'input-targets'], ['GET', 'app-conditions'], ['PUT', 'inference/selection'], ['GET', 'node-packages'], ['POST', 'external/connections'], ['GET', 'examples/official-dictionary'], ['GET', 'unknown']]) {
      const response = await globalThis.fetch(app.url + 'api/' + path, { method, headers: { Origin: app.url.slice(0, -1), 'Content-Type': 'application/json', ...(key === undefined ? {} : { [ACCESS_HEADER]: key }) }, body: method === 'GET' ? undefined : '{}' });
      expect(response.status, `${method} ${path}`).toBe(403);expect(await response.json()).toEqual({ error: 'access' });
    }
    expect(app.state().phase).toBe('ready');expect(transport.cancelCurrent).not.toHaveBeenCalled();
    expect((await fetch(app.url + 'api/app')).status).toBe(200);
    // The key is neither in what the page can read nor in a file.
    const page = await fetch(app.url);
    expect(await page.text() + JSON.stringify([...page.headers]) + await (await fetch(app.url + 'api/app')).text()).not.toContain(app.key);
    const run = join(dataRoot, 'runs', (await readdir(join(dataRoot, 'runs')))[0]);
    for (const name of await readdir(run)) expect(await readFile(join(run, name), 'utf8')).not.toContain(app.key);
  });
  it('does not let requests without the key extend the lease (#524)', async () => {
    const { app } = await fixture(undefined, 300);
    const timer = setInterval(() => { void globalThis.fetch(app.url + 'api/app/heartbeat', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' }).catch(() => {}); }, 40);
    try { await app.closed; } finally { clearInterval(timer); }
    expect(app.state().phase).toBe('closing');
  });
  it('reports frozen bundled Nodes as upgradable and keeps them until the person updates', async () => {
    const conflicts = ids.slice(0, 3).map(packageId => ({ packageId, nodeKind: packageId }));
    const transport = { call: vi.fn(async () => ({ ...complete, present: ids.slice(3), conflicts, upgradable: ids.slice(0, 2), complete: false })), cancelCurrent: vi.fn(), close: vi.fn(async () => {}) };
    const { app } = await fixture(transport);await ready(app);
    expect(app.state()).toEqual({ phase: 'review', prepared: 54, total: 57, conflicts: ids.slice(0, 3), upgradable: 2 });
    expect(transport.call).toHaveBeenCalledTimes(1);
    expect((transport.call.mock.calls as unknown as [{ method: string }][]).every(([operation]) => operation.method === 'bootstrap')).toBe(true);
    await app.close();
  });
  it('refuses an upgradable package that is not among the conflicts', async () => {
    const transport = { call: vi.fn(async () => ({ ...complete, upgradable: [ids[0]] })), cancelCurrent: vi.fn(), close: vi.fn(async () => {}) };
    const { app } = await fixture(transport);await ready(app);
    expect(app.state().phase).toBe('failed');
    await app.close();
  });
  it('publishes progress and preserves conflicts without retrying them forever', async () => {
    let count = 0;
    const transport = { call: vi.fn(async () => ++count === 1 ? { ...complete, installed: ids.slice(0, 16), present: [], pending: ids.slice(16,56), conflicts: [{ packageId: ids[56], nodeKind: 'custom.node' }], complete: false } : count === 2 ? { ...complete, installed: ids.slice(16,32), present: ids.slice(0,16), pending: ids.slice(32,56), conflicts: [{ packageId: ids[56], nodeKind: 'custom.node' }], complete: false } : count === 3 ? { ...complete, installed: ids.slice(32,48), present: ids.slice(0,32), pending: ids.slice(48,56), conflicts: [{ packageId: ids[56], nodeKind: 'custom.node' }], complete: false } : { ...complete, installed: ids.slice(48,56), present: ids.slice(0,48), conflicts: [{ packageId: ids[56], nodeKind: 'custom.node' }], complete: false }), cancelCurrent: vi.fn(), close: vi.fn(async () => {}) };
    const { app } = await fixture(transport);await ready(app);expect(count).toBe(4);expect(app.state()).toEqual({ phase: 'review', prepared: 56, total: 57, conflicts: ['custom.node'], upgradable: 0 });
    expect(await (await fetch(app.url)).text()).toContain('同梱ノードを準備');
    expect(await (await fetch(app.url + '?continue=1')).text()).toContain('BUILT APPLICATION');
    expect(await (await fetch(app.url + '?desktop=1')).text()).toContain('同梱ノードを準備');
    expect(await (await fetch(app.url + '?desktop=1&continue=1')).text()).toContain('BUILT APPLICATION');
    // An ordinary browser gets the page that explains the window and offers its old draft (#524).
    expect(await (await globalThis.fetch(app.url)).text()).toContain('BUILT APPLICATION');
  });
  it('refuses a setup response that claims permission or cannot account for the inventory', async () => {
    const { app } = await fixture({ call: async () => ({ ...complete, executionPermissionGranted: true }), cancelCurrent() {}, async close() {} });await ready(app);expect(app.state().phase).toBe('failed');expect((await fetch(app.url + 'api/external/connections', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' })).status).toBe(503);
  });
  it('acknowledges close only after the owned setup physically ends', async () => {
    let release!: () => void, abort!: (error: Error) => void;
    const ended = new Promise<void>(resolve => { release = resolve; });const work = new Promise<unknown>((_, reject) => { abort = reject; });
    const transport = { call: () => work, cancelCurrent: () => abort(Error('cancelled')), close: () => ended };
    const { app } = await fixture(transport);let replied = false;
    const closing = fetch(app.url + 'api/app/close', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' }).then(async response => { replied = true;return response.json(); });
    await vi.waitFor(() => expect(app.state().phase).toBe('closing'));expect(replied).toBe(false);release();expect(await closing).toEqual({ closed: true });await app.closed;
  });
  it('retains the user dictionary across application restarts', async () => {
    const { app, dataRoot } = await fixture();await ready(app);
    expect(await readFile(join(dataRoot, 'dictionaries/dictionary.tsv'), 'utf8')).toContain('降水');
    await app.close();await writeFile(join(dataRoot, 'dictionaries/dictionary.tsv'), 'user-owned dictionary');
    const restarted = await startApplication({ applicationRoot: join(dataRoot, '..', 'app'), dataRoot, port: 0, setupTransport: () => ({ call: async () => complete, cancelCurrent() {}, async close() {} }) });apps.push(restarted);await ready(restarted);expect(await readFile(join(dataRoot, 'dictionaries/dictionary.tsv'), 'utf8')).toBe('user-owned dictionary');
  });
  it('selects only a registered model for LLM conversion and keeps the other settings', async () => {
    const { app, dataRoot } = await fixture(undefined, undefined, { rankedDictionary: 'skk-l.diydict' });
    await ready(app);
    const put = (model: unknown) => fetch(app.url + 'api/inference/selection', { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ model }) });
    const sha = 'b'.repeat(64);
    expect(await (await fetch(app.url + 'api/inference/selection')).json()).toEqual({ model: null });
    expect((await put(sha)).status).toBe(422);
    expect((await put('../escape')).status).toBe(422);
    await mkdir(join(dataRoot, 'models'), { recursive: true });
    await writeFile(join(dataRoot, 'models', 'models.json'), JSON.stringify({ version: 1, models: [{ sha256: sha, profile: 'zenz', name: 'zenz', bytes: 1, note: '' }] }));
    expect((await put(sha)).status).toBe(200);
    const settings = JSON.parse(await readFile(join(dataRoot, 'settings.json'), 'utf8'));
    expect(settings.rankedDictionary).toBe('skk-l.diydict');
    expect(settings.inference.bindings.zenz).toMatchObject({ model: sha, threads: 4, context: 512 });
    expect(Object.keys(settings.inference).sort()).toEqual(['bindings', 'limits']);
    // 再起動しなくても、次に起動する実行Hostはこのモデルを使う設定で起動する（#352 案D）。
    const runs = join(dataRoot, 'runs'), run = (await readdir(runs))[0];
    const next = (await readdir(join(runs, run))).filter(name => /^execution-[0-9a-f-]{36}\.json$/.test(name));
    expect(next).toHaveLength(1);
    const host = JSON.parse(await readFile(join(runs, run, next[0]), 'utf8'));
    expect(host.inference.bindings.zenz.model).toBe(sha);
    expect(host.inference.worker).toMatch(/diy-ime2-inference-worker\.exe$/);
    expect(host.permissionRoot).toBe(JSON.parse(await readFile(join(runs, run, 'execution.json'), 'utf8')).permissionRoot);
    expect(await (await fetch(app.url + 'api/inference/selection')).json()).toEqual({ model: sha });
    expect((await put(null)).status).toBe(200);
    expect(JSON.parse(await readFile(join(dataRoot, 'settings.json'), 'utf8'))).toEqual({ rankedDictionary: 'skk-l.diydict' });
  });
  it('lists and forgets only the application identifiers the IME remembered (#410)', async () => {
    const { app, dataRoot } = await fixture();
    await ready(app);
    const endpoint = app.url + 'api/input-targets';
    const forget = (body: unknown) => fetch(endpoint, { method: 'DELETE', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
    expect(await (await fetch(endpoint)).json()).toEqual({ targets: [] });
    const history = join(dataRoot, 'input-targets');
    await mkdir(history);
    await writeFile(join(history, '0000000000000001.txt'), 'exe:discord.exe');
    await writeFile(join(history, '0000000000000002.txt'), 'app:Microsoft.WindowsNotepad_8wekyb3d8bbwe!App');
    await writeFile(join(history, '0000000000000003.txt'), 'exe:C:\\Users\\someone\\secret.exe');
    await writeFile(join(history, 'notes.txt'), 'exe:other.exe');
    const { targets } = await (await fetch(endpoint)).json() as { targets: { id: string; kind: string; name: string }[] };
    expect(targets.map(({ id, kind, name }) => ({ id, kind, name })).sort((a, b) => a.id.localeCompare(b.id))).toEqual([
      { id: 'app:Microsoft.WindowsNotepad_8wekyb3d8bbwe!App', kind: 'app', name: 'Microsoft.WindowsNotepad' },
      { id: 'exe:discord.exe', kind: 'exe', name: 'discord.exe' },
    ]);
    expect((await forget({ id: 3 })).status).toBe(422);
    expect((await forget({ path: 'x' })).status).toBe(422);
    expect(await (await forget({ id: 'exe:discord.exe' })).json()).toEqual({ removed: 1 });
    expect(await readdir(history)).toEqual(['0000000000000002.txt', '0000000000000003.txt', 'notes.txt']);
    expect(await (await forget({ id: null })).json()).toEqual({ removed: 1 });
    expect(await (await fetch(endpoint)).json()).toEqual({ targets: [] });
  });
  it('keeps application conditions on this PC and refuses IME graphs whose conditions have no application (#411)', async () => {
    const { app, dataRoot } = await fixture();
    await ready(app);
    const send = (path: string, method: string, body?: unknown) => fetch(app.url + path, { method, ...(body === undefined ? {} : { headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }) });
    expect(await (await send('api/app-conditions', 'GET')).json()).toEqual({ version: 1, conditions: [] });
    expect((await send('api/app-conditions', 'PUT', { version: 1, conditions: [{ name: 'A', apps: ['exe:x.exe', 'exe:x.exe'] }] })).status).toBe(422);
    expect((await send('api/app-conditions', 'PUT', { version: 1, conditions: [{ name: 'APEX', apps: [] }] })).status).toBe(200);
    const routed = {
      version: 2,
      graph: {
        version: 1,
        nodes: [{ id: 'input', kind: 'input.text', version: 1 }, { id: 'app', kind: 'route.app', version: 1, config: { routes: [{ port: 'route1', condition: 'APEX' }] } },
          { id: 'merge', kind: 'route.merge', version: 1 }, { id: 'ime-output', kind: 'ime.output', version: 1 }],
        edges: [{ from: { node: 'input', port: 'out' }, to: { node: 'app', port: 'in' } }, { from: { node: 'app', port: 'default' }, to: { node: 'merge', port: 'default' } },
          { from: { node: 'app', port: 'route1' }, to: { node: 'merge', port: 'route1' } }, { from: { node: 'merge', port: 'out' }, to: { node: 'ime-output', port: 'text' } }],
      },
      keys: defaultImeBindings,
    };
    const refused = await send('api/ime/profile', 'PUT', routed);
    expect(refused.status).toBe(422);
    expect((await refused.json()).error.code).toBe('app-condition-unresolved');
    expect(await readdir(dataRoot)).not.toContain('ime-profile.json');
    expect((await send('api/app-conditions', 'PUT', { version: 1, conditions: [{ name: 'APEX', apps: ['exe:r5apex.exe'] }] })).status).toBe(200);
    expect(JSON.parse(await readFile(join(dataRoot, 'app-conditions.json'), 'utf8'))).toEqual({ version: 1, conditions: [{ name: 'APEX', apps: ['exe:r5apex.exe'] }] });
    expect((await send('api/ime/profile', 'PUT', routed)).status).toBe(200);
    // 同じ分岐の2つの条件に同じアプリが入っていれば、枝が決まらないので保存しない（#471）。
    const twoRoutes = structuredClone(routed);
    twoRoutes.graph.nodes[1].config = { routes: [{ port: 'route1', condition: 'APEX' }, { port: 'route2', condition: 'FPS' }] };
    twoRoutes.graph.edges.push({ from: { node: 'app', port: 'route2' }, to: { node: 'merge', port: 'route2' } });
    expect((await send('api/app-conditions', 'PUT', { version: 1, conditions: [{ name: 'APEX', apps: ['exe:r5apex.exe'] }, { name: 'FPS', apps: ['exe:r5apex.exe'] }] })).status).toBe(200);
    const overlap = await send('api/ime/profile', 'PUT', twoRoutes);
    expect(overlap.status).toBe(422);
    expect((await overlap.json()).error.code).toBe('app-condition-overlap');
  });
  it('saves the selected IME snapshot, rejects forged fields, and restores the default', async () => {
    const { app, applicationRoot, dataRoot } = await fixture();
    await ready(app);
    const endpoint = 'api/ime/profile';
    const readProfile = async (url: string) => (await fetch(url + endpoint)).json();
    const put = (url: string, body: unknown, origin?: string) => fetch(url + endpoint, {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json', ...(origin ? { Origin: origin } : {}) },
      body: JSON.stringify(body),
    });
    const graph = { version: 1, nodes: [{ id: 'input', kind: 'input.text', version: 1 }], edges: [] };
    const profile = {
      version: 2,
      graph: {
        version: 1,
        nodes: [...graph.nodes, { id: 'ime-output', kind: 'ime.output', version: 1 }],
        edges: [{ from: { node: 'input', port: 'out' }, to: { node: 'ime-output', port: 'text' } }],
      },
      keys: defaultImeBindings,
    };
    const legacy = { version: 1, graph, text: { node: 'input', port: 'out' }, candidates: null, keys: defaultImeBindings };
    expect(await readProfile(app.url)).toEqual({ profile: null });
    expect((await put(app.url, profile, 'https://unrelated.example')).status).toBe(403);
    expect((await put(app.url, profile)).status).toBe(200);
    expect((await put(app.url, { ...profile, executable: 'elsewhere.exe' })).status).toBe(400);
    expect((await put(app.url, { ...profile, graph })).status).toBe(400);
    expect((await put(app.url, { ...profile, text: { node: 'input', port: 'out' } })).status).toBe(400);
    expect((await put(app.url, { ...legacy, candidates: legacy.text })).status).toBe(400);
    const upgraded = await put(app.url, legacy);
    expect(upgraded.status).toBe(200);
    expect(await upgraded.json()).toEqual({ profile });
    expect((await put(app.url, { ...profile, keys: { ...profile.keys, preedit: [profile.keys.preedit[0], profile.keys.preedit[0]] } })).status).toBe(400);
    expect(await readProfile(app.url)).toEqual({ profile });

    await app.close();
    const restarted = await startApplication({
      applicationRoot, dataRoot, port: 0,
      setupTransport: () => ({ call: async () => complete, cancelCurrent() {}, async close() {} }),
    });
    apps.push(restarted);
    await ready(restarted);
    expect(await readProfile(restarted.url)).toEqual({ profile });
    const restored = await fetch(restarted.url + endpoint, {
      method: 'DELETE', headers: { 'Content-Type': 'application/json' }, body: '{}',
    });
    expect(restored.status).toBe(200);
    expect(await readProfile(restarted.url)).toEqual({ profile: null });
    expect(await readdir(dataRoot)).not.toContain('ime-profile.json');
  });
  it('expires the application owner when no live view renews its lease', async () => {
    const { app, transport } = await fixture(undefined, 120);await app.closed;expect(app.state().phase).toBe('closing');expect(transport.cancelCurrent).toHaveBeenCalled();
  });
  it('opts in the official graph and Host to one ranked dictionary path', async () => {
    const { app, dataRoot } = await fixture(undefined, undefined, { rankedDictionary: 'skk-l.diydict' });
    await ready(app);
    const sample = await (await fetch(app.url + 'api/examples/official-dictionary')).json();
    expect(sample.data.nodes[0].config).toEqual({ path: 'skk-l.diydict' });
    const folder = join(dataRoot, 'runs');
    const [run] = await readdir(folder);
    const config = JSON.parse(await readFile(join(folder, run, 'execution.json'), 'utf8'));
    expect(config.packageManager.dictionaryBindings.dictionary).toMatchObject({ rankedDictionary: 'skk-l.diydict', maxFileBytes: 1048576 });
    expect(config.resourcePolicy.maxRetainedBytes).toBe(8388608);
    expect(config.packageManager.policy.fuelPerCall).toBe(50000000);
  });
});
