//! IMEの確定文字列・候補・入力中表示をグラフ上で指定する終端。
//!
//! このノードは実行対象にならない（出力ポートを持たず、実行は要求した出力の上流だけを辿る）。
//! 信頼側の Host が [`Graph::ime_output_sources`](crate::graph::Graph::ime_output_sources) で
//! 接続を読み、出口として使う。中身は本体に組み込み、パッケージから置き換えられない。
use crate::{
    graph::{
        IME_OUTPUT_CANDIDATES_PORT, IME_OUTPUT_KIND, IME_OUTPUT_PREEDIT_PORT, IME_OUTPUT_TEXT_PORT,
    },
    node::{
        CoreError, InputPort, Inputs, Node, NodeDefinition, Outputs, Port, RootConstraint,
        RunContext,
    },
};
use serde_json::Value;

pub struct ImeOutput;
impl Node for ImeOutput {
    fn definition(&self) -> NodeDefinition {
        NodeDefinition::new(
            IME_OUTPUT_KIND,
            1,
            vec![
                InputPort::required(
                    Port::packet(IME_OUTPUT_TEXT_PORT).with_root(RootConstraint::Text),
                ),
                InputPort::optional(
                    Port::packet(IME_OUTPUT_CANDIDATES_PORT).with_root(RootConstraint::Choice),
                ),
                InputPort::optional(
                    Port::packet(IME_OUTPUT_PREEDIT_PORT).with_root(RootConstraint::Text),
                ),
            ],
            vec![],
        )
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
}
