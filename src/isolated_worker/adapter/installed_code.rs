//! Official compiled module installed into a protected location.
//!
//! The persistent cache (#233) is writable by the user, so a same-user process
//! could replace it. This file is instead placed by the installer next to the
//! Host configuration, under a directory that a standard user cannot change
//! (for example `Program Files`). The Host uses it only after confirming that
//! this process can neither write nor delete the file and can neither add to
//! nor delete its directory; otherwise it is ignored and the Host compiles as
//! before. Development setups keep using the opt-in cache.
//!
//! Format (#291, one entry per pinned official module): magic, the
//! little-endian entry count, then for each entry the identity length (u32),
//! the identity, the code length (u64) and the code. The identity binds the
//! Worker, runtime, module and policy exactly as the persistent cache does;
//! any mismatch is a miss. Only the matching entry's code is read.
use super::{code_cache::MAX_CODE, fail};
use crate::node::CoreError;
use std::{
    fs::{File, OpenOptions},
    io::{ErrorKind, Read, Seek, SeekFrom, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

const MAGIC: &[u8; 8] = b"DIYIC002";
/// The pinned official modules: the standard bundle and the frozen shared one.
const MAX_ENTRIES: usize = 256;
const MAX_IDENTITY: usize = 4096;
/// File name next to the Host configuration.
pub(in crate::isolated_worker) const FILE_NAME: &str = "official-compiled.bin";
const DELETE: u32 = 0x0001_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;

pub(in crate::isolated_worker) struct InstalledCode {
    path: PathBuf,
}

impl InstalledCode {
    pub(in crate::isolated_worker) fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Verified code for exactly this identity from a protected file, or None.
    pub(in crate::isolated_worker) fn load(&self, identity: &str) -> Option<Vec<u8>> {
        if !protected(&self.path) {
            return None;
        }
        find(File::open(&self.path).ok()?, identity)
    }
}

fn find(mut file: impl Read + Seek, identity: &str) -> Option<Vec<u8>> {
    let mut magic = [0u8; 8];
    file.read_exact(&mut magic).ok()?;
    if &magic != MAGIC {
        return None;
    }
    let mut word = [0u8; 4];
    file.read_exact(&mut word).ok()?;
    let count = u32::from_le_bytes(word) as usize;
    if count == 0 || count > MAX_ENTRIES {
        return None;
    }
    for _ in 0..count {
        file.read_exact(&mut word).ok()?;
        let length = u32::from_le_bytes(word) as usize;
        if length == 0 || length > MAX_IDENTITY {
            return None;
        }
        let mut stored = vec![0u8; length];
        file.read_exact(&mut stored).ok()?;
        let mut size = [0u8; 8];
        file.read_exact(&mut size).ok()?;
        let size = u64::from_le_bytes(size);
        if size == 0 || size > MAX_CODE as u64 {
            return None;
        }
        if stored == identity.as_bytes() {
            let mut code = vec![0u8; size as usize];
            file.read_exact(&mut code).ok()?;
            return Some(code);
        }
        file.seek(SeekFrom::Current(size as i64)).ok()?;
    }
    None
}

/// Write a new file (installer/preparation step). Fails if it exists.
pub(in crate::isolated_worker) fn write(
    path: &Path,
    entries: &[(String, Vec<u8>)],
) -> Result<(), CoreError> {
    let mut identities = std::collections::BTreeSet::new();
    if entries.is_empty()
        || entries.len() > MAX_ENTRIES
        || entries.iter().any(|(identity, code)| {
            identity.is_empty()
                || identity.len() > MAX_IDENTITY
                || code.is_empty()
                || code.len() > MAX_CODE
                || !identities.insert(identity)
        })
    {
        return Err(fail("installed-code", "installed code outside bounds"));
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| fail("installed-code", "installed code file unavailable"))?;
    let mut result = file
        .write_all(MAGIC)
        .and_then(|()| file.write_all(&(entries.len() as u32).to_le_bytes()));
    for (identity, code) in entries {
        result = result
            .and_then(|()| file.write_all(&(identity.len() as u32).to_le_bytes()))
            .and_then(|()| file.write_all(identity.as_bytes()))
            .and_then(|()| file.write_all(&(code.len() as u64).to_le_bytes()))
            .and_then(|()| file.write_all(code));
    }
    result
        .and_then(|()| file.sync_all())
        .map_err(|_| fail("installed-code", "installed code write failed"))
}

/// True only when this process can neither write nor delete the file, nor
/// create, delete or rename within its directory. Any probe that succeeds, or
/// fails for a reason other than access denial, makes the file untrusted.
fn protected(path: &Path) -> bool {
    let Some(directory) = path.parent() else {
        return false;
    };
    let denied = |access: u32, target: &Path| {
        matches!(
            OpenOptions::new()
                .access_mode(access)
                .share_mode(7)
                .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS for directories
                .open(target),
            Err(error) if error.kind() == ErrorKind::PermissionDenied
        )
    };
    if !path.is_file() || !denied(GENERIC_WRITE, path) || !denied(DELETE, path) {
        return false;
    }
    if !denied(DELETE, directory) {
        return false;
    }
    // Adding a file to the directory must be refused too.
    let probe = directory.join(format!(".diyime-write-probe-{}", std::process::id()));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&probe);
            false
        }
        Err(error) => error.kind() == ErrorKind::PermissionDenied,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_format_round_trips_and_rejects_other_identities() {
        let directory = std::env::temp_dir().join(format!(
            "diyime-installed-code-{}-{}",
            std::process::id(),
            super::super::super::nonce_hex().unwrap()
        ));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join(FILE_NAME);
        let entries = vec![
            ("identity-a".to_owned(), b"code-a".to_vec()),
            ("identity-b".to_owned(), b"code-bb".to_vec()),
        ];
        write(&path, &entries).unwrap();
        assert!(write(&path, &entries).is_err(), "never overwrites");
        let bytes = std::fs::read(&path).unwrap();
        let read = |identity| find(std::io::Cursor::new(&bytes), identity);
        assert_eq!(read("identity-a"), Some(b"code-a".to_vec()));
        assert_eq!(read("identity-b"), Some(b"code-bb".to_vec()));
        assert_eq!(read("identity-c"), None);
        assert_eq!(read("identity"), None);
        assert_eq!(
            find(
                std::io::Cursor::new(&bytes[..bytes.len() - 1]),
                "identity-b"
            ),
            None
        );
        assert_eq!(find(std::io::Cursor::new(b"DIYIC001"), "identity-a"), None);
        let duplicate = directory.join("duplicate.bin");
        assert!(write(&duplicate, &[entries[0].clone(), entries[0].clone()]).is_err());
        assert!(write(&duplicate, &[]).is_err());
        // A user-writable temporary directory is never trusted.
        let installed = InstalledCode::new(path.clone());
        assert_eq!(installed.load("identity-a"), None);
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    #[ignore = "requires an administrator-protected directory such as Program Files"]
    fn a_protected_installed_file_is_trusted() {
        let path = PathBuf::from(std::env::var_os("DIY_INSTALLED_CODE").expect("installed file"));
        assert!(protected(&path));
    }
}
