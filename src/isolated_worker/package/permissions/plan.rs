//! Immutable subjects minted from verified packages and a compiled graph.
use super::super::{VerifiedPackage, format::digest};
use crate::{
    execution_control::{CancellationToken, RunKey},
    graph::{Endpoint, ExecutionPlan, Graph},
    isolated_worker::adapter::{
        DictionaryCompanions, ExecutionGate, InferenceUseDescription, NetworkUseDescription,
        ResourceDescription, WasmNode,
    },
    node::{CoreError, Registry},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
fn err(message: &str) -> CoreError {
    CoreError::new("permission-plan", message)
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct ApprovalSubject(pub(super) String);
impl ApprovalSubject {
    pub fn id(&self) -> &str {
        &self.0
    }
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ApprovalKind {
    Execute,
    InputFlow,
    ResourceRead,
    NetworkUse,
    SecretUse,
    /// ローカル推論の利用（#310）。束縛名・モデルのSHA-256・上限値ごとに同意する。
    InferenceUse,
    /// 辞書学習の照会（#415）。学習先の名前ごとに同意する。
    LearningRead,
    /// 辞書学習の保存（#415）。学習先の名前ごとに、照会とは別に同意する。
    LearningWrite,
    /// 個人辞書の照会（#418）。辞書の名前ごとに同意する。
    PersonalRead,
}
/// 個人辞書の照会の対象。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersonalUseDescription {
    pub dictionary: String,
}
/// 学習の照会・保存の対象。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LearningUseDescription {
    pub target: String,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRequest {
    #[serde(rename = "id")]
    pub(super) subject: ApprovalSubject,
    pub kind: ApprovalKind,
    pub package_id: String,
    pub nodes: Vec<String>,
    pub source: Option<Endpoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource: Option<ResourceDescription>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkUseDescription>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inference: Option<InferenceUseDescription>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub learning: Option<LearningUseDescription>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub personal: Option<PersonalUseDescription>,
}
impl ApprovalRequest {
    pub fn subject(&self) -> &ApprovalSubject {
        &self.subject
    }
}
pub(super) struct NamedNode {
    pub id: String,
    pub node: WasmNode,
    pub config: Value,
}
/// Nodes of one plan that share the same pinned preparation modules.
pub(super) type NodeCompanions<'a> = (&'a [String], &'a DictionaryCompanions);
/// No serde Deserialize or string-to-subject constructor. Only actual
/// verified packages plus a validated graph can create execution requests.
pub struct PermissionPlan {
    pub(super) requests: Vec<ApprovalRequest>,
    pub(super) nodes: Vec<NamedNode>,
    pub(super) gate: ExecutionGate,
    pub(super) plan: Option<ExecutionPlan>,
    snapshot_identity: std::sync::Arc<()>,
    wired: BTreeSet<String>,
}
fn subject(value: Value) -> Result<ApprovalSubject, CoreError> {
    Ok(ApprovalSubject(digest(
        &serde_json::to_vec(&value).map_err(|_| err("subject encoding failed"))?,
    )?))
}
fn system(kind: &str) -> bool {
    crate::builtins::is_system_node_kind(kind)
}
type EdgeKey = (String, String, String, String);
fn reach(start: BTreeSet<String>, adjacency: &BTreeMap<String, Vec<String>>) -> BTreeSet<String> {
    let mut reached = start;
    let mut frontier: Vec<_> = reached.iter().cloned().collect();
    while let Some(current) = frontier.pop() {
        if let Some(neighbors) = adjacency.get(&current) {
            for next in neighbors {
                if reached.insert(next.clone()) {
                    frontier.push(next.clone());
                }
            }
        }
    }
    reached
}
fn not_cancelled(cancel: &CancellationToken) -> Result<(), CoreError> {
    if cancel.is_cancelled() {
        Err(err("permission preparation cancelled"))
    } else {
        Ok(())
    }
}
impl PermissionPlan {
    pub fn capture(
        graph: &Graph,
        external: &BTreeMap<String, VerifiedPackage>,
    ) -> Result<Self, CoreError> {
        Self::capture_with_cancel(graph, external, CancellationToken::default())
    }
    pub fn capture_with_cancel(
        graph: &Graph,
        external: &BTreeMap<String, VerifiedPackage>,
        cancel: CancellationToken,
    ) -> Result<Self, CoreError> {
        not_cancelled(&cancel)?;
        // 学習ノードの置き方（通常の変換と確定の実行を分ける、#415）。
        crate::learning::learning_wiring(graph)?;
        // Never accept a caller-composed Registry: a native/deferred Rust
        // implementation could advertise the same definition as a Wasm proof.
        let mut registry = Registry::new();
        crate::builtins::register_system_nodes(&mut registry)?;
        let mut implementations: BTreeMap<String, WasmNode> = BTreeMap::new();
        for package in external.values() {
            not_cancelled(&cancel)?;
            let kind = package.package().manifest().node.kind.clone();
            if let Some(node) = implementations.get_mut(&kind) {
                node.merge_validated_configs(&package.node())?;
            } else {
                implementations.insert(kind, package.node().fresh_preparation());
            }
        }
        for node in implementations.values() {
            registry.register_deferred(node.clone())?;
        }
        let definitions: BTreeMap<_, _> = registry
            .execution_definitions()
            .map(|d| (d.definition.kind.clone(), d.definition))
            .collect();
        let mut nodes = Vec::new();
        let mut requests: Vec<ApprovalRequest> = Vec::new();
        let mut evidence = BTreeMap::new();
        let mut authority: Option<ExecutionGate> = None;
        for instance in &graph.nodes {
            not_cancelled(&cancel)?;
            let definition = definitions
                .get(&instance.kind)
                .ok_or_else(|| err("unknown Node definition"))?;
            let implementation = if let Some(package) = external.get(&instance.id) {
                let manifest = package.package().manifest();
                if manifest.node.kind != instance.kind
                    || manifest.node.version != instance.version
                    || serde_json::to_value(&manifest.node).ok()
                        != serde_json::to_value(definition).ok()
                {
                    return Err(err("verified package differs from graph/registry"));
                }
                let node = implementations
                    .get(&manifest.node.kind)
                    .expect("verified implementation")
                    .clone();
                let gate = node.permission_gate();
                if authority
                    .as_ref()
                    .is_some_and(|known| !known.same_authority(&gate))
                {
                    return Err(err("Nodes must share the Host authority gate"));
                }
                authority = Some(gate);
                // Exact code. Network and secret approvals always use it.
                let identity = node.permission_identity()?;
                // #367: a Node that this application build ships in its own
                // standard bundle keeps execute, input-flow, resource-read
                // and inference approvals across an update that only changes
                // its code. Any other package stays bound to its exact code.
                let approval = if super::super::is_bundled_package(
                    &manifest.package_id,
                    package.package().digest(),
                ) {
                    let mut capabilities = manifest.capabilities.clone();
                    capabilities.sort();
                    node.bundled_carry_over_identity(
                        &manifest.package_id,
                        &serde_json::to_value(&capabilities)
                            .map_err(|_| err("capability encoding failed"))?,
                    )?
                } else {
                    identity.clone()
                };
                let id = subject(json!({"format":1,"scope":"execute","implementation":approval}))?;
                if let Some(existing) = requests.iter_mut().find(|request| request.subject == id) {
                    existing.nodes.push(instance.id.clone());
                    existing.nodes.sort();
                } else {
                    requests.push(ApprovalRequest {
                        subject: id.clone(),
                        kind: ApprovalKind::Execute,
                        package_id: manifest.package_id.clone(),
                        nodes: vec![instance.id.clone()],
                        source: None,
                        resource: None,
                        network: None,
                        inference: None,
                        learning: None,
                        personal: None,
                    });
                }
                let config = instance
                    .config
                    .as_ref()
                    .unwrap_or(&definition.default_config)
                    .clone();
                for resource in node.resource_descriptions(&config)? {
                    let subject = subject(
                        json!({"format":1,"scope":"resourceRead","implementation":approval,"config":config,"resource":resource}),
                    )?;
                    if let Some(existing) = requests.iter_mut().find(|r| r.subject == subject) {
                        existing.nodes.push(instance.id.clone());
                        existing.nodes.sort();
                    } else {
                        requests.push(ApprovalRequest {
                            subject,
                            kind: ApprovalKind::ResourceRead,
                            package_id: manifest.package_id.clone(),
                            nodes: vec![instance.id.clone()],
                            source: None,
                            resource: Some(resource),
                            network: None,
                            inference: None,
                            learning: None,
                            personal: None,
                        });
                    }
                }
                for network in node.network_descriptions() {
                    for scope in ["networkUse", "secretUse"] {
                        if scope == "secretUse" && network.endpoint.secret.is_none() {
                            continue;
                        }
                        let subject = subject(
                            json!({"format":1,"scope":scope,"implementation":identity,"config":config,"network":network}),
                        )?;
                        if let Some(existing) = requests.iter_mut().find(|r| r.subject == subject) {
                            existing.nodes.push(instance.id.clone());
                            existing.nodes.sort();
                        } else {
                            requests.push(ApprovalRequest {
                                subject,
                                kind: if scope == "networkUse" {
                                    ApprovalKind::NetworkUse
                                } else {
                                    ApprovalKind::SecretUse
                                },
                                package_id: manifest.package_id.clone(),
                                nodes: vec![instance.id.clone()],
                                source: None,
                                resource: None,
                                network: Some(network.clone()),
                                inference: None,
                                learning: None,
                                personal: None,
                            });
                        }
                    }
                }
                for inference in node.inference_descriptions() {
                    let subject = subject(
                        json!({"format":1,"scope":"inferenceUse","implementation":approval,"config":config,"inference":inference}),
                    )?;
                    if let Some(existing) = requests.iter_mut().find(|r| r.subject == subject) {
                        existing.nodes.push(instance.id.clone());
                        existing.nodes.sort();
                    } else {
                        requests.push(ApprovalRequest {
                            subject,
                            kind: ApprovalKind::InferenceUse,
                            package_id: manifest.package_id.clone(),
                            nodes: vec![instance.id.clone()],
                            source: None,
                            resource: None,
                            network: None,
                            inference: Some(inference.clone()),
                            learning: None,
                            personal: None,
                        });
                    }
                }
                nodes.push(NamedNode {
                    id: instance.id.clone(),
                    node,
                    config,
                });
                id.0
            } else if system(&instance.kind) {
                format!("host-system:{}@{}", instance.kind, instance.version)
            } else {
                return Err(err(
                    "processing Nodes require an isolated verified implementation",
                ));
            };
            evidence.insert(instance.id.clone(),json!({"id":instance.id,"kind":instance.kind,"version":instance.version,"definition":definition,"config":instance.config.as_ref().unwrap_or(&definition.default_config),"implementation":implementation}));
        }
        if external
            .keys()
            .any(|id| !graph.nodes.iter().any(|n| &n.id == id))
        {
            return Err(err("unused external package proof"));
        }
        let gate = authority.unwrap_or_default();
        // Core independently validates exact configs, port types, missing inputs and cycles.
        let plan = ExecutionPlan::compile(graph, &registry)?;
        let mut edges: Vec<EdgeKey> = graph
            .edges
            .iter()
            .map(|e| {
                (
                    e.from.node.clone(),
                    e.from.port.clone(),
                    e.to.node.clone(),
                    e.to.port.clone(),
                )
            })
            .collect();
        edges.sort();
        let mut outgoing: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut incoming: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (from, _, to, _) in &edges {
            outgoing.entry(from.clone()).or_default().push(to.clone());
            incoming.entry(to.clone()).or_default().push(from.clone());
        }
        let mut upstream = BTreeMap::new();
        for node in &nodes {
            not_cancelled(&cancel)?;
            upstream.insert(node.id.clone(), reach([node.id.clone()].into(), &incoming));
        }
        // Application routes (#411) only pass their input through; flows are
        // requested from the system source that originates the data.
        for source in graph
            .nodes
            .iter()
            .filter(|n| system(&n.kind) && !crate::route::is_route_kind(&n.kind))
        {
            not_cancelled(&cancel)?;
            let definition = &definitions[&source.kind];
            for port in &definition.outputs {
                // A source port is distinct even if its sibling output reaches the same Node.
                let permitted: Vec<_> = edges
                    .iter()
                    .filter(|e| e.0 != source.id || e.1 == port.id)
                    .cloned()
                    .collect();
                let seeds = permitted
                    .iter()
                    .filter(|e| e.0 == source.id)
                    .map(|e| e.2.clone())
                    .collect();
                let mut forward = reach(seeds, &outgoing);
                forward.insert(source.id.clone());
                for destination in &nodes {
                    if !forward.contains(&destination.id) {
                        continue;
                    }
                    not_cancelled(&cancel)?;
                    let backward = &upstream[&destination.id];
                    let included: BTreeSet<_> = forward.intersection(backward).cloned().collect();
                    let path: Vec<_> = permitted
                        .iter()
                        .filter(|e| included.contains(&e.0) && included.contains(&e.2))
                        .collect();
                    let proof: Vec<_> = included.iter().map(|id| &evidence[id]).collect();
                    let endpoint = Endpoint::new(source.id.clone(), port.id.clone());
                    let id = subject(
                        json!({"format":1,"scope":"inputFlow","source":endpoint,"destination":destination.id,"nodes":proof,"edges":path}),
                    )?;
                    requests.push(ApprovalRequest {
                        subject: id,
                        kind: ApprovalKind::InputFlow,
                        package_id: external[&destination.id]
                            .package()
                            .manifest()
                            .package_id
                            .clone(),
                        nodes: vec![destination.id.clone()],
                        source: Some(endpoint),
                        resource: None,
                        network: None,
                        inference: None,
                        learning: None,
                        personal: None,
                    });
                }
            }
        }
        // 辞書学習（#415）：学習先の名前ごとに、照会と保存を別々に求める。保存・照会の値が
        // 処理ノードへ渡る流れは、上の inputFlow で別に求める。
        for node in &graph.nodes {
            let (scope, kind) = match node.kind.as_str() {
                crate::learning::LEARN_LOOKUP_KIND | crate::bias::SEARCH_BIAS_KIND => {
                    ("learningRead", ApprovalKind::LearningRead)
                }
                crate::learning::LEARN_STORE_KIND => ("learningWrite", ApprovalKind::LearningWrite),
                _ => continue,
            };
            let config = node
                .config
                .clone()
                .unwrap_or_else(|| definitions[&node.kind].default_config.clone());
            // 探索用の補正（#425）は、学習先を指定したときだけ「学習を読む」を求める。
            let target = if node.kind == crate::bias::SEARCH_BIAS_KIND {
                match crate::bias::bias_sources(&config)?.target {
                    Some(target) => target,
                    None => continue,
                }
            } else {
                crate::learning::learning_target(&config)?
            };
            let id = subject(json!({"format":1,"scope":scope,"target":target}))?;
            if let Some(existing) = requests.iter_mut().find(|r| r.subject == id) {
                existing.nodes.push(node.id.clone());
                existing.nodes.sort();
            } else {
                requests.push(ApprovalRequest {
                    subject: id,
                    kind,
                    package_id: "host-system".into(),
                    nodes: vec![node.id.clone()],
                    source: None,
                    resource: None,
                    network: None,
                    inference: None,
                    learning: Some(LearningUseDescription { target }),
                    personal: None,
                });
            }
        }
        // 個人辞書（#418）：辞書の名前ごとに照会を求める。照会の結果が処理ノードへ渡る流れは、
        // 上の inputFlow で別に求める。
        for node in &graph.nodes {
            let config = node
                .config
                .clone()
                .unwrap_or_else(|| definitions[&node.kind].default_config.clone());
            let Some(dictionary) = crate::personal::read_dictionary(&node.kind, Some(&config))
            else {
                continue;
            };
            let dictionary = dictionary?;
            let id = subject(json!({"format":1,"scope":"personalRead","dictionary":dictionary}))?;
            if let Some(existing) = requests.iter_mut().find(|r| r.subject == id) {
                existing.nodes.push(node.id.clone());
                existing.nodes.sort();
            } else {
                requests.push(ApprovalRequest {
                    subject: id,
                    kind: ApprovalKind::PersonalRead,
                    package_id: "host-system".into(),
                    nodes: vec![node.id.clone()],
                    source: None,
                    resource: None,
                    network: None,
                    inference: None,
                    learning: None,
                    personal: Some(PersonalUseDescription { dictionary }),
                });
            }
        }
        Ok(Self {
            requests,
            nodes,
            gate,
            plan: Some(plan),
            snapshot_identity: std::sync::Arc::new(()),
            wired: BTreeSet::new(),
        })
    }
    /// Split existing proofs before the permission book sees them. A v1 grant
    /// or another input of the same implementation cannot authorize this edge.
    pub(in crate::isolated_worker::package) fn bind_resources(
        &mut self,
        inputs: &[super::super::resource_graph::DictionaryInput],
    ) -> Result<(), CoreError> {
        let mut bindings: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for input in inputs {
            bindings
                .entry(input.consumer.node.as_str())
                .or_default()
                .push(input);
        }
        let mut requests = Vec::new();
        let mut reads = BTreeSet::new();
        for mut request in std::mem::take(&mut self.requests) {
            let mut plain = Vec::new();
            for id in std::mem::take(&mut request.nodes) {
                let Some(node_inputs) = bindings.get(id.as_str()) else {
                    plain.push(id);
                    continue;
                };
                // A file read belongs to exactly one declaration. Any other
                // request of the node covers the whole ordered list (#424).
                let scope: Vec<_> = match &request.resource {
                    Some(resource) => {
                        let input = node_inputs
                            .iter()
                            .find(|i| {
                                i.reference == resource.reference
                                    && i.binding == resource.binding
                                    && i.policy_sha256 == resource.policy_sha256
                            })
                            .ok_or_else(|| err("dictionary policy changed during review"))?;
                        reads.insert((id.clone(), resource.reference.clone()));
                        vec![*input]
                    }
                    None => node_inputs.clone(),
                };
                let input = scope[0];
                let declaration = match scope.as_slice() {
                    [one] => json!(one.declaration),
                    many => json!(many.iter().map(|i| &i.declaration).collect::<Vec<_>>()),
                };
                let mut scoped = request.clone();
                scoped.subject = subject(json!({
                    "format":2, "scope":"dictionaryInput", "original":request.subject,
                    "declaration":declaration, "consumer":input.consumer,
                    "implementation":input.package_digest, "policy":input.policy_sha256
                }))?;
                scoped.nodes.push(id);
                requests.push(scoped);
            }
            if !plain.is_empty() {
                request.nodes = plain;
                requests.push(request);
            }
        }
        if reads.len() != inputs.len() {
            return Err(err("missing wired dictionary permission"));
        }
        self.requests = requests;
        self.wired = reads.into_iter().map(|(node, _)| node).collect();
        Ok(())
    }
    pub(super) fn initialize_resources(
        &self,
        cancel: CancellationToken,
        check: &mut dyn FnMut() -> Result<(), CoreError>,
        prepared: Option<(&[NodeCompanions<'_>], &RunKey)>,
    ) -> Result<(), CoreError> {
        let providers: Vec<_> = self
            .nodes
            .iter()
            .filter_map(|n| n.node.dictionary_bindings())
            .collect();
        let Some(provider) = providers.first() else {
            return if self.wired.is_empty() {
                Ok(())
            } else {
                Err(err("missing dictionary provider"))
            };
        };
        if providers
            .iter()
            .any(|p| !std::sync::Arc::ptr_eq(provider, p))
        {
            return Err(err("resource proofs use different Host binding providers"));
        }
        let mut batch = provider.batch();
        // Capture the whole IO batch before isolated validation, so its selected
        // cooperative read budget does not include Worker startup/JIT time.
        for node in &self.nodes {
            node.node
                .capture_resources(&node.config, &mut batch, &cancel, check)?;
        }
        for node in &self.nodes {
            node.node.initialize_resources(
                &node.config,
                &mut batch,
                cancel.clone(),
                check,
                prepared.and_then(|(companions, key)| {
                    companions
                        .iter()
                        .find(|(ids, _)| ids.contains(&node.id))
                        .map(|(_, modules)| (*modules, key, node.id.as_str()))
                }),
            )?;
            // Wired execution must never fall back to per-key JSON resources.
            if self.wired.contains(&node.id) && !node.node.has_prepared_index(&node.config) {
                return Err(err("wired dictionary requires a bounded prepared index"));
            }
        }
        Ok(())
    }
    pub fn requests(&self) -> &[ApprovalRequest] {
        &self.requests
    }
    pub(in crate::isolated_worker::package) fn snapshot_identity(&self) -> std::sync::Arc<()> {
        self.snapshot_identity.clone()
    }
}
#[cfg(test)]
mod tests {
    use super::super::super::resource_graph::DictionaryInput;
    use super::*;

    fn input(declaration: &str, reference: &str) -> DictionaryInput {
        DictionaryInput {
            declaration: declaration.into(),
            consumer: Endpoint::new("convert", "dictionary"),
            binding: "lattice".into(),
            reference: reference.into(),
            package_digest: "digest".into(),
            policy_sha256: "policy".into(),
        }
    }
    fn request(kind: ApprovalKind, reference: Option<&str>) -> ApprovalRequest {
        ApprovalRequest {
            subject: subject(json!({"original":reference})).unwrap(),
            kind,
            package_id: "lattice".into(),
            nodes: vec!["convert".into()],
            source: None,
            resource: reference.map(|reference| ResourceDescription {
                binding: "lattice".into(),
                reference: reference.into(),
                policy_sha256: "policy".into(),
            }),
            network: None,
            inference: None,
            learning: None,
            personal: None,
        }
    }
    fn bind(
        requests: Vec<ApprovalRequest>,
        inputs: &[DictionaryInput],
    ) -> Result<PermissionPlan, CoreError> {
        let mut plan = PermissionPlan {
            requests,
            nodes: Vec::new(),
            gate: ExecutionGate::default(),
            plan: None,
            snapshot_identity: std::sync::Arc::new(()),
            wired: BTreeSet::new(),
        };
        plan.bind_resources(inputs)?;
        Ok(plan)
    }

    /// #424: every file of one lattice search keeps its own approval.
    #[test]
    fn each_file_of_one_node_is_bound_to_its_own_declaration() {
        let reads = |files: &[&str]| -> Vec<_> {
            files
                .iter()
                .map(|f| request(ApprovalKind::ResourceRead, Some(f)))
                .collect()
        };
        let inputs = [input("words", "a.txt"), input("pos", "id.def")];
        let subjects = |plan: PermissionPlan| -> Vec<_> {
            plan.requests.into_iter().map(|r| r.subject).collect()
        };
        let bound = bind(reads(&["a.txt", "id.def"]), &inputs).unwrap();
        assert_eq!(bound.wired, BTreeSet::from(["convert".to_owned()]));
        let first = subjects(bound);
        assert_eq!(first.iter().collect::<BTreeSet<_>>().len(), 2);
        // Reordering keeps file approvals: they name one declaration each.
        let swapped = [input("pos", "id.def"), input("words", "a.txt")];
        assert_eq!(
            subjects(bind(reads(&["a.txt", "id.def"]), &swapped).unwrap()),
            first
        );
        // A renamed declaration is a different approval for that file only.
        let renamed = [input("other", "a.txt"), input("pos", "id.def")];
        let next = subjects(bind(reads(&["a.txt", "id.def"]), &renamed).unwrap());
        assert_ne!(next[0], first[0]);
        assert_eq!(next[1], first[1]);
        // Missing, unknown or differently governed files never pass.
        assert!(bind(reads(&["a.txt"]), &inputs).is_err());
        assert!(bind(reads(&["a.txt", "other.txt"]), &inputs).is_err());
        let mut policy = reads(&["a.txt", "id.def"]);
        policy[1].resource.as_mut().unwrap().policy_sha256 = "changed".into();
        assert!(bind(policy, &inputs).is_err());
    }
}
