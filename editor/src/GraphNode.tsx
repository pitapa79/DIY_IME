import { isSetSearch } from './resources';
import { Handle, Position, type Node, type NodeProps } from '@xyflow/react';
import { ArrowRight, Braces, CaseUpper, GitBranch, TextCursorInput, Languages, Scissors, ListFilter, AlignLeft, LogOut, Keyboard, BookUser } from 'lucide-react';
import { label, type Definition, type GraphNode, type NodeDisplayStatus, type RuntimeInput } from './model';

export const icons = { 'text.dictionary-exact': Languages, 'text.select-candidates': ListFilter, 'text.stringify': AlignLeft, 'input.text': TextCursorInput, 'text.romaji-to-hiragana': Languages, 'e2e.input': TextCursorInput, 'e2e.romaji-to-hiragana': Languages, 'e2e.segment': Scissors, 'e2e.kana-kanji': Languages, 'e2e.select-candidates': ListFilter, 'e2e.stringify': AlignLeft, 'e2e.output': LogOut, 'ime.output': Keyboard, 'ime.output.horizontal-list': Keyboard, 'ime.output.segment-tree': Keyboard, 'demo.packet': Braces, 'demo.identity': ArrowRight, 'demo.uppercase': CaseUpper, 'demo.select-text': TextCursorInput, 'demo.branch': GitBranch, 'route.app': GitBranch, 'route.merge': GitBranch, 'learn.commit': TextCursorInput, 'learn.store': LogOut, 'learn.lookup': ListFilter, 'personal.lookup': BookUser, 'personal.adjust': BookUser };
export const statusLabels = { executed: '完了', skipped: 'スキップ', failed: 'エラー', blocked: '上流エラー', discarded: '採用対象外' };
interface InlineInput {
  text: string; disabled: boolean; error?: string;
  mode?: RuntimeInput['mode']; onModeChange?: (mode: RuntimeInput['mode']) => void;
  onFocus: () => void; onChange: (text: string) => void; onBlur: () => void;
  onCompositionStart?: () => void; onCompositionEnd?: () => void;
}
/** 「アプリで分岐」のエディターでの試し実行の枝（#411）。IMEでは使わない。 */
interface RouteTrial { value: string; options: { port: string; label: string }[]; onChange: (port: string) => void }
export type GraphFlowNode = Node<{ node: GraphNode; definition?: Definition; status?: NodeDisplayStatus; dirty: boolean; input?: InlineInput; routeNames?: Record<string, string>; routeTrial?: RouteTrial }, 'graph'>;

export default function GraphNodeView({ data, selected }: NodeProps<GraphFlowNode>) {
  const Icon = icons[data.node.kind as keyof typeof icons] ?? Braces;
  const config = (data.node.config ?? data.definition?.defaultConfig) as { text?: string; packet?: { root?: { type?: string; text?: string } }; take?: string } | undefined;
  // 分岐・合流は条件を付けた枝だけを表示する（#471、最大16本）。
  const shown = (port: string) => !data.routeNames || !/^route\d+$/.test(port) || port in data.routeNames;
  const previews: Record<string, string> = { 'dictionary.set': '順序付き · 最大4辞書', 'dictionary.select': '選択中 · '+String((data.node as {selected?:string}).selected ?? ''), 'dictionary.file': String((data.node as { reference?: string }).reference ?? ''), 'text.dictionary-exact': '全文一致 → 候補 / 未登録は原文', 'text.select-candidates': 'Choiceを選択 / Sequenceを保持', 'text.stringify': 'Text / 選択済み Sequence → Text', 'e2e.input': config?.text ?? '', 'text.romaji-to-hiragana': '確定済み out / 入力途中 pending', 'e2e.romaji-to-hiragana': 'ローマ字 → ひらがな', 'e2e.segment': 'Text → Choice〈Sequence〉', 'e2e.kana-kanji': '読み → 表記候補（構造を保持）', 'e2e.select-candidates': 'Choice ごとにスコアで選択', 'e2e.stringify': '選択済み Sequence → Text', 'e2e.output': 'Text → 表示 / stderr ログ', 'ime.output': 'text → 確定 / candidates → 候補', 'ime.output.horizontal-list': 'text → 確定 / candidates → 候補（横一覧）', 'ime.output.segment-tree': 'text → 確定 / candidates → 候補 / segments → 文節ツリー', 'route.merge': '選ばれた枝だけを通す' };
  const preview = isSetSearch(data.node) ? '読みと辞書集合 → 候補' : previews[data.node.kind] ?? (data.node.kind === 'demo.packet' ? (typeof config?.packet?.root?.text === 'string' ? config.packet.root.text : '候補木を保持')
    : data.node.kind === 'demo.branch' ? `${config?.take ?? 'yes'} 経路へ出力` : data.node.kind === 'demo.select-text' ? 'スコアで選択 → 文章化' : 'Packet → Packet');
  return <div className={`graph-node ${selected ? 'is-selected' : ''} state-${data.status ?? 'idle'}`}>
    <div className="node-heading"><span className={`node-icon kind-${data.node.kind.split('.').at(-1)}`}><Icon size={18} /></span>
      <div><strong>{isSetSearch(data.node) ? '集合で完全一致検索' : label(data.node.kind)}</strong><span className="node-id">{data.node.id}</span></div>{data.dirty && <i className="draft-dot" title="未適用の設定" />}</div>
    {data.input ? <div className="node-inline-input nodrag nopan nowheel" onClick={event => event.stopPropagation()} onDoubleClick={event => event.stopPropagation()}>
      <span>テキスト<small>{data.input.mode ? '実行時入力' : '固定文字列'}</small></span>
      <textarea aria-label={`${data.node.id} 入力テキスト`} className="nodrag nopan nowheel" spellCheck={false} autoComplete="off" rows={3}
        value={data.input.text} disabled={data.input.disabled} aria-invalid={!!data.input.error}
        onFocus={data.input.onFocus} onBlur={data.input.onBlur} onChange={event => data.input!.onChange(event.target.value)}
        onCompositionStart={data.input.onCompositionStart} onCompositionEnd={data.input.onCompositionEnd}
        onKeyDown={event => { if (!((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 's')) event.stopPropagation(); }} />
      {data.input.error && <small className="inline-input-error" role="alert">{data.input.error}</small>}
      {data.input.mode && <select className="nodrag nopan nowheel" aria-label={`${data.node.id} 入力モード`} value={data.input.mode}
        onChange={event => data.input!.onModeChange!(event.target.value as RuntimeInput['mode'])}
        onKeyDown={event => event.stopPropagation()}><option value="compose">入力途中</option><option value="finalize">末尾を確定</option></select>}
    </div> : data.routeTrial ? <div className="node-inline-input nodrag nopan nowheel" onClick={event => event.stopPropagation()}>
      <span>試す枝<small>エディターの実行だけ</small></span>
      <select className="nodrag nopan nowheel" aria-label={`${data.node.id} 試す枝`} value={data.routeTrial.value} onChange={event => data.routeTrial!.onChange(event.target.value)} onKeyDown={event => event.stopPropagation()}>
        {data.routeTrial.options.map(option => <option key={option.port} value={option.port}>{option.label}</option>)}</select>
    </div> : <div className="node-preview">{preview}</div>}
    <div className="node-ports"><div>{data.definition?.inputs.filter(({ port }) => shown(port.id)).map(({ port, required }) => <div className={port.dataType.id.startsWith('dictionary.') ? 'port input dictionary-port' : 'port input'} key={port.id}>
      <Handle type="target" position={Position.Left} id={port.id} aria-label={`${data.node.id} 入力 ${port.id}`} />
      <span>{port.dataType.id === 'dictionary.file' ? '辞書入力 · TSV' : port.dataType.id === 'dictionary.set' ? '集合枠 '+port.id : data.routeNames?.[port.id] ?? port.id}</span><small>{required ? '必須' : '任意'}</small></div>)}</div>
      <div>{data.definition?.outputs.filter(port => shown(port.id)).map(port => <div className={port.dataType.id.startsWith('dictionary.') ? 'port output dictionary-port' : 'port output'} key={port.id}><span>{port.dataType.id === 'dictionary.file' ? '辞書出力 · TSV' : port.dataType.id === 'dictionary.set' ? '集合出力' : data.routeNames?.[port.id] ?? port.id}</span>
        <Handle type="source" position={Position.Right} id={port.id} aria-label={`${data.node.id} 出力 ${port.id}`} /></div>)}</div></div>
    <div className="node-footer"><span><i />{data.node.kind.startsWith('dictionary.') ? '資源 · '+data.node.kind : data.status ? statusLabels[data.status] : '未実行'}</span><code>v{data.node.version}</code></div>
  </div>;
}
