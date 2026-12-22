//! Host composition of system, practical and compatibility Nodes.
use crate::node::{CoreError, Registry};
mod demo;
pub use demo::*;
use demo::{config_keys, output};
pub mod bias;
pub mod ime_output;
pub mod initial_e2e;
pub mod learn;
pub mod personal;
pub mod route;

/// Kinds of the canonical Host system Nodes. Their implementation stays in the
/// trusted Host: packages and guests can never register or replace them.
pub const SYSTEM_NODE_KINDS: [&str; 15] = [
    "input.text",
    "demo.packet",
    "e2e.input",
    "e2e.output",
    crate::graph::IME_OUTPUT_KIND,
    crate::graph::IME_OUTPUT_HORIZONTAL_KIND,
    crate::graph::IME_OUTPUT_SEGMENT_TREE_KIND,
    crate::route::ROUTE_APP_KIND,
    crate::route::ROUTE_MERGE_KIND,
    crate::learning::LEARN_COMMIT_KIND,
    crate::learning::LEARN_STORE_KIND,
    crate::learning::LEARN_LOOKUP_KIND,
    crate::personal::PERSONAL_LOOKUP_KIND,
    crate::personal::PERSONAL_ADJUST_KIND,
    crate::bias::SEARCH_BIAS_KIND,
];

pub fn is_system_node_kind(kind: &str) -> bool {
    SYSTEM_NODE_KINDS.contains(&kind)
}

/// Canonical Host system adapters only. External execution never falls back to
/// the in-main processing implementations retained by the legacy Editor.
pub fn register_system_nodes(registry: &mut Registry) -> Result<(), CoreError> {
    registry.register(PacketSource)?;
    registry.register(initial_e2e::FixedInput)?;
    registry.register(initial_e2e::DebugOutput)?;
    registry.register(crate::nodes::runtime_input::RuntimeTextInput)?;
    for ui in crate::graph::ImeOutputUi::ALL {
        registry.register(ime_output::ImeOutput(ui))?;
    }
    registry.register(route::RouteApp)?;
    registry.register(route::RouteMerge)?;
    registry.register(learn::LearnCommit)?;
    registry.register(learn::LearnStore)?;
    registry.register(learn::LearnLookup)?;
    registry.register(personal::PersonalLookup)?;
    registry.register(personal::PersonalAdjust)?;
    registry.register(bias::SearchBias)?;
    Ok(())
}

/// Standard Main composition contains the fifteen canonical Host system adapters.
/// Processing kinds are loaded as approved external Wasm packages.
pub fn register_builtin_nodes(registry: &mut Registry) -> Result<(), CoreError> {
    register_system_nodes(registry)
}
#[cfg(test)]
mod system_tests {
    use super::*;
    use std::collections::BTreeSet;
    #[test]
    fn external_registry_starts_with_exactly_the_fifteen_canonical_host_system_adapters() {
        let mut registry = Registry::new();
        register_system_nodes(&mut registry).unwrap();
        let definitions: Vec<_> = registry.execution_definitions().collect();
        assert_eq!(definitions.len(), 15);
        assert_eq!(
            definitions
                .iter()
                .map(|d| d.definition.kind.as_str())
                .collect::<BTreeSet<_>>(),
            SYSTEM_NODE_KINDS.into()
        );
        assert!(definitions.iter().all(|d| d.definition.version == 1));
    }
}
