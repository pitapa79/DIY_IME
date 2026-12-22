//! 探索用の補正のシステムノード（#425）。
//!
//! 「探索用の補正」(`search.bias`)：読み（Text）を受け取り、その読みのすべての区間について、
//! 学習の回数（`learned`）・個人辞書の手動の重み（`weights`）・出さない表記（`suppressed`）を
//! 集めて返す。各選択肢は Text で、`meta.reading` に区間の読み、`meta.sourceSpan` に入力の中の
//! 位置（コードポイント単位の半開区間）を入れる。探索の中でどう使うかは受け取るノード
//! （text.dictionary-lattice v2 など）が決め、本体は尺度も規則も決めない。
//!
//! 許可は今のノードと同じ：学習先を読むなら「学習を読む」（`learningRead`）、個人辞書を読むなら
//! 「個人辞書を読む」（`personalRead`）。どちらか片方だけでもよい。
use serde::Deserialize;
use serde_json::{Value, json};

use crate::node::{CoreError, InputPort, NodeDefinition, Port, RootConstraint};

pub const SEARCH_BIAS_KIND: &str = "search.bias";
/// 入力：読み（Text）。
pub const SEARCH_BIAS_READING_PORT: &str = "reading";
/// 出力：確定回数（Choice、score が回数）。
pub const SEARCH_BIAS_LEARNED_PORT: &str = "learned";
/// 出力：手動の重み（Choice、score が重み）。
pub const SEARCH_BIAS_WEIGHTS_PORT: &str = "weights";
/// 出力：出さない表記（Choice、score なし）。
pub const SEARCH_BIAS_SUPPRESSED_PORT: &str = "suppressed";
/// 3つの出力を合わせた件数の上限。抑制 → 重み → 回数の多い順に残す。
pub const MAX_BIAS_ITEMS: usize = 4096;
/// 区間を作る読みの最大文字数。これより長い読みは何も集めない。
pub const MAX_BIAS_READING_CHARS: usize = 64;

/// 読む先。少なくとも片方がある。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BiasSources {
    pub target: Option<String>,
    pub dictionary: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    dictionary: Option<String>,
}

/// 設定 `{"target"?: 学習先, "dictionary"?: 個人辞書}` を検査する。名前の規則は学習先と同じ。
pub fn bias_sources(config: &Value) -> Result<BiasSources, CoreError> {
    let invalid = |message: &str| CoreError::new("invalid-config", message.to_owned());
    let config: Config = serde_json::from_value(config.clone()).map_err(|_| {
        invalid("search bias config must be {\"target\"?: name, \"dictionary\"?: name}")
    })?;
    if config.target.is_none() && config.dictionary.is_none() {
        return Err(invalid(
            "search bias needs a learning target, a personal dictionary or both",
        ));
    }
    for name in config.target.iter().chain(config.dictionary.iter()) {
        if !crate::learning::valid_target(name) {
            return Err(invalid(
                "search bias names must be 1-64 characters without surrounding spaces or controls",
            ));
        }
    }
    Ok(BiasSources {
        target: config.target,
        dictionary: config.dictionary,
    })
}

/// 読みのすべての区間（開始・終了はコードポイント位置）。空・長すぎる読みでは空。
pub fn reading_spans(reading: &str) -> Vec<(usize, usize, String)> {
    let chars: Vec<char> = reading.chars().collect();
    if chars.is_empty() || chars.len() > MAX_BIAS_READING_CHARS {
        return Vec::new();
    }
    let mut spans = Vec::with_capacity(chars.len() * (chars.len() + 1) / 2);
    for start in 0..chars.len() {
        for end in start + 1..=chars.len() {
            spans.push((start, end, chars[start..end].iter().collect()));
        }
    }
    spans
}

pub fn search_bias_definition() -> NodeDefinition {
    let choice = |id| {
        Port::packet(id)
            .with_language("ja")
            .with_root(RootConstraint::Choice)
    };
    let mut definition = NodeDefinition::new(
        SEARCH_BIAS_KIND,
        1,
        vec![InputPort::required(
            Port::packet(SEARCH_BIAS_READING_PORT).with_root(RootConstraint::Text),
        )],
        vec![
            choice(SEARCH_BIAS_LEARNED_PORT),
            choice(SEARCH_BIAS_WEIGHTS_PORT),
            choice(SEARCH_BIAS_SUPPRESSED_PORT),
        ],
    );
    let name =
        json!({"type": "string", "minLength": 1, "maxLength": crate::learning::MAX_TARGET_CHARS});
    definition.config_schema = json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {"target": name, "dictionary": name}
    });
    definition.default_config = json!({
        "target": "default",
        "dictionary": crate::personal::DEFAULT_DICTIONARY
    });
    definition
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_needs_at_least_one_valid_name() {
        let both = bias_sources(&search_bias_definition().default_config).unwrap();
        assert_eq!(both.target.as_deref(), Some("default"));
        assert_eq!(both.dictionary.as_deref(), Some("個人"));
        let only = bias_sources(&json!({"dictionary": "仕事"})).unwrap();
        assert_eq!(
            (only.target, only.dictionary.as_deref()),
            (None, Some("仕事"))
        );
        for bad in [
            json!({}),
            json!({"target": ""}),
            json!({"dictionary": " a"}),
            json!({"target": "a", "other": 1}),
            json!({"target": null, "dictionary": null}),
            json!("x"),
        ] {
            assert!(bias_sources(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn spans_cover_every_part_of_the_reading() {
        let spans = reading_spans("あいう");
        let texts: Vec<_> = spans.iter().map(|(s, e, t)| (*s, *e, t.as_str())).collect();
        assert_eq!(
            texts,
            [
                (0, 1, "あ"),
                (0, 2, "あい"),
                (0, 3, "あいう"),
                (1, 2, "い"),
                (1, 3, "いう"),
                (2, 3, "う")
            ]
        );
        assert_eq!(reading_spans(&"あ".repeat(64)).len(), 64 * 65 / 2);
        assert!(reading_spans(&"あ".repeat(65)).is_empty());
        assert!(reading_spans("").is_empty());
    }
}

/// 二重適用の検査（#425）。1つの IME 出力の上流で、同じ学習先の回数が「探索用の補正」の
/// `learned` と「学習の照会」の両方から届く構成、同じ個人辞書の重みが補正の `weights` と
/// 「個人辞書の調整」の `weights` の両方から届く構成を断る。抑制（`suppressed`）は何度
/// かけても結果が同じなので数えない。受け取るノードの種類は見ない（探索の規則を決めない）。
pub fn check_double_application(graph: &crate::graph::Graph) -> Result<(), CoreError> {
    use std::collections::BTreeSet;
    let refuse = |what: &str, name: &str| {
        Err(CoreError::new(
            "bias-graph",
            format!(
                "the {what} \"{name}\" reaches one conversion output both through the search bias and after the search"
            ),
        ))
    };
    fn upstream<'a>(graph: &'a crate::graph::Graph, start: &'a str) -> BTreeSet<&'a str> {
        let mut seen = BTreeSet::new();
        let mut stack = vec![start];
        while let Some(node) = stack.pop() {
            if seen.insert(node) {
                stack.extend(
                    graph
                        .edges
                        .iter()
                        .filter(|edge| edge.to.node == node)
                        .map(|edge| edge.from.node.as_str()),
                );
            }
        }
        seen
    }
    // A port of `node` feeds the flow when one of its edges ends inside `above`.
    let feeds = |above: &BTreeSet<&str>, node: &str, port: &str| {
        graph.edges.iter().any(|edge| {
            edge.from.node == node
                && edge.from.port == port
                && above.contains(edge.to.node.as_str())
        })
    };
    let config =
        |node: &crate::graph::NodeInstance, default: Value| node.config.clone().unwrap_or(default);
    for output in graph
        .nodes
        .iter()
        .filter(|node| crate::graph::ImeOutputUi::from_kind(&node.kind).is_some())
    {
        let above = upstream(graph, &output.id);
        let mut biased_targets = BTreeSet::new();
        let mut biased_dictionaries = BTreeSet::new();
        for node in graph
            .nodes
            .iter()
            .filter(|node| node.kind == SEARCH_BIAS_KIND && above.contains(node.id.as_str()))
        {
            let sources = bias_sources(&config(node, search_bias_definition().default_config))?;
            if let Some(target) = sources.target
                && feeds(&above, &node.id, SEARCH_BIAS_LEARNED_PORT)
            {
                biased_targets.insert(target);
            }
            if let Some(dictionary) = sources.dictionary
                && feeds(&above, &node.id, SEARCH_BIAS_WEIGHTS_PORT)
            {
                biased_dictionaries.insert(dictionary);
            }
        }
        for node in graph
            .nodes
            .iter()
            .filter(|node| above.contains(node.id.as_str()))
        {
            if node.kind == crate::learning::LEARN_LOOKUP_KIND
                && feeds(&above, &node.id, crate::learning::LEARN_LOOKUP_OUT_PORT)
            {
                let target =
                    crate::learning::learning_target(&config(node, json!({"target": "default"})))?;
                if biased_targets.contains(&target) {
                    return refuse("learning target", &target);
                }
            }
            if node.kind == crate::personal::PERSONAL_ADJUST_KIND
                && feeds(
                    &above,
                    &node.id,
                    crate::personal::PERSONAL_ADJUST_WEIGHTS_PORT,
                )
            {
                let dictionary = crate::personal::personal_dictionary(&config(
                    node,
                    json!({"dictionary": crate::personal::DEFAULT_DICTIONARY}),
                ))?;
                if biased_dictionaries.contains(&dictionary) {
                    return refuse("personal dictionary", &dictionary);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod double_tests {
    use super::*;
    use crate::graph::Graph;

    fn graph(extra_nodes: &str, extra_edges: &str) -> Graph {
        Graph::from_json(&format!(
            r#"{{"version":1,"nodes":[
            {{"id":"kana","kind":"text.romaji","version":1}},
            {{"id":"bias","kind":"search.bias","version":1,"config":{{"target":"main","dictionary":"個人"}}}},
            {{"id":"lattice","kind":"text.dictionary-lattice","version":1}},
            {{"id":"rerank","kind":"experimental.learning-rerank","version":1}},
            {{"id":"out","kind":"ime.output","version":1}}{extra_nodes}],
            "edges":[
            {{"from":{{"node":"kana","port":"out"}},"to":{{"node":"bias","port":"reading"}}}},
            {{"from":{{"node":"kana","port":"out"}},"to":{{"node":"lattice","port":"in"}}}},
            {{"from":{{"node":"bias","port":"learned"}},"to":{{"node":"lattice","port":"learned"}}}},
            {{"from":{{"node":"bias","port":"weights"}},"to":{{"node":"lattice","port":"weights"}}}},
            {{"from":{{"node":"bias","port":"suppressed"}},"to":{{"node":"lattice","port":"suppressed"}}}},
            {{"from":{{"node":"lattice","port":"out"}},"to":{{"node":"rerank","port":"candidates"}}}},
            {{"from":{{"node":"bias","port":"suppressed"}},"to":{{"node":"rerank","port":"suppressed"}}}},
            {{"from":{{"node":"rerank","port":"out"}},"to":{{"node":"out","port":"text"}}}}{extra_edges}]}}"#
        ))
        .unwrap()
    }

    const LOOKUP: &str =
        r#",{"id":"look","kind":"learn.lookup","version":1,"config":{"target":"main"}}"#;
    const LOOKUP_EDGES: &str = r#",{"from":{"node":"lattice","port":"out"},"to":{"node":"look","port":"candidates"}},
        {"from":{"node":"kana","port":"out"},"to":{"node":"look","port":"reading"}},
        {"from":{"node":"look","port":"out"},"to":{"node":"rerank","port":"learned"}}"#;
    const ADJUST: &str =
        r#",{"id":"adj","kind":"personal.adjust","version":1,"config":{"dictionary":"個人"}}"#;
    const ADJUST_IN: &str = r#",{"from":{"node":"lattice","port":"out"},"to":{"node":"adj","port":"candidates"}},
        {"from":{"node":"kana","port":"out"},"to":{"node":"adj","port":"reading"}}"#;

    #[test]
    fn learning_and_weights_are_applied_once_per_flow() {
        // Bias into the search, only hidden words after it: allowed.
        check_double_application(&graph("", "")).unwrap();
        // The same learning target again after the search: refused.
        let err = check_double_application(&graph(LOOKUP, LOOKUP_EDGES)).unwrap_err();
        assert_eq!(err.code, "bias-graph");
        // Another learning target after the search is a different factor: allowed.
        check_double_application(&graph(
            &LOOKUP.replace("\"main\"", "\"other\""),
            LOOKUP_EDGES,
        ))
        .unwrap();
        // Manual weights of the same dictionary twice: refused; its hidden words alone: allowed.
        let weights = format!(
            r#"{ADJUST_IN},{{"from":{{"node":"adj","port":"weights"}},"to":{{"node":"rerank","port":"weights"}}}}"#
        );
        assert!(check_double_application(&graph(ADJUST, &weights)).is_err());
        let hidden = format!(
            r#"{ADJUST_IN},{{"from":{{"node":"adj","port":"suppressed"}},"to":{{"node":"rerank","port":"suppressed"}}}}"#
        );
        check_double_application(&graph(ADJUST, &hidden)).unwrap();
        // A bias whose learned output is not connected applies no learning.
        let unwired = graph(LOOKUP, LOOKUP_EDGES);
        let mut unwired = unwired;
        unwired
            .edges
            .retain(|edge| edge.from.port != SEARCH_BIAS_LEARNED_PORT);
        check_double_application(&unwired).unwrap();
    }
}
