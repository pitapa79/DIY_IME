import { Braces, Check, SlidersHorizontal, Trash2, X } from 'lucide-react';
import { definitionFor, edgeId, label, type Definition, type Graph, type GraphNode, type GraphEdge } from './model';
import { mergeRoute, ROUTE_APP_KIND, ROUTE_PORTS, validCondition, type Route } from './appConditions';

interface Props {
  /** 配布版：内部の仕組みの言葉を出さない（#352 案E）。 */
  plain?: boolean;
  dictionaryActions?: React.ReactNode;
  graph: Graph; definitions: Definition[]; node: GraphNode | undefined;
  draft: string; onDraft: (value: string) => void; onApply: () => void;
  onReset: () => void; onDelete: () => void; onRemoveEdge: (edge: GraphEdge) => void;
  onClose: () => void;
}
export default function Inspector({ dictionaryActions, plain = false, graph, definitions, node, draft, onDraft, onApply, onReset, onDelete, onRemoveEdge, onClose }: Props) {
  const definition = node && definitionFor(definitions, node);
  const original = JSON.stringify(node?.config ?? definition?.defaultConfig ?? {}, null, 2);
  const dirty = draft !== original;
  let config: Record<string, unknown> | null = null, syntaxError = '';
  try { const value = JSON.parse(draft); if (value === null || typeof value !== 'object' || Array.isArray(value)) syntaxError = '設定は JSON オブジェクトで入力してください。'; else config = value; }
  catch (error) { syntaxError = error instanceof Error ? error.message : 'JSON を確認してください。'; }
  if (!syntaxError && ['demo.select-text', 'e2e.select-candidates', 'text.select-candidates'].includes(node?.kind ?? '') && (typeof config?.unscored !== 'number' || !Number.isFinite(config.unscored))) syntaxError = 'スコア省略時の評価値には有限の数値を入力してください。';
  if (!syntaxError && node?.kind === 'e2e.input' && (config?.mode !== 'fixed' || typeof config.text !== 'string' || [...config.text].length > 4096)) syntaxError = '固定文字列モードで、4096文字以内の文字列を入力してください。';
  const learning = node?.kind === 'learn.store' || node?.kind === 'learn.lookup';
  if (!syntaxError && learning && (typeof config?.target !== 'string' || ![...config.target].length || [...config.target].length > 64 || config.target.trim() !== config.target || /[\u0000-\u001f\u007f-\u009f]/.test(config.target) || Object.keys(config).length !== 1)) syntaxError = '学習先の名前は1〜64文字で、前後に空白を入れないでください。';
  const personal = node?.kind === 'personal.lookup' || node?.kind === 'personal.adjust';
  if (!syntaxError && personal && (typeof config?.dictionary !== 'string' || ![...config.dictionary].length || [...config.dictionary].length > 64 || config.dictionary.trim() !== config.dictionary || /[\u0000-\u001f\u007f-\u009f]/.test(config.dictionary) || Object.keys(config).length !== 1)) syntaxError = '個人辞書の名前は1〜64文字で、前後に空白を入れないでください。';
  const routes = node?.kind === 'route.app' && Array.isArray(config?.routes) ? config.routes as Route[] : [];
  if (!syntaxError && node?.kind === 'route.app') {
    const names = routes.map(route => route.condition);
    if (!Array.isArray(config?.routes) || routes.some(route => !validCondition(route.condition))) syntaxError = '条件名は1〜32文字で、前後に空白を入れないでください。';
    else if (new Set(names).size !== names.length) syntaxError = '同じ条件名を2つの枝に付けることはできません。';
    else if (graph.edges.some(edge => (edge.from.node === node.id && (ROUTE_PORTS as readonly string[]).includes(edge.from.port) && !routes.some(route => route.port === edge.from.port))))
      syntaxError = '条件を消す枝には線がつながっています。先に線を外してください。';
  }
  const setRoute = (port: string, condition: string) => {
    const rest = routes.filter(route => route.port !== port);
    const next = condition === '' ? rest : [...rest, { port, condition }];
    next.sort((a, b) => ROUTE_PORTS.indexOf(a.port as typeof ROUTE_PORTS[number]) - ROUTE_PORTS.indexOf(b.port as typeof ROUTE_PORTS[number]));
    onDraft(JSON.stringify({ ...config, routes: next }, null, 2));
  };
  const patch = (key: string, value: unknown) => onDraft(JSON.stringify({ ...config, [key]: value }, null, 2));
  const edges = node ? graph.edges.filter(edge => edge.from.node === node.id || edge.to.node === node.id) : [];
  const packet = config?.packet as { version: number; root: { type: string; text?: string } } | undefined;
  return <aside className="inspector">
    <div className="section-heading"><SlidersHorizontal size={16} /><h2>ノード設定</h2><span className="eyebrow">INSPECTOR</span><button className="icon-button compact-only" aria-label="ノード設定を閉じる" onClick={onClose}><X size={16} /></button></div>
    {!node ? <div className="inspector-empty"><SlidersHorizontal size={28} /><h3>ノードを選択</h3><p>キャンバスのノードを選ぶと、設定と接続を編集できます。</p></div> : <>
      <div className="inspector-title"><span className="tiny-label">選択中のノード</span><h3>{label(node.kind)}</h3><code>{node.id}</code></div>
      <div className="inspector-scroll"><section>{dictionaryActions}<div className="subheading"><h4>設定</h4>{dirty && <span className="tag amber">未適用</span>}</div>
        {!definition && <p className="field-error">{plain ? 'このノードの情報をまだ読み込んでいません。「このグラフを試す」を押すと読み込みます。導入していないノードなら「ノードの導入」から入れてください。' : 'この種別は Rust コアに登録されていません。'}</p>}
        {node.kind === 'input.text' && <p className="field-note">文章と入力モードはノード内で編集します。入力を変えても実行計画は変わりません。</p>}
        {node.kind === 'text.dictionary-exact' && config && <><label className="field">辞書ファイル<input aria-label="辞書ファイル" value={typeof config.path === 'string' ? config.path : ''} onChange={event => patch('path', event.target.value)} /><small>起動時に指定した辞書フォルダーからの相対名です。</small></label><p className="field-note">読み全体が一致した候補を出します。未登録の入力はそのまま残します。辞書の変更は「計画を準備」→「切替」で反映します。</p></>}
        {node.kind === 'text.stringify' && <p className="field-note">設定項目はありません。Text・選択済みSequenceを順番に連結します。Choiceが残っているとエラーになります。出力には入力のメタデータを付けません。</p>}
        {node.kind === 'text.romaji-to-hiragana' && config && <><label className="field">未知のローマ字<select aria-label="未知のローマ字" value={String(config.unknown ?? '')} onChange={event => patch('unknown', event.target.value)}><option value="preserve">原文を残す</option><option value="error">エラーにする</option></select><small>確定済みの文字は out、入力途中の末尾は pending に出力します。</small></label><p className="field-note">変換規則の追加・置換は設定 JSON の overrides で指定できます。例：{JSON.stringify({ from: 'ka', to: 'ヵ' })}</p></>}
        {node.kind === 'route.app' && config && <><p className="field-note">枝ごとに条件名（例：APEX）を付けます。入力先のアプリがその条件に入っていれば、その枝だけが動きます。どれにも当たらなければ「既定」の枝が動きます。条件名とアプリの対応は「アプリの条件」でこのPCだけに登録します。グラフに書かれるのは条件名だけです。</p>
          {ROUTE_PORTS.filter((port, index) => routes.some(route => route.port === port) || ROUTE_PORTS.slice(0, index + 1).every(earlier => earlier === port || routes.some(route => route.port === earlier))).map(port => <label className="field" key={port}>枝 {port}<input aria-label={`枝 ${port} の条件名`} placeholder="条件なし" maxLength={64} value={routes.find(route => route.port === port)?.condition ?? ''} onChange={event => setRoute(port, event.target.value)} /></label>)}
          <p className="field-note">使わない枝のノードも、許可の確認と準備は先に行います。枝の中のノードは、自分が動いたことでその枝が選ばれたと分かります。アプリの名前はノードに渡しません。</p></>}
        {node.kind === 'route.merge' && <><p className="field-note">組になる「アプリで分岐」で選ばれた枝の入口だけを先へ通します。ほかの入口に届いた結果は使いません。「既定」の入口は必ずつないでください。</p>
          {config && graph.nodes.filter(other => other.kind === ROUTE_APP_KIND).length > 1 && <label className="field">組になる分岐<select aria-label="組になる分岐" value={typeof config.route === 'string' ? config.route : ''} onChange={event => onDraft(JSON.stringify(event.target.value ? { ...config, route: event.target.value } : Object.fromEntries(Object.entries(config).filter(([key]) => key !== 'route')), null, 2))}>
            <option value="">選んでください</option>{graph.nodes.filter(other => other.kind === ROUTE_APP_KIND).map(other => <option key={other.id} value={other.id}>{other.id}</option>)}</select>
            <small>{mergeRoute(graph, node) === null ? '分岐が2つ以上あるので、組を選んでください。枝をつなぐと自動で決まります。' : '入口の枝は、この分岐の同じ枝の中の結果だけをつなげます。'}</small></label>}</>}
        {personal && config && <><label className="field">個人辞書の名前<input aria-label="個人辞書の名前" value={typeof config.dictionary === 'string' ? config.dictionary : ''} onChange={event => patch('dictionary', event.target.value)} /><small>登録・編集は「個人辞書」画面で行います。同じ名前なら、ほかの構成とも同じ辞書を使います。</small></label><p className="field-note">{node?.kind === 'personal.adjust' ? '今の候補に付けた重みと「出さない」を返します。「学習で並べ替え」につなぐと効きます。使うには許可が必要です。' : '読みに一致する登録語を候補として出します。並び順の点数は付けません。使うには許可が必要です。'}</p></>}
        {learning && config && <><label className="field">学習先の名前<input aria-label="学習先の名前" value={typeof config.target === 'string' ? config.target : ''} onChange={event => patch('target', event.target.value)} /><small>同じ名前にすると、ほかの構成とも同じ学習を使います。</small></label><p className="field-note">{node.kind === 'learn.store' ? '確定入力からつないだ語を、確定した語としてこのPCの中だけに覚えます。使うには許可が必要です。' : '今の候補それぞれを何回確定したかを返します。覚えた語の一覧は返しません。使うには許可が必要です。'}</p></>}
        {node.kind === 'demo.branch' && config && <label className="field">出力する経路<select value={String(config.take ?? '')} onChange={event => patch('take', event.target.value)}><option value="yes">yes</option><option value="no">no</option></select><small>選ばれない経路には出力しません。</small></label>}
        {['demo.select-text', 'e2e.select-candidates', 'text.select-candidates'].includes(node.kind) && config && <label className="field">スコア省略時の評価値<input inputMode="decimal" value={typeof config.unscored === 'number' || typeof config.unscored === 'string' ? config.unscored : ''} onChange={event => { const raw = event.target.value; const value = Number(raw); patch('unscored', raw.trim() !== '' && Number.isFinite(value) ? value : raw); }} /><small>同じスコアなら先の候補を選びます。</small></label>}
        {node.kind === 'e2e.input' && config && <><label className="field">入力モード<select value="fixed" disabled><option value="fixed">固定文字列</option></select></label><label className="field">入力テキスト<textarea aria-label="入力テキスト" className="plain-text" value={typeof config.text === 'string' ? config.text : ''} onChange={event => patch('text', event.target.value)} rows={4} /><small>Issue #1 の固定規則で変換します。数字・記号はそのまま通します。</small></label></>}
        {node.kind === 'demo.packet' && config && packet?.root?.type === 'text' && <label className="field">入力テキスト<textarea className="plain-text" value={packet.root.text ?? ''} onChange={event => patch('packet', { ...packet, root: { ...packet.root, text: event.target.value } })} rows={4} /></label>}
        {node.kind === 'demo.packet' && packet?.root?.type !== 'text' && <p className="field-note">選択肢を含む候補木です。下の JSON から編集できます。</p>}
        {['demo.identity', 'demo.uppercase', 'e2e.romaji-to-hiragana', 'e2e.segment', 'e2e.kana-kanji', 'e2e.stringify', 'e2e.output', 'ime.output', 'ime.output.horizontal-list', 'ime.output.segment-tree'].includes(node.kind) && <p className="field-note">このノードには設定項目がありません。</p>}
        <label className="field json-field"><span><Braces size={13} />設定 JSON</span><textarea aria-label="設定 JSON" spellCheck={false} value={draft} onChange={event => onDraft(event.target.value)} rows={node.kind === 'demo.packet' ? 13 : 5} /></label>
        {syntaxError && <p className="field-error" role="alert">{syntaxError}</p>}
        <div className="form-actions"><button className="button primary small" disabled={!dirty || !!syntaxError} onClick={onApply}><Check size={14} />設定を適用</button><button className="button small" disabled={!dirty} onClick={onReset}>戻す</button></div>
      </section><section><div className="subheading"><h4>接続</h4><span className="muted">{edges.length}</span></div>
        {edges.length ? edges.map(edge => <div className="connection-row" key={edgeId(edge)}><div><code>{edge.from.node}.{edge.from.port}</code><span>→</span><code>{edge.to.node}.{edge.to.port}</code></div><button className="icon-button" aria-label={`接続を削除 ${edge.from.node}.${edge.from.port} → ${edge.to.node}.${edge.to.port}`} title="接続を削除" onClick={() => onRemoveEdge(edge)}><X size={13} /></button></div>) : <p className="field-note">接続はありません。ポートをドラッグするか「接続を追加」を使ってください。</p>}
      </section><section className="node-info"><h4>ノード情報</h4><dl><dt>種別</dt><dd>{node.kind}</dd><dt>バージョン</dt><dd>{node.version}</dd>{!plain && <><dt>データ</dt><dd>Text Packet v1</dd></>}</dl></section></div>
      <div className="inspector-bottom"><button className="button danger" onClick={onDelete}><Trash2 size={15} />ノードを削除</button></div>
    </>}
  </aside>;
}
