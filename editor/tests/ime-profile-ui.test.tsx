// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import ImeProfileDialog from '../src/ImeProfileDialog';
import type { Graph } from '../src/model';

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

const stubProfileApi = () => {
  const fetchProfile = vi.fn(async (_url: string, request: RequestInit) => Response.json({
    profile: request.method === 'PUT' ? JSON.parse(String(request.body)) : null,
  }));
  vi.stubGlobal('fetch', fetchProfile);
  return fetchProfile;
};

it('takes the outputs from the IME output node, saves remapped keys and restores the default', async () => {
  const graph: Graph = {
    version: 1,
    nodes: [{ id: 'convert', kind: 'test.convert', version: 1 }, { id: 'ime', kind: 'ime.output', version: 1 }],
    edges: [
      { from: { node: 'convert', port: 'readable' }, to: { node: 'ime', port: 'text' } },
      { from: { node: 'convert', port: 'choices' }, to: { node: 'ime', port: 'candidates' } },
      { from: { node: 'convert', port: 'live' }, to: { node: 'ime', port: 'preedit' } },
    ],
  };
  const fetchProfile = stubProfileApi();
  render(<ImeProfileDialog graph={graph} hasDrafts={false} onClose={vi.fn()} />);
  const save = screen.getByRole('button', { name: 'IME用に保存' }) as HTMLButtonElement;
  await waitFor(() => expect(save.disabled).toBe(false));
  expect(screen.queryByRole('combobox', { name: '確定文字列の出力' })).toBeNull();
  expect(screen.getByText('convert / readable')).toBeTruthy();
  expect(screen.getByText('convert / choices')).toBeTruthy();
  expect(screen.getByText('convert / live')).toBeTruthy();
  fireEvent.change(screen.getByRole('combobox', { name: '未確定入力中の ↑' }), { target: { value: 'convert' } });
  fireEvent.click(save);
  await screen.findByText('IME構成を保存しました。');
  const put = fetchProfile.mock.calls.find(([, request]) => request.method === 'PUT');
  expect(put?.[0]).toBe('/api/ime/profile');
  const body = JSON.parse(String(put?.[1].body));
  expect(body).toMatchObject({
    version: 2, graph, keys: { preedit: expect.arrayContaining([{ key: 'up', command: 'convert' }]) },
  });
  expect(body).not.toHaveProperty('text');
  fireEvent.click(screen.getByRole('button', { name: '既定に戻す' }));
  await screen.findByText('次回のIME選択から既定の構成を使います。');
  expect(fetchProfile.mock.calls.some(([, request]) => request.method === 'DELETE')).toBe(true);
});

it('cannot save a graph without a connected IME output node', async () => {
  stubProfileApi();
  const graph: Graph = { version: 1, nodes: [{ id: 'convert', kind: 'test.convert', version: 1 }], edges: [] };
  const { rerender } = render(<ImeProfileDialog graph={graph} hasDrafts={false} onClose={vi.fn()} />);
  await screen.findByText('グラフにIME出力ノードを追加してください。');
  expect((screen.getByRole('button', { name: 'IME用に保存' }) as HTMLButtonElement).disabled).toBe(true);
  rerender(<ImeProfileDialog graph={{ ...graph, nodes: [...graph.nodes, { id: 'ime', kind: 'ime.output', version: 1 }] }}
    hasDrafts={false} onClose={vi.fn()} />);
  await screen.findByText('IME出力ノードの text に確定文字列をつないでください。');
  expect((screen.getByRole('button', { name: 'IME用に保存' }) as HTMLButtonElement).disabled).toBe(true);
});

it('switches the candidate display by exchanging the IME output node and requires preedit for segments', async () => {
  stubProfileApi();
  const edge = (port: string, to: string) => ({ from: { node: 'convert', port }, to: { node: 'ime', port: to } });
  const graph = (kind: string, edges: Graph['edges']): Graph => ({
    version: 1, nodes: [{ id: 'convert', kind: 'test.convert', version: 1 }, { id: 'ime', kind, version: 1 }], edges,
  });
  const { rerender } = render(<ImeProfileDialog graph={graph('ime.output.horizontal-list', [edge('readable', 'text')])}
    hasDrafts={false} onClose={vi.fn()} />);
  await screen.findByText('IME出力（横一覧）');
  rerender(<ImeProfileDialog graph={graph('ime.output.segment-tree', [edge('readable', 'text'), edge('tree', 'segments')])}
    hasDrafts={false} onClose={vi.fn()} />);
  await screen.findByText('文節をつなぐときは、入力中の表示（preedit）もつないでください。');
  expect((screen.getByRole('button', { name: 'IME用に保存' }) as HTMLButtonElement).disabled).toBe(true);
  rerender(<ImeProfileDialog graph={graph('ime.output.segment-tree',
    [edge('readable', 'text'), edge('kana', 'preedit'), edge('tree', 'segments')])} hasDrafts={false} onClose={vi.fn()} />);
  await screen.findByText('IME出力（文節ツリー）');
  expect(screen.getByText('convert / tree')).toBeTruthy();
  expect((screen.getByRole('button', { name: 'IME用に保存' }) as HTMLButtonElement).disabled).toBe(false);
});
