import { expect, it } from 'vitest';
import { CHOICE_DEDUPLICATE, CHOICE_MERGE, PERSONAL_ADJUST, chunks, rerankTakesAdjustments, validWeight, parseTsv, personalState, toTsv, validDictionary, validReading, validSurface, withPersonal } from '../src/personalDictionary';
import { withLearning } from '../src/learning';
import type { Graph } from '../src/model';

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
const both = new Set([CHOICE_MERGE, CHOICE_DEDUPLICATE, 'experimental.learning-rerank']);
const into = (graph: Graph, node: string, port: string) => graph.edges.filter(edge => edge.to.node === node && edge.to.port === port).map(edge => `${edge.from.node}.${edge.from.port}`);
const sorted = (graph: Graph) => ({ nodes: [...graph.nodes].sort((a, b) => a.id.localeCompare(b.id)), edges: graph.edges.map(edge => JSON.stringify(edge)).sort() });

it('checks readings, surfaces and dictionary names like the Host (#418)', () => {
  for (const good of ['ぴたぱ', 'ゔぁー', 'あ、い。', 'abc123', 'ｗｗ']) expect(validReading(good)).toBe(true);
  for (const bad of ['', '漢字', 'カナ', 'よ み', ' よみ', 'あ'.repeat(65), 'a\tb']) expect(validReading(bad)).toBe(false);
  expect(validSurface('𠮷野家')).toBe(true);
  for (const bad of ['', ' 前', 'a\nb', 'x'.repeat(257)]) expect(validSurface(bad)).toBe(false);
  expect(validDictionary('個人')).toBe(true);
  expect(validDictionary(' 個人')).toBe(false);
});

it('writes and reads TSV, reporting duplicates and unreadable lines (#418)', () => {
  const words = [{ reading: 'ぴたぱ', surface: 'ピタパ' }, { reading: 'きょう', surface: '今日' }];
  expect(toTsv(words)).toBe('ぴたぱ\tピタパ\r\nきょう\t今日\r\n');
  expect(parseTsv(toTsv(words))).toEqual({ words, duplicates: 0, invalid: [] });
  expect(parseTsv('﻿ぴたぱ\tピタパ\n\nぴたぱ\tピタパ\n漢字\t駄目\nタブなし\n a \t b \n')).toEqual({
    words: [{ reading: 'ぴたぱ', surface: 'ピタパ' }, { reading: 'a', surface: 'b' }], duplicates: 1, invalid: [4, 5],
  });
  expect(chunks([1, 2, 3, 4, 5], 2)).toEqual([[1, 2], [3, 4], [5]]);
});

it('puts personal words in front of the dictionary candidates for every consumer (#418)', () => {
  const on = withPersonal(official, true, '仕事', both);
  expect(personalState(on)).toEqual({ enabled: true, dictionary: '仕事', adjusting: false });
  expect(into(on, 'personal', 'reading')).toEqual(['hiragana.out']);
  expect(into(on, 'personal-merge', 'a')).toEqual(['personal.out']);
  expect(into(on, 'personal-merge', 'b')).toEqual(['dictionary.out']);
  expect(into(on, 'personal-deduplicate', 'in')).toEqual(['personal-merge.out']);
  expect(into(on, 'ime', 'candidates')).toEqual(['personal-deduplicate.out']);
  expect(into(on, 'select', 'in')).toEqual(['personal-deduplicate.out']);
  expect(into(on, 'ime', 'reading')).toEqual(['hiragana.out']);
  // Turning it off restores the original wiring (the reading edge added for it stays).
  const off = withPersonal(on, false, '仕事', both);
  expect(personalState(off)).toEqual({ enabled: false, dictionary: null, adjusting: false });
  expect(sorted({ ...off, edges: off.edges.filter(edge => !(edge.to.node === 'ime' && edge.to.port === 'reading')) })).toEqual(sorted(official));
  // Applying again replaces the node instead of stacking a second one.
  const renamed = withPersonal(on, true, '個人', both);
  expect(renamed.nodes.filter(node => node.kind === 'personal.lookup')).toHaveLength(1);
  expect(personalState(renamed).dictionary).toBe('個人');
  // Without the deduplicate Node the merge feeds the consumers directly.
  expect(into(withPersonal(official, true, '個人', new Set([CHOICE_MERGE])), 'ime', 'candidates')).toEqual(['personal-merge.out']);
});

it('goes before the learning reorder so learning also counts personal words (#418)', () => {
  const learning = withLearning(official, 'on', '学習', true);
  const on = withPersonal(learning, true, '個人', both);
  expect(into(on, 'learning-rerank', 'candidates')).toEqual(['personal-deduplicate.out']);
  expect(into(on, 'learn-lookup', 'candidates')).toEqual(['personal-deduplicate.out']);
  expect(into(on, 'ime', 'candidates')).toEqual(['learning-rerank.out']);
  // Learning can still be turned off and on afterwards.
  const again = withLearning(withLearning(on, 'off', '学習', true), 'on', '学習', true);
  expect(into(again, 'learn-lookup', 'candidates')).toEqual(['personal-deduplicate.out']);
});

it('explains why personal words cannot be added (#418)', () => {
  expect(() => withPersonal(official, true, '個人', new Set())).toThrow('候補統合');
  expect(() => withPersonal(official, true, ' ', both)).toThrow('名前');
  const noCandidates = { ...official, edges: official.edges.filter(edge => edge.to.port !== 'candidates') };
  expect(() => withPersonal(noCandidates, true, '個人', both)).toThrow('candidates');
});

it('wires adjustments into the learning reorder, adding one when needed (#419)', () => {
  // No reorder yet: one is put after the merged candidates, in front of every consumer.
  const on = withPersonal(official, true, '仕事', both, true);
  expect(personalState(on)).toEqual({ enabled: true, dictionary: '仕事', adjusting: true });
  const adjust = on.nodes.find(node => node.kind === PERSONAL_ADJUST)!;
  expect(adjust).toMatchObject({ id: 'personal-adjust', config: { dictionary: '仕事' } });
  expect(into(on, 'learning-rerank', 'candidates')).toEqual(['personal-deduplicate.out']);
  expect(into(on, 'personal-adjust', 'candidates')).toEqual(['personal-deduplicate.out']);
  expect(into(on, 'personal-adjust', 'reading')).toEqual(['hiragana.out']);
  expect(into(on, 'learning-rerank', 'weights')).toEqual(['personal-adjust.weights']);
  expect(into(on, 'learning-rerank', 'suppressed')).toEqual(['personal-adjust.suppressed']);
  expect(into(on, 'ime', 'candidates')).toEqual(['learning-rerank.out']);
  expect(into(on, 'select', 'in')).toEqual(['learning-rerank.out']);
  // Applying again does not stack a second adjustment or reorder.
  const again = withPersonal(on, true, '個人', both, true);
  expect(again.nodes.filter(node => node.kind === PERSONAL_ADJUST)).toHaveLength(1);
  expect(again.nodes.filter(node => node.kind === 'experimental.learning-rerank')).toHaveLength(1);
  expect(into(again, 'learning-rerank', 'weights')).toEqual(['personal-adjust.weights']);
  expect(into(again, 'learning-rerank', 'candidates')).toEqual(['personal-deduplicate.out']);
  // Turning it off removes the adjustment node; the reorder stays and passes candidates through.
  const off = withPersonal(on, false, '仕事', both, true);
  expect(off.nodes.some(node => node.kind === PERSONAL_ADJUST)).toBe(false);
  expect(into(off, 'learning-rerank', 'weights')).toEqual([]);
  // An existing learning reorder is reused, keeping learning's own input.
  const learned = withPersonal(withLearning(official, 'on', '学習', true), true, '個人', both, true);
  expect(learned.nodes.filter(node => node.kind === 'experimental.learning-rerank')).toHaveLength(1);
  expect(into(learned, 'learning-rerank', 'learned')).toEqual(['learn-lookup.out']);
  expect(into(learned, 'personal-adjust', 'candidates')).toEqual(['personal-deduplicate.out']);
  expect(into(learned, 'learning-rerank', 'suppressed')).toEqual(['personal-adjust.suppressed']);
  // Without a reorder that takes adjustments, no adjustment node is added.
  expect(withPersonal(official, true, '個人', both, false).nodes.some(node => node.kind === PERSONAL_ADJUST)).toBe(false);
  expect(withPersonal(official, true, '個人', new Set([CHOICE_MERGE]), true).nodes.some(node => node.kind === PERSONAL_ADJUST)).toBe(false);
});

it('checks weights and whether the reorder takes adjustments (#419)', () => {
  for (const good of [-1000, 0, 1000, 5]) expect(validWeight(good)).toBe(true);
  for (const bad of [-1001, 1001, 0.5, Number.NaN]) expect(validWeight(bad)).toBe(false);
  const port = (id: string) => ({ port: { id } });
  expect(rerankTakesAdjustments([{ kind: 'experimental.learning-rerank', inputs: [port('candidates'), port('learned'), port('weights'), port('suppressed')] }])).toBe(true);
  expect(rerankTakesAdjustments([{ kind: 'experimental.learning-rerank', inputs: [port('candidates'), port('learned')] }])).toBe(false);
  expect(rerankTakesAdjustments([])).toBe(false);
});
