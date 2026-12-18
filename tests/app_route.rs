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

/// 分岐を2つ続けたグラフ（#471）。first の APEX の枝は大文字にし、second の FPS の枝は値を変えずに通す。
fn chained() -> Value {
    json!({"version": 1, "nodes": [
        {"id": "input", "kind": "input.text", "version": 1},
        {"id": "first", "kind": "route.app", "version": 1,
         "config": {"routes": [{"port": "route1", "condition": "APEX"}]}},
        {"id": "loud", "kind": "demo.uppercase", "version": 1},
        {"id": "plain", "kind": "demo.identity", "version": 1},
        {"id": "m1", "kind": "route.merge", "version": 1, "config": {"route": "first"}},
        {"id": "second", "kind": "route.app", "version": 1,
         "config": {"routes": [{"port": "route15", "condition": "FPS"}]}},
        {"id": "marked", "kind": "demo.identity", "version": 1},
        {"id": "m2", "kind": "route.merge", "version": 1, "config": {"route": "second"}}
    ], "edges": [
        edge("input", "out", "first", "in"),
        edge("first", "default", "plain", "in"),
        edge("plain", "out", "m1", "default"),
        edge("first", "route1", "loud", "in"),
        edge("loud", "out", "m1", "route1"),
        edge("m1", "out", "second", "in"),
        edge("second", "default", "m2", "default"),
        edge("second", "route15", "marked", "in"),
        edge("marked", "out", "m2", "route15")
    ]})
}

fn prepared(graph: Value) -> Result<Session, CoreError> {
    let mut session = Session::new(registry());
    send(&mut session, json!({"method": "prepare", "graph": graph}))?;
    let state = serde_json::to_value(session.state()).unwrap();
    send(
        &mut session,
        json!({"method": "activate", "token": state["prepared"]["token"]}),
    )?;
    Ok(session)
}

fn run_routes(session: &mut Session, routes: Value) -> Result<Value, CoreError> {
    send(
        session,
        json!({"method": "run", "expectedPlanVersion": 1,
               "input": {"revision": 1, "text": "abc", "mode": "compose", "routes": routes}}),
    )
}

#[test]
fn each_route_follows_its_own_entry_in_the_route_table() {
    let mut session = prepared(chained())
        .map_err(|e| format!("{} {}", e.code, e.message))
        .unwrap();
    // 表にない分岐は既定の枝。
    let report = run_routes(&mut session, json!({"second": "route15"})).unwrap();
    assert_eq!(report["succeeded"], true);
    assert_eq!(report["nodes"]["loud"]["status"], "skipped");
    assert_eq!(report["nodes"]["marked"]["status"], "executed");
    assert_eq!(text(&report, "m2"), json!("abc"));

    let report = run_routes(&mut session, json!({"first": "route1"})).unwrap();
    assert_eq!(report["nodes"]["marked"]["status"], "skipped");
    assert_eq!(text(&report, "m2"), json!("ABC"));

    let report = run_routes(
        &mut session,
        json!({"first": "route1", "second": "route15"}),
    )
    .unwrap();
    assert_eq!(report["nodes"]["loud"]["status"], "executed");
    assert_eq!(report["nodes"]["marked"]["status"], "executed");
    assert_eq!(text(&report, "m2"), json!("ABC"));

    // 片方の分岐にない枝を選ぶと、その分岐で止まる。
    let report = run_routes(&mut session, json!({"first": "route15"})).unwrap();
    assert_eq!(report["succeeded"], false);
    assert_eq!(report["nodes"]["first"]["status"], "failed");

    // route と routes は同時に使えない。枝の名前でない値も受け付けない。
    for input in [
        json!({"revision": 1, "text": "abc", "mode": "compose", "route": "route1", "routes": {}}),
        json!({"revision": 1, "text": "abc", "mode": "compose", "routes": {"first": "APEX"}}),
    ] {
        assert_eq!(
            send(
                &mut session,
                json!({"method": "run", "expectedPlanVersion": 1, "input": input}),
            )
            .unwrap_err()
            .code,
            "invalid-runtime-input"
        );
    }
}

#[test]
fn a_merge_only_takes_results_from_its_own_route() {
    // m2 の route15 に、first の枝の結果をつなぐ。
    let mut graph = chained();
    let edges = graph["edges"].as_array_mut().unwrap();
    edges.retain(|edge| !(edge["to"]["node"] == "m2" && edge["to"]["port"] == "route15"));
    edges.push(edge("loud", "out", "m2", "route15"));
    assert_eq!(prepared(graph).err().unwrap().code, "route-merge-mismatch");

    // 合流が組を省略できるのは分岐が1つのときだけ。
    let mut graph = chained();
    graph["nodes"][4]["config"] = json!({});
    assert_eq!(prepared(graph).err().unwrap().code, "route-merge-ambiguous");

    // 分岐は8個まで。
    let mut graph = chained();
    for index in 0..7 {
        graph["nodes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": format!("extra{index}"), "kind": "route.app", "version": 1}));
    }
    assert_eq!(prepared(graph).err().unwrap().code, "too-many-route-apps");
}

/// 確定の実行で学習先をアプリの分岐で選ぶ（#473）。ゲームの枝は「game」へ、既定の枝は
/// 「common」へ、チャットの枝は何もつながず学習しない。枝は組成の開始時の表で決まる。
#[test]
fn the_commit_run_chooses_the_learning_target_by_the_route_fixed_at_composition() {
    use diy_ime2_core::builtins::learn::{CommitData, LearnCommit, LearnStore, begin_commit};
    let mut registry = registry();
    registry.register(LearnCommit).unwrap();
    registry.register(LearnStore).unwrap();
    let graph = json!({"version": 1, "nodes": [
        {"id": "commit", "kind": "learn.commit", "version": 1},
        {"id": "learn", "kind": "route.app", "version": 1, "config": {"routes": [
            {"port": "route1", "condition": "GAME"}, {"port": "route2", "condition": "CHAT"}]}},
        {"id": "game", "kind": "demo.identity", "version": 1},
        {"id": "common", "kind": "demo.identity", "version": 1},
        {"id": "game-store", "kind": "learn.store", "version": 1, "config": {"target": "game"}},
        {"id": "common-store", "kind": "learn.store", "version": 1, "config": {"target": "common"}}
    ], "edges": [
        edge("commit", "out", "learn", "in"),
        edge("learn", "route1", "game", "in"),
        edge("learn", "default", "common", "in"),
        edge("game", "out", "game-store", "in"),
        edge("common", "out", "common-store", "in")
    ]});
    let mut session = Session::new(registry);
    send(&mut session, json!({"method": "prepare", "graph": graph})).unwrap();
    let state = serde_json::to_value(session.state()).unwrap();
    send(
        &mut session,
        json!({"method": "activate", "token": state["prepared"]["token"]}),
    )
    .unwrap();
    let mut commit = |routes: Option<&[(&str, &str)]>| {
        let _scope = begin_commit(CommitData {
            plan_version: 1,
            reading: "こうしょう".into(),
            surface: "校章".into(),
            rank: 1,
            moved: true,
            routes: routes.map(|routes| {
                routes
                    .iter()
                    .map(|(node, port)| ((*node).to_owned(), (*port).to_owned()))
                    .collect()
            }),
        });
        let report = send(
            &mut session,
            json!({"method": "run", "expectedPlanVersion": 1}),
        )
        .unwrap();
        assert_eq!(report["succeeded"], true, "{report}");
        let reached = |node: &str| report["nodes"][node]["status"] == "executed";
        if reached("game") {
            assert_eq!(text(&report, "game"), json!("校章"));
        }
        (reached("game"), reached("common"))
    };
    // ゲームで組成を始めた確定はゲームの学習先だけへ。
    assert_eq!(commit(Some(&[("learn", "route1")])), (true, false));
    // 表がない・この分岐が表にないときは既定の枝（共通）。
    assert_eq!(commit(None), (false, true));
    assert_eq!(commit(Some(&[("other", "route1")])), (false, true));
    // チャットの枝は何もつながっていないので、どの学習先にも届かない。
    assert_eq!(commit(Some(&[("learn", "route2")])), (false, false));
}
