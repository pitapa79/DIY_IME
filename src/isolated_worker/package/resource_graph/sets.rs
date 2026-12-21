//! Static set composition. Only declaration IDs survive resolution; a set is
//! never a path, a permission, or a list of already-authorized dictionaries.
use super::{CoreError, MAX_BYTES, Wiring, error};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const LIMIT: usize = 4;
/// A set whose slots declare roles feeds one lattice search (#424).
const ROLE_LIMIT: usize = 16;
const MAX_DEPTH: usize = 8;
const SET: &str = "dictionary.set";
const SELECT: &str = "dictionary.select";

/// What a file means to a lattice search. Never a permission to read it.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) enum Role {
    Words,
    Connection,
    PosNames,
    List,
}

fn slot_number(slot: &str) -> Option<usize> {
    let digits = slot.strip_prefix("slot")?;
    let number = digits.parse().ok()?;
    ((1..=ROLE_LIMIT).contains(&number) && number.to_string() == digits).then_some(number)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SetDeclaration {
    pub(super) id: String,
    kind: String,
    version: u32,
    slots: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selected: Option<String>,
    /// Role of every slot that holds a file. A slot holding a set has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    roles: Option<BTreeMap<String, Role>>,
}

/// Expanded members in order, and their roles when the set declares them.
#[derive(Default)]
pub(super) struct ResolvedSets {
    pub(super) orders: BTreeMap<String, Vec<String>>,
    pub(super) roles: BTreeMap<String, Vec<Role>>,
}

impl Wiring {
    pub(super) fn sets(&self) -> &[SetDeclaration] {
        self.resource_sets.as_deref().unwrap_or_default()
    }

    pub(super) fn resolve_sets(&self, order: &[usize]) -> Result<ResolvedSets, CoreError> {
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
            let limit = if set.roles.is_some() {
                ROLE_LIMIT
            } else {
                LIMIT
            };
            if set.slots.is_empty()
                || set.slots.len() > limit
                || (select && set.slots.len() < 2)
                || set
                    .slots
                    .iter()
                    .any(|s| slot_number(s).is_none_or(|n| n > limit))
                || set.slots.iter().collect::<BTreeSet<_>>().len() != set.slots.len()
            {
                return Err(error("invalid-set-slots", &set.id));
            }
            if set.roles.as_ref().is_some_and(|roles| {
                select || roles.is_empty() || roles.keys().any(|slot| !set.slots.contains(slot))
            }) {
                return Err(error("invalid-set-role", &set.id));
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
        let mut resolved = ResolvedSets::default();
        let mut depths = BTreeMap::new();
        let mut budget = MAX_BYTES;
        let base = self.nodes.len() + self.resources.len();
        for &index in order.iter().filter(|&&i| i >= base) {
            let set = &self.sets()[index - base];
            let select = set.kind == SELECT;
            let mut refs = BTreeSet::new();
            let mut choices = BTreeSet::new();
            let mut members = Vec::new();
            let mut roles = Vec::new();
            let mut depth = 1;
            for slot in &set.slots {
                let &source = sources
                    .get(&(&set.id, slot))
                    .ok_or_else(|| error("missing-resource", &set.id))?;
                let role = set.roles.as_ref().and_then(|r| r.get(slot));
                let ids = if !select && files.contains_key(source) {
                    if role.is_some() != set.roles.is_some() {
                        return Err(error("invalid-set-role", &set.id));
                    }
                    roles.extend(role);
                    std::slice::from_ref(source)
                } else if sets.get(source).is_some_and(|s| s.kind == SET) {
                    if role.is_some() {
                        return Err(error("invalid-set-role", &set.id));
                    }
                    depth = depth.max(depths[source] + 1);
                    let inherited = resolved.roles.get(source);
                    if !select || set.selected.as_ref() == Some(slot) {
                        roles.extend(inherited.into_iter().flatten());
                    }
                    resolved.orders[source].as_slice()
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
                    let limit = if roles.is_empty() { LIMIT } else { ROLE_LIMIT };
                    if members.len() >= limit {
                        return Err(error("set-limit", &set.id));
                    }
                    budget = budget
                        .checked_sub(id.len())
                        .ok_or_else(|| error("graph-limit", &set.id))?;
                    members.push(id.clone());
                }
            }
            // Either every expanded member has a role or none does.
            if !roles.is_empty() && roles.len() != members.len() {
                return Err(error("invalid-set-role", &set.id));
            }
            if depth > MAX_DEPTH {
                return Err(error("set-depth", &set.id));
            }
            depths.insert(&set.id, depth);
            if !roles.is_empty() {
                resolved.roles.insert(set.id.clone(), roles);
            }
            resolved.orders.insert(set.id.clone(), members);
        }
        Ok(resolved)
    }
}
