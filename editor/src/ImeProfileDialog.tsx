import { useEffect, useState } from 'react';
import { SlidersHorizontal, X } from 'lucide-react';
import {
  defaultImeBindings, imeCommandAllowed, imeCommands, imeKeys, imeOutputSources, imePhases, parseImeProfile,
  type ImeBindings, type ImeCommand, type ImeKey, type ImePhase, type ImeProfile,
} from './imeProfile';
import { label, type Endpoint, type Graph } from './model';

const keyLabels: Record<ImeKey, string> = {
  space: 'Space', up: '↑', down: '↓', enter: 'Enter', escape: 'Esc', backspace: 'Backspace',
};
const commandLabels: Record<ImeCommand, string> = {
  convert: '変換', nextCandidate: '次の候補', previousCandidate: '前の候補', commit: '確定',
  returnToPreedit: '未確定入力に戻る', cancel: '取消', deleteLastGrapheme: '末尾を削除',
};
const phaseLabels = { preedit: '未確定入力中', candidates: '候補選択中' };
const endpointLabel = ({ node, port }: Endpoint) => `${node} / ${port}`;

async function requestProfile(method: 'GET' | 'PUT' | 'DELETE', profile?: ImeProfile, signal?: AbortSignal) {
  const response = await fetch('/api/ime/profile', {
    method, signal,
    ...(method === 'GET' ? {} : { headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(profile ?? {}) }),
  });
  if (!response.ok) throw Error('IME構成の読み書きに失敗しました。');
  const { profile: saved } = await response.json() as { profile: unknown };
  return saved === null ? null : parseImeProfile(saved);
}

export default function ImeProfileDialog({ graph, hasDrafts, onClose, onUpdated }: {
  graph: Graph; hasDrafts: boolean; onClose: () => void; onUpdated?: () => void;
}) {
  const [saved, setSaved] = useState<ImeProfile | null | undefined>(undefined);
  const [keys, setKeys] = useState(defaultImeBindings);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');

  useEffect(() => {
    const controller = new AbortController();
    void requestProfile('GET', undefined, controller.signal).then(profile => {
      if (controller.signal.aborted) return;
      setSaved(profile);
      if (profile) setKeys(profile.keys);
    }).catch(error => { if (!controller.signal.aborted) setError(error.message); })
      .finally(() => { if (!controller.signal.aborted) setBusy(false); });
    return () => controller.abort();
  }, []);

  useEffect(() => {
    const escape = (event: KeyboardEvent) => { if (!busy && event.key === 'Escape') onClose(); };
    document.addEventListener('keydown', escape);
    return () => document.removeEventListener('keydown', escape);
  }, [busy, onClose]);

  // 出口はグラフ上のIME出力ノードへのつなぎで決まる（設計思想 9）。この画面では選ばない。
  const outputs = imeOutputSources(graph);
  const savedOutputs = saved ? imeOutputSources(saved.graph) : undefined;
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
        setKeys(defaultImeBindings);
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
      <p className="field-note">確定文字列・候補・入力中の表示は、グラフの「IME出力」ノードへの接続で指定します。候補の見せ方は、IME出力ノードの種類（縦一覧・横一覧・文節ツリー）を交換して選びます。</p>
      {savedOutputs?.ok && <p className="field-note">保存済みの確定出力　{endpointLabel(savedOutputs.sources.text)}</p>}
      {outputs.ok
        ? <dl className="ime-output-summary">
          <dt>候補の表示</dt><dd>{label(outputs.sources.kind)}</dd>
          <dt>確定文字列</dt><dd>{endpointLabel(outputs.sources.text)}</dd>
          <dt>候補</dt><dd>{outputs.sources.candidates ? endpointLabel(outputs.sources.candidates) : '表示しない'}</dd>
          <dt>入力中の表示</dt><dd>{outputs.sources.preedit ? endpointLabel(outputs.sources.preedit) : '入力した文字を表示'}</dd>
          {outputs.sources.kind === 'ime.output.segment-tree' && <><dt>文節</dt><dd>{outputs.sources.segments ? endpointLabel(outputs.sources.segments) : '表示しない'}</dd></>}
        </dl>
        : <p className="field-error" role="alert">{outputs.message}</p>}
      <div className="ime-binding-groups">{imePhases.map(phase => <fieldset key={phase} disabled={busy}>
        <legend>{phaseLabels[phase]}</legend>
        {imeKeys.map(key => <label key={key} className="field ime-binding">{keyLabels[key]}<select aria-label={`${phaseLabels[phase]}の ${keyLabels[key]}`} value={keys[phase].find(binding => binding.key === key)?.command ?? ''} onChange={event => updateBinding(phase, key, event.target.value)}>
          <option value="">アプリに渡す</option>
          {imeCommands.filter(command => imeCommandAllowed(phase, command)).map(command => <option key={command} value={command}>{commandLabels[command]}</option>)}
        </select></label>)}
      </fieldset>)}</div>
      {hasDrafts && <p className="field-note">IME構成を保存する前に、編集中の変更をグラフに適用してください。</p>}
      {error && <p className="field-error" role="alert">{error}</p>}
      {notice && <p className="field-note" role="status">{notice}</p>}
      <div className="dialog-footer">
        <button className="button" disabled={busy || saved === null} onClick={() => void write('DELETE')}>既定に戻す</button>
        <button className="button primary" disabled={busy || hasDrafts || !outputs.ok}
          onClick={() => outputs.ok && void write('PUT', { version: 2, graph, keys })}>IME用に保存</button>
      </div>
    </section>
  </div>;
}
