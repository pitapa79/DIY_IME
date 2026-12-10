//! 利用者が導入したモデルの登録簿（#310 第3段階）。
//!
//! 利用者が選んだファイルを本体の管理フォルダー（`<data>/models`）へ複製し、複製した内容の
//! SHA-256 で識別する。以後は元のファイルの変更や差し替えの影響を受けない。登録時に
//! GGUF の形式とモデル設定との整合を検査する。登録簿は一時ファイルに書いてから置き換える。

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    gguf::{self, ModelError},
    sha256_file,
};

const REGISTRY: &str = "models.json";
const MAX_LABEL_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelRecord {
    /// 複製した内容の SHA-256（小文字16進）。同意の対象にも含める。
    pub sha256: String,
    /// 本体が用意したモデル設定名（`zenz`）。
    pub profile: String,
    /// モデルのメタデータの名前、または元のファイル名。
    pub name: String,
    pub bytes: u64,
    /// 利用者が記録する入手元・ライセンスの覚え書き（任意）。
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    version: u32,
    models: Vec<ModelRecord>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RegistryError {
    Model(ModelError),
    UnknownProfile,
    NotAFile,
    Duplicate,
    NotFound,
    InvalidRegistry,
    Io(String),
}

impl From<io::Error> for RegistryError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

fn directory(data: &Path) -> PathBuf {
    data.join("models")
}

/// 登録済みモデルの複製の場所。
pub fn model_path(data: &Path, sha256: &str) -> Option<PathBuf> {
    (sha256.len() == 64
        && sha256
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
    .then(|| directory(data).join(format!("{sha256}.gguf")))
}

fn read(data: &Path) -> Result<Registry, RegistryError> {
    match fs::read(directory(data).join(REGISTRY)) {
        Ok(bytes) => {
            let registry: Registry =
                serde_json::from_slice(&bytes).map_err(|_| RegistryError::InvalidRegistry)?;
            if registry.version != 1 {
                return Err(RegistryError::InvalidRegistry);
            }
            Ok(registry)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Registry {
            version: 1,
            models: Vec::new(),
        }),
        Err(error) => Err(error.into()),
    }
}

fn write(data: &Path, registry: &Registry) -> Result<(), RegistryError> {
    let folder = directory(data);
    fs::create_dir_all(&folder)?;
    let temporary = folder.join(format!("{REGISTRY}.{}.tmp", std::process::id()));
    let mut file = fs::File::create(&temporary)?;
    file.write_all(&serde_json::to_vec_pretty(registry).map_err(io::Error::other)?)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temporary, folder.join(REGISTRY))?;
    Ok(())
}

pub fn list(data: &Path) -> Result<Vec<ModelRecord>, RegistryError> {
    Ok(read(data)?.models)
}

pub fn find(data: &Path, sha256: &str) -> Result<Option<ModelRecord>, RegistryError> {
    Ok(list(data)?
        .into_iter()
        .find(|record| record.sha256 == sha256))
}

/// モデルを登録する。`source` は利用者が選んだ通常のファイル（リンク・再解析点は不可）。
pub fn register(
    data: &Path,
    source: &Path,
    profile: &str,
    note: &str,
) -> Result<ModelRecord, RegistryError> {
    if profile != "zenz" {
        return Err(RegistryError::UnknownProfile);
    }
    let metadata = fs::symlink_metadata(source)?;
    if !metadata.file_type().is_file() {
        return Err(RegistryError::NotAFile);
    }
    let folder = directory(data);
    fs::create_dir_all(&folder)?;
    let staging = folder.join(format!("incoming-{}.tmp", std::process::id()));
    fs::copy(source, &staging)?;
    let result = (|| {
        // 検査とハッシュは複製した内容に対して行う。
        let summary = gguf::inspect(&staging).map_err(RegistryError::Model)?;
        gguf::check_zenz(&summary).map_err(RegistryError::Model)?;
        let sha256 = sha256_file(&staging)?;
        let mut registry = read(data)?;
        if registry.models.iter().any(|record| record.sha256 == sha256) {
            return Err(RegistryError::Duplicate);
        }
        let destination = model_path(data, &sha256).ok_or(RegistryError::InvalidRegistry)?;
        fs::rename(&staging, &destination)?;
        let fallback = source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let record = ModelRecord {
            sha256,
            profile: profile.into(),
            name: summary
                .name
                .unwrap_or(fallback)
                .chars()
                .take(MAX_LABEL_CHARS)
                .collect(),
            bytes: summary.file_bytes,
            note: note.chars().take(MAX_LABEL_CHARS).collect(),
        };
        registry.models.push(record.clone());
        if let Err(error) = write(data, &registry) {
            let _ = fs::remove_file(&destination);
            return Err(error);
        }
        Ok(record)
    })();
    let _ = fs::remove_file(&staging);
    result
}

/// 登録を解除し、複製を削除する。
pub fn remove(data: &Path, sha256: &str) -> Result<(), RegistryError> {
    let mut registry = read(data)?;
    let before = registry.models.len();
    registry.models.retain(|record| record.sha256 != sha256);
    if registry.models.len() == before {
        return Err(RegistryError::NotFound);
    }
    write(data, &registry)?;
    if let Some(path) = model_path(data, sha256) {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut bytes = b"GGUF".to_vec();
        bytes.extend(3u32.to_le_bytes());
        bytes.extend(0u64.to_le_bytes());
        bytes.extend(3u64.to_le_bytes());
        let text = |bytes: &mut Vec<u8>, key: &str, value: &str| {
            bytes.extend((key.len() as u64).to_le_bytes());
            bytes.extend(key.as_bytes());
            bytes.extend(8u32.to_le_bytes());
            bytes.extend((value.len() as u64).to_le_bytes());
            bytes.extend(value.as_bytes());
        };
        text(&mut bytes, "general.architecture", "gpt2");
        text(&mut bytes, "tokenizer.ggml.model", "gpt2");
        let key = "tokenizer.ggml.tokens";
        bytes.extend((key.len() as u64).to_le_bytes());
        bytes.extend(key.as_bytes());
        bytes.extend(9u32.to_le_bytes());
        bytes.extend(8u32.to_le_bytes());
        bytes.extend(1u64.to_le_bytes());
        bytes.extend(1u64.to_le_bytes());
        bytes.push(b'a');
        bytes
    }

    #[test]
    fn registers_lists_and_removes_a_copy_identified_by_hash() {
        let root = std::env::temp_dir().join(format!("diy-ime-models-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let source = root.join("user-model.gguf");
        fs::write(&source, sample()).unwrap();
        let data = root.join("data");
        let record = register(&data, &source, "zenz", "Hugging Face, CC-BY-SA 4.0").unwrap();
        assert_eq!(record.name, "user-model.gguf");
        assert_eq!(list(&data).unwrap(), vec![record.clone()]);
        let copy = model_path(&data, &record.sha256).unwrap();
        assert!(copy.is_file());
        // 元のファイルを変えても、登録した複製は変わらない。
        fs::write(&source, b"changed").unwrap();
        assert_eq!(sha256_file(&copy).unwrap(), record.sha256);
        fs::write(&source, sample()).unwrap();
        assert_eq!(
            register(&data, &source, "zenz", ""),
            Err(RegistryError::Duplicate)
        );
        assert_eq!(
            register(&data, &source, "other", ""),
            Err(RegistryError::UnknownProfile)
        );
        fs::write(&source, b"not a model").unwrap();
        assert!(matches!(
            register(&data, &source, "zenz", ""),
            Err(RegistryError::Model(ModelError::NotGguf))
        ));
        remove(&data, &record.sha256).unwrap();
        assert!(list(&data).unwrap().is_empty());
        assert!(!copy.exists());
        assert_eq!(remove(&data, &record.sha256), Err(RegistryError::NotFound));
        assert!(model_path(&data, "../escape").is_none());
        assert!(fs::read_dir(directory(&data)).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
        fs::remove_dir_all(&root).unwrap();
    }
}
