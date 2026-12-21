import type { Graph, GraphEdge } from './model';

export interface DictionarySet {
  id: string;
  kind: 'dictionary.set' | 'dictionary.select';
  version: 1;
  slots: string[];
  selected?: string;
  /** Role of every slot that holds a file; used by the lattice search only (#424). */
  roles?: Record<string,Role>;
}
export type Role = 'words' | 'connection' | 'posNames' | 'list';
export const roleNames: Record<Role,string> = {words:'語彙',connection:'接続表',posNames:'品詞名',list:'単語一覧'};
export const isLattice = (node?: {kind:string;version:number}) =>
  node?.kind === 'text.dictionary-lattice' && node.version === 1;
export const isMerge = (node?: {kind:string;version:number}) =>
  node?.kind === 'experimental.dictionary-exact-merge' && node.version === 1;
export const slotNames = ['slot1','slot2','slot3','slot4'];
export const roleSlotNames = Array.from({length:16},(_,i) => 'slot'+(i+1));
export const slotsFor = (set: DictionarySet) => set.roles ? roleSlotNames : slotNames;
export const getSet = (g: Graph,id: string) => g.resourceSets?.find(s => s.id === id);
export const isResource = (g: Graph,id: string) => !!getSet(g,id) || !!g.resources?.some(r => r.id === id);
export function addSet(g: Graph, id: string, select: boolean): Graph {
  const set: DictionarySet = {
    id,kind: select ? 'dictionary.select' : 'dictionary.set',version:1,slots:slotNames.slice(0,2),
    ...(select && {selected:'slot1'}),
  };
  return {...g,version:3,resources:g.resources ?? [],resourceInputs:g.resourceInputs ?? [],
    resourceEdges:g.resourceEdges ?? [],resourceSets:[...g.resourceSets ?? [],set]};
}
// Start from the shape a Mozc dictionary needs; every role stays editable.
export function addRoleSet(g: Graph, id: string): Graph {
  const next = addSet(g,id,false);
  return {...next,resourceSets:next.resourceSets!.map(s => s.id!==id ? s :
    {...s,slots:roleSlotNames.slice(0,3),roles:{slot1:'words',slot2:'connection',slot3:'posNames'}})};
}
export function missingSlot(g: Graph) {
  if (!g.resourceSets) return;
  const connected = new Set(g.resourceEdges?.map(e => JSON.stringify([e.to.node,e.to.port])));
  for (const s of g.resourceSets) for (const port of s.slots) {
    if (!connected.has(JSON.stringify([s.id,port]))) return {node:s.id,port};
  }
}

// Resolve IDs only. Never infer support from the graph or convert a set to a path.
export function resolveSets(g: Graph, draft = false): Map<string,string[]> {
  return resolveRoleSets(g,draft).orders;
}
/** Orders, and for sets that declare roles the role of every expanded member. */
export function resolveRoleSets(g: Graph, draft = false) {
  const sets = new Map<string,DictionarySet>();
  const refs = new Map(g.resources?.map(r => [r.id,r.reference]));
  const ids = new Set([...g.nodes.map(n => n.id),...refs.keys()]);
  const sources = new Map<string,Map<string,string>>();
  if (!Array.isArray(g.resourceSets) || !g.resourceSets.length || g.resourceSets.length+ids.size>4096)
    throw Error('辞書集合を含むノード数を確認してください。');
  for (const s of g.resourceSets) {
    if (!s || typeof s.id!=='string' || !s.id.trim() || ids.has(s.id) || sets.has(s.id)) throw Error('辞書集合の ID が不正または重複しています。');
    const select = s.kind==='dictionary.select';
    if ((!select && s.kind!=='dictionary.set') || s.version!==1 ||
        Object.keys(s).some(k => !['id','version','kind','slots'].includes(k) && k!==(select ? 'selected' : 'roles')))
      throw Error('未対応の辞書集合の形式です。');
    const names = slotsFor(s);
    if (!Array.isArray(s.slots) || s.slots.length<(select?2:1) || s.slots.length>names.length ||
        new Set(s.slots).size!==s.slots.length || s.slots.some(k => !names.includes(k)))
      throw Error(`辞書集合は異なる入力枠を${names.length}個まで指定できます。選択には2個以上必要です。`);
    if (s.roles!==undefined && (!s.roles || typeof s.roles!=='object' || Array.isArray(s.roles) || !Object.keys(s.roles).length
        || Object.entries(s.roles).some(([k,r]) => !s.slots.includes(k) || !Object.hasOwn(roleNames,r))))
      throw Error('辞書集合の役割を確認してください。');
    if (select && (!s.selected || !s.slots.includes(s.selected))) throw Error('選択する入力枠がありません。');
    sets.set(s.id,s);
    sources.set(s.id,new Map());
  }
  const consumers = new Set(g.nodes.filter(n => isMerge(n) || isLattice(n)).map(n => n.id));
  const slots = new Set(g.resourceInputs?.map(i => i.node));
  const bound = new Set<string>();
  for (const e of g.resourceEdges ?? []) {
    const set = sets.get(e.to.node);
    if (!set) {
      if (sets.has(e.from.node) && consumers.has(e.to.node)
          && e.from.port === 'out' && e.to.port === 'dictionary'
          && slots.has(e.to.node) && !bound.has(e.to.node)) {
        bound.add(e.to.node);
        continue;
      }
      if (sets.has(e.from.node)) throw Error('この検索は辞書集合に対応していません。単一の辞書ファイルを接続してください。');
      continue;
    }
    const bySlot = sources.get(set.id)!;
    if (!set.slots.includes(e.to.port) || e.from.port!=='out' || bySlot.has(e.to.port)) throw Error('入力枠ごとに1本だけ接続してください。');
    const source = sets.get(e.from.node);
    if (source?.kind!=='dictionary.set' && !(set.kind==='dictionary.set' && refs.has(e.from.node)))
      throw Error('集合にはファイルか集合を、選択には集合だけを接続してください。');
    bySlot.set(e.to.port,e.from.node);
  }
  const orders = new Map<string,string[]>(), roles = new Map<string,Role[]>(), depths = new Map<string,number>(), visiting = new Set<string>();
  const encoder = new TextEncoder();
  let budget = 4194304;
  function visit(s: DictionarySet) {
    if (visiting.has(s.id)) throw Error('辞書集合が循環しています。');
    if (orders.has(s.id)) return;
    if (visiting.size>=8) throw Error('辞書集合は選択を含めて8段までです。');
    visiting.add(s.id);
    const members: string[] = [], kinds: Role[] = [], seen = new Set<string>(), choices = new Set<string>();
    let depth = 1;
    for (const slot of s.slots) {
      const source = sources.get(s.id)!.get(slot);
      if (!source) {
        if (!draft) throw Error('未接続の辞書集合入力があります。');
        continue;
      }
      const child = sets.get(source);
      if (child) {
        visit(child);
        depth = Math.max(depth,depths.get(source)!+1);
      }
      const role = s.roles?.[slot];
      if (s.kind==='dictionary.set' && (child ? !!role : !!role!==!!s.roles))
        throw Error('役割はファイルをつないだ枠すべてに付けてください。集合をつないだ枠には付けません。');
      if (s.kind==='dictionary.select') {
        if (choices.has(source)) throw Error('選択先の集合が重複しています。');
        choices.add(source);
        if (slot!==s.selected) continue;
      }
      kinds.push(...(child ? roles.get(source) ?? [] : role ? [role] : []));
      for (const id of orders.get(source) ?? [source]) {
        const ref = refs.get(id)!;
        if (seen.has(ref)) throw Error('展開した集合内で同じ辞書が重複しています。');
        seen.add(ref);
        budget -= encoder.encode(id).length;
        const limit = kinds.length ? 16 : 4;
        if (members.length>=limit || budget<0) throw Error(`展開後の辞書は${limit}個までです。構成のサイズも確認してください。`);
        members.push(id);
      }
    }
    if (kinds.length && kinds.length!==members.length)
      throw Error('役割のある集合と、役割のない集合は組み合わせられません。');
    if (depth>8) throw Error('辞書集合は選択を含めて8段までです。');
    depths.set(s.id,depth);
    orders.set(s.id,members);
    if (kinds.length) roles.set(s.id,kinds);
    visiting.delete(s.id);
  }
  for (const set of sets.values()) visit(set);
  return {orders,roles};
}

export function setConnectionError(g: Graph, edge: GraphEdge) {
  try {
    resolveSets({...g,resourceEdges:[...g.resourceEdges ?? [],edge]},true);
    return null;
  } catch (e) { return (e as Error).message; }
}
