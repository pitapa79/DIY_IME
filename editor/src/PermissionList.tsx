import { AlertTriangle } from 'lucide-react';
import type { PermissionGroup } from './permissionGroups';

/** 許可を利用者が判断できる単位で並べる（#352）。ネット接続と推論は目立たせる。 */
export default function PermissionList({ groups, label, intro, note }: { groups: PermissionGroup[]; label: string; intro: string; note: string }) {
  return <div className="ime-permissions" aria-label={label}>
    <p>{intro}</p>
    {groups.map(group => <div key={group.key} className={`ime-permission-group${group.notable ? ' notable' : ''}`}>
      <strong>{group.notable && <AlertTriangle size={14} aria-hidden="true" />}{group.title}</strong>
      <ul>{group.items.map(item => <li key={item}>{item}</li>)}</ul>
    </div>)}
    <p className="field-note">{note}</p>
  </div>;
}
