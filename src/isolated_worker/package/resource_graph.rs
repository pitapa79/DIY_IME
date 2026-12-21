//! Host-only graph document boundary. Resolving a document is not authorization.
//! The external Host retains both the original wiring and the resolved review.
use super::{Package, is_bundled_package};
use crate::{
    builtins::register_system_nodes,
    graph::{Edge, Endpoint, Graph, NodeInstance},
    isolated_worker::adapter::{DictionaryBindings, dictionary_reference, unique_json},
    node::{CoreError, NodeDefinition, Registry, RootConstraint},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

mod search;
mod sets;
use search::Bindings;
use sets::{Role, SetDeclaration};

const EXACT: &str = "text.dictionary-exact";
const SLOT: &str = "dictionary";
/// #424: one node reads every file of a set whose slots declare roles.
const LATTICE: &str = "text.dictionary-lattice";
const LATTICE_BINDING: &str = "lattice";

// Limits apply only to the new editing format. Bound derived fan-out as well.
const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_NODES: usize = 4096;
const MAX_EDGES: usize = 16384;

fn error(code: &str, location: impl ToString) -> CoreError {
    CoreError::new(code, location.to_string())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FileDeclaration {
    id: String,
    kind: String,
    version: u32,
    reference: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Wiring {
    version: u32,
    nodes: Vec<NodeInstance>,
    edges: Vec<Edge>,
    resources: Vec<FileDeclaration>,
    resource_inputs: Vec<Endpoint>,
    resource_edges: Vec<Edge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resource_sets: Option<Vec<SetDeclaration>>,
    // Plan-local structural evidence. No handles, bytes or grants cross this boundary.
    #[serde(skip)]
    orders: BTreeMap<String, Vec<String>>,
    #[serde(skip)]
    roles: BTreeMap<String, Vec<Role>>,
    // Expanded branches are plan-local. Never export them as user wiring.
    #[serde(skip)]
    original: Option<String>,
}

enum Format {
    Legacy(Graph),
    Wired(Wiring),
}

/// Original editing document. Never serialize the derived settings back into it.
pub struct GraphDocument(Format);

/// Provenance for one input, independent of other consumers of the same file.
#[derive(Debug, PartialEq, Eq)]
pub struct DictionaryInput {
    pub declaration: String,
    pub consumer: Endpoint,
    /// Host binding and file the package asks to read for this input.
    pub binding: String,
    pub reference: String,
    pub package_digest: String,
    pub policy_sha256: String,
}

/// This is a structural review, not a runnable plan or a resource grant.
pub struct GraphReview<'a> {
    source: &'a GraphDocument,
    effective: Graph,
    inputs: Vec<DictionaryInput>,
}

impl GraphReview<'_> {
    pub(super) fn into_parts(self) -> (Graph, Vec<DictionaryInput>) {
        (self.effective, self.inputs)
    }
    pub fn source(&self) -> &GraphDocument {
        self.source
    }
    pub fn inputs(&self) -> &[DictionaryInput] {
        &self.inputs
    }

    /// Explicit export only. Sharing is expanded and approvals are never exported.
    pub fn export_v1(&self) -> Result<String, CoreError> {
        if let Format::Wired(w) = &self.source.0 {
            if w.resource_sets.is_some() {
                return Err(error("set-export-unsupported", "resourceSets"));
            }
            let used: BTreeSet<_> = self.inputs.iter().map(|i| &i.declaration).collect();
            if let Some(file) = w.resources.iter().find(|r| !used.contains(&r.id)) {
                return Err(error("unused-resource", &file.id));
            }
        }
        self.effective.to_json()
    }
}

impl GraphDocument {
    pub(super) fn set_orders(&self) -> Option<&BTreeMap<String, Vec<String>>> {
        match &self.0 {
            Format::Wired(w) if w.version == 3 => Some(&w.orders),
            _ => None,
        }
    }
    pub(super) fn processing_nodes(&self) -> &[NodeInstance] {
        match &self.0 {
            Format::Legacy(g) => &g.nodes,
            Format::Wired(w) => &w.nodes,
        }
    }
    pub fn from_json(text: &str) -> Result<Self, CoreError> {
        if text.len() > MAX_BYTES {
            return Err(error("graph-limit", "document"));
        }
        // Keep the existing Graph v1 reader (including its config semantics).
        #[derive(Deserialize)]
        struct Header {
            version: u32,
        }
        let syntax = || error("graph-json", "document");
        match serde_json::from_str::<Header>(text)
            .map_err(|_| syntax())?
            .version
        {
            1 => {
                return Graph::from_json(text)
                    .map(|g| Self(Format::Legacy(g)))
                    .map_err(|_| syntax());
            }
            2 | 3 => (),
            _ => return Err(error("graph-version", "version")),
        }
        unique_json(text.as_bytes()).map_err(|_| syntax())?;
        let mut w: Wiring = serde_json::from_str(text).map_err(|_| syntax())?;
        if (w.version == 3) != w.resource_sets.is_some() {
            return Err(syntax());
        }
        if w.nodes.len() + w.resources.len() + w.sets().len() > MAX_NODES
            || w.edges.len() + w.resource_edges.len() > MAX_EDGES
            || w.resource_inputs.len() > w.nodes.len()
        {
            return Err(error("graph-limit", "document"));
        }
        // serde can also decode a struct from a positional array. Only object
        // syntax is part of the v2/v3 contract, including nested endpoints.
        if serde_json::to_value(&w).map_err(|_| syntax())?
            != serde_json::from_str::<Value>(text).map_err(|_| syntax())?
        {
            return Err(syntax());
        }
        if w.version == 3 {
            let order = w.check_topology()?;
            let sets = w.resolve_sets(&order)?;
            (w.orders, w.roles) = (sets.orders, sets.roles);
            w.expand_exact_searches(text)?;
        }
        Ok(Self(Format::Wired(w)))
    }

    pub fn to_json(&self) -> Result<String, CoreError> {
        match &self.0 {
            Format::Legacy(g) => g.to_json(),
            Format::Wired(w) => match &w.original {
                Some(original) => Ok(original.clone()),
                None => serde_json::to_string(w).map_err(|_| error("graph-json", "document")),
            },
        }
    }

    /// Packages are catalog metadata keyed by instance ID, not executable
    /// implementations supplied by the graph. No guest or file operations.
    pub fn review(
        &self,
        packages: &BTreeMap<String, &Package>,
        provider: &DictionaryBindings,
    ) -> Result<GraphReview<'_>, CoreError> {
        let (effective, inputs) = match &self.0 {
            Format::Legacy(g) => (g.clone(), Vec::new()),
            Format::Wired(w) => w.resolve(packages, provider)?,
        };
        Ok(GraphReview {
            source: self,
            effective,
            inputs,
        })
    }
}

impl Wiring {
    fn check_topology(&self) -> Result<Vec<usize>, CoreError> {
        let mut ids = BTreeMap::new();
        for (index, id) in self
            .nodes
            .iter()
            .map(|n| &n.id)
            .chain(self.resources.iter().map(|r| &r.id))
            .chain(self.sets().iter().map(|s| &s.id))
            .enumerate()
        {
            if id.trim().is_empty() || ids.insert(id, index).is_some() {
                return Err(error("duplicate-id", id));
            }
        }
        let mut incoming = vec![0usize; ids.len()];
        let mut next = vec![Vec::new(); ids.len()];
        for (index, edge) in self.edges.iter().chain(&self.resource_edges).enumerate() {
            let lookup = |e: &Endpoint| {
                ids.get(&e.node)
                    .copied()
                    .ok_or_else(|| error("unknown-node", index))
            };
            let (from, to) = (lookup(&edge.from)?, lookup(&edge.to)?);
            next[from].push(to);
            incoming[to] += 1;
        }
        let mut ready: VecDeque<_> = (0..ids.len()).filter(|&i| incoming[i] == 0).collect();
        let mut order = Vec::new();
        while let Some(i) = ready.pop_front() {
            order.push(i);
            for &to in &next[i] {
                incoming[to] -= 1;
                if incoming[to] == 0 {
                    ready.push_back(to);
                }
            }
        }
        if let Some((id, _)) = ids.iter().find(|(_, i)| incoming[**i] != 0) {
            return Err(error("cycle", id));
        }
        Ok(order)
    }

    fn connections(&self) -> Result<Bindings<'_>, CoreError> {
        let nodes: BTreeSet<_> = self.nodes.iter().map(|n| n.id.as_str()).collect();
        let files: BTreeMap<_, _> = self.resources.iter().map(|f| (f.id.as_str(), f)).collect();
        let mut slots = BTreeSet::new();
        for slot in &self.resource_inputs {
            if !nodes.contains(slot.node.as_str()) || slot.port != SLOT {
                return Err(error("unknown-slot", &slot.node));
            }
            if !slots.insert(slot.node.as_str()) {
                return Err(error("duplicate-slot", &slot.node));
            }
        }
        for (i, e) in self.edges.iter().enumerate() {
            if self.orders.contains_key(&e.from.node)
                || self.orders.contains_key(&e.to.node)
                || files.contains_key(e.from.node.as_str())
                || files.contains_key(e.to.node.as_str())
                || (e.to.port == SLOT && slots.contains(e.to.node.as_str()))
            {
                return Err(error("resource-port-kind", i));
            }
        }
        let mut connected = self.search_bindings(&files, &slots)?;
        for (i, e) in self.resource_edges.iter().enumerate() {
            if self.orders.contains_key(&e.to.node) {
                continue; // validated separately, never a consumer grant
            }
            if self.orders.contains_key(&e.from.node) {
                continue; // Search bindings were checked together above.
            }
            let Some(&file) = files.get(e.from.node.as_str()) else {
                return Err(error("resource-port-kind", i));
            };
            if e.from.port != "out" || e.to.port != SLOT || !nodes.contains(e.to.node.as_str()) {
                return Err(error("resource-port-kind", i));
            }
            if !slots.contains(e.to.node.as_str()) {
                return Err(error("unknown-slot", i));
            }
            if connected.counts.contains_key(e.to.node.as_str())
                || connected.lattices.contains_key(e.to.node.as_str())
                || connected.files.insert(e.to.node.as_str(), file).is_some()
            {
                return Err(error("duplicate-resource", i));
            }
        }
        for slot in &self.resource_inputs {
            if !connected.files.contains_key(slot.node.as_str())
                && !connected.counts.contains_key(slot.node.as_str())
                && !connected.lattices.contains_key(slot.node.as_str())
            {
                return Err(error("missing-resource", &slot.node));
            }
        }
        for node in &self.nodes {
            if node.config.is_some() && slots.contains(node.id.as_str()) {
                return Err(error("resource-config-conflict", &node.id));
            }
        }
        for f in &self.resources {
            if f.kind != "dictionary.file" || f.version != 1 {
                return Err(error("resource-kind", &f.id));
            }
            if !dictionary_reference(&f.reference) {
                return Err(error("invalid-reference", &f.id));
            }
        }
        Ok(connected)
    }

    fn resolve(
        &self,
        packages: &BTreeMap<String, &Package>,
        provider: &DictionaryBindings,
    ) -> Result<(Graph, Vec<DictionaryInput>), CoreError> {
        if self.version == 2 {
            self.check_topology()?;
        }
        let connected = self.connections()?;
        let mut system = Registry::new();
        register_system_nodes(&mut system)?;
        let mut definitions = BTreeMap::new();
        let mut effective = Graph {
            version: 1,
            nodes: self.nodes.clone(),
            edges: self.edges.clone(),
        };
        let mut inputs = Vec::new();
        let mut remaining = MAX_BYTES;
        for node in &mut effective.nodes {
            let id = node.id.as_str();
            let package = packages.get(id).copied();
            if let Some(count) = connected.counts.get(id) {
                // A result combiner consumes packets only. Never give it a file or service binding.
                if package.is_none_or(|p| !p.manifest().capabilities.is_empty()) {
                    return Err(error("unsupported-binding", id));
                }
                node.config = Some(json!({"count":count}));
            }
            if let Some(members) = connected.lattices.get(id) {
                let unsupported = || error("unsupported-binding", id);
                let package = package.ok_or_else(unsupported)?;
                let m = package.manifest();
                if m.node.kind != LATTICE
                    || m.node.version != 1
                    || !is_bundled_package(&m.package_id, package.digest())
                    || m.capabilities.len() != 1
                    || m.capabilities[0].id != "dictionary.read"
                    || m.capabilities[0].binding != LATTICE_BINDING
                {
                    return Err(unsupported());
                }
                let policy = provider
                    .list_policy(LATTICE_BINDING)
                    .ok_or_else(unsupported)?;
                for (file, _) in members {
                    remaining = remaining
                        .checked_sub(file.reference.len())
                        .ok_or_else(|| error("graph-limit", id))?;
                    inputs.push(DictionaryInput {
                        declaration: file.id.clone(),
                        consumer: Endpoint::new(id, SLOT),
                        binding: LATTICE_BINDING.into(),
                        reference: file.reference.clone(),
                        package_digest: package.digest().to_owned(),
                        policy_sha256: policy.to_owned(),
                    });
                }
                node.config = Some(search::lattice_config(members));
            }
            if let Some(&file) = connected.files.get(id) {
                if node.kind != EXACT || node.version != 1 {
                    return Err(error("unsupported-consumer", id));
                }
                let unsupported = || error("unsupported-binding", id);
                let package = package.ok_or_else(unsupported)?;
                let m = package.manifest();
                if m.node.kind != EXACT
                    || m.node.version != 1
                    || !is_bundled_package(&m.package_id, package.digest())
                    || m.capabilities.len() != 1
                    || m.capabilities[0].id != "dictionary.read"
                    || m.capabilities[0].binding != SLOT
                {
                    return Err(unsupported());
                }
                let (policy, ranked) = provider.file_policy().ok_or_else(unsupported)?;
                if file.reference == "dictionary.tsv"
                    && ranked.is_some_and(|name| name != file.reference)
                {
                    return Err(error("resource-substitution", id));
                }
                remaining = remaining
                    .checked_sub(file.reference.len())
                    .ok_or_else(|| error("graph-limit", id))?;
                node.config = Some(json!({"path":file.reference}));
                inputs.push(DictionaryInput {
                    declaration: file.id.clone(),
                    consumer: Endpoint::new(id, SLOT),
                    binding: SLOT.into(),
                    reference: file.reference.clone(),
                    package_digest: package.digest().to_owned(),
                    policy_sha256: policy.to_owned(),
                });
            }
            let definition = if crate::builtins::is_system_node_kind(&node.kind) {
                system.definitions().find(|d| d.kind == node.kind)
            } else {
                package.map(|p| &p.manifest().node)
            };
            let definition = definition
                .filter(|d| d.kind == node.kind && d.version == node.version)
                .ok_or_else(|| error("unknown-kind", id))?;
            definitions.insert(id, definition);
        }
        self.check_ports(&definitions)?;
        Ok((effective, inputs))
    }

    // Mirror the v1 processing-port rules without calling implementations.
    fn check_ports(&self, defs: &BTreeMap<&str, &NodeDefinition>) -> Result<(), CoreError> {
        crate::route::validate_route_structure(&self.nodes, &self.edges)?;
        let routes = crate::route::route_types(&self.nodes, &self.edges, |node| {
            defs.get(node.id.as_str()).copied()
        })?;
        let mut occupied = BTreeSet::new();
        for (i, e) in self.edges.iter().enumerate() {
            let out = defs[e.from.node.as_str()]
                .outputs
                .iter()
                .find(|p| p.id == e.from.port)
                .ok_or_else(|| error("unknown-output", i))?;
            let out = &crate::route::effective_output(&routes, &e.from.node, out);
            let input = &defs[e.to.node.as_str()]
                .inputs
                .iter()
                .find(|p| p.port.id == e.to.port)
                .ok_or_else(|| error("unknown-input", i))?
                .port;
            if out.data_type != input.data_type
                || (input.language.is_some() && input.language != out.language)
                || (input.root != RootConstraint::Any && input.root != out.root)
            {
                return Err(error("incompatible-ports", i));
            }
            if !occupied.insert((e.to.node.as_str(), e.to.port.as_str())) {
                return Err(error("multiple-connections", i));
            }
        }
        for node in &self.nodes {
            for input in &defs[node.id.as_str()].inputs {
                if input.required && !occupied.contains(&(node.id.as_str(), input.port.id.as_str()))
                {
                    return Err(error("missing-input", &node.id));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
