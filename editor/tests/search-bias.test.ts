import { expect, it } from 'vitest';
import { withLearning } from '../src/learning';
import { withPersonal } from '../src/personalDictionary';
import { latticeTakesBias, withSearchBias } from '../src/searchBias';
import { imeOutputSources } from '../src/imeProfile';
import type { Graph } from '../src/model';

// 一文まるごと変換の構成：かな → 一文まるごと変換 → 候補選択 → 文字列化。
const lattice: Graph = {
  version: 1,
  nodes: [
    { id: 'input', kind: 'input.text', version: 1 }, { id: 'hiragana', kind: 'text.romaji-to-hiragana', version: 1 },
    { id: 'dictionary', kind: 'text.dictionary-lattice', version: 1 }, { id: 'select', kind: 'text.select-candidates', version: 1 },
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
const port = (id: string) => ({ port: { id } });
const biasable = [{ kind: 'text.dictionary-lattice', inputs: ['in', 'learned', 'weights', 'suppressed'].map(port) }];
const older = [{ kind: 'text.dictionary-lattice', inputs: ['in'].map(port) }];
const available = new Set(['experimental.choice-merge', 'experimental.choice-deduplicate', 'experimental.learning-rerank']);
const into = (graph: Graph, node: string, p: string) => graph.edges.filter(edge => edge.to.node === node && edge.to.port === p).map(edge => `${edge.from.node}.${edge.from.port}`);

it('feeds learning and manual weights into the search and keeps only hidden words after it (#425)', () => {
  expect(latticeTakesBias(biasable)).toBe(true);
  expect(latticeTakesBias(older)).toBe(false);
  const learned = withSearchBias(withLearning(lattice, 'on', '仕事', true), biasable);
  const both = withSearchBias(withPersonal(learned, true, '個人', available, true), biasable);
  const bias = both.nodes.find(node => node.kind === 'search.bias')!;
  expect(bias).toMatchObject({ id: 'search-bias', config: { target: '仕事', dictionary: '個人' } });
  expect(into(both, 'search-bias', 'reading')).toEqual(['hiragana.out']);
  expect(into(both, 'dictionary', 'learned')).toEqual(['search-bias.learned']);
  expect(into(both, 'dictionary', 'weights')).toEqual(['search-bias.weights']);
  expect(into(both, 'dictionary', 'suppressed')).toEqual(['search-bias.suppressed']);
  // 後ろの並べ替えには、学習の回数と手動の重みを渡さない。出さない語は残す。
  expect(into(both, 'learning-rerank', 'learned')).toEqual([]);
  expect(into(both, 'learning-rerank', 'weights')).toEqual([]);
  expect(into(both, 'learning-rerank', 'suppressed')).toEqual(['personal-adjust.suppressed']);
  // 学習の状態を表すノードは残る。
  expect(both.nodes.some(node => node.kind === 'learn.lookup')).toBe(true);
  expect(imeOutputSources(both).ok).toBe(true);
  // 何度かけても補正は1つ。
  const again = withSearchBias(both, biasable);
  expect(again.nodes.filter(node => node.kind === 'search.bias')).toHaveLength(1);
  expect(again.edges.length).toBe(both.edges.length);
});

it('uses only what is on and leaves other graphs alone', () => {
  // 学習だけ：補正は学習先だけを読み、手動の重み・出さない語の入力はつながない。
  const learned = withSearchBias(withLearning(lattice, 'read', 'a', true), biasable);
  expect(learned.nodes.find(node => node.kind === 'search.bias')?.config).toEqual({ target: 'a' });
  expect(into(learned, 'dictionary', 'learned')).toEqual(['search-bias.learned']);
  expect(into(learned, 'dictionary', 'weights')).toEqual([]);
  // 学習をオフにすると補正も消える。
  const off = withSearchBias(withLearning(learned, 'off', 'a', true), biasable);
  expect(off.nodes.some(node => node.kind === 'search.bias')).toBe(false);
  expect(off.edges.some(edge => edge.to.node === 'dictionary' && edge.to.port !== 'in')).toBe(false);
  // 補正を受け取れない版の一文まるごと変換・ほかの辞書では今までどおり（並べ替えで学習を使う）。
  const plain = withSearchBias(withLearning(lattice, 'on', 'a', true), older);
  expect(plain.nodes.some(node => node.kind === 'search.bias')).toBe(false);
  expect(into(plain, 'learning-rerank', 'learned')).toEqual(['learn-lookup.out']);
  const exact: Graph = { ...lattice, nodes: lattice.nodes.map(node => node.id === 'dictionary' ? { ...node, kind: 'text.dictionary-exact' } : node) };
  const exactOn = withSearchBias(withLearning(exact, 'on', 'a', true), biasable);
  expect(into(exactOn, 'learning-rerank', 'learned')).toEqual(['learn-lookup.out']);
});
