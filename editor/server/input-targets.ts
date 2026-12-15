import { lstat, readdir, readFile, unlink } from 'node:fs/promises';
import { join } from 'node:path';

/**
 * Applications where DIY IME was used (#410, docs/input-target-identification.md).
 * The IME writes one small file per application under <data>/input-targets holding only an
 * identifier: `exe:<file name>` or `app:<packaged application id>`. No text, title or folder.
 * The Editor lists them for app conditions (#411) and lets the user delete them.
 */
export const INPUT_TARGET_DIRECTORY = 'input-targets';
const MAX_ENTRIES = 256, MAX_ID_BYTES = 640;
const ENTRY = /^[0-9a-f]{16}\.txt$/;
const ID = /^(exe:[^\\/:"<>|\p{Cc}]{1,156}\.exe|app:[^\\/:"<>|\p{Cc}]{1,160})$/u;

export type InputTarget = { id: string; kind: 'exe' | 'app'; name: string; lastUsed: string };

const missing = (error: unknown) => (error as NodeJS.ErrnoException).code === 'ENOENT';

async function entries(dataRoot: string): Promise<{ file: string; id: string; modified: number }[]> {
  const directory = join(dataRoot, INPUT_TARGET_DIRECTORY);
  let names: string[];
  try {
    const info = await lstat(directory);
    if (!info.isDirectory()) return [];
    names = await readdir(directory);
  } catch (error) { if (missing(error)) return []; throw error; }
  const found = [];
  for (const name of names.filter(name => ENTRY.test(name)).slice(0, MAX_ENTRIES)) {
    const file = join(directory, name);
    try {
      const info = await lstat(file);
      if (!info.isFile() || info.size > MAX_ID_BYTES) continue;
      const id = await readFile(file, 'utf8');
      if (ID.test(id)) found.push({ file, id, modified: info.mtimeMs });
    } catch (error) { if (!missing(error)) throw error; }
  }
  return found;
}

/** Recently used first. Unreadable or foreign entries are skipped, never shown raw. */
export async function listInputTargets(dataRoot: string): Promise<InputTarget[]> {
  return (await entries(dataRoot))
    .sort((a, b) => b.modified - a.modified || a.id.localeCompare(b.id))
    .map(({ id, modified }) => {
      const kind = id.startsWith('exe:') ? 'exe' : 'app';
      const rest = id.slice(4);
      // Packaged ids show the package name without the publisher hash; the full id stays in `id`.
      const name = kind === 'exe' ? rest : rest.split('!')[0].split('_')[0];
      return { id, kind, name, lastUsed: new Date(modified).toISOString() };
    });
}

/** Delete one remembered application, or all of them when `id` is null. Returns the number removed. */
export async function forgetInputTargets(dataRoot: string, id: string | null): Promise<number> {
  let removed = 0;
  for (const entry of await entries(dataRoot)) {
    if (id !== null && entry.id !== id) continue;
    try { await unlink(entry.file);removed++; } catch (error) { if (!missing(error)) throw error; }
  }
  return removed;
}
