// @vitest-environment jsdom
import {readFileSync} from 'node:fs';
import {cleanup,fireEvent,render,screen} from '@testing-library/react';
import {afterEach,expect,it,vi} from 'vitest';
import SetInspector from '../src/SetInspector';
import {parseGraph} from '../src/model';

afterEach(cleanup);
const show = (id: string, file = 'dictionary_set_lattice') => {
  const graph = parseGraph(readFileSync(`../tests/contracts/${file}.json`,'utf8'));
  const set = graph.resourceSets!.find(s => s.id===id)!, onChange = vi.fn();
  render(<SetInspector graph={graph} set={set} onChange={onChange} onRemove={vi.fn()} onClose={vi.fn()} onDelete={vi.fn()}/>);
  return {set,onChange};
};

it('changes the role of a file slot and gives a new slot a role',()=>{
  const {set,onChange} = show('mozc');
  const role = screen.getByLabelText('slot1 の役割') as HTMLSelectElement;
  expect(role.value).toBe('words');
  fireEvent.change(role,{target:{value:'list'}});
  expect(onChange).toHaveBeenLastCalledWith({...set,roles:{...set.roles,slot1:'list'}});
  fireEvent.click(screen.getByText('入力枠を追加'));
  expect(onChange).toHaveBeenLastCalledWith({...set,slots:[...set.slots,'slot4'],roles:{...set.roles,slot4:'words'}});
});

it('offers no role for a slot that holds a set, or in a set without roles',()=>{
  show('all');
  expect(screen.queryByLabelText('slot1 の役割')).toBeNull();
  expect(screen.getByLabelText('slot2 の役割')).toBeTruthy();
  cleanup();
  show('work','dictionary_sets');
  expect(screen.queryByLabelText(/の役割/)).toBeNull();
});
