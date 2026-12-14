import { missingSlot, resolveSets, slotNames, type DictionarySet } from './dictionarySets';
import { label, type Graph, type GraphEdge } from './model';

interface Props {
  graph: Graph; set: DictionarySet; onChange: (next: DictionarySet) => void;
  onRemove: (edge: GraphEdge) => void; onClose: () => void; onDelete: () => void;
}
export default function SetInspector({graph,set,onChange,onRemove,onClose,onDelete}: Props) {
  const select = set.kind==='dictionary.select';
  const next = slotNames.find(k => !set.slots.includes(k));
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
      <p className="field-note">{select ? '準備時に選ぶ集合を指定します。' : '上から順にファイルまたは集合を展開します。合計4辞書までです。'}</p>
      {set.slots.map((slot,i) => {
        const edge = graph.resourceEdges!.find(e => e.to.node===set.id && e.to.port===slot);
        return <div className="set-slot" key={slot}>
          <strong>{i+1} · {slot} → {edge?.from.node ?? '未接続'}</strong>
          {select && <label><input type="radio" name="chosen-set" checked={set.selected===slot}
            onChange={() => onChange({...set,selected:slot})}/>この集合を選択</label>}
          <div>
            <button className="button" aria-label={slot+' を上へ'} disabled={!i} onClick={() => move(i,-1)}>↑</button>
            <button className="button" aria-label={slot+' を下へ'} disabled={i===set.slots.length-1} onClick={() => move(i,1)}>↓</button>
            {edge ? <button className="button" onClick={() => onRemove(edge)}>線を外す</button> :
              <button className="button" disabled={set.slots.length<=(select?2:1) || set.selected===slot}
                onClick={() => onChange({...set,slots:set.slots.filter(k => k!==slot)})}>枠を削除</button>}
          </div>
        </div>;
      })}
      <button className="button" disabled={!next} onClick={() => next && onChange({...set,slots:[...set.slots,next]})}>入力枠を追加</button>
      <h4>展開順</h4>
      <output>{order.join(' → ') || '未接続'}</output>
      {missingSlot(graph) && <p className="field-note">未接続の枠があります。表示順は下書きです。</p>}
      <p className="field-note">集合の宣言だけでは検索しません。完全一致辞書 v1 は単一ファイル専用です。</p>
      <button className="button" onClick={onDelete}>ノードを削除</button>
    </section></div>
  </aside>;
}
