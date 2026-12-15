import { randomUUID } from 'node:crypto';
import { lstat, open, rename, unlink } from 'node:fs/promises';
import { join } from 'node:path';
import { emptyConditions, parseAppConditions, type AppConditions } from '../src/appConditions.ts';

/**
 * アプリの条件（#411）。このPCだけの設定で、グラフや共有ファイルには書かない。
 * IMEも同じファイルを読み、未登録の条件があるグラフを使わない。
 */
export const APP_CONDITIONS_FILE = 'app-conditions.json';
export const MAX_APP_CONDITIONS_BYTES = 256 * 1024;
const missing = (error: unknown) => (error as NodeJS.ErrnoException).code === 'ENOENT';

export async function readAppConditions(dataRoot: string): Promise<AppConditions> {
  const path = join(dataRoot, APP_CONDITIONS_FILE);
  try {
    if (!(await lstat(path)).isFile()) throw Error('app conditions unavailable');
    const file = await open(path, 'r');
    try {
      const bytes = Buffer.alloc(MAX_APP_CONDITIONS_BYTES + 1);
      let size = 0;
      while (size < bytes.length) {
        const { bytesRead } = await file.read(bytes, size, bytes.length - size, size);
        if (!bytesRead) break;
        size += bytesRead;
      }
      if (size > MAX_APP_CONDITIONS_BYTES) throw Error('app conditions are too large');
      return parseAppConditions(JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(bytes.subarray(0, size))));
    } finally {
      await file.close();
    }
  } catch (error) {
    if (missing(error)) return emptyConditions();
    throw error;
  }
}

export async function saveAppConditions(dataRoot: string, conditions: AppConditions): Promise<void> {
  const contents = JSON.stringify(parseAppConditions(conditions));
  if (Buffer.byteLength(contents) > MAX_APP_CONDITIONS_BYTES) throw Error('app conditions are too large');
  const draft = join(dataRoot, `app-conditions-${randomUUID()}.tmp`);
  const file = await open(draft, 'wx', 0o600);
  try {
    try {
      await file.writeFile(contents);
      await file.sync();
    } finally {
      await file.close();
    }
    await rename(draft, join(dataRoot, APP_CONDITIONS_FILE));
  } catch (error) {
    await unlink(draft).catch(() => {});
    throw error;
  }
}
