//! アプリ別の分岐と合流（#411）。
//!
//! 「アプリで分岐」(`route.app`) は入力を選ばれた枝1本だけへそのまま渡し、ほかの枝には
//! 出力なしを渡す。「合流」(`route.merge`) は選ばれた枝の入力だけを先へ通す。どの枝を選ぶかは
//! 1回の実行の [`RuntimeInput::route`](crate::node::RuntimeInput::route) で信頼側が渡す。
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
/// 条件名を付ける枝。既定と合わせて最大8本。
pub const ROUTE_PORTS: [&str; 7] = [
    "route1", "route2", "route3", "route4", "route5", "route6", "route7",
];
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
        return Err(invalid("at most seven conditional routes"));
    }
    let mut ports = BTreeSet::new();
    let mut conditions = BTreeSet::new();
    let mut routes = Vec::with_capacity(config.routes.len());
    for route in config.routes {
        if !ROUTE_PORTS.contains(&route.port.as_str()) || !ports.insert(route.port.clone()) {
            return Err(invalid("route ports must be distinct route1..route7"));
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

/// グラフ全体の分岐・合流の構造を検査する。
///
/// - 分岐はグラフに1つまで。合流には分岐が要る。
/// - 合流の既定の入口は必ず接続する。
/// - 条件のない枝の出口・入口には接続しない。
pub fn validate_route_structure(nodes: &[NodeInstance], edges: &[Edge]) -> Result<(), CoreError> {
    let mut apps = nodes.iter().filter(|node| node.kind == ROUTE_APP_KIND);
    let app = apps.next();
    if apps.next().is_some() {
        return Err(CoreError::new(
            "multiple-route-app",
            "a graph may contain only one application route",
        ));
    }
    let merges: BTreeSet<&str> = nodes
        .iter()
        .filter(|node| node.kind == ROUTE_MERGE_KIND)
        .map(|node| node.id.as_str())
        .collect();
    let Some(app) = app else {
        return match merges.first() {
            Some(id) => Err(CoreError::new(
                "route-merge-without-app",
                format!("{id}: a merge needs an application route"),
            )),
            None => Ok(()),
        };
    };
    let empty = serde_json::json!({ "routes": [] });
    let configured: BTreeSet<String> = route_conditions(app.config.as_ref().unwrap_or(&empty))
        .map_err(|error| CoreError::new("invalid-config", format!("{}: {error}", app.id)))?
        .into_iter()
        .map(|(port, _)| port)
        .chain(std::iter::once(ROUTE_DEFAULT_PORT.to_owned()))
        .collect();
    for edge in edges {
        let (node, port) = if edge.from.node == app.id {
            (&edge.from.node, &edge.from.port)
        } else if merges.contains(edge.to.node.as_str()) {
            (&edge.to.node, &edge.to.port)
        } else {
            continue;
        };
        if is_route_port(port) && !configured.contains(port.as_str()) {
            return Err(CoreError::new(
                "unknown-route",
                format!("{node}.{port}: this route has no condition"),
            ));
        }
    }
    for merge in merges {
        if !edges
            .iter()
            .any(|edge| edge.to.node == merge && edge.to.port == ROUTE_DEFAULT_PORT)
        {
            return Err(CoreError::new(
                "missing-input",
                format!("{merge}.{ROUTE_DEFAULT_PORT}"),
            ));
        }
    }
    Ok(())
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
