//! 学習の照会（learn.lookup）の出力を、並べ替えノード（experimental.learning-rerank）の learned に
//! つなげること（#416・#417）。エディタの「学習：オン」はこの線を作るので、型が合わないと IME が使えない。
//! 判定はグラフ検査（crates/runtime/src/graph.rs の incompatible-ports）と同じ規則。

use serde_json::Value;

fn definition<'a>(definitions: &'a [Value], kind: &str) -> &'a Value {
    definitions
        .iter()
        .find(|definition| definition["kind"] == kind)
        .unwrap_or_else(|| panic!("{kind} がない"))
}

/// 出力 → 入力をつなげるか（データ型が同じ、入力に言語があれば同じ言語、入力の root が any 以外なら同じ root）。
fn connectable(output: &Value, input: &Value) -> bool {
    output["dataType"] == input["dataType"]
        && (input["language"].is_null() || output["language"] == input["language"])
        && (input["root"] == "any" || output["root"] == input["root"])
}

#[test]
fn learning_lookup_output_connects_to_rerank_learned_and_candidates_pass_through() {
    let learning: Value =
        serde_json::from_str(include_str!("contracts/system_learning.json")).unwrap();
    let rerank: Value =
        serde_json::from_str(include_str!("contracts/learning_rerank_definition.json")).unwrap();
    let lookup = definition(learning["definitions"].as_array().unwrap(), "learn.lookup");
    let lookup_out = &lookup["outputs"][0];
    let input = |id: &str| {
        &rerank["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|input| input["port"]["id"] == id)
            .unwrap()["port"]
    };
    assert!(
        connectable(lookup_out, input("learned")),
        "learn.lookup.out {lookup_out} → learning-rerank.learned {}",
        input("learned")
    );
    // 並べ替えの出力は、照会の候補入力（any）にも渡せる。
    let rerank_out = &rerank["outputs"][0];
    let lookup_candidates = &lookup["inputs"][0]["port"];
    assert!(connectable(rerank_out, lookup_candidates));
}

#[test]
fn compiled_learning_lookup_definition_matches_the_contract() {
    let learning: Value =
        serde_json::from_str(include_str!("contracts/system_learning.json")).unwrap();
    let compiled =
        serde_json::to_value(diy_ime2_runtime::learning::learn_lookup_definition()).unwrap();
    assert_eq!(
        &compiled,
        definition(learning["definitions"].as_array().unwrap(), "learn.lookup")
    );
}

/// 個人辞書の調整（#419）：personal.adjust の weights・suppressed を、並べ替えノード 0.2.1 の
/// 同じ名前の入力につなげること。
#[test]
fn personal_adjust_outputs_connect_to_rerank_weights_and_suppressed() {
    let personal: Value =
        serde_json::from_str(include_str!("contracts/system_personal.json")).unwrap();
    let rerank: Value =
        serde_json::from_str(include_str!("contracts/learning_rerank_definition.json")).unwrap();
    let adjust = definition(
        personal["definitions"].as_array().unwrap(),
        "personal.adjust",
    );
    for port in ["weights", "suppressed"] {
        let output = adjust["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|output| output["id"] == port)
            .unwrap();
        let input = &rerank["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|input| input["port"]["id"] == port)
            .unwrap();
        assert_eq!(input["required"], false, "{port} は任意の入力");
        assert!(
            connectable(output, &input["port"]),
            "personal.adjust.{port} {output} → learning-rerank.{port} {}",
            input["port"]
        );
    }
}
