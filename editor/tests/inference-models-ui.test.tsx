// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import InferenceModels from '../src/InferenceModels';

afterEach(() => { cleanup(); vi.unstubAllGlobals(); vi.restoreAllMocks(); });

const zenz = { sha256: 'a'.repeat(64), profile: 'zenz', name: 'zenz-v3', bytes: 72298816, note: 'Hugging Face, CC-BY-SA 4.0' };

it('lists, registers and removes user-provided models through the trusted manager routes', async () => {
  let models: unknown[] = [];
  let selected: string | null = null;
  const calls: { url: string; init?: RequestInit }[] = [];
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    calls.push({ url, init });
    if (url === '/api/node-packages/models' && !init) return Response.json({ ok: true, data: { models } });
    if (url === '/api/inference/selection' && !init) return Response.json({ model: selected });
    if (url === '/api/inference/selection') { selected = JSON.parse(String(init!.body)).model; return Response.json({ model: selected, restartRequired: false }); }
    if (url === '/api/node-packages/models') { models = [zenz]; return Response.json({ ok: true, data: { model: zenz } }); }
    if (url === '/api/node-packages/models/remove') { models = []; return Response.json({ ok: true, data: { removed: true } }); }
    return Response.json({ error: { message: 'unexpected' } }, { status: 404 });
  }));
  vi.spyOn(window, 'confirm').mockReturnValue(true);
  render(<InferenceModels />);
  await screen.findByText('登録されたモデルはありません。');
  const file = new File([new Uint8Array([71, 71, 85, 70])], 'zenz.gguf');
  fireEvent.change(screen.getByLabelText('モデルファイル（.gguf）'), { target: { files: [file] } });
  fireEvent.change(screen.getByLabelText('覚え書き（入手元・ライセンス）'), { target: { value: zenz.note } });
  fireEvent.click(screen.getByRole('button', { name: 'モデルを登録' }));
  // 使うモデルがまだないので、登録したモデルをそのまま使う（#352 案D）。
  await screen.findByText(/モデル「zenz-v3」を登録し、LLM変換に使う設定にしました。/);
  expect(selected).toBe(zenz.sha256);
  const upload = calls.find(call => call.init?.method === 'POST' && call.url === '/api/node-packages/models')!;
  expect((upload.init!.headers as Record<string, string>)['Content-Type']).toBe('application/octet-stream');
  expect(decodeURIComponent((upload.init!.headers as Record<string, string>)['X-Model-Note'])).toBe(zenz.note);
  await screen.findByText('68.9 MB');
  await screen.findByText('LLM変換に使用中');
  fireEvent.click(screen.getByRole('button', { name: '使うのをやめる' }));
  await screen.findByRole('button', { name: 'LLM変換に使う' });
  expect(selected).toBe(null);
  fireEvent.click(screen.getByRole('button', { name: 'LLM変換に使う' }));
  await screen.findByText('LLM変換に使用中');
  expect(selected).toBe(zenz.sha256);
  fireEvent.click(screen.getByRole('button', { name: '登録を解除' }));
  await screen.findByText('モデルの登録を解除しました。');
  const removal = calls.find(call => call.url === '/api/node-packages/models/remove')!;
  expect(JSON.parse(String(removal.init!.body))).toEqual({ sha256: zenz.sha256 });
  await waitFor(() => expect(screen.getByText('登録されたモデルはありません。')).toBeTruthy());
});

it('refuses a manager reply that is not a model record', async () => {
  vi.stubGlobal('fetch', vi.fn(async () => Response.json({ ok: true, data: { models: [{ ...zenz, path: 'C:/private/model.gguf' }] } })));
  render(<InferenceModels />);
  await screen.findByText('モデルの一覧を確認できません。');
});
