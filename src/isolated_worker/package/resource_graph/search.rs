//! A set search is an explicit group of exact branches and one result merger.
//! Only the individual pinned exact packages receive dictionary grants.
use super::*;

#[derive(Default)]
pub(super) struct Bindings<'a> {
    pub files: BTreeMap<&'a str, &'a FileDeclaration>,
    pub counts: BTreeMap<&'a str, usize>,
    pub lattices: BTreeMap<&'a str, Vec<(&'a FileDeclaration, Role)>>,
}

/// Settings of one lattice search. Set order is the order of equal costs.
pub(super) fn lattice_config(members: &[(&FileDeclaration, Role)]) -> Value {
    let sources: Vec<_> = members
        .iter()
        .map(|(file, role)| json!({"path":file.reference,"role":role}))
        .collect();
    json!({"sources":sources})
}

// Matches the existing merger ABI and the current Host file-count budget.
// A future consumer can define a different bound without changing set order.
const EXACT_PORTS: [&str; 4] = ["a", "b", "c", "d"];
const MERGE: &str = "experimental.dictionary-exact-merge";

impl Wiring {
    /// Lower one explicitly marked logical search into the existing reviewed
    /// group. No I/O, capability changes or per-keystroke graph construction.
    pub(super) fn expand_exact_searches(&mut self, source: &str) -> Result<(), CoreError> {
        let mut groups = BTreeMap::new();
        for (index, node) in self.nodes.iter().enumerate() {
            if node.kind == MERGE
                && node.version == 1
                && node
                    .config
                    .as_ref()
                    .is_some_and(|v| v == &json!({"search":"exact"}))
            {
                groups.insert(node.id.clone(), (index, None, None));
            }
        }
        if groups.is_empty() {
            return Ok(());
        }
        for edge in &self.resource_edges {
            if let Some((_, count, _)) = groups.get_mut(&edge.to.node) {
                let n = self.orders.get(&edge.from.node).map_or(0, Vec::len);
                if !(1..=EXACT_PORTS.len()).contains(&n) || count.replace(n).is_some() {
                    return Err(error("invalid-set-search", &edge.to.node));
                }
            }
        }
        let mut edges = Vec::new();
        for edge in std::mem::take(&mut self.edges) {
            if let Some((_, _, query)) = groups.get_mut(&edge.to.node) {
                if edge.to.port != "in" || query.replace(edge.from).is_some() {
                    return Err(error("invalid-set-search", &edge.to.node));
                }
            } else {
                edges.push(edge);
            }
        }
        let mut budget = MAX_BYTES;
        for (id, (index, count, query)) in groups {
            let (Some(n), Some(query)) = (count, query) else {
                return Err(error("invalid-set-search", &id));
            };
            if self.nodes.len() + self.resources.len() + self.sets().len() + n > MAX_NODES
                || edges.len() + self.resource_edges.len() + 2 * n > MAX_EDGES
            {
                return Err(error("graph-limit", &id));
            }
            self.nodes[index].config = None;
            for port in &EXACT_PORTS[..n] {
                budget = budget
                    .checked_sub(4 * id.len() + query.node.len() + query.port.len() + 64)
                    .ok_or_else(|| error("graph-limit", &id))?;
                let branch = format!("{id}__exact_{port}");
                self.nodes.push(NodeInstance {
                    id: branch.clone(),
                    kind: EXACT.into(),
                    version: 1,
                    config: None,
                });
                self.resource_inputs.push(Endpoint::new(&branch, SLOT));
                edges.push(Edge {
                    from: query.clone(),
                    to: Endpoint::new(&branch, "in"),
                });
                edges.push(Edge {
                    from: Endpoint::new(&branch, "out"),
                    to: Endpoint::new(&id, *port),
                });
            }
        }
        self.edges = edges;
        // Reject generated ID collisions with any processing or resource node.
        self.check_topology()?;
        self.original = Some(source.to_owned());
        Ok(())
    }

    pub(super) fn search_bindings<'a>(
        &'a self,
        files: &BTreeMap<&str, &'a FileDeclaration>,
        slots: &BTreeSet<&str>,
    ) -> Result<Bindings<'a>, CoreError> {
        let mut bindings = Bindings::default();
        if self.orders.is_empty() {
            return Ok(bindings);
        }
        let nodes: BTreeMap<_, _> = self.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        let mut incoming: BTreeMap<&str, Vec<&Edge>> = BTreeMap::new();
        let mut outgoing: BTreeMap<&str, usize> = BTreeMap::new();
        for edge in &self.edges {
            incoming.entry(&edge.to.node).or_default().push(edge);
            *outgoing.entry(&edge.from.node).or_default() += 1;
        }
        for wire in &self.resource_edges {
            let Some(order) = self.orders.get(&wire.from.node) else {
                continue;
            };
            let id = wire.to.node.as_str();
            if self.orders.contains_key(id) {
                continue; // Nested sets and selectors were resolved before binding.
            }
            let bad = || error("invalid-set-search", id);
            let merge = nodes.get(id).ok_or_else(bad)?;
            let roles = self.roles.get(&wire.from.node);
            if merge.kind == LATTICE && merge.version == 1 {
                let roles = roles.ok_or_else(|| error("missing-set-role", id))?;
                let count = |role| roles.iter().filter(|r| **r == role).count();
                if count(Role::Words) == 0
                    || count(Role::Connection) != 1
                    || count(Role::PosNames) != 1
                {
                    return Err(error("missing-set-role", id));
                }
                let members = order
                    .iter()
                    .map(|file| files[file.as_str()])
                    .zip(roles.iter().copied())
                    .collect();
                if wire.from.port != "out"
                    || wire.to.port != SLOT
                    || !slots.contains(id)
                    || bindings.lattices.insert(id, members).is_some()
                {
                    return Err(bad());
                }
                continue;
            }
            if merge.kind != MERGE || merge.version != 1 {
                return Err(error("unsupported-set-consumer", id));
            }
            if roles.is_some() {
                return Err(error("unsupported-set-role", id));
            }
            if wire.from.port != "out"
                || wire.to.port != SLOT
                || !slots.contains(id)
                || bindings.counts.insert(id, order.len()).is_some()
            {
                return Err(bad());
            }
            let edges = incoming.get(id).ok_or_else(bad)?;
            if edges.len() != order.len() {
                return Err(bad());
            }
            let mut query = None;
            for (port, file) in EXACT_PORTS.into_iter().zip(order) {
                let edge = edges.iter().find(|e| e.to.port == port).ok_or_else(bad)?;
                let branch = edge.from.node.as_str();
                let search = nodes.get(branch).ok_or_else(bad)?;
                if search.kind != EXACT
                    || search.version != 1
                    || !slots.contains(branch)
                    || edge.from.port != "out"
                    || outgoing.get(branch) != Some(&1)
                    || bindings
                        .files
                        .insert(branch, files[file.as_str()])
                        .is_some()
                {
                    return Err(bad());
                }
                let [input] = incoming.get(branch).ok_or_else(bad)?.as_slice() else {
                    return Err(bad());
                };
                if input.to.port != "in"
                    || query.replace(&input.from).is_some_and(|q| q != &input.from)
                {
                    return Err(bad());
                }
            }
        }
        Ok(bindings)
    }
}
