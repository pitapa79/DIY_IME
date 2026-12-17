use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use diy_ime2_ime_host::ui::{View, describe};
use diy_ime2_runtime::graph::ImeOutputUi;
use windows::Win32::{
    Foundation::{BOOL, E_FAIL, E_INVALIDARG, E_POINTER, HWND, RECT},
    UI::TextServices::{
        ITfCandidateListUIElement, ITfCandidateListUIElement_Impl, ITfDocumentMgr, ITfUIElement,
        ITfUIElement_Impl, ITfUIElementMgr, TF_CLUIE_COUNT, TF_CLUIE_CURRENTPAGE,
        TF_CLUIE_DOCUMENTMGR, TF_CLUIE_PAGEINDEX, TF_CLUIE_SELECTION, TF_CLUIE_STRING,
    },
};
use windows_core::{BSTR, GUID, Interface, Result, implement};

use crate::{ModuleRef, render::UiWindow};

const ROWS_PER_PAGE: usize = 8;
const CANDIDATE_ELEMENT: GUID = GUID::from_u128(0x292533e7_5ac4_414c_a8dd_0fd8f091a212);
const ALL_FLAGS: u32 = TF_CLUIE_COUNT
    | TF_CLUIE_CURRENTPAGE
    | TF_CLUIE_DOCUMENTMGR
    | TF_CLUIE_PAGEINDEX
    | TF_CLUIE_SELECTION
    | TF_CLUIE_STRING;

pub(crate) struct CandidateUi {
    manager: ITfUIElementMgr,
    id: u32,
    model: Rc<Model>,
}

struct Model {
    ui: ImeOutputUi,
    document: ITfDocumentMgr,
    items: RefCell<Vec<String>>,
    page_starts: RefCell<Vec<usize>>,
    selected: Cell<usize>,
    live: Cell<bool>,
    shown: Cell<bool>,
    popup: RefCell<Option<UiWindow>>,
}

impl CandidateUi {
    /// `ui` はIME出力ノード（UIノード）の種類。アプリが表示を引き受けた場合は
    /// 候補データだけを渡し、本体のポップアップは出さない。
    pub(crate) fn open(
        ui: ImeOutputUi,
        manager: ITfUIElementMgr,
        document: ITfDocumentMgr,
        items: Vec<String>,
        selected: usize,
        owner: HWND,
        rectangle: Option<RECT>,
    ) -> Result<Self> {
        if selected >= items.len() {
            return Err(E_INVALIDARG.into());
        }
        let page_starts = (0..items.len()).step_by(ROWS_PER_PAGE).collect();
        let model = Rc::new(Model {
            ui,
            document,
            items: RefCell::new(items),
            page_starts: RefCell::new(page_starts),
            selected: Cell::new(selected),
            live: Cell::new(true),
            shown: Cell::new(true),
            popup: RefCell::new(None),
        });
        let element: ITfCandidateListUIElement = CandidateElement {
            _module: ModuleRef::new(),
            model: model.clone(),
        }
        .into();
        let element: ITfUIElement = element.cast()?;
        let mut show = true.into();
        let mut id = 0;
        unsafe { manager.BeginUIElement(&element, &mut show, &mut id)? };
        let ui = Self { manager, id, model };
        if show.as_bool() {
            let popup = UiWindow::open(owner, rectangle)?;
            ui.model.popup.replace(Some(popup));
            ui.model.paint()?;
        }
        unsafe { ui.manager.UpdateUIElement(ui.id)? };
        Ok(ui)
    }

    pub(crate) fn next(&self, forward: bool) -> (usize, String) {
        let items = self.model.items.borrow();
        let selected = self.model.selected.get();
        let index = if forward {
            (selected + 1) % items.len()
        } else {
            (selected + items.len() - 1) % items.len()
        };
        (index, items[index].clone())
    }

    /// 今選んでいる位置（#414 の確定イベントで使う）。
    pub(crate) fn selected(&self) -> usize {
        self.model.selected.get()
    }

    pub(crate) fn select(&self, index: usize) {
        self.model.selected.set(index);
        let _ = self.model.paint();
        let _ = unsafe { self.manager.UpdateUIElement(self.id) };
    }
}

impl CandidateUi {
    pub(crate) fn close(&self) {
        if !self.model.live.replace(false) {
            return;
        }
        self.model.shown.set(false);
        self.model.items.borrow_mut().clear();
        self.model.popup.take();
        let _ = unsafe { self.manager.EndUIElement(self.id) };
    }
}

impl Drop for CandidateUi {
    fn drop(&mut self) {
        self.close();
    }
}

impl Model {
    fn page(&self) -> usize {
        let selected = self.selected.get();
        self.page_starts
            .borrow()
            .partition_point(|&start| start <= selected)
            .saturating_sub(1)
    }

    fn paint(&self) -> Result<()> {
        let popup = self.popup.try_borrow().map_err(|_| E_FAIL)?;
        let Some(popup) = popup.as_ref() else {
            return Ok(());
        };
        if !self.live.get() || !self.shown.get() {
            popup.hide();
            return Ok(());
        }
        let selected = self.selected.get();
        let starts = self.page_starts.borrow();
        let items = self.items.borrow();
        let page = self.page();
        let page_start = starts[page];
        let page_end = starts.get(page + 1).copied().unwrap_or(items.len());
        let description = describe(
            self.ui,
            &View::Candidates {
                items: &items,
                selected,
                page_start,
                page_end,
                page,
                pages: starts.len(),
            },
        )
        .ok_or(E_FAIL)?;
        popup.show(&description)
    }
}

#[implement(ITfCandidateListUIElement)]
struct CandidateElement {
    _module: ModuleRef,
    model: Rc<Model>,
}

impl ITfUIElement_Impl for CandidateElement_Impl {
    fn GetDescription(&self) -> Result<BSTR> {
        Ok(BSTR::from("DIY IME candidates"))
    }

    fn GetGUID(&self) -> Result<GUID> {
        Ok(CANDIDATE_ELEMENT)
    }

    fn Show(&self, shown: BOOL) -> Result<()> {
        self.model
            .shown
            .set(self.model.live.get() && shown.as_bool());
        self.model.paint()
    }

    fn IsShown(&self) -> Result<BOOL> {
        let popup = self.model.popup.try_borrow().map_err(|_| E_FAIL)?;
        Ok((self.model.shown.get() && popup.is_some()).into())
    }
}

impl ITfCandidateListUIElement_Impl for CandidateElement_Impl {
    fn GetUpdatedFlags(&self) -> Result<u32> {
        Ok(ALL_FLAGS)
    }

    fn GetDocumentMgr(&self) -> Result<ITfDocumentMgr> {
        self.model
            .live
            .get()
            .then(|| self.model.document.clone())
            .ok_or(E_FAIL.into())
    }

    fn GetCount(&self) -> Result<u32> {
        Ok(self.model.items.borrow().len() as u32)
    }

    fn GetSelection(&self) -> Result<u32> {
        self.model
            .live
            .get()
            .then(|| self.model.selected.get() as u32)
            .ok_or(E_FAIL.into())
    }

    fn GetString(&self, index: u32) -> Result<BSTR> {
        self.model
            .items
            .borrow()
            .get(index as usize)
            .map(|item| BSTR::from(item.as_str()))
            .ok_or(E_INVALIDARG.into())
    }

    fn GetPageIndex(&self, indexes: *mut u32, size: u32, count: *mut u32) -> Result<()> {
        if count.is_null() || (size != 0 && indexes.is_null()) {
            return Err(E_POINTER.into());
        }
        if !self.model.live.get() {
            unsafe { count.write(0) };
            return Ok(());
        }
        let starts = self.model.page_starts.borrow();
        unsafe { count.write(starts.len() as u32) };
        for (offset, &start) in starts.iter().take(size as usize).enumerate() {
            unsafe { indexes.add(offset).write(start as u32) };
        }
        Ok(())
    }

    fn SetPageIndex(&self, indexes: *const u32, count: u32) -> Result<()> {
        let length = self.model.items.borrow().len();
        if count == 0 || count as usize > length {
            return Err(E_INVALIDARG.into());
        }
        if indexes.is_null() {
            return Err(E_POINTER.into());
        }
        let indexes = unsafe { std::slice::from_raw_parts(indexes, count as usize) };
        if indexes[0] != 0
            || indexes.last().is_some_and(|&last| last as usize >= length)
            || indexes.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(E_INVALIDARG.into());
        }
        self.model
            .page_starts
            .replace(indexes.iter().map(|&index| index as usize).collect());
        self.model.paint()
    }

    fn GetCurrentPage(&self) -> Result<u32> {
        Ok(self.model.page() as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        UI::TextServices::{
            CLSID_TF_ThreadMgr, ITfSource, ITfThreadMgr, ITfUIElementSink, ITfUIElementSink_Impl,
        },
    };
    use windows_core::IUnknown;

    #[derive(Default)]
    struct Notifications {
        began: Cell<Option<u32>>,
        updated: Cell<Option<u32>>,
        ended: Cell<Option<u32>>,
    }

    #[implement(ITfUIElementSink)]
    struct ApplicationUi(Rc<Notifications>);

    impl ITfUIElementSink_Impl for ApplicationUi_Impl {
        fn BeginUIElement(&self, id: u32, show: *mut BOOL) -> Result<()> {
            if show.is_null() {
                return Err(E_POINTER.into());
            }
            unsafe { show.write(false.into()) };
            self.0.began.set(Some(id));
            Ok(())
        }

        fn UpdateUIElement(&self, id: u32) -> Result<()> {
            self.0.updated.set(Some(id));
            Ok(())
        }

        fn EndUIElement(&self, id: u32) -> Result<()> {
            self.0.ended.set(Some(id));
            Ok(())
        }
    }

    #[test]
    fn application_can_own_candidate_drawing_through_tsf() -> Result<()> {
        struct Apartment;
        impl Drop for Apartment {
            fn drop(&mut self) {
                unsafe { CoUninitialize() };
            }
        }
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        let _apartment = Apartment;
        let thread: ITfThreadMgr =
            unsafe { CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER)? };
        let document = unsafe { thread.CreateDocumentMgr()? };
        let manager: ITfUIElementMgr = thread.cast()?;
        let source: ITfSource = thread.cast()?;
        let notifications = Rc::new(Notifications::default());
        let sink: ITfUIElementSink = ApplicationUi(notifications.clone()).into();
        let identity: IUnknown = sink.cast()?;
        let advise = unsafe { source.AdviseSink(&ITfUIElementSink::IID, &identity)? };

        // A null owner cannot open an IME popup. The app opts out through the real TSF sink.
        let ui = CandidateUi::open(
            ImeOutputUi::HorizontalList,
            manager.clone(),
            document.clone(),
            vec!["降水".into(), "香水".into()],
            0,
            HWND::default(),
            None,
        )?;
        let id = notifications
            .began
            .get()
            .expect("application began candidate UI");
        assert_eq!(notifications.updated.take(), Some(id));
        let list: ITfCandidateListUIElement = unsafe { manager.GetUIElement(id)? }.cast()?;
        unsafe {
            assert!(!list.IsShown()?.as_bool());
            assert_eq!(list.GetDocumentMgr()?, document);
            assert_eq!(list.GetCount()?, 2);
            assert_eq!(list.GetSelection()?, 0);
            assert_eq!(list.GetString(0)?.to_string(), "降水");
            assert_eq!(list.GetString(1)?.to_string(), "香水");
        }
        ui.select(1);
        assert_eq!(notifications.updated.get(), Some(id));
        assert_eq!(unsafe { list.GetSelection()? }, 1);
        ui.close();
        assert_eq!(notifications.ended.get(), Some(id));
        assert_eq!(unsafe { list.GetCount()? }, 0);
        unsafe { source.UnadviseSink(advise) }?;
        Ok(())
    }
}
