import { describe, expect, it } from 'vitest';
import { parseAppConditions, unresolvedConditions } from '../src/appConditions';
import { connectionError, runtimeInputError, runtimeInputKey, type Definition, type Graph, type Port } from '../src/model';
import { effectiveOutput, routeStructureError, routeTypes } from '../src/routing';

// アプリで分岐・合流（#411）。本体 crates/runtime/src/route.rs と同じ規則。
const port = (id: string, root: Port['root'] = 'any', language: string | null = null): Port => ({ id, dataType: { id: 'text-packet', version: 1 }, language, root });
const branches = ['default', 'route1', 'route2', 'route3', 'route4', 'route5', 'route6', 'route7'];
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
    expect(routeStructureError({ ...ok, nodes: [...ok.nodes, { id: 'app2', kind: 'route.app', version: 1 }] })).toContain('1つだけ');
    expect(routeStructureError({ ...ok, nodes: ok.nodes.filter(n => n.kind !== 'route.app') })).toContain('必要です');
  });
  it('validates the trial route of a run and keys it', () => {
    const input = { revision: 1, text: 'a', mode: 'compose' as const };
    expect(runtimeInputError({ ...input, route: 'route7' })).toBeUndefined();
    expect(runtimeInputError({ ...input, route: 'APEX' })).toBeTruthy();
    expect(runtimeInputKey({ ...input, route: 'route1' })).not.toBe(runtimeInputKey(input));
    expect(runtimeInputKey({ ...input, route: 'default' })).toBe(runtimeInputKey(input));
  });
});

describe('application conditions on this PC (#411)', () => {
  it('allows each application in only one condition and checks names', () => {
    expect(parseAppConditions({ version: 1, conditions: [{ name: 'APEX', apps: ['exe:r5apex.exe'] }, { name: 'Discord', apps: ['exe:discord.exe', 'app:Microsoft.WindowsNotepad_8wekyb3d8bbwe!App'] }] }).conditions).toHaveLength(2);
    expect(() => parseAppConditions({ version: 1, conditions: [{ name: 'A', apps: ['exe:x.exe'] }, { name: 'B', apps: ['exe:x.exe'] }] })).toThrow('両方');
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
});
