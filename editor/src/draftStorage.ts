/** localStorage key of the current graph draft: { graph, positions, name }. */
export const DRAFT_STORAGE = 'diy-ime2.editor.v1';

/** The saved draft as graph JSON, or null when this browser has none. */
export function savedDraft(): { name: string; json: string } | null {
  try {
    const stored = JSON.parse(localStorage.getItem(DRAFT_STORAGE) ?? 'null') as { graph?: unknown; name?: unknown } | null;
    if (!stored || typeof stored.graph !== 'object' || !stored.graph) return null;
    const name = typeof stored.name === 'string' && stored.name ? stored.name : 'untitled.json';
    return { name: name.endsWith('.json') ? name : `${name}.json`, json: JSON.stringify(stored.graph, null, 2) + '\n' };
  } catch { return null; }
}
