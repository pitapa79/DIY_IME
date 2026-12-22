use std::{
    cell::RefCell,
    collections::BTreeMap,
    os::windows::ffi::OsStringExt,
    path::PathBuf,
    rc::{Rc, Weak},
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use diy_ime2_ime_host::{
    Conversion, Delivery, DocumentStamp, InputScope, InputState, Invalidation, RequestId,
    RouteTable,
    external::{
        Background, Configuration, Event, GraphSelection, HostStartup, Observation, Stopped,
    },
    learning::{CandidateOffer, CommitEvent},
    register::{Outcome, Registration},
    ui::Segment,
};
use diy_ime2_runtime::graph::ImeOutputUi;
use windows::Win32::{
    Foundation::{HMODULE, HWND, LPARAM, LRESULT, WPARAM},
    System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    },
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, HWND_MESSAGE, KillTimer, PostMessageW, SetTimer,
            WINDOW_EX_STYLE, WM_APP, WM_TIMER, WS_CHILD,
        },
    },
};
use windows_core::PCWSTR;

use crate::{
    ModuleRef,
    keymap::Keymap,
    profile::{self, SavedProfile},
    service::Activation,
};

pub(crate) struct Profile {
    pub(crate) keymap: Keymap,
    pub(crate) host: Option<HostConfiguration>,
    pub(crate) load_saved: bool,
}

pub(crate) struct HostConfiguration {
    config: Configuration,
    observation: Observation,
}

impl HostConfiguration {
    pub(crate) fn observation(&self) -> Observation {
        self.observation.clone()
    }
}

pub(crate) struct PendingProfile {
    host: HostConfiguration,
    reply: Receiver<std::io::Result<(PathBuf, Option<SavedProfile>)>>,
}

impl PendingProfile {
    pub(crate) fn start(host: HostConfiguration) -> std::io::Result<Self> {
        let (sender, reply) = mpsc::sync_channel(1);
        let lifetime = ModuleRef::new();
        let observation = host.observation();
        let fixture = match &host.config.startup {
            HostStartup::InstalledIme(root) => Some(root.clone()),
            HostStartup::FixedFile(_) => None,
        };
        thread::Builder::new()
            .name("DIY IME profile".into())
            .spawn(move || {
                let _lifetime = lifetime;
                let result = match fixture {
                    Some(root) => profile::load_from(root),
                    None => profile::load(),
                };
                if sender.send(result).is_ok() {
                    observation.wake();
                }
            })?;
        Ok(Self { host, reply })
    }

    pub(crate) fn poll(&self) -> Option<std::io::Result<(PathBuf, Option<SavedProfile>)>> {
        match self.reply.try_recv() {
            Ok(reply) => Some(reply),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err(std::io::Error::other("profile reader ended")))
            }
        }
    }

    pub(crate) fn finish(
        mut self,
        root: PathBuf,
        saved: Option<SavedProfile>,
    ) -> (Keymap, HostConfiguration) {
        self.host.config.startup = HostStartup::InstalledIme(root);
        let keymap = match saved {
            Some(saved) => {
                self.host.config.graph = Some(Arc::new(saved.selection));
                saved.keymap
            }
            None => Keymap::STAGE_B,
        };
        (keymap, self.host)
    }
}

thread_local! {
    static TEST_PROFILE: RefCell<Option<Profile>> = const { RefCell::new(None) };
    static TIMERS: RefCell<BTreeMap<usize, Weak<Activation>>> = const { RefCell::new(BTreeMap::new()) };
}

/// Rust test harness entry. COM exposes no configuration or permission grant.
pub fn set_test_host_configuration(executable: PathBuf, file: PathBuf) -> Observation {
    set_test_profile(
        Configuration {
            executable,
            startup: HostStartup::FixedFile(file),
            graph: None,
        },
        Keymap::STAGE_B,
        false,
    )
}

/// Selects a graph for the process-local Rust test harness.
pub fn set_test_host_graph(
    executable: PathBuf,
    file: PathBuf,
    graph: GraphSelection,
) -> Observation {
    set_test_ime_profile(executable, file, graph, Keymap::STAGE_B)
}

/// Selects a graph and keys together for the next process-local TSF activation.
pub fn set_test_ime_profile(
    executable: PathBuf,
    file: PathBuf,
    graph: GraphSelection,
    keymap: Keymap,
) -> Observation {
    set_test_profile(
        Configuration {
            executable,
            startup: HostStartup::FixedFile(file),
            graph: Some(Arc::new(graph)),
        },
        keymap,
        false,
    )
}

/// Uses a synthetic data directory in the process-local Rust test harness.
pub fn set_test_saved_ime_profile(executable: PathBuf, data_root: PathBuf) -> Observation {
    set_test_profile(
        Configuration {
            executable,
            startup: HostStartup::InstalledIme(data_root),
            graph: None,
        },
        Keymap::STAGE_B,
        true,
    )
}

fn set_test_profile(config: Configuration, keymap: Keymap, load_saved: bool) -> Observation {
    let observation = Observation::default();
    TEST_PROFILE.with(|setting| {
        setting.replace(Some(Profile {
            keymap,
            host: Some(HostConfiguration {
                config,
                observation: observation.clone(),
            }),
            load_saved,
        }));
    });
    observation
}

pub(crate) fn take_profile() -> Profile {
    TEST_PROFILE
        .with(|setting| setting.take())
        .unwrap_or_else(|| {
            let installed = installed_configuration();
            let load_saved = installed.as_ref().is_some_and(|(_, stage_c)| *stage_c);
            let host = installed.map(|(config, _)| HostConfiguration {
                config,
                observation: Observation::default(),
            });
            Profile {
                keymap: Keymap::STAGE_B,
                host,
                load_saved,
            }
        })
}

fn installed_configuration() -> Option<(Configuration, bool)> {
    let mut module = HMODULE::default();
    let mut path = [0; 1024];
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(installed_configuration as *const () as *const u16),
            &mut module,
        )
    }
    .inspect_err(|_| {
        crate::diagnostics::trace!("DIY IME Stage B: Host module lookup failed");
    })
    .ok()?;
    let count = unsafe { GetModuleFileNameW(module, &mut path) as usize };
    if count == 0 || count >= path.len() {
        return None;
    }
    let path = PathBuf::from(std::ffi::OsString::from_wide(&path[..count]));
    let name = path.file_name()?.to_str()?;
    #[cfg(feature = "developer-installer")]
    let (supported, load_saved) = (
        name.eq_ignore_ascii_case("diy_ime2_tsf_developer.dll"),
        true,
    );
    #[cfg(not(feature = "developer-installer"))]
    let (supported, load_saved) = {
        let stage_c = name.eq_ignore_ascii_case("diy_ime2_tsf_stage_c.dll");
        (
            stage_c || name.eq_ignore_ascii_case("diy_ime2_tsf.dll"),
            stage_c,
        )
    };
    if !supported {
        return None;
    }
    let directory = path.parent()?;
    Some((
        Configuration {
            executable: directory.join("diy-ime2-external-host.exe"),
            startup: HostStartup::FixedFile(directory.join("ime-execution.json")),
            graph: None,
        },
        load_saved,
    ))
}

/// Posted by the Host background owner when it queues an event, so the TSF
/// thread polls at once instead of on the next timer tick. A private message
/// number: a reused window handle never sees a spurious `WM_TIMER`.
const HOST_EVENT_MESSAGE: u32 = WM_APP + 0x1D1;

pub(crate) struct Timer(HWND, Observation);

impl Timer {
    pub(crate) fn open(owner: &Rc<Activation>, observation: Observation) -> Option<Self> {
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                windows_core::w!("STATIC"),
                PCWSTR::null(),
                WS_CHILD,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                None,
                None,
                None,
            )
        }
        .inspect_err(|_| {
            crate::diagnostics::trace!("DIY IME Stage B: Host timer window creation failed");
        })
        .ok()?;
        let timer = Self(window, observation);
        if !unsafe { SetWindowSubclass(window, Some(tick), 1, 0).as_bool() } {
            crate::diagnostics::trace!("DIY IME Stage B: Host timer subclass installation failed");
            return None;
        }
        if unsafe { SetTimer(window, 1, 20, None) } == 0 {
            crate::diagnostics::trace!("DIY IME Stage B: Host timer scheduling failed");
            return None;
        }
        TIMERS.with(|timers| {
            timers
                .borrow_mut()
                .insert(window.0 as usize, Rc::downgrade(owner))
        });
        // The polling timer stays as the fallback; a wake only polls earlier.
        let target = window.0 as usize;
        timer.1.set_waker(Some(Arc::new(move || unsafe {
            let _ = PostMessageW(
                HWND(target as *mut _),
                HOST_EVENT_MESSAGE,
                WPARAM(0),
                LPARAM(0),
            );
        })));
        Some(timer)
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        // Remove the wake before the window can be destroyed or reused.
        self.1.set_waker(None);
        TIMERS.with(|timers| timers.borrow_mut().remove(&(self.0.0 as usize)));
        unsafe {
            let _ = KillTimer(self.0, 1);
            let _ = RemoveWindowSubclass(self.0, Some(tick), 1);
            let _ = DestroyWindow(self.0);
        }
    }
}

unsafe extern "system" fn tick(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    if (message == WM_TIMER && wparam.0 == 1) || message == HOST_EVENT_MESSAGE {
        let owner = TIMERS.with(|timers| {
            timers
                .try_borrow()
                .ok()?
                .get(&(window.0 as usize))
                .and_then(Weak::upgrade)
        });
        if let Some(owner) = owner {
            owner.poll_host();
        }
        return LRESULT(0);
    }
    unsafe { DefSubclassProc(window, message, wparam, lparam) }
}

pub(crate) struct Bridge {
    config: Configuration,
    observer: Observation,
    worker: Option<Background>,
    stopping: Option<Stopped>,
    protected: bool,
    input: Option<InputState>,
    invalidation: Option<Invalidation>,
    queued: Option<PendingInput>,
    /// 最後に届いた変換の読み（#420）。候補がない変換でも控え、単語登録に使う。
    converted_reading: Option<(DocumentStamp, String)>,
    submitted: Option<Submission>,
    disconnected: bool,
    waiting_for_request: bool,
    permission_retries: u8,
    retry_after: Option<Instant>,
    last_host_activity: Instant,
    /// 入力先アプリで選んだ枝の表（#412、#471）。TSF の組成が始まったときに決め、その組成の要求に付ける。
    routes: Option<RouteTable>,
}

const MAX_PERMISSION_RETRIES: u8 = 4;
// Rate limit only. The Host decides whether a retained Worker was retired
// and can be prestarted on an input invalidation.
const IDLE_PRESTART_AFTER: Duration = Duration::from_secs(60);

struct PendingInput {
    stamp: DocumentStamp,
    text: String,
    purpose: Purpose,
    routes: Option<RouteTable>,
}

struct Submission {
    stamp: DocumentStamp,
    request: RequestId,
    purpose: Purpose,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
    Preedit,
    Convert,
    Finalize,
}

pub(crate) struct Preview {
    pub(crate) purpose: Purpose,
    pub(crate) stamp: DocumentStamp,
    pub(crate) text: String,
    pub(crate) candidates: Vec<String>,
    /// 候補の見せ方を決めるIME出力ノード（UIノード）の種類。
    pub(crate) ui: ImeOutputUi,
    /// 文節ツリー表示用の文節候補（入力中の表示と同じ実行の結果）。
    pub(crate) segments: Option<Vec<Segment>>,
    /// 候補一覧を学習に使うための情報（#414）。読みがつながっていない構成では None。
    pub(crate) offer: Option<CandidateOffer>,
    /// 変換の読み（#420 の単語登録で使う）。候補がない変換でも持つ。読みがつながっていない構成では None。
    pub(crate) reading: Option<String>,
}

impl Bridge {
    pub(crate) fn new(host: HostConfiguration, protected: bool) -> Self {
        Self {
            config: host.config,
            observer: host.observation,
            worker: None,
            stopping: None,
            protected,
            input: None,
            invalidation: None,
            queued: None,
            converted_reading: None,
            submitted: None,
            disconnected: false,
            waiting_for_request: false,
            permission_retries: 0,
            retry_after: None,
            last_host_activity: Instant::now(),
            routes: None,
        }
    }

    /// 次に送る要求の枝を選ぶ（#412）。`None` は既定の枝。
    pub(crate) fn select_routes(&mut self, routes: Option<RouteTable>) {
        self.routes = routes;
    }

    #[cfg(test)]
    fn open(protected: bool) -> Option<Self> {
        take_profile().host.map(|host| Self::new(host, protected))
    }

    pub(crate) fn ui(&self) -> ImeOutputUi {
        self.config
            .graph
            .as_ref()
            .map_or(ImeOutputUi::VerticalList, |graph| graph.ui)
    }

    pub(crate) fn accepts_request(&self) -> bool {
        !self.protected
            && !self.disconnected
            && (self.config.graph.is_none() || self.input.is_some())
    }

    pub(crate) fn has_work(&self) -> bool {
        self.queued.is_some() || self.submitted.is_some()
    }

    // Only post a poll. Focus, protection, retry and shutdown checks still
    // run on the TSF thread when it receives the message.
    pub(crate) fn wake_for_prewarm(&self) {
        if self.worker.is_none()
            && !self.protected
            && !self.disconnected
            && !self.waiting_for_request
        {
            self.observer.wake();
        }
    }

    pub(crate) fn set_protection(&mut self, enabled: bool) {
        if self.protected == enabled {
            return;
        }
        self.protected = enabled;
        if enabled {
            self.suspend();
        } else {
            self.wake_for_prewarm();
        }
    }

    pub(crate) fn suspend(&mut self) {
        #[cfg(feature = "stage-b-diagnostics")]
        if self.has_work() {
            crate::diagnostics::trace!(
                "DIY IME Stage B: pending conversion discarded on Host stop"
            );
        }
        if let Some(worker) = self.worker.take() {
            crate::diagnostics::trace!("DIY IME Stage B: Host shutdown requested");
            self.stopping = Some(worker.request_stop());
        }
        self.queued = None;
        self.submitted = None;
        self.input = None;
        self.invalidation = None;
        self.permission_retries = 0;
        self.retry_after = None;
        if self.config.graph.is_some() {
            self.waiting_for_request = false;
        }
    }

    pub(crate) fn cancel(&mut self) {
        #[cfg(feature = "stage-b-diagnostics")]
        if self.has_work() {
            crate::diagnostics::trace!(
                "DIY IME Stage B: pending conversion discarded on input change"
            );
        }
        self.queued = None;
        self.submitted = None;
        if let Some(input) = self.input.as_mut()
            && let Some(invalidation) = input.observe_document(None, InputScope::Unknown)
        {
            self.invalidate(invalidation);
        }
    }

    pub(crate) fn convert(&mut self, stamp: DocumentStamp, text: String, finalize: bool) {
        if self
            .submitted
            .as_ref()
            .is_some_and(|request| request.purpose == Purpose::Preedit)
        {
            self.cancel();
        }
        let purpose = if finalize {
            Purpose::Finalize
        } else {
            Purpose::Convert
        };
        self.queue(stamp, text, purpose);
    }

    /// 候補一覧から確定した1件を Host へ渡す（#414）。保護中・切断中は捨てる。
    pub(crate) fn record_commit(&mut self, event: CommitEvent) {
        if self.protected || self.disconnected {
            return;
        }
        if let Some(worker) = self.worker.as_ref()
            && worker.submit_commit(event)
        {
            crate::diagnostics::trace!("DIY IME Stage B: commit event sent to Host bridge");
        }
    }

    /// 次の見回りを早める（#420 の登録窓の操作のあと）。
    pub(crate) fn wake(&self) {
        self.observer.wake();
    }

    /// 別のスレッドから TSF のスレッドを起こすための取っ手（#420 の単語登録の窓）。
    pub(crate) fn observation(&self) -> Observation {
        self.observer.clone()
    }

    /// 最後に届いた変換の読み（#420）。候補がない変換でも入る。取り出すと空になる。
    pub(crate) fn take_converted_reading(&mut self) -> Option<(DocumentStamp, String)> {
        self.converted_reading.take()
    }

    /// IME の構成でつながっている個人辞書の名前（#420）。
    pub(crate) fn personal_dictionary(&self) -> Option<String> {
        self.config
            .graph
            .as_deref()
            .and_then(GraphSelection::personal_dictionary)
    }

    /// 変換中の単語登録を Host へ渡す（#420）。保護中・切断中・Host が動いていないときは送らない。
    pub(crate) fn submit_registration(&mut self, registration: Registration) -> bool {
        !self.protected
            && !self.disconnected
            && self
                .worker
                .as_ref()
                .is_some_and(|worker| worker.submit_registration(registration))
    }

    /// 届いた登録の結果。
    pub(crate) fn registration_result(&self) -> Option<(u64, Outcome)> {
        self.worker.as_ref()?.registration_result()
    }

    /// Lets an explicit conversion key restart a failed or exhausted Host startup.
    /// Nothing is queued, so no input is delivered before a plan is ready.
    pub(crate) fn retry_startup(&mut self) {
        if self.protected || self.disconnected || self.input.is_some() {
            return;
        }
        self.waiting_for_request = false;
        if self.permission_retries > MAX_PERMISSION_RETRIES {
            self.permission_retries = 0;
        }
        self.observer.wake();
    }

    /// 保存したグラフの Host を準備している間に押された変換キー（#479）。
    /// 準備ができるまで頼みを1件だけ預かり、出力の照合が済んだ計画にだけ渡す。
    /// 入力の変更・保護・フォーカス喪失では、ほかの頼みと同じく捨てる。
    /// 準備中でなければ、従来どおり起動のやり直しだけを頼む。
    pub(crate) fn hold_conversion(&mut self, stamp: DocumentStamp, text: String) {
        if self.config.graph.is_none()
            || self.input.is_some()
            || self.protected
            || self.disconnected
            || text.is_empty()
        {
            self.retry_startup();
            return;
        }
        self.queue_unchecked(stamp, text, Purpose::Convert);
    }

    pub(crate) fn refresh_preedit(&mut self, stamp: DocumentStamp, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(graph) = &self.config.graph {
            if graph.preedit.is_some() {
                self.queue(stamp, text.to_owned(), Purpose::Preedit);
            }
            return;
        }
        // Standard preedit stays local. Overlap an idle restart with typing
        // using only a revision, never the preedit or a conversion request.
        if !self.protected
            && !self.disconnected
            && !self.waiting_for_request
            && !self.has_work()
            && self.invalidation.is_none()
            && self.last_host_activity.elapsed() >= IDLE_PRESTART_AFTER
            && let Some(hint) = self.input.as_mut().and_then(InputState::invalidate_idle)
        {
            self.invalidate(hint);
        }
    }

    fn queue(&mut self, stamp: DocumentStamp, text: String, purpose: Purpose) {
        // Retain the first live input while its plan is warming up. A failed
        // startup waits for an explicit request before trying again.
        let accepts = if purpose == Purpose::Preedit {
            !self.protected && !self.disconnected && !self.waiting_for_request
        } else {
            self.accepts_request()
        };
        if !accepts {
            return;
        }
        self.queue_unchecked(stamp, text, purpose);
    }

    fn queue_unchecked(&mut self, stamp: DocumentStamp, text: String, purpose: Purpose) {
        self.waiting_for_request = false;
        if self.permission_retries > MAX_PERMISSION_RETRIES {
            self.permission_retries = 0;
        }
        if let Some(input) = self.input.as_mut()
            && let Some(invalidation) = input.observe_document(Some(stamp), InputScope::Editable)
        {
            self.invalidate(invalidation);
        }
        self.queued = Some(PendingInput {
            stamp,
            text,
            purpose,
            routes: self.routes.clone(),
        });
        // Submit on the next message instead of the next 20 ms timer tick
        // (about 16 to 31 ms on Windows). The wake only posts a message; the
        // poll still runs on this thread with all its checks.
        self.observer.wake();
    }

    fn invalidate(&mut self, invalidation: Invalidation) {
        self.last_host_activity = Instant::now();
        if let Some(revision) = invalidation.revision
            && let Some(worker) = self.worker.as_ref()
        {
            worker.invalidate(revision);
        }
        self.invalidation = Some(invalidation);
    }

    // TSF can activate several processes on a session-wide profile change.
    // Defer only speculative starts. The timer retries after a foreground
    // change, and neither queued work nor a live connection waits for it.
    pub(crate) fn poll_for_window(&mut self, prewarm: impl FnOnce() -> bool) -> Option<Preview> {
        if self.worker.is_none() && !self.has_work() && !prewarm() {
            return None;
        }
        self.poll()
    }

    fn poll(&mut self) -> Option<Preview> {
        if self.disconnected || self.protected || self.waiting_for_request {
            return None;
        }
        if self.worker.is_none() {
            if self.permission_retries > MAX_PERMISSION_RETRIES
                || self
                    .retry_after
                    .is_some_and(|deadline| Instant::now() < deadline)
            {
                return None;
            }
            if self
                .stopping
                .as_ref()
                .is_some_and(|stopping| !stopping.confirmed())
            {
                return None;
            }
            self.stopping = None;
            self.retry_after = None;
            self.worker = Background::spawn_observed(
                self.config.clone(),
                self.observer.clone(),
                ModuleRef::new(),
            )
            .ok();
            if self.worker.is_none() {
                crate::diagnostics::trace!("DIY IME Stage B: Host background creation failed");
                self.disconnected = true;
            }
        }
        let worker = self.worker.as_ref()?;
        let acknowledged = worker.acknowledged();
        match worker.poll() {
            Ok(Some(Event::Unavailable)) | Err(_) if worker.permission_book_busy() => {
                crate::diagnostics::trace!("DIY IME Stage B: Host permission book busy");
                self.worker.take();
                self.permission_retries += 1;
                if self.permission_retries > MAX_PERMISSION_RETRIES {
                    self.cancel();
                } else {
                    self.retry_after = Some(Instant::now() + Duration::from_millis(350));
                }
                return None;
            }
            Ok(Some(Event::Unavailable)) | Err(_) => {
                let stopped = worker.request_stop().confirmed();
                self.suspend();
                if stopped {
                    crate::diagnostics::trace!(
                        "DIY IME Stage B: Host closed; waiting for a new request"
                    );
                    self.waiting_for_request = true;
                } else {
                    crate::diagnostics::trace!("DIY IME Stage B: Host bridge disconnected");
                    self.disconnected = true;
                }
                return None;
            }
            Ok(Some(event)) => {
                if let Some(preview) = self.receive_event(event) {
                    return Some(preview);
                }
            }
            Ok(None) => {}
        }
        let worker = self.worker.as_ref()?;
        let input = self.input.as_mut()?;
        if let Some(invalidation) = self.invalidation.as_ref()
            && invalidation
                .revision
                .is_some_and(|revision| acknowledged >= revision)
        {
            input.acknowledge_invalidation(invalidation);
            self.invalidation = None;
        }
        if input.accepts_input()
            && let Some(pending) = self.queued.take()
        {
            let request = input
                .select_routes(pending.routes.clone())
                .and_then(|()| match pending.purpose {
                    Purpose::Preedit => input.replace_input(pending.text.clone()),
                    purpose => {
                        input.convert_reading(pending.text.clone(), purpose == Purpose::Finalize)
                    }
                });
            if let Ok(request) = request {
                match input.dispatch(&request, |_, input| {
                    if pending.purpose == Purpose::Preedit {
                        worker.submit_preedit(input.clone())
                    } else {
                        worker.submit(input.clone())
                    }
                }) {
                    Ok(true) => {
                        self.submitted = Some(Submission {
                            stamp: pending.stamp,
                            request,
                            purpose: pending.purpose,
                        });
                    }
                    Ok(false) => self.queued = Some(pending),
                    Err(_) => {}
                }
            }
        }
        None
    }

    fn receive_event(&mut self, event: Event) -> Option<Preview> {
        match event {
            Event::Ready(plan) => {
                self.last_host_activity = Instant::now();
                crate::diagnostics::trace!("DIY IME Stage B: Host bridge received ready event");
                self.permission_retries = 0;
                let pending = self.queued.take();
                self.input = Some(InputState::new(plan));
                if let Some(pending) = pending {
                    self.queue(pending.stamp, pending.text, pending.purpose);
                }
            }
            Event::Started(key) => {
                if let Some(input) = self.input.as_mut()
                    && let Some(submission) = self.submitted.as_ref()
                {
                    let _ = input.accept_run(&submission.request, key);
                }
            }
            Event::Converted(key, result) => {
                let ui = self.ui();
                if let Some(input) = self.input.as_mut()
                    && let Some(submission) = self.submitted.as_ref()
                {
                    let text = match &result.conversion {
                        Conversion::Text(text) => Some(text.clone()),
                        _ => None,
                    };
                    let stamp = submission.stamp;
                    let purpose = submission.purpose;
                    let plan = input.plan().clone();
                    // この変換を実行した枝。確定のときに学習先を選ぶのに使う（#473）。
                    let routes = input.routes().cloned();
                    let delivery = input.receive(&submission.request, &key, result.conversion);
                    if delivery.is_ok() {
                        self.last_host_activity = Instant::now();
                        self.submitted = None;
                    }
                    // 候補がない変換（NoOutput）でも読みは控える。単語登録はその読みで始める（#420）。
                    if matches!(delivery, Ok(Delivery::Ready | Delivery::NoOutput))
                        && purpose == Purpose::Convert
                        && let Some(reading) = result.reading.clone()
                    {
                        self.converted_reading = Some((stamp, reading));
                    }
                    if delivery == Ok(Delivery::Ready) {
                        let reading = (purpose == Purpose::Convert)
                            .then(|| result.reading.clone())
                            .flatten();
                        return text.map(|text| {
                            // 候補一覧を出す変換だけが学習の対象（#414）。
                            let offer = (purpose == Purpose::Convert)
                                .then_some(())
                                .and(result.reading)
                                .and_then(|reading| {
                                    let initial = result
                                        .candidates
                                        .iter()
                                        .position(|candidate| candidate == &text)?;
                                    CandidateOffer::new(
                                        plan,
                                        reading,
                                        result.candidates.clone(),
                                        initial,
                                        routes,
                                    )
                                });
                            Preview {
                                stamp,
                                purpose,
                                text,
                                candidates: result.candidates,
                                ui,
                                segments: result.segments,
                                offer,
                                reading,
                            }
                        });
                    }
                }
            }
            Event::Unavailable => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_profile_read_wakes_after_queuing_its_result() {
        let root =
            std::env::temp_dir().join(format!("diy-ime-profile-wake-{}", std::process::id()));
        let observation = set_test_saved_ime_profile(root.join("host.exe"), root.clone());
        let (wake, notified) = mpsc::sync_channel(1);
        observation.set_waker(Some(Arc::new(move || {
            let _ = wake.try_send(());
        })));
        let profile = take_profile();
        let pending = PendingProfile::start(profile.host.unwrap()).unwrap();

        notified.recv_timeout(Duration::from_secs(5)).unwrap();
        let (loaded_root, saved) = pending.poll().expect("result queued before wake").unwrap();
        assert_eq!(loaded_root, root);
        assert!(saved.is_none());
    }

    #[test]
    fn test_profile_is_consumed_as_one_configuration() {
        use crate::keymap::{Command, Key};
        use diy_ime2_runtime::graph::{Endpoint, Graph};

        let path = std::env::temp_dir().join("diy-ime-profile-test");
        set_test_ime_profile(
            path.join("host.exe"),
            path.join("host.json"),
            GraphSelection {
                original: None,
                ui: Default::default(),
                segments: None,
                reading: None,
                learns: false,
                graph: Graph {
                    version: 1,
                    nodes: vec![],
                    edges: vec![],
                },
                text: Endpoint::new("custom", "out"),
                candidates: None,
                preedit: None,
            },
            Keymap::new(vec![(Key::Up, Command::Convert)], vec![]).unwrap(),
        );
        let profile = take_profile();
        assert_eq!(
            profile.keymap.command(Key::Up, false),
            Some(Command::Convert)
        );
        let graph = profile.host.unwrap().config.graph.unwrap();
        assert_eq!(graph.text.node, "custom");

        let fallback = take_profile();
        assert_eq!(fallback.keymap.command(Key::Up, false), None);
        assert_eq!(
            fallback.keymap.command(Key::Space, false),
            Some(Command::Convert)
        );
        assert!(fallback.host.is_none_or(|host| host.config.graph.is_none()));
    }

    fn starting_bridge() -> Bridge {
        set_test_host_configuration(
            PathBuf::from("synthetic-host.exe"),
            PathBuf::from("synthetic-config.json"),
        );
        Bridge::open(false).expect("synthetic test configuration")
    }

    fn stamp() -> DocumentStamp {
        DocumentStamp {
            focus: 1,
            context: 1,
            revision: 1,
            selection: 1,
        }
    }

    #[test]
    fn idle_preedit_hints_once_without_authorizing_input() {
        use diy_ime2_ime_host::Plan;
        use diy_ime2_runtime::execution_control::{DecimalId, SessionEpoch};

        let mut bridge = starting_bridge();
        bridge.receive_event(Event::Ready(Plan {
            session: SessionEpoch::new("0123456789abcdef0123456789abcdef").unwrap(),
            version: DecimalId::new(1).unwrap(),
        }));
        bridge.refresh_preedit(stamp(), "k");
        assert!(bridge.invalidation.is_none());
        bridge.last_host_activity -= IDLE_PRESTART_AFTER;
        bridge.refresh_preedit(stamp(), "");
        bridge.protected = true;
        bridge.refresh_preedit(stamp(), "k");
        bridge.protected = false;
        bridge.waiting_for_request = true;
        bridge.refresh_preedit(stamp(), "k");
        bridge.waiting_for_request = false;
        assert!(bridge.invalidation.is_none());

        bridge.refresh_preedit(stamp(), "k");
        let hint = bridge.invalidation.take().unwrap();
        assert!(!bridge.has_work());
        let input = bridge.input.as_mut().unwrap();
        assert!(input.document().is_none());
        assert!(input.acknowledge_invalidation(&hint));
        assert!(!input.accepts_input());
        bridge.cancel();
        bridge.refresh_preedit(stamp(), "ko");
        assert!(bridge.invalidation.is_none());
        assert_eq!(bridge.observer.dispatched(), 0);

        // Space may supersede a hint before the Host acknowledges it.
        bridge.last_host_activity -= IDLE_PRESTART_AFTER;
        bridge.refresh_preedit(stamp(), "kou");
        let stale = bridge.invalidation.take().unwrap();
        bridge.convert(stamp(), "kou".into(), false);
        let current = bridge.invalidation.take().unwrap();
        assert!(current.revision > stale.revision);
        let input = bridge.input.as_mut().unwrap();
        assert!(!input.acknowledge_invalidation(&stale));
        assert!(!input.accepts_input());
        assert!(input.acknowledge_invalidation(&current));
        assert!(input.accepts_input());
    }

    #[test]
    fn prewarm_wake_only_posts_and_preserves_startup_guards() {
        let mut bridge = starting_bridge();
        let (tx, rx) = mpsc::channel();
        bridge.observer.set_waker(Some(Arc::new(move || {
            let _ = tx.send(());
        })));
        bridge.wake_for_prewarm();
        assert_eq!(rx.try_recv(), Ok(()));
        assert!(bridge.worker.is_none());
        assert!(!bridge.has_work());
        assert_eq!(bridge.observer.dispatched(), 0);
        // Focus can change between posting the wake and polling.
        assert!(bridge.poll_for_window(|| false).is_none());
        assert!(bridge.worker.is_none());

        bridge.set_protection(true);
        bridge.wake_for_prewarm();
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
        bridge.set_protection(false);
        assert_eq!(rx.try_recv(), Ok(()));
        bridge.set_protection(false);
        bridge.waiting_for_request = true;
        bridge.wake_for_prewarm();
        assert!(bridge.waiting_for_request);
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
    }

    #[test]
    fn background_polls_defer_prewarm_without_consuming_the_next_start() {
        let mut bridge = starting_bridge();
        for _ in 0..3 {
            assert!(bridge.poll_for_window(|| false).is_none());
            assert!(bridge.worker.is_none());
            assert!(!bridge.disconnected);
            assert_eq!(bridge.permission_retries, 0);
        }
        bridge.set_protection(true);
        assert!(bridge.poll_for_window(|| true).is_none());
        assert!(bridge.worker.is_none());
        bridge.set_protection(false);
        bridge.convert(stamp(), "kousui".into(), false);
        assert!(bridge.has_work());
        // Protection still wins over queued work and discards the request.
        bridge.set_protection(true);
        assert!(!bridge.has_work());
        assert!(bridge.poll_for_window(|| true).is_none());
        assert!(bridge.worker.is_none());
    }

    #[test]
    fn conversion_before_host_ready_is_retained_until_cancelled() {
        let mut bridge = starting_bridge();
        assert!(bridge.input.is_none());
        assert!(bridge.accepts_request());
        bridge.convert(stamp(), "kousui".into(), false);
        let pending = bridge
            .queued
            .as_ref()
            .expect("first Space must retain conversion input");
        assert_eq!(pending.text, "kousui");
        assert_eq!(pending.stamp, stamp());
        assert!(bridge.has_work());
        bridge.cancel();
        assert!(
            !bridge.has_work(),
            "cancel before readiness must discard the pending input"
        );
    }

    #[test]
    fn selected_graph_requires_a_ready_plan_before_accepting_conversion() {
        use diy_ime2_ime_host::Plan;
        use diy_ime2_ime_host::external::Output;
        use diy_ime2_runtime::{
            execution_control::{DecimalId, RunKey, SessionEpoch},
            graph::{Endpoint, Graph},
        };

        let path = std::env::temp_dir().join("diy-ime-port-test");
        set_test_host_graph(
            path.join("host.exe"),
            path.join("host.json"),
            GraphSelection {
                original: None,
                ui: Default::default(),
                segments: None,
                reading: None,
                learns: false,
                graph: Graph {
                    version: 1,
                    nodes: vec![],
                    edges: vec![],
                },
                text: Endpoint::new("selected", "out"),
                candidates: None,
                preedit: Some(Endpoint::new("selected", "display")),
            },
        );
        let mut bridge = Bridge::open(false).unwrap();
        assert!(!bridge.accepts_request());
        bridge.convert(stamp(), "not-queued".into(), false);
        assert!(!bridge.has_work());

        // The conversion key may restart a failed startup without queuing input.
        bridge.waiting_for_request = true;
        bridge.permission_retries = MAX_PERMISSION_RETRIES + 1;
        bridge.retry_startup();
        assert!(!bridge.waiting_for_request);
        assert_eq!(bridge.permission_retries, 0);
        assert!(!bridge.has_work());
        assert!(!bridge.accepts_request());
        bridge.set_protection(true);
        bridge.waiting_for_request = true;
        bridge.retry_startup();
        assert!(
            bridge.waiting_for_request,
            "protection never restarts a Host"
        );
        bridge.set_protection(false);
        bridge.waiting_for_request = false;

        bridge.refresh_preedit(stamp(), "k");
        bridge.cancel();
        let current = DocumentStamp {
            revision: 2,
            ..stamp()
        };
        bridge.refresh_preedit(current, "ka");

        let plan = Plan {
            session: SessionEpoch::new("0123456789abcdef0123456789abcdef").unwrap(),
            version: DecimalId::new(1).unwrap(),
        };
        bridge.receive_event(Event::Ready(plan.clone()));
        assert!(bridge.accepts_request());
        let live = bridge.queued.as_ref().unwrap();
        assert_eq!(live.stamp, current);
        assert_eq!(live.text, "ka");
        assert!(live.purpose == Purpose::Preedit);

        // Model an accepted display run before the user presses the commit key.
        let live = bridge.queued.take().unwrap();
        let state = bridge.input.as_mut().unwrap();
        assert!(state.acknowledge_invalidation(&bridge.invalidation.take().unwrap()));
        let request = state.replace_input(live.text).unwrap();
        let revision = state.dispatch(&request, |_, input| input.revision).unwrap();
        let key = RunKey {
            session_epoch: plan.session,
            plan_version: plan.version,
            run_id: DecimalId::new(1).unwrap(),
            input_revision: Some(revision),
            delivery_generation: DecimalId::new(1).unwrap(),
        };
        state.accept_run(&request, key.clone()).unwrap();
        bridge.submitted = Some(Submission {
            stamp: live.stamp,
            request,
            purpose: live.purpose,
        });

        bridge.convert(current, "ka".into(), true);
        assert!(bridge.queued.as_ref().unwrap().purpose == Purpose::Finalize);
        assert!(
            bridge
                .receive_event(Event::Converted(
                    key,
                    Output {
                        conversion: Conversion::Text("か".into()),
                        candidates: vec![],
                        segments: None,
                        reading: None,
                    },
                ))
                .is_none()
        );
        assert!(bridge.has_work());

        bridge.set_protection(true);
        bridge.set_protection(false);
        assert!(!bridge.accepts_request());
        assert!(!bridge.has_work());
    }

    #[test]
    fn selected_graph_holds_one_conversion_until_its_plan_is_ready() {
        use diy_ime2_ime_host::Plan;
        use diy_ime2_runtime::{
            execution_control::{DecimalId, SessionEpoch},
            graph::{Endpoint, Graph},
        };

        let path = std::env::temp_dir().join("diy-ime-hold-conversion-test");
        set_test_host_graph(
            path.join("host.exe"),
            path.join("host.json"),
            GraphSelection {
                original: None,
                ui: Default::default(),
                segments: None,
                reading: None,
                learns: false,
                graph: Graph {
                    version: 1,
                    nodes: vec![],
                    edges: vec![],
                },
                text: Endpoint::new("selected", "out"),
                candidates: None,
                preedit: None,
            },
        );
        let plan = Plan {
            session: SessionEpoch::new("0123456789abcdef0123456789abcdef").unwrap(),
            version: DecimalId::new(1).unwrap(),
        };
        let mut bridge = Bridge::open(false).unwrap();
        assert!(!bridge.accepts_request());

        // A failed startup is retried by the held key, which is still not delivered.
        bridge.waiting_for_request = true;
        bridge.permission_retries = MAX_PERMISSION_RETRIES + 1;
        bridge.hold_conversion(stamp(), "kousui".into());
        assert!(!bridge.waiting_for_request);
        assert_eq!(bridge.permission_retries, 0);
        assert!(bridge.has_work());
        assert!(bridge.submitted.is_none());
        assert!(!bridge.accepts_request());

        // Typing after the key drops the held conversion.
        bridge.cancel();
        assert!(!bridge.has_work());

        // Protection and focus loss drop it as well.
        bridge.hold_conversion(stamp(), "kousui".into());
        bridge.set_protection(true);
        assert!(!bridge.has_work());
        bridge.hold_conversion(stamp(), "kousui".into());
        assert!(!bridge.has_work(), "nothing is held while protected");
        bridge.set_protection(false);
        bridge.hold_conversion(stamp(), "kousui".into());
        bridge.suspend();
        assert!(!bridge.has_work());

        // An empty preedit is never held.
        bridge.hold_conversion(stamp(), String::new());
        assert!(!bridge.has_work());

        // The held conversion is queued for the plan once it is ready.
        let current = DocumentStamp {
            revision: 3,
            ..stamp()
        };
        bridge.hold_conversion(current, "kousui".into());
        bridge.receive_event(Event::Ready(plan));
        assert!(bridge.accepts_request());
        let held = bridge.queued.as_ref().unwrap();
        assert_eq!(held.stamp, current);
        assert_eq!(held.text, "kousui");
        assert!(held.purpose == Purpose::Convert);

        // With a ready plan the key is an ordinary conversion, not a held one.
        bridge.queued = None;
        bridge.hold_conversion(current, "kousui".into());
        assert!(!bridge.has_work());
    }

    #[test]
    fn only_a_conversion_with_a_reading_offers_its_candidates_for_learning() {
        use diy_ime2_ime_host::Plan;
        use diy_ime2_ime_host::external::Output;
        use diy_ime2_runtime::{
            execution_control::{DecimalId, RunKey, SessionEpoch},
            graph::{Endpoint, Graph},
        };

        let path = std::env::temp_dir().join("diy-ime-learning-offer-test");
        set_test_host_graph(
            path.join("host.exe"),
            path.join("host.json"),
            GraphSelection {
                original: None,
                ui: Default::default(),
                segments: None,
                reading: Some(Endpoint::new("kana", "out")),
                learns: false,
                graph: Graph {
                    version: 1,
                    nodes: vec![],
                    edges: vec![],
                },
                text: Endpoint::new("selected", "out"),
                candidates: Some(Endpoint::new("dictionary", "out")),
                preedit: None,
            },
        );
        let plan = Plan {
            session: SessionEpoch::new("0123456789abcdef0123456789abcdef").unwrap(),
            version: DecimalId::new(1).unwrap(),
        };
        let mut bridge = Bridge::open(false).unwrap();
        bridge.receive_event(Event::Ready(plan.clone()));
        let mut run = 0;
        let mut round =
            |bridge: &mut Bridge, finalize: bool, reading: Option<&str>, found: bool| {
                run += 1;
                bridge.convert(stamp(), "kousyou".into(), finalize);
                let pending = bridge.queued.take().unwrap();
                let state = bridge.input.as_mut().unwrap();
                if let Some(invalidation) = bridge.invalidation.take() {
                    assert!(state.acknowledge_invalidation(&invalidation));
                }
                let request = state
                    .convert_reading(pending.text, pending.purpose == Purpose::Finalize)
                    .unwrap();
                let revision = state.dispatch(&request, |_, input| input.revision).unwrap();
                let key = RunKey {
                    session_epoch: plan.session.clone(),
                    plan_version: plan.version,
                    run_id: DecimalId::new(run).unwrap(),
                    input_revision: Some(revision),
                    delivery_generation: DecimalId::new(run).unwrap(),
                };
                state.accept_run(&request, key.clone()).unwrap();
                bridge.submitted = Some(Submission {
                    stamp: pending.stamp,
                    request,
                    purpose: pending.purpose,
                });
                bridge.receive_event(Event::Converted(
                    key,
                    Output {
                        conversion: if found {
                            Conversion::Text("交渉".into())
                        } else {
                            Conversion::NoOutput
                        },
                        candidates: if found {
                            vec!["交渉".into(), "校章".into()]
                        } else {
                            vec![]
                        },
                        segments: None,
                        reading: reading.map(str::to_owned),
                    },
                ))
            };

        let offer = round(&mut bridge, false, Some("こうしょう"), true)
            .unwrap()
            .offer
            .unwrap();
        assert_eq!(offer.reading, "こうしょう");
        assert_eq!(offer.initial, 0);
        assert_eq!(offer.plan, plan);
        let event = offer.commit(1, "校章").unwrap();
        assert!(event.moved);
        // 読みがない変換、候補一覧を出さない直接の確定は学習しない。
        assert!(
            round(&mut bridge, false, None, true)
                .unwrap()
                .offer
                .is_none()
        );
        assert!(
            round(&mut bridge, true, Some("こうしょう"), true)
                .unwrap()
                .offer
                .is_none()
        );

        // 候補がない変換でも、単語登録のために読みを控える（#420）。
        let _ = bridge.take_converted_reading();
        assert!(round(&mut bridge, false, Some("てすと"), false).is_none());
        assert_eq!(
            bridge.take_converted_reading(),
            Some((stamp(), "てすと".to_owned()))
        );
        assert_eq!(bridge.take_converted_reading(), None);
        // 候補一覧を出さない確定は控えない。
        assert!(round(&mut bridge, true, Some("てすと"), false).is_none());
        assert_eq!(bridge.take_converted_reading(), None);
    }

    #[test]
    fn protection_and_disconnect_discard_startup_requests() {
        let mut bridge = starting_bridge();
        bridge.convert(stamp(), "kousui".into(), true);
        assert!(
            bridge
                .queued
                .as_ref()
                .is_some_and(|pending| pending.purpose == Purpose::Finalize)
        );
        bridge.set_protection(true);
        assert!(!bridge.has_work());
        bridge.convert(stamp(), "synthetic-protected".into(), false);
        assert!(!bridge.has_work(), "protected input must never be queued");
        bridge.set_protection(false);
        assert!(
            !bridge.has_work(),
            "unblocking must not restore the old request"
        );
        bridge.disconnected = true;
        bridge.convert(stamp(), "synthetic-disconnected".into(), false);
        assert!(!bridge.has_work());
    }

    #[test]
    fn focus_loss_discards_the_waiting_request_and_retry_schedule() {
        let mut bridge = starting_bridge();
        bridge.convert(stamp(), "synthetic-old-document".into(), true);
        bridge.permission_retries = 2;
        bridge.retry_after = Some(Instant::now() + Duration::from_secs(30));

        bridge.suspend();

        assert!(!bridge.has_work());
        assert_eq!(bridge.permission_retries, 0);
        assert!(bridge.retry_after.is_none());
    }

    fn until<T>(mut step: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            if let Some(value) = step() {
                return value;
            }
            assert!(Instant::now() < deadline, "timed out waiting for the Host");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    #[ignore = "requires the running Editor canary's synthetic data and installed Host"]
    fn editor_profile_is_applied_by_the_tsf_bridge() {
        use crate::keymap::{Command, Key};

        let host = PathBuf::from(std::env::var_os("DIY_IME_TEST_STAGE_C_HOST").unwrap());
        let data = PathBuf::from(std::env::var_os("DIY_IME_TEST_STAGE_C_ROOT").unwrap());
        let source = std::env::var("DIY_IME_TEST_STAGE_C_SOURCE").unwrap();
        let observation = set_test_saved_ime_profile(host, data.clone());
        let profile = take_profile();
        assert!(profile.load_saved);
        let pending = PendingProfile::start(profile.host.unwrap()).unwrap();
        let (selected_root, saved) = until(|| pending.poll()).unwrap();
        assert_eq!(selected_root, data);
        let (text, expected, key) = match source.as_str() {
            "saved" | "revoked" => {
                assert!(saved.is_some());
                ("kana", "かな", Key::Up)
            }
            "optional" | "optional-revoked" => {
                assert_eq!(
                    saved.as_ref().unwrap().selection.text,
                    diy_ime2_runtime::graph::Endpoint::new("width", "out")
                );
                ("kana", "ｶﾅ", Key::Up)
            }
            "wired" | "set" | "wired-revoked" | "set-revoked" => {
                let graph = &saved.as_ref().unwrap().selection;
                let (version, port) = if source.starts_with("wired") {
                    (2, "a")
                } else {
                    (3, "merge")
                };
                assert_eq!(graph.graph.version, version);
                assert_eq!(graph.candidates.as_ref().unwrap().node, port);
                ("kousui", "香水", Key::Up)
            }
            "candidates" => {
                let candidate_port = saved.as_ref().unwrap().selection.candidates.as_ref();
                assert_eq!(
                    candidate_port,
                    Some(&diy_ime2_runtime::graph::Endpoint::new("dictionary", "out"))
                );
                ("kousui", "こうすい", Key::Up)
            }
            "default" => {
                assert!(saved.is_none());
                ("kousui", "降水", Key::Space)
            }
            _ => panic!("unknown expected profile source"),
        };
        let (keymap, config) = pending.finish(selected_root, saved);
        assert_eq!(keymap.command(key, false), Some(Command::Convert));
        if source != "default" {
            assert_eq!(keymap.command(Key::Space, false), None);
            assert_eq!(keymap.command(Key::Down, false), Some(Command::Commit));
        }
        if source == "candidates" {
            assert_eq!(keymap.command(Key::Up, true), Some(Command::NextCandidate));
        }

        let mut bridge = Bridge::new(config, true);
        bridge.convert(stamp(), "synthetic-protected".into(), false);
        assert!(bridge.poll().is_none());
        assert!(bridge.worker.is_none());
        assert_eq!(observation.dispatched(), 0);

        bridge.set_protection(false);
        if matches!(
            source.as_str(),
            "revoked" | "optional-revoked" | "wired-revoked" | "set-revoked"
        ) {
            until(|| {
                assert!(bridge.poll().is_none());
                (observation.reaped() == 1 && bridge.worker.is_none()).then_some(())
            });
            assert!(!bridge.accepts_request());
            bridge.convert(stamp(), text.into(), true);
            assert!(bridge.poll().is_none());
            assert!(!bridge.has_work());
            assert_eq!(observation.dispatched(), 0);
            return;
        }
        until(|| {
            assert!(bridge.poll().is_none());
            bridge.input.is_some().then_some(())
        });
        bridge.convert(stamp(), text.into(), false);
        let preview = until(|| bridge.poll());
        assert_eq!(preview.stamp, stamp());
        assert_eq!(preview.text, expected);
        if source == "wired" {
            assert_eq!(preview.candidates, ["香水"]);
        }
        if source == "set" {
            assert_eq!(preview.candidates, ["香水", "降水"]);
        }
        assert_eq!(
            preview.candidates.is_empty(),
            matches!(source.as_str(), "saved" | "optional")
        );
        if source == "candidates" {
            assert_eq!(preview.candidates.first().map(String::as_str), Some("降水"));
            assert!(
                preview
                    .candidates
                    .iter()
                    .any(|candidate| candidate == "香水")
            );
        }
        assert_eq!(observation.dispatched(), 1);
        bridge.suspend();
        until(|| {
            bridge
                .stopping
                .as_ref()
                .is_some_and(Stopped::confirmed)
                .then_some(())
        });
        assert_eq!(observation.reaped(), 1);
    }

    #[test]
    #[ignore = "requires the real Host and the official synthetic fixture"]
    fn live_display_uses_its_own_output_through_the_tsf_bridge() {
        let host = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST").unwrap());
        let config = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST_CONFIG").unwrap());
        let graph = serde_json::from_value(serde_json::json!({
            "version": 1,
            "nodes": [
                {"id": "input", "kind": "input.text", "version": 1},
                {"id": "hiragana", "kind": "text.romaji-to-hiragana", "version": 1},
                {"id": "output", "kind": "ime.output", "version": 1}
            ],
            "edges": [
                {"from": {"node": "input", "port": "out"}, "to": {"node": "hiragana", "port": "in"}},
                {"from": {"node": "input", "port": "out"}, "to": {"node": "output", "port": "text"}},
                {"from": {"node": "hiragana", "port": "out"}, "to": {"node": "output", "port": "preedit"}}
            ]
        }))
        .unwrap();
        let observation = set_test_host_graph(
            host,
            config,
            GraphSelection::from_ime_output(graph).unwrap(),
        );
        let mut bridge = Bridge::open(true).unwrap();
        bridge.refresh_preedit(stamp(), "kana");
        assert!(!bridge.has_work());
        assert_eq!(observation.dispatched(), 0);

        bridge.set_protection(false);
        bridge.refresh_preedit(stamp(), "kana");
        let live = until(|| bridge.poll());
        assert!(live.purpose == Purpose::Preedit);
        assert_eq!(live.stamp, stamp());
        assert_eq!(live.text, "かな");
        assert!(live.candidates.is_empty());

        bridge.convert(stamp(), "kana".into(), true);
        let final_text = until(|| bridge.poll());
        assert!(final_text.purpose == Purpose::Finalize);
        assert_eq!(final_text.stamp, stamp());
        assert_eq!(final_text.text, "kana");
        assert!(final_text.candidates.is_empty());
        assert_eq!(observation.dispatched(), 2);
        bridge.suspend();
        until(|| {
            bridge
                .stopping
                .as_ref()
                .is_some_and(Stopped::confirmed)
                .then_some(())
        });
        assert_eq!(observation.reaped(), 1);
    }

    #[test]
    #[ignore = "requires the real Host and the official synthetic fixture"]
    fn foreground_prewarm_starts_only_the_selected_bridge_and_delivers_candidates() {
        let host = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST").unwrap());
        let config = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST_CONFIG").unwrap());
        let mut bridges: Vec<_> = (0..11)
            .map(|_| {
                set_test_host_configuration(host.clone(), config.clone());
                Bridge::open(false).unwrap()
            })
            .collect();
        for bridge in &mut bridges {
            assert!(bridge.poll_for_window(|| false).is_none());
            assert!(bridge.worker.is_none());
        }
        let (selected, background) = bridges.split_first_mut().unwrap();
        let (tx, rx) = mpsc::channel();
        selected.observer.set_waker(Some(Arc::new(move || {
            let _ = tx.send(());
        })));
        selected.wake_for_prewarm();
        rx.try_recv()
            .expect("initial poll requested without a timer");
        assert!(selected.poll_for_window(|| true).is_none());
        assert!(selected.worker.is_some());
        assert_eq!(selected.observer.dispatched(), 0);
        until(|| {
            for bridge in &mut *background {
                assert!(bridge.poll_for_window(|| false).is_none());
                assert!(bridge.worker.is_none());
            }
            assert!(selected.poll_for_window(|| true).is_none());
            selected.input.as_ref().map(|_| ())
        });
        selected.convert(stamp(), "kousui".into(), false);
        let preview = until(|| selected.poll_for_window(|| panic!("already started")));
        assert_eq!(preview.text, "降水");
        assert!(preview.candidates.len() >= 3);
        selected.suspend();
        until(|| {
            selected
                .stopping
                .as_ref()
                .is_some_and(Stopped::confirmed)
                .then_some(())
        });
    }

    #[test]
    #[ignore = "requires the real Host and the official synthetic fixture"]
    fn delayed_host_response_cannot_reach_the_next_document() {
        let host = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST").unwrap());
        let config = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST_CONFIG").unwrap());
        let observation = set_test_host_configuration(host, config);
        let mut bridge = Bridge::open(false).unwrap();

        assert!(bridge.poll_for_window(|| false).is_none());
        assert!(bridge.worker.is_none());
        bridge.convert(stamp(), "kousui".into(), false);
        until(|| {
            assert!(bridge.poll_for_window(|| false).is_none());
            bridge.submitted.is_some().then_some(())
        });
        let old_response = until(|| {
            let event = bridge.worker.as_ref()?.poll().expect("Host connection");
            match event {
                Some(event @ Event::Started(_)) => {
                    assert!(bridge.receive_event(event).is_none());
                    None
                }
                Some(event @ Event::Converted(_, _)) => Some(event),
                None => None,
                _ => panic!("unexpected Host event for the first document"),
            }
        });
        assert!(matches!(
            &old_response,
            Event::Converted(_, result) if result.conversion == Conversion::Text("降水".into())
        ));
        assert_eq!(observation.dispatched(), 1);
        assert!(
            bridge.has_work(),
            "the old response has not reached the adapter"
        );

        bridge.cancel();
        let destination = DocumentStamp {
            focus: 2,
            context: 2,
            revision: 2,
            selection: 2,
        };
        bridge.convert(destination, "n".into(), true);
        until(|| {
            assert!(bridge.poll().is_none());
            bridge.submitted.is_some().then_some(())
        });
        let started = until(|| bridge.worker.as_ref()?.poll().expect("Host connection"));
        assert!(matches!(&started, Event::Started(_)));
        assert!(bridge.receive_event(started).is_none());

        assert!(bridge.receive_event(old_response).is_none());
        assert!(
            bridge.has_work(),
            "the stale reply must not consume the new request"
        );
        let preview = until(|| bridge.poll());
        assert_eq!(preview.stamp, destination);
        assert_eq!(preview.text, "ん");
        assert!(preview.purpose == Purpose::Finalize);
        assert_eq!(observation.dispatched(), 2);

        bridge.suspend();
        until(|| {
            bridge
                .stopping
                .as_ref()
                .is_some_and(Stopped::confirmed)
                .then_some(())
        });
    }

    #[test]
    #[ignore = "requires the real Host and a synthetic configuration with an empty catalog"]
    fn clean_host_failure_recovers_only_on_a_new_request() {
        let host = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST").unwrap());
        let failure = PathBuf::from(std::env::var_os("DIY_IME_TEST_EMPTY_CATALOG_CONFIG").unwrap());
        let healthy = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST_CONFIG").unwrap());
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(self.0.join("host.json"));
                let _ = std::fs::remove_dir(&self.0);
            }
        }
        let directory =
            std::env::temp_dir().join(format!("diy-ime-host-recovery-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let scratch = Scratch(directory);
        let configuration = scratch.0.join("host.json");
        std::fs::copy(failure, &configuration).unwrap();
        let observation = set_test_host_configuration(host, configuration.clone());
        let mut bridge = Bridge::open(false).unwrap();
        bridge.convert(stamp(), "synthetic-old-request".into(), false);
        until(|| {
            bridge.poll();
            bridge.waiting_for_request.then_some(())
        });
        assert!(!bridge.has_work());
        assert_eq!(observation.dispatched(), 0);
        assert_eq!(observation.reaped(), 1);

        std::fs::copy(healthy, configuration).unwrap();
        assert!(bridge.poll().is_none());
        assert!(bridge.worker.is_none(), "idle polling must not retry");
        let next_stamp = DocumentStamp {
            revision: 2,
            selection: 2,
            ..stamp()
        };
        bridge.convert(next_stamp, "kousui".into(), false);
        let preview = until(|| bridge.poll());
        assert_eq!(preview.stamp, next_stamp);
        assert_eq!(preview.text, "降水");
        assert_eq!(observation.dispatched(), 1);
        bridge.suspend();
        until(|| {
            bridge
                .stopping
                .as_ref()
                .is_some_and(Stopped::confirmed)
                .then_some(())
        });
    }
}
