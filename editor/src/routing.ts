import { MAX_ROUTE_APPS, mergeRoute, nodeRoutes, ROUTE_APP_KIND, ROUTE_DEFAULT, ROUTE_MERGE_KIND, ROUTE_PORTS } from './appConditions';
import type { Definition, Graph, GraphEdge, GraphNode, Port } from './model';

/** アプリで分岐・合流（#411、#471）。本体の crates/runtime/src/route.rs と同じ規則。 */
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

/** 分岐ノードで条件を付けた枝（既定を含む）。分岐でなければ null。 */
export function configuredPorts(graph: Graph, id: string | null): Set<string> | null {
  const node = id === null ? undefined : graph.nodes.find(node => node.id === id && node.kind === ROUTE_APP_KIND);
  return node ? new Set([ROUTE_DEFAULT, ...nodeRoutes(node).map(route => route.port)]) : null;
}

/** 分岐 app の枝 port の出口から下流へたどれるノード。 */
function reach(graph: Graph, app: string, port: string): Set<string> {
  const found = new Set<string>();
  const pending = graph.edges.filter(edge => edge.from.node === app && edge.from.port === port).map(edge => edge.to.node);
  while (pending.length) {
    const id = pending.pop()!;
    if (id === app || found.has(id)) continue;
    found.add(id);
    graph.edges.filter(edge => edge.from.node === id).forEach(edge => pending.push(edge.to.node));
  }
  return found;
}

/** 合流の入口 port へ届く値 (source.out) が、分岐 app の枝 port の中だけから来るか。 */
function onlyFrom(graph: Graph, app: string, port: string, source: string, out: string): boolean {
  if (source === app) return out === port;
  if (!reach(graph, app, port).has(source)) return false;
  const others = new Set(graph.edges.filter(edge => edge.from.node === app && edge.from.port !== port).map(edge => edge.from.port));
  return [...others].every(other => !reach(graph, app, other).has(source));
}

/** グラフ全体の分岐・合流の構造の誤り。なければ null。 */
export function routeStructureError(graph: Graph): string | null {
  const apps = graph.nodes.filter(node => node.kind === ROUTE_APP_KIND);
  const merges = graph.nodes.filter(node => node.kind === ROUTE_MERGE_KIND);
  if (apps.length > MAX_ROUTE_APPS) return `「アプリで分岐」はグラフに${MAX_ROUTE_APPS}個まで置けます。`;
  if (!apps.length) return merges.length ? '「合流」を使うには「アプリで分岐」が必要です。' : null;
  for (const edge of graph.edges) {
    const ports = configuredPorts(graph, edge.from.node);
    if (ports && isRoutePort(edge.from.port) && !ports.has(edge.from.port)) return '条件を付けていない枝につながった線があります。';
  }
  for (const merge of merges) {
    const paired = mergeRoute(graph, merge);
    if (paired === null) return `「合流」${merge.id} が、どの「アプリで分岐」と組になるかを選んでください。`;
    const ports = configuredPorts(graph, paired);
    if (!ports) return `「合流」${merge.id} の組になる分岐 ${paired} がありません。`;
    for (const edge of graph.edges.filter(edge => edge.to.node === merge.id && isRoutePort(edge.to.port))) {
      if (!ports.has(edge.to.port)) return '条件を付けていない枝につながった線があります。';
      if (!onlyFrom(graph, paired, edge.to.port, edge.from.node, edge.from.port))
        return `「合流」${merge.id} の入口 ${edge.to.port} には、分岐 ${paired} の同じ枝の中の結果だけをつないでください。`;
    }
    if (!graph.edges.some(edge => edge.to.node === merge.id && edge.to.port === ROUTE_DEFAULT)) return '「合流」の「既定」の入口をつないでください。';
  }
  return null;
}

/** 新しい線が分岐・合流の規則に合うか。合わなければ理由。 */
export function routeConnectionError(graph: Graph, definitions: Definition[], edge: GraphEdge): string | null {
  const source = graph.nodes.find(node => node.id === edge.from.node), target = graph.nodes.find(node => node.id === edge.to.node);
  const sourcePorts = configuredPorts(graph, source?.id ?? null);
  if (sourcePorts && !sourcePorts.has(edge.from.port)) return 'この枝には条件がありません。分岐の設定で条件名を付けてください。';
  if (target?.kind === ROUTE_MERGE_KIND && isRoutePort(edge.to.port)) {
    const paired = mergeRoute(graph, target);
    const ports = configuredPorts(graph, paired);
    if (paired !== null && ports && !ports.has(edge.to.port)) return 'この入口に対応する枝には条件がありません。分岐の設定で条件名を付けてください。';
    if (paired !== null && ports && !onlyFrom({ ...graph, edges: [...graph.edges, edge] }, paired, edge.to.port, edge.from.node, edge.from.port))
      return `この入口には、分岐 ${paired} の同じ枝（${edge.to.port}）の中の結果だけをつなげます。`;
  }
  if (target && isRouteKind(target.kind)) {
    const types = routeTypes({ ...graph, edges: [...graph.edges, edge] }, definitions);
    if (typeof types === 'string') return types;
  }
  return null;
}

/** 合流 merge の入口に source をつなぐとき、組になる分岐が未設定なら、source が入っている分岐を推定する。 */
export function inferMergeRoute(graph: Graph, merge: string, source: string, out: string, port: string): string | null {
  const node = graph.nodes.find(node => node.id === merge && node.kind === ROUTE_MERGE_KIND);
  if (!node || mergeRoute(graph, node) !== null) return null;
  const candidates = graph.nodes.filter(app => app.kind === ROUTE_APP_KIND && onlyFrom(graph, app.id, port, source, out));
  return candidates.length === 1 ? candidates[0].id : null;
}
