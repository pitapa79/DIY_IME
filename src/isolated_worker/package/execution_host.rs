//! Production pure-Wasm execution. Assets, roots and authority come from the Host.
use super::learning::{
    AdjustLookup, Adjustment, EditError, LearningStore, Lookup, PersonalLookup, Record, Word,
};
use super::{
    Catalog, CatalogSnapshot, OfficialGraphReview, Package, PackageLimits, PackageVerifier,
    StaticOfficialPipeline, VerifiedPackage,
    manager::{ManagerConfig, nonce},
    official::s1_dictionary_companions,
    permissions::{
        PendingPermissionSession, PermissionBook, PermissionLifetime, PermissionPlan,
        PermissionSession, shared::Watch,
    },
    resource_graph::{DictionaryInput, GraphDocument},
    secrets::{SecretValue, SecretVault, SensitiveFrame},
};
use crate::{
    builtins::learn::{CommitData, LearningBackend, begin_commit, install_backend},
    builtins::personal::{PersonalBackend, install_personal_backend},
    execution_control::{
        CancellationToken, DecimalId, ExecutionHost, ExecutionService, ResolvedPort,
        ResourcePolicy, ResourceUsage, RunKey, RunPhase, RunSnapshot, StartRequest, TerminalReason,
    },
    graph::Graph,
    isolated_worker::adapter::{
        DictionaryCompanions, DictionaryProfile, ExecutionGate, S1Capability,
    },
    learning::LearningWiring,
    node::{CoreError, Registry},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
/// How long a withdrawal waits for other Hosts before it is reported incomplete.
const WITHDRAWAL_WAIT: Duration = Duration::from_secs(2);
fn error(code: &str, message: &str) -> CoreError {
    CoreError::new(code, message)
}
fn default_permission_bytes() -> usize {
    16 * 1024 * 1024
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Configuration {
    package_manager: ManagerConfig,
    permission_root: PathBuf,
    #[serde(default)]
    secret_root: Option<PathBuf>,
    #[serde(default)]
    network: Option<crate::isolated_worker::adapter::NetworkConfiguration>,
    /// ローカル推論の束縛（#310）。省略時は推論を使えない。
    #[serde(default)]
    inference: Option<crate::isolated_worker::adapter::InferenceHostConfiguration>,
    resource_policy: Value,
    request_bytes: usize,
    response_bytes: usize,
    #[serde(default = "default_permission_bytes")]
    permission_bytes: usize,
    /// S1 retained Workers (#109). Absent = off (the default). Trusted Host
    /// configuration only: no package, guest or graph can enable it.
    #[serde(default)]
    s1_retention: Option<S1Retention>,
    /// The installer-placed compiled official module next to this file, if
    /// present. Not a configuration field; trusted only while protected.
    #[serde(skip)]
    installed_code: Option<PathBuf>,
    // The installed TSF bridge already requires all physical activity to end
    // before it accepts a result. This is selected by the launch mode.
    #[serde(skip)]
    wait_for_run_drain: bool,
    /// Dictionary learning store file (#415). The installed IME Host uses the
    /// data root's; a configuration file may name one (absolute). Absent = no
    /// learning. The file is opened when a plan with learning Nodes is activated.
    #[serde(default)]
    learning: Option<PathBuf>,
}
#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct S1Retention {
    /// Upper bound of retained S1 Workers of one active plan.
    max_workers: u32,
}
/// Retained S1 Workers of the installed IME Host (#261).
const INSTALLED_S1_WORKERS: u32 = 8;

impl Configuration {
    /// #498: from now on, a prepared index this process verified is read from
    /// a shared read-only mapping under `<data_root>/prepared` when an identical
    /// file can be published or found there. Unused files older than a week are
    /// removed; a file mapped by any Host cannot be. Only the installed IME
    /// Host calls this; other Hosts keep private copies.
    pub fn share_prepared_indexes(data_root: &Path) {
        let root = data_root.join("prepared");
        super::super::adapter::shared_index::sweep(
            &root,
            std::time::Duration::from_secs(7 * 24 * 60 * 60),
        );
        super::super::adapter::shared_index::set_shared_root(root);
    }

    /// Uses the same per-user catalog, permission book and resource roots as
    /// the Editor. The application layout is derived from the running binary.
    pub fn for_installed_ime(executable: &Path, data_root: &Path) -> Result<Self, CoreError> {
        let invalid = || error("external-config", "invalid installed IME configuration");
        let bin = executable.parent().ok_or_else(invalid)?;
        let application = bin.parent().ok_or_else(invalid)?;
        if !executable.is_absolute()
            || !data_root.is_absolute()
            || !bin
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("bin"))
            || !executable
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("diy-ime2-external-host.exe"))
        {
            return Err(invalid());
        }
        let settings = match File::open(data_root.join("settings.json")) {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(1024 * 1024 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| invalid())?;
                if bytes.len() > 1024 * 1024 {
                    return Err(invalid());
                }
                serde_json::from_slice::<BTreeMap<String, Value>>(&bytes).map_err(|_| invalid())?
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
            Err(_) => return Err(invalid()),
        };
        if settings.keys().any(|key| {
            !matches!(
                key.as_str(),
                "network" | "compiledCodeCache" | "rankedDictionary" | "inference"
            )
        }) {
            return Err(invalid());
        }
        let mut dictionary = json!({
            "root": data_root.join("dictionaries"), "referencePointer": "/path",
            "maxFileBytes": 1048576, "maxTotalBytes": 1048576, "maxFiles": 4, "budgetMs": 1000
        });
        if let Some(value) = settings.get("rankedDictionary") {
            let name = value.as_str().ok_or_else(invalid)?;
            if !name.ends_with(".diydict") || name.len() > 4096 {
                return Err(invalid());
            }
            dictionary["rankedDictionary"] = value.clone();
        }
        let mut manager = json!({
            "officialRoot": application.join("official"), "dataRoot": data_root.join("nodes"),
            "workspace": data_root.join("workers"), "worker": bin.join("diy-ime2-wasm-worker.exe"),
            "runtimeDll": application.join("runtime").join("wasmtime.dll"),
            "policy": {"processMemoryBytes": 536870912, "wasmMemoryBytes": 134217728,
                "fuelPerCall": 50000000, "walltimeMs": 30000, "terminationGraceMs": 5},
            "dictionaryBindings": {"dictionary": dictionary, "lattice": lattice_binding(data_root)}
        });
        // 利用者の設定は束縛と上限だけ。Worker・llama.cpp・作業フォルダーの場所はアプリの
        // 配置から決め、設定ファイルからは受け取らない。
        let inference = match settings.get("inference") {
            Some(value) => {
                let object = value.as_object().ok_or_else(invalid)?;
                if object
                    .keys()
                    .any(|key| !matches!(key.as_str(), "bindings" | "limits"))
                {
                    return Err(invalid());
                }
                json!({
                    "bindings": object.get("bindings").ok_or_else(invalid)?,
                    "limits": object.get("limits").ok_or_else(invalid)?,
                    "workspace": data_root.join("workers"), "data": data_root,
                    "worker": bin.join("diy-ime2-inference-worker.exe"),
                    "runtime": application.join("llama"),
                })
            }
            None => Value::Null,
        };
        if let Some(value) = settings.get("compiledCodeCache")
            && value.as_bool().ok_or_else(invalid)?
        {
            manager["compiledCodeCache"] = json!(data_root.join("code-cache"));
        }
        // S1（#261、2026-12-16 メンテナー承認）: 標準の形以外の構成でも、審査に通った Node を
        // 常駐 Worker で動かす。S1 は「1つは入力用に空ける」ので、物理枠は最大 Worker 数 + 1。
        // 保持バイトは、実行中の結果の予算（4 run × 1 MiB）を除いた残りを Worker の返信領域と
        // 辞書索引に使う。
        let mut config: Self = serde_json::from_value(json!({
            "packageManager": manager, "permissionRoot": data_root.join("permissions"),
            "secretRoot": data_root.join("secrets"), "network": settings.get("network"),
            "inference": inference,
            "resourcePolicy": {"maxActiveRuns": 4, "maxPhysicalJobs": INSTALLED_S1_WORKERS + 1,
                "maxObservers": 16, "maxQueuedJobs": 8, "maxQueuedInputBytes": 1048576,
                "maxRetainedRuns": 8, "maxRetainedBytes": 16777216,
                "maxResultBytesPerRun": 1048576, "retentionMs": 60000,
                "cancelGraceMs": 5, "maxDedupeEntries": 64, "maxTombstones": 64, "queueWaitMs": null},
            "s1Retention": {"maxWorkers": INSTALLED_S1_WORKERS},
            "requestBytes": 1048576, "responseBytes": 16777216
        })).map_err(|_| invalid())?;
        config.wait_for_run_drain = true;
        config.learning = Some(LearningStore::path_in(data_root));
        Ok(config)
    }

    pub fn read(path: &Path) -> Result<Self, CoreError> {
        let mut bytes = Vec::new();
        File::open(path)
            .map_err(|_| error("external-config", "Host configuration unavailable"))?
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| error("external-config", "Host configuration read failed"))?;
        if bytes.len() > 1024 * 1024 {
            return Err(error("external-config", "Host configuration too large"));
        }
        let mut config: Self = serde_json::from_slice(&bytes)
            .map_err(|_| error("external-config", "invalid Host configuration"))?;
        config.installed_code = path
            .parent()
            .filter(|_| path.is_absolute())
            .map(|directory| directory.join(super::super::adapter::INSTALLED_CODE_FILE))
            .filter(|file| file.is_file());
        if config.request_bytes == 0
            || config.response_bytes < 1024
            || config.request_bytes > u32::MAX as usize
        {
            return Err(error(
                "external-config",
                "invalid selected transport limits",
            ));
        }
        if config
            .s1_retention
            .is_some_and(|s1| s1.max_workers == 0 || s1.max_workers > 64)
        {
            return Err(error("external-config", "invalid S1 retention bound"));
        }
        if config
            .learning
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err(error(
                "external-config",
                "learning store path must be absolute",
            ));
        }
        Ok(config)
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    id: String,
    operation: Operation,
}
#[derive(Deserialize)]
#[serde(
    tag = "method",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Operation {
    TraceStart {},
    TraceStartDetailed {},
    TraceRead {
        after: String,
        limit: usize,
    },
    TraceStop {},
    TraceClear {},
    Definitions {},
    Status {},
    Saved {},
    Secrets {},
    SecretPut {
        id: String,
        value: SecretValue,
    },
    SecretDelete {
        id: String,
    },
    Prepare {
        graph: GraphArgument,
    },
    PrepareOfficialIme {
        graph: GraphArgument,
    },
    Approve {
        review_id: String,
        ids: Vec<String>,
        save: bool,
    },
    Activate {
        review_id: String,
    },
    Run {
        request: StartRequest,
    },
    GetRun {
        key: RunKey,
    },
    CancelRun {
        key: RunKey,
    },
    GetStart {
        start_key: DecimalId,
    },
    InvalidateInput {
        expected_plan_version: DecimalId,
        revision: u64,
    },
    CloseSession {},
    Cancel {
        request_id: String,
    },
    Protection {
        enabled: bool,
    },
    Revoke {
        id: String,
    },
    /// A commit the IME confirmed on a shown candidate list (#414/#415). Runs
    /// only the commit input through the learning stores of the active plan.
    #[serde(rename_all = "camelCase")]
    LearningCommit {
        start_key: DecimalId,
        expected_plan_version: DecimalId,
        sequence: u64,
        reading: String,
        surface: String,
        rank: u32,
        moved: bool,
        /// Branch per application route, fixed when the composition began
        /// (#473). The commit run's routes read it; it grants no write.
        #[serde(default)]
        routes: Option<std::collections::BTreeMap<String, String>>,
    },
    /// Erases everything learned in one learning target (#417), including
    /// writes still queued here or in other Hosts. Needs a configured store.
    LearningErase {
        target: String,
    },
    /// Personal dictionary (#418), for the Editor: one page of registered
    /// words, newest first, optionally filtered by `query` (literal text).
    PersonalList {
        dictionary: String,
        #[serde(default)]
        query: String,
        #[serde(default)]
        offset: usize,
        limit: usize,
    },
    /// Registers words, all or none. `dryRun` only counts (for an import preview).
    PersonalAdd {
        dictionary: String,
        words: Vec<PersonalWord>,
        #[serde(default)]
        dry_run: bool,
    },
    /// Replaces one registered word by another in one transaction.
    PersonalUpdate {
        dictionary: String,
        from: PersonalWord,
        to: PersonalWord,
    },
    PersonalDelete {
        dictionary: String,
        words: Vec<PersonalWord>,
    },
    /// Manual adjustments of a personal dictionary (#419), for the Editor:
    /// one page, newest first, optionally filtered by `query` (literal text).
    PersonalAdjustList {
        dictionary: String,
        #[serde(default)]
        query: String,
        #[serde(default)]
        offset: usize,
        limit: usize,
    },
    /// Sets weights / "do not show", all or none. Weight 0 and shown removes one.
    PersonalAdjustSet {
        dictionary: String,
        items: Vec<PersonalAdjustment>,
    },
    /// Deletes the adjustments of `words`, or all of them when `words` is null.
    /// Registered words and learning stay.
    PersonalAdjustDelete {
        dictionary: String,
        words: Option<Vec<PersonalWord>>,
    },
    Close {},
    /// Host-internal: end withdrawn work and release older permission
    /// generations. Never accepted from the wire.
    #[serde(skip)]
    ReleaseGenerations,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersonalWord {
    reading: String,
    surface: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersonalAdjustment {
    reading: String,
    surface: String,
    weight: i32,
    suppressed: bool,
}
impl PersonalAdjustment {
    fn adjustment(self) -> Adjustment {
        Adjustment {
            reading: self.reading,
            surface: self.surface,
            weight: self.weight,
            suppressed: self.suppressed,
        }
    }
}
impl PersonalWord {
    fn word(self) -> Word {
        Word {
            reading: self.reading,
            surface: self.surface,
        }
    }
}
type Output = Arc<Mutex<io::Stdout>>;
fn reply(output: &Output, id: &str, result: Result<Value, CoreError>, limit: usize) {
    let _ = publish(output, id, result, limit, None);
}
fn publish(
    output: &Output,
    id: &str,
    result: Result<Value, CoreError>,
    limit: usize,
    scope: Option<(&Controls, &Arc<()>, &CancellationToken)>,
) -> bool {
    let mut out = output.lock().unwrap_or_else(|p| p.into_inner());
    let result = if scope.is_some_and(|(controls, generation, cancel)| {
        controls.closing.load(Ordering::Acquire)
            || cancel.is_cancelled()
            || !Arc::ptr_eq(
                generation,
                &controls
                    .generation
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()),
            )
    }) {
        Err(error(
            "external-context-changed",
            "response withdrawn by protection/revocation",
        ))
    } else {
        result
    };
    let (bytes, public) = encode_response(id, result, limit);
    let written = out.write_all(&bytes).is_ok();
    let newline = out.write_all(b"\n").is_ok();
    let flushed = out.flush().is_ok();
    public && written && newline && flushed
}
fn encode_response(id: &str, result: Result<Value, CoreError>, limit: usize) -> (Vec<u8>, bool) {
    let value = match result {
        Ok(data) => {
            // Passing a Value to json! would rebuild the complete result tree.
            let mut response = json!({"id":id,"ok":true});
            response["data"] = data;
            response
        }
        Err(e) => json!({"id":id,"ok":false,"error":{"code":e.code,"message":e.message}}),
    };
    let bytes = serde_json::to_vec(&value).unwrap_or_default();
    let public = value["ok"] == true && bytes.len() <= limit;
    let bytes = if bytes.len() > limit {
        serde_json::to_vec(&json!({"id":id,"ok":false,"error":{"code":"external-response-limit","message":"response exceeds selected Host limit"}})).unwrap()
    } else {
        bytes
    };
    (bytes, public)
}
fn snapshot_data(
    mut snapshot: RunSnapshot,
    status: impl FnOnce() -> Result<Value, CoreError>,
) -> Result<Value, CoreError> {
    // A stale result must be null on the wire, even for a pending snapshot.
    let current = snapshot.current;
    if !current {
        snapshot.result = None;
    }
    // Serialize the envelope once. The port values already are JSON and can
    // move directly into the response, including large candidate lists.
    let ports = snapshot
        .result
        .as_mut()
        .map(|result| std::mem::take(&mut result.ports))
        .unwrap_or_default();
    let mut snapshot = serde_json::to_value(snapshot)
        .map_err(|_| error("external-result", "snapshot encoding failed"))?;
    if !current {
        snapshot["result"] = Value::Null;
    } else if !ports.is_empty() {
        snapshot["result"]["ports"] = Value::Array(
            ports
                .into_iter()
                .map(|ResolvedPort { endpoint, value }| {
                    let mut port = json!({"endpoint":endpoint});
                    port["value"] = value;
                    port
                })
                .collect(),
        );
    }
    let mut data = json!({});
    data["snapshot"] = snapshot;
    data["state"] = status()?;
    Ok(data)
}
#[derive(Default)]
struct Activity {
    active: Option<(String, CancellationToken, bool)>,
    committed: bool,
}
impl Activity {
    fn begin(&mut self, id: String, token: CancellationToken, preparing: bool) {
        debug_assert!(self.active.is_none());
        self.active = Some((id, token, preparing));
        self.committed = false;
    }
    fn request_cancel(&self, request_id: &str) -> Option<bool> {
        let (id, token, preparing) = self.active.as_ref()?;
        if self.committed || id != request_id {
            return None;
        }
        token.cancel();
        Some(*preparing)
    }
    fn mark_committed(&mut self, token: &CancellationToken) -> Result<(), CoreError> {
        if token.is_cancelled()
            || self
                .active
                .as_ref()
                .is_none_or(|(_, active, _)| !active.same_source(token))
        {
            return Err(error("external-cancelled", "preparation cancelled"));
        }
        self.committed = true;
        Ok(())
    }
    fn finish(&mut self, token: &CancellationToken) {
        if self
            .active
            .as_ref()
            .is_some_and(|(_, active, _)| active.same_source(token))
        {
            self.active = None;
            self.committed = false;
        }
    }
}
fn cancel(activity: &Mutex<Activity>) {
    if let Some((_, token, _)) = &activity.lock().unwrap_or_else(|p| p.into_inner()).active {
        token.cancel();
    }
}
struct Work {
    generation: Arc<()>,
    request: Request,
    cancel: CancellationToken,
    waited: bool,
}
struct Controls {
    generation: Mutex<Arc<()>>,
    book: PermissionBook,
    activity: Mutex<Activity>,
    result_read: Mutex<Option<(String, CancellationToken)>>,
    closing: AtomicBool,
    manual: AtomicBool,
    preserve_active: AtomicBool,
}
impl Controls {
    /// Apply withdrawals made by other Hosts exactly like local ones.
    fn sync_permissions(&self) {
        if self.book.sync() {
            self.preserve_active.store(false, Ordering::Release);
            *self.generation.lock().unwrap_or_else(|p| p.into_inner()) = Arc::new(());
            cancel(&self.activity);
        }
    }
}
/// Follow other Hosts' withdrawals even while this Host is idle or busy.
fn follow_permissions(controls: &Controls, sender: &mpsc::SyncSender<Work>) {
    let watch = Watch::open(controls.book.root());
    while !controls.closing.load(Ordering::Acquire) {
        controls.sync_permissions();
        if !controls.book.holds_older() {
            watch.wait(Duration::from_secs(1));
            continue;
        }
        // Only the owner of the sessions can confirm their physical end.
        let work = Work {
            generation: Arc::new(()),
            request: Request {
                id: String::new(),
                operation: Operation::ReleaseGenerations,
            },
            cancel: CancellationToken::default(),
            waited: false,
        };
        if sender.send(work).is_err() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn reader(
    controls: Arc<Controls>,
    output: Output,
    sender: mpsc::SyncSender<Work>,
    request_limit: usize,
    response_limit: usize,
) {
    let mut input = io::stdin().lock();
    loop {
        let mut header = [0u8; 12];
        if input.read_exact(&mut header).is_err() {
            break;
        }
        let length = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        if length == 0
            || length > request_limit
            || u64::from_le_bytes(header[4..].try_into().unwrap()) != 0
        {
            reply(
                &output,
                "",
                Err(error("external-frame", "invalid request framing")),
                response_limit,
            );
            break;
        }
        let mut bytes = SensitiveFrame(vec![0; length]);
        if input.read_exact(&mut bytes.0).is_err() {
            break;
        }
        // Decode only the correlation header; do not clone plaintext secret
        // fields into a generic JSON Value before strict operation decoding.
        #[derive(Deserialize)]
        struct Header {
            id: String,
        }
        let raw: Header = match serde_json::from_slice(&bytes.0) {
            Ok(value) => value,
            Err(_) => {
                reply(
                    &output,
                    "",
                    Err(error("external-request", "invalid JSON request")),
                    response_limit,
                );
                break;
            }
        };
        let Some(id) = Some(raw.id.as_str()).filter(|id| {
            !id.is_empty()
                && id.len() <= 64
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        }) else {
            reply(
                &output,
                "",
                Err(error("external-request", "invalid request ID")),
                response_limit,
            );
            break;
        };
        let request: Request = match serde_json::from_slice(&bytes.0) {
            Ok(request) => request,
            Err(_) => {
                reply(
                    &output,
                    id,
                    Err(error("external-request", "invalid request fields")),
                    response_limit,
                );
                continue;
            }
        };
        // The generic v2 representation must not erase duplicate keys.
        if matches!(
            &request.operation,
            Operation::Prepare {
                graph: GraphArgument::Document(_)
            } | Operation::PrepareOfficialIme {
                graph: GraphArgument::Document(_)
            }
        ) && super::super::adapter::unique_json(&bytes.0).is_err()
        {
            reply(
                &output,
                id,
                Err(error("graph-json", "ambiguous graph document")),
                response_limit,
            );
            continue;
        }
        let fast = match &request.operation {
            Operation::Cancel { request_id } => {
                if let Some((id, token)) = controls
                    .result_read
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .as_ref()
                    && id == request_id
                {
                    token.cancel();
                }
                let state = controls.activity.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(preparing) = state.request_cancel(request_id)
                    && preparing
                    && !controls.preserve_active.load(Ordering::Acquire)
                {
                    *controls
                        .generation
                        .lock()
                        .unwrap_or_else(|p| p.into_inner()) = Arc::new(());
                }
                Some(Ok(json!({"cancelRequested":true})))
            }
            Operation::Protection { enabled } => {
                controls.preserve_active.store(false, Ordering::Release);
                *controls
                    .generation
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = Arc::new(());
                controls.manual.store(*enabled, Ordering::Release);
                cancel(&controls.activity);
                controls.book.set_protection(*enabled, false);
                Some(Ok(json!({"protected":enabled})))
            }
            Operation::Revoke { id } => {
                controls.preserve_active.store(false, Ordering::Release);
                *controls
                    .generation
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = Arc::new(());
                cancel(&controls.activity);
                match controls.book.revoke_id(id) {
                    Err(error) => Some(Err(error)),
                    Ok(withdrawal) => {
                        // Waiting must not delay protection, cancellation or EOF.
                        let book = controls.book.clone();
                        let output = output.clone();
                        let id = request.id.clone();
                        std::thread::spawn(move || {
                            let complete = withdrawal.announced && book.confirm(WITHDRAWAL_WAIT);
                            let mut data = json!({"revoked":true,"complete":complete});
                            if withdrawal.deferred {
                                data["deferred"] = json!(true);
                            }
                            let result = Ok(data);
                            reply(&output, &id, result, response_limit);
                        });
                        continue;
                    }
                }
            }
            Operation::Close {} => break,
            _ => None,
        };
        if let Some(result) = fast {
            reply(&output, &request.id, result, response_limit);
            continue;
        }
        if matches!(request.operation, Operation::GetRun { .. }) {
            let mut read = controls
                .result_read
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if read.is_some() {
                drop(read);
                reply(
                    &output,
                    &request.id,
                    Err(error("external-busy", "another result read is pending")),
                    response_limit,
                );
                continue;
            }
            let token = CancellationToken::default();
            let generation = controls
                .generation
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            *read = Some((request.id.clone(), token.clone()));
            let work = Work {
                generation,
                request,
                cancel: token,
                waited: false,
            };
            match sender.try_send(work) {
                Ok(()) => (),
                Err(mpsc::TrySendError::Full(work)) => {
                    *read = None;
                    drop(read);
                    reply(
                        &output,
                        &work.request.id,
                        Err(error("external-busy", "Host request queue is busy")),
                        response_limit,
                    );
                }
                Err(mpsc::TrySendError::Disconnected(_)) => return,
            }
            continue;
        }
        let mut state = controls.activity.lock().unwrap_or_else(|p| p.into_inner());
        if state.active.is_some() {
            drop(state);
            reply(
                &output,
                &request.id,
                Err(error("external-busy", "another Host operation is settling")),
                response_limit,
            );
            continue;
        }
        let token = CancellationToken::default();
        state.begin(
            request.id.clone(),
            token.clone(),
            matches!(
                request.operation,
                Operation::Prepare { .. }
                    | Operation::PrepareOfficialIme { .. }
                    | Operation::Activate { .. }
            ),
        );
        drop(state);
        let generation = controls
            .generation
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if sender
            .send(Work {
                generation,
                request,
                cancel: token,
                waited: false,
            })
            .is_err()
        {
            return;
        }
    }
    controls.closing.store(true, Ordering::Release);
    cancel(&controls.activity);
    controls.book.set_protection(true, true);
    *controls
        .generation
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Arc::new(());
    let generation = controls
        .generation
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let _ = sender.send(Work {
        generation,
        request: Request {
            id: String::new(),
            operation: Operation::Close {},
        },
        cancel: CancellationToken::default(),
        waited: false,
    });
}
// The source cannot be reconstructed from the v1 projection. Keep the
// validated source and exact projection together for the plan lifetime.
struct WiringEvidence {
    _source: GraphDocument,
    _effective: Graph,
    _inputs: Vec<DictionaryInput>,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum GraphArgument {
    Legacy(Graph),
    Document(Value),
}
struct PlanEvidence {
    wiring: Option<WiringEvidence>,
    used: BTreeMap<String, String>,
    context: Arc<()>,
    activities: Vec<super::super::adapter::WasmNode>,
    official: Option<StaticOfficialPipeline>,
}
impl PlanEvidence {
    fn transactional(&self) -> bool {
        self.official.is_some() || self.wiring.is_some()
    }
    fn current(&self, catalog: &CatalogSnapshot, generation: &Arc<()>) -> bool {
        Arc::ptr_eq(&self.context, generation)
            && self.used.iter().all(|(id, hash)| {
                catalog.entries.iter().any(|entry| {
                    &entry.manifest.package_id == id && &entry.authorization_sha256 == hash
                })
            })
    }
}
struct PendingPlan {
    review_id: String,
    session: PendingPermissionSession,
    evidence: PlanEvidence,
    s1_dictionary: Vec<(Vec<String>, DictionaryCompanions)>,
    /// Nodes that run only when their application route is selected (#472).
    s1_on_first_input: std::collections::BTreeSet<String>,
    learning: Option<LearningWiring>,
    /// Personal dictionaries the plan reads (#418).
    personal: std::collections::BTreeSet<String>,
}
struct ActivePlan {
    session: PermissionSession,
    evidence: PlanEvidence,
    retained: Option<super::super::adapter::RetainedOwner>,
    s1: S1Plan,
    learning: Option<LearningWiring>,
}
/// S1 Owners of one active plan (#109). Dropped with the plan: each Owner
/// stops its Worker and waits for the actual exit and cleanup.
#[derive(Default)]
struct S1Plan {
    owners: Vec<(String, super::super::adapter::RetainedOwner)>,
    /// Owners whose Worker starts with the Node's first input (#472).
    on_first_input: std::collections::BTreeSet<String>,
    records: Vec<super::super::adapter::S1Record>,
    refused: Vec<super::super::adapter::S1Refusal>,
}
impl S1Plan {
    fn all_owners(&self) -> impl Iterator<Item = &super::super::adapter::RetainedOwner> {
        self.owners.iter().map(|(_, owner)| owner)
    }
}
struct Runner {
    catalog: Catalog,
    verifier: PackageVerifier,
    vault: Option<SecretVault>,
    book: PermissionBook,
    controls: Arc<Controls>,
    host: ExecutionHost,
    service: ExecutionService,
    gate: ExecutionGate,
    pending: Option<PendingPlan>,
    session: Option<ActivePlan>,
    official_assets: Option<(PathBuf, PackageLimits)>,
    ranked_dictionary: Option<String>,
    retired: Vec<super::super::adapter::ProcessActivity>,
    /// Withdrawn work whose physical end has not been observed yet.
    settling: bool,
    s1_retention: Option<S1Retention>,
    learning: Learning,
}
/// Dictionary learning of this Host process (#415).
struct Learning {
    path: Option<PathBuf>,
    store: Option<LearningStore>,
    /// Unique per Host process: commit ids of two processes never collide.
    instance: String,
    /// Commits are numbered by the IME from 1 per connection; never reused.
    last_sequence: u64,
}
/// The store read by `learn.lookup` (memory only, never waits on the disk).
struct StoreBackend(LearningStore);
impl LearningBackend for StoreBackend {
    fn lookup(&self, target: &str, reading: &str, surfaces: &[&str]) -> Option<Vec<u32>> {
        match self.0.lookup(target, reading, surfaces) {
            Lookup::Counts(counts) => Some(counts),
            Lookup::NotReady | Lookup::Unavailable => None,
        }
    }
    fn spans(&self, target: &str, readings: &[&str]) -> Option<Vec<Vec<(String, u32)>>> {
        self.0.spans(target, readings)
    }
}
/// The personal dictionary read by `personal.lookup` (memory only).
struct PersonalStore(LearningStore);
impl PersonalBackend for PersonalStore {
    fn words(&self, dictionary: &str, reading: &str) -> Option<Vec<String>> {
        match self.0.personal_lookup(dictionary, reading) {
            PersonalLookup::Words(words) => Some(words),
            PersonalLookup::NotReady | PersonalLookup::Unavailable => None,
        }
    }
    fn adjustments(
        &self,
        dictionary: &str,
        reading: &str,
        surfaces: &[&str],
    ) -> Option<Vec<(i32, bool)>> {
        match self.0.personal_adjustments(dictionary, reading, surfaces) {
            AdjustLookup::Values(values) => Some(values),
            AdjustLookup::NotReady | AdjustLookup::Unavailable => None,
        }
    }
    fn span_adjustments(
        &self,
        dictionary: &str,
        readings: &[&str],
    ) -> Option<Vec<Vec<(String, i32, bool)>>> {
        self.0.span_adjustments(dictionary, readings)
    }
}
/// How long one commit run may take before it is dropped.
const COMMIT_RUN_WAIT: Duration = Duration::from_millis(1500);
/// Packages one verification lane checks in order: kind, package and configs.
type VerifyGroup = Vec<(String, (Package, Vec<Value>))>;
type VerifyLane = Vec<VerifyGroup>;

impl Learning {
    /// The store, opened on first use. None when this Host has no store file.
    fn store(&mut self) -> Option<&LearningStore> {
        let path = self.path.as_ref()?;
        Some(self.store.get_or_insert_with(|| {
            let store = LearningStore::open(path.clone());
            install_backend(Arc::new(StoreBackend(store.clone())));
            install_personal_backend(Arc::new(PersonalStore(store.clone())));
            store
        }))
    }
    /// Opens the store on the first plan that learns, and starts loading its targets.
    fn open(&mut self, wiring: &LearningWiring) {
        let Some(store) = self.store() else {
            return;
        };
        for target in wiring.targets() {
            store.preload(&target);
        }
    }
    /// Opens the store on the first plan with personal dictionaries and starts loading them.
    fn open_personal(&mut self, dictionaries: &std::collections::BTreeSet<String>) {
        if dictionaries.is_empty() {
            return;
        }
        let Some(store) = self.store() else {
            return;
        };
        for dictionary in dictionaries {
            store.preload_personal(dictionary);
            store.preload_adjustments(dictionary);
        }
    }
    /// Runs one personal-dictionary request from the Editor (#418).
    fn personal(&mut self, operation: Operation) -> Result<Value, CoreError> {
        let store = self.store().ok_or_else(|| {
            error(
                "personal-unavailable",
                "this Host has no personal dictionary store configured",
            )
        })?;
        let edit_error = |failure: EditError| match failure {
            EditError::Invalid => error("personal-invalid", "invalid dictionary name or word"),
            EditError::Missing => error("personal-missing", "the word is not registered"),
            EditError::Exists => error("personal-exists", "the word is already registered"),
            EditError::Full => error(
                "personal-full",
                "the personal dictionary has reached its word limit",
            ),
            EditError::Busy => error("personal-busy", "the store is busy; try again"),
            EditError::Unavailable => error(
                "personal-unavailable",
                "the personal dictionary is unavailable",
            ),
        };
        match operation {
            Operation::PersonalList {
                dictionary,
                query,
                offset,
                limit,
            } => {
                let page = store
                    .personal_list(&dictionary, &query, offset, limit, PERSONAL_WAIT)
                    .map_err(edit_error)?;
                let entries: Vec<Value> = page
                    .entries
                    .into_iter()
                    .map(|e| {
                        json!({"reading":e.reading,"surface":e.surface,"created":e.created,"updated":e.updated})
                    })
                    .collect();
                Ok(
                    json!({"total":page.total,"entries":entries,"limit":super::learning::MAX_WORDS_PER_DICTIONARY}),
                )
            }
            Operation::PersonalAdd {
                dictionary,
                words,
                dry_run,
            } => {
                let words = words.into_iter().map(PersonalWord::word).collect();
                let added = store
                    .personal_add(&dictionary, words, dry_run, PERSONAL_WAIT)
                    .map_err(edit_error)?;
                Ok(json!({"added":added.added,"existing":added.existing,"dryRun":dry_run}))
            }
            Operation::PersonalUpdate {
                dictionary,
                from,
                to,
            } => {
                store
                    .personal_update(&dictionary, from.word(), to.word(), PERSONAL_WAIT)
                    .map_err(edit_error)?;
                Ok(json!({"updated":true}))
            }
            Operation::PersonalDelete { dictionary, words } => {
                let words = words.into_iter().map(PersonalWord::word).collect();
                let deleted = store
                    .personal_delete(&dictionary, words, PERSONAL_WAIT)
                    .map_err(edit_error)?;
                Ok(json!({"deleted":deleted}))
            }
            Operation::PersonalAdjustList {
                dictionary,
                query,
                offset,
                limit,
            } => {
                let page = store
                    .adjust_list(&dictionary, &query, offset, limit, PERSONAL_WAIT)
                    .map_err(edit_error)?;
                let entries: Vec<Value> = page
                    .entries
                    .into_iter()
                    .map(|e| {
                        let a = e.adjustment;
                        json!({"reading":a.reading,"surface":a.surface,"weight":a.weight,"suppressed":a.suppressed,"updated":e.updated})
                    })
                    .collect();
                Ok(
                    json!({"total":page.total,"entries":entries,"limit":super::learning::MAX_ADJUSTMENTS_PER_DICTIONARY}),
                )
            }
            Operation::PersonalAdjustSet { dictionary, items } => {
                let items = items
                    .into_iter()
                    .map(PersonalAdjustment::adjustment)
                    .collect();
                let set = store
                    .adjust_set(&dictionary, items, PERSONAL_WAIT)
                    .map_err(|failure| match failure {
                        EditError::Full => error(
                            "personal-full",
                            "the personal dictionary has reached its adjustment limit",
                        ),
                        other => edit_error(other),
                    })?;
                Ok(json!({"set":set.set,"removed":set.removed}))
            }
            Operation::PersonalAdjustDelete { dictionary, words } => {
                let words = words.map(|words| words.into_iter().map(PersonalWord::word).collect());
                let deleted = store
                    .adjust_delete(&dictionary, words, PERSONAL_WAIT)
                    .map_err(edit_error)?;
                Ok(json!({"deleted":deleted}))
            }
            _ => Err(error("external-request", "unexpected operation")),
        }
    }
    /// Erases one target. The store answers after the erase is committed.
    fn erase(&mut self, target: &str) -> Result<Value, CoreError> {
        if !crate::learning::valid_target(target) {
            return Err(error("learning-target", "invalid learning target name"));
        }
        let store = self.store().ok_or_else(|| {
            error(
                "learning-unavailable",
                "this Host has no learning store configured",
            )
        })?;
        store
            .erase(target, LEARNING_ERASE_WAIT)
            .map_err(|_| error("learning-erase", "the learning could not be erased"))?;
        Ok(json!({"erased": true}))
    }
}
/// How long a personal-dictionary request may wait for the store thread.
const PERSONAL_WAIT: Duration = Duration::from_secs(10);
/// How long erasing may wait for the store thread (and other Hosts' writes).
const LEARNING_ERASE_WAIT: Duration = Duration::from_secs(10);
/// What a learning store receives from one commit run: the committed surface,
/// or nothing (an empty Choice or no output). Anything else is refused.
fn stored_surface(value: &Value, commit: &CommitData) -> Result<bool, ()> {
    match value["status"].as_str() {
        Some("no-output") => return Ok(false),
        Some("data") => {}
        _ => return Err(()),
    }
    let packet = crate::Packet::deserialize(&value["packet"]).map_err(|_| ())?;
    packet.validate().map_err(|_| ())?;
    match packet.root {
        crate::Candidate::Choice { options } if options.is_empty() => Ok(false),
        crate::Candidate::Text { text, meta }
            if text == commit.surface
                && meta
                    .as_ref()
                    .and_then(|meta| meta.reading.as_deref())
                    .is_none_or(|reading| reading == commit.reading) =>
        {
            Ok(true)
        }
        _ => Err(()),
    }
}
impl Runner {
    /// Runs the commit input of the active plan through its learning stores and
    /// queues one count per learning target (#415). The disk write happens later
    /// on the store thread. Nothing is kept when the commit run fails.
    fn learning_commit(
        &mut self,
        start_key: DecimalId,
        expected_plan_version: DecimalId,
        sequence: u64,
        commit: CommitData,
    ) -> Result<Value, CoreError> {
        let refused = |reason: &str| Ok(json!({"learned": 0, "reason": reason}));
        let Some(active) = &self.session else {
            return Err(error("external-session", "an active plan is required"));
        };
        let Some(wiring) = active.learning.as_ref().filter(|w| !w.stores.is_empty()) else {
            return refused("no-store");
        };
        let Some(store) = self.learning.store.clone() else {
            return refused("unavailable");
        };
        if sequence <= self.learning.last_sequence || commit.rank >= 1024 {
            return refused("duplicate");
        }
        self.learning.last_sequence = sequence;
        for owner in active.retained.iter().chain(active.s1.all_owners()) {
            owner.witness_terminal(active.session.controller());
        }
        let controller = active.session.controller().clone();
        let targets = wiring.commit_targets();
        let stores = wiring.stores.clone();
        let scope = begin_commit(commit.clone());
        let receipt = controller.start_run(StartRequest {
            start_key,
            expected_plan_version,
            targets,
            input: None,
            run_budget_ms: None,
            job_budgets: Vec::new(),
        })?;
        let deadline = std::time::Instant::now() + COMMIT_RUN_WAIT;
        let result = loop {
            let snapshot = controller.get_run(&receipt.key)?;
            let idle = snapshot.physical.running == 0
                && snapshot.physical.cancel_requested == 0
                && snapshot.physical.stalled == 0
                && snapshot.physical.queued == 0;
            if snapshot.state == RunPhase::Terminal && idle {
                break snapshot.result;
            }
            if std::time::Instant::now() >= deadline {
                let _ = controller.cancel_run(&receipt.key);
                break None;
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        drop(scope);
        let Some(result) = result.filter(|r| r.reason == TerminalReason::Completed) else {
            return refused("run-failed");
        };
        // One count per learning target, however many stores name it.
        let mut learned = std::collections::BTreeSet::new();
        for node in &stores {
            let Some(port) = result.ports.iter().find(|p| p.endpoint == node.source) else {
                return refused("run-failed");
            };
            match stored_surface(&port.value, &commit) {
                Ok(true) => {
                    learned.insert(node.target.clone());
                }
                Ok(false) => {}
                // The rule asked to store a word that was not committed.
                Err(()) => return refused("rejected"),
            }
        }
        // Protection or a withdrawal that began during the run keeps nothing.
        if self.controls.manual.load(Ordering::Acquire)
            || self.controls.closing.load(Ordering::Acquire)
            || controller.control_state().is_err()
        {
            return refused("protected");
        }
        let mut queued = 0;
        for (index, target) in learned.into_iter().enumerate() {
            let record = Record {
                id: format!("{}-{sequence}-{index}", self.learning.instance),
                target,
                reading: commit.reading.clone(),
                surface: commit.surface.clone(),
            };
            if store.record(record).is_ok() {
                queued += 1;
            }
        }
        Ok(json!({"learned": queued}))
    }
}
impl Runner {
    fn retire(&mut self, active: ActivePlan) {
        self.retired.extend(
            active
                .evidence
                .activities
                .iter()
                .map(|node| node.process_activity()),
        );
        drop(active);
    }
    fn retire_active(&mut self) {
        self.controls
            .preserve_active
            .store(false, Ordering::Release);
        if let Some(active) = self.session.take() {
            self.retire(active);
        }
    }
    fn reconcile(&mut self) -> Result<(), CoreError> {
        let generation = self
            .controls
            .generation
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let snapshot = match self.catalog.reconcile_snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.pending.take();
                self.retire_active();
                return Err(error);
            }
        };
        if self
            .pending
            .as_ref()
            .is_some_and(|p| !p.evidence.current(&snapshot, &generation) || !p.session.is_current())
        {
            self.pending.take();
        }
        if self.session.as_ref().is_some_and(|s| {
            !s.evidence.current(&snapshot, &generation)
                || s.session.controller().control_state().is_err()
        }) {
            self.retire_active();
        }
        self.retired.retain(|activity| activity.is_live());
        Ok(())
    }
    fn stop(&mut self) {
        self.pending.take();
        self.retire_active();
        while {
            let u = self.host.usage();
            u.physical_jobs != 0 || u.queued_jobs != 0 || u.active_runs != 0
        } {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.retired.clear();
    }
    /// Release older permission generations once no work started under them is
    /// physically alive. Retried by [`follow_permissions`] until then; never
    /// waits, so status, cancellation and other requests stay answered.
    fn release_generations(&mut self) {
        let release = self.book.begin_release();
        let secrets_changed = self.vault.as_mut().is_some_and(SecretVault::reload);
        if release.drain || secrets_changed {
            self.pending.take();
            self.retire_active();
            self.settling = true;
        }
        if self.settling {
            let u = self.host.usage();
            if u.physical_jobs != 0 || u.queued_jobs != 0 || u.active_runs != 0 {
                return;
            }
            self.settling = false;
            self.retired.clear();
        }
        self.retired.retain(|activity| activity.is_live());
        if self.retired.is_empty() {
            self.book.finish_release(release);
        }
    }
    /// Other Hosts must not keep using a replaced or deleted secret.
    fn announce_secret(&mut self) -> Result<bool, CoreError> {
        self.book.advance()?;
        self.release_generations();
        Ok(self.book.confirm(WITHDRAWAL_WAIT))
    }
    fn status(&self) -> Result<Value, CoreError> {
        let protected = self.controls.manual.load(Ordering::Acquire);
        let worker_processes = self
            .session
            .iter()
            .map(|s| &s.evidence)
            .chain(self.pending.iter().map(|p| &p.evidence))
            .flat_map(|e| &e.activities)
            .map(|n| n.active_processes())
            .sum::<u64>()
            + self
                .retired
                .iter()
                .map(|activity| activity.count())
                .sum::<u64>();
        let usage = self.host.usage();
        let retained = self.session.as_ref().and_then(|s| s.retained.as_ref());
        let retained_physical = retained
            .map_or(0, |owner| owner.physical_jobs())
            .min(usage.physical_jobs);
        let status = json!({"phase":if protected{"protected"}else if self.session.is_some(){"ready"}else if self.pending.is_some(){"review"}else{"empty"},"protected":protected,
   "sessionEpoch":self.session.as_ref().map(|s|s.session.session_epoch()).or_else(||self.pending.as_ref().map(|p|p.session.session_epoch())),
   "state":self.session.as_ref().map(|s|s.session.controller().control_state().and_then(|state|crate::execution_control::protocol::WireState::from_control(state,None))).transpose()?,
   "reviewId":self.pending.as_ref().map(|p|&p.review_id),"physical":usage,"workerProcesses":worker_processes,
   "retainedWorker":{"physicalJobs":retained_physical,"ready":retained.is_some_and(|owner|owner.ready()),
   "processId":retained.and_then(|owner|owner.process_id()),"generation":retained.map_or(0,|owner|owner.generation()),
   "activeInput":retained.is_some_and(|owner|owner.active_input()),"decodedReplies":retained.map_or(0,|owner|owner.decoded_replies())}});
        let mut status = status;
        // Present only when S1 is configured, so the default status is unchanged.
        if self.s1_retention.is_some() {
            let s1 = self.session.as_ref().map(|active| &active.s1);
            status["s1"] = json!({
                "qualified": s1.map_or(&[][..], |s| &s.records[..]),
                "refused": s1.map_or(&[][..], |s| &s.refused[..]),
                "workers": s1.map_or_else(Vec::new, |s| s.owners.iter().map(|(id, owner)| json!({
                    "nodeId": id,
                    "physicalJobs": owner.physical_jobs(),
                    "ready": owner.ready(),
                    "processId": owner.process_id(),
                    "generation": owner.generation(),
                    "activeInput": owner.active_input(),
                    "decodedReplies": owner.decoded_replies(),
                    "onFirstInput": s.on_first_input.contains(id),
                })).collect()),
            });
        }
        Ok(status)
    }
    /// Qualify and install S1 Owners for the Nodes of one activated plan.
    /// Owners wait for [`RetainedOwner::start`]; none starts a Worker here.
    fn install_s1(
        &self,
        candidates: &[(String, super::super::adapter::WasmNode, Value, S1Capability)],
        bound: S1Retention,
        controller: &super::super::adapter::GuardedController,
        on_first_input: &std::collections::BTreeSet<String>,
    ) -> Result<S1Plan, CoreError> {
        // Retained Workers must never starve input admission: keep one
        // physical slot for a callback or an S0 execution, and keep the result
        // budget of every admissible run outside the Workers' reply workspace.
        let policy = self.host.policy();
        let per_worker = super::super::adapter::RetainedOwner::s1_reply_limit(&self.host) * 2;
        let mut byte_room = policy.max_retained_bytes.saturating_sub(
            policy
                .max_active_runs
                .saturating_mul(policy.max_result_bytes_per_run),
        );
        let capacity = (bound.max_workers as u64)
            .min(policy.max_physical_jobs.saturating_sub(1))
            .min(byte_room / per_worker.max(1)) as usize;
        // Route Nodes (#472) hold nothing until their first input, so up to
        // twice the bound may be installed; the shared pool keeps the Workers
        // that actually live within the bound. Other Nodes start at once and
        // take their slots first.
        let (qualified, mut refused) = super::super::adapter::s1_qualify_plan(
            candidates
                .iter()
                .map(|(id, node, config, capability)| (id.as_str(), node, config, *capability)),
            capacity.saturating_mul(2),
        );
        let pool = std::sync::Arc::new(super::super::adapter::S1Pool::default());
        let total_room = byte_room;
        let mut eager = 0usize;
        let mut plan = S1Plan::default();
        for entry in qualified {
            let bytes = per_worker.saturating_add(entry.resource_bytes);
            let lazy = on_first_input.contains(&entry.record.node_id);
            if bytes > byte_room.max(if lazy { total_room } else { 0 })
                || (!lazy && eager >= capacity)
            {
                refused.push(super::super::adapter::S1Refusal {
                    node_id: entry.record.node_id,
                    reason: "worker-capacity",
                });
                continue;
            }
            match super::super::adapter::RetainedOwner::install_s1(
                self.host.clone(),
                controller.clone(),
                &entry,
                lazy.then(|| (pool.clone(), bytes)),
            )? {
                Some(owner) => {
                    if lazy {
                        plan.on_first_input.insert(entry.record.node_id.clone());
                    } else {
                        byte_room -= bytes;
                        eager += 1;
                    }
                    plan.owners.push((entry.record.node_id.clone(), owner));
                    plan.records.push(entry.record);
                }
                None => refused.push(super::super::adapter::S1Refusal {
                    node_id: entry.record.node_id,
                    reason: "host-policy",
                }),
            }
        }
        // No Owner has started yet: they wait for `start` after activation.
        pool.set(capacity.saturating_sub(eager) as u64, byte_room);
        plan.refused = refused;
        Ok(plan)
    }
    fn prepare(
        &mut self,
        argument: GraphArgument,
        cancel: CancellationToken,
        require_official: bool,
    ) -> Result<Value, CoreError> {
        let incoming = match &argument {
            GraphArgument::Legacy(g) if g.version == 1 => false,
            GraphArgument::Document(v) if v["version"] == 2 || v["version"] == 3 => true,
            _ => return Err(error("graph-json", "invalid graph document")),
        };
        let generation = self
            .controls
            .generation
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        // A failed review must not displace an approved dictionary snapshot.
        self.reconcile()?;
        if self
            .session
            .as_ref()
            .is_some_and(|s| incoming || s.evidence.transactional())
        {
            self.controls.preserve_active.store(true, Ordering::Release);
            self.pending.take();
        } else {
            self.stop();
        }
        if cancel.is_cancelled() {
            return Err(error("external-cancelled", "preparation cancelled"));
        }
        let snapshot = match self.catalog.snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.pending.take();
                self.retire_active();
                return Err(error);
            }
        };
        let mut grouped: BTreeMap<String, (Package, Vec<Value>)> = BTreeMap::new();
        let (legacy, document) = match argument {
            GraphArgument::Legacy(graph) => (Some(graph), None),
            GraphArgument::Document(value) => {
                let text = serde_json::to_string(&value)
                    .map_err(|_| error("graph-json", "invalid graph document"))?;
                (None, Some(GraphDocument::from_json(&text)?))
            }
        };
        let nodes = match &document {
            Some(d) => d.processing_nodes(),
            None => &legacy.as_ref().expect("legacy graph").nodes,
        };
        for node in nodes {
            if crate::builtins::is_system_node_kind(node.kind.as_str()) {
                continue;
            }
            if !grouped.contains_key(&node.kind) {
                let entry = snapshot
                    .entries
                    .iter()
                    .find(|e| e.manifest.node.kind == node.kind)
                    .ok_or_else(|| {
                        error("external-package-missing", "graph Node is not installed")
                    })?;
                grouped.insert(
                    node.kind.clone(),
                    (
                        self.catalog.read_installed(&entry.manifest.package_id)?,
                        vec![],
                    ),
                );
            }
            let (package, _) = &grouped[&node.kind];
            if package.manifest().node.kind != node.kind
                || package.manifest().node.version != node.version
            {
                return Err(error(
                    "external-package-version",
                    "installed definition differs from graph",
                ));
            }
        }
        let (mut graph, inputs) = if let Some(doc) = &document {
            let packages = nodes
                .iter()
                .filter_map(|n| grouped.get(&n.kind).map(|(p, _)| (n.id.clone(), p)))
                .collect();
            doc.review(&packages, self.verifier.dictionary_provider())?
                .into_parts()
        } else {
            (legacy.expect("legacy graph"), Vec::new())
        };
        // Nodes of an application route run only when it is selected (#472).
        let s1_on_first_input = crate::route::conditional_nodes(&graph.nodes, &graph.edges);
        if require_official && let Some(path) = &self.ranked_dictionary {
            for node in &mut graph.nodes {
                if !inputs.iter().any(|i| i.consumer.node == node.id)
                    && node.kind == "text.dictionary-exact"
                    && node.version == 1
                    && (node.config.is_none()
                        || node.config.as_ref() == Some(&json!({"path":"dictionary.tsv"})))
                {
                    node.config = Some(json!({"path":path}));
                }
            }
        }
        let ranked_requested = self.ranked_dictionary.as_deref().is_some_and(|path| {
            graph.nodes.iter().any(|node| {
                node.config
                    .as_ref()
                    .and_then(|config| config.get("path"))
                    .and_then(Value::as_str)
                    == Some(path)
            })
        });
        for node in &graph.nodes {
            let Some((package, configs)) = grouped.get_mut(&node.kind) else {
                continue;
            };
            configs.push(
                node.config
                    .clone()
                    .unwrap_or_else(|| package.manifest().node.default_config.clone()),
            );
        }
        if !inputs.is_empty()
            && (!self.verifier.supports_dictionary_ranges() || self.official_assets.is_none())
        {
            return Err(error(
                "unsupported-binding",
                "wired dictionaries require a bounded Worker and pinned companions",
            ));
        }
        let preparation_slot = if grouped.is_empty() {
            None
        } else {
            Some(self.host.try_reserve(ResourceUsage {
                physical_jobs: 1,
                ..ResourceUsage::default()
            })?)
        };
        // The compiled state is shared by module hash. Keep all packages of
        // one module on one lane so they cannot race compilation, and batch
        // their describe/validate calls in a fresh Worker when supported.
        let mut modules = BTreeMap::<String, VerifyGroup>::new();
        for (kind, item) in grouped {
            let hash = item.0.manifest().module_sha256.clone();
            modules.entry(hash).or_default().push((kind, item));
        }
        // Each additional lane holds a physical reservation until it joins.
        let mut lanes = Vec::new();
        for _ in 1..modules.len() {
            match self.host.try_reserve(ResourceUsage {
                physical_jobs: 1,
                ..ResourceUsage::default()
            }) {
                Ok(slot) => lanes.push(slot),
                Err(_) => break,
            }
        }
        let lane_count = 1 + lanes.len();
        let mut work: Vec<VerifyLane> = (0..lane_count).map(|_| Vec::new()).collect();
        for (index, group) in modules.into_values().enumerate() {
            work[index % lane_count].push(group);
        }
        let verifier = &self.verifier;
        let vault = self.vault.as_ref();
        let gate = &self.gate;
        let results: Vec<Result<Vec<(String, VerifiedPackage)>, CoreError>> =
            std::thread::scope(|scope| {
                let handles: Vec<_> = work
                    .into_iter()
                    .filter(|lane| !lane.is_empty())
                    .map(|lane| {
                        let cancel = cancel.clone();
                        scope.spawn(move || {
                            let mode = if require_official
                                && let [first, second] = lane.as_slice()
                                && let (Some((_, (a, _))), Some((_, (b, _)))) =
                                    (first.first(), second.first())
                            {
                                verifier.prepare_session_pair(a, b, &cancel)
                            } else {
                                Default::default()
                            };
                            let mut proofs = Vec::new();
                            for group in lane {
                                let (kinds, items): (Vec<_>, Vec<_>) = group.into_iter().unzip();
                                if let Some(verified) = verifier.verify_batch_with_vault(
                                    &items,
                                    mode,
                                    gate.clone(),
                                    cancel.clone(),
                                    vault,
                                )? {
                                    proofs.extend(kinds.into_iter().zip(verified));
                                } else {
                                    for (kind, (package, configs)) in kinds.into_iter().zip(items) {
                                        let proof = verifier.verify_configs_with_vault(
                                            package,
                                            configs,
                                            gate.clone(),
                                            cancel.clone(),
                                            vault,
                                        )?;
                                        proofs.push((kind, proof));
                                    }
                                }
                            }
                            Ok(proofs)
                        })
                    })
                    .collect();
                // Every lane is joined: no verification outlives this call.
                handles
                    .into_iter()
                    .map(|handle| {
                        handle.join().unwrap_or_else(|_| {
                            Err(error("external-prepare", "package verification failed"))
                        })
                    })
                    .collect()
            });
        let mut verified = BTreeMap::new();
        for result in results {
            verified.extend(result?);
        }
        // Every isolated validation call returns after its actual exit/cleanup.
        drop(lanes);
        drop(preparation_slot);
        let external = graph
            .nodes
            .iter()
            .filter_map(|n| verified.get(&n.kind).map(|p| (n.id.clone(), p.clone())))
            .collect();
        let (mut plan, official) = if let Some((root, limits)) = &self.official_assets {
            OfficialGraphReview::capture_with_ranked_dictionary(
                &graph,
                &external,
                root,
                limits,
                cancel.clone(),
                self.ranked_dictionary.as_deref(),
            )?
            .into_parts()
        } else {
            (
                PermissionPlan::capture_with_cancel(&graph, &external, cancel.clone())?,
                None,
            )
        };
        if cancel.is_cancelled() {
            return Err(error("external-cancelled", "preparation cancelled"));
        }
        if require_official && official.is_none() {
            return Err(error(
                "external-official",
                "the pinned official IME pipeline is required",
            ));
        }
        let ranked = official
            .as_ref()
            .is_some_and(StaticOfficialPipeline::uses_ranked_dictionary);
        if ranked_requested && !ranked {
            return Err(error(
                "external-official",
                "ranked dictionary requires the pinned official IME pipeline",
            ));
        }
        let s1_dictionary = match (&self.official_assets, self.s1_retention, &official) {
            (Some((root, limits)), retention, None)
                if retention.is_some()
                    || !inputs.is_empty()
                    || self.verifier.supports_dictionary_ranges() =>
            {
                // Large legacy TSV snapshots can exhaust the guest's fixed fuel
                // while decoding JSON bytes. Use the same pinned range modules
                // without installing S1 retention or changing any grants.
                let mut selected = s1_dictionary_companions(&external, root, limits, &cancel)?;
                for (_, modules) in &mut selected {
                    // Only exact lookup has a legacy form to fall back to.
                    modules.large_legacy_only =
                        matches!(modules.profile, DictionaryProfile::ExactTsv)
                            && retention.is_none()
                            && inputs.is_empty();
                }
                selected
            }
            _ => Vec::new(),
        };
        if !inputs.is_empty() {
            if official.is_none()
                && inputs.iter().any(|i| {
                    !s1_dictionary
                        .iter()
                        .any(|(ids, _)| ids.contains(&i.consumer.node))
                })
            {
                return Err(error(
                    "unsupported-binding",
                    "pinned dictionary preparation required",
                ));
            }
            plan.bind_resources(&inputs)?;
        }
        let used = verified
            .values()
            .map(|p| {
                (
                    p.package().manifest().package_id.clone(),
                    p.package().authorization_digest().to_string(),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let current = self.catalog.snapshot()?;
        if used.iter().any(|(id, hash)| {
            !current
                .entries
                .iter()
                .any(|e| &e.manifest.package_id == id && &e.authorization_sha256 == hash)
        }) {
            return Err(error(
                "external-catalog-changed",
                "installed implementations changed during preparation",
            ));
        }
        let learning = crate::learning::learning_wiring(&graph)?;
        let personal = graph
            .nodes
            .iter()
            .filter_map(|node| crate::personal::read_dictionary(&node.kind, node.config.as_ref()))
            .collect::<Result<std::collections::BTreeSet<_>, _>>()?;
        let pending = self
            .book
            .open_session(&self.service, plan, DecimalId::new(1)?)?;
        let review_id = nonce()?;
        let mut value = json!({"reviewId":review_id,"sessionEpoch":pending.session_epoch(),"requests":pending.requests(),"missing":pending.missing()});
        if document.is_some() {
            value["dictionaryInputs"] = json!(
                inputs
                    .iter()
                    .map(|i| json!({"declaration":i.declaration,"consumer":i.consumer}))
                    .collect::<Vec<_>>()
            );
        }
        if let Some(orders) = document.as_ref().and_then(GraphDocument::set_orders) {
            value["dictionarySets"] = json!(orders);
        }
        if ranked && require_official {
            value["rankedDictionary"] = Value::Bool(true);
        }
        self.pending = Some(PendingPlan {
            review_id,
            session: pending,
            s1_dictionary,
            s1_on_first_input,
            learning,
            personal,
            evidence: PlanEvidence {
                wiring: document.map(|source| WiringEvidence {
                    _source: source,
                    _effective: graph,
                    _inputs: inputs,
                }),
                used,
                context: generation,
                activities: verified.values().map(|p| p.node()).collect(),
                official,
            },
        });
        Ok(value)
    }
    fn controller(&self) -> Result<&super::super::adapter::GuardedController, CoreError> {
        self.session
            .as_ref()
            .map(|s| s.session.controller())
            .ok_or_else(|| error("external-not-ready", "approved Session required"))
    }
    fn handle(
        &mut self,
        operation: Operation,
        cancel: CancellationToken,
    ) -> Result<Value, CoreError> {
        if !matches!(
            operation,
            Operation::Secrets {} | Operation::SecretPut { .. } | Operation::SecretDelete { .. }
        ) {
            self.reconcile()?;
        }
        if cancel.is_cancelled() {
            return Err(error("external-cancelled", "Host operation cancelled"));
        }
        match operation {
            Operation::TraceStart {} => {
                self.controller()?.start_trace()?;
                Ok(json!({"trace":self.controller()?.read_trace(0,256)?}))
            }
            Operation::TraceStartDetailed {} => {
                self.controller()?.start_detailed_trace()?;
                Ok(json!({"trace":self.controller()?.read_trace(0,256)?}))
            }
            Operation::TraceRead { after, limit } => {
                if after.is_empty()
                    || after.len() > 20
                    || after.starts_with('0') && after != "0"
                    || !after.bytes().all(|b| b.is_ascii_digit())
                {
                    return Err(error("external-trace", "invalid diagnostic cursor"));
                }
                let after = after
                    .parse::<u64>()
                    .map_err(|_| error("external-trace", "invalid diagnostic cursor"))?;
                Ok(json!({"trace":self.controller()?.read_trace(after,limit)?}))
            }
            Operation::TraceStop {} => {
                self.controller()?.stop_trace()?;
                Ok(json!({"trace":self.controller()?.read_trace(0,256)?}))
            }
            Operation::TraceClear {} => {
                self.controller()?.clear_trace()?;
                Ok(json!({"trace":self.controller()?.read_trace(0,256)?}))
            }
            Operation::Definitions {} => {
                let mut registry = Registry::new();
                crate::builtins::register_system_nodes(&mut registry)?;
                let mut definitions: Vec<_> = registry
                    .execution_definitions()
                    .map(|d| d.definition)
                    .collect();
                definitions.extend(
                    self.catalog
                        .snapshot()?
                        .entries
                        .into_iter()
                        .map(|e| e.manifest.node),
                );
                Ok(json!({"definitions":definitions,"state":self.status()?}))
            }
            Operation::Status {} => self.status(),
            Operation::Saved {} => Ok(json!({"ids":self.book.saved_ids()})),
            Operation::Secrets {} => Ok(
                json!({"available":self.vault.is_some(),"entries":self.vault.as_ref().map(|v|v.list()).unwrap_or_default()}),
            ),
            Operation::SecretPut { id, value } => {
                self.stop();
                if cancel.is_cancelled() {
                    return Err(error("external-cancelled", "Host operation cancelled"));
                }
                let entry = self
                    .vault
                    .as_mut()
                    .ok_or_else(|| {
                        error(
                            "secret-unavailable",
                            "fixed Host secret store is not configured",
                        )
                    })?
                    .put(&id, value)?;
                let complete = self.announce_secret()?;
                Ok(json!({"entry":entry,"complete":complete,"state":self.status()?}))
            }
            Operation::SecretDelete { id } => {
                self.stop();
                if cancel.is_cancelled() {
                    return Err(error("external-cancelled", "Host operation cancelled"));
                }
                self.vault
                    .as_mut()
                    .ok_or_else(|| {
                        error(
                            "secret-unavailable",
                            "fixed Host secret store is not configured",
                        )
                    })?
                    .remove(&id)?;
                let complete = self.announce_secret()?;
                Ok(json!({"deleted":true,"complete":complete,"state":self.status()?}))
            }
            Operation::Prepare { graph } => self.prepare(graph, cancel, false),
            Operation::PrepareOfficialIme { graph } => self.prepare(graph, cancel, true),
            Operation::Approve {
                review_id,
                ids,
                save,
            } => {
                let pending = self
                    .pending
                    .as_ref()
                    .filter(|p| p.review_id == review_id)
                    .ok_or_else(|| error("external-review", "current Host review required"))?;
                pending.session.approve(
                    &ids,
                    if save {
                        PermissionLifetime::Saved
                    } else {
                        PermissionLifetime::ThisSession
                    },
                )?;
                Ok(json!({"reviewId":review_id,"missing":pending.session.missing()}))
            }
            Operation::Activate { review_id } => {
                self.reconcile()?;
                if self
                    .pending
                    .as_ref()
                    .is_none_or(|p| p.review_id != review_id)
                {
                    return Err(error("external-review", "current Host review required"));
                }
                let preparation_slot = if self
                    .pending
                    .as_ref()
                    .unwrap()
                    .evidence
                    .activities
                    .is_empty()
                {
                    None
                } else {
                    Some(self.host.try_reserve(ResourceUsage {
                        physical_jobs: 1,
                        ..ResourceUsage::default()
                    })?)
                };
                let pending = self.pending.take().unwrap();
                // S1 (#109): qualify the actual Nodes of this exact plan. The
                // fixed-official path keeps its own contract and Owner.
                let s1_candidates = match self.s1_retention {
                    Some(_) if pending.evidence.official.is_none() => {
                        Some(pending.session.plan_nodes())
                    }
                    _ => None,
                };
                let retained_stages = pending
                    .evidence
                    .official
                    .as_ref()
                    .map(|proof| pending.session.retained_stages(proof))
                    .transpose()?;
                let transactional = pending.evidence.transactional()
                    || self
                        .session
                        .as_ref()
                        .is_some_and(|old| old.evidence.transactional());
                // Evaluate all preparation before dropping the previous owner.
                let session = pending.session.activate_with_dictionary(
                    cancel.clone(),
                    pending.evidence.official.as_ref(),
                    &pending.s1_dictionary,
                )?;
                drop(preparation_slot);
                let retained = retained_stages
                    .map(|nodes| {
                        super::super::adapter::RetainedOwner::install(
                            self.host.clone(),
                            session.controller().clone(),
                            nodes,
                        )
                    })
                    .transpose()?
                    .flatten();
                let s1 = match (s1_candidates, self.s1_retention) {
                    (Some(candidates), Some(bound)) => self.install_s1(
                        &candidates,
                        bound,
                        session.controller(),
                        &pending.s1_on_first_input,
                    )?,
                    _ => S1Plan::default(),
                };
                if let Some(wiring) = &pending.learning {
                    self.learning.open(wiring);
                }
                self.learning.open_personal(&pending.personal);
                let new = ActivePlan {
                    session,
                    evidence: pending.evidence,
                    retained,
                    s1,
                    learning: pending.learning,
                };
                if transactional {
                    // Order cancellation acceptance and the commit. Do not hold
                    // this lock while dropping the old process/Session owner.
                    let mut activity = self
                        .controls
                        .activity
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    if cancel.is_cancelled()
                        || self.controls.closing.load(Ordering::Acquire)
                        || !Arc::ptr_eq(
                            &new.evidence.context,
                            &self
                                .controls
                                .generation
                                .lock()
                                .unwrap_or_else(|p| p.into_inner()),
                        )
                    {
                        return Err(error("external-cancelled", "preparation cancelled"));
                    }
                    // Stay busy until reply; cancel cannot undo this commit.
                    activity.mark_committed(&cancel)?;
                    self.controls
                        .preserve_active
                        .store(new.evidence.transactional(), Ordering::Release);
                    let old = self.session.replace(new);
                    drop(activity);
                    if let Some(old) = old {
                        self.retire(old);
                    }
                } else {
                    self.retire_active();
                    self.session = Some(new);
                }
                if let Some(active) = self.session.as_ref() {
                    // Opened only now: the previous plan's Owners have been
                    // dropped above, after their Workers actually ended.
                    for owner in active.retained.iter().chain(active.s1.all_owners()) {
                        owner.start();
                    }
                }
                self.status()
            }
            Operation::Run { request } => {
                if let Some(active) = &self.session {
                    for owner in active.retained.iter().chain(active.s1.all_owners()) {
                        owner.witness_terminal(active.session.controller());
                    }
                }
                let receipt = self.controller()?.start_run(request)?;
                Ok(json!({"receipt":receipt,"state":self.status()?}))
            }
            Operation::GetRun { key } => {
                snapshot_data(self.controller()?.get_run(&key)?, || self.status())
            }
            Operation::CancelRun { key } => {
                snapshot_data(self.controller()?.cancel_run(&key)?, || self.status())
            }
            Operation::GetStart { start_key } => {
                Ok(json!({"key":self.controller()?.get_start(start_key)?,"state":self.status()?}))
            }
            Operation::InvalidateInput {
                expected_plan_version,
                revision,
            } => {
                if let Some(active) = &self.session {
                    for owner in active.retained.iter().chain(active.s1.all_owners()) {
                        owner.witness_terminal(active.session.controller());
                        // Input is being edited: an idle-retired Worker may start
                        // now instead of on the next conversion (#227).
                        owner.prestart();
                    }
                }
                self.controller()?
                    .invalidate_input(expected_plan_version, revision)?;
                self.status()
            }
            Operation::CloseSession {} => {
                self.stop();
                self.status()
            }
            Operation::LearningCommit {
                start_key,
                expected_plan_version,
                sequence,
                reading,
                surface,
                rank,
                moved,
                routes,
            } if routes.as_ref().is_none_or(crate::route::valid_route_table) => self
                .learning_commit(
                    start_key,
                    expected_plan_version,
                    sequence,
                    CommitData {
                        plan_version: expected_plan_version.get(),
                        reading,
                        surface,
                        rank: rank as usize,
                        moved,
                        routes,
                    },
                ),
            Operation::LearningCommit { .. } => {
                Err(error("external-request", "invalid application route table"))
            }
            Operation::LearningErase { target } => self.learning.erase(&target),
            operation @ (Operation::PersonalList { .. }
            | Operation::PersonalAdd { .. }
            | Operation::PersonalUpdate { .. }
            | Operation::PersonalDelete { .. }
            | Operation::PersonalAdjustList { .. }
            | Operation::PersonalAdjustSet { .. }
            | Operation::PersonalAdjustDelete { .. }) => self.learning.personal(operation),
            _ => Err(error("external-request", "unexpected operation")),
        }
    }
}
/// Installer/preparation step: write the compiled official module next to
/// the Host configuration at `config_path`. Never overwrites a file.
pub fn write_installed_code(config_path: &Path) -> Result<PathBuf, CoreError> {
    let config = Configuration::read(config_path)?;
    let target = config_path
        .parent()
        .filter(|_| config_path.is_absolute())
        .ok_or_else(|| {
            error(
                "installed-code",
                "absolute Host configuration path required",
            )
        })?
        .join(super::super::adapter::INSTALLED_CODE_FILE);
    config.package_manager.write_installed_code(&target)?;
    Ok(target)
}
pub fn run(config: Configuration, domain: &str) -> Result<(), CoreError> {
    let official_assets = config.package_manager.official_review_assets();
    let ranked_dictionary = config
        .package_manager
        .ranked_dictionary()
        .map(str::to_owned);
    let policy = ResourcePolicy::from_value(config.resource_policy)?;
    // An in-use permission book must be detected before acquiring any worker
    // resources so a competing Host cannot leave work to be reaped.
    fs::create_dir_all(&config.permission_root)
        .map_err(|_| error("external-config", "permission directory unavailable"))?;
    let book = PermissionBook::open(&config.permission_root, config.permission_bytes)?;
    let (catalog, mut verifier) = config.package_manager.prepare_assets(
        Some(policy.max_physical_jobs),
        config.installed_code.clone(),
    )?;
    if let Some(network) = config.network {
        verifier = verifier.with_network_provider(
            crate::isolated_worker::adapter::NetworkProvider::open(network)?,
        );
    }
    if let Some(inference) = config.inference {
        verifier = verifier.with_inference_provider(inference.open()?);
    }
    let vault = config
        .secret_root
        .as_ref()
        .map(|root| {
            fs::create_dir_all(root)
                .map_err(|_| error("secret-store", "fixed Host secret directory unavailable"))?;
            SecretVault::open(root)
        })
        .transpose()?;
    let host = ExecutionHost::new(domain, policy)?;
    let service = ExecutionService::new(host.clone())?;
    let controls = Arc::new(Controls {
        generation: Mutex::new(Arc::new(())),
        book: book.clone(),
        activity: Mutex::new(Activity::default()),
        result_read: Mutex::new(None),
        closing: AtomicBool::new(false),
        manual: AtomicBool::new(false),
        preserve_active: AtomicBool::new(false),
    });
    let output = Arc::new(Mutex::new(io::stdout()));
    // One ordinary request and one internal release; neither refuses the other.
    let (sender, receiver) = mpsc::sync_channel(2);
    let (result_sender, result_receiver) =
        mpsc::sync_channel::<(super::super::adapter::GuardedController, Work)>(1);
    let result_waiter = {
        let sender = sender.clone();
        let wait_for_run_drain = config.wait_for_run_drain;
        std::thread::Builder::new()
            .name("diyime-host-result-wait".into())
            .spawn(move || {
                while let Ok((controller, work)) = result_receiver.recv() {
                    if let Operation::GetRun { key } = &work.request.operation
                        && !work.cancel.is_cancelled()
                    {
                        let _ = controller.wait_run(key, wait_for_run_drain);
                    }
                    // The Host owner rereads the snapshot and checks current context.
                    if sender.send(work).is_err() {
                        break;
                    }
                }
            })
            .map_err(|_| error("external-worker", "result waiter unavailable"))?
    };
    {
        let controls = controls.clone();
        let sender = sender.clone();
        std::thread::Builder::new()
            .name("diyime-host-permissions".into())
            .spawn(move || follow_permissions(&controls, &sender))
            .map_err(|_| error("external-worker", "permission follower unavailable"))?;
    }
    let input = {
        let c = controls.clone();
        let o = output.clone();
        std::thread::spawn(move || {
            reader(c, o, sender, config.request_bytes, config.response_bytes)
        })
    };
    let mut runner = Runner {
        catalog,
        verifier,
        vault,
        book,
        controls: controls.clone(),
        host,
        service,
        gate: ExecutionGate::default(),
        pending: None,
        session: None,
        official_assets,
        ranked_dictionary,
        retired: Vec::new(),
        settling: false,
        s1_retention: config.s1_retention,
        learning: Learning {
            path: config.learning.clone(),
            store: None,
            instance: nonce()?,
            last_sequence: 0,
        },
    };
    while let Ok(mut work) = receiver.recv() {
        if matches!(work.request.operation, Operation::Close {}) {
            runner.stop();
            break;
        }
        if matches!(work.request.operation, Operation::ReleaseGenerations) {
            runner.release_generations();
            continue;
        }
        let result_read = matches!(work.request.operation, Operation::GetRun { .. });
        if result_read
            && !work.waited
            && !work.cancel.is_cancelled()
            && let Ok(controller) = runner.controller()
        {
            work.waited = true;
            match result_sender.send((controller.clone(), work)) {
                Ok(()) => continue,
                Err(error) => work = error.0.1,
            }
        }
        // Nothing is delivered under a generation that another Host withdrew.
        controls.sync_permissions();
        let publication = match &work.request.operation {
            Operation::GetRun { key } | Operation::CancelRun { key }
                if runner.controller().is_ok_and(|c| c.trace_is_recording()) =>
            {
                Some(key.clone())
            }
            _ => None,
        };
        let preparing = matches!(
            work.request.operation,
            Operation::Prepare { .. }
                | Operation::PrepareOfficialIme { .. }
                | Operation::Activate { .. }
        );
        let mut result = if controls.closing.load(Ordering::Acquire) {
            Err(error("external-closed", "Host is closing"))
        } else if controls.manual.load(Ordering::Acquire)
            && !matches!(
                work.request.operation,
                Operation::Status {}
                    | Operation::Saved {}
                    | Operation::Definitions {}
                    | Operation::CloseSession {}
                    | Operation::Secrets {}
                    | Operation::SecretPut { .. }
                    | Operation::SecretDelete { .. }
                    // Erasing only removes learned data, so it stays allowed.
                    | Operation::LearningErase { .. }
                    // Editing the personal dictionary is the user's own data
                    // management; reading it in a graph still needs its permission.
                    | Operation::PersonalList { .. }
                    | Operation::PersonalAdd { .. }
                    | Operation::PersonalUpdate { .. }
                    | Operation::PersonalDelete { .. }
                    | Operation::PersonalAdjustList { .. }
                    | Operation::PersonalAdjustSet { .. }
                    | Operation::PersonalAdjustDelete { .. }
            )
        {
            Err(error("external-protected", "manual protection is enabled"))
        } else {
            runner.handle(work.request.operation, work.cancel.clone())
        };
        if preparing && work.cancel.is_cancelled() {
            runner.pending.take();
            if !controls.preserve_active.load(Ordering::Acquire) {
                runner.stop();
            }
            result = Err(error("external-cancelled", "preparation cancelled"));
        }
        {
            let mut activity = controls.activity.lock().unwrap_or_else(|p| p.into_inner());
            activity.finish(&work.cancel);
        }
        controls.sync_permissions();
        let public_result = result.as_ref().is_ok_and(|r| {
            r["snapshot"]["current"] == true
                && matches!(
                    r["snapshot"]["result"]["delivery"].as_str(),
                    Some("complete" | "recovered")
                )
        });
        let mut result_slot = result_read.then(|| {
            controls
                .result_read
                .lock()
                .unwrap_or_else(|p| p.into_inner())
        });
        let sent = publish(
            &output,
            &work.request.id,
            result,
            config.response_bytes,
            Some((&controls, &work.generation, &work.cancel)),
        );
        if let Some(slot) = result_slot.as_mut() {
            slot.take();
        }
        drop(result_slot);
        if sent
            && public_result
            && let Some(key) = publication
            && let Ok(controller) = runner.controller()
        {
            controller.trace_response_published(&key);
        }
    }
    runner.stop();
    drop(result_sender);
    drop(receiver);
    let _ = result_waiter.join();
    let _ = input.join();
    Ok(())
}

/// #424: the lattice node's set. Each listed file is a separate checked
/// reference in the same dictionary folder; limits approved in #423 §9.
fn lattice_binding(data_root: &std::path::Path) -> Value {
    json!({
        "root": data_root.join("dictionaries"), "referencePointer": "/sources",
        "referenceList": true, "maxFileBytes": 67108864, "maxTotalBytes": 134217728,
        "maxFiles": 16, "budgetMs": 10000
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_installed_ime_retains_s1_workers_with_one_slot_left_for_input() {
        let root = std::env::temp_dir().join(format!("diyime-installed-s1-{}", std::process::id()));
        let executable = root
            .join("app")
            .join("bin")
            .join("diy-ime2-external-host.exe");
        let data = root.join("data");
        let config = Configuration::for_installed_ime(&executable, &data).unwrap();
        assert_eq!(
            config.s1_retention.map(|s1| s1.max_workers),
            Some(INSTALLED_S1_WORKERS)
        );
        let policy = ResourcePolicy::from_value(config.resource_policy).unwrap();
        assert_eq!(
            policy.max_physical_jobs,
            u64::from(INSTALLED_S1_WORKERS) + 1
        );
        assert!(
            policy.max_retained_bytes > policy.max_active_runs * policy.max_result_bytes_per_run
        );
    }
    #[test]
    fn snapshot_reply_preserves_the_wire_limit_and_redacts_stale_data() {
        use crate::execution_control::{RunDelivery, RunPhase, TerminalResult};
        use crate::graph::Endpoint;

        let id = "17";
        let state = json!({"phase":"ready"});
        let port = Endpoint::new("source", "out");
        let mut snapshot = RunSnapshot {
            key: serde_json::from_value(json!({
                "sessionEpoch":"0123456789abcdef0123456789abcdef","planVersion":"1",
                "runId":"9007199254740993","deliveryGeneration":"2","inputRevision":4
            }))
            .unwrap(),
            current: true,
            state: RunPhase::Terminal,
            elapsed_ms: 7,
            event_seq: DecimalId::new(9).unwrap(),
            physical: Default::default(),
            poll_after_ms: 0,
            result: Some(TerminalResult::completed(
                vec![port.clone()],
                vec![
                    ResolvedPort {
                        endpoint: port,
                        value: json!({"status":"data","packet":{"version":1,"root":{"type":"text","text":"候補𠮷\n\""}}}),
                    },
                    ResolvedPort {
                        endpoint: Endpoint::new("source", "other"),
                        value: json!({"status":"no-output"}),
                    },
                ],
                RunDelivery::Complete,
            )),
        };
        let expected = json!({"id":id,"ok":true,"data":{"snapshot":snapshot,"state":state}});
        let wire = serde_json::to_vec(&expected).unwrap();
        let data = snapshot_data(snapshot.clone(), || Ok(state.clone())).unwrap();
        let (bytes, public) = encode_response(id, Ok(data.clone()), wire.len());
        assert!(public);
        assert_eq!(bytes, wire);
        let (bytes, public) = encode_response(id, Ok(data), wire.len() - 1);
        assert!(!public);
        let rejected: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(rejected["error"]["code"], "external-response-limit");
        assert!(rejected.get("data").is_none());

        snapshot.current = false;
        let stale = snapshot_data(snapshot.clone(), || Ok(state.clone())).unwrap();
        let mut expected = expected;
        expected["data"]["snapshot"]["current"] = false.into();
        expected["data"]["snapshot"]["result"] = Value::Null;
        assert_eq!(stale, expected["data"]);

        snapshot.state = RunPhase::Running;
        snapshot.result = None;
        let stale = snapshot_data(snapshot.clone(), || Ok(state.clone())).unwrap();
        assert_eq!(stale["snapshot"].get("result"), Some(&Value::Null));
        snapshot.current = true;
        let pending = snapshot_data(snapshot, || Ok(state)).unwrap();
        assert!(pending["snapshot"].get("result").is_none());
    }

    #[test]
    fn cancellation_commit_and_late_finish_follow_the_owned_operation() {
        let first = CancellationToken::default();
        let mut activity = Activity::default();
        activity.begin("first".into(), first.clone(), true);
        assert_eq!(activity.request_cancel("other"), None);
        assert!(!first.is_cancelled());
        assert_eq!(activity.request_cancel("first"), Some(true));
        assert!(activity.mark_committed(&first).is_err());
        activity.finish(&first);
        let second = CancellationToken::default();
        activity.begin("second".into(), second.clone(), true);
        assert!(activity.mark_committed(&first).is_err());
        assert!(
            activity
                .mark_committed(&CancellationToken::default())
                .is_err()
        );
        activity.mark_committed(&second).unwrap();
        assert!(
            activity.active.is_some(),
            "commit must keep subsequent requests busy until reply"
        );
        assert_eq!(activity.request_cancel("second"), None);
        assert!(!second.is_cancelled());
        activity.finish(&first);
        assert!(
            activity.active.is_some(),
            "an old completion must not clear a new operation"
        );
        // Protection/close can still withdraw a committed context.
        let activity = Mutex::new(activity);
        cancel(&activity);
        assert!(second.is_cancelled());
        let mut activity = activity.into_inner().unwrap();
        activity.finish(&second);
        let third = CancellationToken::default();
        activity.begin("third".into(), third.clone(), false);
        assert_eq!(activity.request_cancel("third"), Some(false));
        assert!(third.is_cancelled());
    }
    #[test]
    fn graph_controls_cannot_claim_roots_authority_or_automatic_protection() {
        for operation in [
            json!({"method":"status","path":"private"}),
            json!({"method":"prepare","graph":{"version":1,"nodes":[],"edges":[]},"trusted":true}),
            json!({"method":"protection","enabled":false,"automatic":false}),
            json!({"method":"approve","reviewId":"fake","ids":[],"save":true,"permissions":["*"]}),
            json!({"method":"releaseGenerations"}),
        ] {
            assert!(
                serde_json::from_value::<Request>(json!({"id":"1","operation":operation})).is_err()
            );
        }
        assert!(
            serde_json::from_value::<Request>(
                json!({"id":"1","operation":{"method":"getStart","startKey":1}})
            )
            .is_err()
        );
    }
}
