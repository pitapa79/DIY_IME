//! Static set composition. Only declaration IDs survive resolution; a set is
//! never a path, a permission, or a list of already-authorized dictionaries.
use super::{CoreError, MAX_BYTES, Wiring, error};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const LIMIT: usize = 4;
const MAX_DEPTH: usize = 8;
const SET: &str = "dictionary.set";
const SELECT: &str = "dictionary.select";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SetDeclaration {
    pub(super) id: String,
    kind: String,
    version: u32,
    slots: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selected: Option<String>,
}

impl Wiring {
    pub(super) fn sets(&self) -> &[SetDeclaration] {
        self.resource_sets.as_deref().unwrap_or_default()
    }

    pub(super) fn resolve_sets(
        &self,
        order: &[usize],
    ) -> Result<BTreeMap<String, Vec<String>>, CoreError> {
        if self.sets().is_empty() {
            return Err(error("missing-set", "resourceSets"));
        }
        let files: BTreeMap<_, _> = self
            .resources
            .iter()
            .map(|f| (&f.id, &f.reference))
            .collect();
        let sets: BTreeMap<_, _> = self.sets().iter().map(|s| (&s.id, s)).collect();
        for set in self.sets() {
            let select = set.kind == SELECT;
            if set.version != 1 || !(set.kind == SET || select) {
                return Err(error("resource-kind", &set.id));
            }
            if set.slots.is_empty()
                || set.slots.len() > LIMIT
                || (select && set.slots.len() < 2)
                || set
                    .slots
                    .iter()
                    .any(|s| !matches!(s.as_str(), "slot1" | "slot2" | "slot3" | "slot4"))
                || set.slots.iter().collect::<BTreeSet<_>>().len() != set.slots.len()
            {
                return Err(error("invalid-set-slots", &set.id));
            }
            if select != set.selected.is_some()
                || set
                    .selected
                    .as_ref()
                    .is_some_and(|s| !set.slots.contains(s))
            {
                return Err(error("invalid-selection", &set.id));
            }
        }
        let mut sources = BTreeMap::new();
        for edge in &self.resource_edges {
            let Some(target) = sets.get(&edge.to.node) else {
                continue;
            };
            if edge.from.port != "out" || !target.slots.contains(&edge.to.port) {
                return Err(error("unknown-slot", &target.id));
            }
            if sources
                .insert((&target.id, &edge.to.port), &edge.from.node)
                .is_some()
            {
                return Err(error("duplicate-resource", &target.id));
            }
        }
        let mut resolved: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut depths = BTreeMap::new();
        let mut budget = MAX_BYTES;
        let base = self.nodes.len() + self.resources.len();
        for &index in order.iter().filter(|&&i| i >= base) {
            let set = &self.sets()[index - base];
            let select = set.kind == SELECT;
            let mut refs = BTreeSet::new();
            let mut choices = BTreeSet::new();
            let mut members = Vec::new();
            let mut depth = 1;
            for slot in &set.slots {
                let &source = sources
                    .get(&(&set.id, slot))
                    .ok_or_else(|| error("missing-resource", &set.id))?;
                let ids = if !select && files.contains_key(source) {
                    std::slice::from_ref(source)
                } else if sets.get(source).is_some_and(|s| s.kind == SET) {
                    depth = depth.max(depths[source] + 1);
                    resolved[source].as_slice()
                } else {
                    return Err(error("set-input-type", &set.id));
                };
                if select && !choices.insert(source) {
                    return Err(error("duplicate-choice", &set.id));
                }
                if select && set.selected.as_ref() != Some(slot) {
                    continue;
                }
                for id in ids {
                    if !refs.insert(files[id]) {
                        return Err(error("duplicate-member", &set.id));
                    }
                    if members.len() >= LIMIT {
                        return Err(error("set-limit", &set.id));
                    }
                    budget = budget
                        .checked_sub(id.len())
                        .ok_or_else(|| error("graph-limit", &set.id))?;
                    members.push(id.clone());
                }
            }
            if depth > MAX_DEPTH {
                return Err(error("set-depth", &set.id));
            }
            depths.insert(&set.id, depth);
            resolved.insert(set.id.clone(), members);
        }
        Ok(resolved)
    }
}
