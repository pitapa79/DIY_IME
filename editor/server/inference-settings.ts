import { readFile, rename, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';

/**
 * Local inference selection (#309/#310). Writes only the `inference` entry of settings.json with
 * a registered model hash and fixed, conservative limits. Other settings are kept unchanged.
 * The Editor uses it from its next Host start without an application restart (#352); the IME reads it at its next Host start.
 */
export const INFERENCE_BINDING = 'zenz';
export const DEFAULT_INFERENCE = {
  binding: { threads: 4, context: 512, memoryBytes: 1073741824 },
  limits: { maxCalls: 2, maxRequestBytes: 4096, maxContinuationBytes: 4096, requestMs: 3000, budgetMs: 10000 },
};
const hash = (value: unknown): value is string => typeof value === 'string' && /^[a-f0-9]{64}$/.test(value);

async function readSettings(dataRoot: string): Promise<Record<string, unknown>> {
  try {
    const text = await readFile(join(dataRoot, 'settings.json'), 'utf8');
    if (Buffer.byteLength(text) > 1024 * 1024) throw Error('settings too large');
    const value: unknown = JSON.parse(text);
    if (!value || typeof value !== 'object' || Array.isArray(value)) throw Error('invalid settings');
    return value as Record<string, unknown>;
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return {};
    throw error;
  }
}

async function registeredModels(dataRoot: string): Promise<string[]> {
  try {
    const registry = JSON.parse(await readFile(join(dataRoot, 'models', 'models.json'), 'utf8')) as { models?: { sha256?: unknown }[] };
    return (registry.models ?? []).map(model => model.sha256).filter(hash);
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return [];
    throw error;
  }
}

/** The validated `inference` entry of settings.json, or undefined when LLM conversion is off. */
export async function inferenceSettings(dataRoot: string): Promise<unknown> {
  const local = (await readSettings(dataRoot)).inference;
  if (local === undefined) return undefined;
  if (!local || typeof local !== 'object' || Array.isArray(local) || Object.keys(local).some(k => k !== 'bindings' && k !== 'limits')) throw Error('invalid inference settings');
  return local;
}

/** The model hash currently selected for LLM conversion, or null. */
export async function selectedModel(dataRoot: string): Promise<string | null> {
  const inference = (await readSettings(dataRoot)).inference as { bindings?: Record<string, { model?: unknown }> } | undefined;
  const model = inference?.bindings?.[INFERENCE_BINDING]?.model;
  return hash(model) ? model : null;
}

/** Select a registered model (or null to turn local inference off). */
export async function selectModel(dataRoot: string, model: string | null): Promise<void> {
  if (model !== null && (!hash(model) || !(await registeredModels(dataRoot)).includes(model))) {
    throw Object.assign(Error('登録済みのモデルを選んでください。'), { status: 422 });
  }
  const settings = await readSettings(dataRoot);
  if (model === null) delete settings.inference;
  else settings.inference = { bindings: { [INFERENCE_BINDING]: { model, ...DEFAULT_INFERENCE.binding } }, limits: DEFAULT_INFERENCE.limits };
  const draft = join(dataRoot, `settings-${randomUUID()}.tmp`);
  await writeFile(draft, JSON.stringify(settings, null, 2), { flag: 'wx', mode: 0o600 });
  await rename(draft, join(dataRoot, 'settings.json'));
}
