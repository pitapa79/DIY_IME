//! Prepared indexes read from a shared read-only file mapping (#498).
//!
//! Each Host still prepares and verifies its own index. Only after that does
//! it publish the bytes under their SHA-256 name, reopen the file so no other
//! process may write or delete it, check the whole content against its own
//! result and map it. Bytes another process left there are never trusted
//! without that comparison. Every failure keeps the Host's private copy.
use super::fail;
use crate::node::CoreError;
use std::{
    fs::{File, OpenOptions},
    io::Write,
    ops::Deref,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
};

/// Upper bound of the shared indexes one Host maps at the same time. Mapped
/// pages are shared between Hosts, but each view still counts here.
pub(in crate::isolated_worker) const MAX_MAPPED_BYTES: usize = 256 * 1024 * 1024;
static MAPPED_BYTES: AtomicUsize = AtomicUsize::new(0);
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    Storage::FileSystem::FILE_SHARE_READ,
    System::Memory::{
        CreateFileMappingW, FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
        PAGE_READONLY, UnmapViewOfFile,
    },
};

/// Immutable bytes of one resource: the Host's own copy or a verified mapping.
#[derive(Clone)]
pub(in crate::isolated_worker) enum ResourceBytes {
    Owned(Arc<[u8]>),
    Mapped(Arc<MappedIndex>),
}

impl ResourceBytes {
    pub(in crate::isolated_worker) fn is_mapped(&self) -> bool {
        matches!(self, Self::Mapped(_))
    }
    /// Same immutable allocation or the same mapping object.
    pub(in crate::isolated_worker) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Owned(a), Self::Owned(b)) => Arc::ptr_eq(a, b),
            (Self::Mapped(a), Self::Mapped(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Deref for ResourceBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Mapped(mapping) => mapping.bytes(),
        }
    }
}

impl From<Arc<[u8]>> for ResourceBytes {
    fn from(bytes: Arc<[u8]>) -> Self {
        Self::Owned(bytes)
    }
}

/// A read-only view of a file that this process holds open without
/// `FILE_SHARE_WRITE` or `FILE_SHARE_DELETE` for the life of the view.
pub(in crate::isolated_worker) struct MappedIndex {
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    length: usize,
    mapping: HANDLE,
    _file: File,
}

// The view is never written and lives until drop; the handles are owned.
unsafe impl Send for MappedIndex {}
unsafe impl Sync for MappedIndex {}

impl MappedIndex {
    fn bytes(&self) -> &[u8] {
        // SAFETY: a read-only view of `length` bytes kept alive by self. The
        // file cannot be opened for writing or deleted while `_file` is held.
        unsafe { std::slice::from_raw_parts(self.view.Value as *const u8, self.length) }
    }

    fn open(path: &Path, length: usize) -> Result<Self, CoreError> {
        MAPPED_BYTES
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(length)
                    .filter(|total| *total <= MAX_MAPPED_BYTES)
            })
            .map_err(|_| fail("prepared-share", "shared index budget exhausted"))?;
        Self::open_counted(path, length).inspect_err(|_| {
            MAPPED_BYTES.fetch_sub(length, Ordering::AcqRel);
        })
    }

    fn open_counted(path: &Path, length: usize) -> Result<Self, CoreError> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .map_err(|_| fail("prepared-share", "shared index unavailable"))?;
        let actual = file
            .metadata()
            .map_err(|_| fail("prepared-share", "shared index unavailable"))?
            .len();
        if length == 0 || actual != length as u64 {
            return Err(fail("prepared-share", "shared index differs"));
        }
        let handle = file.as_raw_handle() as HANDLE;
        let mapping = unsafe {
            CreateFileMappingW(
                handle,
                std::ptr::null(),
                PAGE_READONLY,
                0,
                0,
                std::ptr::null(),
            )
        };
        if mapping.is_null() {
            return Err(fail("prepared-share", "shared index unavailable"));
        }
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, length) };
        if view.Value.is_null() {
            unsafe { CloseHandle(mapping) };
            return Err(fail("prepared-share", "shared index unavailable"));
        }
        Ok(Self {
            view,
            length,
            mapping,
            _file: file,
        })
    }
}

impl Drop for MappedIndex {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(self.view);
            CloseHandle(self.mapping);
        }
        MAPPED_BYTES.fetch_sub(self.length, Ordering::AcqRel);
    }
}

/// Set once by the installed IME Host. Unset (Editor, tests) keeps private copies.
static SHARED_ROOT: OnceLock<PathBuf> = OnceLock::new();

pub(in crate::isolated_worker) fn set_shared_root(root: PathBuf) {
    let _ = SHARED_ROOT.set(root);
}

/// Replace a verified private index by the shared mapping of identical bytes.
/// Returns the private copy unchanged when sharing is off or anything fails.
pub(in crate::isolated_worker) fn share(bytes: ResourceBytes, sha256: &str) -> ResourceBytes {
    match SHARED_ROOT.get() {
        Some(root) => share_in(root, bytes, sha256),
        None => bytes,
    }
}

pub(in crate::isolated_worker) fn share_in(
    root: &Path,
    bytes: ResourceBytes,
    sha256: &str,
) -> ResourceBytes {
    let ResourceBytes::Owned(owned) = &bytes else {
        return bytes;
    };
    match map_identical(root, owned, sha256) {
        Ok(mapping) => ResourceBytes::Mapped(Arc::new(mapping)),
        Err(_) => bytes,
    }
}

fn valid_name(sha256: &str) -> bool {
    sha256.len() == 64
        && sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn map_identical(root: &Path, owned: &[u8], sha256: &str) -> Result<MappedIndex, CoreError> {
    if !valid_name(sha256) || super::sha256(owned)? != sha256 {
        return Err(fail("prepared-share", "invalid shared index name"));
    }
    std::fs::create_dir_all(root).map_err(|_| fail("prepared-share", "shared root unavailable"))?;
    let path = root.join(format!("{sha256}.idx"));
    if !path.exists() {
        publish(root, &path, owned)?;
    }
    let mapping = MappedIndex::open(&path, owned.len())?;
    // Compare the whole content: a file left by another process is trusted
    // only because it equals this Host's own verified result.
    if mapping.bytes() != owned {
        return Err(fail("prepared-share", "shared index differs"));
    }
    Ok(mapping)
}

fn publish(root: &Path, path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    let unavailable = || fail("prepared-share", "shared index unavailable");
    let temporary = root.join(format!(
        ".{}-{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(&temporary)
            .map_err(|_| unavailable())?;
        file.write_all(bytes).map_err(|_| unavailable())?;
        file.sync_all().map_err(|_| unavailable())?;
        drop(file);
        // Another Host may have published the same name meanwhile: keep its
        // file, the content comparison decides whether it is usable.
        match std::fs::rename(&temporary, path) {
            Ok(()) => Ok(()),
            Err(_) if path.exists() => Ok(()),
            Err(_) => Err(unavailable()),
        }
    })();
    let _ = std::fs::remove_file(&temporary);
    result
}

/// Best-effort removal of shared indexes unused for `older_than`. A file that
/// some Host maps cannot be deleted, so this never removes an index in use.
pub(in crate::isolated_worker) fn sweep(root: &Path, older_than: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= older_than);
        let ours = name.strip_suffix(".idx").is_some_and(valid_name)
            || (name.starts_with('.') && name.ends_with(".tmp"));
        if ours && stale {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "diy-ime-shared-index-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    fn owned(bytes: &[u8]) -> (ResourceBytes, String) {
        let arc: Arc<[u8]> = Arc::from(bytes);
        let sha = super::super::sha256(bytes).unwrap();
        (arc.into(), sha)
    }

    #[test]
    fn identical_bytes_are_mapped_and_the_file_is_locked() {
        let root = root("identical");
        let (bytes, sha) = owned(b"prepared index bytes");
        let first = share_in(&root, bytes.clone(), &sha);
        let second = share_in(&root, bytes, &sha);
        assert!(first.is_mapped() && second.is_mapped());
        assert_eq!(&*first, b"prepared index bytes");
        assert_eq!(&*second, b"prepared index bytes");
        let path = root.join(format!("{sha}.idx"));
        assert!(OpenOptions::new().write(true).open(&path).is_err());
        assert!(std::fs::remove_file(&path).is_err());
        drop((first, second));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_different_file_under_the_same_name_is_never_used() {
        let root = root("different");
        let (bytes, sha) = owned(b"prepared index bytes");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(format!("{sha}.idx"));
        // Same length, different content; then a truncated file.
        std::fs::write(&path, b"prepared index bytez").unwrap();
        let kept = share_in(&root, bytes.clone(), &sha);
        assert!(!kept.is_mapped());
        assert_eq!(&*kept, b"prepared index bytes");
        std::fs::write(&path, b"prepared").unwrap();
        assert!(!share_in(&root, bytes, &sha).is_mapped());
    }

    #[test]
    fn a_wrong_digest_or_name_keeps_the_private_copy() {
        let root = root("digest");
        let (bytes, _) = owned(b"prepared index bytes");
        assert!(!share_in(&root, bytes.clone(), &"0".repeat(64)).is_mapped());
        assert!(!share_in(&root, bytes, "../escape").is_mapped());
        assert!(!root.join("..").join("escape.idx").exists());
    }

    #[test]
    fn sweeping_keeps_indexes_in_use_and_other_files() {
        let root = root("sweep");
        let (bytes, sha) = owned(b"in use");
        let mapped = share_in(&root, bytes, &sha);
        assert!(mapped.is_mapped());
        let (other, other_sha) = owned(b"unused");
        drop(share_in(&root, other, &other_sha));
        std::fs::write(root.join("keep.txt"), b"x").unwrap();
        sweep(&root, std::time::Duration::ZERO);
        assert!(root.join(format!("{sha}.idx")).exists());
        assert!(!root.join(format!("{other_sha}.idx")).exists());
        assert!(root.join("keep.txt").exists());
    }
}
