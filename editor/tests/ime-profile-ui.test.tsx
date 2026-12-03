// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import ImeProfileDialog from '../src/ImeProfileDialog';
import type { Definition, Graph, Port } from '../src/model';

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it('saves output choices and remapped keys from the current graph and restores the default', async () => {
  const graph: Graph = {
    version: 1, nodes: [{ id: 'convert', kind: 'test.convert', version: 1 }], edges: [],
  };
  const port = (id: string, root: Port['root']): Port => ({
    id, root, dataType: { id: 'text-packet', version: 1 }, language: null,
  });
  const definitions: Definition[] = [{
    kind: 'test.convert', version: 1, inputs: [],
    outputs: [port('readable', 'text'), port('choices', 'choice'), port('sequence', 'sequence')],
    configSchema: {}, defaultConfig: {},
  }];
  const fetchProfile = vi.fn(async (_url: string, request: RequestInit) => Response.json({
    profile: request.method === 'PUT' ? JSON.parse(String(request.body)) : null,
  }));
  vi.stubGlobal('fetch', fetchProfile);
  render(<ImeProfileDialog graph={graph} definitions={definitions} hasDrafts={false} onClose={vi.fn()} />);
  const text = screen.getByRole('combobox', { name: '確定文字列の出力' }) as HTMLSelectElement;
  await waitFor(() => expect(text.disabled).toBe(false));
  expect(screen.queryByRole('option', { name: 'convert / sequence' })).toBeNull();
  fireEvent.change(text, { target: { value: JSON.stringify(['convert', 'readable']) } });
  fireEvent.change(screen.getByRole('combobox', { name: '候補の出力' }), {
    target: { value: JSON.stringify(['convert', 'choices']) },
  });
  fireEvent.change(screen.getByRole('combobox', { name: '未確定入力中の ↑' }), { target: { value: 'convert' } });
  fireEvent.click(screen.getByRole('button', { name: 'IME用に保存' }));
  await screen.findByText('IME構成を保存しました。');
  const put = fetchProfile.mock.calls.find(([, request]) => request.method === 'PUT');
  expect(put?.[0]).toBe('/api/ime/profile');
  expect(JSON.parse(String(put?.[1].body))).toMatchObject({
    graph, text: { node: 'convert', port: 'readable' },
    candidates: { node: 'convert', port: 'choices' },
    keys: { preedit: expect.arrayContaining([{ key: 'up', command: 'convert' }]) },
  });
  fireEvent.click(screen.getByRole('button', { name: '既定に戻す' }));
  await screen.findByText('次回のIME選択から既定の構成を使います。');
  expect(fetchProfile.mock.calls.some(([, request]) => request.method === 'DELETE')).toBe(true);
});
