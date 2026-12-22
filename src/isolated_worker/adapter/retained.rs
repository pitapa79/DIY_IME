//! Session-owned fixed-official coordinator. Nodes hold weak links only.
use super::*;
use crate::execution_control::{ExecutionHost, RunDelivery, RunKey, RunPhase, RunSnapshot};
use crate::isolated_worker::{
    DriverPolicy, DriverStop, RetainedBinding, RetainedClient, RetainedReservation,
    RetainedWorkerRequest,
};
use std::sync::{Mutex, Weak, mpsc};

type Arguments = (OwnedInvocation, CompletionPermit, CancellationToken);
struct Route {
    owner: Weak<Shared>,
}
#[derive(Clone, Default)]
/// Routes of one prepared implementation. Several plan Nodes may share one
/// implementation (and its link); each route names the exact Node ids its
/// Owner serves, so an S1 Owner per Node and the fixed-official Owner coexist.
pub(super) struct NodeLink(Arc<Mutex<Vec<Route>>>);
struct Command {
    stage: usize,
    node: WasmNode,
    invocation: OwnedInvocation,
    completion: CompletionPermit,
    cancel: CancellationToken,
    done: mpsc::SyncSender<()>,
}
impl Command {
    fn fail(self, error: CoreError) {
        if !self.cancel.is_cancelled() || !self.completion.finish_cancelled() {
            self.completion.complete(Err(error));
        }
        let _ = self.done.send(());
    }
    fn legacy(self) {
        let completion = self.completion.clone();
        if let Err(error) = self
            .node
            .start_legacy(self.invocation, self.completion, self.cancel)
        {
            completion.complete(Err(error));
        }
        let _ = self.done.send(());
    }
}
struct Shared {
    send: mpsc::SyncSender<Command>,
    stop: CancellationToken,
    input: Mutex<Option<ActiveInput>>,
    lifetime: Mutex<Option<CancellationToken>>,
    physical: AtomicU64,
    ready: std::sync::atomic::AtomicBool,
    process_id: Arc<AtomicU64>,
    generation: AtomicU64,
    start: std::sync::atomic::AtomicBool,
    ids: Vec<String>,
    replies: AtomicU64,
    /// One cancellation forwarder for queued callbacks (#223).
    forwarder: Mutex<Option<mpsc::Sender<Forward>>>,
    /// Set by input activity (#227). After an idle retirement only, the
    /// coordinator starts the replacement Worker before the next conversion.
    prestart: std::sync::atomic::AtomicBool,
    /// Largest reply one Worker call may return; twice this is reserved as
    /// reply workspace for the Worker's lifetime. A larger reply moves the
    /// call to the ordinary path before publication.
    reply_limit: u64,
    /// S1: replace an ended Worker without waiting for the next conversion.
    eager: bool,
    /// S1 Node inside an application route (#472): no Worker starts before
    /// the first input reaches this Node and claims a slot of the plan's pool
    /// (the second value is the claimed bytes). Once used, it is retained as
    /// usual and keeps its slot until the Owner ends.
    on_first_input: Option<(Arc<S1Pool>, u64)>,
}
/// Worker slots and reply/resource bytes that route Nodes of one active plan
/// share (#472). A route Node holds no slot until its first input, so a plan
/// may install more of them than may live; the pool keeps the live S1 Workers
/// within the same bound as eagerly started ones.
#[derive(Default)]
pub(in crate::isolated_worker) struct S1Pool {
    free: Mutex<(u64, u64)>,
}
impl S1Pool {
    /// Set the free workers and bytes once, before any Owner starts.
    pub(in crate::isolated_worker) fn set(&self, workers: u64, bytes: u64) {
        *self.free.lock().unwrap_or_else(|p| p.into_inner()) = (workers, bytes);
    }
    fn claim(self: &Arc<Self>, bytes: u64) -> Option<PoolClaim> {
        let mut free = self.free.lock().unwrap_or_else(|p| p.into_inner());
        if free.0 == 0 || free.1 < bytes {
            return None;
        }
        free.0 -= 1;
        free.1 -= bytes;
        Some(PoolClaim {
            pool: self.clone(),
            bytes,
        })
    }
}
/// Returned to the pool only after the Owner's Worker has ended.
struct PoolClaim {
    pool: Arc<S1Pool>,
    bytes: u64,
}
impl Drop for PoolClaim {
    fn drop(&mut self) {
        let mut free = self.pool.free.lock().unwrap_or_else(|p| p.into_inner());
        free.0 += 1;
        free.1 += self.bytes;
    }
}
/// A queued callback whose cancellation must reach the active Worker input.
struct Forward {
    key: RunKey,
    token: CancellationToken,
    done: mpsc::Receiver<()>,
}
/// One long-lived thread replaces the per-callback forwarding thread. It keeps
/// the same 5 ms cancellation poll and ends with the Owner.
fn forward_cancellations(shared: Weak<Shared>, registrations: mpsc::Receiver<Forward>) {
    let mut entries: Vec<Forward> = Vec::new();
    loop {
        match registrations.recv_timeout(Duration::from_millis(5)) {
            Ok(entry) => entries.push(entry),
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) if entries.is_empty() => return,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                std::thread::sleep(Duration::from_millis(5))
            }
        }
        while let Ok(entry) = registrations.try_recv() {
            entries.push(entry);
        }
        let Some(shared) = shared.upgrade() else {
            return;
        };
        entries.retain(|entry| match entry.done.try_recv() {
            Ok(()) | Err(mpsc::TryRecvError::Disconnected) => false,
            Err(mpsc::TryRecvError::Empty) => {
                if entry.token.is_cancelled() {
                    shared.cancel_input(&entry.key);
                }
                true
            }
        });
    }
}
impl Shared {
    /// Return a sender to the Owner's forwarding thread, starting it once.
    fn forwarder(self: &Arc<Self>) -> Option<mpsc::Sender<Forward>> {
        let mut slot = self.forwarder.lock().unwrap_or_else(|p| p.into_inner());
        if slot.is_none() {
            let (send, receive) = mpsc::channel();
            let weak = Arc::downgrade(self);
            std::thread::Builder::new()
                .name("diyime-retained-cancel-forward".into())
                .spawn(move || forward_cancellations(weak, receive))
                .ok()?;
            *slot = Some(send);
        }
        slot.clone()
    }
}
struct ActiveInput {
    key: RunKey,
    cancel: CancellationToken,
    completed: bool,
}
fn successful(snapshot: &RunSnapshot) -> bool {
    snapshot.current
        && snapshot.state == RunPhase::Terminal
        && snapshot.result.as_ref().is_some_and(|r| {
            matches!(
                r.delivery,
                RunDelivery::Complete | RunDelivery::Recovered | RunDelivery::NoOutput
            )
        })
}
impl Shared {
    fn cancel_input(&self, key: &RunKey) {
        if let Some(input) = &*self.input.lock().unwrap_or_else(|p| p.into_inner())
            && &input.key == key
            && !input.completed
        {
            input.cancel.cancel();
        }
    }
    fn completed(&self, key: &RunKey) -> bool {
        self.input
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|input| &input.key == key && input.completed)
    }
    fn close(&self) {
        self.stop.cancel();
        if let Some(cancel) = &*self.lifetime.lock().unwrap_or_else(|p| p.into_inner()) {
            cancel.cancel();
        }
        if let Some(input) = &*self.input.lock().unwrap_or_else(|p| p.into_inner()) {
            input.cancel.cancel();
        }
    }
}
impl NodeLink {
    pub(super) fn start(
        &self,
        node: &WasmNode,
        arguments: Arguments,
    ) -> Result<(), Box<Arguments>> {
        let node_id = arguments.0.context().node_id;
        let Some((shared, stage)) = self
            .0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter_map(|route| route.owner.upgrade())
            .find_map(|shared| {
                let stage = shared.ids.iter().position(|id| id == node_id)?;
                Some((shared, stage))
            })
        else {
            return Err(Box::new(arguments));
        };
        let (invocation, completion, cancel) = arguments;
        let node = node.clone();
        let token = cancel.clone();
        let key = invocation.key().clone();
        let (done, receive) = mpsc::sync_channel(1);
        // Core already owns this callback's bounded physical/input reservation.
        // This thread forwards cancellation while the coordinator blocks in IO.
        let mut command = Command {
            stage,
            node,
            invocation,
            completion,
            cancel,
            done,
        };
        // An idle coordinator takes the command at once (#223). The forwarder
        // is running before the send, so a sent command always has its
        // cancellation forwarded. A full queue, or a forwarder that cannot
        // start, keeps the per-call forwarding thread below.
        if let Some(forwarder) = shared.forwarder() {
            match shared.send.try_send(command) {
                Ok(()) => {
                    // A failed registration only means the forwarder ended
                    // with the Owner; the coordinator still checks the token
                    // at dequeue and follows it during the Worker call.
                    let _ = forwarder.send(Forward {
                        key,
                        token,
                        done: receive,
                    });
                    return Ok(());
                }
                Err(mpsc::TrySendError::Full(returned)) => command = returned,
                Err(mpsc::TrySendError::Disconnected(returned)) => {
                    returned.fail(fail("retained-closed", "retained Session is closed"));
                    return Ok(());
                }
            }
        }
        // A failed thread creation must return ownership to the caller.
        let owned = Arc::new(Mutex::new(Some(command)));
        let worker_owned = owned.clone();
        let worker = std::thread::Builder::new()
            .name("diyime-retained-callback".into())
            .spawn(move || {
                let command = worker_owned
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take()
                    .unwrap();
                if let Err(error) = shared.send.send(command) {
                    error
                        .0
                        .fail(fail("retained-closed", "retained Session is closed"));
                    return;
                }
                loop {
                    match receive.recv_timeout(Duration::from_millis(5)) {
                        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if token.is_cancelled() {
                                shared.cancel_input(&key);
                            }
                        }
                    }
                }
            });
        match worker {
            Ok(_) => Ok(()),
            Err(_) => {
                let command = owned
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take()
                    .unwrap();
                Err(Box::new((
                    command.invocation,
                    command.completion,
                    command.cancel,
                )))
            }
        }
    }
}

pub(in crate::isolated_worker) struct Owner {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Owner {
    /// Called only with actual prepared nodes from the exact static-reviewed plan.
    pub(in crate::isolated_worker) fn install(
        host: ExecutionHost,
        controller: GuardedController,
        stages: Vec<(String, WasmNode, Value)>,
    ) -> Result<Option<Self>, CoreError> {
        if stages.len() != 4 {
            return Err(fail("retained-plan", "four prepared stages required"));
        }
        let reply_limit = host.policy().max_result_bytes_per_run.min(8 * 1024 * 1024);
        Self::install_stages(host, controller, stages, reply_limit, false)
    }
    /// Reply limit of one S1 Worker. Its doubled reservation is held while
    /// the Worker lives, so the Host bounds S1 Workers by this cost.
    pub(in crate::isolated_worker) fn s1_reply_limit(host: &ExecutionHost) -> u64 {
        host.policy().max_result_bytes_per_run.min(256 * 1024)
    }
    /// S1 (#109): one Owner, one Worker and one AppContainer per qualified
    /// Node. Called only with a Host qualification of the active plan's actual
    /// Node and its exact validated configuration.
    ///
    /// `on_first_input` (#472): the Node runs only when its route is selected,
    /// so its Worker starts with the first input that reaches it, after it
    /// claims a slot and these bytes from the plan's pool.
    pub(in crate::isolated_worker) fn install_s1(
        host: ExecutionHost,
        controller: GuardedController,
        qualified: &super::s1::Qualified,
        on_first_input: Option<(Arc<S1Pool>, u64)>,
    ) -> Result<Option<Self>, CoreError> {
        let reply_limit = Self::s1_reply_limit(&host);
        Self::install_stages_with(
            host,
            controller,
            vec![(
                qualified.record.node_id.clone(),
                qualified.node.clone(),
                qualified.config.clone(),
            )],
            reply_limit,
            true,
            on_first_input,
        )
    }
    fn install_stages(
        host: ExecutionHost,
        controller: GuardedController,
        stages: Vec<(String, WasmNode, Value)>,
        reply_limit: u64,
        eager: bool,
    ) -> Result<Option<Self>, CoreError> {
        Self::install_stages_with(host, controller, stages, reply_limit, eager, None)
    }
    fn install_stages_with(
        host: ExecutionHost,
        controller: GuardedController,
        stages: Vec<(String, WasmNode, Value)>,
        reply_limit: u64,
        eager: bool,
        on_first_input: Option<(Arc<S1Pool>, u64)>,
    ) -> Result<Option<Self>, CoreError> {
        let mut ids = Vec::new();
        let mut nodes = Vec::new();
        let mut configs = Vec::new();
        for (id, node, config) in stages {
            ids.push(id);
            nodes.push(node);
            configs.push(config);
        }
        if nodes.is_empty() || nodes.len() > 16 {
            return Err(fail("retained-plan", "bounded prepared stages required"));
        }
        let policy = &nodes[0].artifact.0.policy;
        // Unsupported policies keep the legacy path; never add fuel/memory caps.
        if host.policy().max_physical_jobs < 2
            || host.policy().max_queued_jobs < 1
            || !policy.supports_range_pipeline()
            || nodes.iter().zip(&configs).any(|(node, config)| {
                let image = retained_artifact(node, config).0;
                node.network.is_some()
                    || node.has_inference()
                    || image.policy != *policy
                    || !Arc::ptr_eq(&image.runtime_files, &nodes[0].artifact.0.runtime_files)
            })
        {
            return Ok(None);
        }
        let (send, receive) = mpsc::sync_channel(1);
        let shared = Arc::new(Shared {
            send,
            stop: CancellationToken::default(),
            input: Mutex::new(None),
            lifetime: Mutex::new(None),
            physical: AtomicU64::new(0),
            ready: std::sync::atomic::AtomicBool::new(false),
            process_id: Arc::new(AtomicU64::new(0)),
            generation: AtomicU64::new(0),
            start: std::sync::atomic::AtomicBool::new(false),
            ids: ids.clone(),
            replies: AtomicU64::new(0),
            forwarder: Mutex::new(None),
            prestart: std::sync::atomic::AtomicBool::new(false),
            reply_limit,
            eager,
            on_first_input,
        });
        let worker_shared = shared.clone();
        let links: Vec<_> = nodes.iter().map(|n| n.retained.clone()).collect();
        let thread = std::thread::Builder::new()
            .name("diyime-retained-session".into())
            .spawn(move || {
                while !worker_shared.start.load(Ordering::Acquire)
                    && !worker_shared.stop.is_cancelled()
                {
                    std::thread::sleep(Duration::from_millis(1));
                }
                if worker_shared.stop.is_cancelled() {
                    return;
                }
                coordinate(
                    host,
                    controller,
                    nodes,
                    ids,
                    configs,
                    worker_shared,
                    receive,
                )
            })
            .map_err(|_| fail("worker-thread", "retained Session thread unavailable"))?;
        for link in &links {
            let mut routes = link.0.lock().unwrap_or_else(|p| p.into_inner());
            routes.retain(|route| route.owner.strong_count() > 0);
            routes.push(Route {
                owner: Arc::downgrade(&shared),
            });
        }
        Ok(Some(Self {
            shared,
            thread: Some(thread),
        }))
    }
    pub(in crate::isolated_worker) fn physical_jobs(&self) -> u64 {
        self.shared.physical.load(Ordering::Acquire)
    }
    /// Open only after the preceding owner has actually ended and cleaned up.
    pub(in crate::isolated_worker) fn start(&self) {
        self.shared.start.store(true, Ordering::Release);
    }
    /// Input activity hint (#227). No input reaches the Worker through it; it
    /// only lets an idle-retired Owner start its replacement Worker early.
    pub(in crate::isolated_worker) fn prestart(&self) {
        self.shared.prestart.store(true, Ordering::Release);
    }
    /// Capture the actual completed Core state before Host invalidation can
    /// withdraw the snapshot. A guest reply is never this witness.
    pub(in crate::isolated_worker) fn witness_terminal(&self, controller: &GuardedController) {
        let key = self
            .shared
            .input
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(|input| input.key.clone());
        if let Some(key) = key
            && controller
                .get_run(&key)
                .is_ok_and(|snapshot| successful(&snapshot))
            && let Some(input) = self
                .shared
                .input
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .as_mut()
            && input.key == key
        {
            input.completed = true;
        }
    }
    pub(in crate::isolated_worker) fn ready(&self) -> bool {
        self.shared.ready.load(Ordering::Acquire)
    }
    pub(in crate::isolated_worker) fn process_id(&self) -> Option<u64> {
        let id = self.shared.process_id.load(Ordering::Acquire);
        (id != 0).then_some(id)
    }
    pub(in crate::isolated_worker) fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Acquire)
    }
    pub(in crate::isolated_worker) fn decoded_replies(&self) -> u64 {
        self.shared.replies.load(Ordering::Acquire)
    }
    pub(in crate::isolated_worker) fn active_input(&self) -> bool {
        self.shared
            .input
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|input| !input.completed)
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        self.shared.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Native {
    client: Option<RetainedClient>,
    cancel: CancellationToken,
    thread: Option<std::thread::JoinHandle<Result<Option<ExitReceipt>, CoreError>>>,
    _pin: RetainedReservation,
    shared: Arc<Shared>,
}
fn limits(
    budget: Duration,
    resources: &std::collections::BTreeMap<String, Arc<[u8]>>,
) -> ResourceRangeLimits {
    // v1 still uses the original payload. Pin and charge the exact immutable
    // snapshot allocation; this is not the A prepared-artifact role profile.
    ResourceRangeLimits {
        max_resources: resources.len().max(1) as u32,
        max_snapshot_bytes: resources
            .values()
            .map(|bytes| bytes.len())
            .sum::<usize>()
            .max(1),
        max_read_bytes: 1,
        max_total_read_bytes: 1,
        max_reads: 1,
        budget,
    }
}
fn scope(
    node: &WasmNode,
    id: &str,
    config: &Value,
    key: &RunKey,
    cancel: CancellationToken,
    budget: Duration,
) -> Result<ResourceRangeSession, CoreError> {
    if let Some(prepared) = node.prepared_dictionary(config) {
        return prepared.scope(node, id, key, cancel, budget);
    }
    let resources = node
        .dictionary
        .as_ref()
        .map(|plans| plans.snapshots(config))
        .transpose()?
        .unwrap_or_default();
    let limits = limits(budget, &resources);
    if resources.is_empty() {
        return ResourceRangeSession::open_empty(
            node.gate.clone(),
            node.grant_target(&key.session_epoch, key.plan_version, id),
            key.clone(),
            cancel,
            limits,
        );
    }
    ResourceRangeSession::open(
        node.gate.clone(),
        node.grant_target(&key.session_epoch, key.plan_version, id),
        key.clone(),
        cancel,
        resources,
        limits,
    )
}

fn retained_artifact(node: &WasmNode, config: &Value) -> WasmArtifact {
    node.prepared_dictionary(config).map_or_else(
        || node.artifact.clone(),
        |prepared| prepared.consumer.clone(),
    )
}

impl Native {
    fn start(
        host: &ExecutionHost,
        controller: &GuardedController,
        nodes: &[WasmNode],
        ids: &[String],
        configs: &[Value],
        shared: &Arc<Shared>,
    ) -> Result<Self, CoreError> {
        // A full Core request queue is transient: retry briefly rather than
        // drop this Worker start to the ordinary path.
        let mut attempts = 0;
        let state = loop {
            match controller.control_state() {
                Err(error) if error.code == "busy" && attempts < 20 => {
                    attempts += 1;
                    std::thread::sleep(Duration::from_millis(5));
                }
                other => break other?,
            }
        };
        let key = RunKey {
            session_epoch: controller.session_epoch().clone(),
            plan_version: state
                .active_plan_version
                .ok_or_else(|| fail("retained-plan", "active plan required"))?,
            run_id: DecimalId::new(1)?,
            input_revision: None,
            delivery_generation: state.delivery_generation,
        };
        let cancel = CancellationToken::default();
        *shared.lifetime.lock().unwrap_or_else(|p| p.into_inner()) = Some(cancel.clone());
        if shared.stop.is_cancelled() {
            cancel.cancel();
        }
        let mut modules: Vec<WasmArtifact> = Vec::new();
        let bindings = nodes
            .iter()
            .zip(ids)
            .zip(configs)
            .map(|((node, id), config)| {
                let artifact = retained_artifact(node, config);
                let slot = modules
                    .iter()
                    .position(|module| module.0.module == artifact.0.module)
                    .unwrap_or_else(|| {
                        let slot = modules.len();
                        modules.push(artifact);
                        slot
                    });
                Ok(RetainedBinding {
                    module_slot: slot as u32,
                    scope: scope(
                        node,
                        id,
                        config,
                        &key,
                        cancel.clone(),
                        Duration::from_secs(600),
                    )?,
                })
            })
            .collect::<Result<Vec<_>, CoreError>>()?;
        let pin = RetainedReservation::reserve(host, bindings, &cancel)?;
        let reply_limit = shared.reply_limit;
        let (client, request) = RetainedClient::channel(
            host.clone(),
            pin.clone(),
            (0..ids.len()).collect(),
            DriverPolicy {
                idle_timeout: Duration::from_secs(60),
                input_timeout: Duration::from_secs(120),
                max_calls: 4096,
                max_input_bytes: 32 * 1024 * 1024,
                max_reply_bytes: reply_limit,
            },
        )?;
        let artifact = nodes[0].artifact.clone();
        shared.ready.store(false, Ordering::Release);
        shared.process_id.store(0, Ordering::Release);
        let process_id = shared.process_id.clone();
        let cleanup_pin = pin.clone();
        let control = RunControl {
            cancel: cancel.clone(),
            walltime: Some(Duration::from_secs(600)),
            termination_grace: artifact.0.policy.termination_grace,
        };
        let thread = std::thread::Builder::new()
            .name("diyime-retained-native-owner".into())
            .spawn(move || {
                artifact.retained_lifetime(&modules, request, &control, cleanup_pin, process_id)
            })
            .map_err(|_| fail("worker-thread", "retained native owner unavailable"))?;
        shared.physical.fetch_add(1, Ordering::AcqRel);
        shared.generation.fetch_add(1, Ordering::AcqRel);
        Ok(Self {
            client: Some(client),
            cancel,
            thread: Some(thread),
            _pin: pin,
            shared: shared.clone(),
        })
    }
}
impl Drop for Native {
    fn drop(&mut self) {
        self.shared.ready.store(false, Ordering::Release);
        self.cancel.cancel();
        drop(self.client.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.shared.physical.fetch_sub(1, Ordering::AcqRel);
        self.shared.process_id.store(0, Ordering::Release);
    }
}

impl WasmArtifact {
    fn retained_lifetime(
        &self,
        modules: &[WasmArtifact],
        request: RetainedWorkerRequest,
        control: &RunControl,
        _cleanup_pin: RetainedReservation,
        process_id: Arc<AtomicU64>,
    ) -> Result<Option<ExitReceipt>, CoreError> {
        // A prepared unused profile, or one created on the long-lived creation
        // thread, never on this short-lived owner thread (#255).
        let mut profile = self
            .0
            .profile_pool
            .as_ref()
            .and_then(|pool| pool.take())
            .map(Ok)
            .unwrap_or_else(super::profile_pool::create)
            .map_err(|_| fail("worker-isolation", "AppContainer unavailable"))?;
        let runtime = self.runtime_code_files()?;
        let module_code = modules
            .iter()
            .map(WasmArtifact::retained_code)
            .collect::<Result<Vec<_>, CoreError>>()?;
        let mut runtime_lease = runtime.lease(&profile)?;
        let mut module_leases = Vec::new();
        let receipt = (|| {
            let mut args: Vec<OsString> = vec![
                "--retained-resources-v1".into(),
                runtime.cache.path().join("wasmtime.dll").into_os_string(),
                "4096".into(),
                self.0.policy.fuel_per_call.unwrap().to_string().into(),
                self.0.policy.wasm_memory_bytes.unwrap().to_string().into(),
            ];
            // Stages sharing the official native code share its files: one
            // lease each, and the Worker compiles or loads them once.
            let mut leased: Vec<&Arc<CodeFiles>> = Vec::new();
            for (files, name, length) in &module_code {
                if !leased.iter().any(|known| Arc::ptr_eq(known, files)) {
                    module_leases.push(files.lease(&profile)?);
                    leased.push(files);
                }
                args.push(files.cache.path().join(name).into_os_string());
                args.push(length.into());
            }
            let job = Job::with_memory_limit(self.0.policy.process_memory_bytes)
                .map_err(|_| fail("worker-isolation", "Worker Job unavailable"))?;
            crate::isolated_worker::pipe::execute_retained_observed(
                &profile,
                &job,
                &runtime.cache,
                &runtime.cache.path().join("worker.exe"),
                &args,
                request,
                control,
                Some(crate::isolated_worker::pipe::RetainedObservation {
                    activity: self.0.activity.clone(),
                    process_id,
                }),
            )
            .map(settle)
            .map_err(|_| fail("worker-start", "retained Worker could not start"))
        })();
        // Keep the original pin on this same thread until actual exit/IO and ACL
        // cleanup. A cleanup retry cannot mint a successor or refund ownership.
        for mut lease in module_leases {
            while lease.release().is_err() {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        while runtime_lease.release().is_err() {
            std::thread::sleep(Duration::from_millis(100));
        }
        drop(runtime_lease);
        while profile.delete().is_err() {
            std::thread::sleep(Duration::from_millis(100));
        }
        receipt
    }
}

// Only after the first idle retirement, recover the normal fast restart
// path without keeping a guest alive. No guest, request or dictionary is
// passed to the compile-only Workers. One lease covers their serial lifetimes.
struct IdleCompilation {
    cancel: CancellationToken,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl IdleCompilation {
    fn start(host: &ExecutionHost, nodes: &[WasmNode], configs: &[Value]) -> Option<Self> {
        let modules: Vec<_> = nodes
            .iter()
            .zip(configs)
            .map(|(node, config)| retained_artifact(node, config))
            .filter(|artifact| artifact.0.session_wasm.is_some())
            .collect();
        if modules.is_empty() {
            return None;
        }
        Self::spawn(host, move |stop| {
            for module in modules {
                if stop.is_cancelled() {
                    break;
                }
                // Only prepare the image. A miss leaves the JIT path available.
                let _ = module.worker_image(&stop);
            }
        })
    }
    fn spawn(
        host: &ExecutionHost,
        work: impl FnOnce(CancellationToken) + Send + 'static,
    ) -> Option<Self> {
        use crate::execution_control::ResourceUsage;
        let slot = host
            .try_reserve(ResourceUsage {
                physical_jobs: 1,
                ..ResourceUsage::default()
            })
            .ok()?;
        let cancel = CancellationToken::default();
        let stop = cancel.clone();
        let thread = std::thread::Builder::new()
            .name("diyime-idle-compile".into())
            .spawn(move || {
                let _slot = slot;
                work(stop);
            })
            .ok()?;
        Some(Self {
            cancel,
            thread: Some(thread),
        })
    }
}
impl Drop for IdleCompilation {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn coordinate(
    host: ExecutionHost,
    controller: GuardedController,
    nodes: Vec<WasmNode>,
    ids: Vec<String>,
    configs: Vec<Value>,
    shared: Arc<Shared>,
    receive: mpsc::Receiver<Command>,
) {
    // A Node of an application route starts its Worker with its first input
    // (#472); until then it holds no process, reservation, reply workspace or
    // pool slot. The slot is declared first so it is released last.
    let mut claim: Option<PoolClaim> = None;
    let mut used = shared.on_first_input.is_none();
    let mut native = if used {
        Native::start(&host, &controller, &nodes, &ids, &configs, &shared).ok()
    } else {
        None
    };
    let mut pending = None;
    let mut idle_retired = false;
    let mut idle_compile = None;
    let mut attempted = false;
    let mut eager_at: Option<std::time::Instant> = None;
    // The Session's end is also delivered by `stop` when the Owner drops.
    // Poll Core at a bounded rate: with one Owner per S1 Node, a 5 ms poll
    // from each would fill Core's bounded request queue. A full queue
    // ("busy") is transient and never ends the Owner.
    let mut checked: Option<std::time::Instant> = None;
    while !shared.stop.is_cancelled() {
        if checked.is_none_or(|at| at.elapsed() >= Duration::from_millis(100)) {
            match controller.control_state() {
                Ok(_) => checked = Some(std::time::Instant::now()),
                Err(error) if error.code == "busy" => (),
                Err(_) => break,
            }
        }
        // Record why a Worker ended before readiness polling can drop it:
        // after an idle stop the readiness check fails too.
        if let Some(cause) = native
            .as_ref()
            .and_then(|n| n.client.as_ref().unwrap().stop_cause())
        {
            idle_retired = cause == DriverStop::Idle;
            drop(native.take());
            if idle_retired && !attempted && !shared.eager && !shared.stop.is_cancelled() {
                attempted = true;
                if pending.is_none() && !shared.prestart.load(Ordering::Acquire) {
                    idle_compile = IdleCompilation::start(&host, &nodes, &configs);
                }
            }
        }
        let ready = native
            .as_mut()
            .map(|owner| owner.client.as_mut().unwrap().poll_ready());
        match ready {
            Some(Ok(value)) => shared.ready.store(value, Ordering::Release),
            Some(Err(_)) => {
                idle_retired = false;
                drop(native.take())
            }
            None => (),
        }
        // Only an idle retirement may be replaced early on an input hint. A
        // failed or stopped Worker waits for an actual conversion, as before.
        let hinted = shared.prestart.swap(false, Ordering::AcqRel);
        if native.is_none() && idle_retired && hinted {
            drop(idle_compile.take());
            idle_retired = false;
            native = Native::start(&host, &controller, &nodes, &ids, &configs, &shared).ok();
        }
        // S1 only: a Worker that ended for any reason but idleness (a stale
        // delivery generation after a cancellation, an input cancelled or
        // failed on it, a crash) is replaced at once, at most once a second.
        // `drop` above has already waited for the old Worker's actual exit and
        // cleanup; the replacement is a fresh process that holds no input.
        if shared.eager
            && used
            && native.is_none()
            && pending.is_none()
            && !idle_retired
            && eager_at.is_none_or(|at| at.elapsed() >= Duration::from_secs(1))
        {
            eager_at = Some(std::time::Instant::now());
            native = Native::start(&host, &controller, &nodes, &ids, &configs, &shared).ok();
        }
        let command = match pending
            .take()
            .map(Ok)
            .unwrap_or_else(|| receive.recv_timeout(Duration::from_millis(5)))
        {
            Ok(command) => command,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        drop(idle_compile.take());
        if command.cancel.is_cancelled() {
            command.fail(fail("worker-cancelled", "invocation cancelled"));
            continue;
        }
        if command.stage != 0 {
            command.legacy();
            continue;
        }
        if !used {
            // A full pool keeps this input on the ordinary path; a later input
            // may claim a slot that another Owner returned.
            let Some(slot) = shared
                .on_first_input
                .as_ref()
                .and_then(|(pool, bytes)| pool.claim(*bytes))
            else {
                command.legacy();
                continue;
            };
            claim.replace(slot);
            used = true;
        }
        if native.is_none() {
            native = Native::start(&host, &controller, &nodes, &ids, &configs, &shared).ok();
        }
        let Some(owner) = native.as_mut() else {
            command.legacy();
            continue;
        };
        if owner
            .client
            .as_mut()
            .unwrap()
            .wait_ready(Duration::from_secs(10))
            .is_err()
        {
            drop(native.take());
            command.legacy();
            continue;
        }
        shared.ready.store(true, Ordering::Release);
        if command.cancel.is_cancelled() {
            command.fail(fail(
                "worker-cancelled",
                "invocation cancelled before delivery",
            ));
            continue;
        }
        let key = command.invocation.key().clone();
        let input_cancel = CancellationToken::default();
        *shared.input.lock().unwrap_or_else(|p| p.into_inner()) = Some(ActiveInput {
            key: key.clone(),
            cancel: input_cancel.clone(),
            completed: false,
        });
        let mut begin_error = None;
        let mut input = owner
            .client
            .as_mut()
            .unwrap()
            .begin_input(key.clone(), input_cancel.clone())
            .map_err(|error| {
                begin_error = Some(error.code);
            })
            .ok();
        if input.is_none() {
            drop(input);
            drop(native.take());
            *shared.input.lock().unwrap_or_else(|p| p.into_inner()) = None;
            if matches!(
                begin_error.as_deref(),
                Some("retained-call-limit" | "retained-scope")
            ) {
                pending = Some(command);
            } else {
                command.legacy();
            }
            continue;
        }
        let mut next = Some(command);
        let mut completed = 0usize;
        let mut failed = None;
        let mut fallback = None;
        let mut finished = false;
        loop {
            if let Some(command) = next.take() {
                if command.stage != completed || command.invocation.key() != &key {
                    failed = Some((
                        command,
                        fail("retained-stage-order", "unexpected Core stage"),
                    ));
                    break;
                }
                if input.as_ref().unwrap().remaining_budget()
                    < command.node.artifact.0.policy.walltime.unwrap()
                {
                    fallback = Some(command);
                    break;
                }
                let work = (|| {
                    let invocation = &command.invocation;
                    let request_phase = invocation.trace_host_phase(HostTracePhase::Request);
                    if command.cancel.is_cancelled() {
                        input_cancel.cancel();
                        return Err(fail(
                            "worker-cancelled",
                            "invocation cancelled before delivery",
                        ));
                    }
                    if command.invocation.config() != &configs[completed] {
                        return Err(fail(
                            "retained-plan",
                            "prepared stage configuration changed",
                        ));
                    }
                    command.node.validate_config(command.invocation.config())?;
                    let mut scope = scope(
                        &command.node,
                        &ids[completed],
                        command.invocation.config(),
                        &key,
                        input_cancel.clone(),
                        command.node.artifact.0.policy.walltime.unwrap(),
                    )?;
                    scope.follow_cancellation(command.cancel.clone())?;
                    let request = if let Some(prepared) =
                        command.node.prepared_dictionary(invocation.config())
                    {
                        prepared.request(invocation, &command.node.definition, &mut scope)?
                    } else {
                        let mut request = wire::execution(invocation, &command.node.definition)?;
                        if let Some(plans) = &command.node.dictionary {
                            request["operation"]["resources"] =
                                plans.payload(command.invocation.config())?;
                        }
                        request
                    };
                    let bytes = serde_json::to_vec(&request)
                        .map_err(|_| fail("worker-request", "request serialization failed"))?;
                    drop(request_phase);
                    let data = input.as_mut().unwrap().call(bytes, scope)?;
                    shared.replies.fetch_add(1, Ordering::AcqRel);
                    let outputs = wire::retained_outputs(data, &command.node.definition)?;
                    input.as_mut().unwrap().publish_stage(|| {
                        if command.cancel.is_cancelled() {
                            return Err(fail("worker-cancelled", "invocation cancelled"));
                        }
                        if !command.completion.complete(Ok(outputs)) {
                            return Err(fail("worker-cancelled", "Core completion withdrawn"));
                        }
                        Ok(())
                    })
                })();
                if let Err(error) = work {
                    if matches!(
                        error.code.as_str(),
                        "retained-input-limit" | "retained-reply-limit" | "busy"
                    ) {
                        fallback = Some(command);
                    } else {
                        failed = Some((command, error));
                    }
                    break;
                }
                completed += 1;
                let _ = command.done.send(());
            }
            if completed == ids.len() {
                finished = input.take().unwrap().finish(|| Ok(())).is_ok();
                break;
            }
            if shared.stop.is_cancelled() || input_cancel.is_cancelled() {
                break;
            }
            // Core dispatches the next stage of a current, non-terminal run,
            // so a same-key command needs no snapshot round trip through the
            // Core actor first (#223). Every other outcome keeps the snapshot
            // checks below.
            let mut early = None;
            match receive.recv_timeout(Duration::from_millis(5)) {
                Ok(command) if command.invocation.key() == &key => {
                    next = Some(command);
                    continue;
                }
                Ok(command) => early = Some(command),
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if let Some(command) = early.take_if(|_| shared.stop.is_cancelled()) {
                pending = Some(command);
                break;
            }
            let snapshot = controller.get_run(&key);
            if shared.completed(&key) || snapshot.as_ref().is_ok_and(successful) {
                let suffix: Vec<_> = (completed..ids.len()).collect();
                finished = input
                    .take()
                    .unwrap()
                    .finish_unexecuted_suffix(&suffix, || Ok(()))
                    .is_ok();
                if let Some(command) = early.take() {
                    pending = Some(command);
                }
                break;
            }
            if !snapshot
                .is_ok_and(|snapshot| snapshot.current && snapshot.state != RunPhase::Terminal)
            {
                if let Some(command) = early.take() {
                    pending = Some(command);
                }
                break;
            }
            let received = match early.take() {
                Some(command) => Ok(command),
                None => receive.recv_timeout(Duration::from_millis(5)),
            };
            match received {
                Ok(command) if command.invocation.key() == &key => next = Some(command),
                Ok(command) => {
                    // An independent live run may use the legacy path. A replaced
                    // input must wait for this original Worker to end first.
                    if controller
                        .get_run(&key)
                        .is_ok_and(|s| s.current && s.state != RunPhase::Terminal)
                    {
                        command.legacy();
                    } else {
                        pending = Some(command);
                        if shared.completed(&key) {
                            let suffix: Vec<_> = (completed..ids.len()).collect();
                            finished = input
                                .take()
                                .unwrap()
                                .finish_unexecuted_suffix(&suffix, || Ok(()))
                                .is_ok();
                        }
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        // Non-consuming exits still own the input guard here.
        // Successful finish consumed it above; Rust enforces the exclusive client.
        drop(input);
        if !finished {
            drop(native.take());
        }
        *shared.input.lock().unwrap_or_else(|p| p.into_inner()) = None;
        // A Worker that has used up its calls would be replaced by the next
        // input, which then waits for the new process (#477). Replace it now,
        // between inputs. Only one Worker per Owner exists at a time: `drop`
        // waits for the old Worker's exit before the new one starts.
        if finished
            && !shared.stop.is_cancelled()
            && native
                .as_ref()
                .is_some_and(|owner| owner.client.as_ref().unwrap().exhausted())
        {
            drop(native.take());
            native = Native::start(&host, &controller, &nodes, &ids, &configs, &shared).ok();
        }
        if let Some((command, error)) = failed {
            command.fail(error);
        }
        if let Some(command) = fallback {
            command.legacy();
        }
    }
    drop(idle_compile);
    drop(native);
    if let Some(command) = pending {
        command.fail(fail("retained-closed", "retained Session is closed"));
    }
    while let Ok(command) = receive.try_recv() {
        command.fail(fail("retained-closed", "retained Session is closed"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution_control::{ExecutionService, ResourcePolicy, ResourceUsage, StartRequest};
    use crate::{
        builtins::register_system_nodes,
        graph::{ExecutionPlan, Graph},
        node::Registry,
    };

    #[test]
    fn idle_compilation_reserves_and_joins_before_replacement() {
        let policy: Value = serde_json::from_str(include_str!(
            "../../../tests/contracts/execution_control.json"
        ))
        .unwrap();
        let host = ExecutionHost::new(
            "idle-compiler",
            ResourcePolicy::from_value(policy["resourceProfiles"]["noTombstones"].clone()).unwrap(),
        )
        .unwrap();
        let all = host
            .try_reserve(ResourceUsage {
                physical_jobs: host.policy().max_physical_jobs,
                ..ResourceUsage::default()
            })
            .unwrap();
        assert!(IdleCompilation::spawn(&host, |_| panic!("no spare job")).is_none());
        drop(all);
        let (done, finished) = mpsc::channel();
        let task = IdleCompilation::spawn(&host, move |stop| {
            while !stop.is_cancelled() {
                std::thread::yield_now();
            }
            done.send(()).unwrap();
        })
        .unwrap();
        assert_eq!(host.usage().physical_jobs, 1);
        drop(task);
        finished.try_recv().unwrap();
        assert_eq!(host.usage(), ResourceUsage::default());
    }

    /// Direct trusted-native composition for Core bridge verification only.
    /// No external package or graph acquires fixed-official eligibility here.
    #[test]
    #[ignore = "requires explicit real Windows Worker/runtime/fixture"]
    fn real_core_skipped_suffix() {
        let required = |name| {
            PathBuf::from(std::env::var_os(name).expect("explicit retained Core fixture asset"))
        };
        let worker = required("DIY_RANGE_WORKER_BINARY");
        let dll = required("DIY_RANGE_RUNTIME_DLL");
        let wasm = required("DIY_RETAINED_HOST_FIXTURE_WASM");
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "retained-core-suffix-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        let mut policy = WorkerPolicy::bounded_probe();
        std::fs::create_dir(&workspace).unwrap();
        policy.termination_grace = Duration::from_millis(5);
        let module = std::fs::read(wasm).unwrap();
        let artifact =
            WasmArtifact::capture(&workspace, &worker, &dll, module.clone(), policy.clone())
                .unwrap();
        // A valid custom section gives the second stage a separate code identity.
        let mut alternate_module = module;
        alternate_module.extend_from_slice(&[0, 2, 1, b'x']);
        let alternate_artifact = artifact.with_module(alternate_module, policy).unwrap();
        let gate = ExecutionGate::default();
        let node = artifact
            .prepare(
                "fixture.wasm.chain",
                1,
                vec![json!({"mode":"noOutput"})],
                gate.clone(),
                CancellationToken::default(),
            )
            .unwrap();
        let alternate_node = artifact
            .prepare(
                "fixture.wasm.chain-alt",
                1,
                vec![json!({"mode":"preparedNoOutput"})],
                gate.clone(),
                CancellationToken::default(),
            )
            .unwrap();
        assert!(
            alternate_node
                .store_prepared_dictionary(
                    &json!({"mode":"preparedNoOutput"}),
                    super::prepared::PreparedDictionary {
                        consumer: alternate_artifact.clone(),
                        index: PreparedArtifact::retained_fixture(),
                    }
                )
                .is_ok()
        );
        let mut registry = Registry::new();
        register_system_nodes(&mut registry).unwrap();
        registry.register_deferred(node.clone()).unwrap();
        registry.register_deferred(alternate_node.clone()).unwrap();
        let ids: Vec<_> = (0..4).map(|n| format!("stage{n}")).collect();
        let nodes = [&node, &alternate_node, &node, &node];
        let configs: Vec<_> = (0..4)
            .map(|n| json!({"mode":if n==1{"preparedNoOutput"}else{"echo"}}))
            .collect();
        let mut graph_nodes = vec![json!({"id":"input","kind":"input.text","version":1})];
        graph_nodes.extend(ids.iter().zip(&configs).zip(nodes).map(
            |((id, config), node)| {
                json!({"id":id,"kind":node.definition.kind,"version":1,"config":config})
            },
        ));
        let mut edges =
            vec![json!({"from":{"node":"input","port":"out"},"to":{"node":ids[0],"port":"in"}})];
        edges.extend((0..3).map(
            |i| json!({"from":{"node":ids[i],"port":"out"},"to":{"node":ids[i+1],"port":"in"}}),
        ));
        let graph =
            Graph::from_json(&json!({"version":1,"nodes":graph_nodes,"edges":edges}).to_string())
                .unwrap();
        let resource_policy: Value = serde_json::from_str(include_str!(
            "../../../tests/contracts/execution_control.json"
        ))
        .unwrap();
        // Use the bounded fixture without host-lifetime run history so the
        // teardown can require every resource counter to return to zero.
        let host = ExecutionHost::new(
            "actual-core-skipped-suffix",
            ResourcePolicy::from_value(resource_policy["resourceProfiles"]["noTombstones"].clone())
                .unwrap(),
        )
        .unwrap();
        let service = ExecutionService::new(host.clone()).unwrap();
        let raw = service
            .open_ready(
                ExecutionPlan::compile(&graph, &registry).unwrap(),
                DecimalId::new(1).unwrap(),
            )
            .unwrap();
        let targets: Vec<_> = ids
            .iter()
            .zip(nodes)
            .map(|(id, node)| {
                node.grant_target(raw.session_epoch(), DecimalId::new(1).unwrap(), id)
            })
            .collect();
        for target in &targets {
            gate.approve(target.clone());
        }
        let controller = gate.seal(raw, targets).unwrap();
        let stages = ids
            .iter()
            .zip(&configs)
            .zip(nodes)
            .map(|((id, config), node)| (id.clone(), node.clone(), config.clone()))
            .collect();
        let owner = Owner::install(host.clone(), controller.clone(), stages)
            .unwrap()
            .unwrap();
        owner.start();
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !owner.ready() {
            assert!(
                std::time::Instant::now() < deadline,
                "remaining ownership: {:?}",
                host.usage()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        let pid = owner.process_id().unwrap();
        for revision in 1..=3 {
            if revision > 1 {
                owner.witness_terminal(&controller);
                controller
                    .invalidate_input(DecimalId::new(1).unwrap(), revision)
                    .unwrap();
            }
            let request:StartRequest=serde_json::from_value(json!({"startKey":revision.to_string(),"expectedPlanVersion":"1","targets":[{"node":ids[3],"port":"out"}],"input":{"revision":revision,"text":"sample","mode":"compose"}})).unwrap();
            let receipt = controller.start_run(request).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            let snapshot = loop {
                let snapshot = controller.get_run(&receipt.key).unwrap();
                if snapshot.state == RunPhase::Terminal
                    && snapshot.physical.running == 0
                    && snapshot.physical.cancel_requested == 0
                    && snapshot.physical.stalled == 0
                    && snapshot.physical.queued == 0
                {
                    break snapshot;
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(2));
            };
            assert_eq!(
                snapshot.result.as_ref().unwrap().delivery,
                RunDelivery::NoOutput
            );
            let result = snapshot.result.unwrap();
            for id in &ids[2..] {
                assert_eq!(
                    result.nodes.iter().find(|n| n["nodeId"] == *id).unwrap()["status"],
                    "skipped"
                );
            }
            assert_eq!(owner.process_id(), Some(pid));
            assert_eq!(
                owner.shared.replies.load(Ordering::Acquire),
                revision * 2,
                "Core Skipped suffix must not cause invented native calls"
            );
        }
        controller.close();
        drop(owner);
        drop(controller);
        drop(service);
        drop(registry);
        drop(node);
        drop(alternate_node);
        drop(artifact);
        drop(alternate_artifact);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let usage = host.usage();
            if usage == ResourceUsage::default() {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "remaining ownership after closing retained worker: {usage:?}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        // Cache::new leaves the shared staging parents in place. This test
        // owns its workspace, so remove those parents only once they are empty.
        let staging = workspace.join("target/appcontainer-probes");
        loop {
            match std::fs::remove_dir(&staging) {
                Ok(()) => break,
                Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "retained fixture staging still contains: {:?}",
                        std::fs::read_dir(&staging).map(|entries| {
                            entries
                                .map(|entry| entry.map(|entry| entry.file_name()))
                                .collect::<Vec<_>>()
                        })
                    );
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(error) => panic!("could not remove retained fixture staging: {error}"),
            }
        }
        // The shared runtime version (#237) intentionally outlives its Hosts;
        // this test owns its workspace, so it removes the store itself.
        std::fs::remove_dir_all(workspace.join("target/runtime-store")).unwrap();
        std::fs::remove_dir(workspace.join("target")).unwrap();
        std::fs::remove_dir(workspace).unwrap();
    }
}
