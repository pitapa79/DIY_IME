import { uniqueKeys } from '../src/resources.ts';
import { randomUUID } from 'node:crypto';
import { lstat, open, rename, unlink } from 'node:fs/promises';
import { join } from 'node:path';
import { parseImeProfile, type ImeProfile } from '../src/imeProfile.ts';

export const MAX_IME_PROFILE_BYTES = 1024 * 1024;
const PROFILE_FILE = 'ime-profile.json';
const missing = (error: unknown) => (error as NodeJS.ErrnoException).code === 'ENOENT';

export async function readImeProfile(dataRoot: string): Promise<ImeProfile | null> {
  const path = join(dataRoot, PROFILE_FILE);
  try {
    if (!(await lstat(path)).isFile()) throw Error('IME profile unavailable');
    const file = await open(path, 'r');
    try {
      const bytes = Buffer.alloc(MAX_IME_PROFILE_BYTES + 1);
      let size = 0;
      while (size < bytes.length) {
        const { bytesRead } = await file.read(bytes, size, bytes.length - size, size);
        if (!bytesRead) break;
        size += bytesRead;
      }
      if (size > MAX_IME_PROFILE_BYTES) throw Error('IME profile is too large');
      const text = new TextDecoder('utf-8', { fatal: true }).decode(bytes.subarray(0, size));
      const value = JSON.parse(text);
      uniqueKeys(text);
      return parseImeProfile(value);
    } finally {
      await file.close();
    }
  } catch (error) {
    if (missing(error)) return null;
    throw error;
  }
}

export async function saveImeProfile(
  dataRoot: string,
  profile: ImeProfile,
  withHostReleased: (replace: () => Promise<void>, graph: ImeProfile['graph']) => Promise<void>,
): Promise<void> {
  const contents = JSON.stringify(profile);
  if (Buffer.byteLength(contents) > MAX_IME_PROFILE_BYTES) throw Error('IME profile is too large');
  const draft = join(dataRoot, `ime-profile-${randomUUID()}.tmp`);
  const file = await open(draft, 'wx', 0o600);
  try {
    try {
      await file.writeFile(contents);
      await file.sync();
    } finally {
      await file.close();
    }
    await withHostReleased(() => rename(draft, join(dataRoot, PROFILE_FILE)), profile.graph);
  } catch (error) {
    await unlink(draft).catch(() => {});
    throw error;
  }
}

export async function resetImeProfile(dataRoot: string): Promise<void> {
  await unlink(join(dataRoot, PROFILE_FILE)).catch(error => {
    if (!missing(error)) throw error;
  });
}
