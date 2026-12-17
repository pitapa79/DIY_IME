//! IMEの確定文字列・候補・入力中表示をグラフ上で指定する終端。
//!
//! このノードは実行対象にならない（出力ポートを持たず、実行は要求した出力の上流だけを辿る）。
//! 信頼側の Host が [`Graph::ime_output_sources`](crate::graph::Graph::ime_output_sources) で
//! 接続を読み、出口として使う。中身は本体に組み込み、パッケージから置き換えられない。
use crate::{
    graph::{
        IME_OUTPUT_CANDIDATES_PORT, IME_OUTPUT_PREEDIT_PORT, IME_OUTPUT_READING_PORT,
        IME_OUTPUT_SEGMENTS_PORT, IME_OUTPUT_TEXT_PORT, ImeOutputUi,
    },
    node::{
        CoreError, InputPort, Inputs, Node, NodeDefinition, Outputs, Port, RootConstraint,
        RunContext,
    },
};
use serde_json::Value;

/// IME出力（UIノード）。種類ごとに候補の見せ方が異なり、交換は出力ノードごとに行う（#307）。
/// 見せ方は本体が描画記述として組み立てて描く。ノード自体は実行しない終端。
pub struct ImeOutput(pub ImeOutputUi);

impl Default for ImeOutput {
    fn default() -> Self {
        Self(ImeOutputUi::VerticalList)
    }
}

impl Node for ImeOutput {
    fn definition(&self) -> NodeDefinition {
        let mut inputs = vec![
            InputPort::required(Port::packet(IME_OUTPUT_TEXT_PORT).with_root(RootConstraint::Text)),
            InputPort::optional(
                Port::packet(IME_OUTPUT_CANDIDATES_PORT).with_root(RootConstraint::Choice),
            ),
            InputPort::optional(
                Port::packet(IME_OUTPUT_PREEDIT_PORT).with_root(RootConstraint::Text),
            ),
            // 候補の読み（#414）。辞書学習の確定イベントに付ける。つながなければ学習しない。
            InputPort::optional(
                Port::packet(IME_OUTPUT_READING_PORT).with_root(RootConstraint::Text),
            ),
        ];
        if self.0 == ImeOutputUi::SegmentTree {
            inputs.push(InputPort::optional(
                Port::packet(IME_OUTPUT_SEGMENTS_PORT).with_root(RootConstraint::Sequence),
            ));
        }
        NodeDefinition::new(self.0.kind(), 1, inputs, vec![])
    }
    fn execute(&self, _: RunContext<'_>, _: &Inputs, _: &Value) -> Result<Outputs, CoreError> {
        // 出力がないため通常は計画に含まれない。含まれても何も出さない終端として振る舞う。
        Ok(Outputs::new())
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        builtins::register_system_nodes,
        graph::{Endpoint, ExecutionPlan, Graph},
        node::Registry,
    };

    fn graph(edges: &str) -> Graph {
        serde_json::from_str(&format!(
            r#"{{"version":1,"nodes":[
                {{"id":"input","kind":"e2e.input","version":1}},
                {{"id":"ime","kind":"ime.output","version":1}}
            ],"edges":[{edges}]}}"#
        ))
        .unwrap()
    }

    #[test]
    fn connected_ime_output_compiles_and_names_the_text_source() {
        let mut registry = Registry::new();
        register_system_nodes(&mut registry).unwrap();
        let graph =
            graph(r#"{"from":{"node":"input","port":"out"},"to":{"node":"ime","port":"text"}}"#);
        ExecutionPlan::compile(&graph, &registry).unwrap();
        let sources = graph.ime_output_sources().unwrap();
        assert_eq!(sources.text, Endpoint::new("input", "out"));
        assert_eq!(sources.candidates, None);
        assert_eq!(sources.preedit, None);
    }

    #[test]
    fn live_display_can_share_the_text_source_but_requires_one_connection() {
        let mut registry = Registry::new();
        register_system_nodes(&mut registry).unwrap();
        let text = r#"{"from":{"node":"input","port":"out"},"to":{"node":"ime","port":"text"}}"#;
        let preedit =
            r#"{"from":{"node":"input","port":"out"},"to":{"node":"ime","port":"preedit"}}"#;
        let connected = graph(&format!("{text},{preedit}"));
        ExecutionPlan::compile(&connected, &registry).unwrap();
        let sources = connected.ime_output_sources().unwrap();
        assert_eq!(sources.preedit, Some(sources.text));
        assert!(
            graph(&format!("{text},{preedit},{preedit}"))
                .ime_output_sources()
                .is_none()
        );
    }

    #[test]
    fn reading_is_an_optional_text_input_that_needs_candidates() {
        let mut registry = Registry::new();
        register_system_nodes(&mut registry).unwrap();
        let text = r#"{"from":{"node":"input","port":"out"},"to":{"node":"ime","port":"text"}}"#;
        let reading =
            r#"{"from":{"node":"input","port":"out"},"to":{"node":"ime","port":"reading"}}"#;
        // 型は Text。プランとしてはつなげる。
        ExecutionPlan::compile(&graph(&format!("{text},{reading}")), &registry).unwrap();
        // 候補がない構成の読みは学習に使えないので、出口を決めない。
        assert!(
            graph(&format!("{text},{reading}"))
                .ime_output_sources()
                .is_none()
        );
        let with_candidates: Graph = serde_json::from_str(&format!(
            r#"{{"version":1,"nodes":[
                {{"id":"input","kind":"e2e.input","version":1}},
                {{"id":"choice","kind":"e2e.segment","version":1}},
                {{"id":"ime","kind":"ime.output","version":1}}
            ],"edges":[{text},{reading},
                {{"from":{{"node":"choice","port":"out"}},"to":{{"node":"ime","port":"candidates"}}}}]}}"#
        ))
        .unwrap();
        let sources = with_candidates.ime_output_sources().unwrap();
        assert_eq!(sources.reading, Some(Endpoint::new("input", "out")));
        assert!(
            graph(text).ime_output_sources().unwrap().reading.is_none(),
            "今の構成は読みなしのまま"
        );
        // 2本つないだ読みは受け付けない。
        let twice: Graph =
            serde_json::from_str(&serde_json::to_string(&with_candidates).unwrap().replacen(
                r#""edges":["#,
                &format!(r#""edges":[{reading},"#),
                1,
            ))
            .unwrap();
        assert!(twice.ime_output_sources().is_none());
    }

    #[test]
    fn text_input_is_required_and_candidates_must_be_choice() {
        let mut registry = Registry::new();
        register_system_nodes(&mut registry).unwrap();
        assert!(ExecutionPlan::compile(&graph(""), &registry).is_err());
        assert!(graph("").ime_output_sources().is_none());
        let text_as_candidates = graph(
            r#"{"from":{"node":"input","port":"out"},"to":{"node":"ime","port":"text"}},
               {"from":{"node":"input","port":"out"},"to":{"node":"ime","port":"candidates"}}"#,
        );
        assert!(ExecutionPlan::compile(&text_as_candidates, &registry).is_err());
    }

    #[test]
    fn each_ui_kind_is_one_exchangeable_terminal_and_segments_need_preedit() {
        use crate::graph::ImeOutputUi;
        let mut registry = Registry::new();
        register_system_nodes(&mut registry).unwrap();
        let tree = |kind: &str, ports: &[&str]| -> Graph {
            let edges: Vec<String> = ports
                .iter()
                .map(|port| {
                    format!(
                        r#"{{"from":{{"node":"input","port":"out"}},"to":{{"node":"ime","port":"{port}"}}}}"#
                    )
                })
                .collect();
            serde_json::from_str(&format!(
                r#"{{"version":1,"nodes":[
                    {{"id":"input","kind":"e2e.input","version":1}},
                    {{"id":"ime","kind":"{kind}","version":1}}
                ],"edges":[{}]}}"#,
                edges.join(",")
            ))
            .unwrap()
        };
        for ui in ImeOutputUi::ALL {
            let graph = tree(ui.kind(), &["text"]);
            ExecutionPlan::compile(&graph, &registry).unwrap();
            assert_eq!(graph.ime_output_sources().unwrap().ui, ui);
        }
        // 文節は Sequence のポート。Text の出力はつなげず、入力中の表示も必須。
        let text_as_segments = tree("ime.output.segment-tree", &["text", "preedit", "segments"]);
        assert!(ExecutionPlan::compile(&text_as_segments, &registry).is_err());
        let without_preedit = tree("ime.output.segment-tree", &["text", "segments"]);
        assert!(without_preedit.ime_output_sources().is_none());
        let with_preedit = tree("ime.output.segment-tree", &["text", "preedit", "segments"]);
        let sources = with_preedit.ime_output_sources().unwrap();
        assert_eq!(sources.segments, Some(Endpoint::new("input", "out")));
        // 縦一覧に文節ポートはない。
        assert!(
            ExecutionPlan::compile(&tree("ime.output", &["text", "segments"]), &registry).is_err()
        );
        // 終端は常に1つ。種類が違っても2つあれば出口を決めない。
        let two: Graph = serde_json::from_str(
            r#"{"version":1,"nodes":[
                {"id":"input","kind":"e2e.input","version":1},
                {"id":"a","kind":"ime.output","version":1},
                {"id":"b","kind":"ime.output.horizontal-list","version":1}
            ],"edges":[
                {"from":{"node":"input","port":"out"},"to":{"node":"a","port":"text"}},
                {"from":{"node":"input","port":"out"},"to":{"node":"b","port":"text"}}
            ]}"#,
        )
        .unwrap();
        assert!(two.ime_output_sources().is_none());
    }
}
