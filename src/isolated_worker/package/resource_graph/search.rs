//! A set search is an explicit group of exact branches and one result merger.
//! Only the individual pinned exact packages receive dictionary grants.
use super::*;

#[derive(Default)]
pub(super) struct Bindings<'a> {
    pub files: BTreeMap<&'a str, &'a FileDeclaration>,
    pub counts: BTreeMap<&'a str, usize>,
}

impl Wiring {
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
            if merge.kind != "experimental.dictionary-exact-merge" || merge.version != 1 {
                return Err(error("unsupported-set-consumer", id));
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
            for (port, file) in ["a", "b", "c", "d"].into_iter().zip(order) {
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
