//! 変換中の単語登録の小さな窓（#420）。
//!
//! 読みを見せ、表記の入力欄・「登録」・「取消」と、知らせの行を持つ。表記の欄は普通の
//! 入力欄なので、この IME でそのまま変換して入力できる。窓は操作を `Activation` へ
//! 伝えるだけで、保存・閉じる・元の文書へ戻すのは `Activation` の見回り（poll）が行う。
//! 窓の手続きの中で窓を壊さないため。

use std::{cell::Cell, rc::Weak, sync::OnceLock};

use windows::Win32::{
    Foundation::{E_FAIL, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::Gdi::{
        CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLOR_BTNFACE, CreateFontW, DEFAULT_CHARSET,
        DeleteObject, FF_DONTCARE, FW_NORMAL, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS,
    },
    System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleHandleExW,
    },
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus, VK_ESCAPE, VK_RETURN},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            AdjustWindowRectEx, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CS_HREDRAW, CS_VREDRAW,
            CreateWindowExW, DefWindowProcW, DestroyWindow, ES_AUTOHSCROLL, GWLP_USERDATA,
            GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
            GetWindowTextW, HMENU, IsWindow, PostMessageW, RegisterClassExW, SM_CXSCREEN,
            SM_CYSCREEN, SW_SHOW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW,
            SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CHAR, WM_CLOSE,
            WM_COMMAND, WM_KEYDOWN, WM_SETFONT, WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD,
            WS_EX_DLGMODALFRAME, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
        },
    },
};
use windows_core::{HSTRING, PCWSTR, w};

use crate::{ModuleRef, service::Activation};

const SUBMIT: usize = 1;
const CANCEL: usize = 2;
/// 窓の大きさと部品の位置（96 dpi のとき）。
const WIDTH: i32 = 380;
const HEIGHT: i32 = 168;

/// 窓の手続きが `Activation` へ伝える先。
struct State {
    activation: Weak<Activation>,
    edit: Cell<HWND>,
}

pub(crate) struct RegisterWindow {
    window: HWND,
    edit: HWND,
    submit: HWND,
    status: HWND,
    font: HFONT,
    previous_focus: HWND,
    state: Box<State>,
    _module: ModuleRef,
}

fn module() -> Option<HMODULE> {
    let mut module = HMODULE::default();
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(window_procedure as *const () as *const u16),
            &mut module,
        )
    }
    .ok()?;
    Some(module)
}

/// クラス名にモジュールの位置を含める（render.rs と同じ理由）。
fn class_name() -> Option<&'static [u16]> {
    static CLASS: OnceLock<Option<Vec<u16>>> = OnceLock::new();
    CLASS
        .get_or_init(|| {
            let module = module()?;
            let name: Vec<u16> = format!("DIYIMERegisterWord{:x}", module.0 as usize)
                .encode_utf16()
                .chain([0])
                .collect();
            let class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(window_procedure),
                hInstance: HINSTANCE(module.0),
                hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(
                    (COLOR_BTNFACE.0 + 1) as usize as *mut _,
                ),
                lpszClassName: PCWSTR(name.as_ptr()),
                ..Default::default()
            };
            let atom = unsafe { RegisterClassExW(&class) };
            (atom != 0
                || unsafe { windows::Win32::Foundation::GetLastError() }
                    == windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS)
                .then_some(name)
        })
        .as_deref()
}

fn state(window: HWND) -> Option<&'static State> {
    let pointer = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const State;
    // The pointer is cleared before the box is freed (see Drop).
    unsafe { pointer.as_ref() }
}

fn edit_text(edit: HWND) -> String {
    let length = unsafe { GetWindowTextLengthW(edit) }.max(0) as usize;
    let mut buffer = vec![0u16; length + 1];
    let copied = unsafe { GetWindowTextW(edit, &mut buffer) }.max(0) as usize;
    String::from_utf16_lossy(&buffer[..copied.min(length)])
}

unsafe extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_COMMAND => {
            let command = wparam.0 & 0xffff;
            if let Some(state) = state(window)
                && let Some(activation) = state.activation.upgrade()
            {
                match command {
                    SUBMIT => {
                        let text = edit_text(state.edit.get());
                        activation.register_submit(&text);
                    }
                    CANCEL => activation.register_cancel(),
                    _ => {}
                }
                return LRESULT(0);
            }
        }
        WM_CLOSE => {
            if let Some(activation) = state(window).and_then(|state| state.activation.upgrade()) {
                activation.register_cancel();
            }
            // 閉じるのは見回りが行う。
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// 入力欄で Enter は「登録」、Esc は「取消」。IME の変換中のキーは IME が先に受け取るので、
/// ここに届くのは変換していないときだけ。
unsafe extern "system" fn edit_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    parent: usize,
) -> LRESULT {
    let parent = HWND(parent as *mut _);
    match message {
        WM_KEYDOWN if wparam.0 == usize::from(VK_RETURN.0) => {
            let _ = unsafe { PostMessageW(parent, WM_COMMAND, WPARAM(SUBMIT), LPARAM(0)) };
            return LRESULT(0);
        }
        WM_KEYDOWN if wparam.0 == usize::from(VK_ESCAPE.0) => {
            let _ = unsafe { PostMessageW(parent, WM_COMMAND, WPARAM(CANCEL), LPARAM(0)) };
            return LRESULT(0);
        }
        // Enter・Esc の文字で鳴る音を止める。
        WM_CHAR if wparam.0 == 0x0d || wparam.0 == 0x1b => return LRESULT(0),
        _ => {}
    }
    unsafe { DefSubclassProc(window, message, wparam, lparam) }
}

impl RegisterWindow {
    /// `owner` の文書の上に開き、表記の欄にフォーカスを移す。`message` は最初に見せる知らせ。
    /// `can_save` が偽なら「登録」は押せない（個人辞書がつながっていないとき）。
    pub(crate) fn open(
        owner: HWND,
        activation: Weak<Activation>,
        reading: &str,
        message: Option<&str>,
        can_save: bool,
    ) -> windows_core::Result<Self> {
        let class = class_name().ok_or(E_FAIL)?;
        let module = module().ok_or(E_FAIL)?;
        let instance = HINSTANCE(module.0);
        let dpi = match (!owner.is_invalid()).then(|| unsafe { GetDpiForWindow(owner) }) {
            Some(0) | None => 96,
            Some(dpi) => dpi as i32,
        };
        let scale = |value: i32| value * dpi / 96;
        let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
        let ex_style = WS_EX_DLGMODALFRAME | WS_EX_TOPMOST;
        let mut frame = RECT {
            left: 0,
            top: 0,
            right: scale(WIDTH),
            bottom: scale(HEIGHT),
        };
        unsafe { AdjustWindowRectEx(&mut frame, style, false, ex_style)? };
        let (width, height) = (frame.right - frame.left, frame.bottom - frame.top);
        // 文書の窓の中央。取れなければ画面の中央。
        let (x, y) = {
            let mut area = RECT::default();
            if !owner.is_invalid() && unsafe { GetWindowRect(owner, &mut area) }.is_ok() {
                (
                    (area.left + area.right - width) / 2,
                    (area.top + area.bottom - height) / 2,
                )
            } else {
                (
                    (unsafe { GetSystemMetrics(SM_CXSCREEN) } - width) / 2,
                    (unsafe { GetSystemMetrics(SM_CYSCREEN) } - height) / 2,
                )
            }
        };
        let previous_focus = unsafe { GetFocus() };
        let window = unsafe {
            CreateWindowExW(
                ex_style,
                PCWSTR(class.as_ptr()),
                w!("単語の登録 - DIY IME"),
                style,
                x.max(0),
                y.max(0),
                width,
                height,
                owner,
                None,
                instance,
                None,
            )?
        };
        let state = Box::new(State {
            activation,
            edit: Cell::new(HWND::default()),
        });
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, &*state as *const State as isize) };
        let font = unsafe {
            CreateFontW(
                -scale(15),
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                OUT_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                CLEARTYPE_QUALITY.0 as u32,
                FF_DONTCARE.0 as u32,
                w!("Yu Gothic UI"),
            )
        };
        let mut this = Self {
            window,
            edit: HWND::default(),
            submit: HWND::default(),
            status: HWND::default(),
            font,
            previous_focus,
            state,
            _module: ModuleRef::new(),
        };
        let child = |class: PCWSTR,
                     text: &HSTRING,
                     extra: WINDOW_STYLE,
                     ex: WINDOW_EX_STYLE,
                     (left, top, width, height): (i32, i32, i32, i32),
                     id: usize|
         -> windows_core::Result<HWND> {
            let control = unsafe {
                CreateWindowExW(
                    ex,
                    class,
                    text,
                    WS_CHILD | WS_VISIBLE | extra,
                    scale(left),
                    scale(top),
                    scale(width),
                    scale(height),
                    window,
                    HMENU(id as *mut _),
                    instance,
                    None,
                )?
            };
            unsafe { SendMessageW(control, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1)) };
            Ok(control)
        };
        let none = WINDOW_EX_STYLE(0);
        let plain = WINDOW_STYLE(0);
        child(
            w!("STATIC"),
            &HSTRING::from(format!("読み：{reading}")),
            plain,
            none,
            (14, 14, WIDTH - 28, 22),
            0,
        )?;
        child(
            w!("STATIC"),
            &HSTRING::from("表記："),
            plain,
            none,
            (14, 48, 48, 22),
            0,
        )?;
        this.edit = child(
            w!("EDIT"),
            &HSTRING::new(),
            WS_BORDER | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            none,
            (64, 44, WIDTH - 78, 28),
            0,
        )?;
        this.status = child(
            w!("STATIC"),
            &HSTRING::from(message.unwrap_or("")),
            plain,
            none,
            (14, 80, WIDTH - 28, 40),
            0,
        )?;
        this.submit = child(
            w!("BUTTON"),
            &HSTRING::from("登録"),
            WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            none,
            (WIDTH - 196, HEIGHT - 40, 86, 28),
            SUBMIT,
        )?;
        child(
            w!("BUTTON"),
            &HSTRING::from("取消"),
            WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
            none,
            (WIDTH - 100, HEIGHT - 40, 86, 28),
            CANCEL,
        )?;
        this.state.edit.set(this.edit);
        unsafe {
            if !SetWindowSubclass(this.edit, Some(edit_procedure), 1, window.0 as usize).as_bool() {
                return Err(E_FAIL.into());
            }
            let _ = EnableWindow(this.submit, can_save);
            let _ = EnableWindow(this.edit, can_save);
            let _ = ShowWindow(window, SW_SHOW);
            let _ = SetForegroundWindow(window);
            let _ = SetFocus(if can_save { this.edit } else { window });
        }
        Ok(this)
    }

    /// 知らせの行を書き換える。
    pub(crate) fn show(&self, text: &str) {
        let _ = unsafe { SetWindowTextW(self.status, &HSTRING::from(text)) };
    }

    /// 保存を待つ間は、表記の欄と「登録」を押せなくする。
    pub(crate) fn set_saving(&self, saving: bool) {
        unsafe {
            let _ = EnableWindow(self.edit, !saving);
            let _ = EnableWindow(self.submit, !saving);
            if !saving {
                let _ = SetFocus(self.edit);
            }
        }
    }
}

impl Drop for RegisterWindow {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.window, GWLP_USERDATA, 0);
            let _ = RemoveWindowSubclass(self.edit, Some(edit_procedure), 1);
            let _ = DestroyWindow(self.window);
            let _ = DeleteObject(HGDIOBJ(self.font.0));
            // 元の文書の欄へフォーカスを戻す。戻った文書で元の入力を戻すかは見回りが決める。
            if IsWindow(self.previous_focus).as_bool() {
                let _ = SetFocus(self.previous_focus);
            }
        }
    }
}
