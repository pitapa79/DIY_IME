use std::{
    cell::{Cell, OnceCell, RefCell},
    path::PathBuf,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use diy_ime2_ime_host::register::{Message, Outcome, RegisterSession, Return, Step};
use windows::Win32::{
    Foundation::{BOOL, E_FAIL, E_POINTER, E_UNEXPECTED, HWND, LPARAM, WPARAM},
    UI::TextServices::{
        IEnumTfDisplayAttributeInfo, ITfContext, ITfDisplayAttributeInfo,
        ITfDisplayAttributeProvider, ITfDisplayAttributeProvider_Impl, ITfDocumentMgr,
        ITfKeyEventSink, ITfKeyEventSink_Impl, ITfKeystrokeMgr, ITfRange, ITfSource,
        ITfTextInputProcessor, ITfTextInputProcessor_Impl, ITfThreadMgr, ITfThreadMgrEventSink,
        ITfThreadMgrEventSink_Impl, ITfUIElementMgr,
    },
    UI::WindowsAndMessaging::{GA_ROOT, GetAncestor},
};
use windows_core::{GUID, IUnknown, Interface, Result, implement};

use crate::{
    ModuleRef,
    composition::{Preedit, Restart},
    display,
    host::{Bridge, PendingProfile, Profile, Timer, take_profile},
    keymap::Keymap,
    protection::ManualProtection,
    register_window::{RegisterWindow, WindowEvent},
    target,
    windows_keys::{is_register_shortcut, key_from_message},
};

/// 登録の結果をこれ以上待たない（Host が止まったなど）。
const REGISTRATION_TIMEOUT: Duration = Duration::from_secs(15);
/// 登録の窓を閉じたあと、元の文書へ戻るのをこれ以上待たない。
const RETURN_TIMEOUT: Duration = Duration::from_secs(1);

/// 開いている単語登録（#420）。
pub(crate) struct Registering {
    session: RegisterSession,
    /// 登録を始めた文書。戻ったときに同じ文書かを比べる。
    context: ITfContext,
    /// 入力を始めた位置。
    anchor: Option<ITfRange>,
    owner: HWND,
    window: Option<RegisterWindow>,
    saving_since: Option<Instant>,
    returning_since: Option<Instant>,
}

/// 文書を表示しているアプリの窓（最上位）。単語登録の窓の持ち主にする（#420）。
fn document_window(context: &ITfContext) -> HWND {
    unsafe { context.GetActiveView().and_then(|view| view.GetWnd()) }
        .ok()
        .filter(|window| !window.is_invalid())
        .map(|window| unsafe { GetAncestor(window, GA_ROOT) })
        .unwrap_or_default()
}

// A scheduling hint only. Hosted controls can receive real input even when
// another process owns the foreground window.
fn foreground_process() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

    let mut pid = 0;
    // SAFETY: the window handle is borrowed and the output lives through the call.
    unsafe {
        let window = GetForegroundWindow();
        !window.is_invalid()
            && GetWindowThreadProcessId(window, Some(&mut pid)) != 0
            && pid == std::process::id()
    }
}

pub(crate) struct Activation {
    pub(crate) thread_manager: ITfThreadMgr,
    keystroke_manager: ITfKeystrokeMgr,
    pub(crate) client_id: u32,
    active: Cell<bool>,
    advised: Cell<bool>,
    foreground: Cell<bool>,
    document_subscription: Cell<Option<u32>>,
    pub(crate) preedit: Preedit,
    pub(crate) keymap: OnceCell<Keymap>,
    pending_profile: RefCell<Option<PendingProfile>>,
    pub(crate) host: RefCell<Option<Bridge>>,
    timer: RefCell<Option<Timer>>,
    manual: RefCell<Option<ManualProtection>>,
    protected: Cell<bool>,
    /// Installed-IME data folder for the input target history (#410). Test hosts have none.
    target_root: RefCell<Option<PathBuf>>,
    target_noted: Cell<bool>,
    /// 保存済み構成のアプリ識別子 → 枝（#412）。
    routes: RefCell<crate::profile::AppRoutes>,
    /// 変換中の単語登録（#420）。同時に1つだけ。
    registration: RefCell<Option<Registering>>,
    next_registration: Cell<u64>,
}

impl Activation {
    fn unadvise(&self) -> Result<()> {
        self.active.set(false);
        // 窓を閉じる。届く結果は捨てる。
        if let Ok(mut registration) = self.registration.try_borrow_mut() {
            registration.take();
        }
        self.pending_profile.take();
        self.timer.take();
        self.manual.take();
        self.host.take();
        self.preedit.invalidate(None, self.client_id);
        let document = self.document_subscription.take().map_or(Ok(()), |cookie| {
            let source: ITfSource = self.thread_manager.cast()?;
            unsafe { source.UnadviseSink(cookie) }
        });
        let keys = if self.advised.replace(false) {
            unsafe { self.keystroke_manager.UnadviseKeyEventSink(self.client_id) }
        } else {
            Ok(())
        };
        document.and(keys)
    }

    fn observe_context(&self, context: Option<&ITfContext>) {
        if !self.preedit.matches(context) {
            self.cancel_host();
        }
        self.preedit.invalidate(context, self.client_id);
    }

    pub(crate) fn ui_manager(&self) -> Result<ITfUIElementMgr> {
        self.thread_manager.cast()
    }

    pub(crate) fn manually_blocked(&self) -> bool {
        self.manual
            .try_borrow()
            .ok()
            .is_none_or(|manual| manual.as_ref().is_none_or(ManualProtection::blocked))
    }

    pub(crate) fn is_protected(&self) -> bool {
        self.protected.get() || self.manually_blocked()
    }

    pub(crate) fn active(&self) -> bool {
        self.active.get()
    }

    pub(crate) fn protect(&self) {
        if !self.active() || self.protected.replace(true) {
            return;
        }
        // 保護された入力では単語登録も続けない（次の見回りで窓を閉じる）。
        if let Ok(mut registration) = self.registration.try_borrow_mut()
            && let Some(registration) = registration.as_mut()
        {
            registration.session.abandon();
        }
        if let Ok(mut host) = self.host.try_borrow_mut()
            && let Some(host) = host.as_mut()
        {
            host.set_protection(true);
        }
        self.preedit.invalidate(None, self.client_id);
    }

    pub(crate) fn allow_ordinary_input(&self) -> bool {
        if self.manually_blocked() {
            self.protect();
            return false;
        }
        if self.protected.replace(false)
            && let Ok(mut host) = self.host.try_borrow_mut()
            && let Some(host) = host.as_mut()
        {
            host.set_protection(false);
        }
        true
    }

    pub(crate) fn cancel_host(&self) {
        self.preedit.discard_preview();
        if let Ok(mut host) = self.host.try_borrow_mut()
            && let Some(host) = host.as_mut()
        {
            host.cancel();
        }
    }

    pub(crate) fn poll_host(self: &Rc<Self>) {
        if !self.active.get() {
            return;
        }
        self.poll_saved_profile();
        let registering = self.poll_registration();
        if !self.thread_has_focus() {
            // 登録窓が前に出ている間も、保存（personalAdd）のために Host を止めない（#420）。
            if !registering {
                self.suspend_host();
            }
            return;
        }
        if self.manually_blocked() {
            self.protect();
            return;
        }
        if self.protected.get() {
            return;
        }
        let has_work = self
            .host
            .try_borrow()
            .is_ok_and(|host| host.as_ref().is_some_and(Bridge::has_work));
        let showing_candidates = self.preedit.showing_candidates();
        // 単語登録の間と戻した直後は、入力を文書から外している。組成がないのは保護の理由ではない（#420）。
        if (has_work || showing_candidates) && !registering {
            match self.preedit.can_deliver(self) {
                Some(true) => {}
                Some(false) => self.protect(),
                // Windows did not grant a read lock. Wait without delivering input.
                None => return,
            }
        }
        let preview = {
            let Ok(mut host) = self.host.try_borrow_mut() else {
                return;
            };
            host.as_mut().and_then(|bridge| {
                bridge.poll_for_window(|| self.preedit.has_composition() || foreground_process())
            })
        };
        // 候補がない変換でも読みは控える。単語登録はその読みで始める（#420）。
        let reading = self
            .host
            .try_borrow_mut()
            .ok()
            .and_then(|mut host| host.as_mut().and_then(Bridge::take_converted_reading));
        if let Some((stamp, reading)) = reading {
            self.preedit.accept_reading(stamp, reading);
        }
        self.preedit.apply_host_preview(self, preview);
        let still_pending = self
            .host
            .try_borrow()
            .is_ok_and(|host| host.as_ref().is_some_and(Bridge::has_work));
        if !still_pending {
            self.preedit.finish_host_request();
        }
    }

    fn poll_saved_profile(&self) {
        let mut pending = self.pending_profile.borrow_mut();
        let Some(reply) = pending.as_ref().and_then(PendingProfile::poll) else {
            return;
        };
        let loader = pending.take().expect("polled an active profile load");
        drop(pending);
        let Ok((root, saved)) = reply else {
            crate::diagnostics::trace!("DIY IME: saved profile rejected");
            return;
        };
        self.target_root.replace(Some(root.clone()));
        self.routes.replace(
            saved
                .as_ref()
                .map(|saved| saved.routes.clone())
                .unwrap_or_default(),
        );
        let (keymap, host) = loader.finish(root, saved);
        if self.keymap.set(keymap).is_ok() {
            self.host
                .replace(Some(Bridge::new(host, self.is_protected())));
        }
    }

    /// 組成を始める文書の枝の表を決める（#412、#471）。アプリを識別できない文書・条件にないアプリは
    /// 全ての分岐で既定の枝。保護された欄は識別しない（入力自体を受け付けない）。
    pub(crate) fn routes_for(&self, context: &ITfContext) -> Option<diy_ime2_ime_host::RouteTable> {
        let routes = self.routes.borrow();
        if routes.is_empty() || self.is_protected() {
            return None;
        }
        match target::identify(context) {
            target::InputTarget::App(id) => routes.get(id.as_str()).cloned(),
            target::InputTarget::Unknown => None,
        }
    }

    /// Remember the application of a composition that just started in an ordinary,
    /// unprotected field. Once per activation; the file work runs off the TSF thread.
    pub(crate) fn note_input_target(&self, context: &ITfContext) {
        if self.target_noted.get() || self.is_protected() {
            return;
        }
        let Some(root) = self.target_root.borrow().clone() else {
            return;
        };
        let target::InputTarget::App(id) = target::identify(context) else {
            return;
        };
        self.target_noted.set(true);
        let lifetime = crate::ModuleRef::new();
        let _ = std::thread::Builder::new()
            .name("DIY IME input target".into())
            .spawn(move || {
                let _lifetime = lifetime;
                if target::record(&root, &id).is_err() {
                    crate::diagnostics::trace!("DIY IME: input target history unavailable");
                }
            });
    }

    /// Ctrl+F7 で単語登録を始められるか（#420）：保護されていない入力で、今の入力を変換して読みがあり、
    /// 他の登録が開いていない。
    pub(crate) fn can_register(&self, context: &ITfContext) -> bool {
        self.active.get()
            && !self.is_protected()
            && self.owns_focus(context)
            && self
                .registration
                .try_borrow()
                .is_ok_and(|registration| registration.is_none())
            && self
                .host
                .try_borrow()
                .is_ok_and(|host| host.as_ref().is_some_and(Bridge::accepts_request))
            && self.preedit.registration_source(context).is_some()
    }

    /// 単語登録を始める（#420）。今の入力を文書から外し（確定しない）、窓は次の見回りで開く。
    pub(crate) fn begin_registration(self: &Rc<Self>, context: &ITfContext) -> bool {
        if !self.can_register(context) {
            return false;
        }
        let Some((raw, reading)) = self.preedit.registration_source(context) else {
            return false;
        };
        let dictionary = self
            .host
            .borrow()
            .as_ref()
            .and_then(Bridge::personal_dictionary);
        let id = self.next_registration.get().wrapping_add(1);
        self.next_registration.set(id);
        let Some(session) = RegisterSession::new(id, reading, raw, dictionary) else {
            return false;
        };
        let anchor = self.preedit.input_anchor(self);
        let owner = document_window(context);
        self.cancel_host();
        self.preedit.invalidate(None, self.client_id);
        self.registration.replace(Some(Registering {
            session,
            context: context.clone(),
            anchor,
            owner,
            window: None,
            saving_since: None,
            returning_since: None,
        }));
        if let Some(host) = self.host.borrow().as_ref() {
            host.wake();
        }
        true
    }

    /// 窓の「登録」（#420）。送れたら保存を待つ。
    fn submit_registration(&self, registration: &mut Registering, input: &str) {
        let shown = match registration.session.submit(input) {
            Ok(request) => {
                let id = request.id;
                let sent = !self.is_protected()
                    && self
                        .host
                        .try_borrow_mut()
                        .ok()
                        .and_then(|mut host| {
                            host.as_mut().map(|host| host.submit_registration(request))
                        })
                        .unwrap_or(false);
                if sent {
                    registration.saving_since = Some(Instant::now());
                    if let Some(window) = registration.window.as_ref() {
                        window.set_saving(true);
                    }
                    Message::Saving
                } else {
                    let _ = registration
                        .session
                        .finish(id, Outcome::Refused(Message::Failed));
                    Message::Failed
                }
            }
            Err(message) => message,
        };
        if let Some(window) = registration.window.as_ref() {
            window.show(shown.text());
        }
    }

    /// 単語登録の見回り（#420）：窓を開く・結果を受け取る・閉じる・元の文書へ戻ったら元の入力を戻す。
    /// 登録の途中だった（この見回りで終えたときも含む）なら真。
    fn poll_registration(self: &Rc<Self>) -> bool {
        let restart = {
            let Ok(mut slot) = self.registration.try_borrow_mut() else {
                return true;
            };
            let Some(registration) = slot.as_mut() else {
                return false;
            };
            if self.is_protected() {
                registration.session.abandon();
            }
            if registration.session.closed() {
                slot.take();
                return true;
            }
            // 窓の操作を受け取る。
            let events = registration
                .window
                .as_ref()
                .map(RegisterWindow::take_events)
                .unwrap_or_default();
            for event in events {
                match event {
                    WindowEvent::Submit(input) => self.submit_registration(registration, &input),
                    WindowEvent::Cancel => registration.session.cancel(),
                    WindowEvent::Failed => {
                        crate::diagnostics::trace!("DIY IME: word registration window failed");
                        registration.session.cancel();
                    }
                }
            }
            // 結果を受け取る。届いた結果はこの窓のものか確かめてから使う。
            let result = self
                .host
                .try_borrow()
                .ok()
                .and_then(|host| host.as_ref().and_then(Bridge::registration_result));
            let timed_out = registration
                .saving_since
                .is_some_and(|since| since.elapsed() > REGISTRATION_TIMEOUT);
            let result = result.or_else(|| {
                timed_out.then(|| (registration.session.id(), Outcome::Refused(Message::Failed)))
            });
            if let Some((id, outcome)) = result {
                match registration.session.finish(id, outcome) {
                    Some(Step::Show(message)) => {
                        registration.saving_since = None;
                        if let Some(window) = registration.window.as_ref() {
                            window.set_saving(false);
                            window.show(message.text());
                        }
                    }
                    Some(Step::Close) => registration.saving_since = None,
                    None => {}
                }
            }
            if registration.session.returning() {
                // 窓を閉じると、フォーカスは元の欄へ戻る。
                if registration.window.take().is_some() {
                    registration.returning_since = Some(Instant::now());
                    return true;
                }
                let since = *registration
                    .returning_since
                    .get_or_insert_with(Instant::now);
                let same = self.owns_focus(&registration.context);
                if !same && since.elapsed() <= RETURN_TIMEOUT {
                    return true;
                }
                let action = registration.session.returned(same, self.is_protected());
                let context = registration.context.clone();
                let anchor = registration.anchor.clone();
                slot.take();
                action
                    .zip(anchor)
                    .map(|(action, anchor)| (action, anchor, context))
            } else {
                if registration.window.is_none() {
                    let message = registration.session.initial_message();
                    let wake = self
                        .host
                        .try_borrow()
                        .ok()
                        .and_then(|host| host.as_ref().map(Bridge::observation))
                        .unwrap_or_default();
                    match RegisterWindow::open(
                        registration.owner,
                        wake,
                        registration.session.reading(),
                        message.map(Message::text),
                        message.is_none(),
                    ) {
                        Ok(window) => registration.window = Some(window),
                        Err(_) => {
                            crate::diagnostics::trace!(
                                "DIY IME: word registration window thread failed"
                            );
                            registration.session.cancel();
                        }
                    }
                }
                None
            }
        };
        if let Some((action, anchor, context)) = restart {
            let (text, convert) = match action {
                Return::Reconvert(text) => (text, true),
                Return::Restore(text) => (text, false),
            };
            self.preedit
                .restart(self, &context, Restart { text, anchor }, convert);
        }
        true
    }

    pub(crate) fn owns_focus(&self, context: &ITfContext) -> bool {
        let matching = self.active.get()
            && self.thread_has_focus()
            && unsafe {
                self.thread_manager
                    .GetFocus()
                    .and_then(|document| document.GetTop())
                    .is_ok_and(|current| current == *context)
            };
        matching && self.active.get() && self.foreground.get()
    }

    fn thread_has_focus(&self) -> bool {
        self.foreground.get()
            && unsafe {
                self.thread_manager
                    .IsThreadFocus()
                    .is_ok_and(|focus| focus.as_bool())
            }
    }

    /// 単語登録（#420）の途中か。分からないとき（借用中）も途中とみなす。
    fn registering(&self) -> bool {
        self.registration
            .try_borrow()
            .map_or(true, |registration| registration.is_some())
    }

    fn suspend_host(&self) {
        self.preedit.discard_preview();
        self.preedit.finish_host_request();
        if let Ok(mut host) = self.host.try_borrow_mut()
            && let Some(host) = host.as_mut()
        {
            host.suspend();
        }
    }
}

#[implement(ITfTextInputProcessor, ITfDisplayAttributeProvider)]
pub(crate) struct TextService {
    _module: ModuleRef,
    activation: RefCell<Option<Rc<Activation>>>,
}

impl TextService {
    pub(crate) fn new() -> Self {
        Self {
            _module: ModuleRef::new(),
            activation: RefCell::new(None),
        }
    }

    fn deactivate(&self) -> Result<()> {
        let Some(activation) = self
            .activation
            .try_borrow_mut()
            .map_err(|_| E_UNEXPECTED)?
            .take()
        else {
            return Ok(());
        };
        activation.unadvise()
    }
}

impl Drop for TextService {
    fn drop(&mut self) {
        let _ = self.deactivate();
    }
}

impl ITfTextInputProcessor_Impl for TextService_Impl {
    fn Activate(&self, thread_manager: Option<&ITfThreadMgr>, client_id: u32) -> Result<()> {
        let manager = thread_manager.ok_or(E_POINTER)?;
        if client_id == 0
            || self
                .activation
                .try_borrow()
                .map_err(|_| E_UNEXPECTED)?
                .is_some()
        {
            return Err(E_UNEXPECTED.into());
        }
        let keystroke_manager = manager.cast()?;
        let Profile {
            keymap,
            host,
            load_saved,
        } = take_profile();
        let activation = Rc::new(Activation {
            thread_manager: manager.clone(),
            keystroke_manager,
            client_id,
            active: Cell::new(false),
            advised: Cell::new(false),
            foreground: Cell::new(false),
            document_subscription: Cell::new(None),
            preedit: Preedit::default(),
            keymap: if load_saved {
                OnceCell::new()
            } else {
                OnceCell::from(keymap)
            },
            pending_profile: RefCell::new(None),
            host: RefCell::new(None),
            timer: RefCell::new(None),
            manual: RefCell::new(None),
            protected: Cell::new(false),
            target_root: RefCell::new(None),
            target_noted: Cell::new(false),
            routes: RefCell::new(Default::default()),
            registration: RefCell::new(None),
            next_registration: Cell::new(0),
        });
        let source: ITfSource = manager.cast()?;
        let document_sink: ITfThreadMgrEventSink = DocumentSink {
            _module: ModuleRef::new(),
            activation: Rc::downgrade(&activation),
        }
        .into();
        let identity: IUnknown = document_sink.cast()?;
        let cookie = unsafe { source.AdviseSink(&ITfThreadMgrEventSink::IID, &identity)? };
        activation.document_subscription.set(Some(cookie));
        *self.activation.try_borrow_mut().map_err(|_| E_UNEXPECTED)? = Some(activation.clone());
        let sink: ITfKeyEventSink = KeySink {
            _module: ModuleRef::new(),
            activation: Rc::downgrade(&activation),
        }
        .into();
        let registered = unsafe {
            activation
                .keystroke_manager
                .AdviseKeyEventSink(client_id, &sink, true)
        };
        if let Err(error) = registered {
            let mut current = self.activation.try_borrow_mut().map_err(|_| E_UNEXPECTED)?;
            if current
                .as_ref()
                .is_some_and(|current| Rc::ptr_eq(current, &activation))
            {
                *current = None;
            }
            drop(current);
            let _ = activation.unadvise();
            return Err(error);
        }
        activation.advised.set(true);
        if !self
            .activation
            .try_borrow()
            .map_err(|_| E_UNEXPECTED)?
            .as_ref()
            .is_some_and(|current| Rc::ptr_eq(current, &activation))
        {
            let _ = activation.unadvise();
            return Err(E_FAIL.into());
        }
        activation.active.set(true);
        crate::diagnostics::trace!("DIY IME Stage B: TSF service activated");
        activation
            .manual
            .replace(ManualProtection::open(manager, &activation).ok());
        let blocked = activation.manually_blocked();
        activation.protected.set(blocked);
        if let Some(host) = host {
            crate::diagnostics::trace!("DIY IME Stage B: Host configuration paths located");
            if let Some(timer) = Timer::open(&activation, host.observation()) {
                if load_saved {
                    if let Ok(loader) = PendingProfile::start(host) {
                        activation.pending_profile.replace(Some(loader));
                    } else {
                        crate::diagnostics::trace!("DIY IME: saved profile reader unavailable");
                    }
                } else {
                    activation.host.replace(Some(Bridge::new(host, blocked)));
                }
                activation.timer.replace(Some(timer));
                // AdviseKeyEventSink can report foreground focus before the
                // bridge exists. Saved profiles already wake on load completion.
                if activation.foreground.get()
                    && let Some(host) = activation.host.borrow().as_ref()
                {
                    host.wake_for_prewarm();
                }
                crate::diagnostics::trace!("DIY IME Stage B: Host polling timer ready");
            } else {
                crate::diagnostics::trace!("DIY IME Stage B: Host polling timer unavailable");
            }
        } else {
            crate::diagnostics::trace!("DIY IME Stage B: Host configuration discovery failed");
        }
        Ok(())
    }

    fn Deactivate(&self) -> Result<()> {
        self.deactivate()
    }
}

#[implement(ITfKeyEventSink)]
struct KeySink {
    _module: ModuleRef,
    activation: Weak<Activation>,
}

impl ITfKeyEventSink_Impl for KeySink_Impl {
    fn OnSetFocus(&self, foreground: BOOL) -> Result<()> {
        if let Some(activation) = self.activation.upgrade() {
            let was_foreground = activation.foreground.replace(foreground.as_bool());
            if foreground.as_bool() {
                if !was_foreground
                    && let Ok(host) = activation.host.try_borrow()
                    && let Some(host) = host.as_ref()
                {
                    host.wake_for_prewarm();
                }
            } else {
                crate::diagnostics::trace!("DIY IME Stage B: TSF key sink lost foreground");
                // 登録窓（#420）が前に出たときは Host を止めない。止めると「登録」で保存できない。
                if !activation.registering() {
                    activation.suspend_host();
                }
                activation.preedit.invalidate(None, activation.client_id);
            }
        }
        Ok(())
    }

    fn OnTestKeyDown(
        &self,
        context: Option<&ITfContext>,
        key: WPARAM,
        message: LPARAM,
    ) -> Result<BOOL> {
        Ok(context
            .zip(self.activation.upgrade())
            .is_some_and(|(context, activation)| {
                if is_register_shortcut(key) {
                    return !activation.manually_blocked() && activation.can_register(context);
                }
                key_from_message(key, message).is_some_and(|key| {
                    !activation.manually_blocked()
                        && activation.preedit.key(&activation, context, key, false)
                })
            })
            .into())
    }

    fn OnTestKeyUp(&self, _: Option<&ITfContext>, _: WPARAM, _: LPARAM) -> Result<BOOL> {
        Ok(false.into())
    }

    fn OnKeyDown(
        &self,
        context: Option<&ITfContext>,
        key: WPARAM,
        message: LPARAM,
    ) -> Result<BOOL> {
        Ok(context
            .zip(self.activation.upgrade())
            .is_some_and(|(context, activation)| {
                if is_register_shortcut(key) {
                    if activation.manually_blocked() {
                        activation.protect();
                        return false;
                    }
                    return activation.begin_registration(context);
                }
                key_from_message(key, message).is_some_and(|key| {
                    if activation.manually_blocked() {
                        activation.protect();
                        false
                    } else {
                        activation.preedit.key(&activation, context, key, true)
                    }
                })
            })
            .into())
    }

    fn OnKeyUp(&self, _: Option<&ITfContext>, _: WPARAM, _: LPARAM) -> Result<BOOL> {
        Ok(false.into())
    }

    fn OnPreservedKey(&self, _: Option<&ITfContext>, _: *const GUID) -> Result<BOOL> {
        Ok(false.into())
    }
}

impl ITfDisplayAttributeProvider_Impl for TextService_Impl {
    fn EnumDisplayAttributeInfo(&self) -> Result<IEnumTfDisplayAttributeInfo> {
        Ok(display::attributes(false))
    }

    fn GetDisplayAttributeInfo(&self, guid: *const GUID) -> Result<ITfDisplayAttributeInfo> {
        display::attribute(guid)
    }
}

#[implement(ITfThreadMgrEventSink)]
struct DocumentSink {
    _module: ModuleRef,
    activation: Weak<Activation>,
}

impl DocumentSink_Impl {
    fn refresh(&self) {
        if let Some(activation) = self.activation.upgrade() {
            let current = unsafe {
                activation
                    .thread_manager
                    .GetFocus()
                    .and_then(|doc| doc.GetTop())
                    .ok()
            };
            activation.observe_context(current.as_ref());
        }
    }
}

impl ITfThreadMgrEventSink_Impl for DocumentSink_Impl {
    fn OnInitDocumentMgr(&self, _: Option<&ITfDocumentMgr>) -> Result<()> {
        Ok(())
    }

    fn OnUninitDocumentMgr(&self, _: Option<&ITfDocumentMgr>) -> Result<()> {
        self.refresh();
        Ok(())
    }

    fn OnSetFocus(
        &self,
        current: Option<&ITfDocumentMgr>,
        _: Option<&ITfDocumentMgr>,
    ) -> Result<()> {
        if let Some(activation) = self.activation.upgrade() {
            let context = current.and_then(|doc| unsafe { doc.GetTop().ok() });
            if !activation.preedit.matches(context.as_ref()) {
                crate::diagnostics::trace!("DIY IME Stage B: TSF document focus changed");
            }
            activation.observe_context(context.as_ref());
        }
        Ok(())
    }

    fn OnPushContext(&self, _: Option<&ITfContext>) -> Result<()> {
        self.refresh();
        Ok(())
    }

    fn OnPopContext(&self, context: Option<&ITfContext>) -> Result<()> {
        if let Some(activation) = self.activation.upgrade() {
            let current = unsafe {
                activation
                    .thread_manager
                    .GetFocus()
                    .and_then(|doc| doc.GetTop())
                    .ok()
            };
            activation
                .observe_context(current.as_ref().filter(|current| Some(*current) != context));
        }
        Ok(())
    }
}
