import { expect, it } from 'vitest';
import { CHOICE_DEDUPLICATE, CHOICE_MERGE, chunks, parseTsv, personalState, toTsv, validDictionary, validReading, validSurface, withPersonal } from '../src/personalDictionary';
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
  expect(personalState(on)).toEqual({ enabled: true, dictionary: '仕事' });
  expect(into(on, 'personal', 'reading')).toEqual(['hiragana.out']);
  expect(into(on, 'personal-merge', 'a')).toEqual(['personal.out']);
  expect(into(on, 'personal-merge', 'b')).toEqual(['dictionary.out']);
  expect(into(on, 'personal-deduplicate', 'in')).toEqual(['personal-merge.out']);
  expect(into(on, 'ime', 'candidates')).toEqual(['personal-deduplicate.out']);
  expect(into(on, 'select', 'in')).toEqual(['personal-deduplicate.out']);
  expect(into(on, 'ime', 'reading')).toEqual(['hiragana.out']);
  // Turning it off restores the original wiring (the reading edge added for it stays).
  const off = withPersonal(on, false, '仕事', both);
  expect(personalState(off)).toEqual({ enabled: false, dictionary: null });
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
