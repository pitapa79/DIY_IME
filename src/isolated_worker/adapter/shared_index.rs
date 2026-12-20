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
    pub(in crate::isolated_worker) fn len(&self) -> usize {
        self.length
    }
    /// #501: a read-only handle to this section inside the Worker `process`.
    /// The section is `PAGE_READONLY` and the handle only grants
    /// `FILE_MAP_READ`, so the Worker can map it for reading and nothing else.
    /// The Worker closes the handle when its call ends.
    pub(in crate::isolated_worker) fn duplicate_into(&self, process: HANDLE) -> Option<u64> {
        use windows_sys::Win32::{
            Foundation::DuplicateHandle, System::Threading::GetCurrentProcess,
        };
        let mut target: HANDLE = std::ptr::null_mut();
        // SAFETY: valid source section handle; `process` is a live process
        // handle with PROCESS_DUP_HANDLE owned by the caller.
        let ok = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                self.mapping,
                process,
                &mut target,
                FILE_MAP_READ,
                0,
                0,
            )
        };
        (ok != 0 && !target.is_null()).then_some(target as usize as u64)
    }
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

/// #424: map the index an earlier Host built for the same preparation `key`
/// (module, definition, configuration and source content). The record names
/// the index by its SHA-256 and length; the whole mapped content is hashed
/// again before use, so a changed or partial file is never used.
pub(in crate::isolated_worker) fn reuse(key: &str) -> Option<(ResourceBytes, String)> {
    reuse_in(SHARED_ROOT.get()?, key)
}

pub(in crate::isolated_worker) fn reuse_in(
    root: &Path,
    key: &str,
) -> Option<(ResourceBytes, String)> {
    if !valid_name(key) {
        return None;
    }
    let record = root.join(format!("{key}.ref"));
    let text = std::fs::read_to_string(&record).ok()?;
    let (sha256, length) = text.trim().split_once(' ')?;
    let length: usize = length.parse().ok()?;
    if !valid_name(sha256) {
        return None;
    }
    let mapping = MappedIndex::open(&root.join(format!("{sha256}.idx")), length).ok()?;
    if super::sha256(mapping.bytes()).ok()? != sha256 {
        return None;
    }
    // Keep the record and index from being swept while they are in use.
    let now = std::time::SystemTime::now();
    if let Ok(file) = OpenOptions::new().write(true).open(&record) {
        let _ = file.set_modified(now);
    }
    Some((ResourceBytes::Mapped(Arc::new(mapping)), sha256.to_owned()))
}

/// Record which shared index a preparation `key` produced. Best effort.
pub(in crate::isolated_worker) fn remember(key: &str, sha256: &str, length: usize) {
    if let Some(root) = SHARED_ROOT.get() {
        remember_in(root, key, sha256, length);
    }
}

pub(in crate::isolated_worker) fn remember_in(root: &Path, key: &str, sha256: &str, length: usize) {
    if valid_name(key) && valid_name(sha256) {
        let path = root.join(format!("{key}.ref"));
        let _ = publish(root, &path, format!("{sha256} {length}").as_bytes());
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
            || name.strip_suffix(".ref").is_some_and(valid_name)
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
    fn a_remembered_index_is_reused_only_while_its_content_is_unchanged() {
        let root = root("reuse");
        let (bytes, sha) = owned(b"lattice index bytes");
        let key = "a".repeat(64);
        assert!(reuse_in(&root, &key).is_none());
        let shared = share_in(&root, bytes, &sha);
        assert!(shared.is_mapped());
        remember_in(&root, &key, &sha, shared.len());
        let (again, named) = reuse_in(&root, &key).unwrap();
        assert!(again.is_mapped());
        assert_eq!(&*again, b"lattice index bytes");
        assert_eq!(named, sha);
        drop((shared, again));
        // A record naming another length or a changed file is ignored.
        remember_in(&root, &key, &sha, 3);
        assert!(reuse_in(&root, &key).is_none());
        std::fs::write(root.join(format!("{sha}.idx")), b"lattice index BYTES").unwrap();
        remember_in(&root, &key, &sha, 19);
        assert!(reuse_in(&root, &key).is_none());
        // Malformed keys and records are never followed.
        assert!(reuse_in(&root, "../x").is_none());
        std::fs::write(root.join(format!("{key}.ref")), b"../../x 3").unwrap();
        assert!(reuse_in(&root, &key).is_none());
        std::fs::remove_dir_all(&root).unwrap();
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

    /// #501: a Worker reads an announced section itself, inside the call
    /// budget; other resources and anything past the budget fail or go to
    /// the Host. Here the "Worker" is this process.
    #[test]
    fn a_worker_reads_an_announced_section_itself() {
        use crate::isolated_worker::resource_transport::{Client, ResourceReader};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let root = root("worker-map");
        let data: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        let (bytes, sha) = owned(&data);
        let ResourceBytes::Mapped(mapping) = share_in(&root, bytes, &sha) else {
            panic!("not mapped");
        };
        let frame = |handle: u64, reads: u32, total: u64| {
            let mut f = b"DIYMAP01".to_vec();
            f.extend(1u32.to_le_bytes());
            f.extend(reads.to_le_bytes());
            f.extend(65_536u32.to_le_bytes());
            f.extend(total.to_le_bytes());
            f.extend(1u32.to_le_bytes());
            f.extend(handle.to_le_bytes());
            f.extend((data.len() as u64).to_le_bytes());
            f.extend(b"DIYRNG01");
            f.extend(2u32.to_le_bytes());
            f.extend(b"{}");
            f
        };
        let handle = mapping
            .duplicate_into(unsafe { GetCurrentProcess() })
            .unwrap();
        let input = frame(handle, 3, 1_000);
        let mut output = Vec::new();
        {
            let (mut client, request) =
                Client::start(std::io::Cursor::new(input), &mut output).unwrap();
            assert_eq!(request, b"{}");
            assert_eq!(client.read_resource(1, 100, 50).unwrap(), &data[100..150]);
            assert_eq!(client.read_resource(1, 9_990, 10).unwrap(), &data[9_990..]);
            // Past the end of the section.
            assert!(client.read_resource(1, 9_995, 10).is_err());
        }
        // Only the readiness magic was written: no READ frame reached the Host.
        assert_eq!(output, b"DIYRNG01");

        // The call budget covers local reads too.
        let handle = mapping
            .duplicate_into(unsafe { GetCurrentProcess() })
            .unwrap();
        let mut output = Vec::new();
        let (mut client, _) =
            Client::start(std::io::Cursor::new(frame(handle, 1, 1_000)), &mut output).unwrap();
        assert!(client.read_resource(1, 0, 10).is_ok());
        assert!(client.read_resource(1, 0, 10).is_err());

        // A handle that is not a section (here an owned process handle) is
        // closed and its reads are left to the Host.
        let mut other: HANDLE = std::ptr::null_mut();
        let ok = unsafe {
            windows_sys::Win32::Foundation::DuplicateHandle(
                GetCurrentProcess(),
                GetCurrentProcess(),
                GetCurrentProcess(),
                &mut other,
                0,
                0,
                windows_sys::Win32::Foundation::DUPLICATE_SAME_ACCESS,
            )
        };
        assert!(ok != 0);
        let mut output = Vec::new();
        let input = frame(other as usize as u64, 2, 1_000);
        let (mut client, _) = Client::start(std::io::Cursor::new(input), &mut output).unwrap();
        assert!(client.read_resource(1, 0, 10).is_err());
        assert!(output.len() > 8, "the read was sent to the Host");
    }
}
