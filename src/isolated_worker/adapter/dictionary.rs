//! Fixed Host dictionary bindings. Declarations/reviews do not read file bodies.
use super::{fail, sha256};
use crate::{
    execution_control::CancellationToken,
    node::{CoreError, PrepareResources},
    resources::{ResourceBatch, ResourceLimits, ResourceRoot},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::Duration,
};
pub(in crate::isolated_worker) const RANKED_MAX_BYTES: usize = 5 * 1024 * 1024;
/// Larger prepared sets release their originals once the index exists (#424).
const RETAINED_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DictionaryBindingConfig {
    pub root: PathBuf,
    pub reference_pointer: String,
    pub max_file_bytes: usize,
    pub max_total_bytes: usize,
    pub max_files: usize,
    pub budget_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ranked_dictionary: Option<String>,
    /// #424: the pointer selects an array of objects, each naming one file by
    /// its `path`. Every file is still a separate, checked reference.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reference_list: bool,
}
struct Binding {
    root: ResourceRoot,
    pointer: String,
    policy: String,
    maximum: usize,
    ranked: Option<(String, ResourceRoot)>,
    list: Option<usize>,
}
#[derive(Default)]
pub struct DictionaryBindings {
    entries: BTreeMap<String, Binding>,
}
fn id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && !value.starts_with('.')
        && !value.ends_with('.')
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
}
fn pointer(value: &str) -> bool {
    if !value.starts_with('/') || value.len() > 4096 {
        return false;
    }
    let mut bytes = value.bytes();
    while let Some(c) = bytes.next() {
        if c == b'~' && !matches!(bytes.next(), Some(b'0' | b'1')) {
            return false;
        }
    }
    true
}
pub(in crate::isolated_worker) fn reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && !value
            .chars()
            .any(|c| c.is_control() || "\\:<>\"|?*".contains(c))
        && value.split('/').all(|p| {
            let base = p.split('.').next().unwrap_or("").to_ascii_uppercase();
            !p.is_empty()
                && p != "."
                && p != ".."
                && !p.ends_with('.')
                && !p.ends_with(' ')
                && !matches!(
                    base.as_str(),
                    "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                )
                && !((base.starts_with("COM") || base.starts_with("LPT"))
                    && matches!(
                        base.get(3..),
                        Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
                    ))
        })
}
impl DictionaryBindings {
    /// Metadata only. No existence probe or dictionary read during graph review.
    pub(in crate::isolated_worker) fn file_policy(&self) -> Option<(&str, Option<&str>)> {
        let binding = self.entries.get("dictionary")?;
        (binding.pointer == "/path").then(|| {
            (
                binding.policy.as_str(),
                binding.ranked.as_ref().map(|(name, _)| name.as_str()),
            )
        })
    }
    /// #424: policy of a binding that names several files. Metadata only.
    pub(in crate::isolated_worker) fn list_policy(&self, name: &str) -> Option<&str> {
        let binding = self.entries.get(name)?;
        (binding.pointer == "/sources" && binding.list.is_some()).then_some(binding.policy.as_str())
    }
    pub fn open(
        configs: BTreeMap<String, DictionaryBindingConfig>,
    ) -> Result<Arc<Self>, CoreError> {
        let mut entries = BTreeMap::new();
        for (name, mut config) in configs {
            if !id(&name) || !pointer(&config.reference_pointer) {
                return Err(fail("dictionary-binding", "invalid fixed Host binding"));
            }
            let root = ResourceRoot::open(
                &config.root,
                ResourceLimits {
                    max_file_bytes: config.max_file_bytes,
                    max_total_bytes: config.max_total_bytes,
                    max_files: config.max_files,
                    budget: Duration::from_millis(config.budget_ms),
                },
            )?;
            let ranked = config
                .ranked_dictionary
                .as_ref()
                .map(|path| {
                    if name != "dictionary"
                        || config.reference_pointer != "/path"
                        || !path.ends_with(".diydict")
                        || !reference(path)
                    {
                        return Err(fail(
                            "dictionary-binding",
                            "invalid ranked dictionary selection",
                        ));
                    }
                    let root = ResourceRoot::open(
                        &config.root,
                        ResourceLimits {
                            max_file_bytes: RANKED_MAX_BYTES,
                            max_total_bytes: RANKED_MAX_BYTES,
                            max_files: 1,
                            budget: Duration::from_millis(config.budget_ms),
                        },
                    )?;
                    Ok::<_, CoreError>((path.clone(), root))
                })
                .transpose()?;
            config.root = config
                .root
                .canonicalize()
                .map_err(|_| fail("dictionary-binding", "fixed resource root unavailable"))?;
            // Native root stays in trusted memory. Only its policy fingerprint is exposed.
            let policy = sha256(
                &serde_json::to_vec(&config)
                    .map_err(|_| fail("dictionary-binding", "binding identity unavailable"))?,
            )?;
            entries.insert(
                name,
                Binding {
                    root,
                    pointer: config.reference_pointer,
                    policy,
                    maximum: config.max_file_bytes,
                    ranked,
                    list: config.reference_list.then_some(config.max_files),
                },
            );
        }
        Ok(Arc::new(Self { entries }))
    }
    pub(in crate::isolated_worker) fn plans(
        self: &Arc<Self>,
        capabilities: &[(String, String)],
        configs: &[Value],
    ) -> Result<Option<DictionaryPlans>, CoreError> {
        if capabilities.is_empty() {
            return Ok(None);
        }
        let mut selected = BTreeMap::new();
        for (capability, name) in capabilities {
            if capability != "dictionary.read" {
                return Err(fail(
                    "package-capability",
                    "required Host broker is not installed",
                ));
            }
            let binding = self.entries.get(name).ok_or_else(|| {
                fail(
                    "package-capability",
                    "required dictionary binding is not configured",
                )
            })?;
            selected.insert(name.clone(), binding);
        }
        let identity = sha256(
            &serde_json::to_vec(
                &selected
                    .iter()
                    .map(|(id, b)| (id, &b.policy))
                    .collect::<Vec<_>>(),
            )
            .map_err(|_| fail("dictionary-binding", "binding identity unavailable"))?,
        )?;
        let mut scopes = Vec::new();
        for config in configs {
            if scopes
                .iter()
                .any(|(known, _): &(Value, Arc<Scope>)| known == config)
            {
                continue;
            }
            let mut descriptions = Vec::new();
            let mut references = BTreeMap::new();
            for (name, binding) in &selected {
                let unsafe_reference = || {
                    fail(
                        "dictionary-reference",
                        "configuration has no safe relative resource reference",
                    )
                };
                let target = config.pointer(&binding.pointer);
                let paths: Vec<&str> = match binding.list {
                    None => vec![
                        target
                            .and_then(Value::as_str)
                            .filter(|r| reference(r))
                            .ok_or_else(unsafe_reference)?,
                    ],
                    Some(max_files) => {
                        let items = target
                            .and_then(Value::as_array)
                            // An unwired default names no file, so it reads none.
                            .filter(|items| items.len() <= max_files)
                            .ok_or_else(unsafe_reference)?;
                        items
                            .iter()
                            .map(|item| {
                                item.get("path")
                                    .and_then(Value::as_str)
                                    .filter(|r| reference(r))
                            })
                            .collect::<Option<_>>()
                            .ok_or_else(unsafe_reference)?
                    }
                };
                for path in paths {
                    if references.insert(path.to_owned(), name.clone()).is_some() {
                        return Err(fail(
                            "dictionary-binding",
                            "ambiguous reference across bindings",
                        ));
                    }
                    descriptions.push(ResourceDescription {
                        binding: name.clone(),
                        reference: path.into(),
                        policy_sha256: binding.policy.clone(),
                    });
                }
            }
            scopes.push((
                config.clone(),
                Arc::new(Scope {
                    descriptions,
                    references,
                    ready: OnceLock::new(),
                }),
            ));
        }
        Ok(Some(DictionaryPlans {
            bindings: self.clone(),
            identity,
            scopes,
        }))
    }
    pub(in crate::isolated_worker) fn batch(&self) -> DictionaryBatch<'_> {
        DictionaryBatch {
            provider: self,
            snapshots: BTreeMap::new(),
            batches: self
                .entries
                .iter()
                .map(|(id, b)| (id.clone(), b.root.batch()))
                .collect(),
            ranked_batches: self
                .entries
                .iter()
                .filter_map(|(id, binding)| {
                    binding
                        .ranked
                        .as_ref()
                        .map(|(_, root)| (id.clone(), root.batch()))
                })
                .collect(),
        }
    }
}
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceDescription {
    pub binding: String,
    pub reference: String,
    pub policy_sha256: String,
}
struct Scope {
    descriptions: Vec<ResourceDescription>,
    references: BTreeMap<String, String>,
    /// `None` once a large set was prepared and its originals released (#424).
    ready: OnceLock<Option<BTreeMap<String, Arc<[u8]>>>>,
}
#[derive(Clone)]
pub(in crate::isolated_worker) struct DictionaryPlans {
    pub bindings: Arc<DictionaryBindings>,
    pub identity: String,
    scopes: Vec<(Value, Arc<Scope>)>,
}
pub(in crate::isolated_worker) struct DictionaryBatch<'a> {
    provider: &'a DictionaryBindings,
    batches: BTreeMap<String, ResourceBatch<'a>>,
    ranked_batches: BTreeMap<String, ResourceBatch<'a>>,
    snapshots: BTreeMap<(String, String), Arc<[u8]>>,
}
impl DictionaryPlans {
    fn scope(&self, config: &Value) -> Result<&Scope, CoreError> {
        self.scopes
            .iter()
            .find(|(value, _)| value == config)
            .map(|(_, scope)| scope.as_ref())
            .ok_or_else(|| {
                fail(
                    "dictionary-config",
                    "resource configuration is not captured",
                )
            })
    }
    pub fn descriptions(&self, config: &Value) -> Result<Vec<ResourceDescription>, CoreError> {
        Ok(self.scope(config)?.descriptions.clone())
    }
    pub fn fresh(&self) -> Self {
        Self {
            bindings: self.bindings.clone(),
            identity: self.identity.clone(),
            scopes: self
                .scopes
                .iter()
                .map(|(config, scope)| {
                    (
                        config.clone(),
                        Arc::new(Scope {
                            descriptions: scope.descriptions.clone(),
                            references: scope.references.clone(),
                            ready: OnceLock::new(),
                        }),
                    )
                })
                .collect(),
        }
    }
    pub fn merge(&mut self, other: &Self) -> Result<(), CoreError> {
        if self.identity != other.identity || !Arc::ptr_eq(&self.bindings, &other.bindings) {
            return Err(fail(
                "dictionary-binding",
                "resource proofs use different Host bindings",
            ));
        }
        // A merged proof may have belonged to an older prepared Session.
        // Carry declarations only; every new config needs a new snapshot.
        for (config, scope) in &other.fresh().scopes {
            if !self.scopes.iter().any(|(known, _)| known == config) {
                self.scopes.push((config.clone(), scope.clone()));
            }
        }
        Ok(())
    }
    pub fn capture(
        &self,
        config: &Value,
        batch: &mut DictionaryBatch<'_>,
        cancel: &CancellationToken,
        check: &mut dyn FnMut() -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        if !std::ptr::eq(self.bindings.as_ref(), batch.provider) {
            return Err(fail(
                "dictionary-binding",
                "resource batch belongs to another Host binding",
            ));
        }
        for (reference, name) in &self.scope(config)?.references {
            if cancel.is_cancelled() {
                return Err(fail("worker-cancelled", "resource preparation cancelled"));
            }
            check()?;
            let key = (name.clone(), reference.clone());
            if batch.snapshots.contains_key(&key) {
                continue;
            }
            #[cfg(test)]
            crate::isolated_worker::DICTIONARY_READS.with(|n| n.set(n.get() + 1));
            let selected = &self.bindings.entries[name];
            let bytes = if selected
                .ranked
                .as_ref()
                .is_some_and(|(path, _)| path == reference)
            {
                batch
                    .ranked_batches
                    .get_mut(name)
                    .expect("selected ranked binding")
                    .read(reference, RANKED_MAX_BYTES)?
            } else {
                batch
                    .batches
                    .get_mut(name)
                    .expect("selected binding")
                    .read(reference, selected.maximum)?
            };
            if cancel.is_cancelled() {
                return Err(fail("worker-cancelled", "resource preparation cancelled"));
            }
            check()?;
            batch.snapshots.insert(key, bytes);
        }
        Ok(())
    }
    pub fn initialize(
        &self,
        config: &Value,
        batch: &mut DictionaryBatch<'_>,
        cancel: CancellationToken,
        check: &mut dyn FnMut() -> Result<(), CoreError>,
        validate: impl FnOnce(&BTreeMap<String, Arc<[u8]>>) -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        if cancel.is_cancelled() {
            return Err(fail("worker-cancelled", "resource preparation cancelled"));
        }
        check()?;
        if !std::ptr::eq(self.bindings.as_ref(), batch.provider) {
            return Err(fail(
                "dictionary-binding",
                "resource batch belongs to another Host binding",
            ));
        }
        let scope = self.scope(config)?;
        if scope.ready.get().is_some() {
            return Ok(());
        }
        let mut snapshots = BTreeMap::new();
        for (reference, name) in &scope.references {
            if cancel.is_cancelled() {
                return Err(fail("worker-cancelled", "resource preparation cancelled"));
            }
            check()?;
            let bytes = batch
                .snapshots
                .get(&(name.clone(), reference.clone()))
                .cloned()
                .ok_or_else(|| fail("dictionary-not-prepared", "resource capture is incomplete"))?;
            snapshots.insert(reference.clone(), bytes);
        }
        validate(&snapshots)?;
        if cancel.is_cancelled() {
            return Err(fail("worker-cancelled", "resource preparation cancelled"));
        }
        check()?;
        // #424: a prepared index is built from a large set only once. Its
        // originals (tens of MB) are not kept; the payload route never uses
        // them because single requests are limited to small files.
        let total: usize = snapshots.values().map(|bytes| bytes.len()).sum();
        let _ = scope
            .ready
            .set((total <= RETAINED_SNAPSHOT_BYTES).then_some(snapshots));
        Ok(())
    }
    pub fn payload(&self, config: &Value) -> Result<Value, CoreError> {
        let ready = self
            .scope(config)?
            .ready
            .get()
            .and_then(Option::as_ref)
            .ok_or_else(|| {
                fail(
                    "dictionary-not-prepared",
                    "approved resource snapshots are not prepared",
                )
            })?;
        let payload: BTreeMap<_, _> = ready
            .iter()
            .map(|(id, bytes)| (id, bytes.as_ref()))
            .collect();
        serde_json::to_value(payload)
            .map_err(|_| fail("dictionary-binding", "resource projection unavailable"))
    }
    pub(super) fn snapshots(
        &self,
        config: &Value,
    ) -> Result<BTreeMap<String, Arc<[u8]>>, CoreError> {
        self.scope(config)?
            .ready
            .get()
            .cloned()
            .flatten()
            .ok_or_else(|| {
                fail(
                    "dictionary-not-prepared",
                    "approved resource snapshots are not prepared",
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        sync::atomic::{AtomicU64, Ordering},
    };
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "diyime-dictionary-binding-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
        fn config(&self) -> DictionaryBindingConfig {
            DictionaryBindingConfig {
                root: self.0.clone(),
                reference_pointer: "/path".into(),
                max_file_bytes: 1024,
                max_total_bytes: 2048,
                max_files: 2,
                budget_ms: 5000,
                ranked_dictionary: None,
                reference_list: false,
            }
        }
        fn bindings(&self) -> Arc<DictionaryBindings> {
            DictionaryBindings::open(BTreeMap::from([("dictionary".into(), self.config())]))
                .unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            for name in ["sample.tsv", "other.tsv"] {
                let p = self.0.join(name);
                if p.exists() {
                    fs::remove_file(p).unwrap();
                }
            }
            fs::remove_dir(&self.0).unwrap();
        }
    }
    #[test]
    fn a_reference_list_names_each_file_and_captures_every_one() {
        let fixture = Fixture::new();
        fs::write(fixture.0.join("sample.tsv"), b"a").unwrap();
        fs::write(fixture.0.join("other.tsv"), b"bc").unwrap();
        let mut config = fixture.config();
        config.reference_pointer = "/sources".into();
        config.reference_list = true;
        let bindings =
            DictionaryBindings::open(BTreeMap::from([("dictionary".into(), config)])).unwrap();
        let capability = [("dictionary.read".into(), "dictionary".into())];
        let node = json!({"sources":[{"path":"sample.tsv","role":"words"},{"path":"other.tsv","role":"connection"}]});
        let plans = bindings
            .plans(&capability, std::slice::from_ref(&node))
            .unwrap()
            .unwrap();
        let described: Vec<_> = plans
            .descriptions(&node)
            .unwrap()
            .into_iter()
            .map(|d| d.reference)
            .collect();
        assert_eq!(described, ["sample.tsv", "other.tsv"]);
        let mut batch = bindings.batch();
        let cancel = CancellationToken::default();
        plans
            .capture(&node, &mut batch, &cancel, &mut || Ok(()))
            .unwrap();
        plans
            .initialize(&node, &mut batch, cancel, &mut || Ok(()), |snapshots| {
                assert_eq!(snapshots.len(), 2);
                assert_eq!(&*snapshots["other.tsv"], b"bc");
                Ok(())
            })
            .unwrap();
        // The default of an unwired node names no file and asks to read none.
        let unwired = json!({"sources":[]});
        let plans = bindings
            .plans(&capability, std::slice::from_ref(&unwired))
            .unwrap()
            .unwrap();
        assert!(plans.descriptions(&unwired).unwrap().is_empty());
        // More files than the binding allows, unsafe or missing names, or a
        // plain string where a list is expected are all refused before reading.
        for bad in [
            json!({"sources":[{"path":"a"},{"path":"b"},{"path":"c"}]}),
            json!({}),
            json!({"sources":[{"path":"../a"}]}),
            json!({"sources":[{"file":"a"}]}),
            json!({"sources":[{"path":"a"},{"path":"a"}]}),
            json!({"sources":"a"}),
        ] {
            assert!(
                bindings
                    .plans(&capability, std::slice::from_ref(&bad))
                    .is_err(),
                "{bad}"
            );
        }
    }
    #[test]
    fn review_describes_only_relative_references_without_reading_or_minting_ready_payloads() {
        let fixture = Fixture::new();
        let bindings = fixture.bindings();
        let config = json!({"path":"sample.tsv"});
        let plans = bindings
            .plans(
                &[("dictionary.read".into(), "dictionary".into())],
                std::slice::from_ref(&config),
            )
            .unwrap()
            .unwrap();
        let description = serde_json::to_string(&plans.descriptions(&config).unwrap()).unwrap();
        assert!(description.contains("sample.tsv"));
        assert!(!description.contains(&fixture.0.to_string_lossy().to_string()));
        assert!(plans.payload(&config).is_err());
        let mut batch = bindings.batch();
        let cancelled = CancellationToken::default();
        cancelled.cancel();
        assert!(
            plans
                .capture(&config, &mut batch, &cancelled, &mut || panic!(
                    "cancelled policy check"
                ))
                .is_err()
        );
    }
    #[test]
    fn stable_capture_is_bound_to_config_provider_and_scope_and_does_not_publish_before_guest_validation()
     {
        let fixture = Fixture::new();
        fs::write(fixture.0.join("sample.tsv"), b"before").unwrap();
        let bindings = fixture.bindings();
        let config = json!({"path":"sample.tsv"});
        let plans = bindings
            .plans(
                &[("dictionary.read".into(), "dictionary".into())],
                std::slice::from_ref(&config),
            )
            .unwrap()
            .unwrap();
        let mut batch = bindings.batch();
        plans
            .capture(
                &config,
                &mut batch,
                &CancellationToken::default(),
                &mut || Ok(()),
            )
            .unwrap();
        assert!(fs::write(fixture.0.join("sample.tsv"), b"writer").is_err());
        let captured = batch
            .snapshots
            .get(&("dictionary".into(), "sample.tsv".into()))
            .unwrap()
            .clone();
        assert!(plans.payload(&config).is_err());
        assert!(plans.descriptions(&json!({"path":"other.tsv"})).is_err());
        let other = fixture.bindings();
        assert!(
            plans
                .capture(
                    &config,
                    &mut other.batch(),
                    &CancellationToken::default(),
                    &mut || Ok(())
                )
                .is_err()
        );
        drop(batch);
        fs::write(fixture.0.join("sample.tsv"), b"after").unwrap();
        assert_eq!(&*captured, b"before");
    }
    #[test]
    fn shared_scope_reads_and_validates_once_and_never_reuses_old_bytes() {
        use crate::isolated_worker::DICTIONARY_READS;
        let fixture = Fixture::new();
        let path = fixture.0.join("sample.tsv");
        fs::write(&path, b"version 1").unwrap();
        let bindings = fixture.bindings();
        let config = json!({"path":"sample.tsv"});
        let proof = bindings
            .plans(
                &[("dictionary.read".into(), "dictionary".into())],
                std::slice::from_ref(&config),
            )
            .unwrap()
            .unwrap();
        let cancel = CancellationToken::default();
        let mut previous = None;
        for version in [b"version 1", b"version 2"] {
            fs::write(&path, version).unwrap();
            let plan = proof.fresh();
            let mut batch = bindings.batch();
            let before = DICTIONARY_READS.get();
            for _ in 0..2 {
                plan.capture(&config, &mut batch, &cancel, &mut || Ok(()))
                    .unwrap();
            }
            assert_eq!(DICTIONARY_READS.get(), before + 1);
            assert!(fs::write(&path, b"partial").is_err());
            let mut preparations = 0;
            for _ in 0..2 {
                plan.initialize(
                    &config,
                    &mut batch,
                    cancel.clone(),
                    &mut || Ok(()),
                    |snapshot| {
                        preparations += 1;
                        assert_eq!(&*snapshot["sample.tsv"], version);
                        Ok(())
                    },
                )
                .unwrap();
            }
            assert_eq!(preparations, 1);
            let current = plan.snapshots(&config).unwrap()["sample.tsv"].clone();
            assert!(Arc::ptr_eq(
                &current,
                &plan.snapshots(&config).unwrap()["sample.tsv"]
            ));
            if let Some(old) = previous.replace(current) {
                assert_eq!(&*old, b"version 1");
            }
        }
    }
    #[test]
    fn unsafe_references_unknown_capabilities_bindings_and_invalid_policy_are_refused() {
        let fixture = Fixture::new();
        let bindings = fixture.bindings();
        for path in [
            "",
            "/absolute",
            "../outside",
            "a/../x",
            "a//b",
            "a\\b",
            "a:",
            "nul",
            "COM¹.txt",
            "LPT9",
            "trailing.",
            "space ",
            "a\nb",
        ] {
            assert!(
                bindings
                    .plans(
                        &[("dictionary.read".into(), "dictionary".into())],
                        &[json!({"path":path})]
                    )
                    .is_err(),
                "{path}"
            );
        }
        for capability in [
            ("network.fetch", "dictionary"),
            ("secret.use", "dictionary"),
            ("dictionary.read", "other"),
        ] {
            assert!(
                bindings
                    .plans(
                        &[(capability.0.into(), capability.1.into())],
                        &[json!({"path":"sample.tsv"})]
                    )
                    .is_err()
            );
        }
        for pointer_value in ["", "path", "/~", "/~2"] {
            let mut config = fixture.config();
            config.reference_pointer = pointer_value.into();
            assert!(
                DictionaryBindings::open(BTreeMap::from([("dictionary".into(), config)])).is_err()
            );
        }
        let mut config = fixture.config();
        config.max_file_bytes = 0;
        assert!(DictionaryBindings::open(BTreeMap::from([("dictionary".into(), config)])).is_err());
    }
    #[test]
    fn reused_verification_proofs_start_new_plan_snapshots_and_policy_changes_change_resource_identity()
     {
        let fixture = Fixture::new();
        let bindings = fixture.bindings();
        let config = json!({"path":"sample.tsv"});
        let plans = bindings
            .plans(
                &[("dictionary.read".into(), "dictionary".into())],
                std::slice::from_ref(&config),
            )
            .unwrap()
            .unwrap();
        plans
            .scope(&config)
            .unwrap()
            .ready
            .set(Some(BTreeMap::from([(
                "sample.tsv".into(),
                Arc::from(b"old".as_slice()),
            )])))
            .unwrap();
        assert!(plans.payload(&config).is_ok());
        assert!(plans.fresh().payload(&config).is_err());
        let mut merged = bindings
            .plans(
                &[("dictionary.read".into(), "dictionary".into())],
                &[json!({"path":"another.tsv"})],
            )
            .unwrap()
            .unwrap();
        merged.merge(&plans).unwrap();
        assert!(merged.payload(&config).is_err());
        assert!(plans.payload(&config).is_ok());
        let mut changed = fixture.config();
        changed.max_file_bytes += 1;
        let other =
            DictionaryBindings::open(BTreeMap::from([("dictionary".into(), changed)])).unwrap();
        assert_ne!(
            plans.identity,
            other
                .plans(
                    &[("dictionary.read".into(), "dictionary".into())],
                    &[config]
                )
                .unwrap()
                .unwrap()
                .identity
        );
    }
}
