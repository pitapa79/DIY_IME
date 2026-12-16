//! アプリで分岐・合流するシステムノード（#411）を実際の実行で確かめる。
#[allow(dead_code)]
#[path = "support/demo.rs"]
mod test_nodes;
use diy_ime2_core::{
    node::{CoreError, Registry},
    session::{Request, Session},
};
use serde_json::{Value, json};

fn registry() -> Registry {
    let mut registry = Registry::new();
    test_nodes::register_builtin_nodes(&mut registry).unwrap();
    registry
        .register(diy_ime2_core::builtins::route::RouteApp)
        .unwrap();
    registry
        .register(diy_ime2_core::builtins::route::RouteMerge)
        .unwrap();
    registry
}

fn edge(from: &str, out: &str, to: &str, port: &str) -> Value {
    json!({"from": {"node": from, "port": out}, "to": {"node": to, "port": port}})
}

/// 既定の枝はそのまま、APEX の枝は大文字にする。
fn graph() -> Value {
    json!({"version": 1, "nodes": [
        {"id": "input", "kind": "input.text", "version": 1},
        {"id": "app", "kind": "route.app", "version": 1,
         "config": {"routes": [{"port": "route1", "condition": "APEX"}]}},
        {"id": "plain", "kind": "demo.identity", "version": 1},
        {"id": "loud", "kind": "demo.uppercase", "version": 1},
        {"id": "merge", "kind": "route.merge", "version": 1}
    ], "edges": [
        edge("input", "out", "app", "in"),
        edge("app", "default", "plain", "in"),
        edge("app", "route1", "loud", "in"),
        edge("plain", "out", "merge", "default"),
        edge("loud", "out", "merge", "route1")
    ]})
}

fn send(session: &mut Session, request: Value) -> Result<Value, CoreError> {
    let request: Request = serde_json::from_value(request).unwrap();
    session.handle(request)
}

fn session() -> Session {
    let mut session = Session::new(registry());
    send(&mut session, json!({"method": "prepare", "graph": graph()})).unwrap();
    let state = serde_json::to_value(session.state()).unwrap();
    send(
        &mut session,
        json!({"method": "activate", "token": state["prepared"]["token"]}),
    )
    .unwrap();
    session
}

fn run(session: &mut Session, route: Option<&str>) -> Result<Value, CoreError> {
    let mut input = json!({"revision": 1, "text": "abc", "mode": "compose"});
    if let Some(route) = route {
        input["route"] = json!(route);
    }
    send(
        session,
        json!({"method": "run", "expectedPlanVersion": 1, "input": input}),
    )
}

fn text(report: &Value, node: &str) -> Value {
    report["nodes"][node]["outputs"]["out"]["packet"]["root"]["text"].clone()
}

#[test]
fn only_the_selected_route_runs_and_reaches_the_merge() {
    let mut session = session();
    // 指定なしは既定の枝。APEX の枝は休む。
    let report = run(&mut session, None).unwrap();
    assert_eq!(report["succeeded"], true);
    assert_eq!(text(&report, "merge"), json!("abc"));
    assert_eq!(report["nodes"]["loud"]["status"], "skipped");
    assert_eq!(
        run(&mut session, Some("default")).unwrap()["nodes"]["merge"],
        report["nodes"]["merge"]
    );

    let report = run(&mut session, Some("route1")).unwrap();
    assert_eq!(report["succeeded"], true);
    assert_eq!(text(&report, "merge"), json!("ABC"));
    assert_eq!(report["nodes"]["plain"]["status"], "skipped");
}

#[test]
fn a_route_without_a_condition_or_name_is_never_used() {
    let mut session = session();
    // 条件のない枝を指定した実行は、既定の枝へも流さずに失敗する。
    let report = run(&mut session, Some("route2")).unwrap();
    assert_eq!(report["succeeded"], false);
    assert_eq!(report["nodes"]["app"]["status"], "failed");
    assert_ne!(report["nodes"]["merge"]["status"], "executed");
    // 枝の名前でないものは入力として受け付けない。
    assert_eq!(
        run(&mut session, Some("APEX")).unwrap_err().code,
        "invalid-runtime-input"
    );
}
