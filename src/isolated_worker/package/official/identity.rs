//! Compiled-in identity of the standard bundle (#291) and of the frozen
//! shared-Wasm bundle that it replaces. Fixed distribution data only: it
//! grants nothing and never confirms an import or update by itself.
use super::super::format::{digest, is_hash};
use crate::node::CoreError;
use serde::Deserialize;
use std::{collections::BTreeMap, sync::OnceLock};

const PIN: &str = include_str!("../../../../distribution/official/pin.json");
const INDEX: &str = include_str!("../../../../distribution/official/node-release-index.json");
const BUNDLED: &str = include_str!("../../../../distribution/official/bundled.json");
const LEGACY_PIN: &str = include_str!("../../../../distribution/official/legacy/pin.json");
const LEGACY_INDEX: &str =
    include_str!("../../../../distribution/official/legacy/official-index.json");
/// Number of standard bundled Nodes. Choosing them is #292.
pub(in crate::isolated_worker) const BUNDLED_COUNT: usize = 48;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Pin {
    format_version: u32,
    source_repository: String,
    source_commit: String,
    github_run_id: String,
    index_sha256: String,
    receipt_sha256: String,
    bundled_sha256: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Source {
    repository: String,
    commit: String,
    cargo_lock_sha256: String,
    inventory_sha256: String,
    migration_provenance_sha256: String,
    release_ledger_sha256: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Module {
    bytes: usize,
    guest_api_version: u32,
    sha256: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Release {
    file: String,
    package_id: String,
    kind: String,
    node_version: u32,
    version: String,
    classification: String,
    status: String,
    sha256: String,
    bytes: usize,
    module: Module,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Index {
    format_version: u32,
    source: Source,
    package_bytes: usize,
    packages: Vec<Release>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Selection {
    package_id: String,
    kind: String,
    version: String,
    sha256: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Bundled {
    format_version: u32,
    packages: Vec<Selection>,
}

/// One standard bundled package as the pinned release index describes it.
pub(in crate::isolated_worker) struct BundledPackage {
    pub file: String,
    pub package_id: String,
    pub kind: String,
    pub node_version: u32,
    pub version: String,
    pub sha256: String,
    pub bytes: usize,
    pub module_sha256: String,
}
pub(in crate::isolated_worker) struct Official {
    pub source_commit: String,
    pub packages: Vec<BundledPackage>,
}
/// A package of the shared-Wasm bundle (pin `ed6c97c…`) that existing data
/// roots may still hold. Recognized only by its exact framed digest.
pub(in crate::isolated_worker) struct LegacyPackage {
    pub kind: String,
    pub sha256: String,
}
pub(in crate::isolated_worker) struct Legacy {
    pub module_sha256: String,
    /// By package ID.
    pub packages: BTreeMap<String, LegacyPackage>,
}

fn error(message: &str) -> CoreError {
    CoreError::new("official-distribution", message)
}
pub(super) fn simple_kind(kind: &str) -> bool {
    !kind.is_empty()
        && kind.len() <= 256
        && !kind.starts_with('.')
        && !kind.ends_with('.')
        && kind
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
}
fn commit(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn load() -> Result<Official, CoreError> {
    let pin: Pin =
        serde_json::from_str(PIN).map_err(|_| error("invalid compiled distribution pin"))?;
    if pin.format_version != 2
        || pin.source_repository != "pitapa79/DIY_IME_node"
        || !commit(&pin.source_commit)
        || pin.github_run_id.is_empty()
        || !pin.github_run_id.bytes().all(|c| c.is_ascii_digit())
        || !is_hash(&pin.receipt_sha256)
        || digest(INDEX.as_bytes())? != pin.index_sha256
        || digest(BUNDLED.as_bytes())? != pin.bundled_sha256
    {
        return Err(error("unsupported compiled distribution pin"));
    }
    let index: Index =
        serde_json::from_str(INDEX).map_err(|_| error("invalid pinned release index"))?;
    if index.format_version != 2
        || index.source.repository != pin.source_repository
        || index.source.commit != pin.source_commit
        || [
            &index.source.cargo_lock_sha256,
            &index.source.inventory_sha256,
            &index.source.migration_provenance_sha256,
            &index.source.release_ledger_sha256,
        ]
        .iter()
        .any(|h| !is_hash(h))
    {
        return Err(error("unsupported pinned release index"));
    }
    let mut total = 0usize;
    let mut prior = String::new();
    for entry in &index.packages {
        if !simple_kind(&entry.kind)
            || entry.file != format!("{}.diynode", entry.kind)
            || entry.file <= prior
            || entry.package_id != format!("official.{}", entry.kind)
            || !is_hash(&entry.sha256)
            || !is_hash(&entry.module.sha256)
            || entry.module.guest_api_version != 1
            || entry.module.bytes >= entry.bytes
            || entry.version.is_empty()
            || !matches!(
                entry.classification.as_str(),
                "primitive" | "standard-function"
            )
            || !matches!(
                entry.status.as_str(),
                "compatibility" | "experimental" | "practical" | "adopted"
            )
        {
            return Err(error("invalid pinned release inventory"));
        }
        prior = entry.file.clone();
        total = total
            .checked_add(entry.bytes)
            .ok_or_else(|| error("release size overflow"))?;
    }
    if total != index.package_bytes {
        return Err(error("pinned aggregate size differs"));
    }
    let bundled: Bundled =
        serde_json::from_str(BUNDLED).map_err(|_| error("invalid bundled selection"))?;
    if bundled.format_version != 1 || bundled.packages.len() != BUNDLED_COUNT {
        return Err(error("unsupported bundled selection"));
    }
    let mut packages = Vec::new();
    let mut prior = String::new();
    for selection in bundled.packages {
        // Only an exact approved release can be bundled; unknown, duplicate
        // or differing entries are refused. The optional ("adopted") ones stay
        // in their own distribution.
        let Some(entry) = index.packages.iter().find(|e| e.kind == selection.kind) else {
            return Err(error("bundled selection names an unknown release"));
        };
        if selection.kind <= prior
            || selection.package_id != entry.package_id
            || selection.version != entry.version
            || selection.sha256 != entry.sha256
            || entry.status == "adopted"
        {
            return Err(error("bundled selection differs from the release index"));
        }
        prior = selection.kind.clone();
        packages.push(BundledPackage {
            file: entry.file.clone(),
            package_id: entry.package_id.clone(),
            kind: entry.kind.clone(),
            node_version: entry.node_version,
            version: entry.version.clone(),
            sha256: entry.sha256.clone(),
            bytes: entry.bytes,
            module_sha256: entry.module.sha256.clone(),
        });
    }
    Ok(Official {
        source_commit: pin.source_commit,
        packages,
    })
}

fn load_legacy() -> Result<Legacy, CoreError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct LegacyPin {
        module_sha256: String,
        index_sha256: String,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Entry {
        package_id: String,
        kind: String,
        sha256: String,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Index {
        packages: Vec<Entry>,
    }
    let pin: LegacyPin =
        serde_json::from_str(LEGACY_PIN).map_err(|_| error("invalid legacy pin"))?;
    if digest(LEGACY_INDEX.as_bytes())? != pin.index_sha256 || !is_hash(&pin.module_sha256) {
        return Err(error("legacy index differs from its pin"));
    }
    let index: Index =
        serde_json::from_str(LEGACY_INDEX).map_err(|_| error("invalid legacy index"))?;
    let packages: BTreeMap<_, _> = index
        .packages
        .into_iter()
        .map(|e| {
            (
                e.package_id,
                LegacyPackage {
                    kind: e.kind,
                    sha256: e.sha256,
                },
            )
        })
        .collect();
    if packages.len() != BUNDLED_COUNT {
        return Err(error("legacy index differs from its pin"));
    }
    Ok(Legacy {
        module_sha256: pin.module_sha256,
        packages,
    })
}

pub(in crate::isolated_worker) fn official() -> Result<&'static Official, CoreError> {
    static OFFICIAL: OnceLock<Result<Official, CoreError>> = OnceLock::new();
    OFFICIAL.get_or_init(load).as_ref().map_err(Clone::clone)
}
pub(in crate::isolated_worker) fn legacy() -> Result<&'static Legacy, CoreError> {
    static LEGACY: OnceLock<Result<Legacy, CoreError>> = OnceLock::new();
    LEGACY
        .get_or_init(load_legacy)
        .as_ref()
        .map_err(Clone::clone)
}
/// The pinned official modules that the Host may compile ahead of time: each
/// standard bundled module and the frozen shared module. Never a grant.
pub(in crate::isolated_worker) fn is_official_module(sha256: &str) -> bool {
    official().is_ok_and(|o| o.packages.iter().any(|p| p.module_sha256 == sha256))
        || legacy().is_ok_and(|l| l.module_sha256 == sha256)
}
/// Every official module hash, bundled first, then the frozen shared one.
#[cfg(test)]
fn official_modules() -> Result<Vec<String>, CoreError> {
    let mut modules: Vec<String> = official()?
        .packages
        .iter()
        .map(|p| p.module_sha256.clone())
        .collect();
    modules.push(legacy()?.module_sha256.clone());
    Ok(modules)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compiled_identity_is_the_pinned_48_and_the_frozen_shared_bundle() {
        let official = official().unwrap();
        assert_eq!(official.packages.len(), 48);
        assert_eq!(
            official.source_commit,
            "8b14ef4f4b952b9d041397cdb324b4ffb3a125d9"
        );
        let legacy = legacy().unwrap();
        assert_eq!(
            legacy.module_sha256,
            "105c0ceb2854dba27a747eae5faa6e393bb99a88ce5ab3048a468fa9add88134"
        );
        // The same 48 kinds and package IDs move from the shared module.
        for p in &official.packages {
            assert_eq!(legacy.packages[&p.package_id].kind, p.kind);
            assert_ne!(legacy.packages[&p.package_id].sha256, p.sha256);
            assert!(is_official_module(&p.module_sha256));
        }
        assert!(is_official_module(&legacy.module_sha256));
        assert!(!is_official_module(&"0".repeat(64)));
        assert_eq!(official_modules().unwrap().len(), 49);
    }
}
