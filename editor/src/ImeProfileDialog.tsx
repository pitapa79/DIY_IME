import { graphRouteApps, overlappingConditions, parseAppConditions, unresolvedConditions } from './appConditions';
import { useEffect, useRef, useState } from 'react';
import { Keyboard, X } from 'lucide-react';
import {
  defaultImeBindings, imeCommandAllowed, imeCommands, imeKeys, imeOutputSources, imePhases, parseImeProfile,
  type ImeBindings, type ImeCommand, type ImeKey, type ImePhase, type ImeProfile,
} from './imeProfile';
import { createExternalApi, type ExternalClient, type ExternalReview } from './externalApi';
import { openWhenFree } from './imeApproval';
import { groupPermissions } from './permissionGroups';
import { plainError } from './plainError';
import PermissionList from './PermissionList';
import { graphKey, label, type Definition, type Endpoint, type Graph } from './model';
import { DEFAULT_DICTIONARY, personalState, rerankTakesAdjustments, validDictionary, withPersonal, CHOICE_MERGE } from './personalDictionary';
import { withSearchBias } from './searchBias';
import { defaultLearningTarget, LEARNING_RERANK, learningState, validLearningTarget, withLearning, type LearningMode } from './learning';

const keyLabels: Record<ImeKey, string> = {
  space: 'Space', up: '↑', down: '↓', enter: 'Enter', escape: 'Esc', backspace: 'Backspace',
};
const commandLabels: Record<ImeCommand, string> = {
  convert: '変換', nextCandidate: '次の候補', previousCandidate: '前の候補', commit: '確定',
  returnToPreedit: '未確定入力に戻る', cancel: '取消', deleteLastGrapheme: '末尾を削除',
};
const phaseLabels = { preedit: '未確定入力中', candidates: '候補選択中' };
const endpointLabel = ({ node, port }: Endpoint) => `${node} / ${port}`;
const learningLabels: Record<LearningMode, string> = { off: 'オフ（学習しない）', read: '参照のみ（覚えた順に並べるが、新しく覚えない）', on: 'オン（確定した語を覚えて、次から前に出す）' };

async function requestProfile(method: 'GET' | 'PUT' | 'DELETE', profile?: ImeProfile, signal?: AbortSignal) {
  const response = await fetch('/api/ime/profile', {
    method, signal,
    ...(method === 'GET' ? {} : { headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(profile ?? {}) }),
  });
  if (!response.ok) {
    const detail = await response.json().catch(() => null) as { error?: { code?: string; message?: string } } | null;
    throw Error(detail?.error?.code === 'app-condition-unresolved' && detail.error.message ? detail.error.message : 'IMEの設定を読み書きできませんでした。');
  }
  const { profile: saved } = await response.json() as { profile: unknown };
  return saved === null ? null : parseImeProfile(saved);
}

type Step =
  | { state: 'checking' }
  | { state: 'review'; review: ExternalReview }
  | { state: 'saving' }
  | { state: 'done'; message: string }
  | { state: 'error'; message: string };

/**
 * 「IMEで使う」（#352 案A）。接続・グラフの確認・許可の保存・IME構成の保存を1つの流れにする。
 * 許可は利用者が「許可してIMEで使う」を押したときだけ保存する。確認の単位と保存内容は変えない。
 */
export default function ImeProfileDialog({ graph: edited, hasDrafts: editedDrafts, target, onClose, onUpdated, client: injected, definitions = [], filename, onGraph }: {
  graph: Graph; hasDrafts: boolean; onClose: () => void; onUpdated?: () => void; client?: ExternalClient;
  /** 辞書学習（#417）：並べ替えノードが導入済みか調べる定義、構成ごとの初期の学習先名、グラフの書き換え。 */
  definitions?: Definition[]; filename?: string; onGraph?: (graph: Graph) => void;
  /** IMEがいま使っているグラフの許可を確かめ直すとき（#352 案C）。編集中のグラフは使わない。 */
  target?: { graph: Graph; saved: boolean };
}) {
  const graph = target?.graph ?? edited, hasDrafts = target ? false : editedDrafts;
  const client = useRef(injected ?? createExternalApi()).current;
  const [saved, setSaved] = useState<ImeProfile | null | undefined>(undefined);
  const [keys, setKeys] = useState(defaultImeBindings);
  const [step, setStep] = useState<Step>({ state: 'checking' });
  const connection = useRef<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const outputs = imeOutputSources(graph);
  const learning = learningState(graph);
  const [learningMode, setLearningMode] = useState<LearningMode>(learning.mode);
  const [learningTarget, setLearningTarget] = useState(learning.target ?? defaultLearningTarget(filename));
  const [learningMessage, setLearningMessage] = useState<{ error: boolean; text: string } | null>(null);
  const [erasing, setErasing] = useState<'confirm' | 'busy' | null>(null);
  const personal = personalState(graph);
  const [personalOn, setPersonalOn] = useState(personal.enabled);
  const [personalName, setPersonalName] = useState(personal.dictionary ?? DEFAULT_DICTIONARY);
  const [personalMessage, setPersonalMessage] = useState<{ error: boolean; text: string } | null>(null);
  const mergeAvailable = definitions.some(definition => definition.kind === CHOICE_MERGE);
  const adjustable = rerankTakesAdjustments(definitions);
  useEffect(() => { setPersonalOn(personal.enabled); if (personal.dictionary) setPersonalName(personal.dictionary); }, [personal.enabled, personal.dictionary]);
  const rerankAvailable = definitions.some(definition => definition.kind === LEARNING_RERANK);
  useEffect(() => { setLearningMode(learning.mode); if (learning.target) setLearningTarget(learning.target); }, [learning.mode, learning.target]);
  const blocked = hasDrafts ? 'まだ適用していない変更があります。「設定を適用」または「JSON を適用」で確定してから、もう一度押してください。' : outputs.ok ? null : outputs.message;
  const key = graphKey(graph);
  // 使えない理由を示しているときは、確認も保存もしていないので閉じられる。
  const busy = !blocked && (step.state === 'checking' || step.state === 'saving');

  const release = async () => {
    const id = connection.current;
    connection.current = null;
    if (id) await client.close(id).catch(() => {});
  };

  useEffect(() => {
    const controller = new AbortController();
    void requestProfile('GET', undefined, controller.signal).then(profile => {
      if (controller.signal.aborted) return;
      setSaved(profile);
      if (profile) setKeys(profile.keys);
    }).catch(() => { if (!controller.signal.aborted) setSaved(null); });
    return () => controller.abort();
  }, []);

  // グラフを確かめ、足りない許可を求める。編集画面の実行欄の接続が閉じ終わるまでは少し待つ。
  useEffect(() => {
    if (blocked) return;
    let active = true;
    setStep({ state: 'checking' });
    void (async () => {
      try {
        const opened = await openWhenFree(client, () => active);
        if (!active) { await client.close(opened.connectionId).catch(() => {}); return; }
        connection.current = opened.connectionId;
        const review = await client.prepare(opened.connectionId, structuredClone(graph));
        if (active) setStep({ state: 'review', review });
      } catch (error) {
        if (active) setStep({ state: 'error', message: plainError(error instanceof Error ? error.message : String(error)) });
      }
    })();
    return () => { active = false; void release(); };
  // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, blocked, attempt]);

  useEffect(() => {
    const escape = (event: KeyboardEvent) => { if (!busy && event.key === 'Escape') onClose(); };
    document.addEventListener('keydown', escape);
    return () => document.removeEventListener('keydown', escape);
  }, [busy, onClose]);

  const updateBinding = (phase: ImePhase, bindingKey: ImeKey, command: string) => {
    const selected = imeCommands.find(value => value === command);
    setKeys(current => {
      const bindings: ImeBindings = { ...current, [phase]: current[phase].filter(entry => entry.key !== bindingKey) };
      if (selected) bindings[phase].push({ key: bindingKey, command: selected });
      return bindings;
    });
  };

  async function use() {
    if (step.state !== 'review' || !outputs.ok || !connection.current) return;
    const { review } = step;
    setStep({ state: 'saving' });
    try {
      // アプリの条件がこのPCで未登録なら、許可を求める前に止める（#411）。保存時に本体側でも確かめる。
      if (graphRouteApps(graph).length) {
        const response = await fetch('/api/app-conditions');
        if (!response.ok) throw Error('アプリの条件を読み込めませんでした。');
        const settings = parseAppConditions(await response.json());
        const unresolved = unresolvedConditions(graph, settings);
        if (unresolved.length) throw Error(`このPCでアプリが登録されていない条件があります：${unresolved.join('、')}。「アプリの条件」で登録してください。`);
        const overlap = overlappingConditions(graph, settings)[0];
        if (overlap) throw Error(`分岐 ${overlap.node} で、同じアプリが「${overlap.conditions.join('」と「')}」の両方に入っています。「アプリの条件」でどちらかから外してください。`);
      }
      if (review.missing.length) {
        const missing = await client.approve(connection.current, review, review.missing.map(request => request.id), true);
        if (missing.length) throw Error('許可を保存できませんでした。もう一度お試しください。');
      }
      await release();
      // 最初の構成（保存した構成なし）の許可だけを確かめ直すときは、構成は保存しない。
      if (!target || target.saved) setSaved(await requestProfile('PUT', { version: 2, graph, keys }));
      onUpdated?.();
      setStep({ state: 'done', message: 'IMEに反映しました。次にIMEを選び直したときから、このグラフで変換します。' });
    } catch (error) {
      setStep({ state: 'error', message: plainError(error instanceof Error ? error.message : String(error)) });
    }
  }

  async function restoreDefault() {
    setStep({ state: 'saving' });
    try {
      await release();
      setSaved(await requestProfile('DELETE'));
      setKeys(defaultImeBindings);
      onUpdated?.();
      setStep({ state: 'done', message: '次にIMEを選び直したときから、最初の構成（公式辞書での変換）に戻ります。' });
    } catch (error) {
      setStep({ state: 'error', message: plainError(error instanceof Error ? error.message : String(error)) });
    }
  }

  function applyLearning() {
    try {
      const next = withSearchBias(withLearning(graph, learningMode, learningTarget, rerankAvailable), definitions);
      onGraph?.(next);
      setLearningMessage({ error: false, text: learningMode === 'off' ? '学習をオフにしました。覚えた内容は消えていません。' : 'グラフに反映しました。必要な許可を確かめてから「IMEで使う」を押してください。' });
    } catch (error) {
      setLearningMessage({ error: true, text: error instanceof Error ? error.message : String(error) });
    }
  }

  function applyPersonal() {
    try {
      onGraph?.(withSearchBias(withPersonal(graph, personalOn, personalName, new Set(definitions.map(definition => definition.kind)), adjustable), definitions));
      setPersonalMessage({ error: false, text: personalOn ? 'グラフに反映しました。必要な許可を確かめてから「IMEで使う」を押してください。' : '個人辞書を候補に出さないようにしました。登録した語は消えていません。' });
    } catch (error) {
      setPersonalMessage({ error: true, text: error instanceof Error ? error.message : String(error) });
    }
  }

  async function eraseLearning() {
    const id = connection.current;
    if (!id || !validLearningTarget(learningTarget)) return;
    setErasing('busy');
    try {
      await client.learningErase(id, learningTarget);
      setLearningMessage({ error: false, text: `学習先「${learningTarget}」で覚えた内容を消しました。` });
    } catch (error) {
      setLearningMessage({ error: true, text: plainError(error instanceof Error ? error.message : String(error)) });
    } finally {
      setErasing(null);
    }
  }

  const review = step.state === 'review' ? step.review : null;
  const groups = review ? groupPermissions(review.missing, graph) : [];
  return <div className="modal-backdrop" onClick={busy ? undefined : onClose}>
    <section className="dialog ime-profile-dialog" role="dialog" aria-modal="true" aria-labelledby="ime-profile-title" onClick={event => event.stopPropagation()}>
      <div className="dialog-heading">
        <span className="node-icon"><Keyboard size={19} /></span><h2 id="ime-profile-title">IMEで使う</h2>
        <button className="icon-button" aria-label="閉じる" onClick={onClose} disabled={busy}><X size={18} /></button>
      </div>
      <p>{target ? 'IMEがいま使っているグラフの許可を確かめます。アップデートなどでノードの中身が変わると、確認し直しが必要になります。' : 'いま編集しているグラフで、IMEの変換を行います。'}</p>
      {blocked && <p className="field-error" role="alert">{blocked}</p>}
      {!blocked && step.state === 'checking' && <p className="field-note" role="status">グラフを確かめています…</p>}
      {review && (groups.length
        ? <PermissionList groups={groups} label="このグラフに必要な許可" intro="このグラフをIMEで使うには、次のことを許可してください。"
          note="許可は保存され、ノードの中身や文字の受け渡し方が変わったときは、もう一度確認します。" />
        : <p className="field-note">追加で必要な許可はありません。</p>)}
      {step.state === 'saving' && <p className="field-note" role="status">保存しています…</p>}
      {step.state === 'error' && <p className="field-error" role="alert">{step.message}</p>}
      {step.state === 'done' && <p className="field-note" role="status">{step.message}</p>}
      <details className="ime-profile-details">
        <summary>キー割当</summary>
        <div className="ime-binding-groups">{imePhases.map(phase => <fieldset key={phase} disabled={busy}>
          <legend>{phaseLabels[phase]}</legend>
          {imeKeys.map(bindingKey => <label key={bindingKey} className="field ime-binding">{keyLabels[bindingKey]}<select aria-label={`${phaseLabels[phase]}の ${keyLabels[bindingKey]}`} value={keys[phase].find(binding => binding.key === bindingKey)?.command ?? ''} onChange={event => updateBinding(phase, bindingKey, event.target.value)}>
            <option value="">アプリに渡す</option>
            {imeCommands.filter(command => imeCommandAllowed(phase, command)).map(command => <option key={command} value={command}>{commandLabels[command]}</option>)}
          </select></label>)}
        </fieldset>)}</div>
      </details>
      {!target && outputs.ok && <details className="ime-profile-details" open={learning.mode !== 'off'}>
        <summary>辞書学習</summary>
        <p className="field-note">候補一覧から確定した語を覚えて、同じ読みで次に変換したときに前に出します。覚えた内容はこのPCの中だけに保存し、パスワード欄などの保護された入力では学習しません。オフにしても覚えた内容は消えません。</p>
        <fieldset disabled={busy || erasing !== null}>
          <legend>学習</legend>
          {(['off', 'read', 'on'] as const).map(mode => <label key={mode} className="radio-field"><input type="radio" name="learning-mode" value={mode} checked={learningMode === mode} disabled={mode === 'read' && !rerankAvailable} onChange={() => setLearningMode(mode)} />{learningLabels[mode]}</label>)}
          <label className="field">学習先の名前<input aria-label="学習先の名前" value={learningTarget} onChange={event => setLearningTarget(event.target.value)} /><small>同じ名前にすると、ほかの構成とも同じ学習を使います。</small></label>
          {!rerankAvailable && <p className="field-note">学習で候補を並べ替えるノードが導入されていません。オンにすると覚えることはできますが、順位にはまだ反映されません。</p>}
          <button className="button" onClick={applyLearning} disabled={learningMode === learning.mode && learningTarget === (learning.target ?? learningTarget)}>グラフに反映</button>
        </fieldset>
        <div className="learning-erase">
          {erasing === 'confirm'
            ? <><p className="field-error" role="alert">学習先「{learningTarget}」で覚えた内容をすべて消します。元に戻せません。</p>
              <button className="button" onClick={() => setErasing(null)}>やめる</button>
              <button className="button danger" onClick={() => void eraseLearning()}>消す</button></>
            : <button className="button" disabled={busy || erasing !== null || !review || !validLearningTarget(learningTarget)} onClick={() => setErasing('confirm')}>学習先「{learningTarget}」の学習を消す</button>}
        </div>
        {learningMessage && <p className={learningMessage.error ? 'field-error' : 'field-note'} role={learningMessage.error ? 'alert' : 'status'}>{learningMessage.text}</p>}
      </details>}
      {!target && outputs.ok && <details className="ime-profile-details" open={personal.enabled}>
        <summary>個人辞書</summary>
        <p className="field-note">自分で登録した語を、辞書の候補より前に出します。語の登録・編集は画面上部の「個人辞書」で行います。</p>
        <fieldset disabled={busy}>
          <label className="radio-field"><input type="checkbox" checked={personalOn} disabled={!personalOn && !mergeAvailable} onChange={event => setPersonalOn(event.target.checked)} />候補に個人辞書の語を出す</label>
          <label className="field">個人辞書の名前<input aria-label="個人辞書の名前" value={personalName} onChange={event => setPersonalName(event.target.value)} /><small>同じ名前にすると、ほかの構成とも同じ個人辞書を使います。</small></label>
          {!mergeAvailable && <p className="field-note">候補を合わせる「候補統合」ノードが導入されていないため、構成に入れられません。</p>}
          {personalOn && !adjustable && <p className="field-note">「調整」（重み・出さない）は、調整を受け取れる「学習で並べ替え」ノードが導入されていないため、この構成では効きません。</p>}
          {personal.enabled && adjustable && !personal.adjusting && <p className="field-note">この構成には「調整」（重み・出さない）がまだ入っていません。「個人辞書をグラフに反映」を押すと入ります。</p>}
          <button className="button" onClick={applyPersonal} disabled={(personalOn === personal.enabled && (!personalOn || (personalName === personal.dictionary && (personal.adjusting || !adjustable)))) || (personalOn && !validDictionary(personalName))}>個人辞書をグラフに反映</button>
        </fieldset>
        {personalMessage && <p className={personalMessage.error ? 'field-error' : 'field-note'} role={personalMessage.error ? 'alert' : 'status'}>{personalMessage.text}</p>}
      </details>}
      {outputs.ok && <details className="ime-profile-details">
        <summary>出力のつなぎ方</summary>
        <p className="field-note">確定する文字・候補・入力中の表示は、グラフの「IME出力」ノードへのつなぎ方で決まります。候補の見せ方は、IME出力ノードの種類（縦一覧・横一覧・文節ツリー）で選びます。</p>
        <dl className="ime-output-summary">
          <dt>候補の表示</dt><dd>{label(outputs.sources.kind)}</dd>
          <dt>確定文字列</dt><dd>{endpointLabel(outputs.sources.text)}</dd>
          <dt>候補</dt><dd>{outputs.sources.candidates ? endpointLabel(outputs.sources.candidates) : '表示しない'}</dd>
          <dt>入力中の表示</dt><dd>{outputs.sources.preedit ? endpointLabel(outputs.sources.preedit) : '入力した文字を表示'}</dd>
          <dt>読み（学習用）</dt><dd>{outputs.sources.reading ? endpointLabel(outputs.sources.reading) : 'つながっていない（学習しない）'}</dd>
          {outputs.sources.kind === 'ime.output.segment-tree' && <><dt>文節</dt><dd>{outputs.sources.segments ? endpointLabel(outputs.sources.segments) : '表示しない'}</dd></>}
        </dl>
      </details>}
      <div className="dialog-footer">
        <button className="button" disabled={busy || saved === null} onClick={() => void restoreDefault()}>最初の構成に戻す</button>
        {step.state === 'done'
          ? <button className="button primary" onClick={onClose}>閉じる</button>
          : step.state === 'error' && !blocked
          ? <button className="button primary" onClick={() => setAttempt(value => value + 1)}>もう一度確かめる</button>
          : <button className="button primary" disabled={!review || !!blocked}
            onClick={() => void use()}>{groups.length ? '許可してIMEで使う' : 'IMEで使う'}</button>}
      </div>
    </section>
  </div>;
}
