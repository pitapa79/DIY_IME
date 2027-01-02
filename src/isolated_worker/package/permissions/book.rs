//! Host-owned consent. Stored fingerprints never contain input/config/secret text.
use super::super::{
    catalog::{read_bounded, regular},
    format::is_hash,
};
use super::{ApprovalRequest, ApprovalSubject, PermissionPlan, shared};
use crate::{
    execution_control::{
        CancellationToken, DecimalId, ExecutionController, ExecutionService, RunKey, SessionEpoch,
    },
    isolated_worker::adapter::{ExecutionGate, GrantTarget, GuardedController},
    node::CoreError,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
fn err(code: &str, message: &str) -> CoreError {
    CoreError::new(code, message)
}
fn denied() -> CoreError {
    err(
        "permission-required",
        "current implementation/input-flow permission required",
    )
}
#[derive(Clone, Copy)]
pub enum PermissionLifetime {
    ThisSession,
    Saved,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stored {
    format_version: u32,
    saved: Vec<String>,
}
struct Binding {
    controller: GuardedController,
    cancel: CancellationToken,
    epoch: String,
    gate: ExecutionGate,
    targets: Vec<GrantTarget>,
    required: BTreeSet<ApprovalSubject>,
    live: AtomicBool,
}
impl Binding {
    fn withdraw(&self) {
        self.cancel.cancel();
        self.invalidate();
    }
    fn invalidate(&self) {
        if self.live.swap(false, Ordering::AcqRel) {
            self.controller.close();
            for target in &self.targets {
                self.gate.revoke(target);
            }
        }
    }
}
impl Drop for Binding {
    fn drop(&mut self) {
        self.invalidate();
    }
}
struct State {
    root: PathBuf,
    limit: usize,
    _lock: File,
    lease: shared::Lease,
    /// Older generations kept until the work started under them has ended.
    older: Vec<shared::Lease>,
    draining: bool,
    withdrawn: bool,
    /// The shared book cannot be read: nothing is permitted meanwhile.
    unavailable: bool,
    /// A saved withdrawal that other Hosts have not been told about yet.
    unannounced: bool,
    /// Withdrawn here, but neither the book nor a refusal could be written.
    withheld: BTreeSet<ApprovalSubject>,
    saved: BTreeSet<ApprovalSubject>,
    once: BTreeMap<String, BTreeSet<ApprovalSubject>>,
    bindings: Vec<Weak<Binding>>,
    closed: BTreeSet<String>,
    generation: Arc<()>,
    manual: bool,
    automatic: bool,
}
impl Drop for State {
    fn drop(&mut self) {
        for binding in self.bindings.iter().filter_map(Weak::upgrade) {
            binding.withdraw();
        }
    }
}
pub struct Release {
    through: Option<u64>,
    pub drain: bool,
}
/// How far a withdrawal reached beyond this Host's own authority.
pub struct Withdrawal {
    /// The book could not be rewritten. A separate record refuses the grant
    /// until the book can be updated, also after a restart (#526).
    pub deferred: bool,
    /// Other Hosts were told, so their release can be confirmed.
    pub announced: bool,
}
#[derive(Clone)]
pub struct PermissionBook(Arc<Mutex<State>>);
fn persist(root: &Path, limit: usize, saved: &BTreeSet<ApprovalSubject>) -> Result<(), CoreError> {
    let bytes = serde_json::to_vec(&Stored {
        format_version: 1,
        saved: saved.iter().map(|s| s.0.clone()).collect(),
    })
    .map_err(|_| err("permission-store", "permission encoding failed"))?;
    if bytes.len() > limit {
        return Err(err(
            "permission-limit",
            "selected permission storage limit exceeded",
        ));
    }
    shared::replace_contents(root, "permissions.json", &bytes)
}
/// Withdrawals recorded outside the book (#526).
fn refusals(root: &Path) -> Result<BTreeSet<ApprovalSubject>, CoreError> {
    Ok(shared::refused(root)?
        .into_iter()
        .filter(|id| is_hash(id))
        .map(ApprovalSubject)
        .collect())
}
/// What the saved book permits. The refusals are read first: a writer removes
/// one only after the book no longer contains its grant.
fn load(root: &Path, limit: usize) -> Result<BTreeSet<ApprovalSubject>, CoreError> {
    let refused = refusals(root)?;
    let mut saved = load_book(root, limit)?;
    saved.retain(|subject| !refused.contains(subject));
    Ok(saved)
}
/// Move recorded refusals into the book. The caller holds the write guard.
fn settle(root: &Path, limit: usize) -> Result<(), CoreError> {
    let refused = refusals(root)?;
    if refused.is_empty() {
        return Ok(());
    }
    let book = load_book(root, limit)?;
    let saved: BTreeSet<_> = book.difference(&refused).cloned().collect();
    if saved != book {
        persist(root, limit, &saved)?;
    }
    for subject in &refused {
        shared::forget_refusal(root, subject.id())?;
    }
    Ok(())
}
/// True when the book contained the grant. The caller holds the write guard.
fn remove_saved(root: &Path, limit: usize, subject: &ApprovalSubject) -> Result<bool, CoreError> {
    let mut book = load_book(root, limit)?;
    if !book.remove(subject) {
        return Ok(false);
    }
    // Announce only after the removal is saved. A Host that starts in between
    // already reads the removal; a crash is announced on open.
    shared::begin_withdrawal(root)?;
    persist(root, limit, &book)?;
    // A leftover refusal would only repeat what the book now says.
    let _ = shared::forget_refusal(root, subject.id());
    Ok(true)
}
fn load_book(root: &Path, limit: usize) -> Result<BTreeSet<ApprovalSubject>, CoreError> {
    let path = root.join("permissions.json");
    match fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(_) => return Err(err("permission-store", "stored permission unavailable")),
    }
    let stored: Stored = serde_json::from_slice(&read_bounded(&path, limit)?)
        .map_err(|_| err("permission-store", "invalid stored permission fields"))?;
    if stored.format_version != 1 {
        return Err(err("permission-store", "unsupported permission format"));
    }
    let mut saved = BTreeSet::new();
    for id in stored.saved {
        if !is_hash(&id) || !saved.insert(ApprovalSubject(id)) {
            return Err(err(
                "permission-store",
                "invalid/duplicate saved permission",
            ));
        }
    }
    Ok(saved)
}
/// The saved grants together with a lease on the generation they belong to.
fn snapshot(
    root: &Path,
    limit: usize,
) -> Result<(shared::Lease, BTreeSet<ApprovalSubject>), CoreError> {
    let mut failure = err("permission-busy", "permission book keeps changing");
    for attempt in 0..40 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        let generation = shared::generation(root)?;
        let Some(lease) = shared::lease(root, generation) else {
            continue;
        };
        let saved = load(root, limit);
        // Read again after leasing: an older generation may have been confirmed
        // as released just before this lease was taken.
        if shared::generation(root)? != generation {
            continue;
        }
        match saved {
            Ok(saved) => return Ok((lease, saved)),
            Err(error) if attempt >= 4 => return Err(error),
            Err(error) => failure = error,
        }
    }
    Err(failure)
}
fn unavailable(state: &mut State) {
    if !state.unavailable {
        state.unavailable = true;
        withdraw(state, |_| true);
    }
}
fn withdraw(state: &mut State, affected: impl Fn(&Binding) -> bool) {
    let mut any = false;
    for binding in state.bindings.iter().filter_map(Weak::upgrade) {
        if affected(&binding) {
            binding.withdraw();
            any = true;
        }
    }
    if any {
        state.generation = Arc::new(());
        state.draining = true;
        state.withdrawn = true;
    }
}
/// Adopt the current generation. The previous one stays leased until the Host
/// confirms that the work started under it has ended.
fn follow(state: &mut State) {
    let Ok(generation) = shared::generation(&state.root) else {
        return unavailable(state);
    };
    if generation == state.lease.generation && !state.unavailable {
        return;
    }
    let Ok((lease, mut saved)) = snapshot(&state.root, state.limit) else {
        return unavailable(state);
    };
    saved.retain(|subject| !state.withheld.contains(subject));
    state.unavailable = false;
    let removed: BTreeSet<_> = state.saved.difference(&saved).cloned().collect();
    state.saved = saved;
    withdraw(state, |binding| !binding.required.is_disjoint(&removed));
    if lease.generation != state.lease.generation {
        let previous = std::mem::replace(&mut state.lease, lease);
        state.older.push(previous);
    }
}
fn has(state: &State, epoch: &str, subject: &ApprovalSubject) -> bool {
    !state.unavailable
        && !state.closed.contains(epoch)
        && (state.saved.contains(subject)
            || state
                .once
                .get(epoch)
                .is_some_and(|set| set.contains(subject)))
}
impl PermissionBook {
    /// Several live Hosts share one book (#344). Each keeps a lease on the
    /// permission generation it loaded, so no Host can silently keep stale grants.
    /// Host creates/selects this directory; guests never receive access to it.
    pub fn open(root: &Path, file_limit: usize) -> Result<Self, CoreError> {
        let root = root
            .canonicalize()
            .map_err(|_| err("permission-store", "Host data root unavailable"))?;
        regular(&root, true)?;
        let lock = shared::hold_shared(&root.join("permissions.lock")).map_err(|error| {
            if shared::in_use(&error) {
                err(
                    "permission-in-use",
                    "another Host holds the permission book",
                )
            } else {
                err("permission-busy", "permission book unavailable")
            }
        })?;
        shared::recover(&root)?;
        if !refusals(&root)?.is_empty() {
            // Best effort: the refusals keep applying until this succeeds.
            let _ =
                shared::permission_write_guard(&root).and_then(|_guard| settle(&root, file_limit));
        }
        let (lease, saved) = snapshot(&root, file_limit)?;
        Ok(Self(Arc::new(Mutex::new(State {
            root,
            limit: file_limit,
            _lock: lock,
            lease,
            older: vec![],
            draining: false,
            withdrawn: false,
            unavailable: false,
            unannounced: false,
            withheld: BTreeSet::new(),
            saved,
            once: BTreeMap::new(),
            bindings: vec![],
            closed: BTreeSet::new(),
            generation: Arc::new(()),
            manual: false,
            automatic: false,
        }))))
    }
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
    /// Follow withdrawals by other Hosts. True when this Host's own work was
    /// withdrawn since the previous call.
    pub fn sync(&self) -> bool {
        let mut state = self.state();
        follow(&mut state);
        std::mem::take(&mut state.withdrawn)
    }
    pub fn root(&self) -> PathBuf {
        self.state().root.clone()
    }
    /// An older generation is still leased by this Host.
    pub fn holds_older(&self) -> bool {
        !self.state().older.is_empty()
    }
    /// What this Host must end before it may release the older generations.
    pub fn begin_release(&self) -> Release {
        let mut state = self.state();
        Release {
            through: state.older.last().map(|lease| lease.generation),
            drain: std::mem::take(&mut state.draining),
        }
    }
    /// Call only after the withdrawn physical work has really ended.
    pub fn finish_release(&self, release: Release) {
        if let Some(through) = release.through {
            self.state()
                .older
                .retain(|lease| lease.generation > through);
        }
    }
    /// Withdraw what other Hosts derived from the shared data root.
    pub fn advance(&self) -> Result<(), CoreError> {
        let mut state = self.state();
        let guard = shared::permission_write_guard(&state.root)?;
        shared::advance(&state.root)?;
        drop(guard);
        follow(&mut state);
        Ok(())
    }
    /// True only once no Host, this one included, runs under an older generation.
    pub fn confirm(&self, limit: Duration) -> bool {
        let root = self.root();
        let deadline = Instant::now() + limit;
        loop {
            if shared::older_released(&root) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    pub fn saved_ids(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .saved
            .iter()
            .map(|s| s.0.clone())
            .collect()
    }
    /// Create the exact ready Core snapshot here; never expose its raw controller.
    pub fn open_session(
        &self,
        service: &ExecutionService,
        mut plan: PermissionPlan,
        version: DecimalId,
    ) -> Result<PendingPermissionSession, CoreError> {
        let state = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if state.manual || state.automatic {
            return Err(denied());
        }
        let generation = state.generation.clone();
        drop(state);
        let controller = service.open_ready(
            plan.plan
                .take()
                .ok_or_else(|| err("permission-plan", "compiled plan already consumed"))?,
            version,
        )?;
        Ok(PendingPermissionSession {
            book: self.clone(),
            epoch: controller.session_epoch().clone(),
            controller: Some(controller),
            plan: Some(plan),
            generation,
            owns_session: true,
        })
    }
    /// Revocation removes both saved and Session-only approvals immediately.
    /// If the book cannot be rewritten, a separate refusal keeps the grant
    /// withdrawn across restarts. Only if that fails too is this an error, which
    /// must be shown: live authority stays revoked, but a restart may restore it.
    pub fn revoke_id(&self, id: &str) -> Result<Withdrawal, CoreError> {
        if !is_hash(id) {
            return Err(err("permission-id", "invalid permission ID"));
        }
        let subject = ApprovalSubject(id.into());
        let mut state = self.0.lock().unwrap_or_else(|p| p.into_inner());
        state.saved.remove(&subject);
        for set in state.once.values_mut() {
            set.remove(&subject);
        }
        state.generation = Arc::new(());
        for binding in state.bindings.iter().filter_map(Weak::upgrade) {
            if binding.required.contains(&subject) {
                binding.withdraw();
            }
        }
        state.draining = true;
        let guard = shared::permission_write_guard(&state.root);
        let removed = match &guard {
            Ok(_) => remove_saved(&state.root, state.limit, &subject).ok(),
            Err(_) => None,
        };
        let deferred = removed.is_none();
        if deferred && shared::refuse(&state.root, id).is_err() {
            state.withheld.insert(subject);
            return Err(err(
                "permission-withdrawal-unsaved",
                "the withdrawal could not be saved and may return after a restart",
            ));
        }
        state.withheld.remove(&subject);
        if deferred {
            let _ = shared::begin_withdrawal(&state.root);
        }
        if removed != Some(false) {
            state.unannounced = true;
        }
        if state.unannounced && guard.is_ok() && shared::advance(&state.root).is_ok() {
            shared::end_withdrawal(&state.root);
            state.unannounced = false;
        }
        let announced = !state.unannounced;
        drop(guard);
        follow(&mut state);
        Ok(Withdrawal {
            deferred,
            announced,
        })
    }
    pub fn set_protection(&self, manual: bool, automatic: bool) {
        let mut state = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if (state.manual, state.automatic) != (manual, automatic) {
            state.generation = Arc::new(());
            for binding in state.bindings.iter().filter_map(Weak::upgrade) {
                binding.withdraw();
                binding.gate.set_protection(manual, automatic);
            }
        }
        state.manual = manual;
        state.automatic = automatic;
    }
    fn close_session(&self, epoch: &SessionEpoch) {
        let mut state = self.0.lock().unwrap_or_else(|p| p.into_inner());
        state.once.remove(epoch.as_str());
        state.closed.insert(epoch.as_str().into());
        for binding in state.bindings.iter().filter_map(Weak::upgrade) {
            if binding.epoch == epoch.as_str() {
                binding.invalidate();
            }
        }
    }
    fn current(state: &State, epoch: &SessionEpoch, generation: &Arc<()>) -> bool {
        !state.unavailable
            && !state.manual
            && !state.automatic
            && !state.closed.contains(epoch.as_str())
            && Arc::ptr_eq(&state.generation, generation)
    }
    fn approve(
        &self,
        epoch: &SessionEpoch,
        generation: &Arc<()>,
        subjects: Vec<ApprovalSubject>,
        lifetime: PermissionLifetime,
    ) -> Result<(), CoreError> {
        let mut state = self.state();
        follow(&mut state);
        if !Self::current(&state, epoch, generation) {
            return Err(denied());
        }
        match lifetime {
            PermissionLifetime::ThisSession => {
                state
                    .once
                    .entry(epoch.as_str().into())
                    .or_default()
                    .extend(subjects);
            }
            PermissionLifetime::Saved => {
                let _guard = shared::permission_write_guard(&state.root)?;
                if shared::generation(&state.root)? != state.lease.generation {
                    return Err(denied());
                }
                // Merge with what other Hosts have saved meanwhile.
                let refused = refusals(&state.root)?;
                let stored = load_book(&state.root, state.limit)?;
                let mut saved: BTreeSet<_> = stored.difference(&refused).cloned().collect();
                saved.extend(subjects.iter().cloned());
                if saved != stored {
                    persist(&state.root, state.limit, &saved)?;
                }
                // The new consent counts only once its old refusal is gone.
                for subject in &refused {
                    let forgotten = shared::forget_refusal(&state.root, subject.id());
                    if subjects.contains(subject) {
                        forgotten?;
                    }
                }
                for subject in &subjects {
                    state.withheld.remove(subject);
                }
                saved.retain(|subject| !state.withheld.contains(subject));
                state.saved = saved;
            }
        }
        Ok(())
    }
}
pub struct PendingPermissionSession {
    book: PermissionBook,
    epoch: SessionEpoch,
    controller: Option<ExecutionController>,
    plan: Option<PermissionPlan>,
    generation: Arc<()>,
    owns_session: bool,
}
impl PendingPermissionSession {
    pub(in crate::isolated_worker) fn retained_stages(
        &self,
        proof: &super::super::StaticOfficialPipeline,
    ) -> Result<
        Vec<(
            String,
            crate::isolated_worker::adapter::WasmNode,
            serde_json::Value,
        )>,
        CoreError,
    > {
        let plan = self.plan.as_ref().expect("pending plan");
        if !proof.matches_plan(plan) {
            return Err(denied());
        }
        proof
            .stages()
            .iter()
            .map(|stage| {
                let node = plan
                    .nodes
                    .iter()
                    .find(|node| node.id == stage.id() && &node.config == stage.config())
                    .ok_or_else(denied)?;
                Ok((node.id.clone(), node.node.clone(), node.config.clone()))
            })
            .collect()
    }
    /// S1 (#109): the actual prepared Nodes and exact configurations of this
    /// pending plan, for Host qualification only. Grants nothing by itself.
    /// Only approved resource reads can qualify as an S1 capability.
    pub(in crate::isolated_worker) fn plan_nodes(
        &self,
    ) -> Vec<(
        String,
        crate::isolated_worker::adapter::WasmNode,
        serde_json::Value,
        crate::isolated_worker::adapter::S1Capability,
    )> {
        let plan = self.plan.as_ref().expect("pending plan");
        plan.nodes
            .iter()
            .map(|node| {
                use crate::isolated_worker::adapter::S1Capability;
                let capability = plan
                    .requests
                    .iter()
                    .filter(|request| request.nodes.contains(&node.id))
                    .map(|request| match request.kind {
                        super::ApprovalKind::ResourceRead => S1Capability::ResourceRead,
                        super::ApprovalKind::NetworkUse
                        | super::ApprovalKind::SecretUse
                        | super::ApprovalKind::InferenceUse => S1Capability::Unsupported,
                        _ => S1Capability::None,
                    })
                    .max()
                    .unwrap_or(S1Capability::None);
                (
                    node.id.clone(),
                    node.node.clone(),
                    node.config.clone(),
                    capability,
                )
            })
            .collect()
    }
    pub fn is_current(&self) -> bool {
        PermissionBook::current(
            &self.book.0.lock().unwrap_or_else(|p| p.into_inner()),
            &self.epoch,
            &self.generation,
        )
    }
    pub fn session_epoch(&self) -> &SessionEpoch {
        &self.epoch
    }
    pub fn requests(&self) -> &[ApprovalRequest] {
        &self.plan.as_ref().expect("pending plan").requests
    }
    pub fn missing(&self) -> Vec<ApprovalRequest> {
        let state = self.book.0.lock().unwrap_or_else(|p| p.into_inner());
        self.requests()
            .iter()
            .filter(|r| {
                !PermissionBook::current(&state, &self.epoch, &self.generation)
                    || !has(&state, self.epoch.as_str(), &r.subject)
            })
            .cloned()
            .collect()
    }
    /// Only IDs in this immutable Host-held review can be approved.
    pub fn approve(&self, ids: &[String], lifetime: PermissionLifetime) -> Result<(), CoreError> {
        let available: BTreeMap<_, _> = self
            .requests()
            .iter()
            .map(|r| (r.subject.id(), r.subject.clone()))
            .collect();
        let mut seen = BTreeSet::new();
        let mut subjects = Vec::new();
        for id in ids {
            if !seen.insert(id) {
                return Err(err("permission-id", "duplicate approval ID"));
            }
            subjects.push(
                available
                    .get(id.as_str())
                    .ok_or_else(|| err("permission-id", "ID is not in this Host-held review"))?
                    .clone(),
            );
        }
        if subjects.is_empty() {
            return Err(err("permission-id", "empty approval selection"));
        }
        self.book
            .approve(&self.epoch, &self.generation, subjects, lifetime)
    }
    pub fn activate(self) -> Result<PermissionSession, CoreError> {
        self.activate_with_cancel(CancellationToken::default())
    }
    pub fn activate_with_cancel(
        self,
        cancel: CancellationToken,
    ) -> Result<PermissionSession, CoreError> {
        self.activate_official_with_cancel(cancel, None)
    }
    pub(in crate::isolated_worker) fn activate_official_with_cancel(
        self,
        cancel: CancellationToken,
        proof: Option<&super::super::StaticOfficialPipeline>,
    ) -> Result<PermissionSession, CoreError> {
        self.activate_with_dictionary(cancel, proof, &[])
    }
    pub(in crate::isolated_worker::package) fn activate_with_dictionary(
        mut self,
        cancel: CancellationToken,
        proof: Option<&super::super::StaticOfficialPipeline>,
        s1_dictionary: &[(
            Vec<String>,
            crate::isolated_worker::adapter::DictionaryCompanions,
        )],
    ) -> Result<PermissionSession, CoreError> {
        if cancel.is_cancelled() {
            return Err(denied());
        }
        let mut state = self.book.0.lock().unwrap_or_else(|p| p.into_inner());
        let plan = self.plan.as_ref().expect("pending plan");
        if proof.is_some_and(|proof| !proof.matches_plan(plan)) {
            return Err(denied());
        }
        if !PermissionBook::current(&state, &self.epoch, &self.generation)
            || plan
                .requests
                .iter()
                .any(|r| !has(&state, self.epoch.as_str(), &r.subject))
        {
            return Err(denied());
        }
        let controller = self.controller.take().expect("pending controller");
        let version = controller.plan_version()?;
        let targets: Vec<_> = plan
            .nodes
            .iter()
            .map(|n| n.node.grant_target(&self.epoch, version, n.id.clone()))
            .collect();
        plan.gate.set_protection(false, false);
        for target in &targets {
            plan.gate.approve(target.clone());
        }
        let guarded = if plan.nodes.is_empty() {
            // PermissionPlan owns the exact canonical compiled graph; callers
            // cannot supply a Registry or substitute Native processing code.
            plan.gate.seal_system_only(controller)
        } else {
            plan.gate.seal(controller, targets.clone())
        };
        let guarded = match guarded {
            Ok(guarded) => guarded,
            Err(error) => {
                for target in &targets {
                    plan.gate.revoke(target);
                }
                return Err(error);
            }
        };
        let binding = Arc::new(Binding {
            controller: guarded.clone(),
            cancel: cancel.clone(),
            epoch: self.epoch.as_str().into(),
            gate: plan.gate.clone(),
            targets,
            required: plan.requests.iter().map(|r| r.subject.clone()).collect(),
            live: AtomicBool::new(true),
        });
        state.bindings.retain(|b| b.strong_count() > 0);
        state.bindings.push(Arc::downgrade(&binding));
        self.owns_session = false;
        let session = PermissionSession {
            book: self.book.clone(),
            epoch: self.epoch.clone(),
            controller: guarded,
            _binding: binding,
        };
        drop(state);
        let fixed = proof
            .and_then(|proof| proof.dictionary_companions())
            .map(|(id, modules)| (vec![id.to_owned()], modules));
        // The fixed pipeline has its own modules. Otherwise each kind of
        // dictionary node of the plan brings its own (#424).
        let companions: Vec<_> = match &fixed {
            Some((ids, modules)) => vec![(ids.as_slice(), *modules)],
            None => s1_dictionary
                .iter()
                .map(|(ids, modules)| (ids.as_slice(), modules))
                .collect(),
        };
        let preparation_key = if !companions.is_empty() {
            Some(RunKey {
                session_epoch: self.epoch.clone(),
                plan_version: version,
                run_id: DecimalId::new(1)?,
                input_revision: None,
                delivery_generation: session.controller.control_state()?.delivery_generation,
            })
        } else {
            None
        };
        // This sealed controller remains private until all resource snapshots
        // have passed guest preparation. Binding withdrawal cancels its Worker.
        plan.initialize_resources(
            cancel.clone(),
            &mut || {
                if cancel.is_cancelled() || !session._binding.live.load(Ordering::Acquire) {
                    return Err(denied());
                }
                session.controller.control_state().map(|_| ())
            },
            preparation_key
                .as_ref()
                .map(|key| (companions.as_slice(), key)),
        )?;
        if cancel.is_cancelled() || !session._binding.live.load(Ordering::Acquire) {
            return Err(denied());
        }
        Ok(session)
    }
}
impl Drop for PendingPermissionSession {
    fn drop(&mut self) {
        if self.owns_session {
            self.book.close_session(&self.epoch);
        }
    }
}
/// Ready immutable plan. Retained controller clones are invalidated on revocation,
/// protection or this owner's drop; no prepare/activate/raw-controller escape.
pub struct PermissionSession {
    book: PermissionBook,
    epoch: SessionEpoch,
    controller: GuardedController,
    _binding: Arc<Binding>,
}
impl PermissionSession {
    pub fn controller(&self) -> &GuardedController {
        &self.controller
    }
    pub fn session_epoch(&self) -> &SessionEpoch {
        &self.epoch
    }
}
impl Drop for PermissionSession {
    fn drop(&mut self) {
        self.book.close_session(&self.epoch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt, sync::atomic::AtomicU64};
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "diyime-consent-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
        fn book(&self, limit: usize) -> PermissionBook {
            PermissionBook::open(&self.0, limit).unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            for entry in fs::read_dir(&self.0).unwrap() {
                let entry = entry.unwrap();
                let name = entry.file_name().to_string_lossy().into_owned();
                assert!(name.starts_with("permissions") || name.starts_with(".catalog-"));
                assert!(entry.file_type().unwrap().is_file());
                fs::remove_file(entry.path()).unwrap();
            }
            fs::remove_dir(&self.0).unwrap();
        }
    }
    fn epoch(c: char) -> SessionEpoch {
        SessionEpoch::new(c.to_string().repeat(32)).unwrap()
    }
    fn subject(c: char) -> ApprovalSubject {
        ApprovalSubject(c.to_string().repeat(64))
    }
    fn generation(book: &PermissionBook) -> Arc<()> {
        book.0.lock().unwrap().generation.clone()
    }
    #[test]
    fn session_only_is_not_serialized_saved_reopens_and_an_exclusive_owner_is_refused() {
        let fixture = Fixture::new();
        let book = fixture.book(1024 * 1024);
        let a = epoch('a');
        let once = subject('0');
        let saved = subject('1');
        book.approve(
            &a,
            &generation(&book),
            vec![once.clone()],
            PermissionLifetime::ThisSession,
        )
        .unwrap();
        book.approve(
            &a,
            &generation(&book),
            vec![saved.clone()],
            PermissionLifetime::Saved,
        )
        .unwrap();
        let bytes = fs::read(fixture.0.join("permissions.json")).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            serde_json::json!({"formatVersion":1,"saved":[saved.id()]})
        );
        drop(book);
        let book = fixture.book(1024 * 1024);
        let state = book.0.lock().unwrap();
        assert!(has(&state, a.as_str(), &saved));
        assert!(!has(&state, a.as_str(), &once));
        drop(state);
        book.revoke_id(saved.id()).unwrap();
        drop(book);
        assert!(fixture.book(1024 * 1024).saved_ids().is_empty());
        // A Host from before #344 owns the lock exclusively.
        let exclusive = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(fixture.0.join("permissions.lock"))
            .unwrap();
        assert_eq!(
            PermissionBook::open(&fixture.0, 1024 * 1024)
                .err()
                .expect("an exclusive owner is refused")
                .code,
            "permission-in-use"
        );
        drop(exclusive);
        let _book = fixture.book(1024 * 1024);
        assert!(
            OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(fixture.0.join("permissions.lock"))
                .is_err()
        );
    }
    fn release(book: &PermissionBook) {
        let release = book.begin_release();
        book.finish_release(release);
    }
    #[test]
    fn a_withdrawal_is_complete_only_after_every_host_releases_the_older_generation() {
        let fixture = Fixture::new();
        let editor = fixture.book(1024 * 1024);
        let ime = fixture.book(1024 * 1024);
        let a = epoch('a');
        let (x, y) = (subject('6'), subject('7'));
        let save = |book: &PermissionBook, item: &ApprovalSubject| {
            book.approve(
                &a,
                &generation(book),
                vec![item.clone()],
                PermissionLifetime::Saved,
            )
            .unwrap()
        };
        // Grants saved by one Host never drop those of the other.
        save(&editor, &x);
        save(&ime, &y);
        assert_eq!(ime.saved_ids().len(), 2);
        // Session-only consent stays inside its own Host.
        editor
            .approve(
                &a,
                &generation(&editor),
                vec![subject('8')],
                PermissionLifetime::ThisSession,
            )
            .unwrap();
        assert!(!has(&ime.state(), a.as_str(), &subject('8')));

        editor.revoke_id(x.id()).unwrap();
        // The other Host has not noticed, so the withdrawal is not complete.
        assert!(editor.begin_release().drain);
        release(&editor);
        assert!(!editor.confirm(Duration::ZERO));
        ime.sync();
        assert!(!has(&ime.state(), a.as_str(), &x));
        assert!(has(&ime.state(), a.as_str(), &y));
        assert!(ime.holds_older());
        assert!(!editor.confirm(Duration::ZERO));
        // A release begun before another withdrawal must not cover the newer one.
        let early = ime.begin_release();
        editor.revoke_id(y.id()).unwrap();
        release(&editor);
        ime.sync();
        ime.finish_release(early);
        assert!(ime.holds_older());
        assert!(!editor.confirm(Duration::ZERO));
        release(&ime);
        assert!(editor.confirm(Duration::ZERO));
        // A Host that ended counts as released, and asking again completes it.
        let third = fixture.book(1024 * 1024);
        save(&editor, &x);
        editor.revoke_id(x.id()).unwrap();
        release(&editor);
        ime.sync();
        release(&ime);
        assert!(!editor.confirm(Duration::ZERO));
        drop(third);
        editor.revoke_id(x.id()).unwrap();
        assert!(editor.confirm(Duration::ZERO));
    }
    #[test]
    fn an_interrupted_or_unreadable_withdrawal_fails_closed() {
        let fixture = Fixture::new();
        let ime = fixture.book(1024 * 1024);
        let a = epoch('a');
        let item = subject('9');
        let save = |book: &PermissionBook| {
            book.approve(
                &a,
                &generation(book),
                vec![item.clone()],
                PermissionLifetime::Saved,
            )
        };
        save(&ime).unwrap();
        // The revoking Host ended after saving and before announcing.
        shared::begin_withdrawal(&fixture.0).unwrap();
        fs::write(
            fixture.0.join("permissions.json"),
            br#"{"formatVersion":1,"saved":[]}"#,
        )
        .unwrap();
        let next = fixture.book(1024 * 1024);
        assert!(!next.confirm(Duration::ZERO));
        ime.sync();
        assert!(!has(&ime.state(), a.as_str(), &item));
        // A generation nobody can read permits nothing until it is readable.
        let path = fixture.0.join("permissions.generation");
        let valid = fs::read(&path).unwrap();
        fs::write(&path, b"not a number").unwrap();
        next.sync();
        assert!(save(&next).is_err());
        assert!(!has(&next.state(), a.as_str(), &item));
        assert!(!next.confirm(Duration::ZERO));
        fs::write(&path, valid).unwrap();
        next.sync();
        save(&next).unwrap();
        assert!(has(&next.state(), a.as_str(), &item));
    }
    #[test]
    fn real_storage_failure_never_creates_saved_authority_and_revocation_stays_denied() {
        let fixture = Fixture::new();
        let book = fixture.book(1024 * 1024);
        let a = epoch('a');
        let item = subject('2');
        let path = fixture.0.join("permissions.json");
        fs::write(&path, br#"{"formatVersion":1,"saved":[]}"#).unwrap();
        let locked = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        assert!(
            book.approve(
                &a,
                &generation(&book),
                vec![item.clone()],
                PermissionLifetime::Saved
            )
            .is_err()
        );
        assert!(book.saved_ids().is_empty());
        drop(locked);
        book.approve(
            &a,
            &generation(&book),
            vec![item.clone()],
            PermissionLifetime::Saved,
        )
        .unwrap();
        let locked = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        assert!(book.revoke_id(item.id()).unwrap().deferred);
        assert!(!has(&book.0.lock().unwrap(), a.as_str(), &item));
        drop(locked);
    }
    fn on_disk(fixture: &Fixture) -> usize {
        serde_json::from_slice::<Stored>(&fs::read(fixture.0.join("permissions.json")).unwrap())
            .unwrap()
            .saved
            .len()
    }
    fn refusal_files(fixture: &Fixture) -> usize {
        shared::refused(&fixture.0).unwrap().len()
    }
    /// The book stays readable but cannot be replaced.
    fn lock_book(fixture: &Fixture) -> File {
        OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(fixture.0.join("permissions.json"))
            .unwrap()
    }
    #[test]
    fn a_withdrawal_the_book_cannot_store_stays_withdrawn_after_reopening() {
        let fixture = Fixture::new();
        let editor = fixture.book(1024 * 1024);
        let ime = fixture.book(1024 * 1024);
        let a = epoch('a');
        let (x, y) = (subject('6'), subject('7'));
        let save = |book: &PermissionBook, item: &ApprovalSubject| {
            book.approve(
                &a,
                &generation(book),
                vec![item.clone()],
                PermissionLifetime::Saved,
            )
        };
        save(&editor, &x).unwrap();
        save(&editor, &y).unwrap();
        // An ordinary withdrawal leaves no separate record.
        let ordinary = subject('8');
        save(&editor, &ordinary).unwrap();
        let done = editor.revoke_id(ordinary.id()).unwrap();
        assert!(!done.deferred && done.announced);
        assert_eq!(refusal_files(&fixture), 0);
        ime.sync();

        let locked = lock_book(&fixture);
        let done = editor.revoke_id(x.id()).unwrap();
        assert!(done.deferred && done.announced);
        // The book still contains both, but every reader refuses the withdrawn one.
        assert_eq!((on_disk(&fixture), refusal_files(&fixture)), (2, 1));
        assert_eq!(editor.saved_ids(), [y.id()]);
        ime.sync();
        assert_eq!(ime.saved_ids(), [y.id()]);
        drop((editor, ime));
        let reopened = fixture.book(1024 * 1024);
        assert_eq!(reopened.saved_ids(), [y.id()]);
        assert_eq!(refusal_files(&fixture), 1);
        drop((reopened, locked));

        // Once the book can be written, opening it moves the refusal there.
        let reopened = fixture.book(1024 * 1024);
        assert_eq!((on_disk(&fixture), refusal_files(&fixture)), (1, 0));
        assert_eq!(reopened.saved_ids(), [y.id()]);
        save(&reopened, &x).unwrap();
        drop(reopened);
        assert_eq!(fixture.book(1024 * 1024).saved_ids().len(), 2);
    }
    #[test]
    fn new_consent_replaces_a_recorded_refusal_only_when_it_can_be_removed() {
        let fixture = Fixture::new();
        let book = fixture.book(1024 * 1024);
        let a = epoch('a');
        let x = subject('6');
        let save = || {
            book.approve(
                &a,
                &generation(&book),
                vec![x.clone()],
                PermissionLifetime::Saved,
            )
        };
        save().unwrap();
        let locked = lock_book(&fixture);
        assert!(book.revoke_id(x.id()).unwrap().deferred);
        drop(locked);
        let held = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(fixture.0.join(format!("permissions-refused-{}", x.id())))
            .unwrap();
        assert!(save().is_err());
        assert!(!has(&book.state(), a.as_str(), &x));
        assert!(fixture.book(1024 * 1024).saved_ids().is_empty());
        drop(held);
        save().unwrap();
        assert!(has(&book.state(), a.as_str(), &x));
        assert_eq!(refusal_files(&fixture), 0);
        assert_eq!(fixture.book(1024 * 1024).saved_ids(), [x.id()]);
    }
    #[test]
    fn a_withdrawal_that_cannot_be_recorded_at_all_is_an_error_and_never_returns_here() {
        let fixture = Fixture::new();
        let book = fixture.book(1024 * 1024);
        let other = fixture.book(1024 * 1024);
        let a = epoch('a');
        let (x, y) = (subject('6'), subject('7'));
        let save = |item: &ApprovalSubject| {
            book.approve(
                &a,
                &generation(&book),
                vec![item.clone()],
                PermissionLifetime::Saved,
            )
            .unwrap()
        };
        save(&x);
        save(&y);
        // A directory of the same name makes the refusal impossible as well.
        let blocked = fixture.0.join(format!("permissions-refused-{}", x.id()));
        let locked = lock_book(&fixture);
        fs::create_dir(&blocked).unwrap();
        let failed = book.revoke_id(x.id()).err().expect("nothing was saved");
        assert_eq!(failed.code, "permission-withdrawal-unsaved");
        fs::remove_dir(&blocked).unwrap();
        drop(locked);
        // Following another Host's withdrawal rereads the book, but not this grant.
        other.revoke_id(y.id()).unwrap();
        book.sync();
        assert!(!has(&book.state(), a.as_str(), &x));
        assert_eq!(on_disk(&fixture), 1);
        // Asking again completes it.
        let done = book.revoke_id(x.id()).unwrap();
        assert!(!done.deferred && done.announced);
        assert!(fixture.book(1024 * 1024).saved_ids().is_empty());
    }
    #[test]
    fn protection_transitions_and_close_cannot_resurrect_old_session_approvals() {
        let fixture = Fixture::new();
        let book = fixture.book(1024 * 1024);
        let a = epoch('a');
        let b = epoch('b');
        let item = subject('3');
        let old = generation(&book);
        book.approve(
            &a,
            &old,
            vec![item.clone()],
            PermissionLifetime::ThisSession,
        )
        .unwrap();
        book.set_protection(true, true);
        book.set_protection(false, true);
        assert!(!PermissionBook::current(&book.0.lock().unwrap(), &a, &old));
        book.set_protection(false, false);
        assert!(
            book.approve(&a, &old, vec![item.clone()], PermissionLifetime::Saved)
                .is_err()
        );
        book.close_session(&a);
        let state = book.0.lock().unwrap();
        assert!(!has(&state, a.as_str(), &item));
        assert!(!has(&state, b.as_str(), &item));
    }
    #[test]
    fn malformed_unknown_duplicate_and_oversized_permission_files_fail_closed() {
        let fixture = Fixture::new();
        let hash = subject('4').0;
        for value in [
            serde_json::json!({"formatVersion":2,"saved":[]}),
            serde_json::json!({"formatVersion":1,"saved":[],"trusted":true}),
            serde_json::json!({"formatVersion":1,"saved":[hash,hash]}),
            serde_json::json!({"formatVersion":1,"saved":["../outside"]}),
        ] {
            fs::write(
                fixture.0.join("permissions.json"),
                serde_json::to_vec(&value).unwrap(),
            )
            .unwrap();
            assert!(PermissionBook::open(&fixture.0, 1024 * 1024).is_err());
        }
        fs::write(
            fixture.0.join("permissions.json"),
            br#"{"formatVersion":1,"saved":[]}"#,
        )
        .unwrap();
        assert!(PermissionBook::open(&fixture.0, 1).is_err());
        fs::remove_file(fixture.0.join("permissions.json")).unwrap();
        let book = fixture.book(1);
        let a = epoch('a');
        assert!(
            book.approve(
                &a,
                &generation(&book),
                vec![subject('5')],
                PermissionLifetime::Saved
            )
            .is_err()
        );
        assert!(!fixture.0.join("permissions.json").exists());
    }
    #[test]
    fn canonical_system_only_plans_need_no_external_grants_but_retain_protection_and_owner_fences()
    {
        use crate::execution_control::{ExecutionHost, ExecutionService, ResourcePolicy};
        use std::time::{Duration, Instant};
        let fixture = Fixture::new();
        let book = fixture.book(1024 * 1024);
        let policy = ResourcePolicy::from_value(
            serde_json::from_str::<serde_json::Value>(include_str!(
                "../../../../tests/contracts/execution_control.json"
            ))
            .unwrap()["resourceProfiles"]["bounded"]
                .clone(),
        )
        .unwrap();
        let service =
            ExecutionService::new(ExecutionHost::new("canonical-system-only", policy).unwrap())
                .unwrap();
        let graph = crate::graph::Graph::from_json(
            r#"{"version":1,"nodes":[{"id":"source","kind":"input.text","version":1}],"edges":[]}"#,
        )
        .unwrap();
        let unknown = crate::graph::Graph::from_json(r#"{"version":1,"nodes":[{"id":"processing","kind":"text.romaji-to-hiragana","version":1}],"edges":[]}"#).unwrap();
        assert!(PermissionPlan::capture(&unknown, &BTreeMap::new()).is_err());
        let capture = || PermissionPlan::capture(&graph, &BTreeMap::new()).unwrap();
        // The public arbitrary-controller entry still rejects an empty grant set.
        let mut raw = capture();
        let controller = service
            .open_ready(raw.plan.take().unwrap(), DecimalId::new(1).unwrap())
            .unwrap();
        assert!(raw.gate.seal(controller, vec![]).is_err());
        let pending = book
            .open_session(&service, capture(), DecimalId::new(1).unwrap())
            .unwrap();
        assert!(pending.requests().is_empty());
        assert!(pending.missing().is_empty());
        let session = pending.activate().unwrap();
        let retained = session.controller().clone();
        let receipt = retained.start_run(serde_json::from_value(serde_json::json!({
            "startKey":"1","expectedPlanVersion":"1","targets":[{"node":"source","port":"out"}],
            "input":{"revision":1,"text":"system-only-input","mode":"compose"}
        })).unwrap()).unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let snapshot = retained.get_run(&receipt.key).unwrap();
            if let Some(result) = snapshot.result {
                assert_eq!(
                    result.ports[0].value["packet"]["root"]["text"],
                    "system-only-input"
                );
                break;
            }
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(1));
        }
        book.set_protection(true, false);
        assert!(retained.get_run(&receipt.key).is_err());
        book.set_protection(false, false);
        assert!(retained.control_state().is_err());
        drop(session);
        let replacement = book
            .open_session(&service, capture(), DecimalId::new(1).unwrap())
            .unwrap()
            .activate()
            .unwrap();
        let closed = replacement.controller().clone();
        drop(replacement);
        assert!(closed.control_state().is_err());
        assert!(book.saved_ids().is_empty());
    }
}
