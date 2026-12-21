import { isLattice, isMerge, getSet, missingSlot, resolveRoleSets, resolveSets } from './dictionarySets';
import type { Definition, Endpoint, Graph, GraphEdge, GraphNode, Port } from './model';

export interface DictionaryFile { id: string; kind: 'dictionary.file'; version: 1; reference: string }
export interface Wiring { resources: DictionaryFile[]; resourceInputs: Endpoint[]; resourceEdges: GraphEdge[] }
export const isSearch = (node: Pick<GraphNode,"kind"|"version">) => node.kind === 'text.dictionary-exact' && node.version === 1;
export function isSetSearch(node?: GraphNode): boolean {
  return !!node && isMerge(node) && !!shape(node.config,['search']) && (node.config as {search:unknown}).search === 'exact';
}
export function addSetSearch(g: Graph, id: string): Graph {
  check(g.version === 3 && !allNodes(g).some(n=>n.id===id), '先に辞書集合を追加してください。');
  const node = {id,kind:'experimental.dictionary-exact-merge',version:1,config:{search:'exact'}};
  return {...g,nodes:[...g.nodes,node],resourceInputs:[...g.resourceInputs!,{node:id,port:'dictionary'}]};
}
export const wired = (g: Graph, id: string) => !!g.resourceInputs?.some(i => i.node === id);
export const allNodes = (g: Graph): GraphNode[] => [...g.nodes, ...g.resources ?? [],...g.resourceSets ?? []];
export const allEdges = (g: Graph) => [...g.edges, ...g.resourceEdges ?? []];
export const isFile = (g: Graph, id: string) => !!g.resources?.some(r => r.id === id);
export function missing(g: Graph) {
  const slot = missingSlot(g);
  if (slot || !g.resourceInputs?.length) return slot;
  try {
    const bindings = dictionaryBindings(g);
    latticeBindings(g);
    return g.resourceInputs.find(i => !bindings.has(i.node) && !g.resourceEdges?.some(e => e.to.node === i.node));
  } catch {
    return g.resourceInputs.find(i => {
      const node = g.nodes.find(n => n.id === i.node);
      return isMerge(node) || isLattice(node);
    }) ?? g.resourceInputs[0];
  }
}

/** Files one lattice search reads, in set order. Roles must be complete. */
export function latticeBindings(g: Graph) {
  const result = new Map<string,string[]>();
  if (g.version !== 3) return result;
  const {orders,roles} = resolveRoleSets(g);
  for (const edge of g.resourceEdges ?? []) {
    if (!isLattice(g.nodes.find(n => n.id === edge.to.node))) continue;
    const kinds = roles.get(edge.from.node) ?? [];
    const count = (role: string) => kinds.filter(k => k === role).length;
    check(count('words') > 0 && count('connection') === 1 && count('posNames') === 1,
      '一文まるごと変換には、役割を付けた集合（語彙を1つ以上、接続表と品詞名を1つずつ）が必要です。');
    check(!result.has(edge.to.node),'辞書入力は1本だけ接続してください。');
    result.set(edge.to.node,orders.get(edge.from.node)!);
  }
  return result;
}

// Independently verify every Host binding, including the inputs supplied by a group.
export function dictionaryBindings(g: Graph, orders = g.version === 3 ? resolveSets(g) : new Map<string,string[]>()) {
  const result = new Map<string,string>();
  const roles = g.version === 3 ? resolveRoleSets(g).roles : new Map();
  const nodes = new Map(g.nodes.map(n => [n.id,n]));
  const slots = new Set(g.resourceInputs?.map(i => i.node));
  const used = new Set(allNodes(g).map(n=>n.id));
  let edgeCount = g.edges.length + (g.resourceEdges?.length ?? 0);
  const incoming = new Map<string,GraphEdge[]>(), outgoing = new Map<string,number>();
  for (const edge of g.edges) {
    if (!incoming.has(edge.to.node)) incoming.set(edge.to.node,[]);
    incoming.get(edge.to.node)!.push(edge);
    outgoing.set(edge.from.node,(outgoing.get(edge.from.node) ?? 0)+1);
  }
  const add = (id:string,file:string) => {
    const node = nodes.get(id);
    check(slots.has(id) && !result.has(id) && node && isSearch(node), '完全一致検索の辞書入力が不足または重複しています。');
    result.set(id,file);
  };
  for (const edge of g.resourceEdges ?? []) {
    if (orders.has(edge.to.node)) continue;
    const order = orders.get(edge.from.node);
    if (!order) { add(edge.to.node,edge.from.node); continue; }
    if (isLattice(nodes.get(edge.to.node))) continue; // latticeBindings
    check(!roles.has(edge.from.node),'役割を付けた集合は、一文まるごと変換だけに接続できます。');
    const edges = incoming.get(edge.to.node) ?? [];
    if (isSetSearch(nodes.get(edge.to.node))) {
      check(edges.length===1 && edges[0].to.port==='in','集合の完全一致検索に読みを1本接続してください。');
      check(order.length>=1 && order.length<=4,'現在は1〜4辞書に対応しています。');
      edgeCount+=2*order.length-1;
      check(used.size+order.length<=4096 && edgeCount<=16384,
        '展開後のノード・接続数が上限を超えています。');
      order.forEach((file,index)=>{
        const id = edge.to.node+'__exact_'+'abcd'[index];
        check(!used.has(id),'自動で追加する検索のIDが重複します。');
        used.add(id);
        result.set(id,file);
      });
      continue;
    }
    check(isMerge(nodes.get(edge.to.node)) && edges.length === order.length, '辞書数と検索の分岐数を合わせてください。');
    let query:string | undefined;
    order.forEach((file,i) => {
      const source = edges.find(e => e.to.port === 'abcd'[i])?.from;
      check(source && source.port === 'out' && outgoing.get(source.node) === 1, '辞書ごとに独立した検索結果を a から順に接続してください。');
      const inputs = incoming.get(source.node) ?? [];
      const key = JSON.stringify([inputs[0]?.from.node,inputs[0]?.from.port]);
      check(inputs.length === 1 && inputs[0].to.port === 'in' && (!query || key === query), '各検索に同じ読みを接続してください。');
      query = key;
      add(source.node,file);
    });
  }
  return result;
}
export function validReference(path: unknown): path is string {
  return typeof path === 'string' && new TextEncoder().encode(path).length <= 4096
    && !/[\p{Cc}\p{Cs}\\:<>"|?*]/u.test(path)
    && path.split('/').every(p => p && !/[. ]$/.test(p) && !/^(CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|(?:COM|LPT)[1-9¹²³])(?:\.|$)/i.test(p));
}
function check(ok: unknown, why: string): asserts ok {
  if (!ok) throw Error(why);
}
function shape(v: unknown, names: string[]) {
  return v && typeof v === 'object' && !Array.isArray(v) && Object.keys(v).length === names.length && names.every(k => Object.hasOwn(v,k));
}

// After JSON.parse has checked syntax, scan key tokens before accepting a v2 document.
export function uniqueKeys(text: string) {
  const stack: Set<string>[] = [];
  for (const [token] of text.matchAll(/"(?:\\.|[^"\\])*"\s*:?|[{}]/g)) {
    if (token === '{') stack.push(new Set());
    else if (token === '}') stack.pop();
    else if (token.endsWith(':')) {
      const key = JSON.parse(token.slice(0,-1)), keys = stack.at(-1)!;
      check(!keys.has(key), 'JSON のキーが重複しています。');
      keys.add(key);
    }
  }
}
export function validateResources(g: Graph, text: string, draft: boolean) {
  uniqueKeys(text);
  const {resources, resourceInputs, resourceEdges} = g;
  check(Array.isArray(resources) && Array.isArray(resourceInputs) && Array.isArray(resourceEdges), '辞書の宣言・入力・配線の配列が必要です。');
  check(g.nodes.length + resources.length <= 4096 && g.edges.length + resourceEdges.length <= 16384
    && resourceInputs.length <= g.nodes.length && new TextEncoder().encode(text).length <= 4194304, 'グラフの上限を超えています。');
  const nodes = new Map(g.nodes.map(n => [n.id,n])), files = new Set<string>(), slots = new Set<string>();
  for (const r of resources) {
    check(shape(r,['id','kind','version','reference']) && r.kind === 'dictionary.file' && r.version === 1
      && typeof r.id === 'string' && r.id.trim() && !nodes.has(r.id) && !files.has(r.id), '辞書の形式・版・ID の重複を確認してください。');
    check(validReference(r.reference), '辞書は有効な相対パスで指定してください。');
    files.add(r.id);
  }
  for (const slot of resourceInputs) {
    check(shape(slot,['node','port']) && slot.port === 'dictionary' && !slots.has(slot.node), '辞書入力の形式・重複を確認してください。');
    const n = nodes.get(slot.node);
    check(n && (isSearch(n) || (g.version === 3 && (isMerge(n) || isLattice(n)))) && (n.config === undefined || isSetSearch(n)), '完全一致検索 v1 の辞書入力には旧設定を併用できません。');
    slots.add(slot.node);
  }
  for (const e of resourceEdges) {
    check(shape(e,['from','to']) && shape(e.from,['node','port']) && shape(e.to,['node','port']), '辞書の接続先を確認してください。');
  }
  for (const node of g.nodes.filter(isSetSearch)) {
    check(g.version===3 && slots.has(node.id),'集合の完全一致検索には辞書集合の入力が必要です。');
  }
  const sets = g.version === 3 ? resolveSets(g,draft) : new Map();
  for (const e of resourceEdges) {
    if (sets.has(e.to.node)) continue;
    const takesSet = isMerge(nodes.get(e.to.node)) || isLattice(nodes.get(e.to.node));
    check((sets.has(e.from.node) ? takesSet : files.has(e.from.node) && !takesSet) && e.from.port === 'out' && e.to.port === 'dictionary' && slots.delete(e.to.node),
      '辞書出力から対応する辞書入力へ1本だけ接続してください。');
  }
  if (!draft) for (const id of [...dictionaryBindings(g,sets).keys(),...latticeBindings(g).keys()]) slots.delete(id);
  check(draft || !slots.size, '未接続の辞書入力があります。');
  const count = new Map(g.nodes.map(n => [n.id,0])), next = new Map(g.nodes.map(n => [n.id,[] as string[]]));
  for (const e of g.edges) {
    check(!(wired(g,e.to.node) && e.to.port === 'dictionary'), '処理出力を辞書入力には接続できません。');
    next.get(e.from.node)!.push(e.to.node);
    count.set(e.to.node,count.get(e.to.node)!+1);
  }
  const queue = [...count.keys()].filter(id => !count.get(id));
  for (const id of queue) for (const to of next.get(id)!) {
    count.set(to,count.get(to)!-1);
    if (!count.get(to)) queue.push(to);
  }
  check(queue.length === nodes.size, '循環する接続があります。');
}

// Presentation-only ports. Never pass these definitions to the execution client.
export function displayDefinition(g: Graph, defs: Definition[], node: GraphNode): Definition | undefined {
  const d = defs.find(x => x.kind === node.kind && x.version === node.version);
  const port: Port = {id:'dictionary',dataType:{id:'dictionary.file',version:1},language:null,root:'any'};
  const set = getSet(g,node.id);
  if (set) {
    const setPort = {...port,dataType:{id:'dictionary.set',version:1}};
    return {kind:set.kind,version:1,configSchema:{},defaultConfig:{},
      inputs:set.slots.map(id => ({port:{...setPort,id},required:true})),outputs:[{...setPort,id:'out'}]};
  }
  if (isFile(g,node.id)) return {kind:'dictionary.file',version:1,inputs:[],outputs:[{...port,id:'out'}],defaultConfig:{},configSchema:{}};
  if (d && isSetSearch(node) && wired(g,node.id)) {
    const input = defs.find(isSearch)?.inputs.find(i=>i.port.id==='in');
    return {...d,inputs:[...(input?[input]:[]),{port:{...port,dataType:{id:'dictionary.set',version:1}},required:true}]};
  }
  if (d && wired(g,node.id)) return {...d, inputs:[...d.inputs,{port:isMerge(node) || isLattice(node) ? {...port,dataType:{id:'dictionary.set',version:1}} : port,required:true}]};
  return d;
}
function upgrade(g: Graph): Graph & Wiring {
  return {...g, version:g.version===3 ? 3 : 2, resources:g.resources ?? [], resourceInputs:g.resourceInputs ?? [], resourceEdges:g.resourceEdges ?? []};
}
export function addFile(g: Graph, id: string, reference: string): Graph {
  check(validReference(reference) && !allNodes(g).some(n => n.id === id), '辞書の相対パスとIDを確認してください。');
  return {...upgrade(g),resources:[...g.resources ?? [],{id,kind:'dictionary.file',version:1,reference}]};
}
export function useSlot(g: Graph, id: string, fileId?: string): Graph {
  const node = g.nodes.find(n => n.id === id);
  check(node && (isSearch(node) || (!fileId && g.version===3 && (isMerge(node) || isLattice(node)))) && !wired(g,id) && !g.edges.some(e => e.to.node === id && e.to.port === 'dictionary'), '完全一致検索 v1 を選んでください。');
  const slot = {node:id,port:'dictionary'};
  const next = upgrade(g);
  next.nodes = g.nodes.map(n => n.id === id ? {id,kind:n.kind,version:n.version} : n);
  next.resourceInputs = [...next.resourceInputs,slot];
  if (!fileId) return next;
  const config = node.config as {path?:unknown};
  check(shape(config,['path']) && validReference(config.path), '相対パスだけを明示した設定を移行できます。');
  next.resourceEdges = [...next.resourceEdges,{from:{node:fileId,port:'out'},to:slot}];
  return addFile(next,fileId,config.path);
}
// Called only after the Host has reviewed this exact document.
export function expand(g: Graph): Graph {
  if (g.version===3) throw Error('辞書集合は旧形式に展開できません。');
  validateResources(g,JSON.stringify(g),false);
  const refs = new Map(g.resources!.map(r => [r.id,r.reference]));
  const paths = new Map(g.resourceEdges!.map(e => [e.to.node,refs.get(e.from.node)!]));
  check(new Set(g.resourceEdges!.map(e => e.from.node)).size === refs.size, '未使用の辞書は旧形式に保存できません。');
  return {version:1,edges:g.edges,nodes:g.nodes.map(n => paths.has(n.id) ? {...n,config:{path:paths.get(n.id)}} : n)};
}
