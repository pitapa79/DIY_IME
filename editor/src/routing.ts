import { graphRoutes, ROUTE_APP_KIND, ROUTE_DEFAULT, ROUTE_MERGE_KIND, ROUTE_PORTS } from './appConditions';
import type { Definition, Graph, GraphEdge, GraphNode, Port } from './model';

/** アプリで分岐・合流（#411）。本体の crates/runtime/src/route.rs と同じ規則。 */
export const isRouteKind = (kind: string) => kind === ROUTE_APP_KIND || kind === ROUTE_MERGE_KIND;
export const isRoutePort = (port: string) => port === ROUTE_DEFAULT || (ROUTE_PORTS as readonly string[]).includes(port);

const definition = (definitions: Definition[], node: GraphNode) => definitions.find(d => d.kind === node.kind && d.version === node.version);
const sameType = (a: Port, b: Port) => a.dataType.id === b.dataType.id && a.dataType.version === b.dataType.version && a.language === b.language && a.root === b.root;

/**
 * 分岐・合流の出力の型を、接続した上流から決める。合流の入口の型が食い違えば文字列で理由を返す。
 * 入力が未接続の分岐・合流は含めない。
 */
export function routeTypes(graph: Graph, definitions: Definition[]): Map<string, Port> | string {
  const byId = new Map(graph.nodes.map(node => [node.id, node]));
  const resolved = new Map<string, Port>();
  let pending = graph.nodes.filter(node => isRouteKind(node.kind));
  while (pending.length) {
    const waiting: GraphNode[] = [];
    next: for (const node of pending) {
      let found: Port | undefined;
      for (const edge of graph.edges.filter(edge => edge.to.node === node.id)) {
        const source = byId.get(edge.from.node);
        if (!source) continue;
        let port: Port | undefined;
        if (isRouteKind(source.kind)) {
          port = resolved.get(source.id);
          if (!port) { waiting.push(node); continue next; }
        } else port = definition(definitions, source)?.outputs.find(p => p.id === edge.from.port);
        if (!port) continue;
        if (found && !sameType(found, port)) return '合流するすべての枝は、同じ種類のデータにしてください。';
        found ??= port;
      }
      if (found) resolved.set(node.id, found);
    }
    if (waiting.length === pending.length) break;
    pending = waiting;
  }
  return resolved;
}

/** 型の推定を反映した出力ポート。 */
export function effectiveOutput(graph: Graph, definitions: Definition[], node: GraphNode, port: string): Port | undefined {
  const declared = definition(definitions, node)?.outputs.find(p => p.id === port);
  if (!declared || !isRouteKind(node.kind)) return declared;
  const types = routeTypes(graph, definitions);
  const inferred = typeof types === 'string' ? undefined : types.get(node.id);
  return inferred ? { ...inferred, id: declared.id } : declared;
}

/** グラフ全体の分岐・合流の構造の誤り。なければ null。 */
export function routeStructureError(graph: Graph): string | null {
  const apps = graph.nodes.filter(node => node.kind === ROUTE_APP_KIND);
  const merges = graph.nodes.filter(node => node.kind === ROUTE_MERGE_KIND);
  if (apps.length > 1) return '「アプリで分岐」はグラフに1つだけ置けます。';
  if (!apps.length) return merges.length ? '「合流」を使うには「アプリで分岐」が必要です。' : null;
  const configured = new Set([ROUTE_DEFAULT, ...(graphRoutes(graph) ?? []).map(route => route.port)]);
  for (const edge of graph.edges) {
    const port = edge.from.node === apps[0].id ? edge.from.port : merges.some(m => m.id === edge.to.node) ? edge.to.port : null;
    if (port && isRoutePort(port) && !configured.has(port)) return '条件を付けていない枝につながった線があります。';
  }
  if (merges.some(merge => !graph.edges.some(edge => edge.to.node === merge.id && edge.to.port === ROUTE_DEFAULT))) return '「合流」の「既定」の入口をつないでください。';
  return null;
}

/** 新しい線が分岐・合流の規則に合うか。合わなければ理由。 */
export function routeConnectionError(graph: Graph, definitions: Definition[], edge: GraphEdge): string | null {
  const source = graph.nodes.find(node => node.id === edge.from.node), target = graph.nodes.find(node => node.id === edge.to.node);
  const configured = new Set([ROUTE_DEFAULT, ...(graphRoutes(graph) ?? []).map(route => route.port)]);
  if (source?.kind === ROUTE_APP_KIND && !configured.has(edge.from.port)) return 'この枝には条件がありません。分岐の設定で条件名を付けてください。';
  if (target?.kind === ROUTE_MERGE_KIND && isRoutePort(edge.to.port) && !configured.has(edge.to.port)) return 'この入口に対応する枝には条件がありません。分岐の設定で条件名を付けてください。';
  if (target && isRouteKind(target.kind)) {
    const types = routeTypes({ ...graph, edges: [...graph.edges, edge] }, definitions);
    if (typeof types === 'string') return types;
  }
  return null;
}
