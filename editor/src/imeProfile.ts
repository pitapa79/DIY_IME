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
export interface ImeProfile {
  version: 1;
  graph: Graph;
  text: Endpoint;
  candidates: Endpoint | null;
  keys: ImeBindings;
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
  const profile = record(value, ['version', 'graph', 'text', 'candidates', 'keys']);
  const graph = parseGraph(JSON.stringify(profile.graph));
  if (profile.version !== 1 || graph.version !== 1) throw Error('IME構成の版が異なります。');
  const endpoint = (raw: unknown): Endpoint => {
    const { node, port } = record(raw, ['node', 'port']);
    if (typeof node !== 'string' || typeof port !== 'string' || !port.trim()
      || !graph.nodes.some(instance => instance.id === node)) {
      throw Error('グラフ内の出力を選んでください。');
    }
    return { node, port };
  };
  const text = endpoint(profile.text);
  const candidates = profile.candidates === null ? null : endpoint(profile.candidates);
  if (candidates?.node === text.node && candidates.port === text.port) {
    throw Error('確定文字列と候補には別の出力を選んでください。');
  }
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
  return { version: 1, graph, text, candidates, keys: {
    preedit: parseBindings('preedit'), candidates: parseBindings('candidates'),
  } };
}
