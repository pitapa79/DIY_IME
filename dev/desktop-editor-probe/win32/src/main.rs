use std::{
    cell::RefCell,
    error::Error,
    ffi::c_void,
    io,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
};
use url::Url;
use webview2_com::{
    take_pwstr, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, DocumentTitleChangedEventHandler,
    DownloadStartingEventHandler,
    Microsoft::Web::WebView2::Win32::{
        CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2, ICoreWebView2Controller,
        ICoreWebView2Environment, ICoreWebView2_4,
    },
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler,
};
use windows::Win32::{
    Foundation::{E_FAIL, E_POINTER, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
    System::{
        Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
        LibraryLoader::GetModuleHandleW,
    },
    UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
        GetMessageW, PostMessageW, PostQuitMessage, RegisterClassW, ShowWindow, TranslateMessage,
        CW_USEDEFAULT, MSG, SW_SHOW, WM_CLOSE, WM_SIZE, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    },
};
use windows_core::{w, Interface, HSTRING, PCWSTR, PWSTR};

#[path = "../../src/webview_security.rs"]
mod webview_security;

thread_local! {
    static CONTROLLER: RefCell<Option<ICoreWebView2Controller>> = const { RefCell::new(None) };
}

struct Window(HWND);

impl Drop for Window {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

fn resize(window: HWND, controller: &ICoreWebView2Controller) -> windows_core::Result<()> {
    let mut client = RECT::default();
    unsafe {
        GetClientRect(window, &mut client)?;
        controller.SetBounds(client)
    }
}

unsafe extern "system" fn window_proc(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match message {
        WM_CLOSE => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_SIZE => {
            CONTROLLER.with(|slot| {
                if let Some(controller) = slot.borrow().as_ref() {
                    let _ = resize(window, controller);
                }
            });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, w, l) },
    }
}

fn create_window() -> windows_core::Result<Window> {
    unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            lpszClassName: w!("DiyImeWin32Probe"),
            hInstance: instance,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(windows_core::Error::from_thread());
        }
        CreateWindowExW(
            Default::default(),
            class.lpszClassName,
            w!("DIY IME Win32 Probe"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            800,
            600,
            None,
            None,
            Some(instance),
            None,
        )
        .map(Window)
    }
}

fn create_environment(profile: &Path) -> Result<ICoreWebView2Environment, Box<dyn Error>> {
    let profile: Vec<_> = profile.as_os_str().encode_wide().chain([0]).collect();
    let (send, receive) = mpsc::channel();
    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR(profile.as_ptr()),
                None,
                &handler,
            )
            .map_err(Into::into)
        }),
        Box::new(move |status, environment| {
            status?;
            send.send(environment.ok_or(E_POINTER)?)
                .map_err(|_| E_FAIL.into())
        }),
    )?;
    Ok(receive.recv()?)
}

fn create_controller(
    environment: &ICoreWebView2Environment,
    window: HWND,
) -> Result<ICoreWebView2Controller, Box<dyn Error>> {
    let environment = environment.clone();
    let (send, receive) = mpsc::channel();
    CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            environment
                .CreateCoreWebView2Controller(window, &handler)
                .map_err(Into::into)
        }),
        Box::new(move |status, controller| {
            status?;
            send.send(controller.ok_or(E_POINTER)?)
                .map_err(|_| E_FAIL.into())
        }),
    )?;
    Ok(receive.recv()?)
}

fn configure(webview: &ICoreWebView2, target: &Url) -> windows_core::Result<()> {
    let origin = target.origin();
    let load_origin = origin.clone();
    let mut token = 0;
    unsafe {
        webview.Settings()?.SetAreDevToolsEnabled(false)?;
        webview.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let mut raw = PWSTR::null();
                    args.Uri(&mut raw)?;
                    let parsed = Url::parse(&take_pwstr(raw)).ok();
                    let allowed = parsed.as_ref().is_some_and(|url| {
                        url.origin() == origin
                            && url.username().is_empty()
                            && url.password().is_none()
                            && url.path() == "/"
                            && matches!(url.query(), None | Some("continue=1"))
                    });
                    if !allowed {
                        args.SetCancel(true)?;
                        match parsed.as_ref() {
                            Some(url)
                                if url.host_str() == Some("127.0.0.1")
                                    && url.origin() != origin =>
                            {
                                println!("blocked-other-loopback");
                            }
                            Some(url) if url.scheme() == "diyime-fixture-305" => {
                                println!("blocked-external-fixture-navigation");
                            }
                            _ => println!("blocked-navigation"),
                        }
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetHandled(true)?;
                    println!("blocked-popup");
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview.cast::<ICoreWebView2_4>()?.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetCancel(true)?;
                    args.SetHandled(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview.add_DocumentTitleChanged(
            &DocumentTitleChangedEventHandler::create(Box::new(|sender, _| {
                if let Some(sender) = sender {
                    let mut title = PWSTR::null();
                    sender.DocumentTitle(&mut title)?;
                    if take_pwstr(title) == "DIY_IME2 — グラフエディター" {
                        println!("editor-document-loaded");
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |sender, args| {
                if let (Some(sender), Some(args)) = (sender, args) {
                    let mut succeeded = Default::default();
                    args.IsSuccess(&mut succeeded)?;
                    if succeeded.as_bool() {
                        let mut uri = PWSTR::null();
                        sender.Source(&mut uri)?;
                        if Url::parse(&take_pwstr(uri)).is_ok_and(|url| url.origin() == load_origin)
                        {
                            println!("fixture-loaded");
                        }
                    }
                }
                Ok(())
            })),
            &mut token,
        )
    }
}

fn run(profile: &Path, target: &Url) -> Result<(), Box<dyn Error>> {
    let window = create_window()?;
    let environment = create_environment(profile)?;
    let controller = create_controller(&environment, window.0)?;
    CONTROLLER.with(|slot| slot.replace(Some(controller.clone())));
    let result = (|| -> Result<(), Box<dyn Error>> {
        let webview = unsafe { controller.CoreWebView2()? };
        configure(&webview, target)?;
        webview_security::restrict_webview(&webview, true)?;
        webview_security::restrict_http_requests(&webview, &environment, target, None, true)?;
        resize(window.0, &controller)?;
        unsafe {
            controller.SetIsVisible(true)?;
            let address = HSTRING::from(target.as_str());
            webview.Navigate(&address)?;
            let _ = ShowWindow(window.0, SW_SHOW);
        }

        let window_id = window.0 .0 as isize;
        thread::spawn(move || {
            let mut line = String::new();
            let _ = io::stdin().read_line(&mut line);
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(window_id as *mut c_void)),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        });
        let mut message = MSG::default();
        loop {
            match unsafe { GetMessageW(&mut message, None, 0, 0) }.0 {
                -1 => return Err(windows_core::Error::from_thread().into()),
                0 => break,
                _ => unsafe {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                },
            }
        }
        Ok(())
    })();
    CONTROLLER.with(|slot| slot.take());
    let close = unsafe { controller.Close() };
    result?;
    Ok(close?)
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let port = args
        .next()
        .and_then(|port| port.into_string().ok())
        .and_then(|port| port.parse::<u16>().ok())
        .filter(|port| *port != 0)
        .ok_or("expected a loopback fixture port")?;
    let profile = args
        .next()
        .map(PathBuf::from)
        .ok_or("expected a fixture profile path")?;
    if !profile.is_absolute() || args.next().is_some() {
        return Err("expected an absolute fixture profile path".into());
    }
    let target = Url::parse(&format!("http://127.0.0.1:{port}/"))?;
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    let result = run(&profile, &target);
    unsafe { CoUninitialize() };
    result
}
