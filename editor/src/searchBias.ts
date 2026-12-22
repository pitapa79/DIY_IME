import type { Graph, GraphEdge, GraphNode } from './model';
import { LEARN_LOOKUP, LEARNING_RERANK } from './learning';
import { PERSONAL_ADJUST } from './personalDictionary';

/**
 * 探索中の補正（#425）。辞書が「一文まるごと変換」（text.dictionary-lattice）で、そのノードが補正の
 * 入力（learned・weights・suppressed）を受け取れるとき、学習と個人辞書の調整を探索の中で使うつなぎ方にする。
 * - 読み（一文まるごと変換の入力）→「探索用の補正」(search.bias) → 一文まるごと変換の learned・weights・suppressed。
 * - 二重に効かせない（本体の check_double_application と同じ規則）：並べ替えノードには学習の回数（learned）と
 *   手動の重み（weights）をつながない。出さない語（suppressed）は何度かけても同じなので、並べ替えにも残す。
 * - 学習も個人辞書の調整もなければ、補正を置かない。
 * 「学習」「個人辞書」の書き換えのあとに毎回かける。補正のノードは毎回作り直す。
 */
export const SEARCH_BIAS = 'search.bias';
export const LATTICE = 'text.dictionary-lattice';
const BIAS_PORTS = ['learned', 'weights', 'suppressed'];

type Definition = { kind: string; inputs?: { port: { id: string } }[] };
export function latticeTakesBias(definitions: Definition[]) {
  const ports = definitions.find(definition => definition.kind === LATTICE)?.inputs?.map(input => input.port.id) ?? [];
  return BIAS_PORTS.every(port => ports.includes(port));
}

const configOf = (node: GraphNode, key: string) => {
  const value = (node.config as Record<string, unknown> | undefined)?.[key];
  return typeof value === 'string' ? value : null;
};

export function withSearchBias(original: Graph, definitions: Definition[]): Graph {
  const old = new Set(original.nodes.filter(node => node.kind === SEARCH_BIAS).map(node => node.id));
  let graph: Graph = {
    ...original,
    nodes: original.nodes.filter(node => !old.has(node.id)),
    edges: original.edges.filter(edge => !old.has(edge.from.node) && !old.has(edge.to.node)),
  };
  const lattices = graph.nodes.filter(node => node.kind === LATTICE);
  if (!lattices.length || !latticeTakesBias(definitions)) return graph;
  const lookup = graph.nodes.find(node => node.kind === LEARN_LOOKUP);
  const adjust = graph.nodes.find(node => node.kind === PERSONAL_ADJUST);
  const target = lookup ? configOf(lookup, 'target') : null;
  const dictionary = adjust ? configOf(adjust, 'dictionary') : null;
  if (!target && !dictionary) return graph;
  const reranks = new Set(graph.nodes.filter(node => node.kind === LEARNING_RERANK).map(node => node.id));
  // 探索で使う分は、並べ替えでは使わない（出さない語は残す）。
  graph = {
    ...graph,
    edges: graph.edges.filter(edge => !(reranks.has(edge.to.node)
      && ((target && edge.from.node === lookup!.id && edge.to.port === 'learned')
        || (dictionary && edge.from.node === adjust!.id && edge.to.port === 'weights')))),
  };
  // 学習の照会と個人辞書の調整のノードは残す（学習・個人辞書の状態は、これらのノードで表すため）。
  // 出口が並べ替えにつながっていなければ、本体の検査では二重に数えない。
  const nodes: GraphNode[] = [], edges: GraphEdge[] = [];
  lattices.forEach((lattice, index) => {
    const reading = graph.edges.find(edge => edge.to.node === lattice.id && edge.to.port === 'in')?.from;
    if (!reading) return;
    graph = { ...graph, edges: graph.edges.filter(edge => !(edge.to.node === lattice.id && BIAS_PORTS.includes(edge.to.port))) };
    let id = index ? `search-bias-${index + 1}` : 'search-bias';
    for (let n = 2; graph.nodes.some(node => node.id === id) || nodes.some(node => node.id === id); n++) id = `search-bias-${index + 1}-${n}`;
    nodes.push({ id, kind: SEARCH_BIAS, version: 1, config: { ...(target && { target }), ...(dictionary && { dictionary }) } });
    edges.push({ from: reading, to: { node: id, port: 'reading' } });
    if (target) edges.push({ from: { node: id, port: 'learned' }, to: { node: lattice.id, port: 'learned' } });
    if (dictionary) edges.push(
      { from: { node: id, port: 'weights' }, to: { node: lattice.id, port: 'weights' } },
      { from: { node: id, port: 'suppressed' }, to: { node: lattice.id, port: 'suppressed' } },
    );
  });
  return { ...graph, nodes: [...graph.nodes, ...nodes], edges: [...graph.edges, ...edges] };
}
