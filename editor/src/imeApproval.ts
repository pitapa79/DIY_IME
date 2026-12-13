import { api } from './api';
import { ExternalApiError, type ExternalClient } from './externalApi';
import { parseImeProfile } from './imeProfile';
import { parseGraph, type Definition, type Graph } from './model';

const pause = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));

/** 実行Hostへの接続は1つだけ。ほかの画面の接続が閉じ終わるまで少し待ってから開く。 */
/** 実行Hostの設定（使うLLMのモデルなど）が変わったことを、開いている接続に知らせるイベント名。 */
export const HOST_CONFIG_CHANGED = 'diyime:host-config-changed';

export async function openWhenFree(client: ExternalClient, active: () => boolean = () => true) {
  for (let attempt = 0; ; attempt++) {
    try { return await client.open(); }
    catch (error) {
      if (!(error instanceof ExternalApiError) || error.code !== 'external-owned' || attempt >= 40 || !active()) throw error;
      await pause(250);
    }
  }
}

/** IMEが実際に使うグラフ。保存した構成がなければ、最初の構成（公式辞書）。 */
export async function imeGraph(signal?: AbortSignal): Promise<{ graph: Graph; saved: boolean }> {
  const response = await fetch('/api/ime/profile', { signal });
  if (!response.ok) throw Error('IMEの設定を読み込めませんでした。');
  const { profile } = await response.json() as { profile: unknown };
  if (profile !== null) return { graph: parseImeProfile(profile).graph, saved: true };
  return { graph: parseGraph(JSON.stringify(await api.sample('official-dictionary'))), saved: false };
}

/**
 * IMEのグラフに、保存されていない許可があるか（#352 案C）。
 * アップデートでノードの中身が変わると、許可は確認し直しになる。ここでは確かめるだけで、許可はしない。
 */
export async function imeNeedsApproval(client: ExternalClient, graph: Graph, active: () => boolean = () => true): Promise<boolean> {
  return (await startupCheck(client, graph, active)).needsApproval;
}

/**
 * 起動時に1回だけ接続して、ノードの情報（キャンバスに描くため）と、IMEのグラフに確認し直しの許可があるかを調べる（#352 案C・E）。
 * 許可はしない。接続は必ず閉じ、IMEや実行欄に譲る。
 */
export async function startupCheck(client: ExternalClient, graph: Graph, active: () => boolean = () => true): Promise<{ definitions: Definition[]; needsApproval: boolean }> {
  const { connectionId } = await openWhenFree(client, active);
  try {
    const { definitions } = await client.definitions(connectionId);
    const review = await client.prepare(connectionId, graph);
    return { definitions, needsApproval: review.missing.length > 0 };
  } finally {
    await client.close(connectionId).catch(() => {});
  }
}
