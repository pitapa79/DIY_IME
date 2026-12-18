import { useEffect, useRef, useState } from 'react';
import { BookUser, X } from 'lucide-react';
import { createExternalApi, type ExternalClient, type PersonalEntry, type PersonalWord } from './externalApi';
import { openWhenFree } from './imeApproval';
import PersonalAdjustSection from './PersonalAdjustSection';
import { plainError } from './plainError';
import { chunks, DEFAULT_DICTIONARY, MAX_WORDS, parseTsv, toTsv, validDictionary, wordProblem, type ParsedTsv } from './personalDictionary';

const PAGE = 100;
const EXPORT_PAGE = 1000;
const date = (seconds: number) => new Date(seconds * 1000).toLocaleString('ja-JP', { dateStyle: 'short', timeStyle: 'short' });
const message = (error: unknown) => {
  const code = (error as { code?: string } | null)?.code;
  if (code === 'personal-full') return `この辞書は上限（${MAX_WORDS.toLocaleString()}語）に達しています。登録しませんでした。`;
  if (code === 'personal-exists') return 'その読みと表記の組み合わせは、もう登録されています。';
  if (code === 'personal-missing') return 'その語は見つかりませんでした（ほかの画面で変わった可能性があります）。一覧を読み直してください。';
  if (code === 'personal-invalid') return '読み・表記・辞書の名前を確かめてください。';
  if (code === 'personal-unavailable') return '個人辞書の保存先を開けません。';
  return plainError(error instanceof Error ? error.message : String(error));
};

type Import = { file: string; parsed: ParsedTsv; added: number; existing: number; total: number };

/**
 * 個人辞書の管理（#418）。一覧・検索・追加・編集・削除・書き出し・読み込み。
 * 保存はこのPCの中（学習と同じファイルの別の表）。変更は次の変換から使われる。
 */
export default function PersonalDictionaryDialog({ onClose, client: injected, initialDictionary }: { onClose: () => void; client?: ExternalClient; initialDictionary?: string }) {
  const client = useRef(injected ?? createExternalApi()).current;
  const connection = useRef<string | null>(null);
  const [ready, setReady] = useState(false);
  const [dictionary, setDictionary] = useState(initialDictionary ?? DEFAULT_DICTIONARY);
  const [query, setQuery] = useState('');
  const [offset, setOffset] = useState(0);
  const [page, setPage] = useState<{ total: number; entries: PersonalEntry[] } | null>(null);
  const [draft, setDraft] = useState<PersonalWord>({ reading: '', surface: '' });
  const [editing, setEditing] = useState<{ from: PersonalWord; to: PersonalWord } | null>(null);
  const [deleting, setDeleting] = useState<PersonalWord | null>(null);
  const [pending, setPending] = useState<Import | null>(null);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<{ error: boolean; text: string } | null>(null);
  const [reload, setReload] = useState(0);
  const file = useRef<HTMLInputElement>(null);
  const named = validDictionary(dictionary);

  useEffect(() => {
    let active = true;
    void (async () => {
      try {
        const opened = await openWhenFree(client, () => active);
        if (!active) { await client.close(opened.connectionId).catch(() => {}); return; }
        connection.current = opened.connectionId;
        setReady(true);
      } catch (error) {
        if (active) setNote({ error: true, text: message(error) });
      }
    })();
    return () => {
      active = false;
      const id = connection.current;
      connection.current = null;
      if (id) void client.close(id).catch(() => {});
    };
  }, [client]);

  useEffect(() => {
    const id = connection.current;
    if (!ready || !id || !named) { setPage(null); return; }
    let active = true;
    const timer = setTimeout(() => {
      client.personalList(id, dictionary, query.trim(), offset, PAGE)
        .then(result => { if (active) setPage(result); })
        .catch(error => { if (active) setNote({ error: true, text: message(error) }); });
    }, 150);
    return () => { active = false; clearTimeout(timer); };
  }, [client, ready, dictionary, named, query, offset, reload]);

  useEffect(() => {
    const escape = (event: KeyboardEvent) => { if (!busy && event.key === 'Escape') onClose(); };
    document.addEventListener('keydown', escape);
    return () => document.removeEventListener('keydown', escape);
  }, [busy, onClose]);

  async function run(action: (id: string) => Promise<string>) {
    const id = connection.current;
    if (!id) return;
    setBusy(true);
    try {
      setNote({ error: false, text: await action(id) });
      setReload(value => value + 1);
    } catch (error) {
      setNote({ error: true, text: message(error) });
    } finally {
      setBusy(false);
    }
  }

  const trimmed = (word: PersonalWord) => ({ reading: word.reading.trim(), surface: word.surface.trim() });
  const draftWord = trimmed(draft);
  const draftProblem = draft.reading || draft.surface ? wordProblem(draftWord) : null;
  const add = () => run(async id => {
    const result = await client.personalAdd(id, dictionary, [draftWord]);
    setDraft({ reading: '', surface: '' });
    return result.added ? `「${draftWord.surface}」（${draftWord.reading}）を登録しました。次の変換から使われます。` : 'その語はもう登録されています。';
  });
  const editWord = editing ? trimmed(editing.to) : null;
  const editProblem = editWord ? wordProblem(editWord) : null;
  const update = () => editing && editWord && run(async id => {
    await client.personalUpdate(id, dictionary, editing.from, editWord);
    setEditing(null);
    return '変更しました。';
  });
  const remove = (word: PersonalWord) => run(async id => {
    const deleted = await client.personalDelete(id, dictionary, [word]);
    setDeleting(null);
    return deleted ? `「${word.surface}」（${word.reading}）を削除しました。` : 'その語は見つかりませんでした。';
  });

  async function exportTsv() {
    await run(async id => {
      const words: PersonalWord[] = [];
      for (let start = 0; ; start += EXPORT_PAGE) {
        const part = await client.personalList(id, dictionary, '', start, EXPORT_PAGE);
        words.push(...part.entries.map(({ reading, surface }) => ({ reading, surface })));
        if (part.entries.length < EXPORT_PAGE || words.length >= part.total) break;
      }
      const url = URL.createObjectURL(new Blob([toTsv(words)], { type: 'text/tab-separated-values;charset=utf-8' }));
      const link = document.createElement('a');
      link.href = url;
      link.download = `${dictionary}.tsv`;
      link.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      return `${words.length}語を書き出しました（読み<TAB>表記）。`;
    });
  }

  async function previewImport(selected: File) {
    const id = connection.current;
    if (!id) return;
    setBusy(true);
    setPending(null);
    try {
      const parsed = parseTsv(await selected.text());
      let added = 0, existing = 0;
      for (const part of chunks(parsed.words)) {
        const result = await client.personalAdd(id, dictionary, part, true);
        added += result.added;
        existing += result.existing;
      }
      const total = (await client.personalList(id, dictionary, '', 0, 1)).total;
      setPending({ file: selected.name, parsed, added, existing, total });
      setNote(null);
    } catch (error) {
      setNote({ error: true, text: message(error) });
    } finally {
      setBusy(false);
      if (file.current) file.current.value = '';
    }
  }

  const applyImport = () => pending && run(async id => {
    let added = 0;
    for (const part of chunks(pending.parsed.words)) added += (await client.personalAdd(id, dictionary, part)).added;
    setPending(null);
    return `${added}語を追加しました。`;
  });

  const over = pending ? pending.total + pending.added > MAX_WORDS : false;
  const lastPage = page ? offset + PAGE >= page.total : true;
  return <div className="modal-backdrop" onClick={busy ? undefined : onClose}>
    <section className="dialog personal-dictionary-dialog" role="dialog" aria-modal="true" aria-labelledby="personal-title" onClick={event => event.stopPropagation()}>
      <div className="dialog-heading">
        <span className="node-icon"><BookUser size={19} /></span><h2 id="personal-title">個人辞書</h2>
        <button className="icon-button" aria-label="閉じる" onClick={onClose} disabled={busy}><X size={18} /></button>
      </div>
      <p className="field-note">自分で登録した語を、変換の候補に出します。保存はこのPCの中だけで、変更は次の変換から使われます。候補に出すには「IMEで使う」の「個人辞書」で構成に入れてください。</p>
      {!ready && !note && <p className="field-note" role="status">接続しています…</p>}
      <fieldset disabled={!ready || busy}>
        <label className="field">辞書の名前<input aria-label="辞書の名前" value={dictionary} onChange={event => { setDictionary(event.target.value); setOffset(0); setPending(null); }} />
          <small>{named ? `登録できるのは${MAX_WORDS.toLocaleString()}語まで。自動では消えません。` : '1〜64文字で、前後に空白を入れないでください。'}</small></label>
        <div className="personal-add">
          <label className="field">読み<input aria-label="読み" value={draft.reading} placeholder="ぴたぱ" onChange={event => setDraft({ ...draft, reading: event.target.value })} /></label>
          <label className="field">表記<input aria-label="表記" value={draft.surface} placeholder="ピタパ" onChange={event => setDraft({ ...draft, surface: event.target.value })} /></label>
          <button className="button primary" disabled={!named || !draftWord.reading || !draftWord.surface || !!draftProblem} onClick={() => void add()}>登録</button>
        </div>
        {draftProblem && <p className="field-error" role="alert">{draftProblem}</p>}
        <label className="field">検索<input aria-label="検索" value={query} placeholder="読みか表記の一部" onChange={event => { setQuery(event.target.value); setOffset(0); }} /></label>
      </fieldset>
      {page && <>
        <p className="field-note" role="status">{query.trim() ? `${page.total}語が見つかりました` : `${page.total}語を登録しています`}</p>
        <table className="personal-words">
          <thead><tr><th>読み</th><th>表記</th><th>更新</th><th aria-label="操作" /></tr></thead>
          <tbody>{page.entries.map(entry => {
            const key = `${entry.reading}\t${entry.surface}`;
            const isEditing = editing && editing.from.reading === entry.reading && editing.from.surface === entry.surface;
            const isDeleting = deleting && deleting.reading === entry.reading && deleting.surface === entry.surface;
            if (isEditing && editing) return <tr key={key}>
              <td><input aria-label="新しい読み" value={editing.to.reading} onChange={event => setEditing({ ...editing, to: { ...editing.to, reading: event.target.value } })} /></td>
              <td><input aria-label="新しい表記" value={editing.to.surface} onChange={event => setEditing({ ...editing, to: { ...editing.to, surface: event.target.value } })} />{editProblem && <small className="field-error">{editProblem}</small>}</td>
              <td />
              <td><button className="button" disabled={busy} onClick={() => setEditing(null)}>やめる</button><button className="button primary" disabled={busy || !!editProblem} onClick={() => void update()}>保存</button></td>
            </tr>;
            return <tr key={key}>
              <td>{entry.reading}</td><td>{entry.surface}</td><td>{date(entry.updated)}</td>
              <td>{isDeleting
                ? <><span className="field-error">削除しますか？</span><button className="button" disabled={busy} onClick={() => setDeleting(null)}>やめる</button><button className="button danger" disabled={busy} onClick={() => void remove(entry)}>削除</button></>
                : <><button className="button" disabled={busy} onClick={() => { setDeleting(null); setEditing({ from: entry, to: { reading: entry.reading, surface: entry.surface } }); }}>編集</button><button className="button" disabled={busy} onClick={() => { setEditing(null); setDeleting(entry); }}>削除</button></>}</td>
            </tr>;
          })}</tbody>
        </table>
        {page.total > PAGE && <div className="personal-pages">
          <button className="button" disabled={busy || offset === 0} onClick={() => setOffset(Math.max(0, offset - PAGE))}>前へ</button>
          <span>{offset + 1}〜{Math.min(offset + PAGE, page.total)} / {page.total}</span>
          <button className="button" disabled={busy || lastPage} onClick={() => setOffset(offset + PAGE)}>次へ</button>
        </div>}
      </>}
      {pending && <div className="personal-import" role="region" aria-label="読み込みの確認">
        <p>「{pending.file}」から、新しく<strong>{pending.added}語</strong>を追加します。</p>
        <ul>
          <li>もう登録されている語：{pending.existing}語（そのまま。消しません）</li>
          {pending.parsed.duplicates > 0 && <li>ファイルの中の重複：{pending.parsed.duplicates}行（1つにまとめます）</li>}
          {pending.parsed.invalid.length > 0 && <li className="field-error">読めない行：{pending.parsed.invalid.length}行（{pending.parsed.invalid.slice(0, 5).join('、')}行目{pending.parsed.invalid.length > 5 ? 'など' : ''}。読み込みません）</li>}
        </ul>
        {over && <p className="field-error" role="alert">追加すると上限（{MAX_WORDS.toLocaleString()}語）を超えるため、読み込めません。</p>}
        <button className="button" disabled={busy} onClick={() => setPending(null)}>やめる</button>
        <button className="button primary" disabled={busy || over || pending.added === 0} onClick={() => void applyImport()}>追加する</button>
      </div>}
      {note && <p className={note.error ? 'field-error' : 'field-note'} role={note.error ? 'alert' : 'status'}>{note.text}</p>}
      <PersonalAdjustSection client={client} connection={ready ? connection.current : null} dictionary={dictionary} disabled={!named || busy} onNote={setNote} />
      <div className="dialog-footer">
        <input ref={file} type="file" accept=".tsv,.txt,text/tab-separated-values,text/plain" hidden aria-label="読み込むファイル" onChange={event => { const selected = event.target.files?.[0]; if (selected) void previewImport(selected); }} />
        <button className="button" disabled={!ready || busy || !named} onClick={() => file.current?.click()}>TSVを読み込む</button>
        <button className="button" disabled={!ready || busy || !named || !page?.total} onClick={() => void exportTsv()}>TSVに書き出す</button>
        <button className="button primary" disabled={busy} onClick={onClose}>閉じる</button>
      </div>
    </section>
  </div>;
}
