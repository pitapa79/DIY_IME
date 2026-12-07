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
    take_pwstr, LaunchingExternalUriSchemeEventHandler,
    Microsoft::Web::WebView2::Win32::{
        GetAvailableCoreWebView2BrowserVersionString, ICoreWebView2, ICoreWebView2Environment,
        ICoreWebView2_18, ICoreWebView2_22, COREWEBVIEW2_PERMISSION_STATE_DENY,
        COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL, COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
    },
    NavigationStartingEventHandler, PermissionRequestedEventHandler,
    WebMessageReceivedEventHandler, WebResourceRequestedEventHandler,
};
use windows::Win32::System::Com::IStream;
use windows_core::{w, Interface, HRESULT, PCWSTR, PWSTR};

mod graph_io;
mod launcher;
mod memory;
mod tray;

const EDITOR_UI_SCRIPT: &str = include_str!("editor_ui.js");

fn require_available_runtime() -> Result<(), Box<dyn Error>> {
    const RUNTIME_NOT_FOUND: HRESULT = HRESULT(0x8007_0002_u32 as i32);
    let mut info = PWSTR::null();
    // Query the loader before starting the launcher. This follows its runtime overrides.
    let result = unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), &mut info) };
    let version = if info.is_null() {
        String::new()
    } else {
        take_pwstr(info)
    };
    match result {
        Ok(()) if !version.trim().is_empty() => Ok(()),
        Ok(()) => Err("WebView2 Runtime のバージョンを確認できません。".into()),
        Err(error) if error.code() == RUNTIME_NOT_FOUND => {
            if std::env::var_os("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER")
                .is_some_and(|path| !path.is_empty())
            {
                Err("指定された場所で WebView2 Runtime が見つかりません。".into())
            } else {
                Err("WebView2 Runtime が見つかりません。インストールを確認してください。".into())
            }
        }
        Err(error) => Err(format!("WebView2 Runtime を確認できません。{error}").into()),
    }
}

fn run_editor_ui(window: tauri::WebviewWindow) -> tauri::Result<()> {
    let mut command = String::new();
    if io::stdin().read_line(&mut command).is_ok() && command.trim_end() == "verify-editor-ui" {
        window.eval(EDITOR_UI_SCRIPT)?;
        command.clear();
        let _ = io::stdin().read_line(&mut command);
    }
    Ok(())
}

fn restrict_http_requests(
    webview: &ICoreWebView2,
    environment: &ICoreWebView2Environment,
    target: &Url,
) -> windows_core::Result<()> {
    let origin = target.origin();
    unsafe {
        let filter = webview.cast::<ICoreWebView2_22>()?;
        for pattern in [w!("http://*"), w!("https://*")] {
            filter.AddWebResourceRequestedFilterWithRequestSourceKinds(
                pattern,
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )?;
        }
        let denied = environment.CreateWebResourceResponse(
            None::<&IStream>,
            403,
            w!("Forbidden"),
            w!("Cache-Control: no-store"),
        )?;
        let mut token = 0;
        webview.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let url = args.Request().and_then(|request| {
                        let mut uri = PWSTR::null();
                        request.Uri(&mut uri)?;
                        Ok(take_pwstr(uri))
                    });
                    let parsed = url.ok().and_then(|uri| Url::parse(&uri).ok());
                    let permitted = parsed.as_ref().is_some_and(|url| {
                        url.origin() == origin
                            && url.username().is_empty()
                            && url.password().is_none()
                    });
                    if !permitted {
                        args.SetResponse(&denied)?;
                        if parsed.is_some_and(|url| url.host_str() == Some("127.0.0.1")) {
                            println!("blocked-other-loopback-resource");
                        }
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        Ok(())
    }
}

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
    let mut args = std::env::args_os().skip(1).peekable();
    let create_owned_launcher = args.peek().is_some_and(|arg| arg == "--owned-launcher");
    let launcher_paths = if create_owned_launcher {
        args.next();
        Some((
            PathBuf::from(args.next().ok_or("expected the fixture launcher path")?),
            PathBuf::from(args.next().ok_or("expected the fixture data root")?),
        ))
    } else {
        None
    };
    let port = args
        .next()
        .and_then(|value| value.into_string().ok())
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|port| *port != 0 || create_owned_launcher)
        .ok_or("expected a loopback fixture port")?;
    let profile = args
        .next()
        .map(PathBuf::from)
        .ok_or("expected a fixture profile path")?;
    let mut tray_mode = false;
    let mut editor_ui = false;
    let export_dir = match args.next().as_deref() {
        None => None,
        Some(value) if value == "--tray" => {
            tray_mode = true;
            None
        }
        Some(value) if value == "--editor-ui" => {
            editor_ui = true;
            if args.peek().is_some_and(|value| value == "--tray") {
                args.next();
                tray_mode = true;
            }
            None
        }
        Some(value) if value == "--graph-io" => {
            let dir = args
                .next()
                .map(PathBuf::from)
                .ok_or("expected fixture export directory")?;
            if !dir.is_absolute() || !dir.is_dir() {
                return Err("expected an existing absolute fixture export directory".into());
            }
            Some(dir)
        }
        _ => return Err("expected optional --tray, --editor-ui, or --graph-io DIRECTORY".into()),
    };
    if !profile.is_absolute()
        || args.next().is_some()
        || (create_owned_launcher && (tray_mode || editor_ui || export_dir.is_some()))
    {
        return Err("expected an absolute fixture profile path and optional fixture mode".into());
    }
    let (owned_launcher, target) = if let Some((executable, data)) = launcher_paths {
        require_available_runtime()?;
        let (launcher, target) = launcher::Launcher::start(&executable, &data, port)?;
        println!("launcher-ready:{target}");
        (Some(launcher), target)
    } else {
        (None, Url::parse(&format!("http://127.0.0.1:{port}/"))?)
    };
    let origin = target.origin();
    let allowed = target.clone();
    let graph_io = export_dir.map(|dir| Arc::new(graph_io::GraphIo::new(target.clone(), dir)));
    let ready = Arc::new(AtomicBool::new(false));
    let navigation_ready = Arc::clone(&ready);

    let setup_launcher = owned_launcher.clone();
    let application = tauri::Builder::default()
        .setup(move |app| {
            if let Some(launcher) = setup_launcher.as_ref() {
                launcher.clone().watch(app.handle().clone());
            }
            let download_fixture = graph_io.clone();
            let graph_mode = graph_io.is_some();
            let builder =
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
                            } else if url.scheme() == "diyime-fixture-305" {
                                println!("blocked-external-fixture-navigation");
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
                    .on_download(move |_, event| {
                        download_fixture
                            .as_ref()
                            .is_some_and(|fixture| fixture.download(event))
                    })
                    .on_document_title_changed(move |_, title| {
                        if title == "DIY_IME2 — グラフエディター" {
                            println!("editor-document-loaded");
                        } else if (graph_mode && title.starts_with("graph-fixture-error:"))
                            || (editor_ui && title.starts_with("editor-ui:"))
                        {
                            println!("{title}");
                        }
                    })
                    .on_page_load(move |_, event| {
                        if event.event() == PageLoadEvent::Finished
                            && event.url().origin() == allowed.origin()
                        {
                            println!("fixture-loaded");
                        }
                    });
            let window = match builder.build() {
                Ok(window) => window,
                Err(error) => {
                    eprintln!("desktop window startup failed: {error}");
                    app.handle().exit(1);
                    return Ok(());
                }
            };
            let view = window.clone();
            let app = app.handle().clone();
            if tray_mode {
                if let Err(error) = tray::install(&app, &window) {
                    eprintln!("tray startup failed: {error}");
                    app.exit(1);
                    return Ok(());
                }
            }
            let failure = app.clone();
            window.with_webview(move |platform| {
                let setup = (|| -> Result<(), Box<dyn Error>> {
                    let webview = unsafe { platform.controller().CoreWebView2()? };
                    restrict_webview(&webview)?;
                    restrict_http_requests(&webview, &platform.environment(), &target)?;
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
                if let Some(launcher) = setup_launcher {
                    let mut command = String::new();
                    let _ = io::stdin().read_line(&mut command);
                    launcher.stop();
                } else if tray_mode {
                    tray::run_controls(window, editor_ui);
                } else if let Some(fixture) = graph_io {
                    fixture.run_controls(window);
                } else if editor_ui {
                    match run_editor_ui(window) {
                        Ok(()) => app.exit(0),
                        Err(error) => {
                            eprintln!("editor UI fixture failed: {error}");
                            app.exit(1);
                        }
                    }
                } else {
                    let mut line = String::new();
                    let _ = io::stdin().read_line(&mut line);
                    app.exit(0);
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!());
    match application {
        Ok(application) => application.run(move |_, event| {
            if let (tauri::RunEvent::Exit, Some(launcher)) = (event, &owned_launcher) {
                launcher.stop();
            }
        }),
        Err(error) => {
            if let Some(launcher) = owned_launcher {
                launcher.stop();
            }
            return Err(error.into());
        }
    }
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
