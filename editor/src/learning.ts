import type { Endpoint, Graph, GraphEdge, GraphNode } from './model';
import { imeOutputSources } from './imeProfile';

/**
 * 辞書学習のオン・オフ（#417）。学習はグラフのノードで表す（設計思想 §9）。
 * - オフ：学習ノードを置かない（照会も保存もしない）。
 * - 参照のみ：学習の照会と並べ替えだけ（保存しない）。
 * - オン：照会・並べ替えと、確定入力 → 学習先。
 * 規則は本体の learning_wiring と同じ（確定入力は1つ、学習先の上流に確定入力、変換の上流に確定入力を入れない）。
 */
export type LearningMode = 'off' | 'read' | 'on';
export const LEARN_COMMIT = 'learn.commit', LEARN_STORE = 'learn.store', LEARN_LOOKUP = 'learn.lookup';
/** 並べ替えは DIY_IME_node の処理ノード（#416）。導入されていなければ照会は順位に反映できない。 */
export const LEARNING_RERANK = 'experimental.learning-rerank';
const LEARN_KINDS = [LEARN_COMMIT, LEARN_STORE, LEARN_LOOKUP];
const READING_KINDS = ['text.romaji-to-hiragana', 'e2e.romaji-to-hiragana'];

/** 本体の valid_target と同じ：1〜64文字、前後に空白なし、制御文字なし。 */
export function validLearningTarget(target: string) {
  const count = [...target].length;
  return count >= 1 && count <= 64 && target.trim() === target && !/[\p{Cc}]/u.test(target);
}

/** 構成ごとの初期の学習先名：ファイル名（拡張子なし）。使えない名前なら「default」。 */
export function defaultLearningTarget(filename?: string) {
  const base = [...(filename ?? '').replace(/\.json$/i, '').replace(/[\p{Cc}]/gu, '').trim()].slice(0, 64).join('').trim();
  return validLearningTarget(base) ? base : 'default';
}

const targetOf = (node: GraphNode | undefined) => {
  const config = node?.config as { target?: unknown } | undefined;
  return typeof config?.target === 'string' ? config.target : null;
};

export interface LearningState { mode: LearningMode; target: string | null }
export function learningState(graph: Graph): LearningState {
  const store = graph.nodes.find(node => node.kind === LEARN_STORE);
  const lookup = graph.nodes.find(node => node.kind === LEARN_LOOKUP);
  const commit = graph.nodes.some(node => node.kind === LEARN_COMMIT);
  if (commit && store) return { mode: 'on', target: targetOf(store) };
  if (lookup) return { mode: 'read', target: targetOf(lookup) };
  return { mode: 'off', target: targetOf(store) };
}

function uniqueId(graph: Graph, used: Set<string>, base: string) {
  let id = base;
  for (let index = 2; graph.nodes.some(node => node.id === id) || used.has(id); index++) id = `${base}-${index}`;
  used.add(id);
  return id;
}
const same = (a: Endpoint, b: Endpoint) => a.node === b.node && a.port === b.port;

/** 読みの出口：IME出力の reading。つながっていなければ、ひらがな変換が1つだけならその出力。 */
export function readingSource(graph: Graph, connected: Endpoint | null): { source: Endpoint; added: boolean } | null {
  if (connected) return { source: connected, added: false };
  const kana = graph.nodes.filter(node => READING_KINDS.includes(node.kind));
  return kana.length === 1 ? { source: { node: kana[0].id, port: 'out' }, added: true } : null;
}

/** 学習先をアプリで分岐しているか（#473）：学習先の上流に「アプリで分岐」がある。 */
export function routedLearning(graph: Graph) {
  const kinds = new Map(graph.nodes.map(node => [node.id, node.kind]));
  const seen = new Set<string>();
  const stack = graph.nodes.filter(node => node.kind === LEARN_STORE).map(node => node.id);
  while (stack.length) {
    const id = stack.pop()!;
    if (seen.has(id)) continue;
    seen.add(id);
    if (kinds.get(id) === 'route.app') return true;
    stack.push(...graph.edges.filter(edge => edge.to.node === id).map(edge => edge.from.node));
  }
  return false;
}

/**
 * 学習の状態を変えたグラフを返す。使えないときは理由を Error で投げる。
 * 学習ノードは毎回作り直す。並べ替えノードは残す（学習の照会がないときは候補をそのまま通す）。
 */
export function withLearning(original: Graph, mode: LearningMode, target: string, rerankAvailable: boolean): Graph {
  // 作り直すと分岐のつなぎが消えるので、分岐した学習はグラフで直接変えてもらう。
  if (routedLearning(original)) throw Error('学習先をアプリで分岐しています。学習の切り替えはグラフで直接行ってください（ここで切り替えると分岐のつなぎが消えます）。');
  if (mode !== 'off' && !validLearningTarget(target)) throw Error('学習先の名前は1〜64文字で、前後に空白を入れないでください。');
  const removed = new Set(original.nodes.filter(node => LEARN_KINDS.includes(node.kind)).map(node => node.id));
  let graph: Graph = {
    ...original,
    nodes: original.nodes.filter(node => !removed.has(node.id)),
    edges: original.edges.filter(edge => !removed.has(edge.from.node) && !removed.has(edge.to.node)),
  };
  if (mode === 'off') return graph;
  const outputs = imeOutputSources(graph);
  if (!outputs.ok) throw Error(outputs.message);
  const ime = graph.nodes.find(node => node.kind === outputs.sources.kind)!;
  let candidates = outputs.sources.candidates;
  if (!candidates) throw Error('学習するには、IME出力の候補（candidates）をつないでください。');
  const reading = readingSource(graph, outputs.sources.reading);
  if (!reading) throw Error('学習するには、IME出力の読み（reading）にひらがなの出力をつないでください。');
  if (mode === 'read' && !rerankAvailable) throw Error('「参照のみ」には、学習で候補を並べ替えるノードの導入が必要です。');
  const used = new Set<string>(), nodes: GraphNode[] = [], edges: GraphEdge[] = [];
  if (reading.added) edges.push({ from: reading.source, to: { node: ime.id, port: 'reading' } });
  if (rerankAvailable) {
    // 候補の出口が並べ替えでなければ、並べ替えを挟み、候補を使う後段（候補選択など）もすべて並べ替えの後ろにする。
    const current = graph.nodes.find(node => node.id === candidates!.node);
    if (current?.kind !== LEARNING_RERANK) {
      const source = candidates;
      const rerank = uniqueId(graph, used, 'learning-rerank');
      const out = { node: rerank, port: 'out' };
      nodes.push({ id: rerank, kind: LEARNING_RERANK, version: 1 });
      graph = { ...graph, edges: graph.edges.map(edge => same(edge.from, source) ? { ...edge, from: out } : edge) };
      edges.push({ from: source, to: { node: rerank, port: 'candidates' } });
      candidates = out;
    }
    const rerankId = candidates.node;
    const rerankInput = graph.edges.find(edge => edge.to.node === rerankId && edge.to.port === 'candidates')?.from
      ?? edges.find(edge => edge.to.node === rerankId && edge.to.port === 'candidates')!.from;
    graph = { ...graph, edges: graph.edges.filter(edge => !(edge.to.node === rerankId && edge.to.port === 'learned')) };
    const lookup = uniqueId(graph, used, 'learn-lookup');
    nodes.push({ id: lookup, kind: LEARN_LOOKUP, version: 1, config: { target } });
    edges.push(
      { from: rerankInput, to: { node: lookup, port: 'candidates' } },
      { from: reading.source, to: { node: lookup, port: 'reading' } },
      { from: { node: lookup, port: 'out' }, to: { node: rerankId, port: 'learned' } },
    );
  }
  if (mode === 'on') {
    const commit = uniqueId(graph, used, 'learn-commit'), store = uniqueId(graph, used, 'learn-store');
    nodes.push({ id: commit, kind: LEARN_COMMIT, version: 1 }, { id: store, kind: LEARN_STORE, version: 1, config: { target } });
    edges.push({ from: { node: commit, port: 'out' }, to: { node: store, port: 'in' } });
  }
  return { ...graph, nodes: [...graph.nodes, ...nodes], edges: [...graph.edges, ...edges] };
}
