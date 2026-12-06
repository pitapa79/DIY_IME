//! 実際の zenz モデルで推論Workerを動かす試験（#310）。
//!
//! モデルは利用者が用意するため、通常は実行しない。次のように実行する。
//! `scripts/fetch-llama-cpp.ps1` を実行したうえで、
//! `DIY_IME_ZENZ_MODEL=<zenz-v3-small の gguf> cargo test -p diy-ime2-inference --test zenz -- --ignored`
#![cfg(windows)]

use std::{
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    time::Instant,
};

use diy_ime2_inference::protocol::{Response, read_frame, write_frame};

const INPUT: char = '\u{EE00}';
const OUTPUT: char = '\u{EE01}';

fn prompt(reading: &str) -> String {
    format!("{INPUT}{reading}{OUTPUT}")
}

fn exchange(requests: &[serde_json::Value]) -> Vec<Response> {
    let model = std::env::var_os("DIY_IME_ZENZ_MODEL").expect("DIY_IME_ZENZ_MODEL");
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let runtime = workspace.join("target/tools/llama-b13024");
    let mut child = Command::new(env!("CARGO_BIN_EXE_diy-ime2-inference-worker"))
        .args(["--runtime".as_ref(), runtime.as_os_str()])
        .args(["--model".as_ref(), model.as_os_str()])
        .args(["--profile", "zenz", "--threads", "4"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    let mut responses = Vec::new();
    for request in requests {
        let started = Instant::now();
        write_frame(&mut input, &serde_json::to_vec(request).unwrap()).unwrap();
        let body = read_frame(&mut output).unwrap().unwrap();
        eprintln!(
            "{} ms: {}",
            started.elapsed().as_millis(),
            String::from_utf8_lossy(&body)
        );
        responses.push(serde_json::from_slice(&body).unwrap());
    }
    input.flush().unwrap();
    drop(input);
    assert!(child.wait().unwrap().success());
    responses
}

#[test]
#[ignore = "requires a user-provided zenz model (DIY_IME_ZENZ_MODEL)"]
fn verifies_drafts_and_generates_a_conversion() {
    let reading = prompt("キョウハイイテンキデスネ");
    let responses = exchange(&[
        serde_json::json!({"method": "verify", "prompt": reading, "candidate": "今日はいい天気ですね"}),
        serde_json::json!({"method": "verify", "prompt": reading, "candidate": "京葉いい天気ですね"}),
        serde_json::json!({"method": "generate", "prompt": reading, "maxTokens": 16}),
        serde_json::json!({"method": "generate", "prompt": reading, "prefix": "今日は", "maxTokens": 8}),
        serde_json::json!({"method": "verify", "prompt": reading, "candidate": "x", "extra": 1}),
    ]);
    let Response::Verify {
        tokens,
        first_mismatch,
        end_logprob,
    } = &responses[0]
    else {
        panic!("{:?}", responses[0]);
    };
    assert_eq!(*first_mismatch, None, "{tokens:?}");
    assert!(tokens.iter().all(|token| token.logprob <= 0.0));
    assert!(end_logprob.is_finite());
    let Response::Verify {
        first_mismatch,
        tokens,
        ..
    } = &responses[1]
    else {
        panic!("{:?}", responses[1]);
    };
    assert_eq!(*first_mismatch, Some(0));
    assert_eq!(tokens[0].expected.as_deref(), Some("今"));
    let Response::Generate { text, .. } = &responses[2] else {
        panic!("{:?}", responses[2]);
    };
    assert!(text.starts_with("今日はいい天気ですね"), "{text}");
    let Response::Generate { text, .. } = &responses[3] else {
        panic!("{:?}", responses[3]);
    };
    assert!(text.starts_with("いい天気"), "{text}");
    assert!(matches!(responses[4], Response::Error { .. }));
}
