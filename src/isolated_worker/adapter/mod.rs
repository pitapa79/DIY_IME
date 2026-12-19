//! Host-owned validated Wasm composition for v3. No default registry/GUI activation.
mod code_cache;
mod installed_code;
pub(in crate::isolated_worker) use installed_code::{
    FILE_NAME as INSTALLED_CODE_FILE, write as write_installed_code,
};
mod dictionary;
mod gate;
mod inference;
#[cfg(all(feature = "resource-integration-probe", target_arch = "x86_64"))]
pub mod integration_probe;
mod network;
mod profile_pool;
mod retained;
pub(in crate::isolated_worker) use retained::{Owner as RetainedOwner, S1Pool};
mod s1;
pub(in crate::isolated_worker) mod shared_index;
pub(in crate::isolated_worker) use s1::{
    S1Capability, S1Record, S1Refusal, qualify_plan as s1_qualify_plan,
};
mod prepared;
mod ranges;
#[cfg(test)]
mod resource_sdk_tests;
#[cfg(test)]
mod retained_driver_tests;
#[cfg(test)]
mod retained_tests;
mod runtime_store;
pub(in crate::isolated_worker) use inference::InferencePlans;
pub use inference::{
    InferenceBindingConfig, InferenceConfiguration, InferenceHostConfiguration, InferenceHostPaths,
    InferenceLimits, InferenceProvider, InferenceUseDescription,
};
pub(in crate::isolated_worker) use network::NetworkPlans;
pub use network::{NetworkConfiguration, NetworkLimits, NetworkProvider, NetworkUseDescription};
pub(in crate::isolated_worker) use prepared::ArtifactCapture;
pub(in crate::isolated_worker) use prepared::{DictionaryCompanions, DictionaryProfile};
pub use prepared::{PreparationIdentity, PreparationLimits, PreparationSources, PreparedArtifact};
pub use ranges::{
    ResourceRangeDescription, ResourceRangeLimits, ResourceRangeRequest, ResourceRangeSession,
};
mod wire;
pub(in crate::isolated_worker) use dictionary::reference as dictionary_reference;
pub(in crate::isolated_worker) use wire::unique_json;
pub(in crate::isolated_worker) fn retained_reply(
    bytes: &[u8],
) -> Result<Result<Value, crate::node::CoreError>, crate::node::CoreError> {
    match wire::reply(bytes) {
        Ok(data) => Ok(Ok(data)),
        Err(error) if wire::is_error_reply(bytes) => Ok(Err(error)),
        Err(error) => Err(error),
    }
}
use super::{Cache, EndReason, ExitReceipt, Job, Outcome, Profile, RunControl};
use crate::{
    execution_control::{
        CancellationToken, CompletionPermit, DecimalId, DeferredNode, HostTracePhase,
        OwnedInvocation, SessionEpoch,
    },
    node::{CoreError, NodeDefinition, Registry},
};
pub(in crate::isolated_worker) use dictionary::{DictionaryBatch, DictionaryPlans};
pub use dictionary::{DictionaryBindingConfig, DictionaryBindings, ResourceDescription};
pub use gate::{ExecutionGate, GrantTarget, GuardedController};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

const DLL_HASH: &str = "fa7fdafc1dcb98ff20acd6ea480f305b90b7a8f518cb35110904ef345517e4ef";

#[derive(Clone, Default, PartialEq, Eq)]
pub struct WorkerPolicy {
    pub process_memory_bytes: Option<usize>,
    pub wasm_memory_bytes: Option<u64>,
    pub fuel_per_call: Option<u64>,
    pub walltime: Option<Duration>,
    pub termination_grace: Duration,
}
impl WorkerPolicy {
    pub(in crate::isolated_worker) fn supports_range_pipeline(&self) -> bool {
        self.fuel_per_call
            .is_some_and(|v| (1..=5_000_000_000).contains(&v))
            && self
                .wasm_memory_bytes
                .is_some_and(|v| (1..=128 * 1024 * 1024).contains(&v))
            && self
                .walltime
                .is_some_and(|v| !v.is_zero() && v <= Duration::from_secs(30))
            && self.termination_grace <= Duration::from_secs(5)
    }

    pub fn bounded_probe() -> Self {
        Self {
            process_memory_bytes: Some(512 * 1024 * 1024),
            wasm_memory_bytes: Some(128 * 1024 * 1024),
            fuel_per_call: Some(50_000_000),
            walltime: Some(Duration::from_secs(30)),
            termination_grace: Duration::from_secs(5),
        }
    }
}
/// Host-only aggregate timing diagnostics. No input, paths, Node identities or run keys.
#[derive(Default)]
struct TimingCounters {
    calls: AtomicU64,
    staging: AtomicU64,
    process: AtomicU64,
    cleanup: AtomicU64,
}
#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerTimings {
    pub settled_calls: u64,
    pub staging_micros: u64,
    pub process_micros: u64,
    pub cleanup_micros: u64,
}
fn elapsed_micros(start: std::time::Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}
// Share both captured allocations across modules without copying the bytes
// into a second allocation for each Arc slice.
struct RuntimeAssets {
    worker: Box<[u8]>,
    dll: Box<[u8]>,
}

#[derive(Clone, Copy, Default)]
pub(in crate::isolated_worker) enum VerificationMode {
    #[default]
    Standard,
    SessionJit,
}
struct Image {
    session_wasm: Option<String>,
    profile_pool: Option<Arc<profile_pool::ProfilePool>>,
    workspace: PathBuf,
    assets: Arc<RuntimeAssets>,
    module: Arc<[u8]>,
    identity: String,
    policy: WorkerPolicy,
    requests: AtomicU64,
    activity: Arc<AtomicU64>,
    timings: Arc<TimingCounters>,
    runtime_files: Arc<std::sync::Mutex<Option<Arc<CodeFiles>>>>,
    module_files: std::sync::Mutex<Option<Arc<CodeFiles>>>,
    code_budget: Arc<CodeBudget>,
    /// This module's compiled official code (#291: one entry per pinned
    /// official module, shared by every artifact of that module in the Host).
    compiled: Option<Arc<std::sync::Mutex<CompiledState>>>,
    compiled_modules: Option<Arc<CompiledModules>>,
    /// Optional cross-process copy of the official compiled module (#233).
    code_cache: Option<Arc<code_cache::PersistentCodeCache>>,
    /// Official compiled module placed by the installer in a protected location.
    installed_code: Option<Arc<installed_code::InstalledCode>>,
}
struct CompiledAsset {
    files: Arc<CodeFiles>,
    len: usize,
    digest: String,
}
/// Compiled states by module SHA-256. Only pinned official modules get an
/// entry, so the map is bounded by the pinned set.
type CompiledModules =
    std::sync::Mutex<std::collections::BTreeMap<String, Arc<std::sync::Mutex<CompiledState>>>>;
enum CompiledState {
    Pending,
    Ready(CompiledAsset),
    Unavailable,
}
/// The shared compiled state of a pinned official module; `None` otherwise.
fn compiled_state(
    modules: &CompiledModules,
    identity: &str,
) -> Option<Arc<std::sync::Mutex<CompiledState>>> {
    let module = identity.rsplit(':').next()?;
    if !super::package::is_official_module(module) {
        return None;
    }
    Some(
        modules
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(module.to_owned())
            .or_insert_with(|| Arc::new(std::sync::Mutex::new(CompiledState::Pending)))
            .clone(),
    )
}
enum WorkerImage {
    Jit,
    Compile,
    CompileSession,
    JitBatch(String),
    CompilePair(Arc<CodeFiles>, usize),
    Reuse(Arc<CodeFiles>, usize, String),
    /// The same compiled code, for a framed batch of independent requests.
    Batch(Arc<CodeFiles>, usize, String),
}
enum WorkerRequest {
    Immediate(Vec<u8>),
    Jit(Box<dyn FnOnce() -> Result<super::pipe::JitDelivery, String> + Send>),
}

fn compiler_reply(reply: &[u8], hashes: &[String; 2]) -> Option<[Vec<u8>; 2]> {
    let [a, first, b, second]: [Vec<u8>; 4] = super::batch_wire::decode(reply, Some(4))
        .ok()?
        .try_into()
        .ok()?;
    (a == hashes[0].as_bytes() && b == hashes[1].as_bytes()).then_some([first, second])
}

/// Paths are chosen by trusted Host installation code, never package/Node fields.
/// All executable bytes are captured before validation, preventing later path replacement.
#[derive(Clone)]
pub struct WasmArtifact(Arc<Image>);
/// Observation only. Does not retain code/resources or establish OS exit.
pub(in crate::isolated_worker) struct ProcessActivity(std::sync::Weak<Image>);
impl ProcessActivity {
    pub(in crate::isolated_worker) fn is_live(&self) -> bool {
        self.0.strong_count() != 0
    }
    pub(in crate::isolated_worker) fn count(&self) -> u64 {
        self.0
            .upgrade()
            .map_or(0, |image| image.activity.load(Ordering::Acquire))
    }
}
fn fail(code: &str, message: &str) -> CoreError {
    CoreError::new(code, message)
}
pub(super) fn sha256(bytes: &[u8]) -> Result<String, CoreError> {
    use windows_sys::Win32::Security::Cryptography::*;
    struct Algorithm(BCRYPT_ALG_HANDLE);
    impl Drop for Algorithm {
        fn drop(&mut self) {
            unsafe {
                BCryptCloseAlgorithmProvider(self.0, 0);
            }
        }
    }
    let mut algorithm = std::ptr::null_mut();
    let name = super::wide(std::ffi::OsStr::new("SHA256"));
    if unsafe { BCryptOpenAlgorithmProvider(&mut algorithm, name.as_ptr(), std::ptr::null(), 0) }
        < 0
    {
        return Err(fail("worker-identity", "SHA256 provider unavailable"));
    }
    let algorithm = Algorithm(algorithm);
    let mut output = [0u8; 32];
    let length = u32::try_from(bytes.len())
        .map_err(|_| fail("worker-identity", "asset exceeds digest input limit"))?;
    if unsafe {
        BCryptHash(
            algorithm.0,
            std::ptr::null(),
            0,
            bytes.as_ptr(),
            length,
            output.as_mut_ptr(),
            32,
        )
    } < 0
    {
        return Err(fail("worker-identity", "asset digest failed"));
    }
    Ok(output.iter().map(|b| format!("{b:02x}")).collect())
}
fn asset(path: &Path, limit: usize) -> Result<Box<[u8]>, CoreError> {
    let file =
        std::fs::File::open(path).map_err(|_| fail("worker-asset", "Host asset unavailable"))?;
    // The length is only a reservation hint. Keep reading through EOF or
    // the first excess byte even if the file changes after metadata().
    let capacity = file
        .metadata()
        .ok()
        .filter(|m| m.len() <= limit as u64)
        .map_or(0, |m| m.len() as usize);
    let mut bytes = Vec::with_capacity(capacity);
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| fail("worker-asset", "Host asset read failed"))?;
    if bytes.len() > limit {
        return Err(fail("worker-asset", "Host asset exceeds load limit"));
    }
    Ok(bytes.into_boxed_slice())
}
fn settle(mut outcome: Outcome<'_>) -> Option<ExitReceipt> {
    loop {
        match outcome {
            Outcome::CancelledBeforeStart => return None,
            Outcome::Exited(receipt) => return Some(receipt),
            Outcome::Unconfirmed(owner) => {
                outcome = owner.retry(Duration::from_millis(100));
            }
        }
    }
}
struct ScopedCache(Cache);
impl std::ops::Deref for ScopedCache {
    type Target = Cache;
    fn deref(&self) -> &Cache {
        &self.0
    }
}
impl Drop for ScopedCache {
    fn drop(&mut self) {
        let _ = cleanup(&self.0);
    }
}
/// Host-factory-wide bound for retained immutable code files, including all package images.
struct CodeBudget {
    used: AtomicU64,
    limit: u64,
}
impl Default for CodeBudget {
    fn default() -> Self {
        Self {
            used: AtomicU64::new(0),
            limit: 512 * 1024 * 1024,
        }
    }
}
struct CodeReservation {
    budget: Arc<CodeBudget>,
    bytes: u64,
}
impl CodeBudget {
    fn reserve(self: &Arc<Self>, bytes: u64) -> Result<CodeReservation, CoreError> {
        self.used
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |old| {
                old.checked_add(bytes).filter(|new| *new <= self.limit)
            })
            .map_err(|_| fail("worker-asset", "immutable code storage limit exceeded"))?;
        Ok(CodeReservation {
            budget: self.clone(),
            bytes,
        })
    }
}
impl Drop for CodeReservation {
    fn drop(&mut self) {
        self.budget.used.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}
/// Captured immutable code only; every invocation still has a fresh process and profile.
struct CodeFiles {
    reservation: Option<CodeReservation>,
    locks: Vec<std::fs::File>,
    cache: CodeDirectory,
    healthy: std::sync::Mutex<bool>,
    /// Set for a shared runtime store version (#237), whose objects' DACLs
    /// other Hosts also edit.
    store: Option<runtime_store::RuntimeStore>,
}
/// A Host's private cache, removed with it, or a shared runtime store version.
enum CodeDirectory {
    Private(ScopedCache),
    Shared(Cache),
}
impl std::ops::Deref for CodeDirectory {
    type Target = Cache;
    fn deref(&self) -> &Cache {
        match self {
            Self::Private(cache) => cache,
            Self::Shared(cache) => cache,
        }
    }
}
impl CodeFiles {
    fn new(
        workspace: &Path,
        assets: &[(&str, &[u8])],
        budget: &Arc<CodeBudget>,
    ) -> Result<Self, CoreError> {
        Self::create(workspace, assets, budget)
    }

    /// Uses the runtime store's already written (and scanned) copies instead
    /// of writing new files. Any failure, including content that differs from
    /// `assets`, falls back to private copies.
    fn shared(
        workspace: &Path,
        assets: &[(&str, &[u8], &str)],
        budget: &Arc<CodeBudget>,
    ) -> Result<Self, CoreError> {
        let plain: Vec<(&str, &[u8])> = assets.iter().map(|(n, b, _)| (*n, *b)).collect();
        Self::from_store(workspace, assets, budget)
            .or_else(|_| Self::new(workspace, &plain, budget))
    }

    fn from_store(
        workspace: &Path,
        assets: &[(&str, &[u8], &str)],
        budget: &Arc<CodeBudget>,
    ) -> Result<Self, CoreError> {
        let size = assets.iter().map(|(_, b, _)| b.len() as u64).sum();
        let reservation = budget.reserve(size)?;
        let store = runtime_store::RuntimeStore::open(workspace)?;
        let (root, locks) = store.version(assets)?;
        // Used only if, now that nothing can write or delete them, the files
        // are exactly this Host's captured copies.
        if !locks
            .iter()
            .zip(assets)
            .all(|(lock, (_, bytes, _))| runtime_store::matches(lock, bytes))
        {
            drop(locks);
            store.discard(&root);
            return Err(fail("worker-asset", "runtime store content mismatch"));
        }
        Ok(Self {
            reservation: Some(reservation),
            locks,
            cache: CodeDirectory::Shared(Cache { root }),
            healthy: std::sync::Mutex::new(true),
            store: Some(store),
        })
    }

    fn create(
        workspace: &Path,
        assets: &[(&str, &[u8])],
        budget: &Arc<CodeBudget>,
    ) -> Result<Self, CoreError> {
        let bytes = assets
            .iter()
            .try_fold(0u64, |total, (_, bytes)| {
                total.checked_add(bytes.len() as u64)
            })
            .ok_or_else(|| fail("worker-asset", "code size overflow"))?;
        let reservation = budget.reserve(bytes)?;
        // Own the reservation together with the directory before the first write,
        // so partial construction has the same cleanup/accounting as a live cache.
        let mut files = Self {
            reservation: Some(reservation),
            locks: Vec::new(),
            cache: CodeDirectory::Private(ScopedCache(
                Cache::for_code(workspace)
                    .map_err(|_| fail("worker-asset", "runtime cache unavailable"))?,
            )),
            healthy: std::sync::Mutex::new(true),
            store: None,
        };
        for (name, bytes) in assets {
            files
                .cache
                .write(name, bytes)
                .map_err(|_| fail("worker-asset", "code snapshot unavailable"))?;
        }
        // Deny write/delete sharing until every actual invocation has ended.
        use std::os::windows::fs::OpenOptionsExt;
        for (name, _) in assets {
            files.locks.push(
                std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
                    .open(files.cache.path().join(name))
                    .map_err(|_| fail("worker-asset", "code snapshot lock unavailable"))?,
            );
        }
        Ok(files)
    }
    fn lease<'a>(&'a self, profile: &'a Profile) -> Result<CodeLease<'a>, CoreError> {
        let mut healthy = self
            .healthy
            .lock()
            .map_err(|_| fail("worker-asset", "code permission state unavailable"))?;
        if !*healthy {
            return Err(fail(
                "worker-asset",
                "runtime snapshot permissions unavailable",
            ));
        }
        let _shared = self.store.as_ref().map(|s| s.lock()).transpose()?;
        if self.cache.allow_read_execute(profile).is_err() {
            *healthy = false;
            return Err(fail(
                "worker-isolation",
                "runtime read permission unavailable",
            ));
        }
        Ok(CodeLease {
            files: self,
            profile,
            active: true,
        })
    }
}
impl Drop for CodeFiles {
    fn drop(&mut self) {
        self.locks.clear();
        // A shared version stays for the next Host start.
        if matches!(self.cache, CodeDirectory::Private(_)) && cleanup(&self.cache).is_err() {
            // Keep failed cleanup charged for the rest of this Host lifetime.
            // Files are immutable code only; never recursively remove unknown entries.
            if let Some(reservation) = self.reservation.take() {
                std::mem::forget(reservation);
            }
        }
    }
}
struct CodeLease<'a> {
    files: &'a CodeFiles,
    profile: &'a Profile,
    active: bool,
}
impl CodeLease<'_> {
    fn release(&mut self) -> Result<(), CoreError> {
        if !self.active {
            return Ok(());
        }
        let mut healthy = self
            .files
            .healthy
            .lock()
            .map_err(|_| fail("worker-cleanup", "code permission state unavailable"))?;
        let _shared = self.files.store.as_ref().map(|s| s.lock()).transpose()?;
        if self.files.cache.revoke_read_execute(self.profile).is_err() {
            *healthy = false;
            return Err(fail(
                "worker-cleanup",
                "runtime read permission cleanup failed",
            ));
        }
        self.active = false;
        Ok(())
    }
}
impl Drop for CodeLease<'_> {
    fn drop(&mut self) {
        let _ = self.release();
    }
}
pub(super) fn remove_asset(path: &Path) -> Result<(), CoreError> {
    // A signalled process handle does not prevent another Windows service
    // temporarily opening the exited image without FILE_SHARE_DELETE.
    for attempt in 0..31 {
        match std::fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) if attempt < 30 && matches!(error.raw_os_error(), Some(5 | 32 | 33)) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                return Err(fail(
                    "worker-cleanup",
                    &format!(
                        "asset cleanup failed (OS {})",
                        error.raw_os_error().unwrap_or(-1)
                    ),
                ));
            }
        }
    }
    unreachable!()
}
const PAIR_FILE: &str = "pair.bin";
/// Every asset name a private Worker cache can hold.
const CACHE_ASSETS: [&str; 5] = [
    "worker.exe",
    "wasmtime.dll",
    "node.wasm",
    "node.cwasm",
    PAIR_FILE,
];
/// A private cache older than this, and not held open, belongs to an ended Host.
const STALE_CACHE_AGE: Duration = Duration::from_secs(60);

/// Removes private Worker caches that ended Hosts left in `workspace` (#239).
///
/// A live Host keeps every file of its caches open without delete sharing,
/// so its caches cannot be removed: each file is tried once, without waiting.
/// Only directories named like a cache, holding only regular files with the
/// known asset names, are touched; links are never followed.
fn sweep_stale_caches(workspace: &Path, minimum_age: Duration) -> usize {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    let plain = |m: &std::fs::Metadata| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0;
    let Ok(root) = std::fs::canonicalize(workspace.join("target/appcontainer-probes")) else {
        return 0;
    };
    if !root.starts_with(workspace) {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(&root) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let old = metadata
            .created()
            .ok()
            .and_then(|created| created.elapsed().ok())
            .is_some_and(|age| age >= minimum_age);
        if !old
            || !metadata.is_dir()
            || !plain(&metadata)
            || !entry
                .file_name()
                .to_string_lossy()
                .starts_with("DIYIME2.Worker.")
        {
            continue;
        }
        let Ok(files) =
            std::fs::read_dir(&path).and_then(|files| files.collect::<Result<Vec<_>, _>>())
        else {
            continue;
        };
        let known = files.iter().all(|file| {
            CACHE_ASSETS.iter().any(|name| file.file_name() == *name)
                && std::fs::symlink_metadata(file.path()).is_ok_and(|m| m.is_file() && plain(&m))
        });
        if !known {
            continue;
        }
        if files
            .iter()
            .all(|file| std::fs::remove_file(file.path()).is_ok())
            && std::fs::remove_dir(&path).is_ok()
        {
            removed += 1;
        }
    }
    removed
}

fn cleanup(cache: &Cache) -> Result<(), CoreError> {
    use std::os::windows::fs::MetadataExt;
    // This newly created directory is already canonicalized within the chosen Host workspace.
    // Delete fixed regular assets only; never recursive-delete or follow a new link.
    let root = cache.path();
    let metadata = match std::fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(fail("worker-cleanup", "cache metadata unavailable")),
    };
    if metadata.file_attributes()
        & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
        != 0
        || metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || !root
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("DIYIME2.Worker."))
    {
        return Err(fail("worker-cleanup", "unexpected cache identity"));
    }
    let entries: Vec<_> = std::fs::read_dir(root)
        .map_err(|_| fail("worker-cleanup", "cache unavailable"))?
        .collect::<Result<_, _>>()
        .map_err(|_| fail("worker-cleanup", "cache enumeration failed"))?;
    for entry in &entries {
        if !CACHE_ASSETS.iter().any(|n| entry.file_name() == *n)
            || !entry.metadata().is_ok_and(|m| {
                m.is_file()
                    && m.file_attributes()
                        & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
                        == 0
            })
            || !entry
                .file_type()
                .is_ok_and(|m| m.is_file() && !m.is_symlink())
        {
            return Err(fail("worker-cleanup", "unexpected cache asset type/name"));
        }
    }
    for entry in entries {
        remove_asset(&entry.path())?;
    }
    std::fs::remove_dir(root).map_err(|_| fail("worker-cleanup", "cache cleanup failed"))
}
impl WasmArtifact {
    pub fn capture(
        workspace: &Path,
        worker: &Path,
        runtime_dll: &Path,
        module: Vec<u8>,
        policy: WorkerPolicy,
    ) -> Result<Self, CoreError> {
        Self::capture_assets(
            workspace,
            // Trusted Host executables can include debug symbols during verification.
            || asset(worker, 128 * 1024 * 1024),
            || asset(runtime_dll, 256 * 1024 * 1024),
            module,
            policy,
        )
    }

    fn capture_assets(
        workspace: &Path,
        worker: impl FnOnce() -> Result<Box<[u8]>, CoreError>,
        dll: impl FnOnce() -> Result<Box<[u8]>, CoreError>,
        module: Vec<u8>,
        policy: WorkerPolicy,
    ) -> Result<Self, CoreError> {
        if !module.starts_with(b"\0asm\x01\0\0\0") {
            return Err(fail("worker-module", "binary Wasm v1 required"));
        }
        if policy.fuel_per_call == Some(0)
            || policy
                .wasm_memory_bytes
                .is_some_and(|n| n == 0 || n > i64::MAX as u64)
        {
            return Err(fail("worker-policy", "invalid runtime resource policy"));
        }
        let workspace = std::fs::canonicalize(workspace)
            .map_err(|_| fail("worker-asset", "Host cache workspace unavailable"))?;
        // Once per Host process, off the startup path (#239). Unit tests keep
        // unlocked fixture caches in the shared crate workspace, so they call
        // the sweep directly instead.
        #[cfg(not(test))]
        static SWEEP: std::sync::Once = std::sync::Once::new();
        #[cfg(not(test))]
        SWEEP.call_once(|| {
            let workspace = workspace.clone();
            let _ = std::thread::Builder::new()
                .name("diyime-cache-sweep".into())
                .spawn(move || sweep_stale_caches(&workspace, STALE_CACHE_AGE));
        });
        let worker = worker()?;
        // Hash the immutable Worker bytes while loading and verifying the DLL.
        // Keep the reads ordered and join even on a DLL error. If the OS cannot
        // create a helper, compute exactly the same digest on this thread.
        let (dll, worker_hash) = std::thread::scope(|scope| {
            let hash = std::thread::Builder::new()
                .name("diyime-worker-digest".into())
                .spawn_scoped(scope, || sha256(&worker));
            let dll = dll()?;
            if sha256(&dll)? != DLL_HASH {
                return Err(fail(
                    "worker-identity",
                    "runtime does not match the pinned official DLL",
                ));
            }
            let digest = match hash {
                Ok(handle) => handle
                    .join()
                    .map_err(|_| fail("worker-identity", "Worker digest thread failed"))??,
                Err(_) => sha256(&worker)?,
            };
            Ok((dll, digest))
        })?;
        let identity = format!("{worker_hash}:{DLL_HASH}:{}", sha256(&module)?);
        Ok(Self(Arc::new(Image {
            session_wasm: None,
            profile_pool: None,
            workspace,
            assets: Arc::new(RuntimeAssets { worker, dll }),
            module: Arc::from(module),
            identity,
            policy,
            requests: AtomicU64::new(0),
            activity: Arc::new(AtomicU64::new(0)),
            timings: Arc::new(TimingCounters::default()),
            code_budget: Arc::new(CodeBudget::default()),
            runtime_files: Arc::new(std::sync::Mutex::new(None)),
            module_files: std::sync::Mutex::new(None),
            compiled: None,
            compiled_modules: None,
            code_cache: None,
            installed_code: None,
        })))
    }
    pub(super) fn enable_profile_preparation(mut self, physical_slots: u64) -> Self {
        Arc::get_mut(&mut self.0)
            .expect("new Host runtime")
            .profile_pool = profile_pool::ProfilePool::start(physical_slots).map(Arc::new);
        self
    }
    /// Opt-in (#233): reuse the official compiled module across Host processes.
    pub(super) fn enable_persistent_code_cache(mut self, root: &Path) -> Result<Self, CoreError> {
        let cache = code_cache::PersistentCodeCache::open(root)?;
        Arc::get_mut(&mut self.0)
            .expect("new Host runtime")
            .code_cache = Some(Arc::new(cache));
        Ok(self)
    }
    /// Use an installer-placed official compiled module when, at load time,
    /// it is still protected from this process (see `installed_code`).
    pub(super) fn enable_installed_code(mut self, path: PathBuf) -> Self {
        Arc::get_mut(&mut self.0)
            .expect("new Host runtime")
            .installed_code = Some(Arc::new(installed_code::InstalledCode::new(path)));
        self
    }
    /// Installer/preparation step: compile this pinned official module once
    /// in a compile-only Worker, for `write_installed_code`.
    pub(super) fn compile_installed_code(
        &self,
        cancel: &CancellationToken,
    ) -> Result<(String, Vec<u8>), CoreError> {
        if !self.official_module()
            || self.0.policy.fuel_per_call != Some(50_000_000)
            || self.0.policy.wasm_memory_bytes != Some(128 * 1024 * 1024)
        {
            return Err(fail(
                "installed-code",
                "only the pinned official module under the fixed policy",
            ));
        }
        let bytes = self.call_worker(
            WorkerRequest::Immediate(Vec::new()),
            cancel.clone(),
            None,
            0,
            WorkerImage::Compile,
        )?;
        Ok((self.official_cache_identity(), bytes))
    }
    /// The captured module is one of the pinned official modules (#291).
    fn official_module(&self) -> bool {
        self.0
            .identity
            .rsplit(':')
            .next()
            .is_some_and(super::package::is_official_module)
    }
    fn official_cache_identity(&self) -> String {
        format!(
            "{}|fuel={:?}|wasm={:?}|cache-v1",
            self.0.identity, self.0.policy.fuel_per_call, self.0.policy.wasm_memory_bytes
        )
    }
    pub(super) fn enable_official_compilation(mut self) -> Self {
        if !cfg!(feature = "compiled-module-jit-baseline") {
            let modules = Arc::new(CompiledModules::default());
            let compiled = compiled_state(&modules, &self.0.identity);
            let image = Arc::get_mut(&mut self.0).expect("new Host runtime");
            image.compiled = compiled;
            image.compiled_modules = Some(modules);
        }
        self
    }
    /// Reuse the captured Host Worker/DLL bytes for another package module.
    pub fn with_module(&self, module: Vec<u8>, policy: WorkerPolicy) -> Result<Self, CoreError> {
        self.verification_module(module, policy, VerificationMode::Standard)
    }
    pub(in crate::isolated_worker) fn verification_module(
        &self,
        module: Vec<u8>,
        policy: WorkerPolicy,
        mode: VerificationMode,
    ) -> Result<Self, CoreError> {
        if !module.starts_with(b"\0asm\x01\0\0\0") {
            return Err(fail("worker-module", "binary Wasm v1 required"));
        }
        if policy.process_memory_bytes == Some(0)
            || policy.fuel_per_call == Some(0)
            || policy
                .wasm_memory_bytes
                .is_some_and(|n| n == 0 || n > i64::MAX as u64)
        {
            return Err(fail("worker-policy", "invalid runtime resource policy"));
        }
        let worker_hash = self
            .0
            .identity
            .split(':')
            .next()
            .expect("captured identity");
        let digest = sha256(&module)?;
        let identity = format!("{worker_hash}:{DLL_HASH}:{digest}");
        let session_wasm = match mode {
            VerificationMode::Standard => None,
            VerificationMode::SessionJit if super::runtime::session_module(&digest) => Some(digest),
            VerificationMode::SessionJit => {
                return Err(fail("worker-module", "expected pinned session Wasm"));
            }
        };
        let compiled = self
            .0
            .compiled_modules
            .as_ref()
            .and_then(|modules| compiled_state(modules, &identity));
        Ok(Self(Arc::new(Image {
            session_wasm,
            profile_pool: self.0.profile_pool.clone(),
            workspace: self.0.workspace.clone(),
            assets: self.0.assets.clone(),
            module: Arc::from(module),
            identity,
            policy,
            requests: AtomicU64::new(0),
            activity: Arc::new(AtomicU64::new(0)),
            timings: Arc::new(TimingCounters::default()),
            code_budget: self.0.code_budget.clone(),
            runtime_files: self.0.runtime_files.clone(),
            module_files: std::sync::Mutex::new(None),
            compiled,
            compiled_modules: self.0.compiled_modules.clone(),
            code_cache: self.0.code_cache.clone(),
            installed_code: self.0.installed_code.clone(),
        })))
    }
    pub fn identity(&self) -> &str {
        &self.0.identity
    }
    pub fn active_processes(&self) -> u64 {
        self.0.activity.load(Ordering::Acquire)
    }
    /// Diagnostics only: these counters never release a slot or grant authority.
    pub fn timings(&self) -> WorkerTimings {
        WorkerTimings {
            settled_calls: self.0.timings.calls.load(Ordering::Acquire),
            staging_micros: self.0.timings.staging.load(Ordering::Acquire),
            process_micros: self.0.timings.process.load(Ordering::Acquire),
            cleanup_micros: self.0.timings.cleanup.load(Ordering::Acquire),
        }
    }
    pub fn request_count(&self) -> u64 {
        self.0.requests.load(Ordering::Acquire)
    }
    fn call(&self, request: &Value, cancel: CancellationToken) -> Result<Vec<u8>, CoreError> {
        self.call_traced(request, cancel, None, 0, None)
    }

    /// Independent requests in one isolated Worker on the compiled official
    /// code, each in a fresh Store (#248). `None` when this image has no
    /// compiled code or the batch exceeds the bounds: call one by one.
    fn call_batch(
        &self,
        requests: &[Value],
        cancel: CancellationToken,
    ) -> Result<Option<Vec<Vec<u8>>>, CoreError> {
        if cancel.is_cancelled() {
            return Err(fail("worker-cancelled", "Worker was not started"));
        }
        let items = requests
            .iter()
            .map(serde_json::to_vec)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| fail("worker-request", "request serialization failed"))?;
        let Ok(frame) = super::batch_wire::encode(&items) else {
            return Ok(None);
        };
        let image = if let Some(digest) = &self.0.session_wasm {
            WorkerImage::JitBatch(digest.clone())
        } else if let WorkerImage::Reuse(files, len, digest) = self.worker_image(&cancel) {
            WorkerImage::Batch(files, len, digest)
        } else {
            return Ok(None);
        };
        self.0
            .requests
            .fetch_add(items.len() as u64, Ordering::AcqRel);
        let output = self.call_worker(WorkerRequest::Immediate(frame), cancel, None, 0, image)?;
        super::batch_wire::decode(&output, Some(items.len()))
            .map(Some)
            .map_err(|_| fail("worker-reply", "invalid batch reply"))
    }

    fn runtime_code_files(&self) -> Result<Arc<CodeFiles>, CoreError> {
        let mut captured = self
            .0
            .runtime_files
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if captured.is_none() {
            let worker_hash = self.0.identity.split(':').next().unwrap_or_default();
            *captured = Some(Arc::new(CodeFiles::shared(
                &self.0.workspace,
                &[
                    ("worker.exe", &self.0.assets.worker, worker_hash),
                    ("wasmtime.dll", &self.0.assets.dll, DLL_HASH),
                ],
                &self.0.code_budget,
            )?));
        }
        Ok(captured.as_ref().expect("captured runtime").clone())
    }

    /// Code for a retained Worker slot: the official native code when this
    /// Host already compiled it for the same module and policy, otherwise the
    /// Wasm module. Never compiles; a retained start must not wait for it.
    /// Returns the files, the file name and the slot's length argument.
    fn retained_code(&self) -> Result<(Arc<CodeFiles>, &'static str, String), CoreError> {
        let official = self.official_module()
            && self.0.policy.fuel_per_call == Some(50_000_000)
            && self.0.policy.wasm_memory_bytes == Some(128 * 1024 * 1024);
        if official
            && let Some(compiled) = &self.0.compiled
            && let Ok(captured) = compiled.try_lock()
            && let CompiledState::Ready(artifact) = &*captured
        {
            return Ok((
                artifact.files.clone(),
                "node.cwasm",
                format!("{}@{}", artifact.len, artifact.digest),
            ));
        }
        Ok((
            self.module_code_files()?,
            "node.wasm",
            match &self.0.session_wasm {
                Some(hash) => format!("{}@wasm:{hash}", self.0.module.len()),
                None => self.0.module.len().to_string(),
            },
        ))
    }

    fn module_code_files(&self) -> Result<Arc<CodeFiles>, CoreError> {
        let mut captured = self
            .0
            .module_files
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if captured.is_none() {
            *captured = Some(Arc::new(CodeFiles::new(
                &self.0.workspace,
                &[("node.wasm", &self.0.module)],
                &self.0.code_budget,
            )?));
        }
        Ok(captured.as_ref().expect("captured module").clone())
    }
    fn call_traced(
        &self,
        request: &Value,
        cancel: CancellationToken,
        invocation: Option<&OwnedInvocation>,
        instance: u32,
        delivery: Option<super::pipe::JitDeliveryCheck>,
    ) -> Result<Vec<u8>, CoreError> {
        if cancel.is_cancelled() {
            return Err(fail("worker-cancelled", "Worker was not started"));
        }
        let bytes = serde_json::to_vec(request)
            .map_err(|_| fail("worker-request", "request serialization failed"))?;
        if bytes.len() > 8 * 1024 * 1024 {
            return Err(fail("worker-request", "request exceeds guest wire limit"));
        }
        self.0.requests.fetch_add(1, Ordering::AcqRel);
        let image = self.worker_image(&cancel);
        let request = if matches!(image, WorkerImage::Jit) {
            WorkerRequest::Jit(Box::new(move || {
                Ok(super::pipe::JitDelivery {
                    bytes,
                    check: delivery,
                })
            }))
        } else {
            WorkerRequest::Immediate(bytes)
        };
        self.call_worker(request, cancel, invocation, instance, image)
    }

    fn worker_image(&self, cancel: &CancellationToken) -> WorkerImage {
        let Some(compiled) = &self.0.compiled else {
            return WorkerImage::Jit;
        };
        if !self.official_module()
            || self.0.policy.fuel_per_call != Some(50_000_000)
            || self.0.policy.wasm_memory_bytes != Some(128 * 1024 * 1024)
            || cancel.is_cancelled()
        {
            return WorkerImage::Jit;
        }
        // A different call preparing the asset does not hold up this call.
        let Ok(mut captured) = compiled.try_lock() else {
            return WorkerImage::Jit;
        };
        if matches!(*captured, CompiledState::Pending) {
            let prepared = self.compile_official_asset(cancel);
            if cancel.is_cancelled() {
                // Withdrawal must not disable compilation for a later caller.
                return WorkerImage::Jit;
            }
            *captured = prepared.map_or(CompiledState::Unavailable, CompiledState::Ready);
        }
        if let CompiledState::Ready(artifact) = &*captured {
            WorkerImage::Reuse(
                artifact.files.clone(),
                artifact.len,
                artifact.digest.clone(),
            )
        } else {
            WorkerImage::Jit
        }
    }

    fn compile_official_asset(
        &self,
        cancel: &CancellationToken,
    ) -> Result<CompiledAsset, CoreError> {
        // Opt-in (#233): verified code from a previous Host for this exact
        // Worker, runtime, module and policy. Any miss compiles as before.
        let cache_identity = self.official_cache_identity();
        // An installer-placed protected file first, then the opt-in cache.
        let cached = self
            .0
            .installed_code
            .as_ref()
            .and_then(|installed| installed.load(&cache_identity))
            .or_else(|| {
                self.0
                    .code_cache
                    .as_ref()
                    .and_then(|cache| cache.load(&cache_identity))
            });
        let bytes = if let Some(bytes) = cached {
            bytes
        } else {
            // This process is compile-only and receives no guest input. A failed
            // preparation may fall back to JIT; guest execution is never retried.
            let bytes = self.call_worker(
                WorkerRequest::Immediate(Vec::new()),
                cancel.clone(),
                None,
                0,
                if self.0.code_cache.is_none() && self.0.installed_code.is_none() {
                    WorkerImage::CompileSession
                } else {
                    WorkerImage::Compile
                },
            )?;
            if let Some(cache) = &self.0.code_cache {
                cache.store(&cache_identity, &bytes);
            }
            bytes
        };
        self.stage_compiled(&bytes)
    }

    fn stage_compiled(&self, bytes: &[u8]) -> Result<CompiledAsset, CoreError> {
        let digest = sha256(bytes)?;
        let files = Arc::new(CodeFiles::new(
            &self.0.workspace,
            &[("node.cwasm", bytes)],
            &self.0.code_budget,
        )?);
        Ok(CompiledAsset {
            files,
            len: bytes.len(),
            digest,
        })
    }

    /// Best effort within one reserved verification lane. The ordinary path
    /// handles misses. No partial result can become visible to an execution.
    pub(super) fn prepare_session_pair(
        &self,
        a: &[u8],
        b: &[u8],
        cancel: &CancellationToken,
    ) -> Option<VerificationMode> {
        use super::batch_wire;
        let modules = self.0.compiled_modules.as_ref()?;
        if self.0.code_cache.is_some()
            || self.0.installed_code.is_some()
            || self.0.policy.fuel_per_call != Some(50_000_000)
            || self.0.policy.wasm_memory_bytes != Some(128 * 1024 * 1024)
            || a.len().max(b.len()) > 1024 * 1024
            || cancel.is_cancelled()
        {
            return None;
        }
        let hashes = [sha256(a).ok()?, sha256(b).ok()?];
        if !super::runtime::session_pair(&hashes[0], &hashes[1]) {
            return None;
        }
        let first = compiled_state(modules, &hashes[0])?;
        let second = compiled_state(modules, &hashes[1])?;
        let mut left = first.try_lock().ok()?;
        let mut right = second.try_lock().ok()?;
        if !matches!(*left, CompiledState::Pending) || !matches!(*right, CompiledState::Pending) {
            return None;
        }
        // Direct verification never publishes code returned by a guest.
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx") {
            return Some(VerificationMode::SessionJit);
        }
        let frame = batch_wire::encode(&[a.to_vec(), b.to_vec()]).ok()?;
        let files = CodeFiles::new(
            &self.0.workspace,
            &[(PAIR_FILE, &frame)],
            &self.0.code_budget,
        )
        .ok()?;
        let reply = self
            .call_worker(
                WorkerRequest::Immediate(Vec::new()),
                cancel.clone(),
                None,
                0,
                WorkerImage::CompilePair(Arc::new(files), frame.len()),
            )
            .ok()?;
        let [a, b] = compiler_reply(&reply, &hashes)?;
        if cancel.is_cancelled() {
            return None;
        }
        let first = self.stage_compiled(&a).ok()?;
        let second = self.stage_compiled(&b).ok()?;
        if cancel.is_cancelled() {
            return None;
        }
        *left = CompiledState::Ready(first);
        *right = CompiledState::Ready(second);
        Some(VerificationMode::Standard)
    }

    // Pool entries have never been granted access or used by a Worker.
    // Each invocation still owns and deletes its own AppContainer profile.
    fn fresh_profile(&self) -> Result<Profile, CoreError> {
        self.0
            .profile_pool
            .as_ref()
            .and_then(|pool| pool.take())
            .map(Ok)
            .unwrap_or_else(Profile::new)
            .map_err(|_| {
                fail(
                    "worker-isolation",
                    "AppContainer unavailable; refusing execution",
                )
            })
    }

    fn call_worker(
        &self,
        request: WorkerRequest,
        cancel: CancellationToken,
        invocation: Option<&OwnedInvocation>,
        instance: u32,
        image: WorkerImage,
    ) -> Result<Vec<u8>, CoreError> {
        if cancel.is_cancelled() {
            return Err(fail("worker-cancelled", "Worker was not started"));
        }
        let staging = invocation.map(|i| i.trace_host_phase(HostTracePhase::WorkerStaging));
        let started = std::time::Instant::now();
        let mut profile = self.fresh_profile()?;
        let runtime_files = self.runtime_code_files()?;
        let mut runtime_lease = runtime_files.lease(&profile)?;
        let exe = runtime_files.cache.path().join("worker.exe");
        let dll = runtime_files.cache.path().join("wasmtime.dll");
        if matches!(image, WorkerImage::Jit) != matches!(request, WorkerRequest::Jit(_)) {
            return Err(fail(
                "worker-request",
                "Worker image and request transport differ",
            ));
        }
        let (module_files, module_name, module_len, flag): (_, _, _, Option<String>) = match image {
            WorkerImage::Jit => (
                self.module_code_files()?,
                "node.wasm",
                self.0.module.len(),
                Some("--prepare-jit-v1".into()),
            ),
            WorkerImage::JitBatch(digest) => (
                self.module_code_files()?,
                "node.wasm",
                self.0.module.len(),
                Some(format!("--jit-official-batch={digest}")),
            ),
            WorkerImage::CompilePair(files, len) => (
                files,
                PAIR_FILE,
                len,
                Some("--compile-official-pair".into()),
            ),
            WorkerImage::Compile | WorkerImage::CompileSession => (
                self.module_code_files()?,
                "node.wasm",
                self.0.module.len(),
                Some(if matches!(image, WorkerImage::CompileSession) {
                    "--compile-official-session".into()
                } else {
                    "--compile-official".into()
                }),
            ),
            WorkerImage::Reuse(files, len, digest) => (
                files,
                "node.cwasm",
                len,
                Some(format!("--compiled-official={digest}")),
            ),
            WorkerImage::Batch(files, len, digest) => (
                files,
                "node.cwasm",
                len,
                Some(format!("--compiled-official-batch={digest}")),
            ),
        };
        let mut module_lease = module_files.lease(&profile)?;
        let module = module_files.cache.path().join(module_name);
        let job = Job::with_memory_limit(self.0.policy.process_memory_bytes)
            .map_err(|_| fail("worker-isolation", "Worker Job unavailable"))?;
        let option =
            |n: Option<u64>| OsString::from(n.map_or_else(|| "none".to_owned(), |n| n.to_string()));
        let args: Vec<_> = flag
            .into_iter()
            .map(OsString::from)
            .chain([
                dll.into_os_string(),
                module.into_os_string(),
                OsString::from(module_len.to_string()),
                option(self.0.policy.fuel_per_call),
                option(self.0.policy.wasm_memory_bytes),
            ])
            .collect();
        let control = RunControl {
            cancel,
            walltime: self.0.policy.walltime,
            termination_grace: self.0.policy.termination_grace,
        };
        let staged = elapsed_micros(started);
        drop(staging);
        let process = invocation.map(|i| i.trace_host_phase(HostTracePhase::WorkerProcess));
        let process_started = std::time::Instant::now();
        // settle retains any unconfirmed owner on this same execution thread.
        let detailed = invocation.is_some_and(OwnedInvocation::host_trace_is_detailed);
        let scope = super::pipe::WorkerScope::observed(
            &profile,
            &job,
            &runtime_files.cache,
            self.0.activity.clone(),
        );
        let (scope, bytes) = match request {
            WorkerRequest::Jit(request) => (
                scope.with_jit_delivery(request, control.cancel.clone()),
                Vec::new(),
            ),
            WorkerRequest::Immediate(bytes) => (scope, bytes),
        };
        let receipt = settle(
            super::pipe::execute_with_diagnostics(scope, &exe, &args, bytes, &control, detailed)
                .map_err(|_| fail("worker-start", "isolated Worker could not start"))?,
        );
        let process_time = elapsed_micros(process_started);
        drop(process);
        let _cleanup = invocation.map(|i| i.trace_host_phase(HostTracePhase::WorkerCleanup));
        if detailed && let (Some(invocation), Some(receipt)) = (invocation, &receipt) {
            match receipt
                .diagnostics()
                .and_then(|r| r.as_ref().ok())
                .and_then(|b| super::worker_trace::decode(b).ok())
            {
                Some(intervals) => {
                    for interval in intervals {
                        invocation.trace_worker_interval(
                            instance,
                            interval.phase,
                            Duration::from_micros(interval.start),
                            interval.end.map(Duration::from_micros),
                        );
                    }
                }
                None => invocation.trace_worker_diagnostics_lost(),
            }
        }
        let cleanup_started = std::time::Instant::now();
        drop(job);
        module_lease.release()?;
        drop(module_lease);
        runtime_lease.release()?;
        drop(runtime_lease);
        profile
            .delete()
            .map_err(|_| fail("worker-cleanup", "Worker profile cleanup failed"))?;
        self.0.timings.staging.fetch_add(staged, Ordering::AcqRel);
        self.0
            .timings
            .process
            .fetch_add(process_time, Ordering::AcqRel);
        self.0
            .timings
            .cleanup
            .fetch_add(elapsed_micros(cleanup_started), Ordering::AcqRel);
        self.0.timings.calls.fetch_add(1, Ordering::AcqRel);
        let receipt = receipt.ok_or_else(|| fail("worker-cancelled", "Worker was not started"))?;
        if receipt.reason() != EndReason::Exited
            || receipt.exit_code() != Some(0)
            || !receipt.input_delivered()
        {
            return Err(fail(
                "worker-failed",
                "isolated Worker did not complete successfully",
            ));
        }
        receipt
            .output()
            .map(<[u8]>::to_vec)
            .map_err(|_| fail("worker-reply", "Worker output unavailable or oversized"))
    }
    /// Blocking Host preparation: run on an owned preparation thread, before Core prepare.
    pub fn prepare(
        &self,
        kind: &str,
        version: u32,
        configs: Vec<Value>,
        gate: ExecutionGate,
        cancel: CancellationToken,
    ) -> Result<WasmNode, CoreError> {
        if crate::builtins::is_system_node_kind(kind) {
            return Err(fail(
                "worker-kind",
                "system Nodes cannot be registered from guest",
            ));
        }
        let described = wire::reply(&self.call(
            &wire::request(kind, version, json!({"method":"describe"})),
            cancel.clone(),
        )?)?;
        let definition: NodeDefinition = serde_json::from_value(described)
            .map_err(|_| fail("worker-definition", "invalid guest definition"))?;
        if definition.kind != kind || definition.version != version {
            return Err(fail("worker-definition", "guest identity mismatch"));
        }
        let mut approved = vec![definition.default_config.clone()];
        for config in configs {
            if !approved.contains(&config) {
                approved.push(config);
            }
        }
        for config in &approved {
            let validated = wire::reply(&self.call(
                &wire::request(kind, version, json!({"method":"validate","config":config})),
                cancel.clone(),
            )?)?;
            if validated != json!({"valid":true}) {
                return Err(fail(
                    "worker-definition",
                    "guest did not validate the exact config",
                ));
            }
        }
        let node = WasmNode {
            artifact: self.clone(),
            definition: Arc::new(definition),
            configs: Arc::new(approved),
            gate,
            package_identity: None,
            dictionary: None,
            prepared_dictionary: Arc::default(),
            network: None,
            inference: None,
            retained: retained::NodeLink::default(),
        };
        // Reuse Core's exact port/type/default validation, without invoking guest code here.
        let mut registry = Registry::new();
        registry.register_deferred(node.clone())?;
        Ok(node)
    }

    /// Blocking Host preparation of several Nodes on the same code (#248).
    ///
    /// One isolated Worker answers every describe and validate request of all
    /// items, each request in a fresh Store. Each item names the default
    /// configuration it expects the guest to describe (its manifest's), so
    /// that every request is known before the Worker starts; a guest that
    /// describes another default is rejected, so the validated configurations
    /// are exactly those [`Self::prepare`] would validate. `None` when the
    /// items do not share one compiled image: prepare them one by one.
    pub(in crate::isolated_worker) fn prepare_batch(
        items: Vec<BatchItem>,
        gate: ExecutionGate,
        cancel: CancellationToken,
    ) -> Result<Option<Vec<WasmNode>>, CoreError> {
        let Some(first) = items.first() else {
            return Ok(Some(Vec::new()));
        };
        if items.iter().any(|item| {
            item.artifact.0.identity != first.artifact.0.identity
                || item.artifact.0.policy != first.artifact.0.policy
        }) {
            return Ok(None);
        }
        let mut requests = Vec::new();
        let mut plans = Vec::with_capacity(items.len());
        for item in &items {
            if crate::builtins::is_system_node_kind(item.kind.as_str()) {
                return Err(fail(
                    "worker-kind",
                    "system Nodes cannot be registered from guest",
                ));
            }
            let mut approved = vec![item.default_config.clone()];
            for config in &item.configs {
                if !approved.contains(config) {
                    approved.push(config.clone());
                }
            }
            requests.push(wire::request(
                &item.kind,
                item.version,
                json!({"method":"describe"}),
            ));
            for config in &approved {
                requests.push(wire::request(
                    &item.kind,
                    item.version,
                    json!({"method":"validate","config":config}),
                ));
            }
            plans.push(approved);
        }
        let Some(replies) = first.artifact.call_batch(&requests, cancel)? else {
            return Ok(None);
        };
        let mut replies = replies.into_iter();
        let mut nodes = Vec::with_capacity(items.len());
        for (item, approved) in items.into_iter().zip(plans) {
            let described = wire::reply(&replies.next().ok_or_else(missing_reply)?)?;
            let definition: NodeDefinition = serde_json::from_value(described)
                .map_err(|_| fail("worker-definition", "invalid guest definition"))?;
            if definition.kind != item.kind || definition.version != item.version {
                return Err(fail("worker-definition", "guest identity mismatch"));
            }
            if definition.default_config != item.default_config {
                return Err(fail(
                    "worker-definition",
                    "guest default differs from the expected configuration",
                ));
            }
            for _ in &approved {
                let validated = wire::reply(&replies.next().ok_or_else(missing_reply)?)?;
                if validated != json!({"valid":true}) {
                    return Err(fail(
                        "worker-definition",
                        "guest did not validate the exact config",
                    ));
                }
            }
            let node = WasmNode {
                artifact: item.artifact,
                definition: Arc::new(definition),
                configs: Arc::new(approved),
                gate: gate.clone(),
                package_identity: None,
                dictionary: None,
                prepared_dictionary: Arc::default(),
                network: None,
                inference: None,
                retained: retained::NodeLink::default(),
            };
            let mut registry = Registry::new();
            registry.register_deferred(node.clone())?;
            nodes.push(node);
        }
        Ok(Some(nodes))
    }
}

fn missing_reply() -> CoreError {
    fail("worker-reply", "batch reply missing")
}

/// One Node of [`WasmArtifact::prepare_batch`].
pub(in crate::isolated_worker) struct BatchItem {
    pub artifact: WasmArtifact,
    pub kind: String,
    pub version: u32,
    pub configs: Vec<Value>,
    pub default_config: Value,
}
#[derive(Clone)]
pub struct WasmNode {
    artifact: WasmArtifact,
    definition: Arc<NodeDefinition>,
    configs: Arc<Vec<Value>>,
    gate: ExecutionGate,
    package_identity: Option<String>,
    dictionary: Option<DictionaryPlans>,
    prepared_dictionary: Arc<std::sync::RwLock<prepared::PreparedDictionaries>>,
    network: Option<NetworkPlans>,
    inference: Option<InferencePlans>,
    retained: retained::NodeLink,
}
impl WasmNode {
    fn prepared_dictionary(&self, config: &Value) -> Option<Arc<prepared::PreparedDictionary>> {
        self.prepared_dictionary
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .find(|(prepared_config, _)| prepared_config == config)
            .map(|(_, dictionary)| dictionary.clone())
    }
    pub(super) fn bind_network(mut self, plans: Option<NetworkPlans>) -> Self {
        self.network = plans;
        self
    }
    pub(super) fn bind_inference(mut self, plans: Option<InferencePlans>) -> Self {
        self.inference = plans;
        self
    }
    pub(super) fn inference_descriptions(&self) -> Vec<InferenceUseDescription> {
        self.inference
            .as_ref()
            .map_or_else(Vec::new, InferencePlans::descriptions)
    }
    pub(super) fn has_inference(&self) -> bool {
        self.inference.is_some()
    }
    pub(super) fn network_descriptions(&self) -> Vec<NetworkUseDescription> {
        self.network
            .as_ref()
            .map_or_else(Vec::new, NetworkPlans::descriptions)
    }
    pub(super) fn fresh_preparation(mut self) -> Self {
        self.dictionary = self.dictionary.as_ref().map(DictionaryPlans::fresh);
        self.prepared_dictionary = Arc::default();
        self.retained = retained::NodeLink::default();
        self
    }
    pub(super) fn bind_dictionary(mut self, plans: Option<DictionaryPlans>) -> Self {
        self.dictionary = plans;
        self
    }
    pub(super) fn has_prepared_index(&self, config: &Value) -> bool {
        self.prepared_dictionary(config).is_some()
    }
    pub(super) fn resource_descriptions(
        &self,
        config: &Value,
    ) -> Result<Vec<ResourceDescription>, CoreError> {
        self.dictionary
            .as_ref()
            .map_or_else(|| Ok(vec![]), |p| p.descriptions(config))
    }
    pub(super) fn dictionary_bindings(&self) -> Option<Arc<DictionaryBindings>> {
        self.dictionary.as_ref().map(|p| p.bindings.clone())
    }
    pub(super) fn capture_resources(
        &self,
        config: &Value,
        batch: &mut DictionaryBatch<'_>,
        cancel: &CancellationToken,
        check: &mut dyn FnMut() -> Result<(), CoreError>,
    ) -> Result<(), CoreError> {
        if let Some(plans) = &self.dictionary {
            plans.capture(config, batch, cancel, check)?;
        }
        Ok(())
    }
    pub(super) fn initialize_resources(
        &self,
        config: &Value,
        batch: &mut DictionaryBatch<'_>,
        cancel: CancellationToken,
        check: &mut dyn FnMut() -> Result<(), CoreError>,
        prepared: Option<(
            &DictionaryCompanions,
            &crate::execution_control::RunKey,
            &str,
        )>,
    ) -> Result<(), CoreError> {
        let supports_ranges = self.artifact.0.policy.supports_range_pipeline();
        if !supports_ranges
            && prepared
                .is_some_and(|(modules, _, _)| matches!(modules.profile, DictionaryProfile::Ranked))
        {
            return Err(fail(
                "worker-policy",
                "ranked dictionary requires a bounded resource Worker",
            ));
        }
        let prepared = prepared.filter(|_| supports_ranges);
        if let Some(plans) = &self.dictionary {
            plans.initialize(config, batch, cancel.clone(), check, |snapshots| {
                if let Some((modules, key, id)) = prepared.filter(|(modules, _, _)| {
                    modules.required || modules.supports_source(config, snapshots)
                }) {
                    return self.initialize_prepared_dictionary(
                        modules, key, id, config, snapshots, cancel,
                    );
                }
                let payload: std::collections::BTreeMap<_, _> = snapshots
                    .iter()
                    .map(|(id, bytes)| (id, bytes.as_ref()))
                    .collect();
                let valid = wire::reply(&self.artifact.call(
                    &wire::request(
                        &self.definition.kind,
                        self.definition.version,
                        json!({"method":"prepare","config":config,"resources":payload}),
                    ),
                    cancel,
                )?)?;
                if valid.as_object().is_none_or(|v| v.len() != 2)
                    || valid["valid"] != true
                    || !valid["prepared"].is_boolean()
                {
                    return Err(fail("worker-reply", "invalid resource preparation reply"));
                }
                Ok(())
            })?;
        } else if prepared.is_some() {
            return Err(fail(
                "dictionary-not-prepared",
                "approved dictionary binding missing",
            ));
        }
        Ok(())
    }
    pub fn active_processes(&self) -> u64 {
        self.artifact.active_processes()
    }
    pub(in crate::isolated_worker) fn process_activity(&self) -> ProcessActivity {
        ProcessActivity(Arc::downgrade(&self.artifact.0))
    }
    pub(super) fn permission_identity(&self) -> Result<String, CoreError> {
        let package = self
            .package_identity
            .as_ref()
            .ok_or_else(|| fail("permission-identity", "validated package identity required"))?;
        let mut identity = json!({"permissionFormat":1,"runtime":self.artifact.identity(),"package":package,"definition":*self.definition});
        if let Some(plans) = &self.dictionary {
            identity["resourcePolicy"] = json!(plans.identity);
        }
        if let Some(plans) = &self.network {
            identity["networkPolicy"] = json!(plans.identity);
        }
        if let Some(plans) = &self.inference {
            identity["inferencePolicy"] = json!(plans.identity);
        }
        sha256(
            &serde_json::to_vec(&identity)
                .map_err(|_| fail("permission-identity", "identity encoding failed"))?,
        )
    }
    /// Approval identity of a Node shipped in the application's own standard
    /// bundle (#367). It leaves out the module and package digests, so an
    /// application update that changes only the bundled code keeps the
    /// approvals that this identity scopes. It still covers the package ID,
    /// the full definition (kind, version, ports, config schema), the declared
    /// capabilities and every Host policy. Network and secret approvals never
    /// use it: they stay bound to the exact code in [`Self::permission_identity`].
    pub(in crate::isolated_worker) fn bundled_carry_over_identity(
        &self,
        package_id: &str,
        capabilities: &Value,
    ) -> Result<String, CoreError> {
        let identity = carry_over_value(
            package_id,
            capabilities,
            json!(*self.definition),
            [
                self.dictionary.as_ref().map(|p| p.identity.as_str()),
                self.network.as_ref().map(|p| p.identity.as_str()),
                self.inference.as_ref().map(|p| p.identity.as_str()),
            ],
        );
        sha256(
            &serde_json::to_vec(&identity)
                .map_err(|_| fail("permission-identity", "identity encoding failed"))?,
        )
    }
    pub(super) fn merge_validated_configs(&mut self, other: &Self) -> Result<(), CoreError> {
        if self.permission_identity()? != other.permission_identity()?
            || !self.gate.same_authority(&other.gate)
        {
            return Err(fail(
                "permission-identity",
                "one kind cannot mix implementation/authority proofs",
            ));
        }
        match (&self.network, &other.network) {
            (Some(a), Some(b)) if a.same_proof(b) => (),
            (None, None) => (),
            _ => return Err(fail("permission-identity", "network proofs differ")),
        }
        match (&self.inference, &other.inference) {
            (Some(a), Some(b)) if a.same_proof(b) => (),
            (None, None) => (),
            _ => return Err(fail("permission-identity", "inference proofs differ")),
        }
        match (&mut self.dictionary, &other.dictionary) {
            (Some(a), Some(b)) => a.merge(b)?,
            (None, None) => (),
            _ => return Err(fail("permission-identity", "resource proofs differ")),
        }
        let mut configs = (*self.configs).clone();
        for config in other.configs.iter() {
            if !configs.contains(config) {
                configs.push(config.clone());
            }
        }
        self.configs = Arc::new(configs);
        Ok(())
    }
    pub(super) fn permission_gate(&self) -> ExecutionGate {
        self.gate.clone()
    }
    pub(super) fn bind_package(mut self, identity: String) -> Self {
        self.package_identity = Some(identity);
        self
    }
    pub fn grant_target(
        &self,
        session: &SessionEpoch,
        plan: DecimalId,
        node_id: impl Into<String>,
    ) -> GrantTarget {
        GrantTarget::new(
            format!(
                "{}:{}@{}:{}",
                self.artifact.identity(),
                self.definition.kind,
                self.definition.version,
                self.package_identity.as_deref().unwrap_or("raw")
            ),
            session,
            plan,
            node_id.into(),
        )
    }
}
/// What a bundled Node's approvals carry over on (#367). Deliberately has no
/// runtime, module or package digest, so only an update that changes nothing
/// here keeps them; policies are the Host's own resource, network and
/// inference plans, which never depend on the module.
fn carry_over_value(
    package_id: &str,
    capabilities: &Value,
    definition: Value,
    [dictionary, network, inference]: [Option<&str>; 3],
) -> Value {
    let mut identity = json!({"permissionFormat":1,"carryOver":"bundled-official","packageId":package_id,"capabilities":capabilities,"definition":definition});
    if let Some(policy) = dictionary {
        identity["resourcePolicy"] = json!(policy);
    }
    if let Some(policy) = network {
        identity["networkPolicy"] = json!(policy);
    }
    if let Some(policy) = inference {
        identity["inferencePolicy"] = json!(policy);
    }
    identity
}
#[cfg(test)]
mod carry_over_tests {
    use super::carry_over_value;
    use serde_json::json;
    #[test]
    fn carry_over_covers_everything_but_the_code() {
        let base = || {
            carry_over_value(
                "official.text.x",
                &json!([{"id":"dictionary.read","binding":"d"}]),
                json!({"kind":"text.x","version":1}),
                [Some("r"), None, Some("i")],
            )
        };
        let value = base();
        assert_eq!(value, base());
        let keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
        assert_eq!(
            keys,
            [
                "capabilities",
                "carryOver",
                "definition",
                "inferencePolicy",
                "packageId",
                "permissionFormat",
                "resourcePolicy"
            ]
        );
        for changed in [
            carry_over_value(
                "official.text.y",
                &value["capabilities"],
                value["definition"].clone(),
                [Some("r"), None, Some("i")],
            ),
            carry_over_value(
                "official.text.x",
                &json!([]),
                value["definition"].clone(),
                [Some("r"), None, Some("i")],
            ),
            carry_over_value(
                "official.text.x",
                &value["capabilities"],
                json!({"kind":"text.x","version":2}),
                [Some("r"), None, Some("i")],
            ),
            carry_over_value(
                "official.text.x",
                &value["capabilities"],
                value["definition"].clone(),
                [Some("other"), None, Some("i")],
            ),
            carry_over_value(
                "official.text.x",
                &value["capabilities"],
                value["definition"].clone(),
                [Some("r"), Some("n"), Some("i")],
            ),
            carry_over_value(
                "official.text.x",
                &value["capabilities"],
                value["definition"].clone(),
                [Some("r"), None, Some("model-2")],
            ),
        ] {
            assert_ne!(changed, value);
        }
    }
}
impl DeferredNode for WasmNode {
    fn can_share_start_thread(&self) -> bool {
        // Only forwards an owned invocation or starts an independent owner.
        // No guest, Store, resource grant or pipe lives on this thread.
        true
    }
    fn definition(&self) -> NodeDefinition {
        (*self.definition).clone()
    }
    fn validate_config(&self, config: &Value) -> Result<(), CoreError> {
        if self.configs.contains(config) {
            Ok(())
        } else {
            Err(fail(
                "wasm-config-not-prepared",
                "exact configuration has not been validated in an isolated Worker",
            ))
        }
    }
    fn start(
        &self,
        invocation: OwnedInvocation,
        completion: CompletionPermit,
        cancel: CancellationToken,
    ) -> Result<(), CoreError> {
        match self.retained.start(self, (invocation, completion, cancel)) {
            Ok(()) => Ok(()),
            Err(arguments) => {
                let (invocation, completion, cancel) = *arguments;
                self.start_legacy(invocation, completion, cancel)
            }
        }
    }
}
impl WasmNode {
    fn start_legacy(
        &self,
        invocation: OwnedInvocation,
        completion: CompletionPermit,
        cancel: CancellationToken,
    ) -> Result<(), CoreError> {
        let node = self.clone();
        std::thread::Builder::new()
            .name("diyime2-wasm-invocation".into())
            .spawn(move || {
                let run = || -> Result<(), CoreError> {
                    let request_phase = invocation.trace_host_phase(HostTracePhase::Request);
                    node.validate_config(invocation.config())?;
                    let key = invocation.key();
                    let target = node.grant_target(
                        &key.session_epoch,
                        key.plan_version,
                        invocation.context().node_id,
                    );
                    let lease = node.gate.begin(target, key, cancel.clone())?;
                    if let Some(prepared) = node.prepared_dictionary(invocation.config()) {
                        let mut scope = prepared.scope(
                            &node, invocation.context().node_id, key, cancel.clone(),
                            node.artifact.0.policy.walltime.unwrap_or(Duration::from_secs(30)),
                        )?;
                        let request = prepared.request(&invocation, &node.definition, &mut scope)?;
                        let bytes = serde_json::to_vec(&request)
                            .map_err(|_| fail("worker-request", "request serialization failed"))?;
                        drop(request_phase);
                        let reply = prepared.execute(bytes, scope, cancel.clone(), &invocation)?;
                        let wire::ExecutionStep::Outputs(result) = wire::execution_step(&reply, &node.definition)? else {
                            return Err(fail("package-capability", "prepared dictionary cannot request a Host call"));
                        };
                        node.gate.publish(&lease, key, || {
                            if cancel.is_cancelled() {
                                return Err(fail("worker-cancelled", "invocation cancelled"));
                            }
                            completion.complete(Ok(result));
                            Ok(())
                        })??;
                        return Ok(());
                    }
                    let mut request = wire::execution(&invocation, &node.definition)?;
                    if let Some(plans) = &node.dictionary {
                        request["operation"]["resources"] = plans.payload(invocation.config())?;
                    }
                    let mut network = node.network.as_ref().map(NetworkPlans::execution).transpose()?;
                    let mut inference = node.inference.as_ref().map(InferencePlans::execution).transpose()?;
                    let mut check = || {
                        if cancel.is_cancelled() { return Err(fail("worker-cancelled", "invocation cancelled")); }
                        node.gate.publish(&lease, key, || ())
                    };
                    drop(request_phase);
                    let mut worker_instance = 0u32;
                    let result = loop {
                        check()?;
                        if let Some(scope) = &network { scope.check(&cancel)?; }
                        if let Some(scope) = &inference { scope.check(&cancel)?; }
                        // call returns only after this Worker, pipes and handles end.
                        worker_instance = worker_instance.saturating_add(1);
                        let gate = node.gate.clone();
                        let delivery_lease = lease.clone();
                        let delivery_key = key.clone();
                        let delivery = Box::new(move || {
                            gate.publish(&delivery_lease, &delivery_key, || ())
                                .map_err(|error| error.to_string())
                        });
                        let bytes = node.artifact.call_traced(&request, cancel.clone(), Some(&invocation), worker_instance, Some(delivery))?;
                        check()?;
                        if let Some(scope) = &network { scope.check(&cancel)?; }
                        if let Some(scope) = &inference { scope.check(&cancel)?; }
                        match wire::execution_step(&bytes, &node.definition)? {
                            wire::ExecutionStep::Outputs(result) => break result,
                            wire::ExecutionStep::Network(call) => {
                                let exchange = invocation.trace_host_phase(HostTracePhase::BrokerExchange);
                                // 束縛名がこのノードの推論の束縛なら推論、それ以外はネットワーク。
                                let (continuation, response) = match inference.as_mut() {
                                    Some(scope) if scope.handles(&call.binding) => {
                                        let (continuation, response) = scope.exchange(call, &cancel, &mut check)?;
                                        // ネットワークと同じ {status, body} の形で渡す（body は応答JSONのバイト列）。
                                        // 既存の service guest SDK がそのまま再開を受け取れる。
                                        let body = serde_json::to_vec(&response).map_err(|_| fail("worker-request", "inference reply encoding failed"))?;
                                        (continuation, json!({"status":200,"body":body}))
                                    }
                                    _ => {
                                        let scope = network.as_mut().ok_or_else(|| fail("package-capability", "Node has no approved network proof"))?;
                                        let (continuation, response) = scope.exchange(call, &cancel, &mut check)?;
                                        (continuation, serde_json::to_value(response).map_err(|_| fail("worker-request", "network reply encoding failed"))?)
                                    }
                                };
                                drop(exchange);
                                check()?;
                                request = wire::request(&node.definition.kind, node.definition.version, json!({"method":"resume", "config":invocation.config(), "continuation":continuation, "response":response}));
                                if let Some(plans) = &node.dictionary {
                                    request["operation"]["resources"] = plans.payload(invocation.config())?;
                                }
                            }
                        }
                    };
                    // A second policy check is linearized with completion enqueue below.
                    node.gate.publish(&lease, key, || {
                        if cancel.is_cancelled() {
                            return Err(fail("worker-cancelled", "invocation cancelled"));
                        }
                        if let Some(scope) = &network {
                            scope.check(&cancel)?;
                        }
                        if let Some(scope) = &inference {
                            scope.check(&cancel)?;
                        }
                        completion.complete(Ok(result));
                        Ok(())
                    })??;
                    Ok(())
                };
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
                    .unwrap_or_else(|_| {
                        Err(fail(
                            "worker-host-fault",
                            "Host invocation failed after physical ownership cleanup",
                        ))
                    });
                match result {
                    Ok(_) => (),
                    Err(error) => {
                        // Both failure and cancellation paths reach here only after no process
                        // was created or the original process/IO threads actually ended.
                        if !cancel.is_cancelled() || !completion.finish_cancelled() {
                            completion.complete(Err(error));
                        }
                    }
                }
            })
            .map_err(|_| fail("worker-thread", "Host execution thread unavailable"))?;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::super::pipe::JitDelivery;
    use super::*;
    use crate::execution_control::{ExecutionHost, ResourceUsage};
    use std::sync::mpsc;

    struct PreparedJitOwner {
        input: Option<mpsc::SyncSender<JitDelivery>>,
        ready: mpsc::Receiver<()>,
        cancel: CancellationToken,
        worker: Option<std::thread::JoinHandle<Result<Vec<u8>, CoreError>>>,
    }

    impl PreparedJitOwner {
        fn start(host: &ExecutionHost, artifact: WasmArtifact) -> Result<Self, CoreError> {
            let slot = host.try_reserve(ResourceUsage {
                physical_jobs: 1,
                ..ResourceUsage::default()
            })?;
            let (notify, ready) = mpsc::sync_channel(1);
            let (input, receive) = mpsc::sync_channel(1);
            let cancel = CancellationToken::default();
            let stop = cancel.clone();
            let worker = std::thread::Builder::new()
                .name("diyime-prepared-jit".into())
                .spawn(move || {
                    let _slot = slot;
                    let delivery_cancel = stop.clone();
                    artifact.call_worker(
                        WorkerRequest::Jit(Box::new(move || {
                            notify
                                .send(())
                                .map_err(|_| "prepared Worker owner closed")?;
                            let deadline = std::time::Instant::now() + Duration::from_secs(5);
                            loop {
                                if delivery_cancel.is_cancelled() {
                                    return Err("prepared JIT delivery cancelled".into());
                                }
                                let remaining =
                                    deadline.saturating_duration_since(std::time::Instant::now());
                                if remaining.is_zero() {
                                    return Err("prepared JIT delivery expired".into());
                                }
                                match receive.recv_timeout(remaining.min(Duration::from_millis(10)))
                                {
                                    Ok(delivery) => return Ok(delivery),
                                    Err(mpsc::RecvTimeoutError::Timeout) => (),
                                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                                        return Err("prepared Worker owner closed".into());
                                    }
                                }
                            }
                        })),
                        stop,
                        None,
                        0,
                        WorkerImage::Jit,
                    )
                })
                .map_err(|_| fail("worker-thread", "prepared JIT owner unavailable"))?;
            Ok(Self {
                input: Some(input),
                ready,
                cancel,
                worker: Some(worker),
            })
        }

        fn dispatch(mut self, delivery: JitDelivery) -> Result<Vec<u8>, CoreError> {
            self.input
                .take()
                .unwrap()
                .send(delivery)
                .map_err(|_| fail("worker-request", "prepared Worker stopped before delivery"))?;
            self.worker
                .take()
                .unwrap()
                .join()
                .map_err(|_| fail("worker-thread", "prepared JIT owner failed"))?
        }
    }

    impl Drop for PreparedJitOwner {
        fn drop(&mut self) {
            self.cancel.cancel();
            self.input.take();
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    #[test]
    #[ignore = "requires the production Worker, pinned DLL and a real AppContainer"]
    fn real_prepared_jit_uses_production_worker_lifecycle() {
        use crate::execution_control::{ResourcePolicy, RunKey};
        let contract: Value = serde_json::from_str(include_str!(
            "../../../tests/contracts/execution_control.json"
        ))
        .unwrap();
        let policy =
            ResourcePolicy::from_value(contract["resourceProfiles"]["bounded"].clone()).unwrap();
        let host = ExecutionHost::new("prepared-jit-lifecycle", policy).unwrap();
        let worker = std::env::var_os("DIY_RANGE_WORKER_BINARY").unwrap();
        let dll = std::env::var_os("DIY_RANGE_RUNTIME_DLL").unwrap();
        let fixture = std::env::var_os("DIY_RETAINED_HOST_FIXTURE_WASM").unwrap();
        let artifact = WasmArtifact::capture(
            Path::new(env!("CARGO_MANIFEST_DIR")),
            Path::new(&worker),
            Path::new(&dll),
            std::fs::read(fixture).unwrap(),
            WorkerPolicy::bounded_probe(),
        )
        .unwrap();
        let owner = PreparedJitOwner::start(&host, artifact.clone()).unwrap();
        owner.ready.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(artifact.active_processes(), 1);
        assert_eq!(host.usage().physical_jobs, 1);
        let output = owner
            .dispatch(JitDelivery {
                bytes: serde_json::to_vec(&wire::request(
                    "fixture.wasm",
                    1,
                    json!({"method":"describe"}),
                ))
                .unwrap(),
                check: Some(Box::new(|| Ok(()))),
            })
            .unwrap();
        assert_eq!(wire::reply(&output).unwrap()["kind"], "fixture.wasm");
        assert_eq!(artifact.active_processes(), 0);
        assert_eq!(artifact.timings().settled_calls, 1);
        assert_eq!(host.usage().physical_jobs, 0);

        let gate = ExecutionGate::default();
        let key: RunKey = serde_json::from_value(json!({
            "sessionEpoch":"11111111111111111111111111111111",
            "planVersion":"1","runId":"1","deliveryGeneration":"1"
        }))
        .unwrap();
        let target = GrantTarget::new(
            artifact.identity().into(),
            &key.session_epoch,
            key.plan_version,
            "node".into(),
        );
        gate.approve(target.clone());
        let lease = gate
            .begin(target.clone(), &key, CancellationToken::default())
            .unwrap();
        let owner = PreparedJitOwner::start(&host, artifact.clone()).unwrap();
        owner.ready.recv_timeout(Duration::from_secs(5)).unwrap();
        gate.revoke(&target);
        gate.approve(target);
        let stale = owner.dispatch(JitDelivery {
            bytes: serde_json::to_vec(&wire::request(
                "fixture.wasm",
                1,
                json!({"method":"describe"}),
            ))
            .unwrap(),
            check: Some(Box::new(move || {
                gate.publish(&lease, &key, || ())
                    .map_err(|error| error.to_string())
            })),
        });
        assert_eq!(stale.unwrap_err().code, "worker-failed");
        assert_eq!(artifact.active_processes(), 0);
        assert_eq!(host.usage().physical_jobs, 0);

        let owner = PreparedJitOwner::start(&host, artifact.clone()).unwrap();
        owner.ready.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(artifact.active_processes(), 1);
        assert_eq!(host.usage().physical_jobs, 1);
        drop(owner);
        assert_eq!(artifact.active_processes(), 0);
        assert_eq!(artifact.timings().settled_calls, 3);
        assert_eq!(host.usage().physical_jobs, 0);

        let mut owner = PreparedJitOwner::start(&host, artifact.clone()).unwrap();
        owner.ready.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(host.usage().physical_jobs, 1);
        // Retain the sender to prove cancellation alone wakes the blocked reader.
        owner.cancel.cancel();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !owner.worker.as_ref().unwrap().is_finished() {
            assert!(
                std::time::Instant::now() < deadline,
                "cancelled Worker did not settle"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(owner.worker.take().unwrap().join().unwrap().is_err());
        assert_eq!(artifact.active_processes(), 0);
        assert_eq!(host.usage().physical_jobs, 0);
    }

    #[test]
    fn asset_capture_checks_actual_bytes_and_rejects_excess() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let expected = std::fs::read(&path).unwrap();
        assert_eq!(&*asset(&path, expected.len()).unwrap(), expected.as_slice());
        assert_eq!(
            &*asset(&path, expected.len() + 1).unwrap(),
            expected.as_slice()
        );
        assert_eq!(
            asset(&path, expected.len() - 1).unwrap_err().code,
            "worker-asset"
        );
    }

    #[test]
    fn runtime_capture_still_rejects_unpinned_dll_and_loader_errors() {
        for code in ["worker-asset", "worker-identity"] {
            let result = WasmArtifact::capture_assets(
                Path::new(env!("CARGO_MANIFEST_DIR")),
                || Ok(Box::from(&b"synthetic worker"[..])),
                || {
                    if code == "worker-asset" {
                        Err(fail(code, "unavailable DLL"))
                    } else {
                        Ok(Box::from(&b"wrong DLL"[..]))
                    }
                },
                b"\0asm\x01\0\0\0".to_vec(),
                WorkerPolicy::bounded_probe(),
            );
            assert_eq!(result.err().expect("must reject").code, code);
        }
    }

    #[test]
    fn cng_hashes_the_actual_captured_bytes() {
        assert_eq!(
            sha256(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
    #[test]
    fn exited_asset_cleanup_waits_for_temporary_sharing_locks_and_reports_persistent_locks() {
        use std::os::windows::fs::OpenOptionsExt;
        let root =
            std::env::temp_dir().join(format!("diyime-cleanup-{}-{}", std::process::id(), {
                static NEXT: AtomicU64 = AtomicU64::new(0);
                NEXT.fetch_add(1, Ordering::Relaxed)
            }));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("worker.exe");
        std::fs::write(&path, b"synthetic executable bytes").unwrap();
        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        assert!(std::fs::remove_file(&path).is_err());
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            drop(locked)
        });
        remove_asset(&path).unwrap();
        release.join().unwrap();
        assert!(!path.exists());
        std::fs::write(&path, b"synthetic executable bytes").unwrap();
        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        let failure = remove_asset(&path).unwrap_err();
        assert_eq!(failure.code, "worker-cleanup");
        assert!(failure.message.contains("OS "));
        assert!(path.is_file());
        drop(locked);
        remove_asset(&path).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
    #[test]
    fn code_cache_child() {
        use windows_sys::Win32::{
            Foundation::CloseHandle,
            Security::{GetTokenInformation, TOKEN_QUERY, TokenIsAppContainer},
            System::Threading::{GetCurrentProcess, OpenProcessToken},
        };
        let mut token = std::ptr::null_mut();
        let mut isolated = 0u32;
        let mut size = 0u32;
        unsafe {
            assert_ne!(
                OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token),
                0
            );
            let ok = GetTokenInformation(
                token,
                TokenIsAppContainer,
                (&mut isolated as *mut u32).cast(),
                4,
                &mut size,
            );
            CloseHandle(token);
            assert_ne!(ok, 0);
        }
        if isolated == 0 {
            return;
        }
        let checks: Vec<(PathBuf, bool)> = serde_json::from_reader(std::io::stdin()).unwrap();
        for (path, expected) in checks {
            assert_eq!(std::fs::read(&path).is_ok(), expected);
            if expected {
                assert!(
                    std::fs::OpenOptions::new().write(true).open(&path).is_err(),
                    "code must remain read-only in the guest"
                );
                assert!(
                    std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(path.with_file_name("guest-created.txt"))
                        .is_err(),
                    "guest cannot add files to code storage"
                );
            }
        }
    }
    #[test]
    #[ignore = "local Windows cleanup timing probe"]
    fn measure_code_acl_and_profile_cleanup() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let budget = Arc::new(CodeBudget::default());
        let runtime = CodeFiles::new(
            root,
            &[("worker.exe", b"worker"), ("wasmtime.dll", b"runtime")],
            &budget,
        )
        .unwrap();
        let module = CodeFiles::new(root, &[("node.wasm", b"module")], &budget).unwrap();
        let mut samples = Vec::new();
        for _ in 0..101 {
            let mut profile = Profile::new().unwrap();
            let mut module_lease = module.lease(&profile).unwrap();
            let mut runtime_lease = runtime.lease(&profile).unwrap();
            let start = std::time::Instant::now();
            module_lease.release().unwrap();
            drop(module_lease);
            runtime_lease.release().unwrap();
            drop(runtime_lease);
            let acl_us = start.elapsed().as_micros();
            let profile_start = std::time::Instant::now();
            profile.delete().unwrap();
            samples.push([
                acl_us,
                profile_start.elapsed().as_micros(),
                start.elapsed().as_micros(),
            ]);
        }
        for (index, phase) in ["code-acls", "profile-delete", "combined"]
            .into_iter()
            .enumerate()
        {
            let mut times: Vec<_> = samples[1..].iter().map(|sample| sample[index]).collect();
            times.sort_unstable();
            println!(
                "{phase}: p50={}us p95={}us p99={}us n={}",
                times[49],
                times[94],
                times[98],
                times.len()
            );
        }
    }

    #[test]
    fn code_grants_are_specific_to_each_fresh_profile_and_revocation_preserves_the_other() {
        use std::ffi::OsString;
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let executable = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        let runtime = CodeFiles::new(
            root,
            &[("worker.exe", &executable)],
            &Arc::new(CodeBudget::default()),
        )
        .unwrap();
        let first_module = CodeFiles::new(
            root,
            &[("node.wasm", b"public synthetic code A")],
            &Arc::new(CodeBudget::default()),
        )
        .unwrap();
        let second_module = CodeFiles::new(
            root,
            &[("node.wasm", b"public synthetic code B")],
            &Arc::new(CodeBudget::default()),
        )
        .unwrap();
        let mut first = Profile::new().unwrap();
        let mut second = Profile::new().unwrap();
        assert_ne!(first.name(), second.name());
        let mut first_runtime = runtime.lease(&first).unwrap();
        let mut second_runtime = runtime.lease(&second).unwrap();
        let mut first_code = first_module.lease(&first).unwrap();
        let mut second_code = second_module.lease(&second).unwrap();
        let invoke = |profile: &Profile, a: bool, b: bool| {
            let request = serde_json::to_vec(&[
                (first_module.cache.path().join("node.wasm"), a),
                (second_module.cache.path().join("node.wasm"), b),
            ])
            .unwrap();
            let job = Job::new().unwrap();
            let control = RunControl {
                cancel: CancellationToken::default(),
                walltime: Some(Duration::from_secs(30)),
                termination_grace: Duration::from_millis(5),
            };
            let args = [
                "--exact",
                "isolated_worker::adapter::tests::code_cache_child",
                "--nocapture",
            ]
            .map(OsString::from);
            let receipt = settle(
                super::super::pipe::execute_observed(
                    super::super::pipe::WorkerScope::observed(
                        profile,
                        &job,
                        &runtime.cache,
                        Arc::new(AtomicU64::new(0)),
                    ),
                    &runtime.cache.path().join("worker.exe"),
                    &args,
                    request,
                    &control,
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(receipt.reason(), EndReason::Exited);
            assert_eq!(receipt.exit_code(), Some(0), "{:?}", receipt);
        };
        invoke(&first, true, false);
        invoke(&second, false, true);
        first_code.release().unwrap();
        // A still has permission to execute the shared Host image, but no module grant.
        invoke(&first, false, false);
        invoke(&second, false, true);
        first_runtime.release().unwrap();
        invoke(&second, false, true);
        second_code.release().unwrap();
        invoke(&second, false, false);
        second_runtime.release().unwrap();
        drop((first_code, first_runtime, second_code, second_runtime));
        first.delete().unwrap();
        second.delete().unwrap();
    }
    struct StoreWorkspace(PathBuf);
    impl StoreWorkspace {
        fn new() -> Self {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("target")
                .join(format!(
                    "runtime-store-test-{}",
                    super::super::nonce_hex().unwrap()
                ));
            std::fs::create_dir_all(&path).unwrap();
            Self(std::fs::canonicalize(path).unwrap())
        }
        fn versions(&self) -> Vec<PathBuf> {
            let mut versions: Vec<_> = std::fs::read_dir(self.0.join("target/runtime-store"))
                .map(|entries| entries.map(|e| e.unwrap().path()).collect())
                .unwrap_or_default();
            versions.sort();
            versions
        }
    }
    impl Drop for StoreWorkspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn hosts_share_one_written_runtime_version_that_outlives_them() {
        let workspace = StoreWorkspace::new();
        let bytes = b"synthetic runtime".to_vec();
        let hash = sha256(&bytes).unwrap();
        let budget = Arc::new(CodeBudget::default());
        let assets = [("node.wasm", bytes.as_slice(), hash.as_str())];
        let first = CodeFiles::shared(&workspace.0, &assets, &budget).unwrap();
        let second = CodeFiles::shared(&workspace.0, &assets, &budget).unwrap();
        assert!(first.store.is_some() && second.store.is_some());
        assert_eq!(first.cache.path(), second.cache.path());
        assert_eq!(workspace.versions(), vec![first.cache.path().to_path_buf()]);
        let file = first.cache.path().join("node.wasm");
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        // While any Host uses it, it cannot be rewritten, replaced or deleted.
        assert!(std::fs::OpenOptions::new().write(true).open(&file).is_err());
        assert!(std::fs::remove_file(&file).is_err());
        assert!(std::fs::rename(&file, file.with_extension("moved")).is_err());
        let version = first.cache.path().to_path_buf();
        drop(first);
        drop(second);
        // The written (and scanned) version stays for the next Host start.
        assert_eq!(std::fs::read(version.join("node.wasm")).unwrap(), bytes);
        assert_eq!(budget.used.load(Ordering::Acquire), 0);
        let third = CodeFiles::shared(&workspace.0, &assets, &budget).unwrap();
        assert_eq!(third.cache.path(), version);
    }

    #[test]
    fn a_runtime_version_with_other_content_is_discarded_for_a_private_copy() {
        let workspace = StoreWorkspace::new();
        let bytes = b"exact captured runtime".to_vec();
        let hash = sha256(&bytes).unwrap();
        let budget = Arc::new(CodeBudget::default());
        let assets = [("node.wasm", bytes.as_slice(), hash.as_str())];
        let version = CodeFiles::shared(&workspace.0, &assets, &budget)
            .unwrap()
            .cache
            .path()
            .to_path_buf();
        std::fs::write(version.join("node.wasm"), b"replaced runtime bytes").unwrap();
        let files = CodeFiles::shared(&workspace.0, &assets, &budget).unwrap();
        assert!(files.store.is_none(), "falls back to a private copy");
        assert!(matches!(files.cache, CodeDirectory::Private(_)));
        assert_eq!(
            std::fs::read(files.cache.path().join("node.wasm")).unwrap(),
            bytes
        );
        assert!(!version.exists(), "the mismatched version is removed");
        drop(files);
        // An extra file is not granted to Workers: the version is not used.
        let version = CodeFiles::shared(&workspace.0, &assets, &budget)
            .unwrap()
            .cache
            .path()
            .to_path_buf();
        std::fs::write(version.join("extra.dll"), b"extra").unwrap();
        // The next Host replaces that version with a correct one.
        let files = CodeFiles::shared(&workspace.0, &assets, &budget).unwrap();
        assert!(files.store.is_some());
        assert!(!files.cache.path().join("extra.dll").exists());
        assert_eq!(
            std::fs::read(files.cache.path().join("node.wasm")).unwrap(),
            bytes
        );
        drop(files);
        assert_eq!(budget.used.load(Ordering::Acquire), 0);
    }

    #[test]
    fn a_version_with_many_leftover_grants_is_replaced_by_a_new_one() {
        let workspace = StoreWorkspace::new();
        let bytes = b"synthetic runtime".to_vec();
        let hash = sha256(&bytes).unwrap();
        let budget = Arc::new(CodeBudget::default());
        let assets = [("node.wasm", bytes.as_slice(), hash.as_str())];
        let files = CodeFiles::shared(&workspace.0, &assets, &budget).unwrap();
        let old = files.cache.path().to_path_buf();
        // Hosts that ended without revoking their Workers' grants.
        let mut profiles = Vec::new();
        for _ in 0..=runtime_store::MAX_ACCESS_ENTRIES {
            let profile = Profile::new().unwrap();
            std::mem::forget(files.lease(&profile).unwrap());
            profiles.push(profile);
        }
        drop(files);
        assert!(
            runtime_store::access_entries(&old.join("node.wasm")).unwrap()
                > runtime_store::MAX_ACCESS_ENTRIES
        );
        let files = CodeFiles::shared(&workspace.0, &assets, &budget).unwrap();
        assert!(files.store.is_some());
        // A freshly written version (the unused old one is removed first).
        assert_eq!(workspace.versions(), vec![files.cache.path().to_path_buf()]);
        assert!(
            runtime_store::access_entries(&files.cache.path().join("node.wasm")).unwrap()
                < runtime_store::MAX_ACCESS_ENTRIES
        );
        drop(files);
        for mut profile in profiles {
            profile.delete().unwrap();
        }
    }

    #[test]
    fn workers_of_two_hosts_run_from_one_runtime_version_with_separate_grants() {
        use std::ffi::OsString;
        let workspace = StoreWorkspace::new();
        let executable = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        let hash = sha256(&executable).unwrap();
        let budget = Arc::new(CodeBudget::default());
        let assets = [("worker.exe", executable.as_slice(), hash.as_str())];
        let first_host = CodeFiles::shared(&workspace.0, &assets, &budget).unwrap();
        let second_host = CodeFiles::shared(&workspace.0, &assets, &budget).unwrap();
        assert!(first_host.store.is_some() && second_host.store.is_some());
        let mut first = Profile::new().unwrap();
        let mut second = Profile::new().unwrap();
        let mut first_lease = first_host.lease(&first).unwrap();
        let mut second_lease = second_host.lease(&second).unwrap();
        let invoke = |files: &CodeFiles, profile: &Profile| {
            let job = Job::new().unwrap();
            let control = RunControl {
                cancel: CancellationToken::default(),
                walltime: Some(Duration::from_secs(30)),
                termination_grace: Duration::from_millis(5),
            };
            let args = [
                "--exact",
                "isolated_worker::adapter::tests::code_cache_child",
                "--nocapture",
            ]
            .map(OsString::from);
            let request = serde_json::to_vec(&Vec::<(PathBuf, bool)>::new()).unwrap();
            let receipt = settle(
                super::super::pipe::execute_observed(
                    super::super::pipe::WorkerScope::observed(
                        profile,
                        &job,
                        &files.cache,
                        Arc::new(AtomicU64::new(0)),
                    ),
                    &files.cache.path().join("worker.exe"),
                    &args,
                    request,
                    &control,
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(receipt.reason(), EndReason::Exited);
            assert_eq!(receipt.exit_code(), Some(0), "{:?}", receipt);
        };
        invoke(&first_host, &first);
        invoke(&second_host, &second);
        // Revoking one Host's grant on the shared file keeps the other's.
        first_lease.release().unwrap();
        invoke(&second_host, &second);
        second_lease.release().unwrap();
        drop((first_lease, second_lease));
        first.delete().unwrap();
        second.delete().unwrap();
    }

    #[test]
    fn an_acl_failure_poisoned_code_snapshot_cannot_be_reused() {
        let code = CodeFiles::new(
            Path::new(env!("CARGO_MANIFEST_DIR")),
            &[("node.wasm", b"synthetic code")],
            &Arc::new(CodeBudget::default()),
        )
        .unwrap();
        let path = code.cache.path().join("unexpected");
        let mut profile = Profile::new().unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(code.lease(&profile).is_err());
        std::fs::remove_dir(&path).unwrap();
        assert!(code.lease(&profile).is_err());
        profile.delete().unwrap();
    }
    #[test]
    fn a_compiled_code_cache_is_removed_with_its_owner() {
        let code = CodeFiles::new(
            Path::new(env!("CARGO_MANIFEST_DIR")),
            &[("node.cwasm", b"synthetic compiled code")],
            &Arc::new(CodeBudget::default()),
        )
        .unwrap();
        let path = code.cache.path().to_path_buf();
        assert!(path.join("node.cwasm").is_file());
        drop(code);
        assert!(!path.exists(), "compiled code must not outlive its Host");
    }

    #[test]
    fn caches_left_by_ended_hosts_are_swept_but_live_and_unknown_ones_stay() {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("sweep-test-{}", super::super::nonce_hex().unwrap()));
        std::fs::create_dir_all(&workspace).unwrap();
        let workspace = std::fs::canonicalize(workspace).unwrap();
        let budget = Arc::new(CodeBudget::default());
        let live = CodeFiles::new(&workspace, &[("node.cwasm", b"live code")], &budget).unwrap();
        let pair = CodeFiles::new(&workspace, &[(PAIR_FILE, b"pair")], &budget).unwrap();
        let pair_path = pair.cache.path().to_path_buf();
        let probes = workspace.join("target/appcontainer-probes");
        let leaked = probes.join(format!(
            "DIYIME2.Worker.{}",
            super::super::nonce_hex().unwrap()
        ));
        std::fs::create_dir(&leaked).unwrap();
        std::fs::write(leaked.join("node.cwasm"), b"left by an ended Host").unwrap();
        std::fs::write(leaked.join("node.wasm"), b"left by an ended Host").unwrap();
        let old_pair = probes.join(format!(
            "DIYIME2.Worker.{}",
            super::super::nonce_hex().unwrap()
        ));
        std::fs::create_dir(&old_pair).unwrap();
        std::fs::write(old_pair.join("pair.bin"), b"old pair").unwrap();
        let unknown = probes.join(format!(
            "DIYIME2.Worker.{}",
            super::super::nonce_hex().unwrap()
        ));
        std::fs::create_dir(&unknown).unwrap();
        std::fs::write(unknown.join("notes.txt"), b"not a cache asset").unwrap();
        std::fs::write(unknown.join("pair.bin"), b"mixed directory").unwrap();
        let other = probes.join("unrelated");
        std::fs::create_dir(&other).unwrap();
        // Too recent to be considered: nothing is removed.
        assert_eq!(sweep_stale_caches(&workspace, STALE_CACHE_AGE), 0);
        assert!(leaked.exists());
        assert!(old_pair.exists());
        assert_eq!(sweep_stale_caches(&workspace, Duration::ZERO), 2);
        assert!(!leaked.exists());
        assert!(!old_pair.exists());
        assert!(pair_path.join("pair.bin").is_file());
        assert!(unknown.join("pair.bin").is_file());
        assert!(unknown.join("notes.txt").exists());
        assert!(other.exists());
        assert!(
            live.cache.path().join("node.cwasm").is_file(),
            "a live Host's cache stays"
        );
        let live_path = live.cache.path().to_path_buf();
        drop(live);
        assert!(!live_path.exists());
        assert_eq!(budget.used.load(Ordering::Acquire), 4);
        drop(pair);
        assert!(!pair_path.exists());
        assert_eq!(budget.used.load(Ordering::Acquire), 0);
        std::fs::remove_dir_all(&workspace).unwrap();
    }

    #[test]
    fn retained_code_storage_is_bounded_across_images_and_released_after_cleanup() {
        let budget = Arc::new(CodeBudget {
            used: AtomicU64::new(0),
            limit: 8,
        });
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let first = CodeFiles::new(root, &[("node.wasm", b"12345")], &budget).unwrap();
        assert!(CodeFiles::new(root, &[("node.wasm", b"67890")], &budget).is_err());
        let path = first.cache.path().to_path_buf();
        drop(first);
        assert!(!path.exists());
        let second = CodeFiles::new(root, &[("node.wasm", b"67890")], &budget).unwrap();
        drop(second);
        assert_eq!(budget.used.load(Ordering::Acquire), 0);
    }
    #[test]
    fn live_code_snapshots_cannot_be_rewritten_replaced_or_deleted() {
        let code = CodeFiles::new(
            Path::new(env!("CARGO_MANIFEST_DIR")),
            &[("node.wasm", b"exact captured code")],
            &Arc::new(CodeBudget::default()),
        )
        .unwrap();
        let path = code.cache.path().join("node.wasm");
        assert!(std::fs::write(&path, b"changed code").is_err());
        assert!(std::fs::remove_file(&path).is_err());
        assert!(std::fs::rename(&path, path.with_file_name("replacement.wasm")).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"exact captured code");
        drop(code);
        assert!(!path.exists());
    }
    #[test]
    fn partial_code_construction_cleans_files_before_returning_its_reservation() {
        let budget = Arc::new(CodeBudget {
            used: AtomicU64::new(0),
            limit: 16,
        });
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(
            CodeFiles::new(
                root,
                &[("node.wasm", b"first"), ("node.wasm", b"duplicate")],
                &budget
            )
            .is_err()
        );
        assert_eq!(budget.used.load(Ordering::Acquire), 0);
        let code = CodeFiles::new(root, &[("node.wasm", b"retry")], &budget).unwrap();
        drop(code);
        assert_eq!(budget.used.load(Ordering::Acquire), 0);
    }
}

#[cfg(test)]
mod compiled_module_tests {
    use super::*;
    #[test]
    fn paired_output_requires_both_identities_in_order() {
        let hashes = ["a".repeat(64), "b".repeat(64)];
        let items = [
            hashes[0].as_bytes().to_vec(),
            vec![1],
            hashes[1].as_bytes().to_vec(),
            vec![2],
        ];
        let frame = crate::isolated_worker::batch_wire::encode(&items).unwrap();
        assert_eq!(compiler_reply(&frame, &hashes), Some([vec![1], vec![2]]));
        assert!(compiler_reply(&frame[..frame.len() - 1], &hashes).is_none());
        let [a, b] = hashes;
        assert!(compiler_reply(&frame, &[b, a]).is_none());
    }
    #[test]
    fn each_pinned_official_module_has_its_own_compiled_state() {
        let modules = CompiledModules::default();
        let legacy = "105c0ceb2854dba27a747eae5faa6e393bb99a88ce5ab3048a468fa9add88134";
        // text.stringify of the per-Node bundle (#291).
        let bundled = crate::isolated_worker::package::is_official_module;
        let index: serde_json::Value = serde_json::from_str(include_str!(
            "../../../distribution/official/node-release-index.json"
        ))
        .unwrap();
        let module = |kind: &str| {
            index["packages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["kind"] == kind)
                .unwrap()["module"]["sha256"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let (a, b) = (module("text.stringify"), module("demo.identity"));
        assert!(bundled(&a) && bundled(&b) && bundled(legacy));
        let state = |module: &str| compiled_state(&modules, &format!("w:d:{module}")).unwrap();
        assert!(Arc::ptr_eq(&state(&a), &state(&a)));
        assert!(!Arc::ptr_eq(&state(&a), &state(&b)));
        assert!(!Arc::ptr_eq(&state(&a), &state(legacy)));
        assert!(compiled_state(&modules, &format!("w:d:{}", "0".repeat(64))).is_none());
        assert_eq!(modules.lock().unwrap().len(), 3);
    }
}
