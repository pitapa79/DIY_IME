use std::io::{self, BufRead};

use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, WebviewWindow, WindowEvent,
};

fn show(window: &WebviewWindow) -> tauri::Result<()> {
    window.show()?;
    window.unminimize()?;
    window.set_focus()
}

fn show_editor(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("probe") {
        if let Err(error) = show(&window) {
            eprintln!("could not restore desktop window: {error}");
        }
    }
}

pub fn install(app: &AppHandle, window: &WebviewWindow) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open-editor", "エディターを開く", true, None::<&str>)?;
    let exit = MenuItem::with_id(app, "exit-probe", "終了", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &exit])?;
    let mut tray = TrayIconBuilder::new()
        .tooltip("DIY IME Desktop Probe")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open-editor" => show_editor(app),
            "exit-probe" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                show_editor(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;

    let view = window.clone();
    window.on_window_event(move |event| {
        // Report a close request as hidden only when the notification icon exists.
        if let WindowEvent::CloseRequested { api, .. } = event {
            match view.hide() {
                Ok(()) => api.prevent_close(),
                Err(error) => eprintln!("could not hide desktop window: {error}"),
            }
        }
    });
    println!("tray-installed");
    Ok(())
}

fn report_visibility(window: &WebviewWindow) -> tauri::Result<()> {
    println!(
        "tray-state:{}:{}",
        window.is_visible()?,
        window.is_minimized()?
    );
    Ok(())
}

// The probe driver owns stdin. These fixture actions do not expose a web command.
pub fn run_controls(window: WebviewWindow, editor_ui: bool) {
    let app = window.app_handle().clone();
    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let action = match line.as_str() {
            "status" => report_visibility(&window),
            "close" => window.close(),
            "show" => show(&window),
            "minimize" => window.minimize(),
            "memory" => crate::memory::report(&window),
            "verify-editor-ui" if editor_ui => window.eval(crate::EDITOR_UI_SCRIPT),
            "quit" => break,
            _ => {
                eprintln!("unknown tray fixture control");
                app.exit(1);
                return;
            }
        };
        if let Err(error) = action {
            eprintln!("tray fixture failed: {error}");
            app.exit(1);
            return;
        }
    }
    app.exit(0);
}
