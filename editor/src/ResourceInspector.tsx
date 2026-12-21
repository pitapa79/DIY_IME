import { isLattice, isMerge } from './dictionarySets';
import { dictionaryBindings, isSetSearch, validReference } from './resources';
import { edgeId, type Graph, type GraphEdge } from './model';

interface Props {
  graph: Graph; id: string; draft?: string;
  onDraft: (path: string) => void; onCommit: (path: string) => void;
  onRemove: (edge: GraphEdge) => void; onDelete: () => void; onClose: () => void;
}
export default function ResourceInspector({graph,id,draft,onDraft,onCommit,onRemove,onDelete,onClose}: Props) {
  const file = graph.resources?.find(r => r.id === id);
  const node = graph.nodes.find(n => n.id===id);
  const merge = isMerge(node);
  const automatic = isSetSearch(node);
  const lattice = isLattice(node);
  let assigned;
  try { assigned = dictionaryBindings(graph).get(id); } catch { /* incomplete wiring */ }
  const path = draft ?? file?.reference ?? '';
  const edges = graph.resourceEdges!.filter(e => e.from.node === id || e.to.node === id);
  return <aside className="inspector">
    <div className="section-heading"><h2>{file ? '辞書ファイル' : merge ? '集合で完全一致検索' : lattice ? '一文まるごと変換' : '完全一致検索'}</h2>
      <button className="button" onClick={onClose}>閉じる</button></div>
    <div className="inspector-title"><code>{id}</code></div>
    <div className="inspector-scroll"><section>
      {file && <>
        <label className="field">辞書フォルダー内の相対パス
          <input value={path} onChange={e => onDraft(e.target.value)} spellCheck={false} placeholder="shared/words.tsv" /></label>
        <p className="field-note">読み・表記・重みをタブで区切った TSV。変更は接続先すべてに反映されます。</p>
        {!validReference(path) && <p className="field-error">絶対パスや親フォルダー、予約名は使えません。</p>}
        <button className="button primary" disabled={!validReference(path) || path === file.reference} onClick={() => onCommit(path)}>設定を適用</button>
        <button className="button" onClick={() => onDraft(file.reference)}>戻す</button>
      </>}
      {automatic && <p className="field-note">in に読み、dictionary に集合または選択を接続してください。準備時に選んだ辞書だけを順番に検索します。現在は最大4辞書です。</p>}
      {lattice && <p className="field-note">in に読み、dictionary に役割を付けた集合を接続してください。語彙を1つ以上、接続表と品詞名を1つずつ使います。最大16ファイルです。</p>}
      <h4>辞書の接続 · {merge || lattice ? 'dictionary.set' : 'dictionary.file'} v1</h4>
      {edges.map(e => <p key={edgeId(e)}>{e.from.node} → {e.to.node}
        <button className="button" onClick={() => onRemove(e)}>線を外す</button></p>)}
      {assigned && !edges.length && <p>集合からの割り当て · {assigned}</p>}
      {!assigned && !edges.length && <p className="field-note">{file ? '未使用です。完全一致検索の辞書入力へ接続できます。' : merge || lattice ? '辞書集合または選択の出力を接続してください。' : '未接続です。辞書ファイルの出力を接続してください。'}</p>}
      <p className="field-note">検索ごとに実行・入力経路・辞書読取の許可を確認します。対応する検索器と辞書の最終確認は「このグラフを試す」で行います。</p>
      <button className="button" onClick={onDelete}>ノードを削除</button>
    </section></div>
  </aside>;
}
