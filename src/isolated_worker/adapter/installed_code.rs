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
//! Format: magic, the little-endian identity length, the identity, the code.
//! The identity binds the Worker, runtime, module and policy exactly as the
//! persistent cache does; any mismatch is a miss.
use super::{code_cache::MAX_CODE, fail};
use crate::node::CoreError;
use std::{
    fs::{File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

const MAGIC: &[u8; 8] = b"DIYIC001";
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
        let mut bytes = Vec::new();
        File::open(&self.path)
            .ok()?
            .take((MAGIC.len() + 4 + MAX_IDENTITY + MAX_CODE + 1) as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        let (stored, code) = parse(&bytes)?;
        (stored == identity && !code.is_empty() && code.len() <= MAX_CODE).then(|| code.to_vec())
    }
}

fn parse(bytes: &[u8]) -> Option<(&str, &[u8])> {
    let rest = bytes.strip_prefix(MAGIC)?;
    let (length, rest) = rest.split_at_checked(4)?;
    let length = u32::from_le_bytes(length.try_into().ok()?) as usize;
    if length == 0 || length > MAX_IDENTITY {
        return None;
    }
    let (identity, code) = rest.split_at_checked(length)?;
    Some((std::str::from_utf8(identity).ok()?, code))
}

/// Write a new file (installer/preparation step). Fails if it exists.
pub(in crate::isolated_worker) fn write(
    path: &Path,
    identity: &str,
    code: &[u8],
) -> Result<(), CoreError> {
    if identity.is_empty()
        || identity.len() > MAX_IDENTITY
        || code.is_empty()
        || code.len() > MAX_CODE
    {
        return Err(fail("installed-code", "installed code outside bounds"));
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|_| fail("installed-code", "installed code file unavailable"))?;
    file.write_all(MAGIC)
        .and_then(|()| file.write_all(&(identity.len() as u32).to_le_bytes()))
        .and_then(|()| file.write_all(identity.as_bytes()))
        .and_then(|()| file.write_all(code))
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
        write(&path, "identity-a", b"code").unwrap();
        assert!(
            write(&path, "identity-a", b"code").is_err(),
            "never overwrites"
        );
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(parse(&bytes), Some(("identity-a", &b"code"[..])));
        assert_eq!(
            parse(&bytes[..bytes.len() - 4]).map(|(_, c)| c.len()),
            Some(0)
        );
        assert_eq!(parse(b"DIYIC001"), None);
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
