// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import ImeProfileDialog from '../src/ImeProfileDialog';
import { ExternalApiError, type Approval, type ExternalClient } from '../src/externalApi';
import type { Graph } from '../src/model';

afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

const id = (n: number) => n.toString(16).padStart(64, '0');
const stubProfileApi = () => {
  const fetchProfile = vi.fn(async (_url: string, request: RequestInit) => Response.json({
    profile: request.method === 'PUT' ? JSON.parse(String(request.body)) : null,
  }));
  vi.stubGlobal('fetch', fetchProfile);
  return fetchProfile;
};
const fakeClient = (missing: Approval[], open?: () => Promise<unknown>) => {
  const review = { reviewId: '7', sessionEpoch: '1', requests: missing, missing };
  return {
    open: vi.fn(open ?? (async () => ({ connectionId: '5', status: {} }))),
    prepare: vi.fn(async () => review),
    approve: vi.fn(async () => []),
    close: vi.fn(async () => undefined),
  };
};
const graph: Graph = {
  version: 1,
  nodes: [{ id: 'convert', kind: 'test.convert', version: 1 }, { id: 'ime', kind: 'ime.output', version: 1 }],
  edges: [
    { from: { node: 'convert', port: 'readable' }, to: { node: 'ime', port: 'text' } },
    { from: { node: 'convert', port: 'choices' }, to: { node: 'ime', port: 'candidates' } },
    { from: { node: 'convert', port: 'live' }, to: { node: 'ime', port: 'preedit' } },
  ],
};
const limits = { maxCalls: 1, maxRequestBytes: 1, maxResponseBytes: 1, maxContinuationBytes: 1, budgetMs: 1000 };

it('shows the needed permissions in groups, saves them only on the button and then saves the IME profile', async () => {
  const fetchProfile = stubProfileApi();
  const client = fakeClient([
    { id: id(1), kind: 'execute', packageId: 'p', nodes: ['convert'], source: null },
    { id: id(2), kind: 'inputFlow', packageId: 'p', nodes: ['convert'], source: { node: 'input', port: 'out' } },
    { id: id(3), kind: 'networkUse', packageId: 'p', nodes: ['convert'], source: null,
      network: { binding: 'web', method: 'GET', destination: 'https://example.test/', policySha256: id(9), limits } },
  ]);
  const onUpdated = vi.fn();
  render(<ImeProfileDialog graph={graph} hasDrafts={false} onClose={vi.fn()} onUpdated={onUpdated} client={client as unknown as ExternalClient} />);
  const use = await screen.findByRole('button', { name: '許可してIMEで使う' }) as HTMLButtonElement;
  await waitFor(() => expect(use.disabled).toBe(false));
  expect(screen.getByText('打った文字をノードに渡して動かす')).toBeTruthy();
  expect(screen.getByText('インターネットに接続する')).toBeTruthy();
  expect(screen.getByText('https://example.test/（test.convert）')).toBeTruthy();
  expect(client.approve).not.toHaveBeenCalled();
  fireEvent.change(screen.getByRole('combobox', { name: '未確定入力中の ↑' }), { target: { value: 'convert' } });
  fireEvent.click(use);
  await screen.findByText('IMEに反映しました。次にIMEを選び直したときから、このグラフで変換します。');
  expect(client.approve).toHaveBeenCalledWith('5', expect.objectContaining({ reviewId: '7' }), [id(1), id(2), id(3)], true);
  expect(client.close).toHaveBeenCalledWith('5');
  const put = fetchProfile.mock.calls.find(([, request]) => request.method === 'PUT');
  expect(put?.[0]).toBe('/api/ime/profile');
  expect(JSON.parse(String(put?.[1].body))).toMatchObject({
    version: 2, graph, keys: { preedit: expect.arrayContaining([{ key: 'up', command: 'convert' }]) },
  });
  expect(client.close.mock.invocationCallOrder[0]).toBeLessThan(fetchProfile.mock.invocationCallOrder.at(-1)!);
  expect(onUpdated).toHaveBeenCalled();
});

it('saves without asking when every permission is already saved, and can restore the default', async () => {
  const fetchProfile = stubProfileApi();
  const client = fakeClient([]);
  render(<ImeProfileDialog graph={graph} hasDrafts={false} onClose={vi.fn()} client={client as unknown as ExternalClient} />);
  await screen.findByText('追加で必要な許可はありません。');
  fireEvent.click(screen.getByRole('button', { name: 'IMEで使う' }));
  await screen.findByText('IMEに反映しました。次にIMEを選び直したときから、このグラフで変換します。');
  expect(client.approve).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: '最初の構成に戻す' }));
  await screen.findByText('次にIMEを選び直したときから、最初の構成（公式辞書での変換）に戻ります。');
  expect(fetchProfile.mock.calls.some(([, request]) => request.method === 'DELETE')).toBe(true);
});

it('waits for the editor connection to close before checking the graph', async () => {
  stubProfileApi();
  let calls = 0;
  const client = fakeClient([], async () => {
    if (calls++ === 0) throw new ExternalApiError('external-owned', '他の接続を終了するまでお待ちください。', false);
    return { connectionId: '5', status: {} };
  });
  render(<ImeProfileDialog graph={graph} hasDrafts={false} onClose={vi.fn()} client={client as unknown as ExternalClient} />);
  await screen.findByText('追加で必要な許可はありません。');
  expect(client.open).toHaveBeenCalledTimes(2);
});

it('cannot be used without a connected IME output node or with unapplied settings', async () => {
  stubProfileApi();
  const client = fakeClient([]);
  const single: Graph = { version: 1, nodes: [{ id: 'convert', kind: 'test.convert', version: 1 }], edges: [] };
  const { rerender } = render(<ImeProfileDialog graph={single} hasDrafts={false} onClose={vi.fn()} client={client as unknown as ExternalClient} />);
  await screen.findByText('グラフにIME出力ノードを追加してください。');
  expect((screen.getByRole('button', { name: 'IMEで使う' }) as HTMLButtonElement).disabled).toBe(true);
  rerender(<ImeProfileDialog graph={{ ...single, nodes: [...single.nodes, { id: 'ime', kind: 'ime.output', version: 1 }] }}
    hasDrafts={false} onClose={vi.fn()} client={client as unknown as ExternalClient} />);
  await screen.findByText('IME出力ノードの text に確定文字列をつないでください。');
  rerender(<ImeProfileDialog graph={graph} hasDrafts onClose={vi.fn()} client={client as unknown as ExternalClient} />);
  await screen.findByText('まだ適用していない変更があります。「設定を適用」または「JSON を適用」で確定してから、もう一度押してください。');
  expect((screen.getByRole('button', { name: 'IMEで使う' }) as HTMLButtonElement).disabled).toBe(true);
  expect((screen.getByRole('button', { name: '閉じる' }) as HTMLButtonElement).disabled).toBe(false);
  expect(client.open).not.toHaveBeenCalled();
});

it('switches the candidate display by exchanging the IME output node and requires preedit for segments', async () => {
  stubProfileApi();
  const client = fakeClient([]);
  const edge = (port: string, to: string) => ({ from: { node: 'convert', port }, to: { node: 'ime', port: to } });
  const make = (kind: string, edges: Graph['edges']): Graph => ({
    version: 1, nodes: [{ id: 'convert', kind: 'test.convert', version: 1 }, { id: 'ime', kind, version: 1 }], edges,
  });
  const { rerender } = render(<ImeProfileDialog graph={make('ime.output.horizontal-list', [edge('readable', 'text')])}
    hasDrafts={false} onClose={vi.fn()} client={client as unknown as ExternalClient} />);
  await screen.findByText('IME出力（横一覧）');
  rerender(<ImeProfileDialog graph={make('ime.output.segment-tree', [edge('readable', 'text'), edge('tree', 'segments')])}
    hasDrafts={false} onClose={vi.fn()} client={client as unknown as ExternalClient} />);
  await screen.findByText('文節をつなぐときは、入力中の表示（preedit）もつないでください。');
  expect((screen.getByRole('button', { name: 'IMEで使う' }) as HTMLButtonElement).disabled).toBe(true);
  rerender(<ImeProfileDialog graph={make('ime.output.segment-tree',
    [edge('readable', 'text'), edge('kana', 'preedit'), edge('tree', 'segments')])} hasDrafts={false} onClose={vi.fn()} client={client as unknown as ExternalClient} />);
  await screen.findByText('IME出力（文節ツリー）');
  expect(screen.getByText('convert / tree')).toBeTruthy();
  await waitFor(() => expect((screen.getByRole('button', { name: 'IMEで使う' }) as HTMLButtonElement).disabled).toBe(false));
});

it('shows the learning reading and requires candidates for it (#414)', async () => {
  stubProfileApi();
  const client = fakeClient([]);
  const edge = (port: string, to: string) => ({ from: { node: 'convert', port }, to: { node: 'ime', port: to } });
  const make = (edges: Graph['edges']): Graph => ({
    version: 1, nodes: [{ id: 'convert', kind: 'test.convert', version: 1 }, { id: 'ime', kind: 'ime.output', version: 1 }], edges,
  });
  const { rerender } = render(<ImeProfileDialog graph={make([edge('readable', 'text'), edge('kana', 'reading')])}
    hasDrafts={false} onClose={vi.fn()} client={client as unknown as ExternalClient} />);
  await screen.findByText('読み（reading）をつなぐときは、候補（candidates）もつないでください。');
  expect((screen.getByRole('button', { name: 'IMEで使う' }) as HTMLButtonElement).disabled).toBe(true);
  rerender(<ImeProfileDialog graph={make([edge('readable', 'text'), edge('choices', 'candidates'), edge('kana', 'reading')])}
    hasDrafts={false} onClose={vi.fn()} client={client as unknown as ExternalClient} />);
  await screen.findByText('convert / kana');
  rerender(<ImeProfileDialog graph={make([edge('readable', 'text'), edge('choices', 'candidates')])}
    hasDrafts={false} onClose={vi.fn()} client={client as unknown as ExternalClient} />);
  await screen.findByText('つながっていない（学習しない）');
});

it('rechecks the graph the IME uses without saving a profile when none was saved', async () => {
  const fetchProfile = stubProfileApi();
  const client = fakeClient([{ id: id(1), kind: 'execute', packageId: 'p', nodes: ['convert'], source: null }]);
  const edited: Graph = { version: 1, nodes: [], edges: [] };
  render(<ImeProfileDialog graph={edited} hasDrafts target={{ graph, saved: false }} onClose={vi.fn()} client={client as unknown as ExternalClient} />);
  await screen.findByText('IMEがいま使っているグラフの許可を確かめます。アップデートなどでノードの中身が変わると、確認し直しが必要になります。');
  fireEvent.click(await screen.findByRole('button', { name: '許可してIMEで使う' }));
  await screen.findByText('IMEに反映しました。次にIMEを選び直したときから、このグラフで変換します。');
  expect(client.prepare).toHaveBeenCalledWith('5', graph);
  expect(client.approve).toHaveBeenCalledWith('5', expect.anything(), [id(1)], true);
  expect(fetchProfile.mock.calls.some(([, request]) => request.method === 'PUT')).toBe(false);
});

it('turns dictionary learning on in the graph and erases a learning target only after confirming (#417)', async () => {
  stubProfileApi();
  const client = { ...fakeClient([]), learningErase: vi.fn(async () => undefined) };
  const kana: Graph = {
    version: 1,
    nodes: [{ id: 'kana', kind: 'text.romaji-to-hiragana', version: 1 }, ...graph.nodes],
    edges: graph.edges.filter(edge => edge.to.port !== 'preedit'),
  };
  const onGraph = vi.fn();
  const definitions = [{ kind: 'experimental.learning-rerank', version: 1, inputs: [], outputs: [], defaultConfig: {}, configSchema: {} }];
  render(<ImeProfileDialog graph={kana} hasDrafts={false} onClose={vi.fn()} client={client as unknown as ExternalClient}
    definitions={definitions as never} filename="仕事.json" onGraph={onGraph} />);
  await screen.findByRole('button', { name: 'IMEで使う' });
  expect((screen.getByRole('textbox', { name: '学習先の名前' }) as HTMLInputElement).value).toBe('仕事');
  fireEvent.click(screen.getByRole('radio', { name: /オン/ }));
  fireEvent.click(screen.getByRole('button', { name: 'グラフに反映' }));
  expect(onGraph).toHaveBeenCalledTimes(1);
  const next = onGraph.mock.calls[0][0] as Graph;
  expect(next.nodes.map(node => node.kind)).toEqual(expect.arrayContaining(['learn.commit', 'learn.store', 'learn.lookup', 'experimental.learning-rerank']));
  // 消すのは確認してから。
  fireEvent.click(screen.getByRole('button', { name: '学習先「仕事」の学習を消す' }));
  expect(client.learningErase).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole('button', { name: 'やめる' }));
  fireEvent.click(screen.getByRole('button', { name: '学習先「仕事」の学習を消す' }));
  fireEvent.click(screen.getByRole('button', { name: '消す' }));
  await screen.findByText('学習先「仕事」で覚えた内容を消しました。');
  expect(client.learningErase).toHaveBeenCalledWith('5', '仕事');
});

it('explains why learning cannot be wired without a reading and keeps reference-only off without the reorder node', async () => {
  stubProfileApi();
  const client = fakeClient([]);
  const onGraph = vi.fn();
  render(<ImeProfileDialog graph={graph} hasDrafts={false} onClose={vi.fn()} client={client as unknown as ExternalClient} onGraph={onGraph} />);
  await screen.findByRole('button', { name: 'IMEで使う' });
  expect((screen.getByRole('radio', { name: /参照のみ/ }) as HTMLInputElement).disabled).toBe(true);
  expect((screen.getByRole('textbox', { name: '学習先の名前' }) as HTMLInputElement).value).toBe('default');
  fireEvent.click(screen.getByRole('radio', { name: /オン/ }));
  fireEvent.click(screen.getByRole('button', { name: 'グラフに反映' }));
  expect(onGraph).not.toHaveBeenCalled();
  expect(screen.getByRole('alert').textContent).toContain('読み');
});

it('adds the personal dictionary to the graph only when the merge Node is installed (#418)', async () => {
  stubProfileApi();
  const client = fakeClient([]);
  const kana: Graph = {
    version: 1,
    nodes: [{ id: 'kana', kind: 'text.romaji-to-hiragana', version: 1 }, ...graph.nodes],
    edges: graph.edges.filter(edge => edge.to.port !== 'preedit'),
  };
  const onGraph = vi.fn();
  const first = render(<ImeProfileDialog graph={kana} hasDrafts={false} onClose={vi.fn()} client={client as unknown as ExternalClient} onGraph={onGraph} />);
  await screen.findByRole('button', { name: 'IMEで使う' });
  expect((screen.getByRole('checkbox', { name: '候補に個人辞書の語を出す' }) as HTMLInputElement).disabled).toBe(true);
  expect(screen.getByText(/「候補統合」ノードが導入されていない/)).toBeTruthy();
  first.unmount();
  const definitions = [{ kind: 'experimental.choice-merge', version: 1, inputs: [], outputs: [], defaultConfig: {}, configSchema: {} }];
  render(<ImeProfileDialog graph={kana} hasDrafts={false} onClose={vi.fn()} client={client as unknown as ExternalClient} definitions={definitions as never} onGraph={onGraph} />);
  await screen.findByRole('button', { name: 'IMEで使う' });
  fireEvent.click(screen.getByRole('checkbox', { name: '候補に個人辞書の語を出す' }));
  fireEvent.change(screen.getByRole('textbox', { name: '個人辞書の名前' }), { target: { value: '仕事' } });
  fireEvent.click(screen.getByRole('button', { name: '個人辞書をグラフに反映' }));
  const next = onGraph.mock.calls[0][0] as Graph;
  expect(next.nodes.find(node => node.kind === 'personal.lookup')?.config).toEqual({ dictionary: '仕事' });
  expect(next.edges.find(edge => edge.to.node === 'ime' && edge.to.port === 'candidates')?.from).toEqual({ node: 'personal-merge', port: 'out' });
});
