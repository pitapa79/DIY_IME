import { expect, it } from 'vitest';
import { defaultLearningTarget, learningState, routedLearning, validLearningTarget, withLearning } from '../src/learning';
import { imeOutputSources } from '../src/imeProfile';
import type { Graph } from '../src/model';

// 公式の辞書構成に近い形：かな → 辞書 → 候補選択 → 文字列化。
const official: Graph = {
  version: 1,
  nodes: [
    { id: 'input', kind: 'input.text', version: 1 }, { id: 'hiragana', kind: 'text.romaji-to-hiragana', version: 1 },
    { id: 'dictionary', kind: 'text.dictionary-exact', version: 1 }, { id: 'select', kind: 'text.select-candidates', version: 1 },
    { id: 'result', kind: 'text.stringify', version: 1 }, { id: 'ime', kind: 'ime.output', version: 1 },
  ],
  edges: [
    { from: { node: 'input', port: 'out' }, to: { node: 'hiragana', port: 'in' } },
    { from: { node: 'hiragana', port: 'out' }, to: { node: 'dictionary', port: 'in' } },
    { from: { node: 'dictionary', port: 'out' }, to: { node: 'select', port: 'in' } },
    { from: { node: 'select', port: 'out' }, to: { node: 'result', port: 'in' } },
    { from: { node: 'result', port: 'out' }, to: { node: 'ime', port: 'text' } },
    { from: { node: 'dictionary', port: 'out' }, to: { node: 'ime', port: 'candidates' } },
  ],
};
const kinds = (graph: Graph) => graph.nodes.map(node => node.kind).sort();
const into = (graph: Graph, node: string, port: string) => graph.edges.filter(edge => edge.to.node === node && edge.to.port === port).map(edge => `${edge.from.node}.${edge.from.port}`);

it('turns learning on with the lookup and reorder in front of every candidate consumer (#417)', () => {
  const on = withLearning(official, 'on', '仕事', true);
  expect(learningState(on)).toEqual({ mode: 'on', target: '仕事' });
  expect(kinds(on)).toEqual([...kinds(official), 'experimental.learning-rerank', 'learn.commit', 'learn.lookup', 'learn.store'].sort());
  // 読みは、ひらがな変換が1つなのでつなぐ。
  expect(into(on, 'ime', 'reading')).toEqual(['hiragana.out']);
  // 候補一覧と候補選択（確定文字列）の両方が並べ替えの後ろになる。
  expect(into(on, 'ime', 'candidates')).toEqual(['learning-rerank.out']);
  expect(into(on, 'select', 'in')).toEqual(['learning-rerank.out']);
  expect(into(on, 'learning-rerank', 'candidates')).toEqual(['dictionary.out']);
  expect(into(on, 'learning-rerank', 'learned')).toEqual(['learn-lookup.out']);
  expect(into(on, 'learn-lookup', 'candidates')).toEqual(['dictionary.out']);
  expect(into(on, 'learn-lookup', 'reading')).toEqual(['hiragana.out']);
  expect(into(on, 'learn-store', 'in')).toEqual(['learn-commit.out']);
  expect(on.nodes.find(node => node.id === 'learn-store')?.config).toEqual({ target: '仕事' });
  expect(imeOutputSources(on).ok).toBe(true);
});

it('switches between modes without duplicating nodes and keeps learned data untouched by turning off', () => {
  const on = withLearning(official, 'on', 'a', true);
  const again = withLearning(on, 'on', 'b', true);
  expect(again.nodes.filter(node => node.kind === 'experimental.learning-rerank')).toHaveLength(1);
  expect(again.nodes.filter(node => node.kind === 'learn.lookup')).toHaveLength(1);
  expect(learningState(again)).toEqual({ mode: 'on', target: 'b' });
  const read = withLearning(again, 'read', 'b', true);
  expect(learningState(read)).toEqual({ mode: 'read', target: 'b' });
  expect(read.nodes.some(node => node.kind === 'learn.commit' || node.kind === 'learn.store')).toBe(false);
  const off = withLearning(read, 'off', 'b', true);
  expect(learningState(off).mode).toBe('off');
  expect(off.nodes.some(node => node.kind.startsWith('learn.'))).toBe(false);
  expect(off.edges.some(edge => edge.from.node.startsWith('learn-') || edge.to.node.startsWith('learn-'))).toBe(false);
  // 並べ替えは残る（照会がなければ候補をそのまま通す）。
  expect(into(off, 'ime', 'candidates')).toEqual(['learning-rerank.out']);
  expect(imeOutputSources(off).ok).toBe(true);
});

it('without the reorder node only stores, and reference-only is refused', () => {
  const on = withLearning(official, 'on', 'a', false);
  expect(kinds(on)).toEqual([...kinds(official), 'learn.commit', 'learn.store'].sort());
  expect(into(on, 'ime', 'candidates')).toEqual(['dictionary.out']);
  expect(() => withLearning(official, 'read', 'a', false)).toThrow('並べ替えるノード');
});

it('refuses graphs it cannot wire and invalid target names', () => {
  const noCandidates = { ...official, edges: official.edges.filter(edge => edge.to.port !== 'candidates') };
  expect(() => withLearning(noCandidates, 'on', 'a', true)).toThrow('候補');
  const noKana = { ...official, nodes: official.nodes.map(node => node.id === 'hiragana' ? { ...node, kind: 'test.kana' } : node) };
  expect(() => withLearning(noKana, 'on', 'a', true)).toThrow('読み');
  for (const name of ['', ' a', 'a ', 'x'.repeat(65), 'a\nb']) {
    expect(validLearningTarget(name)).toBe(false);
    expect(() => withLearning(official, 'on', name, true)).toThrow('学習先の名前');
  }
  expect(validLearningTarget('x'.repeat(64))).toBe(true);
  expect(withLearning(official, 'off', '', true)).toEqual(official);
});

it('names the learning target after the configuration file by default', () => {
  expect(defaultLearningTarget('仕事用.json')).toBe('仕事用');
  expect(defaultLearningTarget(undefined)).toBe('default');
  expect(defaultLearningTarget('  .json')).toBe('default');
  expect([...defaultLearningTarget('あ'.repeat(80) + '.json')]).toHaveLength(64);
});

it('leaves learning that is routed by application to the canvas (#473)', () => {
  const on = withLearning(official, 'on', '共通', true);
  expect(routedLearning(on)).toBe(false);
  // 確定入力 → アプリで分岐 → ゲームの枝だけ学習先へ。既定の枝は何もつながず学習しない。
  const routed: Graph = {
    ...on,
    nodes: [...on.nodes, { id: 'learn-app', kind: 'route.app', version: 1, config: { routes: [{ port: 'route1', condition: 'GAME' }] } }],
    edges: [
      ...on.edges.filter(edge => edge.to.node !== 'learn-store'),
      { from: { node: 'learn-commit', port: 'out' }, to: { node: 'learn-app', port: 'in' } },
      { from: { node: 'learn-app', port: 'route1' }, to: { node: 'learn-store', port: 'in' } },
    ],
  };
  expect(routedLearning(routed)).toBe(true);
  expect(learningState(routed)).toEqual({ mode: 'on', target: '共通' });
  for (const mode of ['off', 'read', 'on'] as const) expect(() => withLearning(routed, mode, '共通', true)).toThrow(/アプリで分岐/);
});
