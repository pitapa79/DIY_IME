use std::{
    error::Error,
    io::{BufRead, BufReader, Read},
    os::windows::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::Duration,
};
use tauri::{AppHandle, Url};

const CREATE_NO_WINDOW: u32 = 0x08000000;
const READY_LIMIT: usize = 4096;

#[derive(Clone)]
pub struct Launcher(Arc<Mutex<Child>>);

impl Launcher {
    pub fn start(executable: &Path, data: &Path, port: u16) -> Result<(Self, Url), Box<dyn Error>> {
        if !executable.is_absolute() || !data.is_absolute() {
            return Err("expected absolute launcher and synthetic data paths".into());
        }
        let mut child = Command::new(executable)
            .args(["--no-browser", "--port", &port.to_string(), "--data-root"])
            .arg(data)
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().expect("launcher stdout is piped");
        let launcher = Self(Arc::new(Mutex::new(child)));
        let (ready, result) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut line = String::new();
            let read = BufReader::new(stdout)
                .take((READY_LIMIT + 1) as u64)
                .read_line(&mut line);
            let _ = ready.send(read.map(|bytes| (bytes, line)));
        });
        let target = (|| -> Result<Url, Box<dyn Error>> {
            let (bytes, line) = result.recv_timeout(Duration::from_secs(15))??;
            if !line.ends_with('\n') || bytes > READY_LIMIT {
                return Err("invalid launcher ready reply".into());
            }
            let prefix = "{\"url\":\"http://127.0.0.1:";
            let assigned = line
                .trim_end_matches(['\r', '\n'])
                .strip_prefix(prefix)
                .and_then(|value| value.strip_suffix("/\"}"))
                .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))
                .ok_or("launcher ready reply did not contain an exact loopback URL")?
                .parse::<u16>()?;
            if assigned == 0 || (port != 0 && assigned != port) {
                return Err("launcher reported an unexpected port".into());
            }
            Ok(Url::parse(&format!("http://127.0.0.1:{assigned}/"))?)
        })();
        match target {
            Ok(target) => Ok((launcher, target)),
            Err(error) => {
                launcher.stop();
                Err(error)
            }
        }
    }

    /// This is the original handle returned by spawn, even if its PID is reused.
    pub fn stop(&self) {
        let mut child = self.0.lock().expect("launcher mutex");
        if matches!(child.try_wait(), Ok(None)) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    pub fn watch(self, app: AppHandle) {
        thread::spawn(move || loop {
            let status = self.0.lock().expect("launcher mutex").try_wait();
            let code = match status {
                Ok(None) => {
                    thread::sleep(Duration::from_millis(50));
                    continue;
                }
                Ok(Some(status)) => {
                    println!("owned-launcher-exited:{}", status.code().unwrap_or(-1));
                    i32::from(!status.success())
                }
                Err(error) => {
                    eprintln!("cannot observe launcher exit: {error}");
                    1
                }
            };
            app.exit(code);
            break;
        });
    }
}
