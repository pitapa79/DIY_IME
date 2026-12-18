//! 変換中の単語登録の小さな窓（#420）。
//!
//! 読みを見せ、表記の入力欄・「登録」・「取消」と、知らせの行を持つ。表記の欄は普通の
//! 入力欄なので、この IME でそのまま変換して入力できる。
//!
//! 窓は文書のアプリとは別のスレッドで動かす。同じスレッドで窓を前に出すと、アプリによっては
//! （WPF など）そのスレッドの IME が止められ、登録の窓も元の入力も消えてしまうため（実機で確認）。
//! 窓は操作を `WindowEvent` として渡し、IME のスレッドを起こすだけ。保存・閉じる・元の文書へ
//! 戻すのは IME のスレッドの見回り（poll）が行う。IME のスレッドから窓へは、知らせの行・保存中・
//! 閉じるの指示を `Commands` に置いて窓へ知らせる。

use std::{
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicIsize, Ordering},
    },
    thread,
};

use diy_ime2_ime_host::external::Observation;
use windows::Win32::{
    Foundation::{
        E_FAIL, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HMODULE, HWND, LPARAM,
        LRESULT, RECT, WPARAM,
    },
    Graphics::Gdi::{
        CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLOR_BTNFACE, CreateFontW, DEFAULT_CHARSET,
        DeleteObject, FF_DONTCARE, FW_NORMAL, HBRUSH, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS,
    },
    System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
    System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleHandleExW,
    },
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::{EnableWindow, SetFocus, VK_ESCAPE, VK_RETURN},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{
            AdjustWindowRectEx, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CS_HREDRAW, CS_VREDRAW,
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, ES_AUTOHSCROLL,
            GWLP_USERDATA, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect,
            GetWindowTextLengthW, GetWindowTextW, HMENU, IsDialogMessageW, IsWindow, MSG,
            PostMessageW, PostQuitMessage, RegisterClassExW, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW,
            SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowTextW, ShowWindow,
            TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CHAR, WM_CLOSE, WM_COMMAND,
            WM_DESTROY, WM_KEYDOWN, WM_SETFONT, WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD,
            WS_EX_DLGMODALFRAME, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
        },
    },
};
use windows_core::{HSTRING, PCWSTR, w};

use crate::ModuleRef;

const SUBMIT: usize = 1;
const CANCEL: usize = 2;
/// IME のスレッドが `Commands` を置いたことを窓へ知らせる。
const APPLY_COMMANDS: u32 = WM_APP + 1;
/// 窓の大きさと部品の位置（96 dpi のとき）。
const WIDTH: i32 = 380;
const HEIGHT: i32 = 168;

/// 窓から IME のスレッドへ渡す操作。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WindowEvent {
    /// 「登録」・Enter。表記の欄の文字を添える。
    Submit(String),
    /// 「取消」・Esc・閉じるボタン。
    Cancel,
    /// 窓を作れなかった。
    Failed,
}

/// IME のスレッドから窓への指示。まだ窓ができていなければ、できたときに当てる。
#[derive(Default)]
struct Commands {
    status: Option<String>,
    saving: Option<bool>,
    close: bool,
}

struct Shared {
    events: Mutex<Vec<WindowEvent>>,
    commands: Mutex<Commands>,
    /// 窓ができたら入る（できる前と壊したあとは 0）。
    window: AtomicIsize,
    wake: Observation,
}

impl Shared {
    fn send(&self, event: WindowEvent) {
        self.events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(event);
        self.wake.wake();
    }

    fn commands(&self) -> MutexGuard<'_, Commands> {
        self.commands
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// IME のスレッドが持つ、窓への取っ手。捨てると窓を閉じる。
pub(crate) struct RegisterWindow {
    shared: Arc<Shared>,
}

/// 窓のスレッドの中だけで使う部品。
struct Parts {
    shared: Arc<Shared>,
    owner: HWND,
    edit: HWND,
    submit: HWND,
    status: HWND,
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
                hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as usize as *mut _),
                lpszClassName: PCWSTR(name.as_ptr()),
                ..Default::default()
            };
            let atom = unsafe { RegisterClassExW(&class) };
            (atom != 0 || unsafe { GetLastError() } == ERROR_CLASS_ALREADY_EXISTS).then_some(name)
        })
        .as_deref()
}

fn parts(window: HWND) -> Option<&'static Parts> {
    let pointer = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const Parts;
    // The pointer is cleared before the box is freed (see `run`).
    unsafe { pointer.as_ref() }
}

fn edit_text(edit: HWND) -> String {
    let length = unsafe { GetWindowTextLengthW(edit) }.max(0) as usize;
    let mut buffer = vec![0u16; length + 1];
    let copied = unsafe { GetWindowTextW(edit, &mut buffer) }.max(0) as usize;
    String::from_utf16_lossy(&buffer[..copied.min(length)])
}

/// 置かれた指示を窓に当てる。閉じる指示なら、元の文書の窓を前に戻してから窓を壊す。
fn apply_commands(window: HWND, parts: &Parts) {
    let Commands {
        status,
        saving,
        close,
    } = std::mem::take(&mut *parts.shared.commands());
    unsafe {
        if close {
            // 窓のスレッドが前にいる今のうちに、文書の窓を前に戻す。
            if IsWindow(parts.owner).as_bool() {
                let _ = SetForegroundWindow(parts.owner);
            }
            let _ = DestroyWindow(window);
            return;
        }
        if let Some(status) = status {
            let _ = SetWindowTextW(parts.status, &HSTRING::from(status));
        }
        if let Some(saving) = saving {
            let _ = EnableWindow(parts.edit, !saving);
            let _ = EnableWindow(parts.submit, !saving);
            if !saving {
                let _ = SetFocus(parts.edit);
            }
        }
    }
}

unsafe extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_COMMAND => {
            if let Some(parts) = parts(window) {
                match wparam.0 & 0xffff {
                    SUBMIT => parts
                        .shared
                        .send(WindowEvent::Submit(edit_text(parts.edit))),
                    CANCEL => parts.shared.send(WindowEvent::Cancel),
                    _ => {}
                }
                return LRESULT(0);
            }
        }
        // 閉じるのは IME のスレッドの見回りが決める。
        WM_CLOSE => {
            if let Some(parts) = parts(window) {
                parts.shared.send(WindowEvent::Cancel);
            }
            return LRESULT(0);
        }
        APPLY_COMMANDS => {
            if let Some(parts) = parts(window) {
                apply_commands(window, parts);
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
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

/// 窓を作る。部品の取っ手と、作った窓・フォントを返す。
fn create(
    shared: &Arc<Shared>,
    owner: HWND,
    reading: &str,
    message: Option<&str>,
    can_save: bool,
) -> windows_core::Result<(Box<Parts>, HWND, HFONT)> {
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
    // 持ち主の窓は付けない。別のスレッドの窓を持ち主にすると、二つのスレッドの入力がつながる。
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
            None,
            None,
            instance,
            None,
        )?
    };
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
    let child = |class: PCWSTR,
                 text: &HSTRING,
                 extra: WINDOW_STYLE,
                 (left, top, width, height): (i32, i32, i32, i32),
                 id: usize|
     -> windows_core::Result<HWND> {
        let control = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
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
    let built = (|| -> windows_core::Result<Box<Parts>> {
        let plain = WINDOW_STYLE(0);
        child(
            w!("STATIC"),
            &HSTRING::from(format!("読み：{reading}")),
            plain,
            (14, 14, WIDTH - 28, 22),
            0,
        )?;
        child(
            w!("STATIC"),
            &HSTRING::from("表記："),
            plain,
            (14, 48, 48, 22),
            0,
        )?;
        let edit = child(
            w!("EDIT"),
            &HSTRING::new(),
            WS_BORDER | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            (64, 44, WIDTH - 78, 28),
            0,
        )?;
        let status = child(
            w!("STATIC"),
            &HSTRING::from(message.unwrap_or("")),
            plain,
            (14, 80, WIDTH - 28, 40),
            0,
        )?;
        let submit = child(
            w!("BUTTON"),
            &HSTRING::from("登録"),
            WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            (WIDTH - 196, HEIGHT - 40, 86, 28),
            SUBMIT,
        )?;
        child(
            w!("BUTTON"),
            &HSTRING::from("取消"),
            WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
            (WIDTH - 100, HEIGHT - 40, 86, 28),
            CANCEL,
        )?;
        if !unsafe { SetWindowSubclass(edit, Some(edit_procedure), 1, window.0 as usize) }.as_bool()
        {
            return Err(E_FAIL.into());
        }
        unsafe {
            let _ = EnableWindow(submit, can_save);
            let _ = EnableWindow(edit, can_save);
        }
        Ok(Box::new(Parts {
            shared: shared.clone(),
            owner,
            edit,
            submit,
            status,
        }))
    })();
    match built {
        Ok(parts) => Ok((parts, window, font)),
        Err(error) => unsafe {
            let _ = DestroyWindow(window);
            let _ = DeleteObject(HGDIOBJ(font.0));
            Err(error)
        },
    }
}

/// 窓のスレッド：窓を作って前に出し、壊れるまでメッセージを回す。
fn run(shared: Arc<Shared>, owner: HWND, reading: String, message: Option<String>, can_save: bool) {
    let (parts, window, font) = match create(&shared, owner, &reading, message.as_deref(), can_save)
    {
        Ok(created) => created,
        Err(_) => {
            crate::diagnostics::trace!("DIY IME: word registration window failed");
            shared.send(WindowEvent::Failed);
            return;
        }
    };
    unsafe {
        SetWindowLongPtrW(window, GWLP_USERDATA, &*parts as *const Parts as isize);
        let _ = ShowWindow(window, SW_SHOW);
        let _ = SetForegroundWindow(window);
        let _ = SetFocus(if can_save { parts.edit } else { window });
    }
    // 窓ができる前に置かれた指示も当てる（閉じる指示もここで当たる）。
    shared.window.store(window.0 as isize, Ordering::SeqCst);
    apply_commands(window, &parts);
    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
        unsafe {
            // Tab で部品を移る。
            if IsDialogMessageW(window, &message).as_bool() {
                continue;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    shared.window.store(0, Ordering::SeqCst);
    unsafe {
        if IsWindow(window).as_bool() {
            let _ = DestroyWindow(window);
        }
        SetWindowLongPtrW(window, GWLP_USERDATA, 0);
        let _ = RemoveWindowSubclass(parts.edit, Some(edit_procedure), 1);
        let _ = DeleteObject(HGDIOBJ(font.0));
    }
    drop(parts);
}

impl RegisterWindow {
    /// 別のスレッドで窓を開き、表記の欄にフォーカスを移す。`message` は最初に見せる知らせ。
    /// `can_save` が偽なら「登録」は押せない（個人辞書がつながっていないとき）。窓の操作は
    /// `take_events` で受け取り、届くたびに `wake` で IME のスレッドを起こす。窓を作れなければ
    /// `WindowEvent::Failed` が届く。
    pub(crate) fn open(
        owner: HWND,
        wake: Observation,
        reading: &str,
        message: Option<&str>,
        can_save: bool,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            events: Mutex::new(Vec::new()),
            commands: Mutex::new(Commands::default()),
            window: AtomicIsize::new(0),
            wake,
        });
        let owner = owner.0 as isize;
        let reading = reading.to_owned();
        let message = message.map(str::to_owned);
        let thread_shared = shared.clone();
        thread::Builder::new()
            .name("DIY IME word registration".into())
            .spawn(move || {
                // 窓が動いている間は DLL を外させない。
                let _module = ModuleRef::new();
                // 表記の欄で IME（TSF）と読み上げなどの支援技術が働くよう、COM を始める。
                let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
                run(
                    thread_shared,
                    HWND(owner as *mut _),
                    reading,
                    message,
                    can_save,
                );
                if com {
                    unsafe { CoUninitialize() };
                }
            })?;
        Ok(Self { shared })
    }

    /// 窓から届いた操作。
    pub(crate) fn take_events(&self) -> Vec<WindowEvent> {
        std::mem::take(
            &mut *self
                .shared
                .events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    /// 知らせの行を書き換える。
    pub(crate) fn show(&self, text: &str) {
        self.shared.commands().status = Some(text.to_owned());
        self.notify();
    }

    /// 保存を待つ間は、表記の欄と「登録」を押せなくする。
    pub(crate) fn set_saving(&self, saving: bool) {
        self.shared.commands().saving = Some(saving);
        self.notify();
    }

    fn notify(&self) {
        let window = self.shared.window.load(Ordering::SeqCst);
        if window != 0 {
            let _ = unsafe {
                PostMessageW(HWND(window as *mut _), APPLY_COMMANDS, WPARAM(0), LPARAM(0))
            };
        }
    }
}

impl Drop for RegisterWindow {
    /// 窓を閉じる。窓のスレッドが文書の窓を前に戻す。戻った文書で元の入力を戻すかは見回りが決める。
    fn drop(&mut self) {
        self.shared.commands().close = true;
        self.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn wait_until(done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() && start.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_window_runs_on_its_own_thread_and_only_the_ime_closes_it() {
        let window = RegisterWindow::open(
            HWND::default(),
            Observation::default(),
            "こうすい",
            None,
            true,
        )
        .expect("start the window thread");
        wait_until(|| window.shared.window.load(Ordering::SeqCst) != 0);
        let handle = HWND(window.shared.window.load(Ordering::SeqCst) as *mut _);
        assert!(!handle.0.is_null(), "the window was not created");
        unsafe {
            let _ = SendMessageW(handle, WM_COMMAND, WPARAM(CANCEL), LPARAM(0));
            let _ = SendMessageW(handle, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        assert_eq!(
            window.take_events(),
            vec![WindowEvent::Cancel, WindowEvent::Cancel]
        );
        assert!(
            unsafe { IsWindow(handle) }.as_bool(),
            "only the IME closes it"
        );
        drop(window);
        wait_until(|| !unsafe { IsWindow(handle) }.as_bool());
        assert!(!unsafe { IsWindow(handle) }.as_bool(), "dropping closes it");
    }
}
