//! ローカル推論Worker（#310、仕様は docs/security/local-inference-proposal.md）。
//!
//! llama.cpp の公式ビルド済みDLL（版とSHA-256を固定）を読み込み、処理ノードに渡す
//! 2つの操作だけを提供する。
//! - `verify`：下書き（候補）の各トークンが、モデルの最も確からしいトークンと一致するか
//! - `generate`：接頭を固定した貪欲生成
//!
//! このクレートは推論そのものと枠付き通信だけを持つ。隔離起動（AppContainer・Job）、
//! 同意、モデルの登録は本体側の別段階で扱う。

pub mod gguf;
pub mod pinned;
pub mod protocol;

#[cfg(windows)]
pub mod llama;
#[cfg(windows)]
pub mod registry;
#[cfg(windows)]
mod sha256;
#[cfg(windows)]
pub use sha256::sha256_file;
