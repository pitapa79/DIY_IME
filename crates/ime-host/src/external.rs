//! Client for the existing consented, isolated execution Host. Only its
//! background owner performs pipe I/O, waits, or reaps processes.

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use diy_ime2_runtime::{
    Candidate, Packet,
    execution_control::{DecimalId, RunKey, RunPhase},
    graph::{Endpoint, Graph, ImeOutputUi},
    node::{NodeDefinition, RootConstraint, RuntimeInput},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    Conversion, Plan,
    learning::CommitEvent,
    register::{Outcome, Registration},
    ui::{Segment, segments_from_packet},
};

const REQUEST_LIMIT: usize = 64 * 1024;
// Match the Editor's application Host limit for a selected graph.
const GRAPH_REQUEST_LIMIT: usize = 1024 * 1024;
const RESPONSE_LIMIT: u64 = 16 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(45);
const WAIT: Duration = Duration::from_millis(10);
/// 確定イベントの待ち行列の長さ（#414）。人の確定より十分に多い。
const COMMIT_QUEUE: usize = 8;
const GRAPH: &str = include_str!("../../../examples/graphs/official-dictionary.json");

const STOPPED: u8 = 1;
const PERMISSION_BOOK_BUSY: u8 = 2;
// Reserved by diy-ime2-external-host for contention before Worker setup.
const PERMISSION_BOOK_BUSY_EXIT: i32 = 75;

// Diagnostics contain only fixed stage names and numeric OS/exit codes.
#[cfg(all(windows, feature = "stage-b-diagnostics"))]
fn startup_diagnostic(stage: &'static str, code: Option<i32>) {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OutputDebugStringW(message: *const u16);
    }
    let message = match code {
        Some(code) => format!("DIY IME Stage B: {stage}, code={code}"),
        None => format!("DIY IME Stage B: {stage}"),
    };
    let wide: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
    unsafe { OutputDebugStringW(wide.as_ptr()) };
}

macro_rules! startup_trace {
    ($stage:literal, $code:expr) => {{
        #[cfg(all(windows, feature = "stage-b-diagnostics"))]
        startup_diagnostic($stage, $code);
    }};
}

#[derive(Clone)]
pub struct Configuration {
    pub executable: PathBuf,
    pub startup: HostStartup,
    pub graph: Option<Arc<GraphSelection>>,
}

#[derive(Clone)]
pub enum HostStartup {
    FixedFile(PathBuf),
    InstalledIme(PathBuf),
}

impl HostStartup {
    fn path(&self) -> &Path {
        match self {
            Self::FixedFile(path) | Self::InstalledIme(path) => path,
        }
    }
}

/// A graph and its output roles, selected by the trusted IME launcher.
pub struct GraphSelection {
    /// Only the nodes and edges are consulted locally for IME output roles.
    pub graph: Graph,
    /// Wired profiles retain the complete document for Host review.
    pub original: Option<Value>,
    pub ui: ImeOutputUi,
    pub text: Endpoint,
    pub candidates: Option<Endpoint>,
    pub preedit: Option<Endpoint>,
    /// 文節ツリー表示の打鍵ごとの文節候補。入力中の表示と同じ実行で取得する。
    pub segments: Option<Endpoint>,
    /// 候補の読み（#414）。変換の実行で候補と一緒に取得し、辞書学習の確定イベントに付ける。
    pub reading: Option<Endpoint>,
    /// 学習先（`learn.store`）があるグラフか（#415）。あれば確定を Host へ送る。
    pub learns: bool,
}

impl GraphSelection {
    pub fn from_document(document: Value) -> Option<Self> {
        let version = document.get("version")?.as_u64()?;
        if version == 1 {
            return Self::from_ime_output(serde_json::from_value(document).ok()?);
        }
        let mut view = document.clone();
        let fields = view.as_object_mut()?;
        let keys = match version {
            2 => &["resources", "resourceInputs", "resourceEdges"][..],
            3 => &[
                "resources",
                "resourceInputs",
                "resourceEdges",
                "resourceSets",
            ][..],
            _ => return None,
        };
        for key in keys {
            // Only check the envelope. The external Host resolves the original
            // graph, including every declaration, binding and permission.
            fields.remove(*key)?.as_array()?;
        }
        let mut selected = Self::from_ime_output(serde_json::from_value(view).ok()?)?;
        selected.original = Some(document);
        Some(selected)
    }

    pub fn prepare_request(&self) -> Option<Value> {
        let document = match (&self.original, self.graph.version) {
            (None, 1) => serde_json::to_value(&self.graph).ok()?,
            (Some(source), 2 | 3) => source.clone(),
            _ => return None,
        };
        Some(json!({"method":"prepare","graph":document}))
    }

    /// グラフ内の唯一のIME出力ノードへの接続から、確定文字列と候補の出口を決めます。
    pub fn from_ime_output(graph: Graph) -> Option<Self> {
        let sources = graph.ime_output_sources()?;
        Some(Self {
            original: None,
            ui: sources.ui,
            text: sources.text,
            candidates: sources.candidates,
            preedit: sources.preedit,
            segments: sources.segments,
            reading: sources.reading,
            learns: diy_ime2_runtime::learning::learning_wiring(&graph)
                .ok()
                .flatten()
                .is_some_and(|wiring| !wiring.stores.is_empty()),
            graph,
        })
    }

    /// IME の構成でつながっている個人辞書（`personal.lookup`）の名前（#420）。変換中の登録はここへ入れる。
    /// 複数あるときは、グラフで最初の個人辞書。なければ登録しない。
    pub fn personal_dictionary(&self) -> Option<String> {
        self.graph
            .nodes
            .iter()
            .filter(|node| diy_ime2_runtime::personal::is_personal_kind(&node.kind))
            .find_map(|node| {
                diy_ime2_runtime::personal::personal_dictionary(node.config.as_ref()?).ok()
            })
    }

    fn has_valid_outputs(&self, definitions: &[NodeDefinition]) -> bool {
        self.output_matches(&self.text, RootConstraint::Text, definitions)
            && self.candidates.as_ref().is_none_or(|endpoint| {
                endpoint != &self.text
                    && self.output_matches(endpoint, RootConstraint::Choice, definitions)
            })
            && self.preedit.as_ref().is_none_or(|endpoint| {
                self.output_matches(endpoint, RootConstraint::Text, definitions)
            })
            && self.reading.as_ref().is_none_or(|endpoint| {
                self.candidates.is_some()
                    && self.output_matches(endpoint, RootConstraint::Text, definitions)
            })
            && self.segments.as_ref().is_none_or(|endpoint| {
                self.ui == ImeOutputUi::SegmentTree
                    && self.preedit.is_some()
                    && self.output_matches(endpoint, RootConstraint::Sequence, definitions)
            })
    }

    fn output_matches(
        &self,
        endpoint: &Endpoint,
        expected: RootConstraint,
        definitions: &[NodeDefinition],
    ) -> bool {
        let Some(node) = self
            .graph
            .nodes
            .iter()
            .find(|node| node.id == endpoint.node)
        else {
            return false;
        };
        definitions.iter().any(|definition| {
            definition.kind == node.kind
                && definition.version == node.version
                && definition.outputs.iter().any(|output| {
                    output.id == endpoint.port
                        && (output.root == expected || output.root == RootConstraint::Any)
                })
        })
    }
}

struct OutputPorts<'a> {
    text: &'a Endpoint,
    candidates: Option<&'a Endpoint>,
    segments: Option<&'a Endpoint>,
    reading: Option<&'a Endpoint>,
}

impl OutputPorts<'_> {
    fn targets(&self) -> Vec<&Endpoint> {
        let mut targets: Vec<&Endpoint> = std::iter::once(self.text)
            .chain(self.candidates)
            .chain(self.segments.filter(|segment| *segment != self.text))
            .collect();
        // 読みは確定文字列や入力中の表示と同じ出力をつないでもよい。同じ出口は一度だけ求める。
        if let Some(reading) = self.reading
            && !targets.contains(&reading)
        {
            targets.push(reading);
        }
        targets
    }
}

pub enum Event {
    Ready(Plan),
    Started(RunKey),
    Converted(RunKey, Output),
    Unavailable,
}

pub struct Output {
    pub conversion: Conversion,
    pub candidates: Vec<String>,
    /// 文節ツリー表示用の文節候補。接続がない・取得できない場合は None。
    pub segments: Option<Vec<Segment>>,
    /// 候補の読み（#414）。読みの接続がない・取得できない・空のときは None。
    pub reading: Option<String>,
}

/// Called by the background owner right after it queues an event, so the UI
/// thread can handle it without waiting for its next polling tick.
pub type Waker = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Default)]
pub struct Observation {
    dispatched: Arc<AtomicU64>,
    reaped: Arc<AtomicU64>,
    waker: Arc<Mutex<Option<Waker>>>,
    commits: Arc<Mutex<CommitLedger>>,
}

/// 受け取った確定イベント（#414）。番号は Host の接続ごとに1から振り、同じ番号は二度使わない。
/// 件数と最後の1件、Host が学習先に入れた件数を持つ（試験と診断用）。
#[derive(Default)]
struct CommitLedger {
    accepted: u64,
    last: Option<(u64, CommitEvent)>,
    learned: u64,
}

impl Observation {
    /// Install or remove the UI wake. The lock is held while waking, so once
    /// `set_waker(None)` returns no wake from this owner can still be running.
    pub fn set_waker(&self, waker: Option<Waker>) {
        *self.waker.lock().unwrap_or_else(|p| p.into_inner()) = waker;
    }

    /// Ask the UI thread to poll now instead of on its next timer tick.
    pub fn wake(&self) {
        if let Some(waker) = &*self.waker.lock().unwrap_or_else(|p| p.into_inner()) {
            waker();
        }
    }

    pub fn dispatched(&self) -> u64 {
        self.dispatched.load(Ordering::Acquire)
    }

    pub fn reaped(&self) -> u64 {
        self.reaped.load(Ordering::Acquire)
    }

    /// 受け取った確定イベントの件数（#414）。
    pub fn commits(&self) -> u64 {
        self.commits
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .accepted
    }

    /// 最後に受け取った確定イベントとその番号（#414）。
    pub fn last_commit(&self) -> Option<(u64, CommitEvent)> {
        self.commits
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .last
            .clone()
    }

    /// Host が学習先に入れた確定の件数（#415）。保存はこの後、Host の別スレッドで行う。
    pub fn learned_commits(&self) -> u64 {
        self.commits
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .learned
    }

    fn learned(&self) {
        self.commits
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .learned += 1;
    }

    fn accept_commit(&self, sequence: u64, event: CommitEvent) {
        let mut ledger = self.commits.lock().unwrap_or_else(|p| p.into_inner());
        ledger.accepted += 1;
        ledger.last = Some((sequence, event));
    }
}

pub struct Stopped(Arc<AtomicU8>);

impl Stopped {
    pub fn confirmed(&self) -> bool {
        self.0.load(Ordering::Acquire) != 0
    }
}

/// Work for the Host owner thread. `Invalidate` only wakes it, so a newer
/// revision is applied at once rather than on its next 10 ms wait (about
/// 16 ms on Windows); the revision itself travels in the shared counter.
enum Request {
    Input { input: RuntimeInput, preedit: bool },
    Invalidate,
}

pub struct Background {
    /// Capacity two: at most one pending `Invalidate` (see `nudged`), so an
    /// input still has the one slot it always had.
    requests: SyncSender<Request>,
    /// 確定イベント（#414）。変換の要求とは別の窓口にし、変換を待たせない。
    /// 満杯なら捨てる（確定した文字は消えない。学習が1件減るだけ）。
    commits: SyncSender<CommitEvent>,
    /// 変換中の単語登録（#420）。人が「登録」を押したときだけ送る。
    registrations: SyncSender<Registration>,
    /// 登録の結果。変換の結果とは別にし、取りこぼさない。
    registered: Receiver<(u64, Outcome)>,
    nudged: Arc<AtomicBool>,
    events: Receiver<Event>,
    revision: Arc<AtomicU64>,
    acknowledged: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    stopped: Arc<AtomicU8>,
}

impl Background {
    /// Paths and any explicit graph come from the trusted launcher. The
    /// client can activate a reviewed plan only after the Host checks its grants.
    pub fn spawn(config: Configuration, lifetime: impl Send + 'static) -> io::Result<Self> {
        Self::spawn_observed(config, Observation::default(), lifetime)
    }

    pub fn spawn_observed(
        config: Configuration,
        observation: Observation,
        lifetime: impl Send + 'static,
    ) -> io::Result<Self> {
        if !config.executable.is_absolute() || !config.startup.path().is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "absolute Host paths required",
            ));
        }
        let (requests, inbox) = mpsc::sync_channel(2);
        let (commits, commit_inbox) = mpsc::sync_channel(COMMIT_QUEUE);
        let (registrations, registration_inbox) = mpsc::sync_channel(2);
        let (registration_results, registered) = mpsc::channel();
        let nudged = Arc::new(AtomicBool::new(false));
        let owner_nudged = nudged.clone();
        let (outbox, events) = mpsc::sync_channel(2);
        let revision = Arc::new(AtomicU64::new(0));
        let shutdown = Arc::new(AtomicBool::new(false));
        let active_revision = revision.clone();
        let acknowledged = Arc::new(AtomicU64::new(0));
        let applied_revision = acknowledged.clone();
        let closing = shutdown.clone();
        let stopped = Arc::new(AtomicU8::new(0));
        let witnessed = stopped.clone();
        thread::Builder::new()
            .name("DIY IME Host".into())
            .spawn(move || {
                let _lifetime = lifetime;
                let waking = observation.clone();
                if supervise(
                    config,
                    inbox,
                    commit_inbox,
                    (registration_inbox, registration_results),
                    &outbox,
                    Signals {
                        revision: active_revision,
                        acknowledged: applied_revision,
                        shutdown: closing,
                        stopped: witnessed,
                        nudged: owner_nudged,
                        observation,
                    },
                )
                .is_none()
                {
                    startup_trace!("Host background operation failed", None);
                    if outbox.try_send(Event::Unavailable).is_ok() {
                        waking.wake();
                    }
                }
            })
            .inspect_err(|_error| {
                startup_trace!(
                    "Host background thread creation failed",
                    _error.raw_os_error()
                );
            })?;
        Ok(Self {
            requests,
            commits,
            registrations,
            registered,
            nudged,
            events,
            revision,
            acknowledged,
            shutdown,
            stopped,
        })
    }

    /// Invalidate even when the next work item cannot be enqueued. The
    /// UI retains its local raw preedit and can submit a newer revision.
    pub fn submit(&self, input: RuntimeInput) -> bool {
        self.submit_input(input, false)
    }

    pub fn submit_preedit(&self, input: RuntimeInput) -> bool {
        self.submit_input(input, true)
    }

    fn submit_input(&self, input: RuntimeInput, preedit: bool) -> bool {
        !self.shutdown.load(Ordering::Acquire)
            && input.validate().is_ok()
            && self.advance(input.revision)
            && self
                .requests
                .try_send(Request::Input { input, preedit })
                .is_ok()
    }

    /// 候補一覧から確定した1件を渡す（#414）。待たない。
    /// 受け取った側は、候補を出した構成が今の構成と同じときだけ記録する。
    pub fn submit_commit(&self, event: CommitEvent) -> bool {
        !self.shutdown.load(Ordering::Acquire) && self.commits.try_send(event).is_ok()
    }

    /// 個人辞書への1語の登録を渡す（#420）。待たない。結果は `registration_result` で受け取る。
    pub fn submit_registration(&self, registration: Registration) -> bool {
        !self.shutdown.load(Ordering::Acquire) && self.registrations.try_send(registration).is_ok()
    }

    /// 届いた登録の結果（登録窓の番号と結果）。
    pub fn registration_result(&self) -> Option<(u64, Outcome)> {
        self.registered.try_recv().ok()
    }

    pub fn invalidate(&self, revision: u64) {
        // Wake the owner once; it reads the newest revision when it runs.
        if self.advance(revision)
            && !self.nudged.swap(true, Ordering::AcqRel)
            && self.requests.try_send(Request::Invalidate).is_err()
        {
            self.nudged.store(false, Ordering::Release);
        }
    }

    fn advance(&self, revision: u64) -> bool {
        self.revision.fetch_max(revision, Ordering::AcqRel) < revision
    }

    pub fn request_stop(&self) -> Stopped {
        self.shutdown.store(true, Ordering::Release);
        Stopped(self.stopped.clone())
    }

    pub fn permission_book_busy(&self) -> bool {
        self.stopped.load(Ordering::Acquire) == PERMISSION_BOOK_BUSY
    }

    pub fn acknowledged(&self) -> u64 {
        self.acknowledged.load(Ordering::Acquire)
    }

    pub fn poll(&self) -> Result<Option<Event>, TryRecvError> {
        loop {
            match self.events.try_recv() {
                Ok(Event::Started(ref key) | Event::Converted(ref key, _))
                    if key.input_revision != Some(self.revision.load(Ordering::Acquire)) => {}
                Ok(event) => return Ok(Some(event)),
                Err(TryRecvError::Empty) => return Ok(None),
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
    }
}

struct Signals {
    revision: Arc<AtomicU64>,
    acknowledged: Arc<AtomicU64>,
    shutdown: Arc<AtomicBool>,
    stopped: Arc<AtomicU8>,
    nudged: Arc<AtomicBool>,
    observation: Observation,
}

fn supervise(
    config: Configuration,
    inbox: Receiver<Request>,
    commits: Receiver<CommitEvent>,
    (registrations, registered): (Receiver<Registration>, mpsc::Sender<(u64, Outcome)>),
    outbox: &SyncSender<Event>,
    signals: Signals,
) -> Option<()> {
    let Signals {
        revision,
        acknowledged,
        shutdown,
        stopped,
        nudged,
        observation,
    } = signals;
    let mut host = Transport::open(
        &config.executable,
        &config.startup,
        shutdown.clone(),
        stopped,
        observation.clone(),
    )
    .ok()?;
    let official_text = Endpoint::new("result", "out");
    let official_candidates = Endpoint::new("dictionary", "out");
    let (prepare, conversion_outputs) = match config.graph.as_deref() {
        Some(selected) => (
            selected.prepare_request()?,
            OutputPorts {
                text: &selected.text,
                candidates: selected.candidates.as_ref(),
                segments: None,
                reading: selected.reading.as_ref(),
            },
        ),
        None => (
            json!({"method": "prepareOfficialIme", "graph": serde_json::from_str::<Value>(GRAPH).ok()?}),
            OutputPorts {
                text: &official_text,
                candidates: Some(&official_candidates),
                segments: None,
                reading: None,
            },
        ),
    };
    startup_trace!("Host IME preparation started", None);
    let Some(review) = host.call(prepare) else {
        startup_trace!("Host IME preparation failed", None);
        return None;
    };
    if !review["missing"].as_array()?.is_empty() {
        startup_trace!("Host IME requires permissions", None);
        return None;
    }
    if let Some(selected) = config.graph.as_deref() {
        let mut definitions = host.call(json!({"method": "definitions"}))?;
        let definitions = serde_json::from_value::<Vec<NodeDefinition>>(
            definitions.as_object_mut()?.remove("definitions")?,
        )
        .ok()?;
        if !selected.has_valid_outputs(&definitions) {
            startup_trace!("Host IME output selection rejected", None);
            return None;
        }
    }
    let candidate_limit = if config.graph.is_none() && review["rankedDictionary"] == true {
        1024
    } else {
        64
    };
    let review_id = review["reviewId"].as_str()?;
    startup_trace!("Host plan activation started", None);
    let Some(active) = host.call(json!({"method": "activate", "reviewId": review_id})) else {
        startup_trace!("Host plan activation failed", None);
        return None;
    };
    if active["phase"] != "ready" || active["sessionEpoch"] != review["sessionEpoch"] {
        return None;
    }
    let plan = Plan {
        session: serde_json::from_value(active["sessionEpoch"].clone()).ok()?,
        version: serde_json::from_value(active["state"]["activePlanVersion"].clone()).ok()?,
    };
    outbox.try_send(Event::Ready(plan.clone())).ok()?;
    observation.wake();
    startup_trace!("Host ready event sent", None);
    let mut applied = 0;
    let mut last_run = 0;
    let mut commit_sequence = 0u64;
    // 実行の開始キーは増え続ける必要がある。打鍵の実行は入力の版、確定の実行はその間を使う。
    let mut last_start = 0u64;
    let learns = config
        .graph
        .as_deref()
        .is_some_and(|selected| selected.learns);
    while !shutdown.load(Ordering::Acquire) {
        // 確定イベントは候補を出した構成に結び付いている。構成が違えば記録しない（#414）。
        // 学習先のある構成なら、Host が確定の実行で学習先へ入れる（#415）。
        while let Ok(event) = commits.try_recv() {
            if event.plan == plan {
                commit_sequence += 1;
                if learns && let Ok(start_key) = DecimalId::new(last_start + 1) {
                    last_start += 1;
                    let reply = host.call(json!({
                        "method": "learningCommit", "startKey": start_key,
                        "expectedPlanVersion": plan.version, "sequence": commit_sequence,
                        "reading": event.reading, "surface": event.surface,
                        "rank": event.rank, "moved": event.moved,
                        // 組成の開始時に決めた枝で学習先を選ぶ（#473）。
                        "routes": event.routes
                    }));
                    if reply.is_some_and(|reply| reply["learned"].as_u64().unwrap_or(0) > 0) {
                        observation.learned();
                    }
                }
                observation.accept_commit(commit_sequence, event);
            }
        }
        // 変換中の単語登録（#420）。構成に関係なく、個人辞書（#418）へ1語だけ入れる。
        while let Ok(registration) = registrations.try_recv() {
            let reply = host.call_detailed(registration.request());
            let outcome = Outcome::from_reply(reply.as_ref().map_err(Option::as_deref));
            if registered.send((registration.id, outcome)).is_ok() {
                observation.wake();
            }
        }
        let latest = revision.load(Ordering::Acquire);
        if latest > applied {
            host.call(json!({
                "method": "invalidateInput", "expectedPlanVersion": plan.version, "revision": latest
            }))?;
            applied = latest;
            acknowledged.store(applied, Ordering::Release);
            // The UI may hold a queued input until this acknowledgement.
            observation.wake();
        }
        let (input, preedit) = match inbox.recv_timeout(WAIT) {
            Ok(Request::Input { input, preedit }) => (input, preedit),
            // The loop's first step applies the newest revision.
            Ok(Request::Invalidate) => {
                nudged.store(false, Ordering::Release);
                continue;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if input.revision != revision.load(Ordering::Acquire) {
            continue;
        }
        // A confirmed invalidation newer than the last run has already closed
        // delivery. For the very next input, run admission itself advances
        // the revision and delivery generation. Never skip a gap or a nudge.
        if input.revision > applied && !after_invalidation(last_run, applied, input.revision) {
            host.call(json!({
                "method": "invalidateInput", "expectedPlanVersion": plan.version, "revision": input.revision
            }))?;
            applied = input.revision;
            acknowledged.store(applied, Ordering::Release);
        }
        if input.revision != revision.load(Ordering::Acquire) {
            continue;
        }
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        let display_outputs;
        let outputs = if preedit {
            let selected = config.graph.as_deref()?;
            display_outputs = OutputPorts {
                text: selected.preedit.as_ref()?,
                candidates: None,
                segments: selected.segments.as_ref(),
                reading: None,
            };
            &display_outputs
        } else {
            &conversion_outputs
        };
        observation.dispatched.fetch_add(1, Ordering::Relaxed);
        last_start = last_start.saturating_add(1).max(input.revision);
        let key = start(&mut host, &plan, &input, outputs, last_start)?;
        last_run = input.revision;
        if last_run > applied {
            // start checked the session, plan, revision and fresh receipt.
            applied = last_run;
            acknowledged.store(applied, Ordering::Release);
        }
        if outbox.try_send(Event::Started(key.clone())).is_ok() {
            observation.wake();
        }
        match settle(
            &mut host,
            &key,
            &revision,
            outputs,
            candidate_limit,
            matches!(config.startup, HostStartup::InstalledIme(_)),
        )? {
            Some(result) => {
                if outbox.try_send(Event::Converted(key, result)).is_ok() {
                    observation.wake();
                }
            }
            None if !shutdown.load(Ordering::Acquire) => {
                let newest = revision.load(Ordering::Acquire);
                host.call(json!({
                    "method": "invalidateInput", "expectedPlanVersion": plan.version, "revision": newest
                }))?;
                applied = newest;
                acknowledged.store(applied, Ordering::Release);
                observation.wake();
            }
            None => break,
        }
    }
    Some(())
}

fn after_invalidation(last_run: u64, applied: u64, revision: u64) -> bool {
    applied > last_run && applied.checked_add(1) == Some(revision)
}

fn start(
    host: &mut Transport,
    plan: &Plan,
    input: &RuntimeInput,
    outputs: &OutputPorts<'_>,
    start_key: u64,
) -> Option<RunKey> {
    let start_key = DecimalId::new(start_key).ok()?;
    let receipt = host.call(json!({"method": "run", "request": {
        "startKey": start_key, "expectedPlanVersion": plan.version,
        "targets": outputs.targets(), "input": input
    }}))?;
    let key: RunKey = RunKey::deserialize(&receipt["receipt"]["key"]).ok()?;
    (key.session_epoch == plan.session
        && key.plan_version == plan.version
        && key.input_revision == Some(input.revision)
        && receipt["receipt"]["replayed"] == false)
        .then_some(key)
}

#[cfg(test)]
#[test]
fn installed_ime_counts_time_in_host_towards_the_poll_interval() {
    assert_eq!(
        result_poll_delay(Duration::from_millis(40), true),
        Duration::ZERO
    );
    assert_eq!(
        result_poll_delay(Duration::from_millis(2), true),
        Duration::from_millis(8)
    );
    assert_eq!(result_poll_delay(Duration::from_millis(40), false), WAIT);
}

fn result_poll_delay(waited: Duration, installed_ime: bool) -> Duration {
    if installed_ime {
        // An installed Host normally waits in getRun. Keep the minimum
        // interval if a reply arrived fast, for example with an older Host.
        WAIT.saturating_sub(waited)
    } else {
        WAIT
    }
}

fn settle(
    host: &mut Transport,
    key: &RunKey,
    revision: &AtomicU64,
    outputs: &OutputPorts<'_>,
    candidate_limit: usize,
    installed_ime: bool,
) -> Option<Option<Output>> {
    let deadline = Instant::now() + TIMEOUT;
    while !host.shutdown.load(Ordering::Acquire)
        && key.input_revision == Some(revision.load(Ordering::Acquire))
    {
        let request_started = Instant::now();
        let reply = host.call(json!({"method": "getRun", "key": key}))?;
        let snapshot = &reply["snapshot"];
        let returned: RunKey = RunKey::deserialize(&snapshot["key"]).ok()?;
        if &returned != key || snapshot["current"] != true {
            return None;
        }
        let phase: RunPhase = RunPhase::deserialize(&snapshot["state"]).ok()?;
        let idle = ["running", "cancelRequested", "stalled", "queued"]
            .into_iter()
            .all(|field| snapshot["physical"][field].as_u64() == Some(0));
        if phase == RunPhase::Terminal && idle {
            let result = &snapshot["result"];
            return Some(Some(Output {
                conversion: delivery(result, outputs.text),
                candidates: outputs.candidates.map_or_else(Vec::new, |endpoint| {
                    candidates(result, endpoint, candidate_limit)
                }),
                segments: outputs
                    .segments
                    .and_then(|endpoint| segments(result, endpoint)),
                reading: outputs
                    .reading
                    .and_then(|endpoint| reading(result, endpoint)),
            }));
        }
        if Instant::now() >= deadline {
            return None;
        }
        let delay = result_poll_delay(request_started.elapsed(), installed_ime);
        if !delay.is_zero() {
            thread::sleep(delay);
        }
    }
    Some(None)
}

/// 候補の読み（#414）。完了した実行の Text だけを使い、空や長すぎるものは読みなしにする。
fn reading(result: &Value, endpoint: &Endpoint) -> Option<String> {
    match delivery(result, endpoint) {
        Conversion::Text(text)
            if !text.is_empty()
                && text.encode_utf16().count() <= crate::learning::MAX_READING_UTF16 =>
        {
            Some(text)
        }
        _ => None,
    }
}

fn segments(result: &Value, endpoint: &Endpoint) -> Option<Vec<Segment>> {
    if result["reason"] != "completed"
        || !matches!(result["delivery"].as_str(), Some("complete" | "recovered"))
    {
        return None;
    }
    let value = output_port(result, endpoint)?;
    if value["status"] != "data" {
        return None;
    }
    let packet = Packet::deserialize(&value["packet"]).ok()?;
    segments_from_packet(&packet)
}

fn candidates(result: &Value, endpoint: &Endpoint, limit: usize) -> Vec<String> {
    if result["reason"] != "completed"
        || !matches!(result["delivery"].as_str(), Some("complete" | "recovered"))
    {
        return Vec::new();
    }
    let Some(value) = output_port(result, endpoint) else {
        return Vec::new();
    };
    if value["status"] != "data" {
        return Vec::new();
    }
    let Ok(packet) = Packet::deserialize(&value["packet"]) else {
        return Vec::new();
    };
    if packet.validate().is_err() {
        return Vec::new();
    }
    let Candidate::Choice { options } = packet.root else {
        return Vec::new();
    };
    options
        .into_iter()
        .take(limit)
        .filter_map(|option| match option.value {
            Candidate::Text { text, .. }
                if !text.is_empty() && text.encode_utf16().count() <= 4096 =>
            {
                Some(text)
            }
            _ => None,
        })
        .collect()
}

fn output_port<'a>(result: &'a Value, endpoint: &Endpoint) -> Option<&'a Value> {
    result["ports"]
        .as_array()?
        .iter()
        .find(|port| {
            port["endpoint"]["node"] == endpoint.node && port["endpoint"]["port"] == endpoint.port
        })
        .map(|port| &port["value"])
}

fn delivery(result: &Value, endpoint: &Endpoint) -> Conversion {
    if result["reason"] != "completed" {
        return Conversion::Invalid;
    }
    let Some(value) = output_port(result, endpoint) else {
        return Conversion::Invalid;
    };
    match (result["delivery"].as_str(), value["status"].as_str()) {
        (Some("no-output"), Some("no-output")) => Conversion::NoOutput,
        (Some("complete" | "recovered" | "no-output"), Some("data")) => {
            let parsed = Packet::deserialize(&value["packet"]);
            if let Ok(packet) = parsed
                && packet.validate().is_ok()
                && let Candidate::Text { text, .. } = packet.root
            {
                return Conversion::Text(text);
            }
            Conversion::Invalid
        }
        _ => Conversion::Invalid,
    }
}

struct Transport {
    child: Child,
    writer: Option<SyncSender<Vec<u8>>>,
    reader: Receiver<Value>,
    pipes: Vec<JoinHandle<()>>,
    next_id: u64,
    shutdown: Arc<AtomicBool>,
    stopped: Arc<AtomicU8>,
    observation: Observation,
}

fn request_frame(id: &str, operation: Value) -> Option<Vec<u8>> {
    #[derive(serde::Serialize)]
    struct Request<'a> {
        id: &'a str,
        operation: Value,
    }

    let limit = if operation["method"] == "prepare" {
        GRAPH_REQUEST_LIMIT
    } else {
        REQUEST_LIMIT
    };
    // Reserve the length and zero attachment count before writing the JSON.
    let mut frame = Vec::with_capacity(256);
    frame.resize(12, 0);
    serde_json::to_writer(&mut frame, &Request { id, operation }).ok()?;
    let size = frame.len() - 12;
    if size > limit {
        return None;
    }
    frame[..4].copy_from_slice(&u32::try_from(size).ok()?.to_le_bytes());
    Some(frame)
}

impl Transport {
    fn open(
        exe: &Path,
        startup: &HostStartup,
        shutdown: Arc<AtomicBool>,
        stopped: Arc<AtomicU8>,
        observation: Observation,
    ) -> io::Result<Self> {
        let mut command = Command::new(exe);
        command.current_dir(exe.parent().expect("absolute executable path"));
        if matches!(startup, HostStartup::InstalledIme(_)) {
            command.arg("--installed-ime");
        }
        command
            .arg(startup.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                startup_trace!("Host process launch failed", error.raw_os_error());
                stopped.store(STOPPED, Ordering::Release);
                return Err(error);
            }
        };
        let mut stdin = child.stdin.take().expect("requested piped stdin");
        let stdout = child.stdout.take().expect("requested piped stdout");
        let (writer, writes) = mpsc::sync_channel::<Vec<u8>>(1);
        let (responses, reader) = mpsc::sync_channel(1);
        let mut transport = Self {
            child,
            writer: Some(writer),
            reader,
            pipes: Vec::new(),
            next_id: 0,
            shutdown,
            stopped,
            observation,
        };
        let writer_shutdown = transport.shutdown.clone();
        transport
            .pipes
            .push(
                thread::Builder::new()
                    .name("IME Host input".into())
                    .spawn(move || {
                        for frame in writes {
                            if writer_shutdown.load(Ordering::Acquire)
                                || stdin.write_all(&frame).is_err()
                            {
                                break;
                            }
                        }
                    })?,
            );
        transport.pipes.push(
            thread::Builder::new()
                .name("IME Host output".into())
                .spawn(move || {
                    let mut stdout = BufReader::new(stdout);
                    let mut line = Vec::new();
                    loop {
                        line.clear();
                        if !(&mut stdout)
                            .take(RESPONSE_LIMIT + 1)
                            .read_until(b'\n', &mut line)
                            .is_ok_and(|size| size > 0 && size as u64 <= RESPONSE_LIMIT)
                        {
                            break;
                        }
                        let Ok(value) = serde_json::from_slice(&line) else {
                            break;
                        };
                        if responses.try_send(value).is_err() {
                            break;
                        }
                    }
                })?,
        );
        Ok(transport)
    }

    fn call(&mut self, operation: Value) -> Option<Value> {
        self.call_detailed(operation).ok()
    }

    /// `call` と同じ。失敗したときは、返事にあった失敗の分類（`error.code`）を返す。
    fn call_detailed(&mut self, operation: Value) -> Result<Value, Option<String>> {
        self.next_id = self.next_id.checked_add(1).ok_or(None)?;
        let id = self.next_id.to_string();
        let frame = request_frame(&id, operation).ok_or(None)?;
        if self.shutdown.load(Ordering::Acquire) {
            return Err(None);
        }
        self.writer
            .as_ref()
            .ok_or(None)?
            .try_send(frame)
            .map_err(|_| None)?;
        let deadline = Instant::now() + TIMEOUT;
        while !self.shutdown.load(Ordering::Acquire) && Instant::now() < deadline {
            match self.reader.recv_timeout(WAIT) {
                Ok(mut value) if value["id"] == id && value["ok"] == true => {
                    return value
                        .as_object_mut()
                        .and_then(|object| object.remove("data"))
                        .ok_or(None);
                }
                Ok(value) if value["id"] == id && value["ok"] == false => {
                    // The reply is well-formed. Log only allowlisted error categories.
                    #[cfg(all(windows, feature = "stage-b-diagnostics"))]
                    match value.pointer("/error/code").and_then(Value::as_str) {
                        Some("worker-asset") => {
                            startup_trace!("Host cannot prepare worker assets", None)
                        }
                        Some("external-package-missing") => {
                            startup_trace!("Host package unavailable", None)
                        }
                        _ => startup_trace!("Host operation failed", None),
                    }
                    return Err(value
                        .pointer("/error/code")
                        .and_then(Value::as_str)
                        .map(str::to_owned));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Ok(_) => {
                    startup_trace!("Host protocol response rejected", None);
                    return Err(None);
                }
                Err(_) => {
                    startup_trace!("Host response pipe closed", None);
                    return Err(None);
                }
            }
        }
        startup_trace!("Host response wait ended", None);
        Err(None)
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        self.writer.take();
        let deadline = Instant::now() + Duration::from_secs(5);
        let exit = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    startup_trace!("Host process exited", status.code());
                    break status.code();
                }
                Ok(None) if Instant::now() < deadline => thread::sleep(WAIT),
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    // A forced Host exit does not acknowledge its Worker recovery.
                    break None;
                }
            }
        };
        for pipe in self.pipes.drain(..) {
            let _ = pipe.join();
        }
        if exit == Some(0) {
            self.observation.reaped.fetch_add(1, Ordering::Release);
            self.stopped.store(STOPPED, Ordering::Release);
        } else if exit == Some(PERMISSION_BOOK_BUSY_EXIT) {
            self.stopped.store(PERMISSION_BOOK_BUSY, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_next_input_after_confirmed_invalidation_can_go_straight_to_run() {
        assert!(!after_invalidation(0, 0, 1));
        assert!(after_invalidation(0, 1, 2));
        assert!(!after_invalidation(2, 2, 3));
        assert!(after_invalidation(2, 4, 5));
        assert!(!after_invalidation(2, 4, 6));
        assert!(!after_invalidation(2, 4, 4));
        assert!(!after_invalidation(2, 4, 3));
        assert!(!after_invalidation(2, u64::MAX, 0));
    }

    #[test]
    #[ignore = "requires the real Windows Host and the official synthetic fixture"]
    fn invalidation_before_and_during_conversion_keeps_only_the_newest_result() {
        let background = Background::spawn(
            Configuration {
                executable: PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST").unwrap()),
                startup: HostStartup::FixedFile(PathBuf::from(
                    std::env::var_os("DIY_IME_TEST_HOST_CONFIG").unwrap(),
                )),
                graph: None,
            },
            (),
        )
        .unwrap();
        let deadline = Instant::now() + TIMEOUT;
        let wait = || {
            assert!(Instant::now() < deadline, "Host timed out");
            thread::sleep(Duration::from_millis(1));
        };
        let next = || loop {
            if let Some(event) = background.poll().unwrap() {
                break event;
            }
            wait();
        };
        assert!(matches!(next(), Event::Ready(_)));
        for (revision, text) in [(2, "kousui"), (4, "n")] {
            background.invalidate(revision - 1);
            while background.acknowledged() != revision - 1 {
                assert!(background.poll().unwrap().is_none());
                wait();
            }
            assert!(background.submit(RuntimeInput {
                revision,
                text: text.into(),
                mode: diy_ime2_runtime::node::InputMode::Finalize,
                route: None,
                routes: None,
            }));
            assert!(matches!(next(), Event::Started(key) if key.input_revision == Some(revision)));
            assert_eq!(background.acknowledged(), revision);
        }
        let Event::Converted(key, output) = next() else {
            panic!("missing latest result");
        };
        assert_eq!(key.input_revision, Some(4));
        assert_eq!(output.conversion, Conversion::Text("ん".into()));
        let stopped = background.request_stop();
        while !stopped.confirmed() {
            wait();
        }
    }

    fn original_frame(id: &str, operation: Value) -> Vec<u8> {
        let body = serde_json::to_vec(&json!({"id":id,"operation":operation})).unwrap();
        let mut frame = Vec::with_capacity(12 + body.len());
        frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
        frame.extend_from_slice(&0_u64.to_le_bytes());
        frame.extend_from_slice(&body);
        frame
    }

    #[test]
    fn request_frames_preserve_bytes_and_enforce_body_limits() {
        let id = "18446744073709551615";
        for (method, limit) in [
            ("run", REQUEST_LIMIT),
            ("prepareOfficialIme", REQUEST_LIMIT),
            ("prepare", GRAPH_REQUEST_LIMIT),
        ] {
            let mut op = json!({"method":method,"input":{"text":"変換𠮷\n\"\\\0"},"pad":""});
            let size = original_frame(id, op.clone()).len() - 12;
            op["pad"] = Value::String("x".repeat(limit - size));
            let expected = original_frame(id, op.clone());
            assert_eq!(expected.len(), limit + 12);
            assert_eq!(request_frame(id, op.clone()).unwrap(), expected);
            op["pad"] = Value::String("x".repeat(limit - size + 1));
            assert!(request_frame(id, op).is_none());
        }
    }

    #[test]
    #[ignore = "release timing diagnostic"]
    fn measure_request_frames() {
        for op in [
            json!({"method":"getRun","key":{"sessionEpoch":"0123456789abcdef0123456789abcdef","planVersion":"1","runId":"2","deliveryGeneration":"3","inputRevision":4}}),
            json!({"method":"run","request":{"startKey":"5","expectedPlanVersion":"1","targets":[{"node":"output","port":"out"}],"input":{"revision":5,"text":"へんかん𠮷","mode":"compose"}}}),
            json!({"method":"prepare","graph":serde_json::from_str::<Value>(GRAPH).unwrap()}),
        ] {
            let mut samples = [vec![], vec![]];
            let expected = original_frame("42", op.clone());
            for i in 0..1100 {
                for lane in [0, 1, 1, 0] {
                    let input = std::hint::black_box(op.clone());
                    let start = Instant::now();
                    let frame = if lane == 0 {
                        original_frame("42", input)
                    } else {
                        request_frame("42", input).unwrap()
                    };
                    let ns = start.elapsed().as_nanos();
                    assert_eq!(frame, expected);
                    if i >= 100 {
                        samples[lane].push(ns);
                    }
                }
            }
            for (index, sample) in samples.iter_mut().enumerate() {
                sample.sort_unstable();
                println!(
                    "{} {} bytes={} p50={} p95={} ns",
                    op["method"],
                    index,
                    expected.len(),
                    sample[999],
                    sample[1899]
                );
            }
        }
    }

    #[test]
    #[ignore = "requires the real Host and the official synthetic fixture"]
    fn abrupt_host_exit_does_not_confirm_worker_recovery() {
        let exe = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST").unwrap());
        let config = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST_CONFIG").unwrap());
        let observation = Observation::default();
        let stopped = Arc::new(AtomicU8::new(0));
        let mut host = Transport::open(
            &exe,
            &HostStartup::FixedFile(config),
            Arc::new(AtomicBool::new(false)),
            stopped.clone(),
            observation.clone(),
        )
        .unwrap();
        let graph: Value = serde_json::from_str(GRAPH).unwrap();
        let review = host
            .call(json!({"method": "prepareOfficialIme", "graph": graph}))
            .unwrap();
        assert_eq!(review["missing"], json!([]));
        let active = host
            .call(json!({"method": "activate", "reviewId": review["reviewId"]}))
            .unwrap();
        assert_eq!(active["phase"], "ready");

        // This process was spawned by this test from the synthetic fixture.
        host.child.kill().unwrap();
        assert!(!host.child.wait().unwrap().success());
        drop(host);

        assert!(!Stopped(stopped).confirmed());
        assert_eq!(observation.reaped(), 0);
    }

    #[test]
    fn queued_events_wake_the_owner_until_the_wake_is_removed() {
        let observation = Observation::default();
        let (woken, wakes) = mpsc::channel();
        observation.set_waker(Some(Arc::new(move || {
            let _ = woken.send(());
        })));
        // A missing Host cannot start, so the owner queues Unavailable.
        let missing = std::env::temp_dir()
            .join("diy-ime-missing-host")
            .join("absent.exe");
        let background = Background::spawn_observed(
            Configuration {
                executable: missing.clone(),
                startup: HostStartup::FixedFile(missing.with_extension("json")),
                graph: None,
            },
            observation.clone(),
            (),
        )
        .unwrap();
        wakes
            .recv_timeout(Duration::from_secs(10))
            .expect("queuing an event must wake the owner");
        assert!(matches!(background.poll(), Ok(Some(Event::Unavailable))));

        observation.set_waker(None);
        observation.wake();
        assert!(
            wakes.recv_timeout(Duration::from_millis(50)).is_err(),
            "a removed wake must never run again"
        );
    }

    #[test]
    fn absent_output_and_failure_are_distinct_from_empty_text() {
        for (report, port, expected) in [
            (
                "no-output",
                json!({"status": "no-output"}),
                Conversion::NoOutput,
            ),
            ("failed", json!({"status": "error"}), Conversion::Invalid),
            (
                "complete",
                json!({"status": "data", "packet": {"version": 1, "root": {"type": "text", "text": ""}}}),
                Conversion::Text(String::new()),
            ),
        ] {
            let result = json!({"reason": "completed", "delivery": report, "ports": [{
                "endpoint": {"node": "result", "port": "out"}, "value": port
            }]});
            assert_eq!(delivery(&result, &Endpoint::new("result", "out")), expected);
        }
    }

    #[test]
    fn selected_output_uses_both_node_and_port() {
        let result = json!({
            "reason": "completed", "delivery": "complete",
            "ports": [
                {
                    "endpoint": {"node": "custom", "port": "out"},
                    "value": {"status": "data", "packet": {
                        "version": 1, "root": {"type": "text", "text": "other"}
                    }}
                },
                {
                    "endpoint": {"node": "custom", "port": "commit"},
                    "value": {"status": "data", "packet": {
                        "version": 1, "root": {"type": "text", "text": "selected"}
                    }}
                },
                {
                    "endpoint": {"node": "custom", "port": "alternatives"},
                    "value": {"status": "data", "packet": {
                        "version": 1, "root": {"type": "choice", "options": [
                            {"value": {"type": "text", "text": "candidate"}}
                        ]}
                    }}
                }
            ]
        });
        assert_eq!(
            delivery(&result, &Endpoint::new("custom", "commit")),
            Conversion::Text("selected".into())
        );
        assert_eq!(
            delivery(&result, &Endpoint::new("different", "commit")),
            Conversion::Invalid
        );
        assert_eq!(
            candidates(&result, &Endpoint::new("custom", "alternatives"), 64),
            ["candidate"]
        );
        assert!(candidates(&result, &Endpoint::new("custom", "out"), 64).is_empty());
    }

    #[test]
    fn preedit_requests_both_text_and_segments() {
        let text = Endpoint::new("reading", "out");
        let segments = Endpoint::new("tree", "out");
        let mut outputs = OutputPorts {
            text: &text,
            candidates: None,
            segments: Some(&segments),
            reading: None,
        };
        assert_eq!(outputs.targets(), [&text, &segments]);

        outputs.segments = Some(&text);
        assert_eq!(outputs.targets(), [&text]);

        // 読み（#414）は別の出口なら足し、同じ出口なら一度だけ求める。
        let kana = Endpoint::new("kana", "out");
        outputs.reading = Some(&kana);
        assert_eq!(outputs.targets(), [&text, &kana]);
        outputs.reading = Some(&text);
        assert_eq!(outputs.targets(), [&text]);
    }

    #[test]
    fn selected_outputs_must_exist_and_fit_their_roles() {
        use diy_ime2_runtime::{graph::NodeInstance, node::Port};

        let mut selection = GraphSelection {
            original: None,
            ui: Default::default(),
            segments: None,
            reading: None,
            learns: false,
            graph: Graph {
                version: 1,
                nodes: vec![NodeInstance {
                    id: "custom".into(),
                    kind: "test.node".into(),
                    version: 2,
                    config: None,
                }],
                edges: vec![],
            },
            text: Endpoint::new("custom", "text"),
            candidates: None,
            preedit: None,
        };
        let definitions = &[NodeDefinition::new(
            "test.node",
            2,
            vec![],
            vec![
                Port::packet("text").with_root(RootConstraint::Text),
                Port::packet("choice").with_root(RootConstraint::Choice),
                Port::packet("dynamic"),
            ],
        )];
        assert!(selection.has_valid_outputs(definitions));
        for (port, valid) in [
            ("choice", true),
            ("dynamic", true),
            ("text", false),
            ("missing", false),
        ] {
            selection.candidates = Some(Endpoint::new("custom", port));
            assert_eq!(selection.has_valid_outputs(definitions), valid, "{port}");
        }
        selection.text.port = "choice".into();
        selection.candidates = None;
        assert!(!selection.has_valid_outputs(definitions));
        selection.text.port = "dynamic".into();
        assert!(selection.has_valid_outputs(definitions));
        selection.candidates = Some(selection.text.clone());
        assert!(!selection.has_valid_outputs(definitions));
        selection.candidates = None;
        for (port, valid) in [("text", true), ("choice", false), ("missing", false)] {
            selection.preedit = Some(Endpoint::new("custom", port));
            assert_eq!(selection.has_valid_outputs(definitions), valid, "{port}");
        }
        selection.preedit = None;
        selection.graph.nodes[0].version = 1;
        assert!(!selection.has_valid_outputs(definitions));
    }

    /// 公式の辞書構成に読みをつないだ構成で、候補と一緒に読みが返る（#414）。
    #[test]
    #[ignore = "requires the real Windows Host and the official synthetic fixture"]
    fn official_graph_with_a_reading_returns_it_with_the_candidates() {
        let executable = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST").unwrap());
        let file = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST_CONFIG").unwrap());
        let mut graph: Graph = serde_json::from_str(GRAPH).unwrap();
        graph.nodes.push(diy_ime2_runtime::graph::NodeInstance {
            id: "ime".into(),
            kind: "ime.output".into(),
            version: 1,
            config: None,
        });
        for (from, port) in [
            (Endpoint::new("result", "out"), "text"),
            (Endpoint::new("dictionary", "out"), "candidates"),
            (Endpoint::new("hiragana", "out"), "reading"),
        ] {
            graph.edges.push(diy_ime2_runtime::graph::Edge {
                from,
                to: Endpoint::new("ime", port),
            });
        }
        let selection = GraphSelection::from_ime_output(graph).unwrap();
        let (wake, events) = mpsc::channel();
        let observation = Observation::default();
        observation.set_waker(Some(Arc::new(move || {
            let _ = wake.send(());
        })));
        let background = Background::spawn_observed(
            Configuration {
                executable,
                startup: HostStartup::FixedFile(file),
                graph: Some(Arc::new(selection)),
            },
            observation,
            (),
        )
        .unwrap();
        let next_event = || loop {
            if let Some(event) = background.poll().unwrap() {
                break event;
            }
            events
                .recv_timeout(TIMEOUT)
                .expect("waiting for Host event");
        };
        assert!(matches!(next_event(), Event::Ready(_)), "plan not ready");
        assert!(background.submit(RuntimeInput {
            revision: 1,
            text: "kousui".into(),
            mode: diy_ime2_runtime::node::InputMode::Compose,
            route: None,
            routes: None,
        }));
        assert!(matches!(next_event(), Event::Started(_)));
        let Event::Converted(_, output) = next_event() else {
            panic!("expected conversion output")
        };
        assert!(output.candidates.len() > 1);
        assert_eq!(output.reading.as_deref(), Some("こうすい"));
        let stopped = background.request_stop();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !stopped.confirmed() {
            assert!(Instant::now() < deadline, "Host did not confirm shutdown");
            thread::sleep(WAIT);
        }
    }

    /// 学習先のある構成（#415）：確定を Host が確定の実行で学習先へ入れ、次の変換の照会に出る。
    #[test]
    #[ignore = "requires the real Windows Host and the official synthetic fixture"]
    fn a_learning_graph_stores_a_commit_and_shows_it_from_the_next_conversion() {
        learning_through_the_real_host(false);
    }

    /// 学習先をアプリの分岐で選ぶ構成（#473）：組成の開始時の枝で、学習先の枝へ届いた確定だけを
    /// 保存する。何もつながない既定の枝の確定は学習しない。
    #[test]
    #[ignore = "requires the real Windows Host and the official synthetic fixture"]
    fn a_routed_learning_graph_stores_only_commits_of_the_connected_branch() {
        learning_through_the_real_host(true);
    }

    fn learning_through_the_real_host(routed: bool) {
        let executable = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST").unwrap());
        let file = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST_CONFIG").unwrap());
        let unique = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        // Same folder as the fixture (its installed code and permission book), own store.
        let store = std::env::temp_dir().join(format!("diyime-learning-host-{unique}"));
        let mut host_config: Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        host_config["learning"] = json!(store.join("learning.sqlite"));
        let learning_file = file.with_file_name(format!("host-learning-{unique}.json"));
        std::fs::write(&learning_file, serde_json::to_vec(&host_config).unwrap()).unwrap();
        let target = format!("test-{unique}");
        let mut graph: Graph = serde_json::from_str(GRAPH).unwrap();
        for (id, kind, config) in [
            ("ime", "ime.output", None),
            ("lookup", "learn.lookup", Some(json!({"target": target}))),
            ("commit", "learn.commit", None),
            ("store", "learn.store", Some(json!({"target": target}))),
        ]
        .into_iter()
        .chain(routed.then(|| {
            (
                "learn",
                "route.app",
                Some(json!({"routes": [{"port": "route1", "condition": "GAME"}]})),
            )
        })) {
            graph.nodes.push(diy_ime2_runtime::graph::NodeInstance {
                id: id.into(),
                kind: kind.into(),
                version: 1,
                config,
            });
        }
        for (from, to) in [
            (("result", "out"), ("ime", "text")),
            (("lookup", "out"), ("ime", "candidates")),
            (("hiragana", "out"), ("ime", "reading")),
            (("dictionary", "out"), ("lookup", "candidates")),
            (("hiragana", "out"), ("lookup", "reading")),
        ]
        .into_iter()
        .chain(if routed {
            vec![
                (("commit", "out"), ("learn", "in")),
                (("learn", "route1"), ("store", "in")),
            ]
        } else {
            vec![(("commit", "out"), ("store", "in"))]
        }) {
            graph.edges.push(diy_ime2_runtime::graph::Edge {
                from: Endpoint::new(from.0, from.1),
                to: Endpoint::new(to.0, to.1),
            });
        }
        let selection = GraphSelection::from_ime_output(graph.clone()).unwrap();
        assert!(selection.learns);
        let executable_for_erase = executable.clone();
        // Consent for reading and storing this learning target (the Editor's part).
        let stop = Arc::new(AtomicBool::new(false));
        let mut editor = Transport::open(
            &executable,
            &HostStartup::FixedFile(learning_file.clone()),
            stop.clone(),
            Arc::new(AtomicU8::new(0)),
            Observation::default(),
        )
        .unwrap();
        let review = editor
            .call(json!({"method": "prepare", "graph": graph}))
            .unwrap();
        let missing: Vec<&Value> = review["missing"].as_array().unwrap().iter().collect();
        let kinds: Vec<&str> = missing
            .iter()
            .map(|request| request["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["learningRead", "learningWrite"], "{review}");
        assert!(
            missing
                .iter()
                .all(|request| request["learning"]["target"] == target.as_str())
        );
        let ids: Vec<&Value> = missing.iter().map(|request| &request["id"]).collect();
        editor
            .call(json!({"method": "approve", "reviewId": review["reviewId"], "ids": ids, "save": true}))
            .unwrap();
        drop(editor);

        let (wake, events) = mpsc::channel();
        let observation = Observation::default();
        observation.set_waker(Some(Arc::new(move || {
            let _ = wake.send(());
        })));
        let background = Background::spawn_observed(
            Configuration {
                executable,
                startup: HostStartup::FixedFile(learning_file.clone()),
                graph: Some(Arc::new(selection)),
            },
            observation.clone(),
            (),
        )
        .unwrap();
        let next_event = || loop {
            if let Some(event) = background.poll().unwrap() {
                break event;
            }
            events
                .recv_timeout(TIMEOUT)
                .expect("waiting for Host event");
        };
        let Event::Ready(plan) = next_event() else {
            panic!("plan not ready")
        };
        let mut revision = 0;
        let mut convert = || {
            revision += 1;
            assert!(background.submit(RuntimeInput {
                revision,
                text: "kousui".into(),
                mode: diy_ime2_runtime::node::InputMode::Compose,
                route: None,
                routes: None,
            }));
            assert!(matches!(next_event(), Event::Started(_)));
            let Event::Converted(_, output) = next_event() else {
                panic!("expected conversion output")
            };
            assert_eq!(output.reading.as_deref(), Some("こうすい"));
            output.candidates
        };
        // Nothing learned yet: the lookup answers no counts.
        assert!(convert().is_empty());
        let offer = |routes: Option<crate::RouteTable>| {
            crate::learning::CandidateOffer::new(
                plan.clone(),
                "こうすい".into(),
                vec!["降水".into(), "香水".into(), "洪水".into()],
                0,
                routes,
            )
            .unwrap()
        };
        if routed {
            // The default branch has no store: this commit is never learned.
            assert!(background.submit_commit(offer(None).commit(2, "洪水").unwrap()));
        }
        let routes = routed.then(|| [("learn".to_owned(), "route1".to_owned())].into());
        assert!(background.submit_commit(offer(routes).commit(1, "香水").unwrap()));
        let deadline = Instant::now() + Duration::from_secs(10);
        while observation.learned_commits() < 1 {
            assert!(
                Instant::now() < deadline,
                "the Host did not learn the commit"
            );
            thread::sleep(WAIT);
        }
        // The store thread writes after the reply; a later conversion shows it.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let candidates = convert();
            if !candidates.is_empty() {
                assert_eq!(candidates, ["香水"]);
                break;
            }
            assert!(Instant::now() < deadline, "the learned word never appeared");
            thread::sleep(WAIT);
        }
        // Typing still works after the commit run took a start key in between.
        assert_eq!(convert(), ["香水"]);
        // Erasing from another Host (the Editor's, #417) removes it from the next lookups.
        let mut editor = Transport::open(
            &executable_for_erase,
            &HostStartup::FixedFile(learning_file.clone()),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicU8::new(0)),
            Observation::default(),
        )
        .unwrap();
        assert!(
            editor
                .call(json!({"method": "learningErase", "target": "bad\nname"}))
                .is_none()
        );
        assert_eq!(
            editor
                .call(json!({"method": "learningErase", "target": target}))
                .unwrap(),
            json!({"erased": true})
        );
        drop(editor);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !convert().is_empty() {
            assert!(Instant::now() < deadline, "the erased word came back");
            thread::sleep(WAIT);
        }
        assert!(convert().is_empty());
        let stopped = background.request_stop();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !stopped.confirmed() {
            assert!(Instant::now() < deadline, "Host did not confirm shutdown");
            thread::sleep(WAIT);
        }
        let _ = std::fs::remove_file(&learning_file);
        let _ = std::fs::remove_dir_all(&store);
    }

    /// 個人辞書（#418）：エディタの Host で登録した語が、IME の Host の次の変換に出て、
    /// 削除すると出なくなる。
    #[test]
    #[ignore = "requires the real Windows Host and the official synthetic fixture"]
    fn a_word_registered_in_the_editor_appears_from_the_next_conversion() {
        let executable = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST").unwrap());
        let file = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST_CONFIG").unwrap());
        let unique = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let store = std::env::temp_dir().join(format!("diyime-personal-host-{unique}"));
        let mut host_config: Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        host_config["learning"] = json!(store.join("learning.sqlite"));
        let host_file = file.with_file_name(format!("host-personal-{unique}.json"));
        std::fs::write(&host_file, serde_json::to_vec(&host_config).unwrap()).unwrap();
        let dictionary = format!("test-{unique}");
        let mut graph: Graph = serde_json::from_str(GRAPH).unwrap();
        for (id, kind, config) in [
            ("ime", "ime.output", None),
            (
                "personal",
                "personal.lookup",
                Some(json!({"dictionary": dictionary})),
            ),
        ] {
            graph.nodes.push(diy_ime2_runtime::graph::NodeInstance {
                id: id.into(),
                kind: kind.into(),
                version: 1,
                config,
            });
        }
        for (from, to) in [
            (("result", "out"), ("ime", "text")),
            (("personal", "out"), ("ime", "candidates")),
            (("hiragana", "out"), ("ime", "reading")),
            (("hiragana", "out"), ("personal", "reading")),
        ] {
            graph.edges.push(diy_ime2_runtime::graph::Edge {
                from: Endpoint::new(from.0, from.1),
                to: Endpoint::new(to.0, to.1),
            });
        }
        let selection = GraphSelection::from_ime_output(graph.clone()).unwrap();
        let editor = || {
            Transport::open(
                &executable,
                &HostStartup::FixedFile(host_file.clone()),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicU8::new(0)),
                Observation::default(),
            )
            .unwrap()
        };
        // The Editor's part: consent to read this dictionary, and register a word.
        let mut host = editor();
        let review = host
            .call(json!({"method": "prepare", "graph": graph}))
            .unwrap();
        let missing: Vec<&Value> = review["missing"].as_array().unwrap().iter().collect();
        let personal: Vec<&&Value> = missing
            .iter()
            .filter(|request| request["kind"] == "personalRead")
            .collect();
        assert_eq!(personal.len(), 1, "{review}");
        assert_eq!(personal[0]["personal"]["dictionary"], dictionary.as_str());
        assert_eq!(personal[0]["packageId"], "host-system");
        let ids: Vec<&Value> = missing.iter().map(|request| &request["id"]).collect();
        host.call(
            json!({"method": "approve", "reviewId": review["reviewId"], "ids": ids, "save": true}),
        )
        .unwrap();
        let word = json!({"reading": "こうすい", "surface": "候水"});
        assert!(
            host.call(json!({"method": "personalAdd", "dictionary": dictionary,
                "words": [{"reading": "漢字", "surface": "x"}]}))
                .is_none()
        );
        assert_eq!(
            host.call(json!({"method": "personalAdd", "dictionary": dictionary,
                "words": [word], "dryRun": true}))
                .unwrap(),
            json!({"added": 1, "existing": 0, "dryRun": true})
        );
        assert_eq!(
            host.call(json!({"method": "personalAdd", "dictionary": dictionary, "words": [word]}))
                .unwrap(),
            json!({"added": 1, "existing": 0, "dryRun": false})
        );
        let page = host
            .call(json!({"method": "personalList", "dictionary": dictionary, "limit": 10}))
            .unwrap();
        assert_eq!(page["total"], 1);
        assert_eq!(page["entries"][0]["surface"], "候水");
        drop(host);

        let (wake, events) = mpsc::channel();
        let observation = Observation::default();
        observation.set_waker(Some(Arc::new(move || {
            let _ = wake.send(());
        })));
        let background = Background::spawn_observed(
            Configuration {
                executable: executable.clone(),
                startup: HostStartup::FixedFile(host_file.clone()),
                graph: Some(Arc::new(selection)),
            },
            observation.clone(),
            (),
        )
        .unwrap();
        let next_event = || loop {
            if let Some(event) = background.poll().unwrap() {
                break event;
            }
            events
                .recv_timeout(TIMEOUT)
                .expect("waiting for Host event");
        };
        assert!(matches!(next_event(), Event::Ready(_)));
        let mut revision = 0;
        let mut convert = || {
            revision += 1;
            assert!(background.submit(RuntimeInput {
                revision,
                text: "kousui".into(),
                mode: diy_ime2_runtime::node::InputMode::Compose,
                route: None,
                routes: None,
            }));
            assert!(matches!(next_event(), Event::Started(_)));
            let Event::Converted(_, output) = next_event() else {
                panic!("expected conversion output")
            };
            output.candidates
        };
        // The dictionary loads on first use; the word shows from a following conversion.
        let deadline = Instant::now() + Duration::from_secs(10);
        while convert() != ["候水"] {
            assert!(
                Instant::now() < deadline,
                "the registered word never appeared"
            );
            thread::sleep(WAIT);
        }
        // Deleting it in the Editor's Host removes it from the next conversions.
        let mut host = editor();
        assert_eq!(
            host.call(
                json!({"method": "personalDelete", "dictionary": dictionary, "words": [word]})
            )
            .unwrap(),
            json!({"deleted": 1})
        );
        drop(host);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !convert().is_empty() {
            assert!(Instant::now() < deadline, "the deleted word stayed");
            thread::sleep(WAIT);
        }
        let stopped = background.request_stop();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !stopped.confirmed() {
            assert!(Instant::now() < deadline, "Host did not confirm shutdown");
            thread::sleep(WAIT);
        }
        let _ = std::fs::remove_file(&host_file);
        let _ = std::fs::remove_dir_all(&store);
    }

    /// 変換中の単語登録（#420）：IME の Host 接続から個人辞書へ1語入れると、次の変換から候補に出る。
    /// 受け付けない読みは分類付きで断られ、同じ語の2回目は「登録済み」になる。
    #[test]
    #[ignore = "requires the real Windows Host and the official synthetic fixture"]
    fn a_word_registered_while_converting_appears_from_the_next_conversion() {
        use crate::register::{Message, Outcome, Registration};
        let executable = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST").unwrap());
        let file = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST_CONFIG").unwrap());
        let unique = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let store = std::env::temp_dir().join(format!("diyime-register-host-{unique}"));
        let mut host_config: Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        host_config["learning"] = json!(store.join("learning.sqlite"));
        let host_file = file.with_file_name(format!("host-register-{unique}.json"));
        std::fs::write(&host_file, serde_json::to_vec(&host_config).unwrap()).unwrap();
        let dictionary = format!("test-{unique}");
        let mut graph: Graph = serde_json::from_str(GRAPH).unwrap();
        for (id, kind, config) in [
            ("ime", "ime.output", None),
            (
                "personal",
                "personal.lookup",
                Some(json!({"dictionary": dictionary})),
            ),
        ] {
            graph.nodes.push(diy_ime2_runtime::graph::NodeInstance {
                id: id.into(),
                kind: kind.into(),
                version: 1,
                config,
            });
        }
        for (from, to) in [
            (("result", "out"), ("ime", "text")),
            (("personal", "out"), ("ime", "candidates")),
            (("hiragana", "out"), ("ime", "reading")),
            (("hiragana", "out"), ("personal", "reading")),
        ] {
            graph.edges.push(diy_ime2_runtime::graph::Edge {
                from: Endpoint::new(from.0, from.1),
                to: Endpoint::new(to.0, to.1),
            });
        }
        let selection = GraphSelection::from_ime_output(graph.clone()).unwrap();
        assert_eq!(selection.personal_dictionary(), Some(dictionary.clone()));
        // The Editor's part is only the consent to read this dictionary.
        let mut editor = Transport::open(
            &executable,
            &HostStartup::FixedFile(host_file.clone()),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicU8::new(0)),
            Observation::default(),
        )
        .unwrap();
        let review = editor
            .call(json!({"method": "prepare", "graph": graph}))
            .unwrap();
        let ids: Vec<&Value> = review["missing"]
            .as_array()
            .unwrap()
            .iter()
            .map(|request| &request["id"])
            .collect();
        editor
            .call(
                json!({"method": "approve", "reviewId": review["reviewId"], "ids": ids, "save": true}),
            )
            .unwrap();
        drop(editor);

        let (wake, events) = mpsc::channel();
        let observation = Observation::default();
        observation.set_waker(Some(Arc::new(move || {
            let _ = wake.send(());
        })));
        let background = Background::spawn_observed(
            Configuration {
                executable: executable.clone(),
                startup: HostStartup::FixedFile(host_file.clone()),
                graph: Some(Arc::new(selection)),
            },
            observation.clone(),
            (),
        )
        .unwrap();
        let next_event = || loop {
            if let Some(event) = background.poll().unwrap() {
                break event;
            }
            events
                .recv_timeout(TIMEOUT)
                .expect("waiting for Host event");
        };
        assert!(matches!(next_event(), Event::Ready(_)));
        let register = |id: u64, reading: &str| {
            assert!(background.submit_registration(Registration {
                id,
                dictionary: dictionary.clone(),
                reading: reading.into(),
                surface: "硬水".into(),
            }));
            loop {
                if let Some(result) = background.registration_result() {
                    break result;
                }
                events
                    .recv_timeout(TIMEOUT)
                    .expect("waiting for the registration result");
            }
        };
        assert_eq!(register(1, "漢字"), (1, Outcome::Refused(Message::Invalid)));
        assert_eq!(register(2, "こうすい"), (2, Outcome::Added));
        assert_eq!(register(3, "こうすい"), (3, Outcome::AlreadyRegistered));
        let mut revision = 0;
        let mut convert = || {
            revision += 1;
            assert!(background.submit(RuntimeInput {
                revision,
                text: "kousui".into(),
                mode: diy_ime2_runtime::node::InputMode::Compose,
                route: None,
                routes: None,
            }));
            assert!(matches!(next_event(), Event::Started(_)));
            let Event::Converted(_, output) = next_event() else {
                panic!("expected conversion output")
            };
            output.candidates
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while convert() != ["硬水"] {
            assert!(
                Instant::now() < deadline,
                "the registered word never appeared"
            );
            thread::sleep(WAIT);
        }
        let stopped = background.request_stop();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !stopped.confirmed() {
            assert!(Instant::now() < deadline, "Host did not confirm shutdown");
            thread::sleep(WAIT);
        }
        let _ = std::fs::remove_file(&host_file);
        let _ = std::fs::remove_dir_all(&store);
    }

    /// 個人辞書の調整（#419）：エディタの Host で付けた重み・「出さない」が、IME の Host の
    /// 次の変換から照会に出て、すべて消すと出なくなる。適用（並べ替え）は Node 側なので、
    /// ここでは照会の出力 `weights` をそのまま候補に出して確かめる。
    #[test]
    #[ignore = "requires the real Windows Host and the official synthetic fixture"]
    fn adjustments_set_in_the_editor_reach_the_next_conversion() {
        let executable = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST").unwrap());
        let file = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST_CONFIG").unwrap());
        let unique = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let store = std::env::temp_dir().join(format!("diyime-adjust-host-{unique}"));
        let mut host_config: Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        host_config["learning"] = json!(store.join("learning.sqlite"));
        let host_file = file.with_file_name(format!("host-adjust-{unique}.json"));
        std::fs::write(&host_file, serde_json::to_vec(&host_config).unwrap()).unwrap();
        let dictionary = format!("test-{unique}");
        let mut graph: Graph = serde_json::from_str(GRAPH).unwrap();
        for (id, kind, config) in [
            ("ime", "ime.output", None),
            (
                "adjust",
                "personal.adjust",
                Some(json!({"dictionary": dictionary})),
            ),
        ] {
            graph.nodes.push(diy_ime2_runtime::graph::NodeInstance {
                id: id.into(),
                kind: kind.into(),
                version: 1,
                config,
            });
        }
        for (from, to) in [
            (("result", "out"), ("ime", "text")),
            (("adjust", "weights"), ("ime", "candidates")),
            (("hiragana", "out"), ("ime", "reading")),
            (("hiragana", "out"), ("adjust", "reading")),
            (("dictionary", "out"), ("adjust", "candidates")),
        ] {
            graph.edges.push(diy_ime2_runtime::graph::Edge {
                from: Endpoint::new(from.0, from.1),
                to: Endpoint::new(to.0, to.1),
            });
        }
        let selection = GraphSelection::from_ime_output(graph.clone()).unwrap();
        let editor = || {
            Transport::open(
                &executable,
                &HostStartup::FixedFile(host_file.clone()),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicU8::new(0)),
                Observation::default(),
            )
            .unwrap()
        };
        let mut host = editor();
        let review = host
            .call(json!({"method": "prepare", "graph": graph}))
            .unwrap();
        let missing: Vec<&Value> = review["missing"].as_array().unwrap().iter().collect();
        let personal: Vec<&&Value> = missing
            .iter()
            .filter(|request| request["kind"] == "personalRead")
            .collect();
        assert_eq!(personal.len(), 1, "{review}");
        assert_eq!(personal[0]["personal"]["dictionary"], dictionary.as_str());
        let ids: Vec<&Value> = missing.iter().map(|request| &request["id"]).collect();
        host.call(
            json!({"method": "approve", "reviewId": review["reviewId"], "ids": ids, "save": true}),
        )
        .unwrap();
        // Out of range or a katakana reading: refused, nothing written.
        for bad in [
            json!({"reading": "こうすい", "surface": "香水", "weight": 1001, "suppressed": false}),
            json!({"reading": "コウスイ", "surface": "香水", "weight": 1, "suppressed": false}),
        ] {
            assert!(
                host.call(
                    json!({"method": "personalAdjustSet", "dictionary": dictionary,
                    "items": [bad]})
                )
                .is_none()
            );
        }
        assert_eq!(
            host.call(
                json!({"method": "personalAdjustSet", "dictionary": dictionary, "items": [
                    {"reading": "こうすい", "surface": "香水", "weight": 3, "suppressed": false},
                    {"reading": "こうすい", "surface": "洪水", "weight": 0, "suppressed": true}
                ]})
            )
            .unwrap(),
            json!({"set": 2, "removed": 0})
        );
        let page = host
            .call(json!({"method": "personalAdjustList", "dictionary": dictionary, "limit": 10}))
            .unwrap();
        assert_eq!(page["total"], 2);
        drop(host);

        let (wake, events) = mpsc::channel();
        let observation = Observation::default();
        observation.set_waker(Some(Arc::new(move || {
            let _ = wake.send(());
        })));
        let background = Background::spawn_observed(
            Configuration {
                executable: executable.clone(),
                startup: HostStartup::FixedFile(host_file.clone()),
                graph: Some(Arc::new(selection)),
            },
            observation.clone(),
            (),
        )
        .unwrap();
        let next_event = || loop {
            if let Some(event) = background.poll().unwrap() {
                break event;
            }
            events
                .recv_timeout(TIMEOUT)
                .expect("waiting for Host event");
        };
        assert!(matches!(next_event(), Event::Ready(_)));
        let mut revision = 0;
        let mut convert = || {
            revision += 1;
            assert!(background.submit(RuntimeInput {
                revision,
                text: "kousui".into(),
                mode: diy_ime2_runtime::node::InputMode::Compose,
                route: None,
                routes: None,
            }));
            assert!(matches!(next_event(), Event::Started(_)));
            let Event::Converted(_, output) = next_event() else {
                panic!("expected conversion output")
            };
            output.candidates
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while convert() != ["香水"] {
            assert!(Instant::now() < deadline, "the weight never appeared");
            thread::sleep(WAIT);
        }
        // Deleting every adjustment in the Editor's Host removes them from the next conversions.
        let mut host = editor();
        assert_eq!(
            host.call(
                json!({"method": "personalAdjustDelete", "dictionary": dictionary,
                "words": null})
            )
            .unwrap(),
            json!({"deleted": 2})
        );
        drop(host);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !convert().is_empty() {
            assert!(Instant::now() < deadline, "the deleted weight stayed");
            thread::sleep(WAIT);
        }
        let stopped = background.request_stop();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !stopped.confirmed() {
            assert!(Instant::now() < deadline, "Host did not confirm shutdown");
            thread::sleep(WAIT);
        }
        let _ = std::fs::remove_file(&host_file);
        let _ = std::fs::remove_dir_all(&store);
    }

    #[test]
    #[ignore = "requires the real Windows Host and the official synthetic fixture"]
    fn selected_graph_uses_granted_input_flow_through_the_real_host() {
        let executable = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST").unwrap());
        let file = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST_CONFIG").unwrap());
        let spawn = |source, output| {
            let graph = serde_json::from_value(json!({
                "version": 1,
                "nodes": [
                    {"id": source, "kind": "input.text", "version": 1},
                    {"id": "hiragana", "kind": "text.romaji-to-hiragana", "version": 1}
                ],
                "edges": [{
                    "from": {"node": source, "port": "out"},
                    "to": {"node": "hiragana", "port": "in"}
                }]
            }))
            .unwrap();
            let (wake, events) = mpsc::channel();
            let observation = Observation::default();
            observation.set_waker(Some(Arc::new(move || {
                let _ = wake.send(());
            })));
            let background = Background::spawn_observed(
                Configuration {
                    executable: executable.clone(),
                    startup: HostStartup::FixedFile(file.clone()),
                    graph: Some(Arc::new(GraphSelection {
                        original: None,
                        ui: Default::default(),
                        segments: None,
                        reading: None,
                        learns: false,
                        graph,
                        text: Endpoint::new("hiragana", output),
                        candidates: None,
                        preedit: Some(Endpoint::new("hiragana", "pending")),
                    })),
                },
                observation.clone(),
                (),
            )
            .unwrap();
            (background, observation, events)
        };
        let next_event = |background: &Background, events: &Receiver<()>| loop {
            if let Some(event) = background.poll().unwrap() {
                break event;
            }
            events
                .recv_timeout(TIMEOUT)
                .expect("waiting for Host event");
        };
        let wait_for_stop = |background: &Background| {
            let stopped = background.request_stop();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !stopped.confirmed() {
                assert!(Instant::now() < deadline, "Host did not confirm shutdown");
                thread::sleep(WAIT);
            }
        };
        for (source, output) in [("different-input", "out"), ("input", "missing")] {
            let (rejected, observation, events) = spawn(source, output);
            assert!(matches!(next_event(&rejected, &events), Event::Unavailable));
            assert_eq!(observation.dispatched(), 0);
            wait_for_stop(&rejected);
        }

        // The fixture saved consent for this input flow in the official graph.
        let (background, observation, events) = spawn("input", "out");
        let Event::Ready(plan) = next_event(&background, &events) else {
            panic!("expected a ready plan");
        };
        // 確定イベント（#414）は今の構成のものだけを、1件ずつ番号を付けて受け取る。
        let commit = |plan: &Plan, surface: &str| {
            crate::learning::CandidateOffer::new(
                plan.clone(),
                "こうしょう".into(),
                vec!["交渉".into(), "校章".into()],
                0,
                None,
            )
            .unwrap()
            .commit(1, surface)
            .unwrap()
        };
        let wait_for_commits = |count: u64| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while observation.commits() < count {
                assert!(Instant::now() < deadline, "commit event was not received");
                thread::sleep(WAIT);
            }
        };
        assert!(background.submit_commit(commit(&plan, "校章")));
        wait_for_commits(1);
        let stale = Plan {
            version: plan.version.checked_next().unwrap(),
            ..plan.clone()
        };
        assert!(background.submit_commit(commit(&stale, "校章")));
        assert!(background.submit_commit(commit(&plan, "校章")));
        wait_for_commits(2);
        thread::sleep(WAIT * 5);
        assert_eq!(
            observation.commits(),
            2,
            "an older plan's commit is not recorded"
        );
        let (sequence, last) = observation.last_commit().unwrap();
        assert_eq!((sequence, last.surface.as_str(), last.rank), (2, "校章", 1));
        assert!(background.submit(RuntimeInput {
            revision: 1,
            text: "kana".into(),
            mode: diy_ime2_runtime::node::InputMode::Compose,
            route: None,
            routes: None,
        }));
        assert!(
            matches!(next_event(&background, &events), Event::Started(key) if key.input_revision == Some(1))
        );
        let Event::Converted(key, output) = next_event(&background, &events) else {
            panic!("expected conversion output")
        };
        assert_eq!(key.input_revision, Some(1));
        assert_eq!(output.conversion, Conversion::Text("かな".into()));
        assert!(output.candidates.is_empty());
        for (revision, text, expected) in [(2, "k", "k"), (3, "ka", "")] {
            assert!(background.submit_preedit(RuntimeInput {
                revision,
                text: text.into(),
                mode: diy_ime2_runtime::node::InputMode::Compose,
                route: None,
                routes: None,
            }));
            assert!(
                matches!(next_event(&background, &events), Event::Started(key) if key.input_revision == Some(revision))
            );
            let Event::Converted(key, output) = next_event(&background, &events) else {
                panic!("expected the preedit output");
            };
            assert_eq!(key.input_revision, Some(revision));
            assert_eq!(output.conversion, Conversion::Text(expected.into()));
            assert!(output.candidates.is_empty());
        }
        wait_for_stop(&background);
    }
}
