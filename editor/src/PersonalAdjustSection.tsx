import { useEffect, useState } from 'react';
import type { ExternalClient, PersonalAdjustEntry, PersonalAdjustment, PersonalWord } from './externalApi';
import { plainError } from './plainError';
import { MAX_ADJUSTMENTS, MAX_WEIGHT, MIN_WEIGHT, validWeight, wordProblem } from './personalDictionary';

const PAGE = 100;
const message = (error: unknown) => {
  const code = (error as { code?: string } | null)?.code;
  if (code === 'personal-full') return `この辞書の調整は上限（${MAX_ADJUSTMENTS.toLocaleString()}件）に達しています。付けませんでした。`;
  if (code === 'personal-invalid') return '読み・表記・重みを確かめてください。';
  if (code === 'personal-unavailable') return '個人辞書の保存先を開けません。';
  return plainError(error instanceof Error ? error.message : String(error));
};
type Draft = { reading: string; surface: string; weight: string; suppressed: boolean };
const empty: Draft = { reading: '', surface: '', weight: '0', suppressed: false };
const toAdjustment = (draft: Draft): PersonalAdjustment => ({ reading: draft.reading.trim(), surface: draft.surface.trim(), weight: Number(draft.weight.trim()), suppressed: draft.suppressed });
function problem(draft: Draft) {
  const adjustment = toAdjustment(draft);
  const word = wordProblem(adjustment);
  if (word) return word;
  if (!/^-?\d+$/.test(draft.weight.trim()) || !validWeight(adjustment.weight)) return `重みは${MIN_WEIGHT}〜${MAX_WEIGHT}の整数で入力してください。`;
  return null;
}

/**
 * 個人辞書の「調整」（#419）：読みと表記の組に重み（-1000〜1000）や「出さない」を付ける。
 * 登録した語だけでなく、ふつうの辞書の語にも効く。優先は 出さない ＞ 重み ＞ 学習。
 */
export default function PersonalAdjustSection({ client, connection, dictionary, disabled, onNote }: {
  client: ExternalClient; connection: string | null; dictionary: string; disabled: boolean; onNote: (note: { error: boolean; text: string }) => void;
}) {
  const [query, setQuery] = useState('');
  const [offset, setOffset] = useState(0);
  const [page, setPage] = useState<{ total: number; entries: PersonalAdjustEntry[] } | null>(null);
  const [draft, setDraft] = useState<Draft>(empty);
  const [editing, setEditing] = useState<{ key: string; draft: Draft } | null>(null);
  const [clearing, setClearing] = useState(false);
  const [busy, setBusy] = useState(false);
  const [reload, setReload] = useState(0);

  useEffect(() => { setOffset(0); setEditing(null); setClearing(false); }, [dictionary]);
  useEffect(() => {
    if (!connection || disabled) { setPage(null); return; }
    let active = true;
    const timer = setTimeout(() => {
      client.personalAdjustList(connection, dictionary, query.trim(), offset, PAGE)
        .then(result => { if (active) setPage(result); })
        .catch(error => { if (active) onNote({ error: true, text: message(error) }); });
    }, 150);
    return () => { active = false; clearTimeout(timer); };
  }, [client, connection, dictionary, disabled, query, offset, reload, onNote]);

  async function run(action: (id: string) => Promise<string>) {
    if (!connection) return;
    setBusy(true);
    try {
      onNote({ error: false, text: await action(connection) });
      setReload(value => value + 1);
    } catch (error) {
      onNote({ error: true, text: message(error) });
    } finally {
      setBusy(false);
    }
  }
  const describe = (a: PersonalAdjustment) => a.suppressed ? '出さない' : a.weight ? `重み ${a.weight > 0 ? '+' : ''}${a.weight}` : '調整なし';
  const save = (from: Draft, done: () => void) => run(async id => {
    const adjustment = toAdjustment(from);
    const result = await client.personalAdjustSet(id, dictionary, [adjustment]);
    done();
    return result.removed && !result.set ? `「${adjustment.surface}」（${adjustment.reading}）の調整を消しました。` : `「${adjustment.surface}」（${adjustment.reading}）を「${describe(adjustment)}」にしました。次の変換から使われます。`;
  });
  const remove = (word: PersonalWord) => run(async id => {
    const deleted = await client.personalAdjustDelete(id, dictionary, [{ reading: word.reading, surface: word.surface }]);
    return deleted ? `「${word.surface}」（${word.reading}）の調整を消しました。` : 'その調整は見つかりませんでした。';
  });
  const clear = () => run(async id => {
    const deleted = await client.personalAdjustDelete(id, dictionary, null);
    setClearing(false);
    return `調整を${deleted}件消しました。登録した語と学習はそのままです。`;
  });

  const draftProblem = draft.reading || draft.surface ? problem(draft) : null;
  const editProblem = editing ? problem(editing.draft) : null;
  const off = disabled || busy || !connection;
  const lastPage = page ? offset + PAGE >= page.total : true;
  return <section className="personal-adjust" aria-label="調整">
    <h3>調整</h3>
    <p className="field-note">読みと表記の組ごとに、候補の順番を上げ下げする重み（{MIN_WEIGHT}〜{MAX_WEIGHT}）や「出さない」を付けます。登録した語だけでなく、ふつうの辞書の語にも効きます。「出さない」は学習よりも優先されます（出さない ＞ 重み ＞ 学習）。</p>
    <fieldset disabled={off}>
      <div className="personal-add">
        <label className="field">調整の読み<input aria-label="調整の読み" value={draft.reading} placeholder="こうすい" onChange={event => setDraft({ ...draft, reading: event.target.value })} /></label>
        <label className="field">調整の表記<input aria-label="調整の表記" value={draft.surface} placeholder="香水" onChange={event => setDraft({ ...draft, surface: event.target.value })} /></label>
        <label className="field">重み<input aria-label="重み" type="number" min={MIN_WEIGHT} max={MAX_WEIGHT} step={1} value={draft.weight} onChange={event => setDraft({ ...draft, weight: event.target.value })} /></label>
        <label className="radio-field"><input type="checkbox" aria-label="出さない" checked={draft.suppressed} onChange={event => setDraft({ ...draft, suppressed: event.target.checked })} />出さない</label>
        <button className="button primary" disabled={!draft.reading.trim() || !draft.surface.trim() || !!draftProblem} onClick={() => void save(draft, () => setDraft(empty))}>調整を付ける</button>
      </div>
      {draftProblem && <p className="field-error" role="alert">{draftProblem}</p>}
      <label className="field">調整を検索<input aria-label="調整を検索" value={query} placeholder="読みか表記の一部" onChange={event => { setQuery(event.target.value); setOffset(0); }} /></label>
    </fieldset>
    {page && <>
      <p className="field-note" role="status">{query.trim() ? `${page.total}件の調整が見つかりました` : `${page.total}件の調整があります`}</p>
      {page.total > 0 && <table className="personal-words personal-adjustments">
        <thead><tr><th>読み</th><th>表記</th><th>重み</th><th>出さない</th><th aria-label="操作" /></tr></thead>
        <tbody>{page.entries.map(entry => {
          const key = `${entry.reading}\t${entry.surface}`;
          if (editing?.key === key) return <tr key={key}>
            <td>{entry.reading}</td><td>{entry.surface}</td>
            <td><input aria-label="新しい重み" type="number" min={MIN_WEIGHT} max={MAX_WEIGHT} step={1} value={editing.draft.weight} onChange={event => setEditing({ key, draft: { ...editing.draft, weight: event.target.value } })} />{editProblem && <small className="field-error">{editProblem}</small>}</td>
            <td><input type="checkbox" aria-label="新しい出さない" checked={editing.draft.suppressed} onChange={event => setEditing({ key, draft: { ...editing.draft, suppressed: event.target.checked } })} /></td>
            <td><button className="button" disabled={busy} onClick={() => setEditing(null)}>やめる</button><button className="button primary" disabled={busy || !!editProblem} onClick={() => void save(editing.draft, () => setEditing(null))}>保存</button></td>
          </tr>;
          return <tr key={key}>
            <td>{entry.reading}</td><td>{entry.surface}</td><td>{entry.weight}</td><td>{entry.suppressed ? 'はい' : ''}</td>
            <td><button className="button" disabled={off} onClick={() => setEditing({ key, draft: { reading: entry.reading, surface: entry.surface, weight: String(entry.weight), suppressed: entry.suppressed } })}>編集</button><button className="button" disabled={off} onClick={() => void remove(entry)}>削除</button></td>
          </tr>;
        })}</tbody>
      </table>}
      {page.total > PAGE && <div className="personal-pages">
        <button className="button" disabled={off || offset === 0} onClick={() => setOffset(Math.max(0, offset - PAGE))}>前へ</button>
        <span>{offset + 1}〜{Math.min(offset + PAGE, page.total)} / {page.total}</span>
        <button className="button" disabled={off || lastPage} onClick={() => setOffset(offset + PAGE)}>次へ</button>
      </div>}
      {clearing
        ? <div role="region" aria-label="調整をすべて消す確認"><p className="field-error">この辞書の調整をすべて消しますか？ 登録した語と学習は消えません。元に戻せません。</p>
          <button className="button" disabled={busy} onClick={() => setClearing(false)}>やめる</button><button className="button danger" disabled={busy} onClick={() => void clear()}>すべて消す</button></div>
        : <button className="button" disabled={off || !page.total || !!query.trim()} onClick={() => setClearing(true)}>調整をすべて消す</button>}
    </>}
  </section>;
}
