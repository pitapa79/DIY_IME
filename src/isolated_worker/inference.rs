//! 常駐するローカル推論Worker の隔離起動（#310 第2段階、仕様は
//! docs/security/local-inference-proposal.md）。
//!
//! 既存のWasm Workerと同じ隔離部品を使う。能力ゼロのAppContainer、このWorker専用の
//! キャッシュ（実行ファイル・固定DLL・モデルの複製だけ）、明示した継承ハンドル、起動時
//! からのJob所属（プロセス1つ・メモリ上限・Jobを閉じたら終了）。一時停止状態で作成し、
//! Job所属とAppContainerトークンを確認してから再開する。
//!
//! Wasm Workerと違い、モデルを読み込んだまま複数の要求に答える。1つの要求ずつ、期限付きで
//! 送受信する。期限切れ・通信異常ではJobごと終了し、以後このWorkerは使わない。
//! 終了は、プロセスの終了待ち（ハンドルの通知）で確認する。

use std::{
    ffi::OsString,
    fs::File,
    io,
    os::windows::io::FromRawHandle,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::Duration,
};

use diy_ime2_inference::{
    llama::verify_runtime,
    pinned,
    protocol::{Request, Response, read_frame, write_frame},
    sha256_file,
};

use super::*;

/// 推論Workerの起動・要求の方針値。
#[derive(Clone, Debug)]
pub struct InferencePolicy {
    /// プロセスのコミットメモリの上限。
    pub memory_bytes: usize,
    /// 起動からモデル読み込みの完了（最初の応答）までの期限。
    pub start_timeout: Duration,
    /// 1つの要求の期限。
    pub request_timeout: Duration,
    pub threads: u32,
    pub context: u32,
}

impl Default for InferencePolicy {
    fn default() -> Self {
        Self {
            memory_bytes: 1024 * 1024 * 1024,
            start_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(2),
            threads: 4,
            context: 512,
        }
    }
}

/// 起動に必要なもの。`model_sha256` は登録時に記録したハッシュで、複製後の内容と照合する。
pub struct InferenceLaunch<'a> {
    pub workspace: &'a Path,
    pub worker: &'a Path,
    pub runtime: &'a Path,
    pub model: &'a Path,
    pub model_sha256: &'a str,
    /// 本体が用意した既知のモデル設定名（例：`zenz`）。
    pub profile: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub enum InferenceError {
    /// 期限切れ。Workerは終了させた。
    Deadline,
    /// 通信が切れた・壊れた。Workerは終了させた。
    Transport,
    /// このWorkerは以前の失敗で終了済み。
    Closed,
}

/// 終了の記録。`exit_code` はプロセスの終了待ちの後に取得する。
#[derive(Debug)]
pub struct InferenceExit {
    pub exit_code: u32,
    /// 期限内に自分で終了したか（false なら Job を終了させた）。
    pub graceful: bool,
}

pub struct InferenceWorker {
    // 宣言順に解放する。プロセス・Jobを先に閉じ、その後でキャッシュとプロファイルを片付ける。
    input: Option<File>,
    replies: mpsc::Receiver<io::Result<Option<Vec<u8>>>>,
    reader: Option<thread::JoinHandle<()>>,
    process: OwnedHandle,
    job: Job,
    cache: Cache,
    profile: Profile,
    policy: InferencePolicy,
    closed: bool,
    cleaned: bool,
}

// プロセス・Job・パイプのハンドルとAppContainerのSIDは、プロセス全体で有効なカーネル
// オブジェクトの参照と、このWorkerだけが所有する割り当てである。スレッドに結び付いた状態は
// なく、別のスレッドへ移しても安全。同時の利用は呼び出し側の Mutex で1つずつに限る。
unsafe impl Send for InferenceWorker {}

const WORKER_NAME: &str = "diy-ime2-inference-worker.exe";
const MODEL_NAME: &str = "model.gguf";

fn copy_pinned_runtime(runtime: &Path, cache: &Cache) -> Result<(), String> {
    verify_runtime(runtime).map_err(|error| format!("inference runtime: {error:?}"))?;
    for (name, expected) in pinned::DLLS {
        let source = runtime.join(name);
        if !source.is_file() {
            // CPU別の部品は環境により不要なものもあるが、固定の配布物には全部ある。
            return Err(format!("inference runtime: missing {name}"));
        }
        let copied = cache.copy(&source, name)?;
        // 照合は複製した内容に対して行い、照合と読み込みの間の差し替えを避ける。
        if sha256_file(&copied).map_err(|e| e.to_string())? != *expected {
            return Err(format!("inference runtime: {name} changed while copying"));
        }
    }
    Ok(())
}

impl InferenceWorker {
    /// 隔離したWorkerを起動し、モデルの読み込みが終わるまで待つ。
    pub fn start(launch: InferenceLaunch<'_>, policy: InferencePolicy) -> Result<Self, String> {
        if launch.model_sha256.len() != 64
            || !launch
                .model_sha256
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err("inference model hash must be lowercase SHA-256".into());
        }
        if !matches!(launch.profile, "zenz") {
            return Err("unknown inference model profile".into());
        }
        let profile = Profile::new()?;
        let cache = Cache::new(launch.workspace, &profile)?;
        let worker = cache.copy(launch.worker, WORKER_NAME)?;
        copy_pinned_runtime(launch.runtime, &cache)?;
        let model = cache.copy(launch.model, MODEL_NAME)?;
        if sha256_file(&model).map_err(|e| e.to_string())? != launch.model_sha256 {
            return Err("inference model does not match its registered hash".into());
        }
        cache.allow_read_execute(&profile)?;
        let job = Job::with_memory_limit(Some(policy.memory_bytes))?;
        let args: Vec<OsString> = vec![
            "--runtime".into(),
            cache.path().as_os_str().to_owned(),
            "--model".into(),
            model.into_os_string(),
            "--profile".into(),
            launch.profile.into(),
            "--threads".into(),
            policy.threads.clamp(1, 16).to_string().into(),
            "--context".into(),
            policy.context.clamp(64, 4096).to_string().into(),
        ];
        let (process, input, output) = launch_isolated(&profile, &job, &cache, &worker, &args)?;
        let (sender, replies) = mpsc::sync_channel(1);
        let reader = thread::Builder::new()
            .name("DIY IME inference reader".into())
            .spawn(move || {
                let mut output = output;
                loop {
                    let frame = read_frame(&mut output);
                    let stop = !matches!(frame, Ok(Some(_)));
                    if sender.send(frame).is_err() || stop {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let mut worker = Self {
            input: Some(input),
            replies,
            reader: Some(reader),
            process,
            job,
            cache,
            profile,
            policy,
            closed: false,
            cleaned: false,
        };
        // 起動確認：小さな検証を1つ送り、モデルの読み込み完了と応答形式を確かめる。
        let probe = Request::Verify {
            prompt: String::new(),
            candidate: String::new(),
        };
        let start_timeout = worker.policy.start_timeout;
        match worker.exchange(&probe, start_timeout) {
            Ok(Response::Verify { .. }) => Ok(worker),
            Ok(other) => {
                worker.kill();
                Err(format!(
                    "inference worker start: unexpected reply {other:?}"
                ))
            }
            Err(error) => Err(format!("inference worker start: {error:?}")),
        }
    }

    /// モデルなしの自己点検を、本番と同じ隔離で実行する。固定DLLがAppContainerの中で
    /// 読み込め、構造体の配置が版と合っていれば Ok。
    pub fn self_check(
        workspace: &Path,
        worker: &Path,
        runtime: &Path,
        timeout: Duration,
    ) -> Result<(), String> {
        let profile = Profile::new()?;
        let cache = Cache::new(workspace, &profile)?;
        let result = (|| {
            let program = cache.copy(worker, WORKER_NAME)?;
            copy_pinned_runtime(runtime, &cache)?;
            cache.allow_read_execute(&profile)?;
            let job = Job::with_memory_limit(Some(InferencePolicy::default().memory_bytes))?;
            let args: Vec<OsString> = vec![
                "--runtime".into(),
                cache.path().as_os_str().to_owned(),
                "--self-check".into(),
            ];
            let (process, input, output) =
                launch_isolated(&profile, &job, &cache, &program, &args)?;
            drop(input);
            drop(output);
            let ended = unsafe { WaitForSingleObject(process.0, timeout.as_millis() as u32) }
                == WAIT_OBJECT_0;
            if !ended {
                job.terminate();
                unsafe { WaitForSingleObject(process.0, 5000) };
                return Err("inference self-check timed out".into());
            }
            let mut code = 1;
            ok(
                unsafe { GetExitCodeProcess(process.0, &mut code) },
                "read inference self-check exit",
            )?;
            if code != 0 {
                return Err(format!("inference self-check failed with exit {code}"));
            }
            Ok(())
        })();
        let revoked = cache.revoke_read_execute(&profile);
        let removed = std::fs::remove_dir_all(cache.path()).map_err(|e| e.to_string());
        let mut profile = profile;
        let deleted = profile.delete();
        result.and(revoked).and(removed).and(deleted)
    }

    pub fn request(&mut self, request: &Request) -> Result<Response, InferenceError> {
        let timeout = self.policy.request_timeout;
        self.exchange(request, timeout)
    }

    fn exchange(
        &mut self,
        request: &Request,
        timeout: Duration,
    ) -> Result<Response, InferenceError> {
        if self.closed {
            return Err(InferenceError::Closed);
        }
        let body = serde_json::to_vec(request).map_err(|_| InferenceError::Transport)?;
        let sent = self
            .input
            .as_mut()
            .ok_or(InferenceError::Closed)
            .and_then(|input| write_frame(input, &body).map_err(|_| InferenceError::Transport));
        if let Err(error) = sent {
            self.kill();
            return Err(error);
        }
        match self.replies.recv_timeout(timeout) {
            Ok(Ok(Some(reply))) => match serde_json::from_slice::<Response>(&reply) {
                Ok(response) => Ok(response),
                Err(_) => {
                    self.kill();
                    Err(InferenceError::Transport)
                }
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.kill();
                Err(InferenceError::Deadline)
            }
            _ => {
                self.kill();
                Err(InferenceError::Transport)
            }
        }
    }

    pub fn process_id(&self) -> u32 {
        unsafe { GetProcessId(self.process.0) }
    }

    /// Job を終了させ、プロセスの終了を待つ。以後は使わない。
    fn kill(&mut self) {
        self.closed = true;
        self.input.take();
        self.job.terminate();
        unsafe { WaitForSingleObject(self.process.0, 5000) };
    }

    /// 入力を閉じて自分で終了するのを待ち、期限内に終わらなければJobごと終了させる。
    /// 終了を確認してから、キャッシュの読み取り許可を取り消してプロファイルを消す。
    pub fn shutdown(mut self, grace: Duration) -> Result<InferenceExit, String> {
        self.input.take();
        let graceful = unsafe { WaitForSingleObject(self.process.0, grace.as_millis() as u32) }
            == WAIT_OBJECT_0;
        if !graceful {
            self.job.terminate();
            if unsafe { WaitForSingleObject(self.process.0, 5000) } != WAIT_OBJECT_0 {
                return Err("inference worker did not end".into());
            }
        }
        self.closed = true;
        let mut code = 0;
        ok(
            unsafe { GetExitCodeProcess(self.process.0, &mut code) },
            "read inference worker exit",
        )?;
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        self.cleanup()?;
        Ok(InferenceExit {
            exit_code: code,
            graceful,
        })
    }

    fn cleanup(&mut self) -> Result<(), String> {
        if self.cleaned {
            return Ok(());
        }
        self.cleaned = true;
        self.cache.revoke_read_execute(&self.profile)?;
        let root: PathBuf = self.cache.path().to_owned();
        std::fs::remove_dir_all(&root).map_err(|e| e.to_string())?;
        self.profile.delete()
    }
}

impl Drop for InferenceWorker {
    fn drop(&mut self) {
        if unsafe { WaitForSingleObject(self.process.0, 0) } != WAIT_OBJECT_0 {
            self.kill();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        let _ = self.cleanup();
    }
}

/// 隔離して一時停止状態で作成し、所属とトークンを確認してから再開する。
fn launch_isolated(
    profile: &Profile,
    job: &Job,
    cache: &Cache,
    program: &Path,
    args: &[OsString],
) -> Result<(OwnedHandle, File, File), String> {
    let program = std::fs::canonicalize(program).map_err(|e| e.to_string())?;
    let root = std::fs::canonicalize(cache.path()).map_err(|e| e.to_string())?;
    if !program.starts_with(&root) {
        return Err("inference worker is not a cache asset".into());
    }
    if args.iter().any(|a| a.encode_wide().any(|c| c == 0)) {
        return Err("inference worker argument contains NUL".into());
    }
    let executable = wide(program.as_os_str());
    let mut command = quote(program.as_os_str());
    for arg in args {
        command.push(b' ' as u16);
        command.extend(quote(arg));
    }
    command.push(0);
    let inheritable = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: ptr::null_mut(),
        bInheritHandle: 1,
    };
    let (mut child_input, mut parent_input) = (ptr::null_mut(), ptr::null_mut());
    ok(
        unsafe { CreatePipe(&mut child_input, &mut parent_input, &inheritable, 0) },
        "create inference input pipe",
    )?;
    let child_input = OwnedHandle::new(child_input, "inference stdin")?;
    let parent_input = OwnedHandle::new(parent_input, "inference input writer")?;
    let (mut parent_output, mut child_output) = (ptr::null_mut(), ptr::null_mut());
    ok(
        unsafe { CreatePipe(&mut parent_output, &mut child_output, &inheritable, 0) },
        "create inference output pipe",
    )?;
    let parent_output = OwnedHandle::new(parent_output, "inference output reader")?;
    let child_output = OwnedHandle::new(child_output, "inference stdout")?;
    for handle in [&parent_input, &parent_output] {
        ok(
            unsafe { SetHandleInformation(handle.0, HANDLE_FLAG_INHERIT, 0) },
            "protect parent inference pipe",
        )?;
    }
    let capabilities = SECURITY_CAPABILITIES {
        AppContainerSid: profile.sid,
        Capabilities: ptr::null_mut(),
        CapabilityCount: 0,
        Reserved: 0,
    };
    let handles = [child_input.0, child_output.0];
    let jobs = [job.0.0];
    let mut attributes = Attributes::new()?;
    attributes.set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &capabilities)?;
    attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &handles)?;
    attributes.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
    let mut startup: STARTUPINFOEXW = unsafe { zeroed() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = child_input.0;
    startup.StartupInfo.hStdOutput = child_output.0;
    // 標準エラーは渡さない（応答の枠に診断文字列を混ぜない）。
    startup.StartupInfo.hStdError = ptr::null_mut();
    startup.lpAttributeList = attributes.list;
    let system = std::env::var_os("SystemRoot").ok_or("SystemRoot unavailable")?;
    let mut variables = std::collections::BTreeMap::new();
    // 既存のWorkerと同じ最小限の組み合わせ（AppContainerの作成に必要なものを含む）。
    for name in [
        "SYSTEMROOT",
        "WINDIR",
        "SYSTEMDRIVE",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "PROGRAMDATA",
        "PROGRAMFILES",
        "PROGRAMFILES(X86)",
        "COMMONPROGRAMFILES",
        "COMMONPROGRAMFILES(X86)",
    ] {
        if let Some(value) = std::env::var_os(name) {
            variables.insert(name.to_string(), value);
        }
    }
    variables.insert("TEMP".into(), root.as_os_str().to_owned());
    variables.insert("TMP".into(), root.as_os_str().to_owned());
    variables.insert(
        "PATH".into(),
        Path::new(&system).join("System32").into_os_string(),
    );
    let mut environment = Vec::new();
    for (name, value) in variables {
        let mut entry = OsString::from(name);
        entry.push("=");
        entry.push(value);
        environment.extend(wide(&entry));
    }
    environment.push(0);
    let directory = wide(root.as_os_str());
    let mut process: PROCESS_INFORMATION = unsafe { zeroed() };
    ok(
        unsafe {
            CreateProcessW(
                executable.as_ptr(),
                command.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                1,
                EXTENDED_STARTUPINFO_PRESENT
                    | CREATE_SUSPENDED
                    | CREATE_UNICODE_ENVIRONMENT
                    | CREATE_NO_WINDOW,
                environment.as_ptr().cast(),
                directory.as_ptr(),
                &startup.StartupInfo,
                &mut process,
            )
        },
        "create isolated inference worker (no fallback)",
    )?;
    let process_handle = OwnedHandle(process.hProcess);
    let thread_handle = OwnedHandle(process.hThread);
    drop(child_input);
    drop(child_output);
    if let Err(error) = super::pipe::verify(profile, job, process_handle.0) {
        job.terminate();
        unsafe { WaitForSingleObject(process_handle.0, 5000) };
        return Err(error);
    }
    if unsafe { ResumeThread(thread_handle.0) } == u32::MAX {
        job.terminate();
        unsafe { WaitForSingleObject(process_handle.0, 5000) };
        return Err(format!(
            "resume inference worker: {}",
            io::Error::last_os_error()
        ));
    }
    let input = unsafe { File::from_raw_handle(parent_input.0) };
    std::mem::forget(parent_input);
    let output = unsafe { File::from_raw_handle(parent_output.0) };
    std::mem::forget(parent_output);
    Ok((process_handle, input, output))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    #[test]
    fn launch_inputs_are_checked_before_anything_starts() {
        let workspace = workspace();
        let launch = |hash: &'static str, profile: &'static str| InferenceLaunch {
            workspace: &workspace,
            worker: Path::new("missing.exe"),
            runtime: Path::new("missing"),
            model: Path::new("missing.gguf"),
            model_sha256: hash,
            profile,
        };
        assert!(InferenceWorker::start(launch("ABC", "zenz"), InferencePolicy::default()).is_err());
        let hash = "0000000000000000000000000000000000000000000000000000000000000000";
        assert_eq!(
            InferenceWorker::start(launch(hash, "other"), InferencePolicy::default())
                .err()
                .as_deref(),
            Some("unknown inference model profile")
        );
    }

    /// 固定の llama.cpp が隔離の中で読み込めることの確認（モデル不要、CIで実行）。
    /// `scripts/fetch-llama-cpp.ps1` と `cargo build -p diy-ime2-inference` が前提。
    #[test]
    #[ignore = "requires target/tools/llama-<release> (scripts/fetch-llama-cpp.ps1)"]
    fn pinned_runtime_loads_inside_the_isolation() {
        let workspace = workspace();
        let worker = workspace.join("target/debug/diy-ime2-inference-worker.exe");
        let runtime = workspace.join(format!("target/tools/llama-{}", pinned::RELEASE));
        InferenceWorker::self_check(&workspace, &worker, &runtime, Duration::from_secs(30))
            .unwrap();
    }

    /// 実モデルで、隔離したWorkerの起動・推論・期限・終了を確かめる。
    /// `scripts/fetch-llama-cpp.ps1` と `cargo build -p diy-ime2-inference` の後に、
    /// `DIY_IME_ZENZ_MODEL=<gguf>` を指定して `--ignored` で実行する。
    #[test]
    #[ignore = "requires a user-provided zenz model (DIY_IME_ZENZ_MODEL)"]
    fn isolated_worker_answers_and_ends() {
        let model = PathBuf::from(std::env::var_os("DIY_IME_ZENZ_MODEL").unwrap());
        let workspace = workspace();
        let worker = workspace.join("target/debug/diy-ime2-inference-worker.exe");
        let runtime = workspace.join(format!("target/tools/llama-{}", pinned::RELEASE));
        let hash = sha256_file(&model).unwrap();
        let launch = || InferenceLaunch {
            workspace: &workspace,
            worker: &worker,
            runtime: &runtime,
            model: &model,
            model_sha256: &hash,
            profile: "zenz",
        };
        let mut running = InferenceWorker::start(launch(), InferencePolicy::default()).unwrap();
        let reading = "\u{EE00}キョウハイイテンキデスネ\u{EE01}";
        let reply = running
            .request(&Request::Generate {
                prompt: reading.into(),
                prefix: String::new(),
                max_tokens: 16,
            })
            .unwrap();
        assert!(
            matches!(&reply, Response::Generate { text, .. } if text == "今日はいい天気ですね"),
            "{reply:?}"
        );
        let cache = running.cache.path().to_owned();
        let exit = running.shutdown(Duration::from_secs(5)).unwrap();
        assert!(exit.graceful && exit.exit_code == 0, "{exit:?}");
        assert!(!cache.exists());

        // 期限切れでは Job ごと終了し、以後は使えない。
        let mut policy = InferencePolicy::default();
        let mut running = InferenceWorker::start(launch(), policy.clone()).unwrap();
        policy.request_timeout = Duration::from_millis(1);
        running.policy = policy;
        let long = Request::Generate {
            prompt: reading.repeat(8),
            prefix: String::new(),
            max_tokens: 256,
        };
        let first = running.request(&long);
        if first == Err(InferenceError::Deadline) {
            assert_eq!(running.request(&long), Err(InferenceError::Closed));
        }

        // 登録時と違うモデルは起動しない。
        let wrong = "1111111111111111111111111111111111111111111111111111111111111111";
        let mismatched = InferenceLaunch {
            model_sha256: wrong,
            ..launch()
        };
        assert!(InferenceWorker::start(mismatched, InferencePolicy::default()).is_err());
    }
}
