//! Host-workspace store of the Worker executable and Wasmtime DLL (#237).
//!
//! Each Host used to write fresh copies of these files into its private Worker
//! cache. Windows Defender scans every newly written executable on its first
//! open and first image load, about 0.6 s per Host start. Hosts now share one
//! written copy per version: a directory holding exactly `worker.exe` and
//! `wasmtime.dll`. Each Host opens both files with a no-write, no-delete share
//! lock for its lifetime and verifies, under that lock, that they are exactly
//! its own captured bytes before any Worker runs them. Otherwise it writes
//! private copies as before.
//!
//! Per-Worker AppContainer access entries are still granted and revoked per
//! invocation. Several Hosts edit the DACL of the same shared objects, and an
//! edit rewrites the whole DACL, so those edits are serialized across Host
//! processes by a named mutex. A Host that ends without revoking leaves an
//! entry for a deleted profile; once a version collects too many entries, the
//! next Host starts a new version directory.
use std::{
    ffi::OsStr,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    ptr,
};

use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, LocalFree, WAIT_ABANDONED, WAIT_OBJECT_0},
    Security::{
        ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT},
        DACL_SECURITY_INFORMATION, GetAclInformation,
    },
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
    System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
};

use crate::node::CoreError;

use super::fail;

const STORE_DIRECTORY: &str = "target/runtime-store";
const VERSION_PREFIX: &str = "v1-";
const LOCK_WAIT_MS: u32 = 10_000;
/// Above this many access entries, a version is left for a fresh one.
pub(super) const MAX_ACCESS_ENTRIES: u32 = 64;

/// The store of one Host workspace and its cross-process ACL lock.
pub(super) struct RuntimeStore {
    root: PathBuf,
    lock: NamedMutex,
}

impl RuntimeStore {
    /// `workspace` is the canonical Host workspace.
    pub(super) fn open(workspace: &Path) -> Result<Self, CoreError> {
        let root = workspace.join(STORE_DIRECTORY);
        std::fs::create_dir_all(&root).map_err(|_| unavailable())?;
        let root = std::fs::canonicalize(root).map_err(|_| unavailable())?;
        if !root.starts_with(workspace) || !plain_directory(&root) {
            return Err(fail("worker-asset", "runtime store escapes workspace"));
        }
        // One lock per store directory, shared by every Host using it.
        let digest = super::sha256(root.to_string_lossy().to_lowercase().as_bytes())?;
        let lock = NamedMutex::open(&format!("Local\\DIYIME2.RuntimeStore.{}", &digest[..32]))?;
        Ok(Self { root, lock })
    }

    pub(super) fn lock(&self) -> Result<StoreGuard<'_>, CoreError> {
        self.lock.acquire()
    }

    /// A directory holding `assets` by name, written once per version, and
    /// its files opened in order with a no-write, no-delete share lock. The
    /// caller verifies the content before use.
    pub(super) fn version(
        &self,
        assets: &[(&str, &[u8], &str)],
    ) -> Result<(PathBuf, Vec<std::fs::File>), CoreError> {
        let mut identity = String::new();
        for (name, _, hash) in assets {
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(fail("worker-asset", "invalid runtime store identity"));
            }
            identity.push_str(&format!("{name}={hash};"));
        }
        let key = format!(
            "{VERSION_PREFIX}{}",
            &super::sha256(identity.as_bytes())?[..32]
        );
        let _guard = self.lock()?;
        let mut reusable = None;
        let mut stale = Vec::new();
        for entry in std::fs::read_dir(&self.root)
            .map_err(|_| unavailable())?
            .flatten()
        {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with(VERSION_PREFIX) {
                continue;
            }
            let path = entry.path();
            if reusable.is_none()
                && (name == key || name.starts_with(&format!("{key}-")))
                && plain_directory(&path)
                && assets.iter().all(|(asset, ..)| {
                    access_entries(&path.join(asset)).is_some_and(|n| n <= MAX_ACCESS_ENTRIES)
                })
            {
                reusable = Some(path);
            } else {
                stale.push(path);
            }
        }
        // Best effort: a version that a running Host holds open stays.
        for path in stale {
            remove_version(&path);
        }
        if let Some(path) = reusable {
            match lock_files(&path, assets) {
                Ok(locks) => return Ok((path, locks)),
                // Unusable as stored: replaced by a new version below.
                Err(_) => remove_version(&path),
            }
        }
        let nonce = super::super::nonce_hex()?;
        let temporary = self.root.join(format!("{key}.{nonce}.tmp"));
        let target = self.root.join(if self.root.join(&key).exists() {
            format!("{key}-{nonce}")
        } else {
            key
        });
        let written = std::fs::create_dir(&temporary).is_ok()
            && assets.iter().all(|(name, bytes, _)| {
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(temporary.join(name))
                    .and_then(|mut file| std::io::Write::write_all(&mut file, bytes))
                    .is_ok()
            });
        if !written || std::fs::rename(&temporary, &target).is_err() {
            remove_version(&temporary);
            return Err(fail("worker-asset", "runtime store write failed"));
        }
        let locks = lock_files(&target, assets)?;
        Ok((target, locks))
    }

    /// Removes a version whose content did not match its identity.
    pub(super) fn discard(&self, version: &Path) {
        if version.parent() == Some(self.root.as_path())
            && let Ok(_guard) = self.lock()
        {
            remove_version(version);
        }
    }
}

fn lock_files(
    version: &Path,
    assets: &[(&str, &[u8], &str)],
) -> Result<Vec<std::fs::File>, CoreError> {
    use std::os::windows::fs::OpenOptionsExt;
    // Exactly the expected regular files: nothing else is granted to Workers.
    let mut names: Vec<_> = std::fs::read_dir(version)
        .map_err(|_| unavailable())?
        .map(|e| e.map(|e| e.file_name()))
        .collect::<Result<_, _>>()
        .map_err(|_| unavailable())?;
    names.sort();
    let mut expected: Vec<_> = assets
        .iter()
        .map(|(n, ..)| std::ffi::OsString::from(n))
        .collect();
    expected.sort();
    if names != expected {
        return Err(fail("worker-asset", "unexpected runtime store content"));
    }
    assets
        .iter()
        .map(|(name, ..)| {
            let path = version.join(name);
            std::fs::symlink_metadata(&path)
                .ok()
                .filter(|m| m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
                .ok_or_else(unavailable)?;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
                .open(path)
                .map_err(|_| fail("worker-asset", "runtime store lock unavailable"))
        })
        .collect()
}

fn unavailable() -> CoreError {
    fail("worker-asset", "runtime store unavailable")
}

fn plain_directory(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
}

/// Removes regular files and then the directory; never follows a link.
fn remove_version(path: &Path) {
    if !plain_directory(path) {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            if entry.metadata().is_ok_and(|m| {
                m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            }) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    let _ = std::fs::remove_dir(path);
}

pub(super) fn access_entries(path: &Path) -> Option<u32> {
    let name: Vec<u16> = OsStr::new(path).encode_wide().chain(Some(0)).collect();
    let mut acl: *mut ACL = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    // SAFETY: terminated path; the returned descriptor owns the DACL.
    let status = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut acl,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    let mut info = ACL_SIZE_INFORMATION {
        AceCount: 0,
        AclBytesInUse: 0,
        AclBytesFree: 0,
    };
    let ok = status == 0
        && !acl.is_null()
        && unsafe {
            GetAclInformation(
                acl,
                (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        } != 0;
    if !descriptor.is_null() {
        unsafe { LocalFree(descriptor) };
    }
    ok.then_some(info.AceCount)
}

/// True when `file`, read from its start, is exactly `expected`.
pub(super) fn matches(mut file: &std::fs::File, expected: &[u8]) -> bool {
    use std::io::Read;
    if !file
        .metadata()
        .is_ok_and(|m| m.len() == expected.len() as u64)
    {
        return false;
    }
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut offset = 0;
    loop {
        let Ok(read) = file.read(&mut buffer) else {
            return false;
        };
        if read == 0 {
            return offset == expected.len();
        }
        if offset + read > expected.len() || buffer[..read] != expected[offset..offset + read] {
            return false;
        }
        offset += read;
    }
}

struct NamedMutex(HANDLE);

// SAFETY: a mutex handle may be waited on and released from any thread.
unsafe impl Send for NamedMutex {}
unsafe impl Sync for NamedMutex {}

impl NamedMutex {
    fn open(name: &str) -> Result<Self, CoreError> {
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // SAFETY: terminated name, default security, not initially owned.
        let handle = unsafe { CreateMutexW(ptr::null(), 0, wide.as_ptr()) };
        if handle.is_null() {
            return Err(fail("worker-asset", "runtime store lock unavailable"));
        }
        Ok(Self(handle))
    }

    fn acquire(&self) -> Result<StoreGuard<'_>, CoreError> {
        // An abandoned owner's ACL edit was a single complete write.
        match unsafe { WaitForSingleObject(self.0, LOCK_WAIT_MS) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(StoreGuard(self)),
            _ => Err(fail("worker-asset", "runtime store lock timed out")),
        }
    }
}

impl Drop for NamedMutex {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

pub(super) struct StoreGuard<'a>(&'a NamedMutex);

impl Drop for StoreGuard<'_> {
    fn drop(&mut self) {
        unsafe { ReleaseMutex(self.0.0) };
    }
}
