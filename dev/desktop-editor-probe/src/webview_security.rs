use url::Url;
use webview2_com::{
    take_pwstr, LaunchingExternalUriSchemeEventHandler,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2, ICoreWebView2Environment, ICoreWebView2_18, ICoreWebView2_22,
        COREWEBVIEW2_PERMISSION_STATE_DENY, COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
    },
    NavigationStartingEventHandler, PermissionRequestedEventHandler,
    WebMessageReceivedEventHandler, WebResourceRequestedEventHandler,
};
use windows::Win32::System::Com::IStream;
use windows_core::{w, Interface, HSTRING, PWSTR};

/// `key` is the per-launch API key (#524). It is added only to permitted requests for the
/// launched server's own origin and is never visible to page JavaScript.
pub fn restrict_http_requests(
    webview: &ICoreWebView2,
    environment: &ICoreWebView2Environment,
    target: &Url,
    key: Option<&str>,
    trace: bool,
) -> windows_core::Result<()> {
    let origin = target.origin();
    let key = key.map(HSTRING::from);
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
                        if trace && parsed.is_some_and(|url| url.host_str() == Some("127.0.0.1")) {
                            println!("blocked-other-loopback-resource");
                        }
                    } else if let Some(key) = &key {
                        args.Request()?
                            .Headers()?
                            .SetHeader(w!("X-DIY-IME-Key"), key)?;
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        Ok(())
    }
}

pub fn restrict_webview(webview: &ICoreWebView2, trace: bool) -> windows_core::Result<()> {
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
            &WebMessageReceivedEventHandler::create(Box::new(move |_, _| {
                if trace {
                    println!("unexpected-web-message");
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview.add_FrameNavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    args.SetCancel(true)?;
                    if trace {
                        println!("blocked-frame");
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        webview
            .cast::<ICoreWebView2_18>()?
            .add_LaunchingExternalUriScheme(
                &LaunchingExternalUriSchemeEventHandler::create(Box::new(move |_, args| {
                    if let Some(args) = args {
                        args.SetCancel(true)?;
                        if trace {
                            println!("blocked-external-scheme");
                        }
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
        if trace {
            let mut browser_pid = 0;
            webview.BrowserProcessId(&mut browser_pid)?;
            println!("browser-pid:{browser_pid}");
            println!("restrictions-installed");
        }
        Ok(())
    }
}
