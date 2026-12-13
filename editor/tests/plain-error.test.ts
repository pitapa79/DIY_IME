import { expect, it } from 'vitest';
import { plainError } from '../src/plainError';

it('explains known Host messages in plain Japanese and keeps the original for diagnosis', () => {
  expect(plainError('required inference provider is not configured')).toBe('LLM変換に使うモデルが選ばれていません。「ノードの導入」の「推論モデル」でモデルを登録して、「LLM変換に使う」を押してください。（詳細: required inference provider is not configured）');
  expect(plainError('inference request deadline elapsed')).toMatch(/^LLM変換が時間内に終わりませんでした。/);
  expect(plainError('まだ適用していない変更があります。')).toBe('まだ適用していない変更があります。');
});
