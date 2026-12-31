import { useEffect, useState, type ReactNode } from 'react';
import { savedDraft } from './draftStorage';
import { saveJson } from './saveJson';
/** Application liveness is separate from permission to execute a graph. */
export function DistributionShell({ children }: { children: ReactNode }) {
  const [ended, setEnded] = useState(false), [error, setError] = useState<string | null>(null), [closing, setClosing] = useState(false);
  // 鍵を持たない画面（通常のブラウザー）では API を使えない（#524）。下書きは Editor が書き換える前に読んでおく。
  const [outside, setOutside] = useState(false), [draft] = useState(savedDraft);
  useEffect(() => {
    if (ended) return;
    let disposed = false;
    const beat = async () => { try { const response = await fetch('/api/app/heartbeat', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' });if (response.status === 403) { if (!disposed) { setOutside(true);setEnded(true); }return; }if (!response.ok) throw Error(); }
      catch { if (!disposed) { setError('接続が終了しました。アプリを起動し直してください。');setEnded(true); } } };
    void beat();const timer = setInterval(() => { void beat(); }, 10000);
    return () => { disposed = true;clearInterval(timer); };
  }, [ended]);
  const close = async () => {
    if (closing) return;setClosing(true);
    try { const response = await fetch('/api/app/close', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: '{}' });if (!response.ok) throw Error();setEnded(true); }
    catch { setError('終了を確認できませんでした。画面を閉じると接続が失効し、処理の停止を待ちます。'); }
    finally { setClosing(false); }
  };
  if (outside) return <main><h1>DIY_IME2</h1><p>この画面はアプリの専用ウィンドウで使ってください。</p>{draft && <><p>このブラウザーに編集中のグラフが残っています。JSON に保存すると、専用ウィンドウで開けます。</p><button className="button" onClick={() => void saveJson(draft.name, draft.json)}>下書きを JSON で保存</button></>}</main>;
  if (ended) return <main><h1>DIY_IME2</h1><p>{error ?? '終了しました。画面を閉じてください。'}</p></main>;
  return <>{children}<div className="distribution-controls">{error && <p role="alert">{error}</p>}<button className="button" disabled={closing} onClick={() => void close()}>{closing ? '終了しています…' : 'アプリを終了'}</button></div></>;
}