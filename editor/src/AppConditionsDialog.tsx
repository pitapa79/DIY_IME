import { useEffect, useRef, useState } from 'react';
import { appLabel, emptyConditions, parseAppConditions, validCondition, type AppConditions } from './appConditions';
import type { Graph } from './model';
import { graphRouteApps, overlappingConditions } from './appConditions';


interface Target { id: string; kind: 'exe' | 'app'; name: string; lastUsed: string }

async function request<T>(path: string, method: string, body?: unknown): Promise<T> {
  const response = await fetch(path, { method, ...(body === undefined ? {} : { headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) }) });
  const value = await response.json().catch(() => null) as { error?: { message?: string } } | null;
  if (!response.ok) throw Error(value?.error?.message ?? '設定を読み書きできませんでした。');
  return value as T;
}

/**
 * アプリの条件（#411）。条件名と、IMEを使ったことのあるアプリの対応を、このPCだけに登録する。
 * IMEを使ったアプリの記録（#410）の一覧と削除もここで行う。
 */
export default function AppConditionsDialog({ graph, onClose }: { graph: Graph; onClose: () => void }) {
  const [settings, setSettings] = useState<AppConditions>(emptyConditions());
  const [targets, setTargets] = useState<Target[]>([]);
  const [name, setName] = useState('');
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState<string>(), [notice, setNotice] = useState<string>();
  const alive = useRef(true);
  const run = async (action: () => Promise<void>) => {
    setBusy(true); setError(undefined); setNotice(undefined);
    try { await action(); } catch (cause) { if (alive.current) setError(cause instanceof Error ? cause.message : '処理できませんでした。'); }
    finally { if (alive.current) setBusy(false); }
  };
  const load = () => run(async () => {
    const [loaded, recorded] = await Promise.all([request<AppConditions>('/api/app-conditions', 'GET'), request<{ targets: Target[] }>('/api/input-targets', 'GET')]);
    if (!alive.current) return;
    setSettings(parseAppConditions(loaded)); setTargets(recorded.targets);
  });
  useEffect(() => { alive.current = true; void load(); return () => { alive.current = false; }; }, []);

  const save = (next: AppConditions, message: string) => run(async () => {
    const saved = await request<AppConditions>('/api/app-conditions', 'PUT', parseAppConditions(next));
    if (alive.current) { setSettings(saved); setNotice(message); }
  });
  const owner = (app: string) => settings.conditions.find(condition => condition.apps.includes(app))?.name;
  const addCondition = () => {
    const trimmed = name.trim();
    if (!validCondition(trimmed)) { setError('条件名は1〜32文字で入力してください。'); return; }
    if (settings.conditions.some(condition => condition.name === trimmed)) { setError(`「${trimmed}」はすでにあります。`); return; }
    void save({ ...settings, conditions: [...settings.conditions, { name: trimmed, apps: [] }] }, `条件「${trimmed}」を追加しました。`).then(() => setName(''));
  };
  const setApps = (condition: string, apps: string[]) => void save({ ...settings, conditions: settings.conditions.map(c => c.name === condition ? { ...c, apps } : c) }, `「${condition}」のアプリを保存しました。`);
  const removeCondition = (condition: string) => void save({ ...settings, conditions: settings.conditions.filter(c => c.name !== condition) }, `条件「${condition}」を削除しました。`);
  const forget = (id: string | null) => void run(async () => {
    await request('/api/input-targets', 'DELETE', { id });
    const recorded = await request<{ targets: Target[] }>('/api/input-targets', 'GET');
    if (alive.current) { setTargets(recorded.targets); setNotice(id === null ? '記録をすべて消しました。' : '記録を消しました。'); }
  });

  const used = new Set(graphRouteApps(graph).flatMap(app => app.routes.map(route => route.condition)));
  const overlaps = overlappingConditions(graph, settings);
  const missing = [...used].filter(condition => !settings.conditions.some(c => c.name === condition && c.apps.length));
  return <div className="modal-backdrop"><section className="dialog node-packages-dialog" role="dialog" aria-modal="true" aria-labelledby="app-conditions-title" onKeyDown={event => { if (event.key === 'Escape') onClose(); }}>
    <div className="dialog-heading"><h2 id="app-conditions-title">アプリの条件</h2><button className="button small" autoFocus onClick={onClose}>閉じる</button></div>
    <p>「アプリで分岐」ノードの枝に付けた条件名に、アプリを登録します。登録はこのPCだけに保存し、グラフには条件名だけを書きます。1つのアプリを複数の条件に入れられますが、同じ分岐の中の2つの条件に入っていると、どちらの枝か決まらないのでIMEで使えません。</p>
    <p className="field-note">選べるのは、DIY IMEで文字を打ったことのあるアプリだけです。パスワード欄などの保護された欄では記録しません。記録はアプリの名前だけで、打った文字やウィンドウの題名は含みません。</p>
    {missing.length > 0 && <div role="alert"><p className="field-error">このグラフの条件のうち「{missing.join('」「')}」にはアプリが登録されていません。登録するまで、このグラフはIMEで使えません。</p>
      {missing.some(condition => !settings.conditions.some(c => c.name === condition)) && <div className="package-actions"><button className="button" disabled={busy}
        onClick={() => void save({ ...settings, conditions: [...settings.conditions, ...missing.filter(condition => !settings.conditions.some(c => c.name === condition)).map(condition => ({ name: condition, apps: [] }))] }, 'このグラフの条件を追加しました。アプリを登録してください。')}>このグラフの条件を一覧に追加</button></div>}</div>}
    {overlaps.length > 0 && <p role="alert" className="field-error">このグラフでは、同じ分岐の中の2つ以上の条件に入っているアプリがあります（{overlaps.map(o => `分岐 ${o.node}：「${o.conditions.join('」「')}」`).join('、')}）。どれか1つにしてください。それまでこのグラフはIMEで使えません。</p>}
    {error && <p role="alert" className="field-error">{error}</p>}
    {notice && <p role="status">{notice}</p>}
    <h3>条件</h3>
    {settings.conditions.length ? <table className="package-table"><thead><tr><th>条件名</th><th>アプリ</th><th></th></tr></thead><tbody>
      {settings.conditions.map(condition => <tr key={condition.name}><td><strong>{condition.name}</strong>{used.has(condition.name) && <small>このグラフで使用中</small>}</td>
        <td>{condition.apps.length ? <ul className="package-list">{condition.apps.map(app => <li key={app}><span>{appLabel(app)}</span><button className="button small" disabled={busy} onClick={() => setApps(condition.name, condition.apps.filter(a => a !== app))}>外す</button></li>)}</ul> : <small>アプリなし</small>}
          <select aria-label={`${condition.name} にアプリを追加`} disabled={busy} value="" onChange={event => { if (event.target.value) setApps(condition.name, [...condition.apps, event.target.value]); }}>
            <option value="">アプリを追加…</option>
            {targets.filter(target => !owner(target.id)).map(target => <option key={target.id} value={target.id}>{target.name}</option>)}
          </select></td>
        <td><button className="button small" disabled={busy} onClick={() => removeCondition(condition.name)}>条件を削除</button></td></tr>)}
    </tbody></table> : !busy && <p>条件はまだありません。</p>}
    <div className="package-actions"><input aria-label="新しい条件名" placeholder="例：APEX" maxLength={64} value={name} onChange={event => setName(event.target.value)} onKeyDown={event => { if (event.key === 'Enter') addCondition(); }} /><button className="button" disabled={busy || !name.trim()} onClick={addCondition}>条件を追加</button></div>
    <h3>IMEを使ったアプリの記録</h3>
    {targets.length ? <table className="package-table"><thead><tr><th>アプリ</th><th>最後に使った日時</th><th>条件</th><th></th></tr></thead><tbody>
      {targets.map(target => <tr key={target.id}><td><strong>{target.name}</strong><small>{target.kind === 'app' ? 'ストアアプリ' : '実行ファイル'}</small></td><td>{new Date(target.lastUsed).toLocaleString()}</td><td>{owner(target.id) ?? '—'}</td>
        <td><button className="button small" disabled={busy} onClick={() => forget(target.id)}>記録を消す</button></td></tr>)}
    </tbody></table> : !busy && <p>記録はまだありません。IMEで文字を打つと、そのアプリが記録されます。</p>}
    <div className="package-actions">{targets.length > 0 && <button className="button" disabled={busy} onClick={() => forget(null)}>記録をすべて消す</button>}<button className="button" disabled={busy} onClick={() => void load()}>再読み込み</button></div>
    <p className="field-note">記録を消しても、条件に登録したアプリはそのまま残ります。</p>
  </section></div>;
}
