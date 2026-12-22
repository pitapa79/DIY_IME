//! Fixed distribution data, not a package-supplied trust assertion or grant.
use super::{
    Catalog, CatalogSnapshot, ChangeKind, ImportConfirmation, Package, PackageLimits,
    PackageVerifier,
    catalog::{read_bounded, regular},
    format::digest,
};
use crate::{
    execution_control::CancellationToken, isolated_worker::adapter::ExecutionGate, node::CoreError,
};
use serde::Serialize;
use std::path::Path;

const BATCH_COUNT: usize = 16;
mod fixed_pipeline;
mod identity;
pub(super) use fixed_pipeline::s1_dictionary_companions;
pub use fixed_pipeline::{OfficialGraphReview, OfficialStage, StaticOfficialPipeline};
pub(in crate::isolated_worker) use identity::{is_bundled_package, is_official_module};
fn error(message: &str) -> CoreError {
    CoreError::new("official-distribution", message)
}
fn cancelled(cancel: &CancellationToken) -> Result<(), CoreError> {
    if cancel.is_cancelled() {
        Err(CoreError::new(
            "official-cancelled",
            "official package setup cancelled",
        ))
    } else {
        Ok(())
    }
}
struct Bundle {
    source_commit: String,
    packages: Vec<Package>,
}
impl Bundle {
    fn capture(
        directory: &Path,
        limits: &PackageLimits,
        cancel: &CancellationToken,
    ) -> Result<Self, CoreError> {
        Self::capture_selected(directory, limits, cancel, None)
    }
    /// The compiled release index and bundled selection, and every entry's
    /// size, are checked as for the full bundle. Only the packages of
    /// `selected` (all when `None`) are read, parsed and checked against
    /// their pinned digest, so a review of a few Nodes need not hash every
    /// package. Each package carries its own module (#291).
    fn capture_selected(
        directory: &Path,
        limits: &PackageLimits,
        cancel: &CancellationToken,
        selected: Option<&[&str]>,
    ) -> Result<Self, CoreError> {
        Self::capture_with_parsed(directory, limits, cancel, selected, &[])
    }
    fn capture_with_parsed(
        directory: &Path,
        limits: &PackageLimits,
        cancel: &CancellationToken,
        selected: Option<&[&str]>,
        parsed: &[&Package],
    ) -> Result<Self, CoreError> {
        cancelled(cancel)?;
        let official = identity::official()?;
        let directory = directory
            .canonicalize()
            .map_err(|_| error("distribution directory unavailable"))?;
        regular(&directory, true)?;
        let packages_directory = directory.join("packages");
        regular(&packages_directory, true)?;
        let mut packages = Vec::new();
        let mut total = 0usize;
        for entry in &official.packages {
            cancelled(cancel)?;
            total = total
                .checked_add(entry.bytes)
                .ok_or_else(|| error("distribution size overflow"))?;
            if entry.bytes > limits.package_bytes
                || entry.bytes - 24 > limits.module_bytes
                || total > 512 * 1024 * 1024
            {
                return Err(error("distribution exceeds selected bounds"));
            }
            if selected.is_some_and(|selected| !selected.contains(&entry.kind.as_str())) {
                continue;
            }
            let frame = read_bounded(&packages_directory.join(&entry.file), entry.bytes)?;
            if frame.len() != entry.bytes {
                return Err(error("pinned package frame differs"));
            }
            let package = Package::parse_pinned(frame, limits, &entry.sha256, parsed)?
                .ok_or_else(|| error("pinned package frame differs"))?;
            let metadata = package.manifest();
            if metadata.package_id != entry.package_id
                || metadata.node.kind != entry.kind
                || metadata.node.version != entry.node_version
                || metadata.version.to_string() != entry.version
                || metadata.module_sha256 != entry.module_sha256
            {
                return Err(error("pinned package frame or definition differs"));
            }
            packages.push(package);
        }
        Ok(Self {
            source_commit: official.source_commit.clone(),
            packages,
        })
    }
}
/// The Wasm of every pinned official module, for compiling ahead of time:
/// each bundled package's own module, then the frozen shared module that
/// existing data roots may still use. Grants nothing.
pub(super) fn official_module_bytes(
    directory: &Path,
    limits: &PackageLimits,
) -> Result<Vec<Vec<u8>>, CoreError> {
    let cancel = CancellationToken::default();
    let bundle = Bundle::capture(directory, limits, &cancel)?;
    let mut modules = Vec::new();
    for package in &bundle.packages {
        let bytes = package.bytes();
        let manifest = u32::from_le_bytes(bytes[12..16].try_into().expect("parsed frame"));
        let module = bytes[24 + manifest as usize..].to_vec();
        if digest(&module)? != package.manifest().module_sha256 {
            return Err(error("pinned package module differs"));
        }
        modules.push(module);
    }
    let legacy = read_bounded(
        &directory
            .canonicalize()
            .map_err(|_| error("distribution directory unavailable"))?
            .join("legacy")
            .join("official.wasm"),
        limits.module_bytes.min(64 * 1024 * 1024),
    )?;
    if digest(&legacy)? != identity::legacy()?.module_sha256 {
        return Err(error("frozen shared module differs from compiled pin"));
    }
    modules.push(legacy);
    Ok(modules)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapConflict {
    pub package_id: String,
    pub node_kind: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapReport {
    pub source_commit: String,
    pub installed: Vec<String>,
    pub present: Vec<String>,
    pub pending: Vec<String>,
    pub conflicts: Vec<BootstrapConflict>,
    /// Package IDs of `conflicts` whose installed package is exactly the
    /// frozen shared-Wasm one, which `update_review` can offer to replace.
    pub upgradable: Vec<String>,
    pub complete: bool,
    pub execution_permission_granted: bool,
}
enum Disposition {
    Present,
    Missing,
    Conflict,
}
fn disposition(package: &Package, snapshot: &CatalogSnapshot) -> Disposition {
    let m = package.manifest();
    if let Some(entry) = snapshot
        .entries
        .iter()
        .find(|e| e.manifest.package_id == m.package_id)
    {
        if entry.package_sha256 == package.digest() {
            Disposition::Present
        } else {
            Disposition::Conflict
        }
    } else if snapshot
        .entries
        .iter()
        .any(|e| e.manifest.node.kind == m.node.kind)
    {
        Disposition::Conflict
    } else {
        Disposition::Missing
    }
}
/// The catalog holds, under this bundled package's ID, exactly the frozen
/// shared-Wasm package of the same kind, or an earlier official frame of it
/// ([`identity::SUPERSEDED`], #419).
fn frozen(package: &Package, snapshot: &CatalogSnapshot) -> Result<bool, CoreError> {
    let m = package.manifest();
    let installed = |sha256: &str| {
        snapshot.entries.iter().any(|e| {
            e.manifest.package_id == m.package_id
                && e.manifest.node.kind == m.node.kind
                && e.package_sha256 == sha256
        })
    };
    let legacy = identity::legacy()?;
    let shared = legacy
        .packages
        .get(&m.package_id)
        .is_some_and(|old| old.kind == m.node.kind && installed(&old.sha256));
    let superseded = identity::SUPERSEDED.iter().any(|&(id, kind, sha256)| {
        id == m.package_id && kind == m.node.kind && sha256 != package.digest() && installed(sha256)
    });
    Ok(shared || superseded)
}

/// One bounded step of the explicit update of the standard bundle (#291):
/// a review of up to 16 bundled packages whose installed package is exactly
/// the frozen shared-Wasm one. Returns `None` when nothing is left. Only the
/// person's commit of this review replaces them; the review grants nothing,
/// and the new modules need the usual permission review before they run.
/// Packages that a person imported themselves are never offered.
pub(super) fn update_review(
    directory: &Path,
    catalog: &Catalog,
    verifier: &PackageVerifier,
    limits: &PackageLimits,
    gate: ExecutionGate,
    cancel: CancellationToken,
) -> Result<Option<(super::ImportPlan, usize)>, CoreError> {
    let bundle = Bundle::capture(directory, limits, &cancel)?;
    let snapshot = catalog.snapshot()?;
    let mut selected = Vec::new();
    let mut remaining = 0usize;
    let mut bytes = 0usize;
    for package in bundle.packages {
        cancelled(&cancel)?;
        if !frozen(&package, &snapshot)? {
            continue;
        }
        if selected.len() < BATCH_COUNT
            && bytes
                .checked_add(package.bytes().len())
                .is_some_and(|n| n <= limits.batch_bytes)
        {
            bytes += package.bytes().len();
            selected.push(package);
        } else {
            remaining += 1;
        }
    }
    if selected.is_empty() {
        return Ok(None);
    }
    let plan = catalog.review(selected, verifier, gate, cancel.clone())?;
    cancelled(&cancel)?;
    // Only upgrades of the frozen packages: never a downgrade, a rebuild or a
    // new identity, even if the catalog changed since the snapshot.
    if plan
        .review()
        .changes
        .iter()
        .any(|c| c.change != ChangeKind::Upgrade)
    {
        return Err(CoreError::new(
            "official-conflict",
            "catalog changed; restart the update",
        ));
    }
    Ok(Some((plan, remaining)))
}

/// One bounded setup step. It adds only missing identities, never replaces an entry.
/// Call again until complete or conflicts require an explicit user import review.
/// Cancellation may leave earlier committed batches; restarting preserves them.
pub(super) fn bootstrap_batch(
    directory: &Path,
    catalog: &Catalog,
    verifier: &PackageVerifier,
    limits: &PackageLimits,
    gate: ExecutionGate,
    cancel: CancellationToken,
) -> Result<BootstrapReport, CoreError> {
    let bundle = Bundle::capture(directory, limits, &cancel)?;
    let snapshot = catalog.snapshot()?;
    let mut report = BootstrapReport {
        source_commit: bundle.source_commit,
        installed: vec![],
        present: vec![],
        pending: vec![],
        conflicts: vec![],
        upgradable: vec![],
        complete: false,
        execution_permission_granted: false,
    };
    let mut selected = Vec::new();
    let mut bytes = 0usize;
    for package in bundle.packages {
        cancelled(&cancel)?;
        let m = package.manifest();
        match disposition(&package, &snapshot) {
            Disposition::Present => {
                // The index alone is insufficient; verify the exact stored object too.
                let stored = catalog.read_installed(&m.package_id)?;
                if stored.digest() != package.digest() {
                    return Err(error("installed distribution object differs"));
                }
                report.present.push(m.package_id.clone());
            }
            Disposition::Conflict => {
                if frozen(&package, &snapshot)? {
                    report.upgradable.push(m.package_id.clone());
                }
                report.conflicts.push(BootstrapConflict {
                    package_id: m.package_id.clone(),
                    node_kind: m.node.kind.clone(),
                })
            }
            Disposition::Missing => {
                if package.bytes().len() > limits.batch_bytes {
                    return Err(error("package exceeds selected review batch bound"));
                }
                if selected.len() < BATCH_COUNT
                    && bytes
                        .checked_add(package.bytes().len())
                        .is_some_and(|n| n <= limits.batch_bytes)
                {
                    bytes += package.bytes().len();
                    report.installed.push(m.package_id.clone());
                    selected.push(package);
                } else {
                    report.pending.push(m.package_id.clone());
                }
            }
        }
    }
    if !selected.is_empty() {
        let plan = catalog.review(selected, verifier, gate, cancel.clone())?;
        // A concurrent import between snapshot and review may have claimed an ID.
        // Never use bootstrap as implicit upgrade/rebuild/unchanged confirmation.
        if plan
            .review()
            .changes
            .iter()
            .any(|c| c.change != ChangeKind::New)
        {
            return Err(CoreError::new(
                "official-conflict",
                "catalog changed; restart official setup",
            ));
        }
        cancelled(&cancel)?;
        catalog.commit(plan, ImportConfirmation::default())?;
    }
    report.complete = report.pending.is_empty() && report.conflicts.is_empty();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    fn directory() -> &'static Path {
        Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/distribution/official"
        ))
    }
    #[test]
    fn exact_vendored_packages_are_the_pinned_per_node_frames_without_grants() {
        let bundle = Bundle::capture(
            directory(),
            &PackageLimits::default(),
            &CancellationToken::default(),
        )
        .unwrap();
        assert_eq!(bundle.packages.len(), 57);
        assert_eq!(
            bundle.source_commit,
            "cf0d042323a2971ed77e143f97073cd58b433468"
        );
        // One module per Node: no two packages share module bytes.
        let modules: BTreeSet<_> = bundle
            .packages
            .iter()
            .map(|p| p.manifest().module_sha256.clone())
            .collect();
        assert_eq!(modules.len(), 57);
        assert!(bundle.packages.iter().all(|p| {
            // The learning rerank Node is 0.2.1 since #419 (weights and suppressed
            // inputs), the lattice search since #425 (learned, weights, suppressed).
            let version = if matches!(
                p.manifest().node.kind.as_str(),
                "experimental.learning-rerank" | "text.dictionary-lattice"
            ) {
                "0.2.1"
            } else {
                "0.2.0"
            };
            p.manifest().version.to_string() == version
                && p.manifest().capabilities.iter().all(|c| {
                    c.id == "dictionary.read"
                        && matches!(
                            (p.manifest().node.kind.as_str(), c.binding.as_str()),
                            ("text.dictionary-exact", "dictionary")
                                | ("text.dictionary-lattice", "lattice")
                        )
                })
        }));
    }
    #[test]
    fn a_selection_frames_exactly_the_pinned_packages_of_its_kinds() {
        let token = CancellationToken::default();
        let full = Bundle::capture(directory(), &PackageLimits::default(), &token).unwrap();
        let kinds = ["text.stringify", "text.dictionary-exact"];
        let selected =
            Bundle::capture_selected(directory(), &PackageLimits::default(), &token, Some(&kinds))
                .unwrap();
        assert_eq!(selected.source_commit, full.source_commit);
        let digests = |bundle: &Bundle| {
            bundle
                .packages
                .iter()
                .map(|p| (p.manifest().node.kind.clone(), p.digest().to_owned()))
                .collect::<Vec<_>>()
        };
        let expected: Vec<_> = digests(&full)
            .into_iter()
            .filter(|(kind, _)| kinds.contains(&kind.as_str()))
            .collect();
        assert_eq!(expected.len(), 2);
        assert_eq!(digests(&selected), expected);
        // Every entry's bound is still checked for a selection.
        let limits = PackageLimits {
            module_bytes: 64,
            ..PackageLimits::default()
        };
        assert!(Bundle::capture_selected(directory(), &limits, &token, Some(&kinds)).is_err());
        assert!(
            Bundle::capture_selected(directory(), &PackageLimits::default(), &token, Some(&[]))
                .unwrap()
                .packages
                .is_empty()
        );
    }
    #[test]
    fn cancelled_and_tighter_bounds_cannot_capture_distribution() {
        let token = CancellationToken::default();
        token.cancel();
        assert_eq!(
            Bundle::capture(directory(), &PackageLimits::default(), &token)
                .err()
                .unwrap()
                .code,
            "official-cancelled"
        );
        let limits = PackageLimits {
            module_bytes: 64,
            ..PackageLimits::default()
        };
        assert!(Bundle::capture(directory(), &limits, &CancellationToken::default()).is_err());
    }
    #[test]
    fn existing_ids_and_kinds_are_preserved_and_exact_matches_are_only_data_presence() {
        use super::super::CatalogEntry;
        let bundle = Bundle::capture(
            directory(),
            &PackageLimits::default(),
            &CancellationToken::default(),
        )
        .unwrap();
        let package = &bundle.packages[0];
        let mut snapshot = CatalogSnapshot {
            format_version: 1,
            revision: "0".into(),
            entries: vec![],
        };
        assert!(matches!(
            disposition(package, &snapshot),
            Disposition::Missing
        ));
        snapshot.entries.push(CatalogEntry {
            manifest: package.manifest().clone(),
            package_sha256: package.digest().into(),
            authorization_sha256: package.authorization_digest().into(),
        });
        assert!(matches!(
            disposition(package, &snapshot),
            Disposition::Present
        ));
        snapshot.entries[0].package_sha256 = "0".repeat(64);
        assert!(matches!(
            disposition(package, &snapshot),
            Disposition::Conflict
        ));
        snapshot.entries[0].manifest.package_id = "custom.same-kind".into();
        assert!(matches!(
            disposition(package, &snapshot),
            Disposition::Conflict
        ));
    }
    #[test]
    fn manual_merge_import_is_never_an_automatic_install_or_frozen_upgrade() {
        let bundle = Bundle::capture(
            directory(),
            &PackageLimits::default(),
            &CancellationToken::default(),
        )
        .unwrap();
        let package = bundle
            .packages
            .iter()
            .find(|p| p.manifest().node.kind == "experimental.dictionary-exact-merge")
            .unwrap();
        let mut manual = package.manifest().clone();
        manual.package_id = "experimental.dictionary-exact-merge".into();
        manual.version = "1.0.0".parse().unwrap();
        let snapshot = CatalogSnapshot {
            format_version: 1,
            revision: "1".into(),
            entries: vec![super::super::CatalogEntry {
                manifest: manual,
                package_sha256: "0".repeat(64),
                authorization_sha256: "1".repeat(64),
            }],
        };
        assert!(matches!(
            disposition(package, &snapshot),
            Disposition::Conflict
        ));
        assert!(!frozen(package, &snapshot).unwrap());
    }
    #[test]
    fn only_the_exact_frozen_shared_package_is_offered_for_update() {
        let bundle = Bundle::capture(
            directory(),
            &PackageLimits::default(),
            &CancellationToken::default(),
        )
        .unwrap();
        // One of the original 48, and one that was optional until #292.
        for kind in ["text.stringify", "experimental.text-kana-width"] {
            let package = bundle
                .packages
                .iter()
                .find(|p| p.manifest().node.kind == kind)
                .unwrap();
            only_frozen(package);
        }
    }
    fn only_frozen(package: &Package) {
        use super::super::CatalogEntry;
        let old = identity::legacy().unwrap().packages[&package.manifest().package_id]
            .sha256
            .clone();
        let entry = |sha256: &str| CatalogEntry {
            manifest: package.manifest().clone(),
            package_sha256: sha256.into(),
            authorization_sha256: "0".repeat(64),
        };
        let mut snapshot = CatalogSnapshot {
            format_version: 1,
            revision: "0".into(),
            entries: vec![],
        };
        assert!(!frozen(package, &snapshot).unwrap(), "nothing installed");
        snapshot.entries.push(entry(&old));
        assert!(frozen(package, &snapshot).unwrap());
        // A person's own import of another build, or the new one, is not offered.
        snapshot.entries[0] = entry(&"1".repeat(64));
        assert!(!frozen(package, &snapshot).unwrap());
        snapshot.entries[0] = entry(package.digest());
        assert!(!frozen(package, &snapshot).unwrap());
        // The frozen digest under another kind is not offered either.
        snapshot.entries[0] = entry(&old);
        snapshot.entries[0].manifest.node.kind = "text.other".into();
        assert!(!frozen(package, &snapshot).unwrap());
    }
    #[test]
    fn an_earlier_official_frame_is_offered_for_update_but_nothing_else() {
        use super::super::CatalogEntry;
        let bundle = Bundle::capture(
            directory(),
            &PackageLimits::default(),
            &CancellationToken::default(),
        )
        .unwrap();
        for &(id, kind, old) in identity::SUPERSEDED {
            let package = bundle
                .packages
                .iter()
                .find(|p| p.manifest().package_id == id)
                .expect("a superseded frame belongs to a bundled package");
            assert_eq!(package.manifest().node.kind, kind);
            assert_ne!(package.digest(), old, "the current frame is not superseded");
            let entry = |sha256: &str| CatalogEntry {
                manifest: package.manifest().clone(),
                package_sha256: sha256.into(),
                authorization_sha256: "0".repeat(64),
            };
            let mut snapshot = CatalogSnapshot {
                format_version: 1,
                revision: "0".into(),
                entries: vec![],
            };
            assert!(!frozen(package, &snapshot).unwrap(), "nothing installed");
            snapshot.entries.push(entry(old));
            assert!(frozen(package, &snapshot).unwrap());
            // Another build, or the current frame, is not offered.
            snapshot.entries[0] = entry(&"1".repeat(64));
            assert!(!frozen(package, &snapshot).unwrap());
            snapshot.entries[0] = entry(package.digest());
            assert!(!frozen(package, &snapshot).unwrap());
            // The earlier digest under another kind or ID is not offered either.
            snapshot.entries[0] = entry(old);
            snapshot.entries[0].manifest.node.kind = "text.other".into();
            assert!(!frozen(package, &snapshot).unwrap());
            snapshot.entries[0] = entry(old);
            snapshot.entries[0].manifest.package_id = "user.other".into();
            assert!(!frozen(package, &snapshot).unwrap());
        }
    }
    #[test]
    fn a_replaced_or_missing_package_file_is_refused() {
        use std::fs;
        let root = std::env::temp_dir().join(format!(
            "diyime-official-pin-{}",
            super::super::manager::nonce().unwrap()
        ));
        fs::create_dir_all(root.join("packages")).unwrap();
        let token = CancellationToken::default();
        let limits = PackageLimits::default();
        let kind = ["text.stringify"];
        // Missing file.
        assert!(Bundle::capture_selected(&root, &limits, &token, Some(&kind)).is_err());
        // A different package (another kind's frame) under the pinned name.
        fs::copy(
            directory().join("packages/demo.identity.diynode"),
            root.join("packages/text.stringify.diynode"),
        )
        .unwrap();
        assert_eq!(
            Bundle::capture_selected(&root, &limits, &token, Some(&kind))
                .err()
                .unwrap()
                .code,
            "official-distribution"
        );
        fs::copy(
            directory().join("packages/text.stringify.diynode"),
            root.join("packages/text.stringify.diynode"),
        )
        .unwrap();
        assert_eq!(
            Bundle::capture_selected(&root, &limits, &token, Some(&kind))
                .unwrap()
                .packages
                .len(),
            1
        );
        fs::remove_dir_all(root).unwrap();
    }
}
