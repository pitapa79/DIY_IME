import type { Endpoint, Graph, GraphEdge, GraphNode } from './model';
import { imeOutputSources } from './imeProfile';
import { LEARNING_RERANK, readingSource } from './learning';
import type { PersonalWord } from './externalApi';

/**
 * 個人辞書（#418）。登録・編集はエディタの「個人辞書」画面、変換で使うのはグラフの
 * 「個人辞書」ノード（personal.lookup）。規則は本体（learning/personal.rs）と同じ。
 */
export const PERSONAL_LOOKUP = 'personal.lookup';
/** 個人辞書の調整（#419）：今の候補のうち、重みのある語と「出さない」語を返す。適用は並べ替えノード。 */
export const PERSONAL_ADJUST = 'personal.adjust';
/** 重みの範囲（本体と同じ）。 */
export const MIN_WEIGHT = -1000, MAX_WEIGHT = 1000;
export const MAX_ADJUSTMENTS = 50_000;
export const CHOICE_MERGE = 'experimental.choice-merge';
export const CHOICE_DEDUPLICATE = 'experimental.choice-deduplicate';
export const DEFAULT_DICTIONARY = '個人';
export const MAX_WORDS = 50_000;
/** 1回の登録・削除・読み込みで送る語の数（本体の上限と同じ）。 */
export const EDIT_CHUNK = 1000;
const MERGE_ID = 'personal-merge', DEDUPE_ID = 'personal-deduplicate';

/** 辞書の名前：学習先と同じく1〜64文字、前後に空白なし、制御文字なし。 */
export function validDictionary(name: string) {
  const count = [...name].length;
  return count >= 1 && count <= 64 && name.trim() === name && !/[\p{Cc}]/u.test(name);
}

/** 読み：1〜64文字のひらがな（長音・句読点、英数字・記号も可）。漢字・カタカナ・空白は不可。 */
export function validReading(reading: string) {
  const count = [...reading].length;
  return count >= 1 && count <= 64 && /^[ぁ-ゟー・、。「」〜!-~！-～]+$/u.test(reading);
}

/** 表記：1〜256（UTF-16）、前後に空白なし、制御文字なし。 */
export function validSurface(surface: string) {
  return surface.length >= 1 && surface.length <= 256 && surface.trim() === surface && !/[\p{Cc}]/u.test(surface);
}

export function wordProblem(word: PersonalWord): string | null {
  if (!validReading(word.reading)) return '読みは1〜64文字のひらがなで入力してください（漢字・カタカナ・空白は使えません）。';
  if (!validSurface(word.surface)) return '表記は1〜256文字で入力してください（改行などは使えません）。';
  return null;
}

/** 書き出し：1行に「読み<TAB>表記」。 */
export function toTsv(words: PersonalWord[]) {
  return words.map(word => `${word.reading}\t${word.surface}\r\n`).join('');
}

export interface ParsedTsv {
  words: PersonalWord[];
  /** ファイルの中で2回目以降に出てきた同じ語の数。 */
  duplicates: number;
  /** 読めなかった行の番号（1から）。 */
  invalid: number[];
}

/** 読み込み：空行は飛ばす。各行の前後の空白は除き、タブ1つで読みと表記に分ける。 */
export function parseTsv(text: string): ParsedTsv {
  const words: PersonalWord[] = [], invalid: number[] = [], seen = new Set<string>();
  let duplicates = 0;
  text.replace(/^﻿/, '').split(/\r?\n/).forEach((line, index) => {
    if (!line.trim()) return;
    const parts = line.split('\t');
    const word = parts.length === 2 ? { reading: parts[0].trim(), surface: parts[1].trim() } : null;
    if (!word || wordProblem(word)) { invalid.push(index + 1); return; }
    const key = `${word.reading}\t${word.surface}`;
    if (seen.has(key)) { duplicates++; return; }
    seen.add(key);
    words.push(word);
  });
  return { words, duplicates, invalid };
}

export function chunks<T>(items: T[], size = EDIT_CHUNK): T[][] {
  const parts: T[][] = [];
  for (let index = 0; index < items.length; index += size) parts.push(items.slice(index, index + size));
  return parts;
}

/** 並べ替えノードが調整（weights・suppressed）を受け取れるか（0.2.1 から）。 */
export function rerankTakesAdjustments(definitions: { kind: string; inputs?: { port: { id: string } }[] }[]) {
  const ports = definitions.find(definition => definition.kind === LEARNING_RERANK)?.inputs?.map(input => input.port.id) ?? [];
  return ports.includes('weights') && ports.includes('suppressed');
}

/** 重み：-1000〜1000 の整数。 */
export function validWeight(weight: number) {
  return Number.isInteger(weight) && weight >= MIN_WEIGHT && weight <= MAX_WEIGHT;
}

export interface PersonalState { enabled: boolean; dictionary: string | null; adjusting: boolean }
export function personalState(graph: Graph): PersonalState {
  const node = graph.nodes.find(candidate => candidate.kind === PERSONAL_LOOKUP);
  const config = node?.config as { dictionary?: unknown } | undefined;
  return {
    enabled: !!node,
    dictionary: typeof config?.dictionary === 'string' ? config.dictionary : node ? DEFAULT_DICTIONARY : null,
    adjusting: graph.nodes.some(candidate => candidate.kind === PERSONAL_ADJUST),
  };
}

const same = (a: Endpoint, b: Endpoint) => a.node === b.node && a.port === b.port;
function uniqueId(graph: Graph, used: Set<string>, base: string) {
  let id = base;
  for (let index = 2; graph.nodes.some(node => node.id === id) || used.has(id); index++) id = `${base}-${index}`;
  used.add(id);
  return id;
}

/** 前に入れた個人辞書ノードと、その統合・重複除去を外し、辞書の候補を元の後段へつなぎ直す。 */
function withoutPersonal(original: Graph): Graph {
  let graph = original;
  const personal = new Set(graph.nodes.filter(node => node.kind === PERSONAL_LOOKUP || node.kind === PERSONAL_ADJUST).map(node => node.id));
  for (const merge of graph.nodes.filter(node => node.kind === CHOICE_MERGE && node.id.startsWith(MERGE_ID))) {
    const fromPersonal = graph.edges.some(edge => edge.to.node === merge.id && edge.to.port === 'a' && personal.has(edge.from.node));
    if (!fromPersonal) continue;
    const dictionary = graph.edges.find(edge => edge.to.node === merge.id && edge.to.port === 'b')?.from;
    const dedupe = graph.nodes.find(node => node.kind === CHOICE_DEDUPLICATE && node.id.startsWith(DEDUPE_ID)
      && graph.edges.some(edge => edge.from.node === merge.id && edge.to.node === node.id));
    const helpers = new Set([merge.id, ...(dedupe ? [dedupe.id] : [])]);
    const last = { node: dedupe?.id ?? merge.id, port: 'out' };
    graph = {
      ...graph,
      nodes: graph.nodes.filter(node => !helpers.has(node.id)),
      edges: graph.edges.flatMap(edge => {
        if (same(edge.from, last) && !helpers.has(edge.to.node)) return dictionary ? [{ ...edge, from: dictionary }] : [];
        return helpers.has(edge.from.node) || helpers.has(edge.to.node) ? [] : [edge];
      }),
    };
  }
  return {
    ...graph,
    nodes: graph.nodes.filter(node => !personal.has(node.id)),
    edges: graph.edges.filter(edge => !personal.has(edge.from.node) && !personal.has(edge.to.node)),
  };
}

/**
 * 個人辞書を候補に出す・出さないグラフを返す。使えないときは理由を Error で投げる。
 * 出すとき：読み → 個人辞書、[個人辞書, 辞書の候補] → 候補統合（→ 重複除去）→ 元の後段。
 * 個人辞書の語を辞書の候補より前に置く。学習の並べ替えがあれば、その前に入れる（学習は個人辞書の語も数える）。
 * `adjustable`（並べ替えノードが調整を受け取れる）なら、調整（#419）も入れる：合わせた候補と読み → 調整 →
 * 並べ替えの weights・suppressed。並べ替えがなければ挟む。優先は 出さない ＞ 重み ＞ 学習（並べ替えノードが適用）。
 */
export function withPersonal(original: Graph, enabled: boolean, dictionary: string, available: Set<string>, adjustable = false): Graph {
  if (enabled && !validDictionary(dictionary)) throw Error('個人辞書の名前は1〜64文字で、前後に空白を入れないでください。');
  let graph = withoutPersonal(original);
  if (!enabled) return graph;
  if (!available.has(CHOICE_MERGE)) throw Error('候補を合わせる「候補統合」ノードが導入されていません。');
  const outputs = imeOutputSources(graph);
  if (!outputs.ok) throw Error(outputs.message);
  const ime = graph.nodes.find(node => node.kind === outputs.sources.kind)!;
  let candidates = outputs.sources.candidates;
  if (!candidates) throw Error('個人辞書を使うには、IME出力の候補（candidates）をつないでください。');
  const candidateNode = graph.nodes.find(node => node.id === candidates!.node);
  if (candidateNode?.kind === LEARNING_RERANK) {
    candidates = graph.edges.find(edge => edge.to.node === candidateNode.id && edge.to.port === 'candidates')?.from ?? null;
    if (!candidates) throw Error('学習の並べ替えノードに候補がつながっていません。');
  }
  const source = candidates;
  const reading = readingSource(graph, outputs.sources.reading);
  if (!reading) throw Error('個人辞書を使うには、IME出力の読み（reading）にひらがなの出力をつないでください。');
  const used = new Set<string>(), nodes: GraphNode[] = [], edges: GraphEdge[] = [];
  if (reading.added) edges.push({ from: reading.source, to: { node: ime.id, port: 'reading' } });
  const personal = uniqueId(graph, used, 'personal');
  const merge = uniqueId(graph, used, MERGE_ID);
  nodes.push({ id: personal, kind: PERSONAL_LOOKUP, version: 1, config: { dictionary } }, { id: merge, kind: CHOICE_MERGE, version: 1 });
  let last: Endpoint = { node: merge, port: 'out' };
  if (available.has(CHOICE_DEDUPLICATE)) {
    const dedupe = uniqueId(graph, used, DEDUPE_ID);
    nodes.push({ id: dedupe, kind: CHOICE_DEDUPLICATE, version: 1 });
    edges.push({ from: last, to: { node: dedupe, port: 'in' } });
    last = { node: dedupe, port: 'out' };
  }
  graph = { ...graph, edges: graph.edges.map(edge => same(edge.from, source) ? { ...edge, from: last } : edge) };
  edges.push(
    { from: reading.source, to: { node: personal, port: 'reading' } },
    { from: { node: personal, port: 'out' }, to: { node: merge, port: 'a' } },
    { from: source, to: { node: merge, port: 'b' } },
  );
  if (adjustable && available.has(LEARNING_RERANK)) {
    let rerank = candidateNode?.kind === LEARNING_RERANK ? candidateNode.id : null;
    if (!rerank) {
      // 並べ替えを挟み、合わせた候補を使う後段（候補選択・IME出力など）をすべてその後ろにする。
      rerank = uniqueId(graph, used, 'learning-rerank');
      const out = { node: rerank, port: 'out' }, merged = last;
      nodes.push({ id: rerank, kind: LEARNING_RERANK, version: 1 });
      graph = { ...graph, edges: graph.edges.map(edge => same(edge.from, merged) ? { ...edge, from: out } : edge) };
      edges.push({ from: merged, to: { node: rerank, port: 'candidates' } });
    }
    const target = rerank;
    graph = { ...graph, edges: graph.edges.filter(edge => !(edge.to.node === target && (edge.to.port === 'weights' || edge.to.port === 'suppressed'))) };
    const adjust = uniqueId(graph, used, 'personal-adjust');
    nodes.push({ id: adjust, kind: PERSONAL_ADJUST, version: 1, config: { dictionary } });
    edges.push(
      { from: last, to: { node: adjust, port: 'candidates' } },
      { from: reading.source, to: { node: adjust, port: 'reading' } },
      { from: { node: adjust, port: 'weights' }, to: { node: target, port: 'weights' } },
      { from: { node: adjust, port: 'suppressed' }, to: { node: target, port: 'suppressed' } },
    );
  }
  return { ...graph, nodes: [...graph.nodes, ...nodes], edges: [...graph.edges, ...edges] };
}
