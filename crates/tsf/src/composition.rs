use std::{
    cell::{Cell, RefCell},
    mem::ManuallyDrop,
    rc::{Rc, Weak},
};

use diy_ime2_ime_host::{
    DocumentStamp,
    learning::{CandidateOffer, CommitEvent},
    ui::{Segment, View, describe},
};
use diy_ime2_runtime::graph::ImeOutputUi;
use windows::Win32::{
    Foundation::{BOOL, E_FAIL, HWND, RECT},
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
    UI::TextServices::{
        CLSID_TF_CategoryMgr, GUID_PROP_ATTRIBUTE, GUID_PROP_INPUTSCOPE, ITfCategoryMgr,
        ITfComposition, ITfCompositionSink, ITfCompositionSink_Impl, ITfContext,
        ITfContextComposition, ITfDocumentMgr, ITfEditRecord, ITfEditSession, ITfEditSession_Impl,
        ITfRange, ITfSource, ITfTextEditSink, ITfTextEditSink_Impl, TF_AE_END, TF_ANCHOR_END,
        TF_ANCHOR_START, TF_CONTEXT_EDIT_CONTEXT_FLAGS, TF_E_LOCKED, TF_E_SYNCHRONOUS, TF_ES_READ,
        TF_ES_READWRITE, TF_ES_SYNC, TF_GTP_INCL_TEXT, TF_SELECTION, TF_SELECTIONSTYLE,
    },
};
use windows_core::{Interface, Result, VARIANT, implement};

use crate::{
    ModuleRef,
    candidates::CandidateUi,
    diagnostics::trace,
    display::PREEDIT_ATTRIBUTE,
    document::{editable_selection, is_utf16_boundary},
    host::{Bridge, Preview, Purpose},
    keymap::{Action, Command, Context, Key},
    render::UiWindow,
    service::Activation,
};

const MAX_PREEDIT: usize = 4096;

#[derive(Default)]
pub(crate) struct Preedit {
    current: RefCell<Option<Rc<Owned>>>,
    pending_cleanup: RefCell<Option<Rc<Owned>>>,
    generation: Cell<u64>,
    revision: Cell<u64>,
    busy: Cell<bool>,
    uncertain: Cell<bool>,
    display_atom: Cell<Option<u32>>,
    pending_finalize: Cell<Option<DocumentStamp>>,
    pending_preview: RefCell<Option<Preview>>,
}

struct Owned {
    context: ITfContext,
    composition: ITfComposition,
    original: Vec<u16>,
    text: RefCell<String>,
    displayed: RefCell<String>,
    display_only: Cell<bool>,
    validity: Rc<Validity>,
    _watch: EditWatch,
    candidates: Rc<CandidateSlot>,
    /// 文節ツリー表示のポップアップ（#307）。入力中の表示と一緒に更新し、
    /// 変換・確定・入力の終了で閉じる。
    tree: RefCell<Option<UiWindow>>,
    /// 組成を始めたときに入力先アプリで決めた枝の表（#412、#471）。組成の間は変えない。
    routes: Option<diy_ime2_ime_host::RouteTable>,
    /// 開いている候補一覧の学習用の情報（#414）。一覧を開くたびに置き換え、確定で一度だけ使う。
    offer: RefCell<Option<CandidateOffer>>,
    /// 今の入力を変換したときの読み（#420 の単語登録）。入力が変わったら捨てる。
    reading: RefCell<Option<String>>,
}

/// 単語登録の窓を閉じたあと、元の文書で元の入力を戻すための情報（#420）。
pub(crate) struct Restart {
    /// 元の入力（Host へ送る前の文字）。
    pub(crate) text: String,
    /// 入力を始めた位置。カーソルがここにあるときだけ戻す。
    pub(crate) anchor: ITfRange,
}

#[derive(Default)]
struct Validity {
    ended: Cell<bool>,
    modified: Cell<bool>,
    own_edit: Cell<bool>,
    owner: RefCell<Weak<Owned>>,
}

impl Validity {
    fn owned(&self) -> bool {
        !self.ended.get() && !self.modified.get()
    }
}

#[implement(ITfCompositionSink, ITfTextEditSink)]
struct Observer {
    _module: ModuleRef,
    // Weak: Windows keeps this sink when the owner refuses composition (#516),
    // so it must not keep the thread manager alive.
    activation: Weak<Activation>,
    validity: Rc<Validity>,
    candidates: Weak<CandidateSlot>,
}

impl Observer_Impl {
    fn close_candidates(&self) {
        if let Some(slot) = self.candidates.upgrade() {
            close_candidates(&slot);
        }
    }
}

impl ITfCompositionSink_Impl for Observer_Impl {
    fn OnCompositionTerminated(
        &self,
        cookie: u32,
        composition: Option<&ITfComposition>,
    ) -> Result<()> {
        trace!("DIY IME Stage B: TSF terminated composition");
        let owner = self.validity.owner.borrow().upgrade();
        // The notification supplies the edit lock for this composition only.
        // TSF may terminate composition before sending the focus-change event;
        // a focus change cancels the preedit as before. Otherwise the
        // application ended the composition in its own document, so the text
        // now belongs to it (#455): keep the typed text as it is, like the
        // standard Windows IME, and only remove this IME's underline from the
        // exact range it still verifies. Nothing is committed to the Host.
        if let Some(owner) = owner
            && composition == Some(&owner.composition)
            && self.validity.owned()
            && !self.validity.own_edit.replace(true)
        {
            let focused = unsafe {
                use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
                use windows::Win32::UI::WindowsAndMessaging::{
                    GetForegroundWindow, GetWindowThreadProcessId, IsChild,
                };
                // Windows moves the foreground and the keyboard focus before
                // TSF moves its own, and an application may end composition
                // when it is deactivated, so a focus change is visible here.
                let mut process = 0;
                GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut process));
                let foreground = process == std::process::id();
                let window = owner
                    .context
                    .GetActiveView()
                    .and_then(|view| view.GetWnd())
                    .ok()
                    .filter(|window| !window.is_invalid());
                let keyboard = GetFocus();
                foreground
                    && owner
                        .context
                        .GetDocumentMgr()
                        .ok()
                        .zip(
                            self.activation
                                .upgrade()
                                .and_then(|activation| activation.thread_manager.GetFocus().ok()),
                        )
                        .is_some_and(|(document, focus)| document == focus)
                    && window.is_none_or(|window| {
                        keyboard == window || IsChild(window, keyboard).as_bool()
                    })
            };
            let _ = if focused {
                owner.release_to_application(cookie)
            } else {
                owner.restore_original(cookie)
            };
            self.validity.own_edit.set(false);
        }
        self.validity.ended.set(true);

        self.close_candidates();
        Ok(())
    }
}

impl ITfTextEditSink_Impl for Observer_Impl {
    fn OnEndEdit(
        &self,
        _: Option<&ITfContext>,
        _: u32,
        record: Option<&ITfEditRecord>,
    ) -> Result<()> {
        if !self.validity.own_edit.get() && record.is_none_or(has_document_change) {
            trace!("DIY IME Stage B: external edit invalidated composition");
            self.validity.modified.set(true);
            self.close_candidates();
        }
        Ok(())
    }
}

fn has_document_change(record: &ITfEditRecord) -> bool {
    let change = (|| unsafe {
        if record.GetSelectionStatus()?.as_bool() {
            return Ok::<_, windows_core::Error>(true);
        }
        let updates =
            record.GetTextAndPropertyUpdates(TF_GTP_INCL_TEXT, &[&GUID_PROP_INPUTSCOPE])?;
        let mut ranges = [None];
        let mut count = 0;
        updates.Next(&mut ranges, &mut count)?;
        Ok(count != 0)
    })();
    change.unwrap_or(true)
}

type CandidateSlot = RefCell<Option<Rc<CandidateUi>>>;

fn close_candidates(slot: &CandidateSlot) {
    if let Some(ui) = slot.take() {
        ui.close();
    }
}

#[derive(Clone, Copy)]
enum CandidateUpdate {
    Close,
    RefreshPreedit,
    Select(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostAction {
    Convert,
    Finalize,
    FinalizePending,
    /// Conversion is unavailable; keep the key from ending the composition.
    WaitForHost,
}

impl HostAction {
    fn select(
        action: Action,
        host_accepts_request: bool,
        showing_candidates: bool,
        finalize_pending: bool,
    ) -> Option<Self> {
        match action {
            Action::Convert if host_accepts_request => Some(Self::Convert),
            // An unhandled key would reach the application, which may then
            // terminate the composition and discard the typed text.
            Action::Convert => Some(Self::WaitForHost),
            Action::Commit if finalize_pending => Some(Self::FinalizePending),
            Action::Commit if !showing_candidates && host_accepts_request => Some(Self::Finalize),
            _ => None,
        }
    }
}

struct CandidateAnchor {
    document: ITfDocumentMgr,
    owner: HWND,
    rectangle: Option<RECT>,
}

struct EditWatch {
    source: ITfSource,
    cookie: u32,
}

impl Drop for EditWatch {
    fn drop(&mut self) {
        let _ = unsafe { self.source.UnadviseSink(self.cookie) };
    }
}

struct Busy<'a>(&'a Cell<bool>);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

impl Preedit {
    fn display_atom(&self) -> Result<u32> {
        if let Some(atom) = self.display_atom.get() {
            return Ok(atom);
        }
        let categories: ITfCategoryMgr =
            unsafe { CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)? };
        let atom = unsafe { categories.RegisterGUID(&PREEDIT_ATTRIBUTE)? };
        self.display_atom.set(Some(atom));
        Ok(atom)
    }
    pub(crate) fn matches(&self, context: Option<&ITfContext>) -> bool {
        self.current
            .borrow()
            .as_ref()
            .is_some_and(|owned| Some(&owned.context) == context && owned.validity.owned())
    }

    fn stamp(&self) -> DocumentStamp {
        let generation = self.generation.get();
        let revision = self.revision.get();
        DocumentStamp {
            focus: generation,
            context: generation,
            revision,
            selection: revision,
        }
    }

    pub(crate) fn invalidate(&self, keep_context: Option<&ITfContext>, client: u32) {
        let owned = self.current.borrow().clone();
        if let Some(owned) = owned.as_ref()
            && keep_context == Some(&owned.context)
        {
            return;
        }
        self.generation.set(self.generation.get().saturating_add(1));
        self.uncertain.set(false);
        self.current.replace(None);
        self.pending_finalize.set(None);
        self.discard_preview();
        if let Some(owned) = owned.as_ref() {
            trace!("DIY IME Stage B: service invalidated composition");
            close_candidates(&owned.candidates);
        }
        if let Some(owned) = owned
            && !owned.validity.ended.get()
        {
            if self.busy.replace(true) {
                self.pending_cleanup.replace(Some(owned));
            } else {
                let _busy = Busy(&self.busy);
                Self::cleanup(owned, client);
            }
        }
    }

    fn cleanup(owned: Rc<Owned>, client: u32) {
        if !owned.validity.ended.get() {
            let armed = Rc::new(Cell::new(true));
            let session: ITfEditSession = Cleanup {
                _module: ModuleRef::new(),
                owned: owned.clone(),
                armed: armed.clone(),
            }
            .into();
            // A deferred write is unsafe once ordinary processing has resumed.
            let _ = unsafe {
                owned.context.RequestEditSession(
                    client,
                    &session,
                    TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READWRITE.0),
                )
            };
            armed.set(false);
        }
    }

    pub(crate) fn key(
        &self,
        activation: &Rc<Activation>,
        context: &ITfContext,
        key: Key,
        apply: bool,
    ) -> bool {
        self.check_edit(activation, context, Some(key), None, apply)
            .unwrap_or(false)
    }

    /// 単語登録に使える今の入力（#420）：元の入力と、それを変換したときの読み。
    /// 変換していない・読みがつながっていない構成・入力が変わったあとでは None。
    pub(crate) fn registration_source(&self, context: &ITfContext) -> Option<(String, String)> {
        let owned = self.current.borrow().clone()?;
        if owned.context != *context || !owned.validity.owned() || self.uncertain.get() {
            return None;
        }
        let text = owned.text.borrow().clone();
        let reading = owned.reading.borrow().clone()?;
        (!text.is_empty()).then_some((text, reading))
    }

    /// 変換の読みを今の入力に結び付ける（#420）。候補がなかった変換でも、読みがあれば単語登録できる。
    /// 変換を頼んだあとに入力が変わっていれば使わない。
    pub(crate) fn accept_reading(&self, stamp: DocumentStamp, reading: String) {
        if stamp != self.stamp() {
            return;
        }
        if let Some(owned) = self.current.borrow().as_ref()
            && owned.validity.owned()
        {
            owned.reading.replace(Some(reading));
        }
    }

    /// 今の入力の始まりの位置（#420）。登録の窓を開く前に控え、戻ったときにカーソルと比べる。
    pub(crate) fn input_anchor(&self, activation: &Rc<Activation>) -> Option<ITfRange> {
        let owned = self.current.borrow().clone()?;
        let found = Rc::new(RefCell::new(None));
        let session: ITfEditSession = AnchorSession {
            _module: ModuleRef::new(),
            owned: owned.clone(),
            found: found.clone(),
        }
        .into();
        let _ = unsafe {
            owned.context.RequestEditSession(
                activation.client_id,
                &session,
                TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READ.0),
            )
        };
        found.take()
    }

    /// 単語登録の窓を閉じたあと、元の文書の元の位置に元の入力を戻す（#420）。`convert` なら
    /// 続けて変換する（登録した語が候補に出る）。カーソルが動いていた・別の入力があるときは何もしない。
    pub(crate) fn restart(
        &self,
        activation: &Rc<Activation>,
        context: &ITfContext,
        restart: Restart,
        convert: bool,
    ) -> bool {
        if self.current.borrow().is_some() {
            return false;
        }
        let generation = self.generation.get();
        if self.check_edit(activation, context, None, Some(restart), true) != Some(true) {
            return false;
        }
        if convert
            && self.generation.get() == generation
            && let Some(owned) = self.current.borrow().as_ref()
            && owned.validity.owned()
            && let Ok(mut host) = activation.host.try_borrow_mut()
            && let Some(host) = host.as_mut()
        {
            self.discard_preview();
            self.pending_finalize.set(None);
            host.select_routes(owned.routes.clone());
            host.convert(self.stamp(), owned.text.borrow().clone(), false);
        }
        true
    }

    fn check_edit(
        &self,
        activation: &Rc<Activation>,
        context: &ITfContext,
        key: Option<Key>,
        restart: Option<Restart>,
        apply: bool,
    ) -> Option<bool> {
        let generation = self.generation.get();
        let converting = key == Some(Key::Space);
        if generation == u64::MAX || self.uncertain.get() || !activation.owns_focus(context) {
            if converting {
                trace!("DIY IME Stage B: Space rejected before edit session");
            }
            return Some(false);
        }
        if self.busy.replace(true) {
            return None;
        }
        let _busy = Busy(&self.busy);
        let completed = Rc::new(Cell::new(None));
        let host_action = Rc::new(Cell::new(None));
        let candidate_update = Rc::new(Cell::new(None));
        let own_edit = Rc::new(RefCell::new(None::<Rc<Validity>>));
        let committed = Rc::new(RefCell::new(None));
        let showing_candidates = self.showing_candidates();
        let keymap = activation.keymap.get()?;
        let command = key.and_then(|key| keymap.command(key, showing_candidates));
        let reading_host_input = (command == Some(Command::Convert)
            || (command == Some(Command::Commit) && !showing_candidates))
            && activation
                .host
                .try_borrow()
                .is_ok_and(|host| host.as_ref().is_some_and(Bridge::accepts_request));
        let writable = apply && !reading_host_input;
        let session: ITfEditSession = Session {
            _module: ModuleRef::new(),
            activation: activation.clone(),
            context: context.clone(),
            generation,
            key,
            restart,
            apply,
            writable,
            completed: completed.clone(),
            host_action: host_action.clone(),
            candidate_update: candidate_update.clone(),
            own_edit: own_edit.clone(),
            committed: committed.clone(),
        }
        .into();
        let access = if writable {
            TF_ES_READWRITE
        } else {
            TF_ES_READ
        };
        let _ = unsafe {
            context.RequestEditSession(
                activation.client_id,
                &session,
                TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | access.0),
            )
        };
        if let Some(validity) = own_edit.take() {
            validity.own_edit.set(false);
        }
        let handled = completed.replace(Some(false));
        if converting && handled.is_none() {
            trace!("DIY IME Stage B: Space edit session did not run");
        }
        if let Some(owned) = self.pending_cleanup.take() {
            Self::cleanup(owned, activation.client_id);
        }
        // 文書で確かめた確定だけを、保護されていない入力から1回だけ渡す（#414）。
        if let Some(event) = committed.take()
            && apply
            && handled == Some(true)
            && !activation.is_protected()
            && self.generation.get() == generation
            && let Ok(mut host) = activation.host.try_borrow_mut()
            && let Some(host) = host.as_mut()
        {
            host.record_commit(event);
        }
        if apply && handled == Some(true) {
            if matches!(host_action.get(), Some(HostAction::FinalizePending)) {
                return handled;
            }
            if matches!(host_action.get(), Some(HostAction::WaitForHost)) {
                if let Ok(mut host) = activation.host.try_borrow_mut()
                    && let Some(host) = host.as_mut()
                {
                    // 準備中に押された変換は、今の入力のまま預ける（#479）。
                    match self.current.borrow().as_ref() {
                        Some(owned)
                            if self.generation.get() == generation && owned.validity.owned() =>
                        {
                            self.discard_preview();
                            self.pending_finalize.set(None);
                            host.select_routes(owned.routes.clone());
                            host.hold_conversion(self.stamp(), owned.text.borrow().clone());
                        }
                        _ => host.retry_startup(),
                    }
                }
                return handled;
            }
            if let Some(action) = host_action.get() {
                if self.generation.get() == generation
                    && let Some(owned) = self.current.borrow().as_ref()
                    && owned.validity.owned()
                    && let Ok(mut host) = activation.host.try_borrow_mut()
                    && let Some(host) = host.as_mut()
                {
                    let stamp = self.stamp();
                    let finalize = matches!(action, HostAction::Finalize);
                    self.discard_preview();
                    self.pending_finalize.set(finalize.then_some(stamp));
                    if converting {
                        trace!("DIY IME Stage B: Space submitted conversion to Host bridge");
                    }
                    host.select_routes(owned.routes.clone());
                    host.convert(stamp, owned.text.borrow().clone(), finalize);
                }
            } else {
                self.revision.set(self.revision.get().saturating_add(1));
                self.pending_finalize.set(None);
                activation.cancel_host();
                let owned = self.current.borrow().clone();
                if let Some(owned) = owned {
                    match candidate_update.get() {
                        Some(CandidateUpdate::Select(index)) => {
                            let candidates = owned.candidates.borrow().clone();
                            if let Some(candidates) = candidates {
                                candidates.select(index);
                            }
                        }
                        Some(CandidateUpdate::Close) => close_candidates(&owned.candidates),
                        Some(CandidateUpdate::RefreshPreedit) => {
                            close_candidates(&owned.candidates);
                            if self.generation.get() == generation
                                && owned.validity.owned()
                                && let Ok(mut host) = activation.host.try_borrow_mut()
                                && let Some(host) = host.as_mut()
                            {
                                host.select_routes(owned.routes.clone());
                                host.refresh_preedit(self.stamp(), &owned.text.borrow());
                            }
                        }
                        None => {}
                    }
                }
            }
        }
        handled
    }

    pub(crate) fn finish_host_request(&self) {
        if self.pending_preview.borrow().is_none() {
            self.pending_finalize.set(None);
        }
    }

    pub(crate) fn discard_preview(&self) {
        self.pending_preview.take();
    }

    pub(crate) fn has_composition(&self) -> bool {
        self.current.borrow().is_some()
    }

    pub(crate) fn showing_candidates(&self) -> bool {
        self.current
            .borrow()
            .as_ref()
            .is_some_and(|owned| owned.candidates.borrow().is_some())
    }

    pub(crate) fn can_deliver(&self, activation: &Rc<Activation>) -> Option<bool> {
        let owned = self.current.borrow().clone();
        let Some(owned) = owned.filter(|owned| owned.validity.owned()) else {
            return Some(false);
        };
        // Verify the editable composition without requiring any physical key
        // to be bound to a command in the current profile.
        self.check_edit(activation, &owned.context, None, None, false)
    }

    pub(crate) fn apply_host_preview(&self, activation: &Rc<Activation>, preview: Option<Preview>) {
        let pending = self.pending_preview.take();
        if let Some(preview) = preview {
            self.preview(activation, preview, true);
        } else if let Some(preview) = pending {
            self.preview(activation, preview, false);
        }
    }

    fn preview(&self, activation: &Rc<Activation>, preview: Preview, can_retry: bool) {
        if preview.purpose != Purpose::Finalize && preview.text.is_empty() {
            // A collapsed range may terminate composition in the receiving text store.
            // Preserve the raw surface until zero-width ownership has been verified.
            trace!("DIY IME Stage B: empty candidate preview left preedit intact");
            return;
        }
        if preview.stamp != self.stamp()
            || self.revision.get() == u64::MAX
            || self.uncertain.get()
            || preview.text.encode_utf16().count() > MAX_PREEDIT
            || self.busy.replace(true)
        {
            return;
        }
        let _busy = Busy(&self.busy);
        let owned = self.current.borrow().clone();
        let Some(owned) = owned else { return };
        if preview.purpose != Purpose::Preedit {
            owned.tree.take();
        }
        let tree = (preview.purpose == Purpose::Preedit && preview.ui == ImeOutputUi::SegmentTree)
            .then_some(preview.segments.as_deref())
            .flatten()
            .filter(|segments| !segments.is_empty());
        if preview.purpose == Purpose::Preedit && *owned.displayed.borrow() == preview.text {
            // 表示が同じでも文節候補は変わりうる。窓があれば内容だけ更新する。
            if tree.is_none() || owned.tree.borrow().is_some() {
                update_tree(&owned, tree, None);
                return;
            }
        }
        let armed = Rc::new(Cell::new(true));
        let anchor = Rc::new(RefCell::new(None));
        let selected = preview
            .candidates
            .iter()
            .position(|candidate| candidate == &preview.text);
        let session: ITfEditSession = PreviewSession {
            _module: ModuleRef::new(),
            activation: activation.clone(),
            owned: owned.clone(),
            stamp: preview.stamp,
            text: preview.text.clone(),
            purpose: preview.purpose,
            armed: armed.clone(),
            anchor: anchor.clone(),
            want_anchor: tree.is_some() && owned.tree.borrow().is_none(),
        }
        .into();
        let status = unsafe {
            owned.context.RequestEditSession(
                activation.client_id,
                &session,
                TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READWRITE.0),
            )
        };
        let callback_not_run = armed.replace(false);
        owned.validity.own_edit.set(false);
        if let Some(owned) = self.pending_cleanup.take() {
            Self::cleanup(owned, activation.client_id);
        }
        if callback_not_run && temporarily_locked(status) {
            trace!("DIY IME Stage B: Host result edit session temporarily refused");
            if can_retry
                && preview.stamp == self.stamp()
                && owned.validity.owned()
                && !activation.is_protected()
                && activation.owns_focus(&owned.context)
            {
                self.pending_preview.replace(Some(preview));
            }
            return;
        }
        if preview.purpose == Purpose::Preedit {
            if preview.stamp == self.stamp()
                && owned.validity.owned()
                && activation.owns_focus(&owned.context)
            {
                update_tree(&owned, tree, anchor.take());
            }
            return;
        }
        if preview.purpose == Purpose::Convert
            && preview.stamp == self.stamp()
            && owned.validity.owned()
        {
            owned.reading.replace(preview.reading.clone());
        }
        if let (Some(anchor), Some(selected)) = (anchor.take(), selected)
            && preview.stamp == self.stamp()
            && owned.validity.owned()
            && activation.owns_focus(&owned.context)
        {
            let offer = preview.offer;
            close_candidates(&owned.candidates);
            owned.offer.take();
            if let Ok(manager) = activation.ui_manager()
                && let Ok(ui) = CandidateUi::open(
                    preview.ui,
                    manager,
                    anchor.document,
                    preview.candidates,
                    selected,
                    anchor.owner,
                    anchor.rectangle,
                )
                && preview.stamp == self.stamp()
                && owned.validity.owned()
                && activation.owns_focus(&owned.context)
            {
                owned.candidates.replace(Some(Rc::new(ui)));
                owned.offer.replace(offer);
            }
        }
    }
}

/// 文節ツリーの窓を、最新の文節候補で開く・更新する・閉じる。開くには入力位置が要る。
fn update_tree(owned: &Owned, segments: Option<&[Segment]>, anchor: Option<CandidateAnchor>) {
    let Some(description) =
        segments.and_then(|segments| describe(ImeOutputUi::SegmentTree, &View::Segments(segments)))
    else {
        owned.tree.take();
        return;
    };
    if owned.tree.borrow().is_none() {
        let Some(anchor) = anchor else { return };
        match UiWindow::open(anchor.owner, anchor.rectangle) {
            Ok(window) => {
                owned.tree.replace(Some(window));
            }
            Err(_) => return,
        }
    }
    if let Some(window) = owned.tree.borrow().as_ref()
        && window.show(&description).is_err()
    {
        window.hide();
    }
}

fn temporarily_locked(result: Result<windows_core::HRESULT>) -> bool {
    let status = result.unwrap_or_else(|error| error.code());
    matches!(status, TF_E_LOCKED | TF_E_SYNCHRONOUS)
}

#[implement(ITfEditSession)]
struct Session {
    _module: ModuleRef,
    activation: Rc<Activation>,
    context: ITfContext,
    generation: u64,
    key: Option<Key>,
    /// 単語登録のあとで元の入力を戻す（#420）。`key` は None。
    restart: Option<Restart>,
    apply: bool,
    writable: bool,
    completed: Rc<Cell<Option<bool>>>,
    host_action: Rc<Cell<Option<HostAction>>>,
    candidate_update: Rc<Cell<Option<CandidateUpdate>>>,
    own_edit: Rc<RefCell<Option<Rc<Validity>>>>,
    /// 候補一覧からの確定が文書で確かめられたときの確定イベント（#414）。
    committed: Rc<RefCell<Option<CommitEvent>>>,
}

impl Session_Impl {
    fn current(&self) -> bool {
        let preedit = &self.activation.preedit;
        preedit.generation.get() == self.generation
            && !preedit.uncertain.get()
            && !self.activation.manually_blocked()
            && self.activation.owns_focus(&self.context)
            && preedit.generation.get() == self.generation
    }

    fn inspect(&self, cookie: u32) -> Option<(ITfRange, Option<Rc<Owned>>, String)> {
        if !self.current() {
            if self.key == Some(Key::Space) {
                trace!("DIY IME Stage B: Space lost current document");
            }
            return None;
        }
        let Some(selection) = editable_selection(&self.context, cookie) else {
            trace!("DIY IME Stage B: input field rejected by protection checks");
            if self.apply {
                self.activation.protect();
            }
            return None;
        };
        if self.apply && !self.activation.allow_ordinary_input() {
            return None;
        }
        let owned = self.activation.preedit.current.borrow().clone();
        let raw = match owned.as_ref() {
            Some(owned) if owned.context == self.context && owned.validity.owned() => {
                let Some(range) = owned.verified_range(cookie) else {
                    if self.key == Some(Key::Space) {
                        trace!("DIY IME Stage B: Space could not verify composition range");
                    }
                    return None;
                };
                if !unsafe { selection.IsEmpty(cookie).ok()?.as_bool() }
                    || unsafe { selection.CompareStart(cookie, &range, TF_ANCHOR_END).ok()? } != 0
                {
                    if self.key == Some(Key::Space) {
                        trace!("DIY IME Stage B: Space found selection outside composition end");
                    }
                    return None;
                }
                owned.text.borrow().clone()
            }
            Some(owned) if !owned.validity.ended.get() => {
                if self.key == Some(Key::Space) {
                    trace!("DIY IME Stage B: Space found invalidated composition");
                }
                if self.apply {
                    self.activation.cancel_host();
                    self.activation
                        .preedit
                        .invalidate(None, self.activation.client_id);
                }
                return None;
            }
            _ if valid_boundaries(&selection, cookie) => String::new(),
            _ => return None,
        };
        self.current().then_some((selection, owned, raw))
    }
}

impl ITfEditSession_Impl for Session_Impl {
    fn DoEditSession(&self, cookie: u32) -> Result<()> {
        if self.completed.replace(Some(false)).is_some() {
            return Ok(());
        }
        let preedit = &self.activation.preedit;
        let Some((selection, owned, mut raw)) = self.inspect(cookie) else {
            return Ok(());
        };
        if self.key.is_none() && self.restart.is_none() {
            self.completed.set(Some(
                owned.as_ref().is_some_and(|owned| owned.validity.owned()) && !raw.is_empty(),
            ));
            return Ok(());
        }
        let key = self.key;
        let owned = owned.filter(|owned| !owned.validity.ended.get());
        let candidates = owned
            .as_ref()
            .and_then(|owned| owned.candidates.borrow().clone());
        let mut candidate_update = CandidateUpdate::Close;
        let mut selected_surface = None;
        let mut committing = false;
        let host_accepts_request = self
            .activation
            .host
            .try_borrow()
            .is_ok_and(|host| host.as_ref().is_some_and(Bridge::accepts_request));
        let action = match key {
            Some(key) => self.activation.keymap.get().and_then(|keymap| {
                keymap.action(
                    key,
                    Context {
                        editable: true,
                        preedit: &raw,
                        selecting_candidate: candidates.is_some(),
                    },
                )
            }),
            None => Some(Action::Restart),
        };
        if key == Some(Key::Space) {
            if raw.is_empty() {
                trace!("DIY IME Stage B: Space found no owned preedit");
            } else if !host_accepts_request && matches!(action, Some(Action::Convert)) {
                trace!("DIY IME Stage B: Space found preedit but Host unavailable");
            }
        }
        if let Some(host_action) = action.and_then(|action| {
            HostAction::select(
                action,
                host_accepts_request,
                candidates.is_some(),
                preedit.pending_finalize.get() == Some(preedit.stamp()),
            )
        }) {
            self.completed.set(Some(true));
            if self.apply {
                self.host_action.set(Some(host_action));
            }
            return Ok(());
        }
        match action {
            Some(Action::Append(character)) if raw.len() < MAX_PREEDIT => {
                raw.push(character);
                candidate_update = CandidateUpdate::RefreshPreedit;
            }
            Some(Action::ReplaceWithPrefix(prefix)) => {
                raw.truncate(prefix);
                candidate_update = CandidateUpdate::RefreshPreedit;
            }
            Some(Action::Cancel) => raw.clear(),
            Some(Action::ReturnToPreedit) => {}
            Some(Action::NextCandidate | Action::PreviousCandidate) => {
                let candidates = candidates.as_ref().ok_or(E_FAIL)?;
                let (index, text) = candidates.next(action == Some(Action::NextCandidate));
                candidate_update = CandidateUpdate::Select(index);
                selected_surface = Some(text);
            }
            Some(Action::Commit) => committing = true,
            Some(Action::Restart) => {
                // 入力がなく、カーソルが入力を始めた位置にあるときだけ、元の入力を戻す。
                let Some(restart) = self.restart.as_ref() else {
                    return Ok(());
                };
                if owned.is_some()
                    || !raw.is_empty()
                    || !unsafe { selection.IsEmpty(cookie)?.as_bool() }
                    || unsafe { selection.CompareStart(cookie, &restart.anchor, TF_ANCHOR_START)? }
                        != 0
                    || restart.text.len() > MAX_PREEDIT
                {
                    return Ok(());
                }
                raw = restart.text.clone();
                candidate_update = CandidateUpdate::RefreshPreedit;
            }
            _ => return Ok(()),
        }
        if !self.apply {
            self.completed.set(Some(true));
            return Ok(());
        }
        if !self.writable {
            return Ok(());
        }
        let property = unsafe { self.context.GetProperty(&GUID_PROP_ATTRIBUTE)? };
        let atom = preedit.display_atom()?;
        if !self.current()
            || !selection_is_current(&self.context, cookie, &selection)
            || !self.current()
        {
            return Ok(());
        }
        let starting = owned.is_none();
        let owned = match owned {
            Some(owned) => owned,
            None => {
                let original = read_range(&selection, cookie, MAX_PREEDIT).ok_or(E_FAIL)?;
                if String::from_utf16(&original).is_err() {
                    return Ok(());
                }
                if !self.current() {
                    return Ok(());
                }
                let Some(owned) = self.start(cookie, &selection, original)? else {
                    return Ok(());
                };
                trace!("DIY IME Stage B: TSF started composition");
                if !self.current() || !owned.validity.owned() {
                    let _ = unsafe { owned.composition.EndComposition(cookie) };
                    return Ok(());
                }
                preedit.current.replace(Some(owned.clone()));
                self.activation.note_input_target(&self.context);
                owned
            }
        };
        let range = if starting {
            unsafe { owned.composition.GetRange().ok() }
        } else {
            owned.verified_range(cookie)
        };
        let Some(range) = range.filter(|_| {
            self.current()
                && selection_is_current(&self.context, cookie, &selection)
                && self.current()
                && owned.validity.owned()
        }) else {
            if starting {
                let _ = unsafe { owned.composition.EndComposition(cookie) };
                preedit.current.replace(None);
            }
            return Ok(());
        };
        owned.validity.own_edit.set(true);
        self.own_edit.replace(Some(owned.validity.clone()));
        // A failed COM call after this point does not prove that the app made no edit.
        self.completed.set(Some(true));
        let ending = raw.is_empty();
        let displayed = selected_surface.unwrap_or_else(|| raw.clone());
        let text: Vec<u16> = displayed.encode_utf16().collect();
        let replacement = if ending { &owned.original } else { &text };
        // 候補一覧からの確定なら、学習用に選択位置と文書上の文字列を控える（#414）。
        let learning = if committing {
            candidates
                .as_ref()
                .map(|candidates| candidates.selected())
                .zip(owned.offer.take())
        } else {
            None
        };
        let mut committed_text = None;
        let result = (|| unsafe {
            if committing {
                property.Clear(cookie, &range)?;
                if !self.current() || !owned.validity.owned() {
                    return Err(E_FAIL.into());
                }
                // A live display is never the source of a direct commit.
                if owned.display_only.get() && *owned.displayed.borrow() != raw {
                    range.SetText(cookie, 0, &text)?;
                    if !self.current()
                        || !owned.validity.owned()
                        || editable_selection(&self.context, cookie).is_none()
                        || !self.current()
                        || !owned.validity.owned()
                    {
                        return Err(E_FAIL.into());
                    }
                    let actual = owned.composition.GetRange()?;
                    if read_range(&actual, cookie, text.len()).as_deref() != Some(text.as_slice())
                        || !self.current()
                        || !owned.validity.owned()
                    {
                        return Err(E_FAIL.into());
                    }
                    set_selection(&self.context, cookie, actual, true)?;
                    if !self.current() || !owned.validity.owned() {
                        return Err(E_FAIL.into());
                    }
                }
                if learning.is_some() && !owned.display_only.get() {
                    // 確定する直前の、アプリの文書上の文字列。
                    let actual = owned.composition.GetRange()?;
                    committed_text = read_range(&actual, cookie, MAX_PREEDIT + 1)
                        .and_then(|utf16| String::from_utf16(&utf16).ok());
                }
                owned.composition.EndComposition(cookie)?;
                owned.validity.ended.set(true);
                return Ok(());
            }
            range.SetText(cookie, 0, replacement)?;
            if !self.current()
                || !owned.validity.owned()
                || editable_selection(&self.context, cookie).is_none()
                || !self.current()
                || !owned.validity.owned()
            {
                return Err(E_FAIL.into());
            }
            let actual = owned.composition.GetRange()?;
            if read_range(&actual, cookie, replacement.len()).as_deref()
                != Some(replacement.as_slice())
            {
                return Err(E_FAIL.into());
            }
            if !self.current() || !owned.validity.owned() {
                return Err(E_FAIL.into());
            }
            if ending {
                property.Clear(cookie, &actual)?;
                owned.composition.EndComposition(cookie)?;
                owned.validity.ended.set(true);
                set_selection(&self.context, cookie, actual, owned.original.is_empty())
            } else {
                property.SetValue(cookie, &actual, &VARIANT::from(atom as i32))?;
                if !self.current() || !owned.validity.owned() {
                    return Err(E_FAIL.into());
                }
                set_selection(&self.context, cookie, actual, true)
            }
        })();
        if result.is_err() || !self.current() {
            if preedit.generation.get() == self.generation {
                preedit.uncertain.set(true);
            }
            // End our composition if TSF still has it. Do not guess which text was changed.
            if !owned.validity.ended.get() {
                let _ = unsafe { owned.composition.EndComposition(cookie) };
            }
            preedit.current.replace(None);
        } else if ending || committing {
            preedit.current.replace(None);
            if let (Some((selected, offer)), Some(text)) = (learning, committed_text)
                && *owned.displayed.borrow() == text
            {
                self.committed.replace(offer.commit(selected, &text));
            }
        } else {
            owned.displayed.replace(displayed);
            owned.display_only.set(false);
            self.candidate_update.set(Some(candidate_update));
            if *owned.text.borrow() != raw {
                owned.reading.replace(None);
            }
            owned.text.replace(raw);
        }
        result
    }
}

impl Session_Impl {
    fn start(
        &self,
        cookie: u32,
        selection: &ITfRange,
        original: Vec<u16>,
    ) -> Result<Option<Rc<Owned>>> {
        let validity = Rc::new(Validity::default());
        let candidates = Rc::new(RefCell::new(None));
        let sink: ITfCompositionSink = Observer {
            _module: ModuleRef::new(),
            activation: Rc::downgrade(&self.activation),
            validity: validity.clone(),
            candidates: Rc::downgrade(&candidates),
        }
        .into();
        let source: ITfSource = self.context.cast()?;
        let identity: windows_core::IUnknown = sink.cast()?;
        let context: ITfContextComposition = self.context.cast()?;
        if !self.current() {
            return Err(E_FAIL.into());
        }
        // TSF can return success with a null pointer if the owner refuses
        // composition. Keep that separate from a COM error.
        let mut raw_composition = std::ptr::null_mut();
        unsafe {
            (context.vtable().StartComposition)(
                context.as_raw(),
                cookie,
                selection.as_raw(),
                sink.as_raw(),
                &mut raw_composition,
            )
            .ok()?;
        }
        if raw_composition.is_null() {
            trace!("DIY IME Stage B: document did not accept composition");
            return Ok(None);
        }
        let composition = unsafe { ITfComposition::from_raw(raw_composition) };
        let cookie_sink = unsafe { source.AdviseSink(&ITfTextEditSink::IID, &identity) }
            .inspect_err(|_| {
                let _ = unsafe { composition.EndComposition(cookie) };
            })?;

        let owned = Rc::new(Owned {
            context: self.context.clone(),
            composition,
            original,
            text: RefCell::new(String::new()),
            displayed: RefCell::new(String::new()),
            display_only: Cell::new(false),
            validity: validity.clone(),
            _watch: EditWatch {
                source,
                cookie: cookie_sink,
            },
            candidates,
            tree: RefCell::new(None),
            routes: self.activation.routes_for(&self.context),
            offer: RefCell::new(None),
            reading: RefCell::new(None),
        });
        validity.owner.replace(Rc::downgrade(&owned));
        Ok(Some(owned))
    }
}

/// 入力の始まりの位置を控える読み取りだけの編集（#420）。
#[implement(ITfEditSession)]
struct AnchorSession {
    _module: ModuleRef,
    owned: Rc<Owned>,
    found: Rc<RefCell<Option<ITfRange>>>,
}

impl ITfEditSession_Impl for AnchorSession_Impl {
    fn DoEditSession(&self, cookie: u32) -> Result<()> {
        if !self.owned.validity.owned() {
            return Ok(());
        }
        let range = unsafe { self.owned.composition.GetRange()?.Clone()? };
        unsafe { range.Collapse(cookie, TF_ANCHOR_START)? };
        self.found.replace(Some(range));
        Ok(())
    }
}

impl Owned {
    fn restore_original(&self, cookie: u32) -> Result<()> {
        if !self.validity.owned() || editable_selection(&self.context, cookie).is_none() {
            return Ok(());
        }
        let Some(range) = self.verified_range(cookie) else {
            return Ok(());
        };
        unsafe {
            self.context
                .GetProperty(&GUID_PROP_ATTRIBUTE)?
                .Clear(cookie, &range)?;
            if self.validity.owned() {
                range.SetText(cookie, 0, &self.original)?;
            }
        }
        Ok(())
    }

    fn release_to_application(&self, cookie: u32) -> Result<()> {
        let Some(range) = self.verified_range(cookie) else {
            return Ok(());
        };
        unsafe {
            self.context
                .GetProperty(&GUID_PROP_ATTRIBUTE)?
                .Clear(cookie, &range)
        }
    }

    fn verified_range(&self, cookie: u32) -> Option<ITfRange> {
        let range = unsafe { self.composition.GetRange().ok()? };
        if !valid_boundaries(&range, cookie) {
            return None;
        }
        let expected_units = self.displayed.borrow().encode_utf16().count();
        let text = read_range(&range, cookie, expected_units)?;
        (text
            .iter()
            .copied()
            .eq(self.displayed.borrow().encode_utf16())
            && self.validity.owned())
        .then_some(range)
    }
}

fn selection_is_current(context: &ITfContext, cookie: u32, expected: &ITfRange) -> bool {
    editable_selection(context, cookie).is_some_and(|current| unsafe {
        current.CompareStart(cookie, expected, TF_ANCHOR_START) == Ok(0)
            && current.CompareEnd(cookie, expected, TF_ANCHOR_END) == Ok(0)
    })
}

fn valid_boundaries(range: &ITfRange, cookie: u32) -> bool {
    [TF_ANCHOR_START, TF_ANCHOR_END].into_iter().all(|anchor| {
        let Ok(caret) = (unsafe { range.Clone() }) else {
            return false;
        };
        (unsafe { caret.Collapse(cookie, anchor).is_ok() }) && is_utf16_boundary(&caret, cookie)
    })
}

fn read_range(range: &ITfRange, cookie: u32, limit: usize) -> Option<Vec<u16>> {
    // One extra code unit to reject a range longer than the bound.
    let mut units = vec![0; limit + 1];
    let mut count = 0;
    unsafe { range.GetText(cookie, 0, &mut units, &mut count).ok()? };
    if count as usize > limit {
        return None;
    }
    units.truncate(count as usize);
    Some(units)
}

fn set_selection(context: &ITfContext, cookie: u32, range: ITfRange, collapse: bool) -> Result<()> {
    if collapse {
        unsafe { range.Collapse(cookie, TF_ANCHOR_END)? };
    }
    let selection = TF_SELECTION {
        range: ManuallyDrop::new(Some(range)),
        style: TF_SELECTIONSTYLE {
            ase: TF_AE_END,
            fInterimChar: false.into(),
        },
    };
    let outcome = unsafe { context.SetSelection(cookie, std::slice::from_ref(&selection)) };
    drop(ManuallyDrop::into_inner(selection.range));
    outcome
}

#[implement(ITfEditSession)]
struct Cleanup {
    _module: ModuleRef,
    owned: Rc<Owned>,
    armed: Rc<Cell<bool>>,
}

impl ITfEditSession_Impl for Cleanup_Impl {
    fn DoEditSession(&self, cookie: u32) -> Result<()> {
        if !self.armed.replace(false) || self.owned.validity.ended.get() {
            return Ok(());
        }
        let owned = &self.owned;
        // At focus loss the old context may become protected or disconnected.
        // Only edit the exact original composition when the old context still permits it.
        let outcome = owned.restore_original(cookie);
        let end = unsafe { owned.composition.EndComposition(cookie) };
        owned.validity.ended.set(true);
        outcome.and(end)
    }
}

#[implement(ITfEditSession)]
struct PreviewSession {
    _module: ModuleRef,
    activation: Rc<Activation>,
    owned: Rc<Owned>,
    stamp: DocumentStamp,
    text: String,
    purpose: Purpose,
    armed: Rc<Cell<bool>>,
    anchor: Rc<RefCell<Option<CandidateAnchor>>>,
    /// 入力中の表示でも入力位置を求める（文節ツリーの窓を開くため）。
    want_anchor: bool,
}

impl PreviewSession_Impl {
    fn valid(&self) -> bool {
        let preedit = &self.activation.preedit;
        self.stamp == preedit.stamp()
            && !self.activation.is_protected()
            && self.owned.validity.owned()
            && self.activation.owns_focus(&self.owned.context)
            && self.stamp == preedit.stamp()
            && self.owned.validity.owned()
    }
}

impl ITfEditSession_Impl for PreviewSession_Impl {
    fn DoEditSession(&self, cookie: u32) -> Result<()> {
        if !self.armed.replace(false) || !self.valid() {
            return Ok(());
        }
        let preedit = &self.activation.preedit;
        let context = &self.owned.context;
        let Some(selection) = editable_selection(context, cookie) else {
            self.activation.protect();
            return Ok(());
        };
        let Some(range) = self.owned.verified_range(cookie) else {
            return Ok(());
        };
        if !unsafe { selection.IsEmpty(cookie)?.as_bool() }
            || unsafe { selection.CompareStart(cookie, &range, TF_ANCHOR_END)? } != 0
        {
            return Ok(());
        }
        let atom = preedit.display_atom()?;
        let property = unsafe { context.GetProperty(&GUID_PROP_ATTRIBUTE)? };
        if !self.valid() || !selection_is_current(context, cookie, &selection) || !self.valid() {
            return Ok(());
        }

        let text: Vec<u16> = self.text.encode_utf16().collect();
        self.owned.validity.own_edit.set(true);
        let result = (|| unsafe {
            range.SetText(cookie, 0, &text)?;
            if !self.valid() || editable_selection(context, cookie).is_none() || !self.valid() {
                return Err(E_FAIL.into());
            }
            let actual = self.owned.composition.GetRange()?;
            if read_range(&actual, cookie, text.len()).as_deref() != Some(text.as_slice())
                || !self.valid()
            {
                return Err(E_FAIL.into());
            }
            if self.purpose == Purpose::Finalize {
                property.Clear(cookie, &actual)?;
                if !self.valid() {
                    return Err(E_FAIL.into());
                }
                set_selection(context, cookie, actual, true)?;
                if !self.valid() || editable_selection(context, cookie).is_none() || !self.valid() {
                    return Err(E_FAIL.into());
                }
                self.owned.composition.EndComposition(cookie)?;
                self.owned.validity.ended.set(true);
                return Ok(());
            }
            property.SetValue(cookie, &actual, &VARIANT::from(atom as i32))?;
            if !self.valid() {
                return Err(E_FAIL.into());
            }
            set_selection(context, cookie, actual, true)
        })();
        if result.is_ok() && self.purpose == Purpose::Finalize {
            trace!("DIY IME Stage B: Host result committed");
            if self.stamp == preedit.stamp() {
                preedit.current.replace(None);
                preedit.pending_finalize.set(None);
            }
        } else if result.is_ok() && self.valid() {
            trace!("DIY IME Stage B: Host preview applied");
            self.owned.displayed.replace(self.text.clone());
            self.owned
                .display_only
                .set(self.purpose == Purpose::Preedit);
            if (self.purpose == Purpose::Convert
                || (self.purpose == Purpose::Preedit && self.want_anchor))
                && let Ok(anchor) = candidate_anchor(context, cookie, &self.owned.composition)
                && self.valid()
            {
                self.anchor.replace(Some(anchor));
            }
        } else {
            self.activation.cancel_host();
            preedit.invalidate(None, self.activation.client_id);
            preedit.uncertain.set(true);
        }
        result
    }
}

fn candidate_anchor(
    context: &ITfContext,
    cookie: u32,
    composition: &ITfComposition,
) -> Result<CandidateAnchor> {
    let document = unsafe { context.GetDocumentMgr()? };
    let view = unsafe { context.GetActiveView()? };
    let owner = unsafe { view.GetWnd() }.unwrap_or_default();
    let range = unsafe { composition.GetRange()? };
    let mut rectangle = RECT::default();
    let mut clipped = BOOL::default();
    let visible = unsafe {
        view.GetTextExt(cookie, &range, &mut rectangle, &mut clipped)
            .is_ok()
    } && !clipped.as_bool();
    Ok(CandidateAnchor {
        document,
        owner,
        rectangle: visible.then_some(rectangle),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversion_key_keeps_the_preedit_while_the_host_is_unavailable() {
        let select = |action, accepts| HostAction::select(action, accepts, false, false);
        assert_eq!(
            select(Action::Convert, false),
            Some(HostAction::WaitForHost),
            "an unhandled conversion key would discard the typed text"
        );
        assert_eq!(select(Action::Convert, true), Some(HostAction::Convert));
        // Enter still commits the typed text locally, and editing keys stay local.
        assert_eq!(select(Action::Commit, false), None);
        assert_eq!(select(Action::Commit, true), Some(HostAction::Finalize));
        for accepts in [false, true] {
            assert_eq!(select(Action::Cancel, accepts), None);
            assert_eq!(select(Action::ReplaceWithPrefix(0), accepts), None);
            assert_eq!(select(Action::Append('a'), accepts), None);
        }
    }

    #[test]
    fn commit_distinguishes_candidates_and_a_pending_finalize() {
        assert_eq!(HostAction::select(Action::Commit, true, true, false), None);
        for accepts in [false, true] {
            assert_eq!(
                HostAction::select(Action::Commit, accepts, false, true),
                Some(HostAction::FinalizePending)
            );
        }
    }
}
