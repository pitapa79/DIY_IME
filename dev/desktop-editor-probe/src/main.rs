use std::{
    error::Error,
    io,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tauri::{
    webview::{NewWindowResponse, PageLoadEvent},
    Url, WebviewUrl, WebviewWindowBuilder,
};
use webview2_com::{
    LaunchingExternalUriSchemeEventHandler,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2_18, COREWEBVIEW2_PERMISSION_STATE_DENY,
    },
    NavigationStartingEventHandler, PermissionRequestedEventHandler,
    WebMessageReceivedEventHandler,
};
use windows_core::Interface;

fn restrict_webview(webview: &ICoreWebView2) -> windows_core::Result<()> {
    unsafe {
        let settings = webview.Settings()?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetIsWebMessageEnabled(false)?;
        let mut web_messages = Default::default();
        let mut host_objects = Default::default();
        settings.IsWebMessageEnabled(&mut web_messages)?;
        settings.AreHostObjectsAllowed(&mut host_objects)?;
        if web_messages.as_bool() || host_objects.as_bool() {
            return Err(windows_core::Error::new(
                windows_core::HRESULT(0x80004005_u32 as i32),
                "WebView2 bridge settings did not disable the requested capabilities",
            ));
        }
        let mut token = 0;
        webview.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(|_, _| {
                println!("unexpected-web-message");
                Ok(())
            })),
            &mut token,
        )?;
        webview.add_FrameNavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetCancel(true)?;
                    println!("blocked-frame");
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview
            .cast::<ICoreWebView2_18>()?
            .add_LaunchingExternalUriScheme(
                &LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, args| {
                    if let Some(args) = args {
                        args.SetCancel(true)?;
                        println!("blocked-external-scheme");
                    }
                    Ok(())
                })),
                &mut token,
            )?;
        webview.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        let mut browser_pid = 0;
        webview.BrowserProcessId(&mut browser_pid)?;
        println!("browser-pid:{browser_pid}");
        println!("restrictions-installed");
        Ok(())
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let port = args
        .next()
        .and_then(|value| value.into_string().ok())
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|port| *port != 0)
        .ok_or("expected a loopback fixture port")?;
    let profile = args
        .next()
        .map(PathBuf::from)
        .ok_or("expected a fixture profile path")?;
    if !profile.is_absolute() || args.next().is_some() {
        return Err("expected an absolute fixture profile path with no extra arguments".into());
    }
    let target = Url::parse(&format!("http://127.0.0.1:{port}/"))?;
    let origin = target.origin();
    let allowed = target.clone();
    let ready = Arc::new(AtomicBool::new(false));
    let navigation_ready = Arc::clone(&ready);

    tauri::Builder::default()
        .setup(move |app| {
            let window =
                WebviewWindowBuilder::new(app, "probe", WebviewUrl::App("index.html".into()))
                    .title("DIY IME Desktop Probe")
                    .visible(false)
                    .data_directory(profile)
                    .devtools(false)
                    .on_navigation(move |url| {
                        let permitted = if navigation_ready.load(Ordering::Acquire) {
                            url.origin() == origin
                                && url.username().is_empty()
                                && url.password().is_none()
                                && url.path() == "/"
                                && matches!(url.query(), None | Some("continue=1"))
                        } else {
                            matches!(
                                url.as_str(),
                                "http://tauri.localhost/" | "http://tauri.localhost/index.html"
                            )
                        };
                        if !permitted {
                            if url.host_str() == Some("127.0.0.1") && url.origin() != origin {
                                println!("blocked-other-loopback");
                            } else {
                                println!("blocked-navigation");
                            }
                        }
                        permitted
                    })
                    .on_new_window(|_, _| {
                        println!("blocked-popup");
                        NewWindowResponse::Deny
                    })
                    .on_download(|_, _| false)
                    .on_page_load(move |_, event| {
                        if event.event() == PageLoadEvent::Finished
                            && event.url().origin() == allowed.origin()
                        {
                            println!("fixture-loaded");
                        }
                    })
                    .build()?;
            let view = window.clone();
            let app = app.handle().clone();
            let failure = app.clone();
            window.with_webview(move |platform| {
                let setup = (|| -> Result<(), Box<dyn Error>> {
                    let webview = unsafe { platform.controller().CoreWebView2()? };
                    restrict_webview(&webview)?;
                    ready.store(true, Ordering::Release);
                    view.navigate(target)?;
                    view.show()?;
                    Ok(())
                })();
                if let Err(error) = setup {
                    eprintln!("webview setup failed: {error}");
                    failure.exit(1);
                }
            })?;
            std::thread::spawn(move || {
                let mut line = String::new();
                let _ = io::stdin().read_line(&mut line);
                app.exit(0);
            });
            Ok(())
        })
        .run(tauri::generate_context!())?;
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
