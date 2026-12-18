//! アプリで分岐・合流するシステムノード（#411、#471）。
//!
//! 中身は本体に組み込み、パッケージから置き換えられない。どの枝を使うかは 1回の実行の
//! [`RuntimeInput::route`](crate::node::RuntimeInput::route) で信頼側が決め、ノードの設定には
//! 枝と条件名の対応だけを置く。アプリの識別子はここにも来ない。
use crate::{
    node::{
        CoreError, InputPort, Inputs, Node, NodeDefinition, OutputValue, Outputs, Port, RunContext,
    },
    route::{
        ROUTE_APP_KIND, ROUTE_DEFAULT_PORT, ROUTE_IN_PORT, ROUTE_MERGE_KIND, ROUTE_OUT_PORT,
        ROUTE_PORTS, merge_route, route_conditions,
    },
};
use serde_json::{Value, json};

fn branch_ports() -> impl Iterator<Item = &'static str> {
    std::iter::once(ROUTE_DEFAULT_PORT).chain(ROUTE_PORTS)
}

/// 分岐ノード `node` にこの実行で選ばれた枝の名前。分岐ごとの表（`routes`）、全体の指定
/// （`route`）、既定の順に見る。
fn requested(context: &RunContext<'_>, node: &str) -> String {
    let Some(input) = context.input else {
        // 確定の実行（#473）は打鍵の入力を持たない。組成の開始時に決めた枝を使う。
        return super::learn::commit_route(context.plan_version, node)
            .unwrap_or_else(|| ROUTE_DEFAULT_PORT.to_owned());
    };
    match (&input.routes, &input.route) {
        (Some(routes), _) => routes
            .get(node)
            .cloned()
            .unwrap_or_else(|| ROUTE_DEFAULT_PORT.to_owned()),
        (None, Some(route)) => route.clone(),
        (None, None) => ROUTE_DEFAULT_PORT.to_owned(),
    }
}

/// この実行の分岐ごとの表。打鍵の入力の `routes`、確定の実行なら組成の開始時の表（#473）。
fn route_table(context: &RunContext<'_>) -> Option<std::collections::BTreeMap<String, String>> {
    match context.input {
        Some(input) => input.routes.clone(),
        None => super::learn::commit_routes(context.plan_version),
    }
}

/// この実行で選ばれた枝。指定がなければ既定。条件のない枝の指定は誤りとして止める。
fn selected(context: &RunContext<'_>, config: &Value) -> Result<String, CoreError> {
    let route = requested(context, context.node_id);
    if route == ROUTE_DEFAULT_PORT
        || route_conditions(config)?
            .iter()
            .any(|(port, _)| *port == route)
    {
        Ok(route)
    } else {
        Err(CoreError::new(
            "unknown-route",
            "the selected route has no condition in this graph",
        ))
    }
}

/// 「アプリで分岐」。入力を選ばれた枝だけへ渡し、ほかの枝は出力なし。
pub struct RouteApp;

impl Node for RouteApp {
    fn definition(&self) -> NodeDefinition {
        let mut definition = NodeDefinition::new(
            ROUTE_APP_KIND,
            1,
            vec![InputPort::required(Port::packet(ROUTE_IN_PORT))],
            branch_ports().map(Port::packet).collect(),
        );
        definition.config_schema = json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["routes"],
            "properties": {"routes": {"type": "array"}}
        });
        definition.default_config = json!({"routes": []});
        definition
    }
    fn validate_config(&self, config: &Value) -> Result<(), CoreError> {
        route_conditions(config).map(|_| ())
    }
    fn execute(
        &self,
        context: RunContext<'_>,
        inputs: &Inputs,
        config: &Value,
    ) -> Result<Outputs, CoreError> {
        let route = selected(&context, config)?;
        let value = inputs
            .get(ROUTE_IN_PORT)
            .cloned()
            .unwrap_or(OutputValue::NoOutput);
        Ok(branch_ports()
            .map(|port| {
                let output = if port == route {
                    value.clone()
                } else {
                    OutputValue::NoOutput
                };
                (port.to_owned(), output)
            })
            .collect())
    }
}

/// 「合流」。組になる分岐で選ばれた枝の入口だけを先へ通す。ほかの枝から値が来ても通さない。
pub struct RouteMerge;

impl Node for RouteMerge {
    fn definition(&self) -> NodeDefinition {
        // 既定の入口も任意入力として宣言する。必須にすると、別の枝が選ばれたとき
        // 既定の枝が出力なしになり、合流ごと休んでしまう。接続の有無は構造検査で求める。
        let mut definition = NodeDefinition::new(
            ROUTE_MERGE_KIND,
            1,
            branch_ports()
                .map(|port| InputPort::optional(Port::packet(port)))
                .collect(),
            vec![Port::packet(ROUTE_OUT_PORT)],
        );
        // 組になる分岐（#471）。分岐がグラフに1つなら省略できる。
        definition.config_schema = json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {"route": {"type": "string"}}
        });
        definition.default_config = json!({});
        definition
    }
    fn validate_config(&self, config: &Value) -> Result<(), CoreError> {
        merge_route(Some(config)).map(|_| ())
    }
    fn execute(
        &self,
        context: RunContext<'_>,
        inputs: &Inputs,
        config: &Value,
    ) -> Result<Outputs, CoreError> {
        // 条件のない枝への接続と組の取り違えは構造検査で拒否済みで、選ばれた枝がこのグラフに
        // あるかは分岐ノードが同じ実行で確かめる。組を省略できるのは分岐が1つのグラフだけなので、
        // 表に分岐が2つ以上あれば選べない。
        let route = match merge_route(Some(config))? {
            Some(app) => requested(&context, &app),
            None => match route_table(&context) {
                Some(routes) if routes.len() > 1 => {
                    return Err(CoreError::new(
                        "route-merge-ambiguous",
                        "name the application route this merge belongs to",
                    ));
                }
                Some(routes) => routes
                    .into_values()
                    .next()
                    .unwrap_or_else(|| ROUTE_DEFAULT_PORT.to_owned()),
                None => requested(&context, ""),
            },
        };
        let value = inputs
            .get(route.as_str())
            .cloned()
            .unwrap_or(OutputValue::NoOutput);
        Ok(Outputs::from([(ROUTE_OUT_PORT.to_owned(), value)]))
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        builtins::register_system_nodes,
        graph::{ExecutionPlan, Graph},
        node::Registry,
    };
    use serde_json::json;

    fn registry() -> Registry {
        let mut registry = Registry::new();
        register_system_nodes(&mut registry).unwrap();
        registry
    }

    fn compile(graph: serde_json::Value) -> Result<(), String> {
        let graph = Graph::from_json(&graph.to_string()).unwrap();
        ExecutionPlan::compile(&graph, &registry())
            .map(|_| ())
            .map_err(|error| error.code)
    }

    fn edge(from: &str, out: &str, to: &str, port: &str) -> serde_json::Value {
        json!({"from": {"node": from, "port": out}, "to": {"node": to, "port": port}})
    }

    fn routed(edges: Vec<serde_json::Value>, routes: serde_json::Value) -> serde_json::Value {
        json!({"version": 1, "nodes": [
            {"id": "input", "kind": "e2e.input", "version": 1},
            {"id": "app", "kind": "route.app", "version": 1, "config": {"routes": routes}},
            {"id": "merge", "kind": "route.merge", "version": 1},
            {"id": "ime", "kind": "ime.output", "version": 1}
        ], "edges": edges})
    }

    #[test]
    fn merged_routes_keep_the_upstream_type_for_typed_inputs() {
        let edges = vec![
            edge("input", "out", "app", "in"),
            edge("app", "default", "merge", "default"),
            edge("app", "route1", "merge", "route1"),
            edge("merge", "out", "ime", "text"),
        ];
        let routes = json!([{"port": "route1", "condition": "APEX"}]);
        assert_eq!(compile(routed(edges.clone(), routes.clone())), Ok(()));
        let graph = Graph::from_json(&routed(edges, routes).to_string()).unwrap();
        assert!(graph.ime_output_sources().is_some());
    }

    #[test]
    fn route_structure_is_checked_before_planning() {
        let base = vec![
            edge("input", "out", "app", "in"),
            edge("app", "default", "merge", "default"),
            edge("merge", "out", "ime", "text"),
        ];
        let apex = json!([{"port": "route1", "condition": "APEX"}]);
        // 条件のない枝に接続した。
        let mut unknown = base.clone();
        unknown.push(edge("app", "route2", "merge", "route2"));
        assert_eq!(
            compile(routed(unknown, apex.clone())),
            Err("unknown-route".into())
        );
        // 合流の既定の入口がない。
        let without_default = vec![
            edge("input", "out", "app", "in"),
            edge("app", "route1", "merge", "route1"),
            edge("merge", "out", "ime", "text"),
        ];
        assert_eq!(
            compile(routed(without_default, apex.clone())),
            Err("missing-input".into())
        );
        // 条件名の重複や不正な名前。
        for routes in [
            json!([{"port": "route1", "condition": "A"}, {"port": "route2", "condition": "A"}]),
            json!([{"port": "route1", "condition": " A"}]),
            json!([{"port": "route1", "condition": ""}]),
            json!([{"port": "default", "condition": "A"}]),
            json!([{"port": "route1", "condition": "x".repeat(33)}]),
        ] {
            assert_eq!(
                compile(routed(base.clone(), routes)),
                Err("invalid-config".into())
            );
        }
        // 分岐が2つあるのに、合流が組を指定していない。
        let mut two = routed(base.clone(), apex.clone());
        two["nodes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": "app2", "kind": "route.app", "version": 1}));
        assert_eq!(compile(two), Err("route-merge-ambiguous".into()));
        let mut lonely = routed(vec![edge("input", "out", "merge", "default")], apex);
        lonely["nodes"].as_array_mut().unwrap().remove(1);
        assert_eq!(compile(lonely), Err("route-merge-without-app".into()));
    }

    #[test]
    fn nodes_inside_routes_are_conditional_but_merged_results_are_not() {
        // first の枝の中に second を入れた形。
        let graph = Graph::from_json(
            &json!({"version": 1, "nodes": [
                {"id": "input", "kind": "e2e.input", "version": 1},
                {"id": "first", "kind": "route.app", "version": 1,
                 "config": {"routes": [{"port": "route1", "condition": "A"}]}},
                {"id": "plain", "kind": "e2e.output", "version": 1},
                {"id": "second", "kind": "route.app", "version": 1,
                 "config": {"routes": [{"port": "route2", "condition": "B"}]}},
                {"id": "inner", "kind": "route.merge", "version": 1, "config": {"route": "second"}},
                {"id": "outer", "kind": "route.merge", "version": 1, "config": {"route": "first"}},
                {"id": "ime", "kind": "ime.output", "version": 1}
            ], "edges": [
                edge("input", "out", "first", "in"),
                edge("first", "default", "outer", "default"),
                edge("first", "route1", "second", "in"),
                edge("second", "default", "inner", "default"),
                edge("second", "route2", "inner", "route2"),
                edge("inner", "out", "outer", "route1"),
                edge("first", "default", "plain", "in"),
                edge("outer", "out", "ime", "text")
            ]})
            .to_string(),
        )
        .unwrap();
        let conditional = crate::route::conditional_nodes(&graph.nodes, &graph.edges);
        assert_eq!(
            conditional.into_iter().collect::<Vec<_>>(),
            ["inner", "plain", "second"]
        );
        // 分岐のないグラフには、条件付きのノードはない。
        assert!(crate::route::conditional_nodes(&graph.nodes, &[]).is_empty());
    }
}
