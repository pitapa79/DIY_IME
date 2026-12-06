//! モデル登録時の GGUF 検査（#310 第3段階）。
//!
//! ヘッダーとメタデータだけを読み、形式・大きさ・モデル設定との整合を確かめる。重みは
//! 読まない。文字列・配列の長さ、項目数には上限を設け、壊れたファイルで大きな領域を
//! 確保しない。

use std::{
    fs::File,
    io::{self, BufReader, Read},
    path::Path,
};

/// 登録できるモデルファイルの上限（バイト）。
pub const MAX_MODEL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_KEYS: u64 = 4096;
const MAX_STRING_BYTES: u64 = 1024 * 1024;
const MAX_ARRAY_ITEMS: u64 = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSummary {
    pub architecture: String,
    pub name: Option<String>,
    pub context_length: Option<u64>,
    pub tokenizer_model: Option<String>,
    pub tokenizer_pre: Option<String>,
    pub vocabulary: u64,
    pub file_bytes: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ModelError {
    NotGguf,
    UnsupportedVersion(u32),
    TooLarge,
    Malformed,
    /// 本体が用意したモデル設定と合わない（例：zenz 設定に GPT-2 以外のモデル）。
    ProfileMismatch(&'static str),
    Io(String),
}

impl From<io::Error> for ModelError {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            Self::Malformed
        } else {
            Self::Io(error.to_string())
        }
    }
}

enum Value {
    Text(String),
    Unsigned(u64),
    Count(u64),
    Other,
}

struct Reader<R> {
    inner: R,
}

impl<R: Read> Reader<R> {
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N], ModelError> {
        let mut buffer = [0; N];
        self.inner.read_exact(&mut buffer)?;
        Ok(buffer)
    }
    fn u32(&mut self) -> Result<u32, ModelError> {
        Ok(u32::from_le_bytes(self.bytes()?))
    }
    fn u64(&mut self) -> Result<u64, ModelError> {
        Ok(u64::from_le_bytes(self.bytes()?))
    }
    fn string(&mut self) -> Result<String, ModelError> {
        let length = self.u64()?;
        if length > MAX_STRING_BYTES {
            return Err(ModelError::Malformed);
        }
        let mut buffer = vec![0; length as usize];
        self.inner.read_exact(&mut buffer)?;
        String::from_utf8(buffer).map_err(|_| ModelError::Malformed)
    }
    fn skip(&mut self, bytes: u64) -> Result<(), ModelError> {
        let copied = io::copy(&mut (&mut self.inner).take(bytes), &mut io::sink())?;
        if copied != bytes {
            return Err(ModelError::Malformed);
        }
        Ok(())
    }
    fn value(&mut self, kind: u32, depth: u8) -> Result<Value, ModelError> {
        let scalar = |kind: u32| match kind {
            0 | 1 | 7 => Some(1),
            2 | 3 => Some(2),
            4..=6 => Some(4),
            10..=12 => Some(8),
            _ => None,
        };
        Ok(match kind {
            8 => Value::Text(self.string()?),
            4 => Value::Unsigned(self.u32()? as u64),
            10 => Value::Unsigned(self.u64()?),
            9 => {
                if depth > 2 {
                    return Err(ModelError::Malformed);
                }
                let item = self.u32()?;
                let count = self.u64()?;
                if count > MAX_ARRAY_ITEMS {
                    return Err(ModelError::Malformed);
                }
                match scalar(item) {
                    Some(size) => self.skip(count * size)?,
                    None => {
                        for _ in 0..count {
                            self.value(item, depth + 1)?;
                        }
                    }
                }
                Value::Count(count)
            }
            other => {
                let size = scalar(other).ok_or(ModelError::Malformed)?;
                self.skip(size)?;
                Value::Other
            }
        })
    }
}

/// GGUF のヘッダーとメタデータを読んで要約する。
pub fn inspect(path: &Path) -> Result<ModelSummary, ModelError> {
    let file = File::open(path)?;
    let file_bytes = file.metadata()?.len();
    if file_bytes > MAX_MODEL_BYTES {
        return Err(ModelError::TooLarge);
    }
    let mut reader = Reader {
        inner: BufReader::new(file),
    };
    if &reader.bytes::<4>()? != b"GGUF" {
        return Err(ModelError::NotGguf);
    }
    let version = reader.u32()?;
    if !(2..=3).contains(&version) {
        return Err(ModelError::UnsupportedVersion(version));
    }
    let _tensors = reader.u64()?;
    let keys = reader.u64()?;
    if keys > MAX_KEYS {
        return Err(ModelError::Malformed);
    }
    let mut summary = ModelSummary {
        architecture: String::new(),
        name: None,
        context_length: None,
        tokenizer_model: None,
        tokenizer_pre: None,
        vocabulary: 0,
        file_bytes,
    };
    for _ in 0..keys {
        let key = reader.string()?;
        let kind = reader.u32()?;
        let value = reader.value(kind, 0)?;
        match (key.as_str(), value) {
            ("general.architecture", Value::Text(text)) => summary.architecture = text,
            ("general.name", Value::Text(text)) => summary.name = Some(text),
            ("tokenizer.ggml.model", Value::Text(text)) => summary.tokenizer_model = Some(text),
            ("tokenizer.ggml.pre", Value::Text(text)) => summary.tokenizer_pre = Some(text),
            ("tokenizer.ggml.tokens", Value::Count(count)) => summary.vocabulary = count,
            (key, Value::Unsigned(length)) if key.ends_with(".context_length") => {
                summary.context_length = Some(length)
            }
            _ => {}
        }
    }
    if summary.architecture.is_empty() {
        return Err(ModelError::Malformed);
    }
    Ok(summary)
}

/// zenz 設定（`ModelProfile::Zenz`）で使えるモデルか確かめる。
pub fn check_zenz(summary: &ModelSummary) -> Result<(), ModelError> {
    if summary.architecture != "gpt2" {
        return Err(ModelError::ProfileMismatch("architecture"));
    }
    if summary.tokenizer_model.as_deref() != Some("gpt2") {
        return Err(ModelError::ProfileMismatch("tokenizer"));
    }
    if !matches!(
        summary.tokenizer_pre.as_deref(),
        None | Some("gpt2-small-japanese-char" | "default" | "gpt2")
    ) {
        return Err(ModelError::ProfileMismatch("pre-tokenizer"));
    }
    if !(1..=65_536).contains(&summary.vocabulary) {
        return Err(ModelError::ProfileMismatch("vocabulary"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string(bytes: &mut Vec<u8>, text: &str) {
        bytes.extend((text.len() as u64).to_le_bytes());
        bytes.extend(text.as_bytes());
    }

    fn text_entry(bytes: &mut Vec<u8>, key: &str, value: &str) {
        string(bytes, key);
        bytes.extend(8u32.to_le_bytes());
        string(bytes, value);
    }

    fn sample(architecture: &str) -> Vec<u8> {
        let mut bytes = b"GGUF".to_vec();
        bytes.extend(3u32.to_le_bytes());
        bytes.extend(0u64.to_le_bytes());
        bytes.extend(6u64.to_le_bytes());
        text_entry(&mut bytes, "general.architecture", architecture);
        text_entry(&mut bytes, "general.name", "zenz-v3");
        string(&mut bytes, "gpt2.context_length");
        bytes.extend(4u32.to_le_bytes());
        bytes.extend(1024u32.to_le_bytes());
        text_entry(&mut bytes, "tokenizer.ggml.model", "gpt2");
        text_entry(&mut bytes, "tokenizer.ggml.pre", "gpt2-small-japanese-char");
        string(&mut bytes, "tokenizer.ggml.tokens");
        bytes.extend(9u32.to_le_bytes());
        bytes.extend(8u32.to_le_bytes());
        bytes.extend(2u64.to_le_bytes());
        string(&mut bytes, "<s>");
        string(&mut bytes, "あ");
        bytes
    }

    fn write(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("diy-ime-gguf-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn summarizes_metadata_and_checks_the_zenz_profile() {
        let path = write("ok", &sample("gpt2"));
        let summary = inspect(&path).unwrap();
        assert_eq!(summary.architecture, "gpt2");
        assert_eq!(summary.name.as_deref(), Some("zenz-v3"));
        assert_eq!(summary.context_length, Some(1024));
        assert_eq!(summary.vocabulary, 2);
        assert_eq!(check_zenz(&summary), Ok(()));
        std::fs::remove_file(&path).unwrap();
        let path = write("llama", &sample("llama"));
        assert_eq!(
            check_zenz(&inspect(&path).unwrap()),
            Err(ModelError::ProfileMismatch("architecture"))
        );
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn rejects_non_gguf_truncated_and_oversized_fields() {
        let path = write("text", b"not a model");
        assert_eq!(inspect(&path), Err(ModelError::NotGguf));
        std::fs::remove_file(&path).unwrap();
        let mut truncated = sample("gpt2");
        truncated.truncate(truncated.len() - 3);
        let path = write("truncated", &truncated);
        assert_eq!(inspect(&path), Err(ModelError::Malformed));
        std::fs::remove_file(&path).unwrap();
        let mut huge = b"GGUF".to_vec();
        huge.extend(3u32.to_le_bytes());
        huge.extend(0u64.to_le_bytes());
        huge.extend(1u64.to_le_bytes());
        huge.extend(u64::MAX.to_le_bytes());
        let path = write("huge", &huge);
        assert_eq!(inspect(&path), Err(ModelError::Malformed));
        std::fs::remove_file(&path).unwrap();
        let mut version = sample("gpt2");
        version[4] = 9;
        let path = write("version", &version);
        assert_eq!(inspect(&path), Err(ModelError::UnsupportedVersion(9)));
        std::fs::remove_file(&path).unwrap();
    }

    /// 実際の zenz モデルの要約（`DIY_IME_ZENZ_MODEL` 指定時）。
    #[test]
    #[ignore = "requires a user-provided zenz model (DIY_IME_ZENZ_MODEL)"]
    fn real_zenz_model_passes() {
        let model = std::env::var_os("DIY_IME_ZENZ_MODEL").unwrap();
        let summary = inspect(Path::new(&model)).unwrap();
        assert_eq!(check_zenz(&summary), Ok(()), "{summary:?}");
    }
}
