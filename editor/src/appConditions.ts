import type { Graph } from './model';

/**
 * アプリの条件（#411）。「APEX = r5apex.exe」のような条件名とアプリ識別子の対応。
 * このPCの設定（<data>/app-conditions.json）だけに保存し、グラフには条件名だけを置く。
 * 1つのアプリは1つの条件にだけ入れられる。
 */
export const ROUTE_APP_KIND = 'route.app';
export const ROUTE_MERGE_KIND = 'route.merge';
export const ROUTE_DEFAULT = 'default';
export const ROUTE_PORTS = ['route1', 'route2', 'route3', 'route4', 'route5', 'route6', 'route7'] as const;
export const MAX_CONDITION_CHARS = 32;
export const MAX_CONDITIONS = 64, MAX_APPS_PER_CONDITION = 64;
/** #410 の記録と同じ識別子の形（exe:<ファイル名> または app:<パッケージアプリID>）。 */
export const APP_ID = /^(exe:[^\\/:"<>|\p{Cc}]{1,156}\.exe|app:[^\\/:"<>|\p{Cc}]{1,160})$/u;

export interface AppCondition { name: string; apps: string[] }
export interface AppConditions { version: 1; conditions: AppCondition[] }
export interface Route { port: string; condition: string }

const exact = (value: unknown, keys: string[]): value is Record<string, unknown> =>
  !!value && typeof value === 'object' && !Array.isArray(value)
  && Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key));

/** 本体の route::valid_condition と同じ規則。 */
export function validCondition(name: unknown): name is string {
  if (typeof name !== 'string') return false;
  const count = [...name].length;
  return count >= 1 && count <= MAX_CONDITION_CHARS && name.trim() === name && !/\p{Cc}/u.test(name);
}

/** 設定ファイルの検査。不正なら理由を投げる。 */
export function parseAppConditions(value: unknown): AppConditions {
  if (!exact(value, ['version', 'conditions']) || value.version !== 1 || !Array.isArray(value.conditions)) throw Error('アプリの条件の形式が正しくありません。');
  if (value.conditions.length > MAX_CONDITIONS) throw Error(`条件は${MAX_CONDITIONS}個までです。`);
  const names = new Set<string>(), apps = new Map<string, string>();
  const conditions = value.conditions.map(condition => {
    if (!exact(condition, ['name', 'apps']) || !validCondition(condition.name) || !Array.isArray(condition.apps)) throw Error('条件名は1〜32文字で、前後に空白を入れないでください。');
    if (names.has(condition.name)) throw Error(`条件名「${condition.name}」が重複しています。`);
    names.add(condition.name);
    if (condition.apps.length > MAX_APPS_PER_CONDITION) throw Error(`1つの条件に入れられるアプリは${MAX_APPS_PER_CONDITION}個までです。`);
    for (const app of condition.apps) {
      if (typeof app !== 'string' || !APP_ID.test(app)) throw Error('アプリの指定が正しくありません。');
      const other = apps.get(app);
      if (other !== undefined) throw Error(other === condition.name ? `「${condition.name}」に同じアプリが2回入っています。` : `同じアプリを「${other}」と「${condition.name}」の両方に入れることはできません。`);
      apps.set(app, condition.name);
    }
    return { name: condition.name, apps: [...condition.apps] as string[] };
  });
  return { version: 1, conditions };
}

export const emptyConditions = (): AppConditions => ({ version: 1, conditions: [] });

/** グラフの「アプリで分岐」の枝と条件名。分岐がなければ null。 */
export function graphRoutes(graph: Graph): Route[] | null {
  const app = graph.nodes.find(node => node.kind === ROUTE_APP_KIND);
  if (!app) return null;
  const routes = (app.config as { routes?: unknown } | undefined)?.routes;
  return Array.isArray(routes) ? routes.filter((r): r is Route => exact(r, ['port', 'condition']) && typeof r.port === 'string' && typeof r.condition === 'string') : [];
}

/**
 * グラフの条件名のうち、このPCでアプリが1つも登録されていないもの。
 * 1つでもあれば、そのグラフはIMEで使えない（#411 メンテナー決定）。
 */
export function unresolvedConditions(graph: Graph, settings: AppConditions): string[] {
  const routes = graphRoutes(graph) ?? [];
  return routes.map(route => route.condition)
    .filter(name => !settings.conditions.some(condition => condition.name === name && condition.apps.length > 0));
}

/** アプリ識別子の表示名。#410 の一覧と同じ（パッケージアプリは発行元を除いた名前）。 */
export function appLabel(id: string): string {
  const rest = id.slice(4);
  return id.startsWith('exe:') ? rest : rest.split('!')[0].split('_')[0];
}
