//! アプリ別の分岐と合流（#411、#471）。
//!
//! 「アプリで分岐」(`route.app`) は入力を選ばれた枝1本だけへそのまま渡し、ほかの枝には
//! 出力なしを渡す。「合流」(`route.merge`) は組になる分岐で選ばれた枝の入力だけを先へ通す。
//! 分岐はグラフに複数置ける（#471）。どの枝を選ぶかは1回の実行の
//! [`RuntimeInput::routes`](crate::node::RuntimeInput::routes)（分岐ノード ID → 枝）で信頼側が渡す。
//! 条件名はグラフの設定に置く表示用の名前で、アプリの識別子はグラフにもノードにも渡さない。
//!
//! どちらのノードも型を変えない。出力の型は接続した上流の出力から決まる（[`route_types`]）。
use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::Value;

use crate::graph::{Edge, NodeInstance};
use crate::node::{CoreError, NodeDefinition, Port};

pub const ROUTE_APP_KIND: &str = "route.app";
pub const ROUTE_MERGE_KIND: &str = "route.merge";
/// 分岐の入力と合流の出力。
pub const ROUTE_IN_PORT: &str = "in";
pub const ROUTE_OUT_PORT: &str = "out";
/// どの条件にも当たらないときの枝。分岐と合流の両方に必ずある。
pub const ROUTE_DEFAULT_PORT: &str = "default";
/// 条件名を付ける枝。既定と合わせて最大16本（#471 で7本から引き上げ）。
pub const ROUTE_PORTS: [&str; 15] = [
    "route1", "route2", "route3", "route4", "route5", "route6", "route7", "route8", "route9",
    "route10", "route11", "route12", "route13", "route14", "route15",
];
/// グラフに置ける「アプリで分岐」の数（#471）。
pub const MAX_ROUTE_APPS: usize = 8;
/// 実行入力の枝の表で使える分岐ノード ID の最大バイト数。
pub const MAX_ROUTE_NODE_ID_BYTES: usize = 128;
/// 条件名の最大文字数。
pub const MAX_CONDITION_CHARS: usize = 32;

pub fn is_route_kind(kind: &str) -> bool {
    kind == ROUTE_APP_KIND || kind == ROUTE_MERGE_KIND
}

/// 枝の出口・入口の名前か（`default` または `route1`〜`route7`）。
pub fn is_route_port(port: &str) -> bool {
    port == ROUTE_DEFAULT_PORT || ROUTE_PORTS.contains(&port)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RouteConfig {
    routes: Vec<Route>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    port: String,
    condition: String,
}

/// 条件名として使える文字列か。前後の空白、制御文字、長すぎる名前を拒否する。
pub fn valid_condition(condition: &str) -> bool {
    let count = condition.chars().count();
    (1..=MAX_CONDITION_CHARS).contains(&count)
        && condition.trim() == condition
        && !condition.chars().any(char::is_control)
}

/// 分岐の設定を検査し、枝の名前と条件名の組を設定順に返す。
pub fn route_conditions(config: &Value) -> Result<Vec<(String, String)>, CoreError> {
    let invalid = |message: &str| CoreError::new("invalid-config", message.to_owned());
    let config: RouteConfig = serde_json::from_value(config.clone())
        .map_err(|_| invalid("routes must list {port, condition} objects"))?;
    if config.routes.len() > ROUTE_PORTS.len() {
        return Err(invalid("at most fifteen conditional routes"));
    }
    let mut ports = BTreeSet::new();
    let mut conditions = BTreeSet::new();
    let mut routes = Vec::with_capacity(config.routes.len());
    for route in config.routes {
        if !ROUTE_PORTS.contains(&route.port.as_str()) || !ports.insert(route.port.clone()) {
            return Err(invalid("route ports must be distinct route1..route15"));
        }
        if !valid_condition(&route.condition) || !conditions.insert(route.condition.clone()) {
            return Err(invalid(
                "conditions must be distinct names of 1 to 32 characters",
            ));
        }
        routes.push((route.port, route.condition));
    }
    Ok(routes)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MergeConfig {
    #[serde(default)]
    route: Option<String>,
}

/// 合流の設定を検査し、組になる分岐ノードの ID を返す（省略時は `None`）。
pub fn merge_route(config: Option<&Value>) -> Result<Option<String>, CoreError> {
    let Some(config) = config else {
        return Ok(None);
    };
    let config: MergeConfig = serde_json::from_value(config.clone()).map_err(|_| {
        CoreError::new(
            "invalid-config",
            "a merge may only name its application route",
        )
    })?;
    match config.route {
        Some(route) if route.is_empty() || route.len() > MAX_ROUTE_NODE_ID_BYTES => Err(
            CoreError::new("invalid-config", "the merge route must be a node id"),
        ),
        route => Ok(route),
    }
}

/// 分岐ごとの枝の表（分岐ノード ID → 枝の名前）として使えるか。
/// 打鍵の入力（#471）と確定の実行（#473）で同じ規則を使う。
pub fn valid_route_table(routes: &BTreeMap<String, String>) -> bool {
    routes.len() <= MAX_ROUTE_APPS
        && routes.iter().all(|(node, port)| {
            !node.is_empty() && node.len() <= MAX_ROUTE_NODE_ID_BYTES && is_route_port(port)
        })
}

/// グラフ全体の分岐・合流の構造を検査する。
///
/// - 分岐はグラフに [`MAX_ROUTE_APPS`] 個まで。合流には分岐が要る。
/// - 分岐が2つ以上あれば、合流は組になる分岐を設定で指定する。1つなら省略してよい。
/// - 合流の既定の入口は必ず接続する。
/// - 条件のない枝の出口・入口には接続しない。
/// - 合流の入口 P には、組になる分岐の枝 P の中からだけつなぐ（ほかの枝や分岐の外の値を混ぜない）。
pub fn validate_route_structure(nodes: &[NodeInstance], edges: &[Edge]) -> Result<(), CoreError> {
    let apps: Vec<&NodeInstance> = nodes
        .iter()
        .filter(|node| node.kind == ROUTE_APP_KIND)
        .collect();
    if apps.len() > MAX_ROUTE_APPS {
        return Err(CoreError::new(
            "too-many-route-apps",
            format!("a graph may contain at most {MAX_ROUTE_APPS} application routes"),
        ));
    }
    let merges: Vec<&NodeInstance> = nodes
        .iter()
        .filter(|node| node.kind == ROUTE_MERGE_KIND)
        .collect();
    if apps.is_empty() {
        return match merges.first() {
            Some(merge) => Err(CoreError::new(
                "route-merge-without-app",
                format!("{}: a merge needs an application route", merge.id),
            )),
            None => Ok(()),
        };
    }
    let empty = serde_json::json!({ "routes": [] });
    let mut configured: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for app in &apps {
        let ports = route_conditions(app.config.as_ref().unwrap_or(&empty))
            .map_err(|error| CoreError::new("invalid-config", format!("{}: {error}", app.id)))?
            .into_iter()
            .map(|(port, _)| port)
            .chain(std::iter::once(ROUTE_DEFAULT_PORT.to_owned()))
            .collect();
        configured.insert(app.id.as_str(), ports);
    }
    for edge in edges {
        if let Some(ports) = configured.get(edge.from.node.as_str())
            && is_route_port(&edge.from.port)
            && !ports.contains(&edge.from.port)
        {
            return Err(CoreError::new(
                "unknown-route",
                format!(
                    "{}.{}: this route has no condition",
                    edge.from.node, edge.from.port
                ),
            ));
        }
    }
    let regions = RouteRegions::new(&apps, edges);
    for merge in merges {
        let paired = match merge_route(merge.config.as_ref())
            .map_err(|error| CoreError::new("invalid-config", format!("{}: {error}", merge.id)))?
        {
            Some(route) => route,
            None if apps.len() == 1 => apps[0].id.clone(),
            None => {
                return Err(CoreError::new(
                    "route-merge-ambiguous",
                    format!(
                        "{}: name the application route this merge belongs to",
                        merge.id
                    ),
                ));
            }
        };
        let Some(ports) = configured.get(paired.as_str()) else {
            return Err(CoreError::new(
                "unknown-route-app",
                format!("{}: {paired} is not an application route", merge.id),
            ));
        };
        for edge in edges.iter().filter(|edge| edge.to.node == merge.id) {
            let port = &edge.to.port;
            if !is_route_port(port) {
                continue;
            }
            if !ports.contains(port) {
                return Err(CoreError::new(
                    "unknown-route",
                    format!("{}.{port}: this route has no condition", merge.id),
                ));
            }
            if !regions.only_from(&paired, port, &edge.from.node, &edge.from.port) {
                return Err(CoreError::new(
                    "route-merge-mismatch",
                    format!(
                        "{}.{port}: connect only results of {paired}.{port}",
                        merge.id
                    ),
                ));
            }
        }
        if !edges
            .iter()
            .any(|edge| edge.to.node == merge.id && edge.to.port == ROUTE_DEFAULT_PORT)
        {
            return Err(CoreError::new(
                "missing-input",
                format!("{}.{ROUTE_DEFAULT_PORT}", merge.id),
            ));
        }
    }
    Ok(())
}

/// 選ばれた枝によっては動かないノード（#472）。いずれかの分岐の枝の出口から、その分岐と組になる
/// 合流を通らずに下流へたどれるノード。既定の枝の中も含む（ほかの枝が選ばれれば動かない）。
/// 構造検査を通ったグラフで使う。合流の組が決まらないグラフでは、その分岐の下流を全部含める。
pub fn conditional_nodes(nodes: &[NodeInstance], edges: &[Edge]) -> BTreeSet<String> {
    let apps: Vec<&NodeInstance> = nodes
        .iter()
        .filter(|node| node.kind == ROUTE_APP_KIND)
        .collect();
    let mut found = BTreeSet::new();
    for app in &apps {
        let paired: BTreeSet<&str> = nodes
            .iter()
            .filter(|node| node.kind == ROUTE_MERGE_KIND)
            .filter(|merge| match merge_route(merge.config.as_ref()) {
                Ok(Some(route)) => route == app.id,
                Ok(None) => apps.len() == 1,
                Err(_) => false,
            })
            .map(|merge| merge.id.as_str())
            .collect();
        let mut pending: Vec<&str> = edges
            .iter()
            .filter(|edge| edge.from.node == app.id)
            .map(|edge| edge.to.node.as_str())
            .collect();
        let mut seen = BTreeSet::new();
        while let Some(node) = pending.pop() {
            if node == app.id || paired.contains(node) || !seen.insert(node) {
                continue;
            }
            found.insert(node.to_owned());
            pending.extend(
                edges
                    .iter()
                    .filter(|edge| edge.from.node == node)
                    .map(|edge| edge.to.node.as_str()),
            );
        }
    }
    found
}

/// 分岐の枝ごとに、その枝の出口から下流へたどれるノードの集合。
struct RouteRegions<'a> {
    reach: BTreeMap<(&'a str, &'a str), BTreeSet<&'a str>>,
}

impl<'a> RouteRegions<'a> {
    fn new(apps: &[&'a NodeInstance], edges: &'a [Edge]) -> Self {
        let mut reach = BTreeMap::new();
        for app in apps {
            for edge in edges.iter().filter(|edge| edge.from.node == app.id) {
                let key = (app.id.as_str(), edge.from.port.as_str());
                let set: &mut BTreeSet<&str> = reach.entry(key).or_default();
                let mut pending = vec![edge.to.node.as_str()];
                while let Some(node) = pending.pop() {
                    if node == app.id || !set.insert(node) {
                        continue;
                    }
                    pending.extend(
                        edges
                            .iter()
                            .filter(|next| next.from.node == node)
                            .map(|next| next.to.node.as_str()),
                    );
                }
            }
        }
        Self { reach }
    }

    /// `source.out` の値が、分岐 `app` の枝 `port` の中だけから来るか。
    fn only_from(&self, app: &str, port: &str, source: &str, out: &str) -> bool {
        if source == app {
            return out == port;
        }
        let inside = |p: &str| {
            self.reach
                .get(&(app, p))
                .is_some_and(|set| set.contains(source))
        };
        inside(port)
            && !self
                .reach
                .keys()
                .any(|(a, p)| *a == app && *p != port && inside(p))
    }
}

/// 分岐・合流の出力の型を、接続した上流の出力から決める。
///
/// 戻り値は分岐・合流のノード ID から実際の型への対応。合流の入口は全て同じ型でなければならない。
/// 入力が未接続の分岐・合流は含めない（必須入力の欠落は呼び出し側の検査で拒否する）。
pub fn route_types<'a>(
    nodes: &'a [NodeInstance],
    edges: &[Edge],
    definition: impl Fn(&NodeInstance) -> Option<&'a NodeDefinition>,
) -> Result<BTreeMap<String, Port>, CoreError> {
    let by_id: BTreeMap<&str, &NodeInstance> =
        nodes.iter().map(|node| (node.id.as_str(), node)).collect();
    let mut resolved: BTreeMap<String, Port> = BTreeMap::new();
    let mut pending: Vec<&NodeInstance> = nodes
        .iter()
        .filter(|node| is_route_kind(&node.kind))
        .collect();
    // 分岐・合流が連なっても、上流から順に決まるまで繰り返す。循環は呼び出し側で拒否する。
    while !pending.is_empty() {
        let before = pending.len();
        let mut waiting = Vec::new();
        'node: for node in pending {
            let mut found: Option<Port> = None;
            for edge in edges.iter().filter(|edge| edge.to.node == node.id) {
                let Some(&source) = by_id.get(edge.from.node.as_str()) else {
                    continue;
                };
                let port = if is_route_kind(&source.kind) {
                    match resolved.get(&source.id) {
                        Some(port) => port.clone(),
                        None => {
                            waiting.push(node);
                            continue 'node;
                        }
                    }
                } else {
                    match definition(source)
                        .and_then(|d| d.outputs.iter().find(|p| p.id == edge.from.port))
                    {
                        Some(port) => port.clone(),
                        None => continue,
                    }
                };
                match &found {
                    Some(first)
                        if first.data_type != port.data_type
                            || first.language != port.language
                            || first.root != port.root =>
                    {
                        return Err(CoreError::new(
                            "incompatible-ports",
                            format!("{}.{}: routes carry different types", node.id, edge.to.port),
                        ));
                    }
                    Some(_) => {}
                    None => found = Some(port),
                }
            }
            if let Some(port) = found {
                resolved.insert(node.id.clone(), port);
            }
        }
        if waiting.len() == before {
            break;
        }
        pending = waiting;
    }
    Ok(resolved)
}

/// 型の推定を反映した出力ポート。分岐・合流ならポート名だけ差し替えた推定型を返す。
pub fn effective_output(types: &BTreeMap<String, Port>, node: &str, declared: &Port) -> Port {
    match types.get(node) {
        Some(port) => Port {
            id: declared.id.clone(),
            ..port.clone()
        },
        None => declared.clone(),
    }
}
