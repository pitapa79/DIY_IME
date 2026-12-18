import { expect, it } from 'vitest';
import { groupPermissions } from '../src/permissionGroups';
import type { Approval } from '../src/externalApi';
import type { Graph } from '../src/model';

it('shows learning consent with its target and keeps read and write as separate ids (#415)', () => {
  const graph = { version: 2, nodes: [{ id: 'store', kind: 'learn.store', version: 1 }, { id: 'lookup', kind: 'learn.lookup', version: 1 }], edges: [] } as unknown as Graph;
  const request = (id: string, kind: Approval['kind'], node: string): Approval => ({ id, kind, packageId: 'host-system', nodes: [node], source: null, learning: { target: '仕事' } });
  const groups = groupPermissions([request('1', 'learningRead', 'lookup'), request('2', 'learningWrite', 'store')], graph);
  expect(groups).toHaveLength(1);
  expect(groups[0]).toMatchObject({ key: 'learning', notable: false, ids: ['1', '2'] });
  expect(groups[0].items).toEqual([
    '覚えた回数を読む：学習先「仕事」（学習の照会 (lookup)）',
    '確定した語を覚える：学習先「仕事」（学習先 (store)）',
  ]);
});

it('shows personal dictionary consent with its dictionary name (#418)', () => {
  const graph = { version: 2, nodes: [{ id: 'personal', kind: 'personal.lookup', version: 1 }], edges: [] } as unknown as Graph;
  const groups = groupPermissions([{ id: '1', kind: 'personalRead', packageId: 'host-system', nodes: ['personal'], source: null, personal: { dictionary: '仕事' } }], graph);
  expect(groups).toEqual([{ key: 'personal', title: '個人辞書に登録した語を候補に出す（このPCの中だけ）', notable: false, ids: ['1'], items: ['個人辞書「仕事」を読む（個人辞書 (personal)）'] }]);
});
