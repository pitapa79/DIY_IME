import { getSet, missingSlot, resolveSets, roleNames, slotsFor, type DictionarySet, type Role } from './dictionarySets';
import { label, type Graph, type GraphEdge } from './model';

interface Props {
  graph: Graph; set: DictionarySet; onChange: (next: DictionarySet) => void;
  onRemove: (edge: GraphEdge) => void; onClose: () => void; onDelete: () => void;
}
export default function SetInspector({graph,set,onChange,onRemove,onClose,onDelete}: Props) {
  const select = set.kind==='dictionary.select';
  const next = slotsFor(set).find(k => !set.slots.includes(k));
  const setRole = (slot: string, role: Role | '') => {
    const roles = {...set.roles};
    if (role) roles[slot]=role; else delete roles[slot];
    return roles;
  };
  const move = (index: number,delta: number) => {
    const slots = [...set.slots];
    slots.splice(index+delta,0,...slots.splice(index,1));
    onChange({...set,slots});
  };
  const order = resolveSets(graph,true).get(set.id)!;
  return <aside className="inspector">
    <div className="section-heading"><h2>{label(set.kind)}</h2><button className="button" onClick={onClose}>閉じる</button></div>
    <div className="inspector-title"><code>{set.id}</code></div>
    <div className="inspector-scroll"><section>
      <p className="field-note">{select ? '準備時に選ぶ集合を指定します。' : set.roles ? '一文まるごと変換に渡す集合です。ファイルをつなぐ枠ごとに役割を選びます。合計16ファイルまでです。' : '上から順にファイルまたは集合を展開します。合計4辞書までです。'}</p>
      {set.slots.map((slot,i) => {
        const edge = graph.resourceEdges!.find(e => e.to.node===set.id && e.to.port===slot);
        return <div className="set-slot" key={slot}>
          <strong>{i+1} · {slot} → {edge?.from.node ?? '未接続'}</strong>
          {select && <label><input type="radio" name="chosen-set" checked={set.selected===slot}
            onChange={() => onChange({...set,selected:slot})}/>この集合を選択</label>}
          {set.roles && !(edge && getSet(graph,edge.from.node)) && <label>役割 <select aria-label={slot+' の役割'} value={set.roles[slot] ?? ''}
            onChange={e => onChange({...set,roles:setRole(slot,e.target.value as Role | '')})}>
            {Object.entries(roleNames).map(([role,name]) => <option key={role} value={role}>{name}</option>)}
            <option value="" disabled={!!edge || Object.keys(set.roles).every(k => k===slot)}>なし（集合をつなぐ枠）</option>
          </select></label>}
          <div>
            <button className="button" aria-label={slot+' を上へ'} disabled={!i} onClick={() => move(i,-1)}>↑</button>
            <button className="button" aria-label={slot+' を下へ'} disabled={i===set.slots.length-1} onClick={() => move(i,1)}>↓</button>
            {edge ? <button className="button" onClick={() => onRemove(edge)}>線を外す</button> :
              <button className="button" disabled={set.slots.length<=(select?2:1) || set.selected===slot || (!!set.roles && Object.keys(set.roles).every(k => k===slot))}
                onClick={() => onChange({...set,slots:set.slots.filter(k => k!==slot),...(set.roles && {roles:setRole(slot,'')})})}>枠を削除</button>}
          </div>
        </div>;
      })}
      <button className="button" disabled={!next} onClick={() => next && onChange({...set,slots:[...set.slots,next],...(set.roles && {roles:setRole(next,'words')})})}>入力枠を追加</button>
      <h4>展開順</h4>
      <output>{order.join(' → ') || '未接続'}</output>
      {missingSlot(graph) && <p className="field-note">未接続の枠があります。表示順は下書きです。</p>}
      <p className="field-note">{set.roles ? '単語一覧は「名詞,一般」として、少し優先して混ぜます。読取の許可はファイルごとに確認します。' : '集合の宣言だけでは検索しません。完全一致辞書 v1 は単一ファイル専用です。'}</p>
      <button className="button" onClick={onDelete}>ノードを削除</button>
    </section></div>
  </aside>;
}
