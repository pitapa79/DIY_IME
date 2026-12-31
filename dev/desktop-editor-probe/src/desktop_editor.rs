#![windows_subsystem = "windows"]

use std::{
    error::Error,
    io::{self, BufRead, Read, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tauri::{webview::NewWindowResponse, Url, WebviewUrl, WebviewWindowBuilder};
use webview2_com::{
    take_pwstr, Microsoft::Web::WebView2::Win32::GetAvailableCoreWebView2BrowserVersionString,
};
use windows_core::{PCWSTR, PWSTR};

mod webview_security;

const SHOWN_ERROR: i32 = 2;
const RUNTIME_INSTALL: &str = "https://developer.microsoft.com/microsoft-edge/webview2/#download";

fn show_error(message: &str) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(window: isize, text: *const u16, caption: *const u16, flags: u32) -> i32;
    }
    let text: Vec<_> = message.encode_utf16().chain(Some(0)).collect();
    let title: Vec<_> = "DIY_IME2".encode_utf16().chain(Some(0)).collect();
    unsafe { MessageBoxW(0, text.as_ptr(), title.as_ptr(), 0x10) };
}

fn require_runtime() -> Result<(), Box<dyn Error>> {
    let mut raw = PWSTR::null();
    let result = unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut raw) };
    let version = if raw.is_null() {
        String::new()
    } else {
        take_pwstr(raw)
    };
    if result.is_err() || version.trim().is_empty() {
        return Err(format!(
            "Microsoft Edge WebView2 Runtime を利用できません。Evergreen Runtime を導入または修復してから再起動してください。\n\n{RUNTIME_INSTALL}"
        ).into());
    }
    Ok(())
}

fn command(input: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut line = String::new();
    if input.take(4097).read_line(&mut line)? == 0 {
        return Ok(None);
    }
    if line.len() > 4096 || !line.ends_with('\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid launcher message",
        ));
    }
    Ok(Some(line.trim_end_matches(['\r', '\n']).to_owned()))
}

fn launcher_url(address: &str) -> Option<Url> {
    let port = address
        .strip_prefix("http://127.0.0.1:")?
        .strip_suffix('/')?;
    if port.is_empty() || !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port.parse().ok()?;
    if port == 0 {
        return None;
    }
    Url::parse(&format!("http://127.0.0.1:{port}/?desktop=1")).ok()
}

fn access_key(key: &str) -> bool {
    key.len() == 43
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn run() -> Result<i32, Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let profile = PathBuf::from(args.next().ok_or("missing desktop profile")?);
    if !profile.is_absolute() || args.next().is_some() {
        return Err("invalid desktop profile".into());
    }
    let stdin = io::stdin();
    let mut input = stdin.lock();
    if command(&mut input)?.as_deref() != Some("START") {
        return Err("missing launcher handshake".into());
    }
    require_runtime()?;
    {
        let mut output = io::stdout().lock();
        writeln!(output, "READY")?;
        output.flush()?;
    }
    let Some(address) = command(&mut input)? else {
        return Ok(0);
    };
    let target = launcher_url(&address).ok_or("invalid launcher URL")?;
    let key = command(&mut input)?
        .filter(|key| access_key(key))
        .ok_or("invalid launcher key")?;
    drop(input);
    let origin = target.origin();
    let ready = Arc::new(AtomicBool::new(false));
    let navigation_ready = Arc::clone(&ready);
    let exit_code = tauri::Builder::default()
        .setup(move |app| {
            let window = WebviewWindowBuilder::new(app, "editor", WebviewUrl::App("index.html".into()))
                .title("DIY_IME2")
                .visible(false)
                .devtools(false)
                .data_directory(profile)
                .on_navigation(move |url| {
                    if navigation_ready.load(Ordering::Acquire) {
                        url.origin() == origin
                            && url.username().is_empty()
                            && url.password().is_none()
                            && url.path() == "/"
                            && matches!(url.query(), Some("desktop=1" | "desktop=1&continue=1"))
                    } else {
                        matches!(url.as_str(), "http://tauri.localhost/" | "http://tauri.localhost/index.html")
                    }
                })
                .on_new_window(|_, _| NewWindowResponse::Deny)
                .on_download(|_, _| false)
                .build()?;
            let view = window.clone();
            let handle = app.handle().clone();
            let failure = handle.clone();
            window.with_webview(move |platform| {
                let configure = || -> Result<(), Box<dyn Error>> {
                    let webview = unsafe { platform.controller().CoreWebView2()? };
                    webview_security::restrict_webview(&webview, false)?;
                    webview_security::restrict_http_requests(&webview, &platform.environment(), &target, Some(key.as_str()), false)?;
                    ready.store(true, Ordering::Release);
                    view.navigate(target)?;
                    view.show()?;
                    Ok(())
                };
                if configure().is_err() {
                    show_error("WebView2 を起動できません。Evergreen Runtime を更新してから再起動してください。");
                    failure.exit(SHOWN_ERROR);
                }
            })?;
            std::thread::spawn(move || {
                let mut byte = [0];
                // The original launcher holds this pipe open until its server exits.
                let _ = io::stdin().read(&mut byte);
                handle.exit(0);
            });
            Ok(())
        })
        .build(tauri::generate_context!())?
        .run_return(|_, _| {});
    Ok(exit_code)
}

fn main() {
    match run() {
        Ok(0) => {}
        Ok(code) => std::process::exit(code),
        Err(error) => {
            show_error(&format!("Editor を起動できません。\n\n{error}"));
            std::process::exit(SHOWN_ERROR);
        }
    }
}
