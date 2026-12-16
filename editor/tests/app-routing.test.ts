import { describe, expect, it } from 'vitest';
import { overlappingConditions, parseAppConditions, unresolvedConditions } from '../src/appConditions';
import { connectionError, runtimeInputError, runtimeInputKey, type Definition, type Graph, type Port } from '../src/model';
import { effectiveOutput, inferMergeRoute, routeStructureError, routeTypes } from '../src/routing';

// アプリで分岐・合流（#411）。本体 crates/runtime/src/route.rs と同じ規則。
const port = (id: string, root: Port['root'] = 'any', language: string | null = null): Port => ({ id, dataType: { id: 'text-packet', version: 1 }, language, root });
const branches = ['default', ...Array.from({ length: 15 }, (_, i) => `route${i + 1}`)];
const definitions: Definition[] = [
  { kind: 'input.text', version: 1, inputs: [], outputs: [port('out', 'text')], configSchema: {}, defaultConfig: {} },
  { kind: 'test.choice', version: 1, inputs: [{ port: port('in'), required: true }], outputs: [port('out', 'choice', 'ja')], configSchema: {}, defaultConfig: {} },
  { kind: 'test.needs-text', version: 1, inputs: [{ port: port('in', 'text'), required: true }], outputs: [port('out', 'text')], configSchema: {}, defaultConfig: {} },
  { kind: 'route.app', version: 1, inputs: [{ port: port('in'), required: true }], outputs: branches.map(id => port(id)), configSchema: {}, defaultConfig: { routes: [] } },
  { kind: 'route.merge', version: 1, inputs: branches.map(id => ({ port: port(id), required: false })), outputs: [port('out')], configSchema: {}, defaultConfig: {} },
];
const edge = (from: string, out: string, to: string, input: string) => ({ from: { node: from, port: out }, to: { node: to, port: input } });
const graph = (edges: Graph['edges'], routes = [{ port: 'route1', condition: 'APEX' }]): Graph => ({ version: 1, nodes: [
  { id: 'input', kind: 'input.text', version: 1 },
  { id: 'app', kind: 'route.app', version: 1, config: { routes } },
  { id: 'apex', kind: 'test.choice', version: 1 },
  { id: 'plain', kind: 'test.needs-text', version: 1 },
  { id: 'merge', kind: 'route.merge', version: 1 },
  { id: 'after', kind: 'test.needs-text', version: 1 },
], edges });

describe('application routes (#411)', () => {
  it('passes the upstream type through the route so typed inputs accept it', () => {
    const g = graph([edge('input', 'out', 'app', 'in')]);
    expect(effectiveOutput(g, definitions, g.nodes[1], 'default')).toMatchObject({ id: 'default', root: 'text' });
    expect(connectionError(g, definitions, edge('app', 'default', 'plain', 'in'))).toBeNull();
    // 条件のない枝にはつながない。
    expect(connectionError(g, definitions, edge('app', 'route2', 'plain', 'in'))).toContain('条件がありません');
  });
  it('rejects merging routes that carry different types', () => {
    const g = graph([edge('input', 'out', 'app', 'in'), edge('app', 'default', 'plain', 'in'), edge('app', 'route1', 'apex', 'in'), edge('plain', 'out', 'merge', 'default')]);
    expect(connectionError(g, definitions, edge('apex', 'out', 'merge', 'route1'))).toContain('同じ種類');
    const same = graph([...g.edges, edge('app', 'route1', 'merge', 'route1')].filter(e => e.to.node !== 'apex'));
    expect(routeTypes(same, definitions)).toBeInstanceOf(Map);
    expect((routeTypes(same, definitions) as Map<string, Port>).get('merge')).toMatchObject({ root: 'text' });
    expect(connectionError(same, definitions, edge('merge', 'out', 'after', 'in'))).toBeNull();
  });
  it('checks the whole route structure like the Host', () => {
    const ok = graph([edge('input', 'out', 'app', 'in'), edge('app', 'default', 'merge', 'default')]);
    expect(routeStructureError(ok)).toBeNull();
    expect(routeStructureError({ ...ok, edges: [edge('input', 'out', 'app', 'in')] })).toContain('既定');
    expect(routeStructureError({ ...ok, edges: [...ok.edges, edge('app', 'route3', 'merge', 'route3')] })).toContain('条件を付けていない');
    // 分岐が2つになったら、合流は組を選ぶ（#471）。
    expect(routeStructureError({ ...ok, nodes: [...ok.nodes, { id: 'app2', kind: 'route.app', version: 1 }] })).toContain('組になる');
    const many = Array.from({ length: 8 }, (_, i) => ({ id: `extra${i}`, kind: 'route.app', version: 1 }));
    expect(routeStructureError({ ...ok, nodes: [...ok.nodes, ...many] })).toContain('8個まで');
    expect(routeStructureError({ ...ok, nodes: ok.nodes.filter(n => n.kind !== 'route.app') })).toContain('必要です');
  });
  it('validates the trial routes of a run and keys them', () => {
    const input = { revision: 1, text: 'a', mode: 'compose' as const };
    expect(runtimeInputError({ ...input, routes: { app: 'route15' } })).toBeUndefined();
    expect(runtimeInputError({ ...input, routes: { app: 'APEX' } })).toBeTruthy();
    expect(runtimeInputError({ ...input, routes: Object.fromEntries(Array.from({ length: 9 }, (_, i) => [`a${i}`, 'route1'])) })).toBeTruthy();
    expect(runtimeInputKey({ ...input, routes: { app: 'route1' } })).not.toBe(runtimeInputKey(input));
    expect(runtimeInputKey({ ...input, routes: { app: 'default' } })).toBe(runtimeInputKey(input));
    expect(runtimeInputKey({ ...input, routes: { a: 'route1', b: 'route2' } })).toBe(runtimeInputKey({ ...input, routes: { b: 'route2', a: 'route1' } }));
  });
});

describe('several application routes (#471)', () => {
  // mode と dict の2つの分岐。合流 mm は mode と、md は dict と組になる。
  const two = (edges: Graph['edges'], merges: Record<string, string | undefined> = { mm: 'mode', md: 'dict' }): Graph => ({ version: 1, nodes: [
    { id: 'input', kind: 'input.text', version: 1 },
    { id: 'mode', kind: 'route.app', version: 1, config: { routes: [{ port: 'route1', condition: 'APEX' }] } },
    { id: 'dict', kind: 'route.app', version: 1, config: { routes: [{ port: 'route2', condition: 'FPS' }] } },
    { id: 'a', kind: 'test.needs-text', version: 1 },
    { id: 'b', kind: 'test.needs-text', version: 1 },
    ...Object.entries(merges).map(([id, route]) => ({ id, kind: 'route.merge', version: 1, ...(route ? { config: { route } } : {}) })),
  ], edges });
  const base = [edge('input', 'out', 'mode', 'in'), edge('mode', 'default', 'mm', 'default'), edge('mode', 'route1', 'a', 'in'), edge('a', 'out', 'mm', 'route1'),
    edge('mm', 'out', 'dict', 'in'), edge('dict', 'default', 'md', 'default'), edge('dict', 'route2', 'b', 'in'), edge('b', 'out', 'md', 'route2')];
  it('accepts chained routes with paired merges', () => {
    expect(routeStructureError(two(base))).toBeNull();
  });
  it('rejects a merge input fed from another route or a different branch', () => {
    // md の route2 に mode の枝の結果をつなぐ。
    expect(routeStructureError(two([...base.filter(e => !(e.to.node === 'md' && e.to.port === 'route2')), edge('a', 'out', 'md', 'route2')]))).toContain('同じ枝の中');
    // 組になる分岐にない枝の入口。
    expect(routeStructureError(two([...base, edge('a', 'out', 'md', 'route1')]))).toContain('条件を付けていない');
    expect(routeStructureError(two(base, { mm: 'mode', md: 'missing' }))).toContain('ありません');
  });
  it('pairs an unpaired merge from the first branch connected to it', () => {
    const g = two(base.filter(e => e.to.node !== 'md'), { mm: 'mode', md: undefined });
    expect(inferMergeRoute({ ...g, edges: [...g.edges, edge('b', 'out', 'md', 'route2')] }, 'md', 'b', 'out', 'route2')).toBe('dict');
    expect(inferMergeRoute({ ...g, edges: [...g.edges, edge('input', 'out', 'md', 'default')] }, 'md', 'input', 'out', 'default')).toBeNull();
  });
});

describe('application conditions on this PC (#411)', () => {
  it('checks names and allows one application in several conditions (#471)', () => {
    expect(parseAppConditions({ version: 1, conditions: [{ name: 'APEX', apps: ['exe:r5apex.exe'] }, { name: 'Discord', apps: ['exe:discord.exe', 'app:Microsoft.WindowsNotepad_8wekyb3d8bbwe!App'] }] }).conditions).toHaveLength(2);
    expect(parseAppConditions({ version: 1, conditions: [{ name: 'A', apps: ['exe:x.exe'] }, { name: 'B', apps: ['exe:x.exe'] }] }).conditions).toHaveLength(2);
    expect(() => parseAppConditions({ version: 1, conditions: [{ name: 'A', apps: ['exe:x.exe', 'exe:x.exe'] }] })).toThrow('2回');
    expect(() => parseAppConditions({ version: 1, conditions: [{ name: 'A', apps: [] }, { name: 'A', apps: [] }] })).toThrow('重複');
    expect(() => parseAppConditions({ version: 1, conditions: [{ name: ' A', apps: [] }] })).toThrow();
    expect(() => parseAppConditions({ version: 1, conditions: [{ name: 'A', apps: ['exe:C:\\Users\\x\\a.exe'] }] })).toThrow();
    expect(() => parseAppConditions({ version: 1, conditions: [], extra: 1 })).toThrow();
  });
  it('reports conditions of the graph that have no application on this PC', () => {
    const g = graph([], [{ port: 'route1', condition: 'APEX' }, { port: 'route2', condition: 'Discord' }]);
    expect(unresolvedConditions(g, { version: 1, conditions: [] })).toEqual(['APEX', 'Discord']);
    expect(unresolvedConditions(g, { version: 1, conditions: [{ name: 'APEX', apps: ['exe:r5apex.exe'] }, { name: 'Discord', apps: [] }] })).toEqual(['Discord']);
    expect(unresolvedConditions({ ...g, nodes: g.nodes.filter(n => n.kind !== 'route.app') }, { version: 1, conditions: [] })).toEqual([]);
  });
  it('reports an application in two conditions of the same route only', () => {
    const g = graph([], [{ port: 'route1', condition: 'APEX' }, { port: 'route2', condition: 'FPS' }]);
    const settings = { version: 1 as const, conditions: [{ name: 'APEX', apps: ['exe:r5apex.exe'] }, { name: 'FPS', apps: ['exe:r5apex.exe', 'exe:valorant.exe'] }] };
    expect(overlappingConditions(g, settings)).toEqual([{ node: 'app', app: 'exe:r5apex.exe', conditions: ['APEX', 'FPS'] }]);
    const split: Graph = { ...g, nodes: [...g.nodes.filter(n => n.kind !== 'route.app'),
      { id: 'mode', kind: 'route.app', version: 1, config: { routes: [{ port: 'route1', condition: 'APEX' }] } },
      { id: 'dict', kind: 'route.app', version: 1, config: { routes: [{ port: 'route1', condition: 'FPS' }] } }] };
    expect(overlappingConditions(split, settings)).toEqual([]);
  });
});
