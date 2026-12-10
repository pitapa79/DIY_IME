//! ローカル推論Worker。標準入出力の枠付き通信で、親とだけ話す。
//!
//! 使い方：`diy-ime2-inference-worker --runtime <固定DLLのフォルダー> --model <モデル>
//! --profile zenz [--threads N] [--context N]`
//! 自己点検（モデルなし）：`diy-ime2-inference-worker --runtime <フォルダー> --self-check`
//!
//! 隔離（AppContainer・Job・継承ハンドル）は親が起動時に行う（#310 の第2段階）。この
//! 実行ファイル自体はネットワークもファイル書き込みも行わない。

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use std::{io, path::PathBuf, process::ExitCode};

    use diy_ime2_inference::{
        llama::{Engine, ModelProfile, Options, self_check},
        protocol::{Response, parse_request, read_frame, write_frame},
    };

    let mut runtime = None;
    let mut model = None;
    let mut profile = None;
    let mut options = Options::default();
    let mut check = false;
    let mut arguments = std::env::args().skip(1);
    while let Some(flag) = arguments.next() {
        if flag == "--self-check" {
            check = true;
            continue;
        }
        let Some(value) = arguments.next() else {
            return ExitCode::from(2);
        };
        match flag.as_str() {
            "--runtime" => runtime = Some(PathBuf::from(value)),
            "--model" => model = Some(PathBuf::from(value)),
            "--profile" => profile = ModelProfile::parse(&value),
            "--threads" => match value.parse() {
                Ok(threads) => options.threads = threads,
                Err(_) => return ExitCode::from(2),
            },
            "--context" => match value.parse() {
                Ok(context) => options.context = context,
                Err(_) => return ExitCode::from(2),
            },
            _ => return ExitCode::from(2),
        }
    }
    if check {
        // モデルなしの自己点検：固定DLLの照合・読み込み・配置の確認だけを行って終了する。
        return match runtime.as_deref().map(self_check) {
            Some(Ok(())) => ExitCode::SUCCESS,
            Some(Err(error)) => {
                eprintln!("inference worker: self-check failed: {error:?}");
                ExitCode::from(3)
            }
            None => ExitCode::from(2),
        };
    }
    let (Some(runtime), Some(model), Some(profile)) = (runtime, model, profile) else {
        return ExitCode::from(2);
    };
    let engine = match Engine::open(&runtime, &model, profile, options) {
        Ok(engine) => engine,
        Err(error) => {
            eprintln!("inference worker: load failed: {error:?}");
            return ExitCode::from(3);
        }
    };
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    loop {
        let body = match read_frame(&mut input) {
            Ok(Some(body)) => body,
            Ok(None) => return ExitCode::SUCCESS,
            Err(_) => return ExitCode::from(4),
        };
        let response = match parse_request(&body) {
            Ok(request) => engine.handle(&request),
            Err(code) => Response::Error { code },
        };
        let Ok(reply) = serde_json::to_vec(&response) else {
            return ExitCode::from(4);
        };
        if write_frame(&mut output, &reply).is_err() {
            return ExitCode::from(4);
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("the local inference worker supports Windows only");
    std::process::exit(2);
}
