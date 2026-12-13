import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { expect, it } from 'vitest';
import { label } from '../src/model';

// 配布するノードは、画面で種類名（text.zenzai-convert など）ではなく日本語の名前で出す（#352 案E）。
it('names every bundled and optional official node in Japanese', () => {
  const kinds = new Set<string>();
  const walk = (value: unknown): void => {
    if (Array.isArray(value)) value.forEach(walk);
    else if (value && typeof value === 'object') for (const [key, item] of Object.entries(value)) { if (key === 'kind' && typeof item === 'string') kinds.add(item);walk(item); }
  };
  for (const file of ['distribution/official/node-release-index.json', 'distribution/optional/pin.json']) walk(JSON.parse(readFileSync(resolve(process.cwd(), '..', file), 'utf8')));
  expect(kinds.size).toBeGreaterThan(50);
  expect([...kinds].filter(kind => label(kind) === kind)).toEqual([]);
});
