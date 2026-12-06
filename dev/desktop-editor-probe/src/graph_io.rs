use std::{
    io::{self, BufRead},
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};
use tauri::{webview::DownloadEvent, Manager, Url, WebviewWindow};

const FILE_NAME: &str = "probe-graph.json";
const EDIT_GRAPH: &str = include_str!("graph_io.js");
const SAVE_GRAPH: &str = "document.querySelectorAll('.file-actions button').forEach(button => {
    if (button.textContent.trim() === '保存') button.click();
});";

pub struct GraphIo {
    origin: Url,
    destination: PathBuf,
    armed: AtomicBool,
}

impl GraphIo {
    pub fn new(origin: Url, export_dir: PathBuf) -> Self {
        Self {
            origin,
            destination: export_dir.join(FILE_NAME),
            armed: AtomicBool::new(false),
        }
    }

    fn is_editor_blob(&self, url: &Url) -> bool {
        url.scheme() == "blob" && url.origin() == self.origin.origin()
    }

    pub fn download(&self, event: DownloadEvent<'_>) -> bool {
        match event {
            DownloadEvent::Requested { url, destination }
                if self.is_editor_blob(&url)
                    && destination
                        .file_name()
                        .is_some_and(|name| name == FILE_NAME) =>
            {
                if self.armed.swap(false, Ordering::AcqRel) && !self.destination.exists() {
                    *destination = self.destination.clone();
                    println!("graph-download-allowed");
                    true
                } else {
                    println!("graph-download-denied");
                    false
                }
            }
            DownloadEvent::Finished { url, path, success }
                if self.is_editor_blob(&url) && path.as_ref() == Some(&self.destination) =>
            {
                println!("graph-download-finished:{success}");
                false
            }
            _ => false,
        }
    }

    // Only the local test driver can arm a download. The page has no native IPC.
    pub fn run_controls(&self, window: WebviewWindow) {
        let app = window.app_handle();
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            let script = match line.as_str() {
                "edit-and-try-save" => EDIT_GRAPH,
                "save-once" => {
                    self.armed.store(true, Ordering::Release);
                    SAVE_GRAPH
                }
                "try-save" => SAVE_GRAPH,
                _ => {
                    eprintln!("unknown graph fixture control");
                    app.exit(1);
                    return;
                }
            };
            if let Err(error) = window.eval(script) {
                eprintln!("graph fixture failed: {error}");
                app.exit(1);
                return;
            }
        }
        app.exit(0);
    }
}
