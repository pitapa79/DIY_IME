//! Static code/topology evidence only. Never an execution grant, prepared
//! dictionary, resource-API compatibility claim, or permission to retain a Worker.
use super::{Bundle, cancelled};
use crate::{
    execution_control::CancellationToken,
    graph::Graph,
    isolated_worker::adapter::{DictionaryCompanions, DictionaryProfile},
    isolated_worker::package::{
        Package, PackageLimits, VerifiedPackage, permissions::PermissionPlan,
    },
    node::CoreError,
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

const KINDS: [&str; 5] = [
    "input.text",
    "text.romaji-to-hiragana",
    "text.dictionary-exact",
    "text.select-candidates",
    "text.stringify",
];

pub struct OfficialStage {
    id: String,
    config: Value,
    package: VerifiedPackage,
}
impl OfficialStage {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn config(&self) -> &Value {
        &self.config
    }
    pub fn package(&self) -> &VerifiedPackage {
        &self.package
    }
}

/// Tied to one actual compiled PermissionPlan, not equivalent JSON or a name.
/// No Deserialize, constructor from hashes, or way to approve a grant here.
///
/// ```compile_fail
/// let _: diy_ime2_core::isolated_worker::package::StaticOfficialPipeline =
///     serde_json::from_str("{}").unwrap();
/// ```
pub struct StaticOfficialPipeline {
    input_id: String,
    stages: [OfficialStage; 4],
    plan_identity: Arc<()>,
    dictionary_companions: Option<DictionaryCompanions>,
}
impl StaticOfficialPipeline {
    pub fn input_id(&self) -> &str {
        &self.input_id
    }
    pub fn stages(&self) -> &[OfficialStage; 4] {
        &self.stages
    }
    pub fn matches_plan(&self, plan: &PermissionPlan) -> bool {
        Arc::ptr_eq(&self.plan_identity, &plan.snapshot_identity())
    }
    pub(crate) fn uses_ranked_dictionary(&self) -> bool {
        self.dictionary_companions
            .as_ref()
            .is_some_and(|modules| matches!(modules.profile, DictionaryProfile::Ranked))
    }
    pub(in crate::isolated_worker) fn dictionary_companions(
        &self,
    ) -> Option<(&str, &DictionaryCompanions)> {
        self.dictionary_companions
            .as_ref()
            .map(|modules| (self.stages[1].id(), modules))
    }
}

impl DictionaryProfile {
    // Producer and consumer, in that order. The Worker may also use these
    // pins for compiler selection, never as an execution or resource grant.
    pub(in crate::isolated_worker) fn module_pins(self) -> (&'static str, &'static str) {
        match self {
            Self::ExactTsv => (
                "7bd798c708ddf7e04f6d63d38b4aa42c362e5dfd398d031639ba203b924d1549",
                "c773b217f039c7ce54cf3aa202274894d29c609caec288e5e9b5ec9f2c115c82",
            ),
            Self::Ranked => (
                "08151396d9683c34538707182cc81e2da27d19ec354d0f132eb6490bf5d50af0",
                "d83ffadd82f22fb8ff9e913e84d71c69e04689b20e15b4b0cf4e6195edbc7f34",
            ),
            // DIY_IME_node release 0.2.0: the modules in
            // releases/companions.json that build and search the index.
            Self::Lattice => (
                "bd74ead9f4118a06fddaa6e2938e0eacdb81945b313f7da9497307afc08d2cdb",
                "b09aaa1db29251d18eb8a1012170b5b13fab786188648c1bbb5579a7b0d14615",
            ),
        }
    }
}

fn dictionary_companions(
    directory: &Path,
    profile: DictionaryProfile,
    required: bool,
) -> Result<Option<DictionaryCompanions>, CoreError> {
    use super::{digest, error, read_bounded};
    let directory = directory
        .canonicalize()
        .map_err(|_| error("distribution directory unavailable"))?;
    let (producer, consumer) = match profile {
        DictionaryProfile::Ranked => (
            "ranked-dictionary-producer.wasm",
            "ranked-dictionary-consumer.wasm",
        ),
        DictionaryProfile::ExactTsv => ("dictionary-producer.wasm", "dictionary-consumer.wasm"),
        DictionaryProfile::Lattice => (
            "lattice-dictionary-producer.wasm",
            "lattice-dictionary-consumer.wasm",
        ),
    };
    let (producer_pin, consumer_pin) = profile.module_pins();
    let producer = directory.join(producer);
    let consumer = directory.join(consumer);
    let absent = |path: &Path| {
        std::fs::symlink_metadata(path)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    };
    if matches!(profile, DictionaryProfile::ExactTsv) && absent(&producer) && absent(&consumer) {
        return Ok(None);
    }
    let producer = read_bounded(&producer, 1024 * 1024)?;
    let consumer = read_bounded(&consumer, 1024 * 1024)?;
    if digest(&producer)? != producer_pin || digest(&consumer)? != consumer_pin {
        return Err(error("dictionary companion differs from compiled pin"));
    }
    Ok(Some(DictionaryCompanions {
        producer,
        consumer,
        profile,
        required,
        large_legacy_only: false,
    }))
}

/// Select the pinned preparation code of every official dictionary Node in one
/// plan: exact lookup and, with its own modules, the lattice search (#424).
/// This evidence selects preparation code; it does not authorize a read.
pub(in crate::isolated_worker::package) fn s1_dictionary_companions(
    external: &BTreeMap<String, VerifiedPackage>,
    directory: &Path,
    limits: &PackageLimits,
    cancel: &CancellationToken,
) -> Result<Vec<(Vec<String>, DictionaryCompanions)>, CoreError> {
    let mut selected = Vec::new();
    selected.extend(exact_companions(external, directory, limits, cancel)?);
    selected.extend(lattice_companions(external, directory, cancel)?);
    Ok(selected)
}

/// The lattice search always runs from a prepared index. Its package only
/// describes the Node; the modules that build and search the index are separate.
fn lattice_companions(
    external: &BTreeMap<String, VerifiedPackage>,
    directory: &Path,
    cancel: &CancellationToken,
) -> Result<Option<(Vec<String>, DictionaryCompanions)>, CoreError> {
    let profile = DictionaryProfile::Lattice;
    let ids: Vec<_> = external
        .iter()
        .filter(|(_, verified)| {
            let package = verified.package();
            let manifest = package.manifest();
            manifest.node.kind == profile.kind()
                && super::identity::is_bundled_package(&manifest.package_id, package.digest())
        })
        .map(|(id, _)| id.clone())
        .collect();
    if ids.is_empty() {
        return Ok(None);
    }
    cancelled(cancel)?;
    // An unwired node names no file, so nothing is prepared and its own
    // package refuses to run.
    dictionary_companions(directory, profile, false)?
        .map(|modules| Some((ids, modules)))
        .ok_or_else(|| super::error("lattice companions are missing"))
}

fn exact_companions(
    external: &BTreeMap<String, VerifiedPackage>,
    directory: &Path,
    limits: &PackageLimits,
    cancel: &CancellationToken,
) -> Result<Option<(Vec<String>, DictionaryCompanions)>, CoreError> {
    let kind = KINDS[2];
    let candidates: Vec<_> = external
        .iter()
        .filter(|(_, verified)| verified.package().manifest().node.kind == kind)
        .collect();
    if candidates.is_empty() {
        return Ok(None);
    }
    let bundle = Bundle::capture_selected(directory, limits, cancel, Some(&[kind]))?;
    let Some(expected) = bundle
        .packages
        .iter()
        .find(|p| p.manifest().node.kind == kind)
    else {
        return Ok(None);
    };
    let legacy = super::identity::legacy()?;
    let ids: Vec<_> = candidates
        .into_iter()
        .filter(|(_, verified)| {
            generation_of(verified.package(), expected, legacy, kind, true).is_some()
        })
        .map(|(id, _)| id.clone())
        .collect();
    if ids.is_empty() {
        return Ok(None);
    }
    cancelled(cancel)?;
    Ok(
        dictionary_companions(directory, DictionaryProfile::ExactTsv, false)?
            .map(|modules| (ids, modules)),
    )
}

/// Normal permission review plus optional static evidence. A missing match
/// leaves the normal compiled plan available, without changing its contracts.
pub struct OfficialGraphReview {
    plan: PermissionPlan,
    pipeline: Option<StaticOfficialPipeline>,
}
impl OfficialGraphReview {
    /// Preparation-thread operation. Uses already isolated, verified packages;
    /// validates the graph with the existing Core and captures the Host-pinned
    /// bundle only for the exact shape. No dictionary bytes or grants are read.
    /// The compiled distribution pin, not the directory name, creates identity.
    pub fn capture(
        graph: &Graph,
        external: &BTreeMap<String, VerifiedPackage>,
        official_directory: &Path,
        limits: &PackageLimits,
        cancel: CancellationToken,
    ) -> Result<Self, CoreError> {
        Self::capture_with_ranked_dictionary(
            graph,
            external,
            official_directory,
            limits,
            cancel,
            None,
        )
    }

    pub(crate) fn capture_with_ranked_dictionary(
        graph: &Graph,
        external: &BTreeMap<String, VerifiedPackage>,
        official_directory: &Path,
        limits: &PackageLimits,
        cancel: CancellationToken,
        ranked_dictionary: Option<&str>,
    ) -> Result<Self, CoreError> {
        let plan = PermissionPlan::capture_with_cancel(graph, external, cancel.clone())?;
        let Some(ids) = shape(graph) else {
            return Ok(Self {
                plan,
                pipeline: None,
            });
        };
        // Only the four pinned stage packages are compared below. All four
        // must come from one pinned generation: the per-Node bundle (#291) or
        // the frozen shared-Wasm bundle that existing data roots may keep.
        let parsed: Vec<_> = ids[1..]
            .iter()
            .filter_map(|id| external.get(id).map(VerifiedPackage::package))
            .collect();
        let bundle = Bundle::capture_with_parsed(
            official_directory,
            limits,
            &cancel,
            Some(&KINDS[1..]),
            &parsed,
        )?;
        let legacy = super::identity::legacy()?;
        let mut stages = Vec::new();
        let mut generation = None;
        for (index, id) in ids[1..].iter().enumerate() {
            cancelled(&cancel)?;
            // PermissionPlan already proved each external map entry corresponds
            // to that instance and the actual Wasm definition/configuration.
            let Some(verified) = external.get(id) else {
                return Ok(Self {
                    plan,
                    pipeline: None,
                });
            };
            let kind = KINDS[index + 1];
            let Some(expected) = bundle
                .packages
                .iter()
                .find(|p| p.manifest().node.kind == kind)
            else {
                return Ok(Self {
                    plan,
                    pipeline: None,
                });
            };
            let actual = verified.package();
            let current = generation_of(actual, expected, legacy, kind, index == 1);
            if current.is_none() || generation.is_some_and(|g| Some(g) != current) {
                return Ok(Self {
                    plan,
                    pipeline: None,
                });
            }
            generation = current;
            let instance = graph.nodes.iter().find(|node| node.id == *id).unwrap();
            stages.push(OfficialStage {
                id: id.clone(),
                config: instance
                    .config
                    .as_ref()
                    .unwrap_or(&actual.manifest().node.default_config)
                    .clone(),
                package: verified.clone(),
            });
        }
        cancelled(&cancel)?;
        let ranked = ranked_dictionary.is_some_and(|reference| {
            stages[1].config().get("path").and_then(Value::as_str) == Some(reference)
        });
        let profile = if ranked {
            DictionaryProfile::Ranked
        } else {
            DictionaryProfile::ExactTsv
        };
        let dictionary_companions = dictionary_companions(official_directory, profile, true)?;
        let pipeline = StaticOfficialPipeline {
            input_id: ids[0].clone(),
            stages: stages
                .try_into()
                .unwrap_or_else(|_| unreachable!("four fixed stages")),
            plan_identity: plan.snapshot_identity(),
            dictionary_companions,
        };
        Ok(Self {
            plan,
            pipeline: Some(pipeline),
        })
    }
    pub fn permission_plan(&self) -> &PermissionPlan {
        &self.plan
    }
    pub fn pipeline(&self) -> Option<&StaticOfficialPipeline> {
        self.pipeline.as_ref()
    }
    pub fn into_parts(self) -> (PermissionPlan, Option<StaticOfficialPipeline>) {
        (self.plan, self.pipeline)
    }
}

/// Which pinned generation an installed stage package is exactly, if any.
fn generation_of(
    actual: &Package,
    expected: &Package,
    legacy: &super::identity::Legacy,
    kind: &str,
    dictionary: bool,
) -> Option<Generation> {
    if same_code(actual, expected, dictionary) {
        Some(Generation::Bundled)
    } else if legacy
        .packages
        .get(&format!("official.{kind}"))
        .is_some_and(|p| p.kind == kind && p.sha256 == actual.digest())
        && actual.manifest().node.kind == kind
        && actual.manifest().module_sha256 == legacy.module_sha256
        && capabilities(actual, dictionary)
    {
        Some(Generation::Legacy)
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Generation {
    Bundled,
    Legacy,
}

fn same_code(actual: &Package, expected: &Package, dictionary: bool) -> bool {
    actual.digest() == expected.digest()
        && actual.bytes() == expected.bytes()
        && capabilities(actual, dictionary)
}

fn capabilities(actual: &Package, dictionary: bool) -> bool {
    if dictionary {
        actual.manifest().capabilities.len() == 1
            && actual.manifest().capabilities[0].id == "dictionary.read"
            && actual.manifest().capabilities[0].binding == "dictionary"
    } else {
        actual.manifest().capabilities.is_empty()
    }
}

fn shape(graph: &Graph) -> Option<[String; 5]> {
    if graph.version != 1 || graph.nodes.len() != 5 || graph.edges.len() != 4 {
        return None;
    }
    let mut ids = Vec::new();
    for kind in KINDS {
        let mut nodes = graph
            .nodes
            .iter()
            .filter(|node| node.kind == kind && node.version == 1);
        let node = nodes.next()?;
        if nodes.next().is_some() {
            return None;
        }
        ids.push(node.id.clone());
    }
    if ids.iter().collect::<BTreeSet<_>>().len() != 5 {
        return None;
    }
    let edges: BTreeSet<_> = graph
        .edges
        .iter()
        .map(|edge| {
            (
                edge.from.node.as_str(),
                edge.from.port.as_str(),
                edge.to.node.as_str(),
                edge.to.port.as_str(),
            )
        })
        .collect();
    if edges.len() != 4
        || !ids
            .windows(2)
            .all(|pair| edges.contains(&(pair[0].as_str(), "out", pair[1].as_str(), "in")))
    {
        return None;
    }
    ids.try_into().ok()
}

#[cfg(test)]
mod tests;
