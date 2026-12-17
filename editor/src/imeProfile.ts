import { parseGraph, type Endpoint, type Graph } from './model';

export const imeKeys = ['space', 'up', 'down', 'enter', 'escape', 'backspace'] as const;
export const imeCommands = [
  'convert', 'nextCandidate', 'previousCandidate', 'commit', 'returnToPreedit',
  'cancel', 'deleteLastGrapheme',
] as const;
export const imePhases = ['preedit', 'candidates'] as const;
export type ImeKey = typeof imeKeys[number];
export type ImeCommand = typeof imeCommands[number];
export type ImePhase = typeof imePhases[number];
export interface ImeBinding { key: ImeKey; command: ImeCommand }
export type ImeBindings = Record<ImePhase, ImeBinding[]>;
/** 版2: 確定文字列・候補の出口は、グラフ内のIME出力ノードへの接続で表す（設計思想 9）。 */
export interface ImeProfile {
  version: 2;
  graph: Graph;
  keys: ImeBindings;
}

export const IME_OUTPUT_KIND = 'ime.output';
/** IME出力（UIノード）の種類。UIの交換は出力ノードごとの交換で行う（#307）。 */
export const imeOutputKinds = [IME_OUTPUT_KIND, 'ime.output.horizontal-list', 'ime.output.segment-tree'] as const;
export type ImeOutputKind = typeof imeOutputKinds[number];
export const isImeOutputKind = (kind: string): kind is ImeOutputKind => (imeOutputKinds as readonly string[]).includes(kind);
export interface ImeOutputSources {
  kind: ImeOutputKind; text: Endpoint; candidates: Endpoint | null; preedit: Endpoint | null; segments: Endpoint | null;
  /** 候補の読み（#414）。つないだ構成だけが辞書学習の確定イベントを作る。 */
  reading: Endpoint | null;
}
export type ImeOutputResult = { ok: true; sources: ImeOutputSources } | { ok: false; message: string };

/** グラフ内の唯一のIME出力ノードにつながった出口を求める。Rust の Graph::ime_output_sources と同じ規則。 */
export function imeOutputSources(graph: Graph): ImeOutputResult {
  const nodes = graph.nodes.filter(node => isImeOutputKind(node.kind));
  if (nodes.length === 0) return { ok: false, message: 'グラフにIME出力ノードを追加してください。' };
  if (nodes.length > 1) return { ok: false, message: 'IME出力ノードは1つだけにしてください。' };
  const sources = (port: string) => graph.edges
    .filter(edge => edge.to.node === nodes[0].id && edge.to.port === port).map(edge => edge.from);
  const text = sources('text'), candidates = sources('candidates');
  const preedit = sources('preedit'), segments = sources('segments'), reading = sources('reading');
  if (preedit.length > 1 || segments.length > 1 || reading.length > 1) {
    return { ok: false, message: '入力中の表示・文節・読みには、それぞれ1つの出力だけをつないでください。' };
  }
  const kind = nodes[0].kind as ImeOutputKind;
  if (segments.length && (kind !== 'ime.output.segment-tree' || !preedit.length)) {
    return { ok: false, message: '文節をつなぐときは、入力中の表示（preedit）もつないでください。' };
  }
  if (text.length !== 1 || candidates.length > 1) {
    return { ok: false, message: 'IME出力ノードの text に確定文字列をつないでください。' };
  }
  const candidate = candidates[0] ?? null;
  if (reading.length && !candidate) {
    return { ok: false, message: '読み（reading）をつなぐときは、候補（candidates）もつないでください。' };
  }
  if (candidate && candidate.node === text[0].node && candidate.port === text[0].port) {
    return { ok: false, message: '確定文字列と候補には別の出力をつないでください。' };
  }
  return { ok: true, sources: {
    kind, text: text[0], candidates: candidate, preedit: preedit[0] ?? null, segments: segments[0] ?? null,
    reading: reading[0] ?? null,
  } };
}

/** 版1（グラフの外で出口を選んでいた形式）を、IME出力ノードを足した同じつなぎ方の版2へ変換する。 */
function upgradeVersion1(graph: Graph, text: Endpoint, candidates: Endpoint | null): Graph {
  if (graph.nodes.some(node => isImeOutputKind(node.kind))) throw Error('IME構成の版が異なります。');
  let id = 'ime-output';
  for (let index = 2; graph.nodes.some(node => node.id === id); index++) id = `ime-output-${index}`;
  return {
    version: graph.version,
    nodes: [...graph.nodes, { id, kind: IME_OUTPUT_KIND, version: 1 }],
    edges: [
      ...graph.edges,
      { from: text, to: { node: id, port: 'text' } },
      ...(candidates ? [{ from: candidates, to: { node: id, port: 'candidates' } }] : []),
    ],
  };
}

export const defaultImeBindings: ImeBindings = {
  preedit: [
    { key: 'space', command: 'convert' }, { key: 'enter', command: 'commit' },
    { key: 'escape', command: 'cancel' }, { key: 'backspace', command: 'deleteLastGrapheme' },
  ],
  candidates: [
    { key: 'space', command: 'nextCandidate' }, { key: 'up', command: 'previousCandidate' },
    { key: 'down', command: 'nextCandidate' }, { key: 'enter', command: 'commit' },
    { key: 'escape', command: 'returnToPreedit' }, { key: 'backspace', command: 'deleteLastGrapheme' },
  ],
};

export const imeCommandAllowed = (phase: ImePhase, command: ImeCommand) =>
  phase === 'candidates' || !['nextCandidate', 'previousCandidate', 'returnToPreedit'].includes(command);

function record(value: unknown, fields: readonly string[]): Record<string, unknown> {
  if (!value || typeof value !== 'object' || Array.isArray(value)
    || Object.keys(value).length !== fields.length || !fields.every(field => Object.hasOwn(value, field))) {
    throw Error('IME構成に必要な項目を確認してください。');
  }
  return value as Record<string, unknown>;
}

export function parseImeProfile(value: unknown): ImeProfile {
  const version = value && typeof value === 'object' && !Array.isArray(value)
    ? (value as Record<string, unknown>).version : undefined;
  let profile: Record<string, unknown>;
  let graph: Graph;
  if (version === 1) {
    profile = record(value, ['version', 'graph', 'text', 'candidates', 'keys']);
    const original = parseGraph(JSON.stringify(profile.graph));
    if (original.version !== 1) throw Error('IME構成の版が異なります。');
    const endpoint = (raw: unknown): Endpoint => {
      const { node, port } = record(raw, ['node', 'port']);
      if (typeof node !== 'string' || typeof port !== 'string' || !port.trim()
        || !original.nodes.some(instance => instance.id === node)) {
        throw Error('グラフ内の出力を選んでください。');
      }
      return { node, port };
    };
    const text = endpoint(profile.text);
    const candidates = profile.candidates === null ? null : endpoint(profile.candidates);
    if (candidates?.node === text.node && candidates.port === text.port) {
      throw Error('確定文字列と候補には別の出力を選んでください。');
    }
    graph = upgradeVersion1(original, text, candidates);
  } else if (version === 2) {
    profile = record(value, ['version', 'graph', 'keys']);
    graph = parseGraph(JSON.stringify(profile.graph));
  } else {
    throw Error('IME構成の版が異なります。');
  }
  const outputs = imeOutputSources(graph);
  if (!outputs.ok) throw Error(outputs.message);
  const keys = record(profile.keys, imePhases);
  const parseBindings = (phase: ImePhase): ImeBinding[] => {
    const bindings = keys[phase];
    if (!Array.isArray(bindings) || bindings.length > imeKeys.length) throw Error('キー割当が無効です。');
    const used = new Set<ImeKey>();
    return bindings.map(raw => {
      const entry = record(raw, ['key', 'command']);
      const key = imeKeys.find(value => value === entry.key);
      const command = imeCommands.find(value => value === entry.command);
      if (!key || !command || used.has(key) || !imeCommandAllowed(phase, command)) {
        throw Error('キー割当が重複しているか、この入力状態で使えません。');
      }
      used.add(key);
      return { key, command };
    });
  };
  return { version: 2, graph, keys: {
    preedit: parseBindings('preedit'), candidates: parseBindings('candidates'),
  } };
}
