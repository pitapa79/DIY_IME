import { useEffect, useState } from 'react';
import { SlidersHorizontal, X } from 'lucide-react';
import {
  defaultImeBindings, imeCommandAllowed, imeCommands, imeKeys, imePhases, parseImeProfile,
  type ImeBindings, type ImeCommand, type ImeKey, type ImePhase, type ImeProfile,
} from './imeProfile';
import { definitionFor, graphKey, type Definition, type Endpoint, type Graph } from './model';

const keyLabels: Record<ImeKey, string> = {
  space: 'Space', up: '↑', down: '↓', enter: 'Enter', escape: 'Esc', backspace: 'Backspace',
};
const commandLabels: Record<ImeCommand, string> = {
  convert: '変換', nextCandidate: '次の候補', previousCandidate: '前の候補', commit: '確定',
  returnToPreedit: '未確定入力に戻る', cancel: '取消', deleteLastGrapheme: '末尾を削除',
};
const phaseLabels = { preedit: '未確定入力中', candidates: '候補選択中' };
const endpointKey = ({ node, port }: Endpoint) => JSON.stringify([node, port]);

async function requestProfile(method: 'GET' | 'PUT' | 'DELETE', profile?: ImeProfile, signal?: AbortSignal) {
  const response = await fetch('/api/ime/profile', {
    method, signal,
    ...(method === 'GET' ? {} : { headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(profile ?? {}) }),
  });
  if (!response.ok) throw Error('IME構成の読み書きに失敗しました。');
  const { profile: saved } = await response.json() as { profile: unknown };
  return saved === null ? null : parseImeProfile(saved);
}

export default function ImeProfileDialog({ graph, definitions, hasDrafts, onClose, onUpdated }: {
  graph: Graph; definitions: Definition[]; hasDrafts: boolean; onClose: () => void; onUpdated?: () => void;
}) {
  const [saved, setSaved] = useState<ImeProfile | null | undefined>(undefined);
  const [text, setText] = useState('');
  const [candidates, setCandidates] = useState('');
  const [keys, setKeys] = useState(defaultImeBindings);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const graphIdentity = graphKey(graph);

  useEffect(() => {
    const controller = new AbortController();
    void requestProfile('GET', undefined, controller.signal).then(profile => {
      if (controller.signal.aborted) return;
      setSaved(profile);
      if (profile && graphKey(profile.graph) === graphIdentity) {
        setText(endpointKey(profile.text));
        setCandidates(profile.candidates ? endpointKey(profile.candidates) : '');
        setKeys(profile.keys);
      }
    }).catch(error => { if (!controller.signal.aborted) setError(error.message); })
      .finally(() => { if (!controller.signal.aborted) setBusy(false); });
    return () => controller.abort();
  }, [graphIdentity]);

  useEffect(() => {
    const escape = (event: KeyboardEvent) => { if (!busy && event.key === 'Escape') onClose(); };
    document.addEventListener('keydown', escape);
    return () => document.removeEventListener('keydown', escape);
  }, [busy, onClose]);

  const outputs = graph.nodes.flatMap(node => (definitionFor(definitions, node)?.outputs ?? []).map(port => ({
    endpoint: { node: node.id, port: port.id }, root: port.root,
  })));
  const textOutputs = outputs.filter(({ root }) => root === 'text' || root === 'any');
  const candidateOutputs = outputs.filter(({ root }) => root === 'choice' || root === 'any');
  const textEndpoint = textOutputs.find(({ endpoint }) => endpointKey(endpoint) === text)?.endpoint;
  const candidateEndpoint = candidateOutputs.find(({ endpoint }) => endpointKey(endpoint) === candidates)?.endpoint;
  const duplicateOutput = text !== '' && text === candidates;
  const updateBinding = (phase: ImePhase, key: ImeKey, command: string) => {
    const selected = imeCommands.find(value => value === command);
    setKeys(current => {
      const bindings: ImeBindings = { ...current, [phase]: current[phase].filter(entry => entry.key !== key) };
      if (selected) bindings[phase].push({ key, command: selected });
      return bindings;
    });
  };

  async function write(method: 'PUT' | 'DELETE', profile?: ImeProfile) {
    setBusy(true); setError(''); setNotice('');
    try {
      setSaved(await requestProfile(method, profile));
      if (method === 'DELETE') {
        setKeys(defaultImeBindings); setText(''); setCandidates('');
      }
      onUpdated?.();
      setNotice(method === 'PUT' ? 'IME構成を保存しました。' : '次回のIME選択から既定の構成を使います。');
    } catch (error) {
      setError(error instanceof Error ? error.message : 'IME構成の読み書きに失敗しました。');
    } finally {
      setBusy(false);
    }
  }

  return <div className="modal-backdrop" onClick={busy ? undefined : onClose}>
    <section className="dialog ime-profile-dialog" role="dialog" aria-modal="true" aria-labelledby="ime-profile-title" onClick={event => event.stopPropagation()}>
      <div className="dialog-heading">
        <span className="node-icon"><SlidersHorizontal size={19} /></span><h2 id="ime-profile-title">IME構成</h2>
        <button className="icon-button" aria-label="閉じる" onClick={onClose} disabled={busy}><X size={18} /></button>
      </div>
      <p>保存と既定への復帰では、Editorの実行Hostを終了します。次にIMEを選び直したとき、構成と保存済みのNode同意を使います。</p>
      {saved && <p className="field-note">保存済みの確定出力　{saved.text.node} / {saved.text.port}</p>}
      <label className="field">確定文字列の出力<select value={text} disabled={busy} onChange={event => setText(event.target.value)}>
        <option value="">出力を選択</option>
        {textOutputs.map(({ endpoint }) => <option key={endpointKey(endpoint)} value={endpointKey(endpoint)}>{endpoint.node} / {endpoint.port}</option>)}
      </select></label>
      <label className="field">候補の出力<select value={candidates} disabled={busy} onChange={event => setCandidates(event.target.value)}>
        <option value="">候補を表示しない</option>
        {candidateOutputs.map(({ endpoint }) => <option key={endpointKey(endpoint)} value={endpointKey(endpoint)}>{endpoint.node} / {endpoint.port}</option>)}
      </select></label>
      <div className="ime-binding-groups">{imePhases.map(phase => <fieldset key={phase} disabled={busy}>
        <legend>{phaseLabels[phase]}</legend>
        {imeKeys.map(key => <label key={key} className="field ime-binding">{keyLabels[key]}<select aria-label={`${phaseLabels[phase]}の ${keyLabels[key]}`} value={keys[phase].find(binding => binding.key === key)?.command ?? ''} onChange={event => updateBinding(phase, key, event.target.value)}>
          <option value="">アプリに渡す</option>
          {imeCommands.filter(command => imeCommandAllowed(phase, command)).map(command => <option key={command} value={command}>{commandLabels[command]}</option>)}
        </select></label>)}
      </fieldset>)}</div>
      {hasDrafts && <p className="field-note">IME構成を保存する前に、編集中の変更をグラフに適用してください。</p>}
      {duplicateOutput && <p className="field-error" role="alert">確定文字列と候補には別の出力を選んでください。</p>}
      {error && <p className="field-error" role="alert">{error}</p>}
      {notice && <p className="field-note" role="status">{notice}</p>}
      <div className="dialog-footer">
        <button className="button" disabled={busy || saved === null} onClick={() => void write('DELETE')}>既定に戻す</button>
        <button className="button primary" disabled={busy || hasDrafts || !textEndpoint || duplicateOutput || (!!candidates && !candidateEndpoint)}
          onClick={() => textEndpoint && void write('PUT', { version: 1, graph, text: textEndpoint, candidates: candidateEndpoint ?? null, keys })}>IME用に保存</button>
      </div>
    </section>
  </div>;
}
