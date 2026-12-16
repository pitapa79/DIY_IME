import type { Graph } from './model';

/**
 * アプリの条件（#411）。「APEX = r5apex.exe」のような条件名とアプリ識別子の対応。
 * このPCの設定（<data>/app-conditions.json）だけに保存し、グラフには条件名だけを置く。
 * 1つのアプリを複数の条件に入れてよいが、同じ分岐の中で2つの条件に当たるグラフはIMEで使えない（#471）。
 */
export const ROUTE_APP_KIND = 'route.app';
export const ROUTE_MERGE_KIND = 'route.merge';
export const ROUTE_DEFAULT = 'default';
export const ROUTE_PORTS = ['route1', 'route2', 'route3', 'route4', 'route5', 'route6', 'route7', 'route8',
  'route9', 'route10', 'route11', 'route12', 'route13', 'route14', 'route15'] as const;
/** グラフに置ける「アプリで分岐」の数（本体の MAX_ROUTE_APPS と同じ）。 */
export const MAX_ROUTE_APPS = 8;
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
  const names = new Set<string>();
  const conditions = value.conditions.map(condition => {
    if (!exact(condition, ['name', 'apps']) || !validCondition(condition.name) || !Array.isArray(condition.apps)) throw Error('条件名は1〜32文字で、前後に空白を入れないでください。');
    if (names.has(condition.name)) throw Error(`条件名「${condition.name}」が重複しています。`);
    names.add(condition.name);
    if (condition.apps.length > MAX_APPS_PER_CONDITION) throw Error(`1つの条件に入れられるアプリは${MAX_APPS_PER_CONDITION}個までです。`);
    const apps = new Set<string>();
    for (const app of condition.apps) {
      if (typeof app !== 'string' || !APP_ID.test(app)) throw Error('アプリの指定が正しくありません。');
      if (apps.has(app)) throw Error(`「${condition.name}」に同じアプリが2回入っています。`);
      apps.add(app);
    }
    return { name: condition.name, apps: [...condition.apps] as string[] };
  });
  return { version: 1, conditions };
}

export const emptyConditions = (): AppConditions => ({ version: 1, conditions: [] });

/** 「アプリで分岐」ノードの枝と条件名。 */
export function nodeRoutes(node: { config?: unknown }): Route[] {
  const routes = (node.config as { routes?: unknown } | undefined)?.routes;
  return Array.isArray(routes) ? routes.filter((r): r is Route => exact(r, ['port', 'condition']) && typeof r.port === 'string' && typeof r.condition === 'string') : [];
}

/** グラフの「アプリで分岐」ごとの ID と枝（#471）。 */
export function graphRouteApps(graph: Graph): { id: string; routes: Route[] }[] {
  return graph.nodes.filter(node => node.kind === ROUTE_APP_KIND).map(node => ({ id: node.id, routes: nodeRoutes(node) }));
}

/** 合流が組になる分岐の ID。設定がなく分岐が1つならその分岐。決まらなければ null。 */
export function mergeRoute(graph: Graph, merge: { config?: unknown }): string | null {
  const route = (merge.config as { route?: unknown } | undefined)?.route;
  if (typeof route === 'string') return route;
  const apps = graph.nodes.filter(node => node.kind === ROUTE_APP_KIND);
  return apps.length === 1 ? apps[0].id : null;
}

/**
 * グラフの条件名のうち、このPCでアプリが1つも登録されていないもの。
 * 1つでもあれば、そのグラフはIMEで使えない（#411 メンテナー決定）。
 */
export function unresolvedConditions(graph: Graph, settings: AppConditions): string[] {
  const names = [...new Set(graphRouteApps(graph).flatMap(app => app.routes.map(route => route.condition)))];
  return names.filter(name => !settings.conditions.some(condition => condition.name === name && condition.apps.length > 0));
}

/**
 * 同じ分岐の中で、1つのアプリが2つ以上の条件に入っているもの（#471）。
 * 1つでもあれば、どの枝を通るか決まらないので、そのグラフはIMEで使えない（#413 メンテナー決定）。
 */
export function overlappingConditions(graph: Graph, settings: AppConditions): { node: string; app: string; conditions: string[] }[] {
  const found: { node: string; app: string; conditions: string[] }[] = [];
  for (const node of graphRouteApps(graph)) {
    const owners = new Map<string, string[]>();
    for (const route of node.routes) {
      for (const app of settings.conditions.find(condition => condition.name === route.condition)?.apps ?? []) {
        owners.set(app, [...(owners.get(app) ?? []), route.condition]);
      }
    }
    for (const [app, conditions] of owners) if (conditions.length > 1) found.push({ node: node.id, app, conditions });
  }
  return found;
}

/** アプリ識別子の表示名。#410 の一覧と同じ（パッケージアプリは発行元を除いた名前）。 */
export function appLabel(id: string): string {
  const rest = id.slice(4);
  return id.startsWith('exe:') ? rest : rest.split('!')[0].split('_')[0];
}
