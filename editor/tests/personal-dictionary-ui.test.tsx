// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import PersonalDictionaryDialog from '../src/PersonalDictionaryDialog';
import { ExternalApiError, type ExternalClient, type PersonalAdjustEntry, type PersonalAdjustment, type PersonalEntry, type PersonalWord } from '../src/externalApi';

afterEach(() => cleanup());

/** 本体の保存先の代わり：辞書ごとの語を持つ。 */
function fakeStore() {
  const words = new Map<string, PersonalEntry[]>();
  const adjustments = new Map<string, PersonalAdjustEntry[]>();
  const adjustOf = (dictionary: string) => adjustments.get(dictionary) ?? (adjustments.set(dictionary, []), adjustments.get(dictionary)!);
  const of = (dictionary: string) => words.get(dictionary) ?? (words.set(dictionary, []), words.get(dictionary)!);
  const has = (dictionary: string, word: PersonalWord) => of(dictionary).some(e => e.reading === word.reading && e.surface === word.surface);
  let clock = 1;
  const client = {
    open: vi.fn(async () => ({ connectionId: '5', status: {} })),
    close: vi.fn(async () => undefined),
    personalList: vi.fn(async (_: string, dictionary: string, query: string, offset: number, limit: number) => {
      const found = of(dictionary).filter(e => !query || e.reading.includes(query) || e.surface.includes(query));
      return { total: found.length, entries: found.slice(offset, offset + limit), limit: 50000 };
    }),
    personalAdd: vi.fn(async (_: string, dictionary: string, add: PersonalWord[], dryRun = false) => {
      const fresh = add.filter(word => !has(dictionary, word));
      if (!dryRun) for (const word of fresh) of(dictionary).unshift({ ...word, created: clock, updated: clock++ });
      return { added: fresh.length, existing: add.length - fresh.length };
    }),
    personalUpdate: vi.fn(async (_: string, dictionary: string, from: PersonalWord, to: PersonalWord) => {
      if (has(dictionary, to)) throw new ExternalApiError('personal-exists', 'exists', false);
      const entry = of(dictionary).find(e => e.reading === from.reading && e.surface === from.surface)!;
      Object.assign(entry, to);
    }),
    personalDelete: vi.fn(async (_: string, dictionary: string, remove: PersonalWord[]) => {
      const before = of(dictionary).length;
      words.set(dictionary, of(dictionary).filter(e => !remove.some(w => w.reading === e.reading && w.surface === e.surface)));
      return before - of(dictionary).length;
    }),
    personalAdjustList: vi.fn(async (_: string, dictionary: string, query: string, offset: number, limit: number) => {
      const found = adjustOf(dictionary).filter(e => !query || e.reading.includes(query) || e.surface.includes(query));
      return { total: found.length, entries: found.slice(offset, offset + limit), limit: 50000 };
    }),
    personalAdjustSet: vi.fn(async (_: string, dictionary: string, items: PersonalAdjustment[]) => {
      let set = 0, removed = 0;
      for (const item of items) {
        const rest = adjustOf(dictionary).filter(e => e.reading !== item.reading || e.surface !== item.surface);
        if (item.weight === 0 && !item.suppressed) { removed += adjustOf(dictionary).length - rest.length; adjustments.set(dictionary, rest); continue; }
        adjustments.set(dictionary, [{ ...item, updated: clock++ }, ...rest]);
        set++;
      }
      return { set, removed };
    }),
    personalAdjustDelete: vi.fn(async (_: string, dictionary: string, remove: PersonalWord[] | null) => {
      const before = adjustOf(dictionary).length;
      adjustments.set(dictionary, remove ? adjustOf(dictionary).filter(e => !remove.some(w => w.reading === e.reading && w.surface === e.surface)) : []);
      return before - adjustOf(dictionary).length;
    }),
  };
  return { client, words: of, adjustments: adjustOf };
}

it('registers, edits and deletes a word after confirmation, and closes the connection (#418)', async () => {
  const { client, words } = fakeStore();
  const view = render(<PersonalDictionaryDialog client={client as unknown as ExternalClient} onClose={vi.fn()} />);
  await screen.findByText('0語を登録しています');
  fireEvent.change(screen.getByLabelText('読み'), { target: { value: '漢字' } });
  fireEvent.change(screen.getByLabelText('表記'), { target: { value: 'x' } });
  expect(screen.getByRole('alert').textContent).toContain('ひらがな');
  expect(screen.getByRole('button', { name: '登録' })).toHaveProperty('disabled', true);
  fireEvent.change(screen.getByLabelText('読み'), { target: { value: ' ぴたぱ ' } });
  fireEvent.change(screen.getByLabelText('表記'), { target: { value: 'ピタパ' } });
  fireEvent.click(screen.getByRole('button', { name: '登録' }));
  await screen.findByText('1語を登録しています');
  expect(client.personalAdd).toHaveBeenCalledWith('5', '個人', [{ reading: 'ぴたぱ', surface: 'ピタパ' }]);
  expect(screen.getByText(/を登録しました。次の変換から使われます/)).toBeTruthy();

  fireEvent.click(screen.getByRole('button', { name: '編集' }));
  fireEvent.change(screen.getByLabelText('新しい表記'), { target: { value: 'PITAPA' } });
  fireEvent.click(screen.getByRole('button', { name: '保存' }));
  await screen.findByText('PITAPA');
  expect(words('個人')[0].surface).toBe('PITAPA');

  fireEvent.click(screen.getByRole('button', { name: '削除' }));
  expect(screen.getByText('削除しますか？')).toBeTruthy();
  expect(client.personalDelete).not.toHaveBeenCalled();
  fireEvent.click(screen.getAllByRole('button', { name: '削除' }).at(-1)!);
  await screen.findByText('0語を登録しています');
  view.unmount();
  expect(client.close).toHaveBeenCalledWith('5');
});

it('previews an import with counts before adding anything (#418)', async () => {
  const { client, words } = fakeStore();
  words('個人').push({ reading: 'きょう', surface: '今日', created: 0, updated: 0 });
  const { container } = render(<PersonalDictionaryDialog client={client as unknown as ExternalClient} onClose={vi.fn()} />);
  await screen.findByText('1語を登録しています');
  const file = new File(['ぴたぱ\tピタパ\nきょう\t今日\nぴたぱ\tピタパ\n漢字\t駄目\n'], 'mine.tsv');
  fireEvent.change(container.querySelector('input[type=file]')!, { target: { files: [file] } });
  const preview = await screen.findByRole('region', { name: '読み込みの確認' });
  expect(preview.textContent).toContain('新しく1語');
  expect(preview.textContent).toContain('もう登録されている語：1語');
  expect(preview.textContent).toContain('ファイルの中の重複：1行');
  expect(preview.textContent).toContain('読めない行：1行（4行目');
  // Only dry runs so far.
  expect(words('個人')).toHaveLength(1);
  fireEvent.click(screen.getByRole('button', { name: '追加する' }));
  await screen.findByText('1語を追加しました。');
  expect(words('個人').map(e => e.surface).sort()).toEqual(['ピタパ', '今日']);
});

it('explains a full dictionary in plain words (#418)', async () => {
  const { client } = fakeStore();
  client.personalAdd.mockRejectedValueOnce(new ExternalApiError('personal-full', 'full', false));
  render(<PersonalDictionaryDialog client={client as unknown as ExternalClient} onClose={vi.fn()} />);
  await screen.findByText('0語を登録しています');
  fireEvent.change(screen.getByLabelText('読み'), { target: { value: 'あ' } });
  fireEvent.change(screen.getByLabelText('表記'), { target: { value: '亜' } });
  fireEvent.click(screen.getByRole('button', { name: '登録' }));
  await waitFor(() => expect(screen.getByRole('alert').textContent).toContain('上限'));
});

it('sets, edits and deletes adjustments, and clears them all only after confirmation (#419)', async () => {
  const { client, words, adjustments } = fakeStore();
  words('個人').push({ reading: 'ぴたぱ', surface: 'ピタパ', created: 0, updated: 0 });
  render(<PersonalDictionaryDialog client={client as unknown as ExternalClient} onClose={vi.fn()} />);
  await screen.findByText('0件の調整があります');
  expect(screen.getByText(/ふつうの辞書の語にも効きます/)).toBeTruthy();
  expect(screen.getByText(/出さない ＞ 重み ＞ 学習/)).toBeTruthy();
  fireEvent.change(screen.getByLabelText('調整の読み'), { target: { value: 'こうすい' } });
  fireEvent.change(screen.getByLabelText('調整の表記'), { target: { value: '香水' } });
  fireEvent.change(screen.getByLabelText('重み'), { target: { value: '1001' } });
  expect(screen.getByRole('alert').textContent).toContain('-1000〜1000');
  expect(screen.getByRole('button', { name: '調整を付ける' })).toHaveProperty('disabled', true);
  fireEvent.change(screen.getByLabelText('重み'), { target: { value: '300' } });
  fireEvent.click(screen.getByRole('button', { name: '調整を付ける' }));
  await screen.findByText('1件の調整があります');
  expect(client.personalAdjustSet).toHaveBeenCalledWith('5', '個人', [{ reading: 'こうすい', surface: '香水', weight: 300, suppressed: false }]);
  fireEvent.change(screen.getByLabelText('調整の読み'), { target: { value: 'こうすい' } });
  fireEvent.change(screen.getByLabelText('調整の表記'), { target: { value: '洪水' } });
  fireEvent.change(screen.getByLabelText('重み'), { target: { value: '0' } });
  fireEvent.click(screen.getByLabelText('出さない'));
  fireEvent.click(screen.getByRole('button', { name: '調整を付ける' }));
  await screen.findByText('2件の調整があります');
  expect(adjustments('個人')[0]).toMatchObject({ surface: '洪水', weight: 0, suppressed: true });

  const table = document.querySelector('.personal-adjustments')!;
  const row = [...table.querySelectorAll('tr')].find(tr => tr.textContent?.includes('香水'))!;
  fireEvent.click([...row.querySelectorAll('button')].find(b => b.textContent === '編集')!);
  fireEvent.change(screen.getByLabelText('新しい重み'), { target: { value: '-20' } });
  fireEvent.click(screen.getAllByRole('button', { name: '保存' }).at(-1)!);
  await waitFor(() => expect(adjustments('個人').find(e => e.surface === '香水')?.weight).toBe(-20));

  const hidden = [...document.querySelectorAll('.personal-adjustments tr')].find(tr => tr.textContent?.includes('洪水'))!;
  fireEvent.click([...hidden.querySelectorAll('button')].find(b => b.textContent === '削除')!);
  await screen.findByText('1件の調整があります');
  expect(client.personalAdjustDelete).toHaveBeenCalledWith('5', '個人', [{ reading: 'こうすい', surface: '洪水' }]);

  fireEvent.click(screen.getByRole('button', { name: '調整をすべて消す' }));
  expect(screen.getByRole('region', { name: '調整をすべて消す確認' }).textContent).toContain('登録した語と学習は消えません');
  expect(client.personalAdjustDelete).toHaveBeenCalledTimes(1);
  fireEvent.click(screen.getByRole('button', { name: 'すべて消す' }));
  await screen.findByText('0件の調整があります');
  expect(client.personalAdjustDelete).toHaveBeenLastCalledWith('5', '個人', null);
  expect(words('個人')).toHaveLength(1);
});
