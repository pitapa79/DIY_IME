import { useEffect, useState } from 'react';
import { HOST_CONFIG_CHANGED } from './imeApproval';
import { plainError } from './plainError';

/** 登録済みのローカル推論モデル（#310）。モデルは利用者が入手し、PCの外へは送らない。 */
export interface InferenceModel { sha256: string; profile: string; name: string; bytes: number; note: string }

const hash = (value: unknown): value is string => typeof value === 'string' && /^[a-f0-9]{64}$/.test(value);
function model(value: unknown): InferenceModel {
  const record = value as Record<string, unknown>;
  if (!record || typeof record !== 'object' || Object.keys(record).sort().join() !== 'bytes,name,note,profile,sha256'
    || !hash(record.sha256) || record.profile !== 'zenz' || typeof record.name !== 'string' || typeof record.note !== 'string'
    || !Number.isSafeInteger(record.bytes)) throw Error('モデルの一覧を確認できません。');
  return record as unknown as InferenceModel;
}
async function request(path: string, init?: RequestInit) {
  const response = await fetch(path, init);
  const body = await response.json().catch(() => ({}));
  if (!response.ok || body?.ok === false) throw Error(plainError(body?.error?.message ?? 'モデルの操作に失敗しました。'));
  // モデルの管理（/api/node-packages/models）は他の導入操作と同じく { ok, data } で返す。
  return body?.ok === true && 'data' in body ? body.data : body;
}
export async function listModels(): Promise<InferenceModel[]> {
  const body = await request('/api/node-packages/models');
  if (!Array.isArray(body?.models)) throw Error('モデルの一覧を確認できません。');
  return body.models.map(model);
}
export async function registerModel(file: Blob, note: string): Promise<InferenceModel> {
  const body = await request('/api/node-packages/models', {
    method: 'POST', body: file,
    headers: { 'Content-Type': 'application/octet-stream', 'X-Model-Note': encodeURIComponent(note) },
  });
  return model(body?.model);
}
export async function removeModel(sha256: string) {
  await request('/api/node-packages/models/remove', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ sha256 }) });
}
/** LLM変換に使うモデル（settings.json の inference）。 */
export async function selectedModel(): Promise<string | null> {
  const body = await request('/api/inference/selection');
  if (!(body?.model === null || hash(body?.model))) throw Error('LLM変換の設定を確認できません。');
  return body.model;
}
export async function selectModel(model: string | null) {
  await request('/api/inference/selection', { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ model }) });
  window.dispatchEvent(new Event(HOST_CONFIG_CHANGED));
}
const USE_HINT = 'LLM変換ノードを置いたグラフで「IMEで使う」を押すと、IMEで使えます。';
const size = (bytes: number) => bytes >= 1024 * 1024 ? `${(bytes / 1024 / 1024).toFixed(1)} MB` : `${Math.ceil(bytes / 1024)} KB`;

export default function InferenceModels() {
  const [models, setModels] = useState<InferenceModel[]>();
  const [selected, setSelected] = useState<string | null>(null);
  const [file, setFile] = useState<File>();
  const [note, setNote] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [notice, setNotice] = useState<string>();
  const refresh = () => Promise.all([listModels(), selectedModel().catch(() => null)])
    .then(([models, model]) => { setModels(models); setSelected(model); })
    .catch(error => setError(error.message));
  useEffect(() => { void refresh(); }, []);
  async function act(action: () => Promise<string>) {
    setBusy(true); setError(undefined); setNotice(undefined);
    try { setNotice(await action()); await refresh(); } catch (error) { setError((error as Error).message); } finally { setBusy(false); }
  }
  return <section className="inference-models" aria-labelledby="inference-models-title">
    <h3 id="inference-models-title">推論モデル</h3>
    <p className="field-note">LLM変換に使うモデル（zenz など）を登録します。モデルは自分で入手したものを選んでください。登録したモデルはこのPCの中だけで使い、外部へは送りません。入手元とライセンスは覚え書きに残せます。</p>
    {models && (models.length === 0 ? <p className="muted">登録されたモデルはありません。</p> : <ul className="package-list">
      {models.map(m => <li key={m.sha256}>
        <strong>{m.name}</strong><span>{size(m.bytes)}</span>{m.note && <span>{m.note}</span>}
        {selected === m.sha256
          ? <><span className="status-chip">LLM変換に使用中</span><button className="button small" disabled={busy} onClick={() => void act(async () => { await selectModel(null); return 'LLM変換を使わない設定にしました。IMEは次に選び直したときから反映されます。'; })}>使うのをやめる</button></>
          : <button className="button small" disabled={busy} onClick={() => void act(async () => { await selectModel(m.sha256); return `「${m.name}」をLLM変換に使います。${USE_HINT}`; })}>LLM変換に使う</button>}
        <button className="button small" disabled={busy} onClick={() => {
          if (window.confirm(`モデル「${m.name}」の登録を解除し、管理フォルダー内の複製を削除します。`)) void act(async () => { await removeModel(m.sha256); return 'モデルの登録を解除しました。'; });
        }}>登録を解除</button>
        <code>{m.sha256}</code>
      </li>)}
    </ul>)}
    <div className="package-actions">
      <label className="field">モデルファイル（.gguf）<input type="file" accept=".gguf" disabled={busy} onChange={event => setFile(event.target.files?.[0])} /></label>
      <label className="field">覚え書き（入手元・ライセンス）<input type="text" maxLength={200} value={note} disabled={busy} onChange={event => setNote(event.target.value)} /></label>
      <button className="button primary" disabled={busy || !file} onClick={() => file && void act(async () => {
        const registered = await registerModel(file, note);
        setFile(undefined); setNote('');
        // 使うモデルがまだなければ、登録したモデルをそのまま使う（#352 案D）。
        if (selected === null) {
          await selectModel(registered.sha256);
          return `モデル「${registered.name}」を登録し、LLM変換に使う設定にしました。${USE_HINT}`;
        }
        return `モデル「${registered.name}」を登録しました。`;
      })}>{busy ? '処理中…' : 'モデルを登録'}</button>
    </div>
    {error && <p className="field-error" role="alert">{error}</p>}
    {notice && <p className="field-note" role="status">{notice}</p>}
  </section>;
}
