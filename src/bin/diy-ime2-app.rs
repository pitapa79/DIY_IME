#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(all(windows, target_arch = "x86_64"))]
mod application {
    use serde::Deserialize;
    use std::{
        ffi::OsString,
        io::{BufRead, BufReader, Read, Write},
        os::windows::{ffi::OsStrExt, io::AsRawHandle, process::CommandExt},
        path::{Path, PathBuf},
        process::{Child, ChildStdin, Command, ExitStatus, Stdio},
        time::Duration,
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
            QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
        },
    };
    const NO_WINDOW: u32 = 0x08000000;
    struct ApplicationJob(HANDLE);
    impl ApplicationJob {
        fn new() -> Result<Self, ()> {
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                return Err(());
            }
            let job = Self(handle);
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of_val(&info) as u32,
                )
            } == 0
            {
                return Err(());
            }
            Ok(job)
        }
        fn assign(&self, child: &Child) -> Result<(), ()> {
            if unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle()) } == 0 {
                Err(())
            } else {
                Ok(())
            }
        }
    }
    impl Drop for ApplicationJob {
        fn drop(&mut self) {
            // Fail closed on unexpected application/launcher exit. The inner Worker
            // keeps its own AppContainer/Job policy; this is application ownership.
            loop {
                unsafe {
                    TerminateJobObject(self.0, 1);
                }
                let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION =
                    unsafe { std::mem::zeroed() };
                if unsafe {
                    QueryInformationJobObject(
                        self.0,
                        JobObjectBasicAccountingInformation,
                        (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                        std::mem::size_of_val(&info) as u32,
                        std::ptr::null_mut(),
                    )
                } != 0
                    && info.ActiveProcesses == 0
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Ready {
        url: String,
        /// Per-launch API key (#524). Passed on only over the desktop child's private pipe.
        key: String,
    }
    fn access_key(key: &str) -> bool {
        key.len() == 43
            && key
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    }
    fn local_url(url: &str) -> bool {
        url.strip_prefix("http://127.0.0.1:")
            .and_then(|s| s.strip_suffix('/'))
            .is_some_and(|port| {
                !port.is_empty()
                    && port.bytes().all(|c| c.is_ascii_digit())
                    && port.parse::<u16>().is_ok_and(|p| p != 0)
            })
    }
    const DESKTOP_REPORTED_ERROR: i32 = 2;

    struct Desktop {
        input: ChildStdin,
        child: Child,
        _job: ApplicationJob,
    }

    impl Desktop {
        fn start(root: &Path, data: &Path) -> Result<Option<Self>, ()> {
            let job = ApplicationJob::new()?;
            let mut command = Command::new(root.join("bin/diy-ime2-desktop-editor.exe"));
            command
                .arg(data.join("desktop-webview"))
                .current_dir(root)
                .creation_flags(NO_WINDOW)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            for (name, _) in std::env::vars_os() {
                if name
                    .to_string_lossy()
                    .to_ascii_uppercase()
                    .starts_with("WEBVIEW2_")
                {
                    command.env_remove(name);
                }
            }
            let mut child = command.spawn().map_err(|_| ())?;
            if job.assign(&child).is_err() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(());
            }
            let mut input = child.stdin.take().ok_or(())?;
            input.write_all(b"START\n").map_err(|_| ())?;
            let mut ready = String::new();
            BufReader::new(child.stdout.take().ok_or(())?)
                .take(16)
                .read_line(&mut ready)
                .map_err(|_| ())?;
            if ready == "READY\n" || ready == "READY\r\n" {
                return Ok(Some(Self {
                    input,
                    child,
                    _job: job,
                }));
            }
            drop(input);
            let status = child.wait().map_err(|_| ())?;
            if status.code() == Some(DESKTOP_REPORTED_ERROR) {
                Ok(None)
            } else {
                Err(())
            }
        }

        fn finish(
            mut self,
            ready: &Ready,
            mut server: Child,
            server_input: ChildStdin,
        ) -> Result<bool, ()> {
            write!(self.input, "{}\n{}\n", ready.url, ready.key).map_err(|_| ())?;
            // The window owns the key; report only the address.
            let _ = writeln!(
                std::io::stdout(),
                "{}",
                serde_json::json!({ "url": ready.url })
            );
            let server_status = loop {
                if let Some(status) = self.child.try_wait().map_err(|_| ())? {
                    // Closing the original pipe requests the existing server shutdown.
                    drop(server_input);
                    return desktop_result(status, server.wait().map_err(|_| ())?);
                }
                if let Some(status) = server.try_wait().map_err(|_| ())? {
                    break status;
                }
                std::thread::sleep(Duration::from_millis(25));
            };
            drop(self.input);
            desktop_result(self.child.wait().map_err(|_| ())?, server_status)
        }
    }

    fn desktop_result(desktop: ExitStatus, server: ExitStatus) -> Result<bool, ()> {
        if desktop.code() == Some(DESKTOP_REPORTED_ERROR) {
            Ok(false)
        } else if desktop.success() && server.success() {
            Ok(true)
        } else {
            Err(())
        }
    }

    pub fn run() -> Result<bool, ()> {
        let executable = std::env::current_exe().map_err(|_| ())?;
        let root = executable.parent().ok_or(())?;
        let agent = cfg!(feature = "agent-editor");
        let mut data = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(())?).join(if agent {
            "DIY_IME_Agent"
        } else {
            "DIY_IME2"
        });
        let mut no_browser = false;
        let mut port = if agent { "5176" } else { "5175" }.to_string();
        let mut args = std::env::args_os().skip(1);
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--no-browser") => no_browser = true,
                Some("--data-root") if !agent => data = PathBuf::from(args.next().ok_or(())?),
                Some("--port") => {
                    port = args.next().and_then(|s| s.into_string().ok()).ok_or(())?;
                    if port.parse::<u16>().is_err() {
                        return Err(());
                    }
                }
                _ => return Err(()),
            }
        }
        if !data.is_absolute() {
            return Err(());
        }
        let desktop = if no_browser {
            None
        } else {
            let Some(desktop) = Desktop::start(root, &data)? else {
                return Ok(false);
            };
            Some(desktop)
        };
        let job = ApplicationJob::new()?;
        let mut child = Command::new(root.join("runtime/node.exe"))
            .arg(root.join("runtime/server.mjs"))
            .arg(root)
            .arg(data)
            .arg("--launcher")
            .arg(port)
            .current_dir(root)
            .env_remove("NODE_OPTIONS")
            .env_remove("NODE_PATH")
            .creation_flags(NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| ())?;
        if job.assign(&child).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(());
        }
        // The trusted server does not initialize/spawn a Host before this handshake,
        // so all application descendants belong to the job before they can start.
        let mut input = child.stdin.take().ok_or(())?;
        input.write_all(b"START\n").map_err(|_| ())?;
        let mut line = String::new();
        BufReader::new(child.stdout.take().ok_or(())?)
            .take(4097)
            .read_line(&mut line)
            .map_err(|_| ())?;
        if line.len() > 4096 {
            return Err(());
        }
        let ready: Ready = serde_json::from_str(&line).map_err(|_| ())?;
        if !local_url(&ready.url) || !access_key(&ready.key) {
            return Err(());
        }
        if let Some(desktop) = desktop {
            return desktop.finish(&ready, child, input);
        }
        // --no-browser: the parent that started this process is the only client.
        println!("{}", line.trim());
        let status = child.wait().map_err(|_| ())?;
        drop(input);
        if status.success() { Ok(true) } else { Err(()) }
    }
    pub fn failure() {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn MessageBoxW(
                window: HANDLE,
                text: *const u16,
                caption: *const u16,
                flags: u32,
            ) -> i32;
        }
        let text: Vec<u16> = OsString::from("アプリを起動・終了できませんでした。すでに開いている画面がないか確認し、もう一度起動してください。").encode_wide().chain(Some(0)).collect();
        let title: Vec<u16> = OsString::from("DIY_IME2")
            .encode_wide()
            .chain(Some(0))
            .collect();
        unsafe {
            MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), 0x10);
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;
        #[test]
        fn browser_target_is_only_an_exact_local_application_url() {
            assert!(local_url("http://127.0.0.1:5175/"));
            for url in [
                "https://127.0.0.1:5175/",
                "http://localhost:5175/",
                "http://127.0.0.1:0/",
                "http://127.0.0.1:65536/",
                "http://127.0.0.1:5175/path",
                "http://127.0.0.1:5175/?run=1",
                "http://127.0.0.1:5175/;start",
            ] {
                assert!(!local_url(url));
            }
        }
        #[test]
        fn access_key_is_exactly_one_unpadded_256_bit_value() {
            let key = "Aa0-_".repeat(9)[..43].to_string();
            assert!(access_key(&key));
            for key in [
                "",
                &key[1..],
                &(key.clone() + "A"),
                &(key[1..].to_string() + "\n"),
            ] {
                assert!(!access_key(key));
            }
            assert!(serde_json::from_str::<Ready>("{\"url\":\"http://127.0.0.1:1/\"}").is_err());
        }
    }
}
#[cfg(all(windows, target_arch = "x86_64"))]
fn main() {
    match application::run() {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(()) => {
            if std::env::args_os().any(|a| a == "--no-browser") {
                eprintln!("Application startup or shutdown failed");
            } else {
                application::failure();
            }
            std::process::exit(1);
        }
    }
}
#[cfg(not(all(windows, target_arch = "x86_64")))]
fn main() {
    eprintln!("Windows x64 required");
    std::process::exit(1);
}
