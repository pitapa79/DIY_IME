//! 辞書学習のシステムノードとつなぎ方（#404、#415）。
//!
//! - 「確定入力」(`learn.commit`)：候補一覧で確定した表記・読み・順位を出す。信頼側の Host が
//!   確定を確かめたときだけ、通常の変換とは別の「確定の実行」で動く。
//! - 「学習先」(`learn.store`)：つながった値を、その確定の「この読みでこの表記を1回」として
//!   保存する。出力はなく、`ime.output` と同じく Host が接続を読み取る終点。
//! - 「学習の照会」(`learn.lookup`)：今の候補それぞれの保存済みの回数を返す。履歴の一覧は返さない。
//!
//! 通常の変換に確定入力が混ざらないこと、確定の実行が打鍵の入力や照会を読まないことを、
//! 計画の時点で [`learning_wiring`] が検査する。
use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::graph::{Edge, Endpoint, Graph, NodeInstance};
use crate::node::{CoreError, InputPort, NodeDefinition, Port, RootConstraint};

pub const LEARN_COMMIT_KIND: &str = "learn.commit";
pub const LEARN_STORE_KIND: &str = "learn.store";
pub const LEARN_LOOKUP_KIND: &str = "learn.lookup";
pub const LEARNING_KINDS: [&str; 3] = [LEARN_COMMIT_KIND, LEARN_STORE_KIND, LEARN_LOOKUP_KIND];

/// 確定入力の出力：確定した表記（Text、`meta.reading` に読み）。
pub const LEARN_COMMIT_OUT_PORT: &str = "out";
/// 確定入力の出力：一覧の何番目だったか（0 からの10進数の Text）。
pub const LEARN_COMMIT_RANK_PORT: &str = "rank";
/// 確定入力の出力：一覧で選択を動かしたか（`true` / `false` の Text）。
pub const LEARN_COMMIT_MOVED_PORT: &str = "moved";
/// 学習先の入力：保存する表記（Text）。空の Choice・出力なしなら保存しない。
pub const LEARN_STORE_IN_PORT: &str = "in";
/// 学習の照会の入力：今の候補（Choice）と、その読み（Text）。
pub const LEARN_LOOKUP_CANDIDATES_PORT: &str = "candidates";
pub const LEARN_LOOKUP_READING_PORT: &str = "reading";
/// 学習の照会の出力：保存済みの表記ごとの回数（Choice。各選択肢は Text で score が回数）。
pub const LEARN_LOOKUP_OUT_PORT: &str = "out";

/// 学習先の名前の最大文字数。
pub const MAX_TARGET_CHARS: usize = 64;

pub fn is_learning_kind(kind: &str) -> bool {
    LEARNING_KINDS.contains(&kind)
}

fn is_bias(kind: &str) -> bool {
    kind == crate::bias::SEARCH_BIAS_KIND
}

/// 学習先の名前として使えるか：1〜64文字、前後の空白・制御文字なし。
pub fn valid_target(target: &str) -> bool {
    let count = target.chars().count();
    (1..=MAX_TARGET_CHARS).contains(&count)
        && target.trim() == target
        && !target.chars().any(char::is_control)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TargetConfig {
    target: String,
}

/// 学習先・学習の照会の設定 `{"target": "<名前>"}` を検査して名前を返す。
pub fn learning_target(config: &Value) -> Result<String, CoreError> {
    let config: TargetConfig = serde_json::from_value(config.clone()).map_err(|_| {
        CoreError::new(
            "invalid-config",
            "learning config must be {\"target\": name}",
        )
    })?;
    if !valid_target(&config.target) {
        return Err(CoreError::new(
            "invalid-config",
            "learning target must be 1-64 characters without surrounding spaces or controls",
        ));
    }
    Ok(config.target)
}

fn target_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["target"],
        "properties": {"target": {"type": "string", "minLength": 1, "maxLength": MAX_TARGET_CHARS}}
    })
}

pub fn learn_commit_definition() -> NodeDefinition {
    NodeDefinition::new(
        LEARN_COMMIT_KIND,
        1,
        vec![],
        vec![
            Port::packet(LEARN_COMMIT_OUT_PORT)
                .with_language("ja")
                .with_root(RootConstraint::Text),
            Port::packet(LEARN_COMMIT_RANK_PORT).with_root(RootConstraint::Text),
            Port::packet(LEARN_COMMIT_MOVED_PORT).with_root(RootConstraint::Text),
        ],
    )
}

pub fn learn_store_definition() -> NodeDefinition {
    let mut definition = NodeDefinition::new(
        LEARN_STORE_KIND,
        1,
        vec![InputPort::required(Port::packet(LEARN_STORE_IN_PORT))],
        vec![],
    );
    definition.config_schema = target_schema();
    definition.default_config = json!({"target": "default"});
    definition
}

pub fn learn_lookup_definition() -> NodeDefinition {
    let mut definition = NodeDefinition::new(
        LEARN_LOOKUP_KIND,
        1,
        vec![
            InputPort::required(Port::packet(LEARN_LOOKUP_CANDIDATES_PORT)),
            InputPort::required(
                Port::packet(LEARN_LOOKUP_READING_PORT).with_root(RootConstraint::Text),
            ),
        ],
        // 並べ替えノード（experimental.learning-rerank）の learned は日本語の Choice を受ける（#416）。
        vec![
            Port::packet(LEARN_LOOKUP_OUT_PORT)
                .with_language("ja")
                .with_root(RootConstraint::Choice),
        ],
    );
    definition.config_schema = target_schema();
    definition.default_config = json!({"target": "default"});
    definition
}

/// グラフ上の学習のつなぎ方。学習ノードがないグラフでは `None`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearningWiring {
    /// 確定入力のノード ID（保存先があるときは必ずある）。
    pub commit: Option<String>,
    /// 学習先ノードごとの（ノード ID、学習先、保存する値の出どころ）。ノード ID 順。
    pub stores: Vec<LearningStoreNode>,
    /// 学習の照会ノードごとの（ノード ID、学習先）。ノード ID 順。
    pub lookups: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearningStoreNode {
    pub id: String,
    pub target: String,
    pub source: Endpoint,
}

impl LearningWiring {
    /// 確定の実行で求める出口（学習先につながった値）。重複なし。
    pub fn commit_targets(&self) -> Vec<Endpoint> {
        let mut targets: Vec<Endpoint> = Vec::new();
        for store in &self.stores {
            if !targets.contains(&store.source) {
                targets.push(store.source.clone());
            }
        }
        targets
    }
    /// 照会・保存に使う学習先の名前。
    pub fn targets(&self) -> BTreeSet<String> {
        self.stores
            .iter()
            .map(|store| store.target.clone())
            .chain(self.lookups.iter().map(|(_, target)| target.clone()))
            .collect()
    }
}

fn wiring_error(message: &str) -> CoreError {
    CoreError::new("learning-graph", message.to_owned())
}

/// 指定した出口の上流にあるノード（出口のノード自身を含む）。
fn upstream<'a>(edges: &'a [Edge], starts: impl IntoIterator<Item = &'a str>) -> BTreeSet<&'a str> {
    let mut seen = BTreeSet::new();
    let mut stack: Vec<&str> = starts.into_iter().collect();
    while let Some(node) = stack.pop() {
        if !seen.insert(node) {
            continue;
        }
        stack.extend(
            edges
                .iter()
                .filter(|edge| edge.to.node == node)
                .map(|edge| edge.from.node.as_str()),
        );
    }
    seen
}

/// 学習ノードの置き方を検査する。
///
/// - 確定入力はグラフに1つまで。学習先があるなら、すべての学習先の上流に確定入力がある。
/// - 学習先の上流には、打鍵の入力（`input.text`）・学習の照会・個人辞書の照会・ほかの学習先を置かない。
/// - IME出力と学習の照会の上流には確定入力を置かない（通常の変換は確定入力から始まらない）。
pub fn learning_wiring(graph: &Graph) -> Result<Option<LearningWiring>, CoreError> {
    let kind_of: BTreeMap<&str, &NodeInstance> = graph
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();
    let learning: Vec<&NodeInstance> = graph
        .nodes
        .iter()
        .filter(|node| is_learning_kind(&node.kind) || is_bias(&node.kind))
        .collect();
    if learning.is_empty() {
        return Ok(None);
    }
    crate::bias::check_double_application(graph)?;
    let config = |node: &NodeInstance| {
        node.config.clone().unwrap_or_else(|| {
            if is_bias(&node.kind) {
                crate::bias::search_bias_definition().default_config
            } else {
                json!({"target": "default"})
            }
        })
    };
    let commits: Vec<&NodeInstance> = learning
        .iter()
        .copied()
        .filter(|node| node.kind == LEARN_COMMIT_KIND)
        .collect();
    if commits.len() > 1 {
        return Err(wiring_error("a graph can have at most one commit input"));
    }
    let commit = commits.first().map(|node| node.id.clone());
    let mut stores = Vec::new();
    let mut lookups = Vec::new();
    for node in &learning {
        match node.kind.as_str() {
            LEARN_STORE_KIND => {
                let target = learning_target(&config(node))?;
                let mut sources = graph
                    .edges
                    .iter()
                    .filter(|edge| edge.to.node == node.id && edge.to.port == LEARN_STORE_IN_PORT)
                    .map(|edge| edge.from.clone());
                let source = sources
                    .next()
                    .ok_or_else(|| wiring_error("learning store input is not connected"))?;
                if sources.next().is_some() {
                    return Err(wiring_error("learning store takes one connection"));
                }
                stores.push(LearningStoreNode {
                    id: node.id.clone(),
                    target,
                    source,
                });
            }
            LEARN_LOOKUP_KIND => {
                lookups.push((node.id.clone(), learning_target(&config(node))?));
            }
            // 探索用の補正（#425）は、学習先があれば学習の照会と同じに数える。
            crate::bias::SEARCH_BIAS_KIND => {
                if let Some(target) = crate::bias::bias_sources(&config(node))?.target {
                    lookups.push((node.id.clone(), target));
                }
            }
            _ => {}
        }
    }
    stores.sort_by(|a, b| a.id.cmp(&b.id));
    lookups.sort();
    for store in &stores {
        let above = upstream(&graph.edges, [store.source.node.as_str()]);
        if !commit
            .as_deref()
            .is_some_and(|commit| above.contains(commit))
        {
            return Err(wiring_error(
                "a learning store must be fed from the commit input",
            ));
        }
        if above.iter().any(|id| {
            kind_of.get(id).is_some_and(|node| {
                node.kind == "input.text"
                    || node.kind == LEARN_LOOKUP_KIND
                    || node.kind == LEARN_STORE_KIND
                    || is_bias(&node.kind)
                    || crate::personal::is_personal_kind(&node.kind)
            })
        }) {
            return Err(wiring_error(
                "a learning store must not read typed input or learning lookups",
            ));
        }
    }
    if let Some(commit) = commit.as_deref() {
        let mut ordinary: Vec<&str> = graph
            .nodes
            .iter()
            .filter(|node| {
                node.kind == LEARN_LOOKUP_KIND
                    || is_bias(&node.kind)
                    || crate::graph::ImeOutputUi::from_kind(&node.kind).is_some()
            })
            .map(|node| node.id.as_str())
            .collect();
        ordinary.sort();
        if upstream(&graph.edges, ordinary).contains(commit) {
            return Err(wiring_error(
                "conversion outputs and learning lookups must not read the commit input",
            ));
        }
    }
    Ok(Some(LearningWiring {
        commit,
        stores,
        lookups,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(nodes: &str, edges: &str) -> Graph {
        Graph::from_json(&format!(
            r#"{{"version":1,"nodes":[{nodes}],"edges":[{edges}]}}"#
        ))
        .unwrap()
    }

    const BASE: &str = r#"{"id":"input","kind":"input.text","version":1},
        {"id":"kana","kind":"text.romaji","version":1},
        {"id":"dict","kind":"dictionary.exact","version":1},
        {"id":"look","kind":"learn.lookup","version":1,"config":{"target":"main"}},
        {"id":"order","kind":"learning.order","version":1},
        {"id":"out","kind":"ime.output","version":1},
        {"id":"commit","kind":"learn.commit","version":1},
        {"id":"rule","kind":"learning.rule","version":1},
        {"id":"store","kind":"learn.store","version":1,"config":{"target":"main"}}"#;
    const EDGES: &str = r#"{"from":{"node":"input","port":"out"},"to":{"node":"kana","port":"in"}},
        {"from":{"node":"kana","port":"out"},"to":{"node":"dict","port":"in"}},
        {"from":{"node":"dict","port":"out"},"to":{"node":"look","port":"candidates"}},
        {"from":{"node":"kana","port":"out"},"to":{"node":"look","port":"reading"}},
        {"from":{"node":"dict","port":"out"},"to":{"node":"order","port":"candidates"}},
        {"from":{"node":"look","port":"out"},"to":{"node":"order","port":"counts"}},
        {"from":{"node":"order","port":"out"},"to":{"node":"out","port":"text"}},
        {"from":{"node":"order","port":"out"},"to":{"node":"out","port":"candidates"}},
        {"from":{"node":"kana","port":"out"},"to":{"node":"out","port":"reading"}},
        {"from":{"node":"commit","port":"out"},"to":{"node":"rule","port":"in"}},
        {"from":{"node":"commit","port":"moved"},"to":{"node":"rule","port":"moved"}},
        {"from":{"node":"rule","port":"out"},"to":{"node":"store","port":"in"}}"#;

    #[test]
    fn a_learning_graph_reports_its_commit_stores_and_lookups() {
        let wiring = learning_wiring(&graph(BASE, EDGES)).unwrap().unwrap();
        assert_eq!(wiring.commit.as_deref(), Some("commit"));
        assert_eq!(
            wiring.stores,
            [LearningStoreNode {
                id: "store".into(),
                target: "main".into(),
                source: Endpoint::new("rule", "out"),
            }]
        );
        assert_eq!(wiring.lookups, [("look".into(), "main".into())]);
        assert_eq!(wiring.commit_targets(), [Endpoint::new("rule", "out")]);
        assert_eq!(wiring.targets().into_iter().collect::<Vec<_>>(), ["main"]);
        assert_eq!(
            learning_wiring(&graph(
                r#"{"id":"input","kind":"input.text","version":1}"#,
                ""
            ))
            .unwrap(),
            None
        );
    }

    #[test]
    fn learning_must_stay_apart_from_ordinary_conversion() {
        let rejected = |nodes: &str, edges: &str| {
            assert_eq!(
                learning_wiring(&graph(nodes, edges)).unwrap_err().code,
                "learning-graph",
                "{edges}"
            );
        };
        // The commit input feeding the conversion output.
        rejected(
            BASE,
            &format!(
                r#"{EDGES},{{"from":{{"node":"commit","port":"rank"}},"to":{{"node":"order","port":"extra"}}}}"#
            ),
        );
        // Typed input or a lookup reaching the store.
        rejected(
            BASE,
            &format!(
                r#"{EDGES},{{"from":{{"node":"input","port":"out"}},"to":{{"node":"rule","port":"typed"}}}}"#
            ),
        );
        rejected(
            BASE,
            &format!(
                r#"{EDGES},{{"from":{{"node":"look","port":"out"}},"to":{{"node":"rule","port":"counts"}}}}"#
            ),
        );
        // A store without the commit input, an unconnected store, two commit inputs.
        rejected(
            r#"{"id":"input","kind":"input.text","version":1},
               {"id":"store","kind":"learn.store","version":1,"config":{"target":"main"}}"#,
            r#"{"from":{"node":"input","port":"out"},"to":{"node":"store","port":"in"}}"#,
        );
        rejected(
            r#"{"id":"store","kind":"learn.store","version":1,"config":{"target":"main"}}"#,
            "",
        );
        rejected(
            r#"{"id":"a","kind":"learn.commit","version":1},{"id":"b","kind":"learn.commit","version":1}"#,
            "",
        );
    }

    #[test]
    fn a_search_bias_counts_as_a_lookup_and_stays_apart_from_commits() {
        let bias = r#",{"id":"bias","kind":"search.bias","version":1,"config":{"target":"other","dictionary":"個人"}}"#;
        let wiring = learning_wiring(&graph(&format!("{BASE}{bias}"), EDGES))
            .unwrap()
            .unwrap();
        assert_eq!(
            wiring.lookups,
            [
                ("bias".into(), "other".into()),
                ("look".into(), "main".into())
            ]
        );
        // Without a target it reads no learning; alone it still makes a (learning-free) wiring.
        let only = learning_wiring(&graph(
            r#"{"id":"bias","kind":"search.bias","version":1,"config":{"dictionary":"個人"}}"#,
            "",
        ))
        .unwrap()
        .unwrap();
        assert!(only.lookups.is_empty() && only.stores.is_empty());
        for edge in [
            // The bias must not reach a learning store.
            r#"{"from":{"node":"bias","port":"learned"},"to":{"node":"rule","port":"extra"}}"#,
            // Nor read the commit input.
            r#"{"from":{"node":"commit","port":"out"},"to":{"node":"bias","port":"reading"}}"#,
        ] {
            assert_eq!(
                learning_wiring(&graph(&format!("{BASE}{bias}"), &format!("{EDGES},{edge}")))
                    .unwrap_err()
                    .code,
                "learning-graph",
                "{edge}"
            );
        }
    }

    #[test]
    fn target_names_are_checked() {
        assert_eq!(
            learning_target(&json!({"target":"学習 1"})).unwrap(),
            "学習 1"
        );
        for bad in [
            json!({}),
            json!({"target": ""}),
            json!({"target": " main"}),
            json!({"target": "a\nb"}),
            json!({"target": "x".repeat(65)}),
            json!({"target": "main", "extra": 1}),
        ] {
            assert!(learning_target(&bad).is_err(), "{bad}");
        }
        // The default config is a valid target.
        assert_eq!(
            learning_target(&learn_store_definition().default_config).unwrap(),
            "default"
        );
    }
}
