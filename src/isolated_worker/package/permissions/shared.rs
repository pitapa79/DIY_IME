//! One data root, several live Hosts (#344). Every Host holds a lease on the
//! permission generation it runs under. Withdrawing authority starts a new
//! generation, and is complete only when no older lease is held anywhere.
use super::super::catalog::{regular, replace, write_temp};
use crate::node::CoreError;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Read},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{ERROR_SHARING_VIOLATION, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0},
    Storage::FileSystem::{
        FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FindCloseChangeNotification,
        FindFirstChangeNotificationW, FindNextChangeNotification,
    },
    System::Threading::WaitForSingleObject,
};
const REPARSE: u32 = 0x0020_0000;
const DELETE_ON_CLOSE: u32 = 0x0400_0000;
const DELETE_AND_READ_ATTRIBUTES: u32 = 0x0001_0080;
const GENERATION: &str = "permissions.generation";
const REVOKING: &str = "permissions.revoking";
const REFUSED: &str = "permissions-refused-";
const PAUSE: Duration = Duration::from_millis(5);

fn err(message: &str) -> CoreError {
    CoreError::new("permission-store", message)
}
pub(in crate::isolated_worker::package) fn in_use(error: &io::Error) -> bool {
    error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32)
}
fn plain(file: File) -> io::Result<File> {
    let metadata = file.metadata()?;
    if metadata.is_file() && metadata.file_attributes() & 0x400 == 0 {
        Ok(file)
    } else {
        Err(io::Error::from(ErrorKind::InvalidData))
    }
}
/// Shared among Hosts of this design. A Host from before #344 opens the same
/// file exclusively, so the two designs still refuse each other.
pub(in crate::isolated_worker::package) fn hold_shared(path: &Path) -> io::Result<File> {
    let mut tries = 0;
    loop {
        let opened = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(REPARSE)
            .open(path);
        match opened {
            Ok(file) => return plain(file),
            Err(error) if tries == 10 => return Err(error),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .share_mode(7)
                    .open(path)
                {
                    Ok(_) => {}
                    Err(error) if error.kind() == ErrorKind::AlreadyExists || in_use(&error) => {}
                    Err(error) => return Err(error),
                }
            }
            // Another Host may be creating the file at this moment.
            Err(error) if in_use(&error) => std::thread::sleep(PAUSE),
            Err(error) => return Err(error),
        }
        tries += 1;
    }
}
/// One writer at a time across processes; held only for one update.
pub(in crate::isolated_worker::package) fn write_guard(path: &Path) -> io::Result<File> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .custom_flags(REPARSE)
            .open(path)
        {
            Ok(file) => return plain(file),
            Err(error) if in_use(&error) && Instant::now() < deadline => std::thread::sleep(PAUSE),
            Err(error) => return Err(error),
        }
    }
}
/// Another Host may be reading the old file for a moment.
pub(in crate::isolated_worker::package) fn replace_contents(
    root: &Path,
    name: &str,
    bytes: &[u8],
) -> Result<(), CoreError> {
    regular(root, true)?;
    let temporary = write_temp(root, bytes)?;
    let target = root.join(name);
    for _ in 0..40 {
        if replace(&temporary, &target).is_ok() {
            return Ok(());
        }
        std::thread::sleep(PAUSE);
    }
    let result = replace(&temporary, &target);
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}
pub(super) fn permission_write_guard(root: &Path) -> Result<File, CoreError> {
    write_guard(&root.join("permissions.write"))
        .map_err(|_| CoreError::new("permission-busy", "permission book is being updated"))
}
pub(super) fn generation(root: &Path) -> Result<u64, CoreError> {
    let mut tries = 0;
    loop {
        let read = OpenOptions::new()
            .read(true)
            .share_mode(7)
            .custom_flags(REPARSE)
            .open(root.join(GENERATION))
            .and_then(plain)
            .and_then(|file| {
                let mut text = String::new();
                file.take(21).read_to_string(&mut text)?;
                Ok(text)
            });
        match read {
            Ok(text) => {
                return text
                    .parse::<u64>()
                    .ok()
                    .filter(|value| value.to_string() == text)
                    .ok_or_else(|| err("invalid permission generation"));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(0),
            Err(_) if tries < 20 => std::thread::sleep(PAUSE),
            Err(_) => return Err(err("permission generation unavailable")),
        }
        tries += 1;
    }
}
/// The caller holds the write guard.
pub(super) fn advance(root: &Path) -> Result<u64, CoreError> {
    let next = generation(root)?
        .checked_add(1)
        .ok_or_else(|| err("permission generation exhausted"))?;
    replace_contents(root, GENERATION, next.to_string().as_bytes())?;
    Ok(next)
}
/// Marks a withdrawal that is saved but may not be announced yet.
pub(super) fn begin_withdrawal(root: &Path) -> Result<(), CoreError> {
    File::create(root.join(REVOKING))
        .and_then(|file| file.sync_all())
        .map_err(|_| err("permission withdrawal unavailable"))
}
pub(super) fn end_withdrawal(root: &Path) {
    let _ = fs::remove_file(root.join(REVOKING));
}
/// Records a withdrawal that could not be written into the book (#526). Only
/// the name matters, so this needs no space for contents and replaces nothing.
pub(super) fn refuse(root: &Path, id: &str) -> Result<(), CoreError> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(7)
        .custom_flags(REPARSE)
        .open(root.join(format!("{REFUSED}{id}")))
        .and_then(plain)
        .and_then(|file| file.sync_all())
        .map_err(|_| err("permission withdrawal unavailable"))
}
/// Every recorded refusal, whether or not the book still contains the grant.
pub(super) fn refused(root: &Path) -> Result<Vec<String>, CoreError> {
    fs::read_dir(root)
        .and_then(|entries| {
            entries
                .map(|entry| Ok(entry?.file_name()))
                .collect::<io::Result<Vec<_>>>()
        })
        .map(|names| {
            names
                .iter()
                .filter_map(|name| name.to_str()?.strip_prefix(REFUSED).map(str::to_owned))
                .collect()
        })
        .map_err(|_| err("permission withdrawals unavailable"))
}
/// Call only after the book itself no longer needs the refusal.
pub(super) fn forget_refusal(root: &Path, id: &str) -> Result<(), CoreError> {
    match fs::remove_file(root.join(format!("{REFUSED}{id}"))) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(err("permission withdrawal still recorded"))
        }
        _ => Ok(()),
    }
}
/// Announce a withdrawal whose Host ended between saving and announcing it.
pub(super) fn recover(root: &Path) -> Result<(), CoreError> {
    if !root.join(REVOKING).exists() {
        return Ok(());
    }
    let _guard = permission_write_guard(root)?;
    if root.join(REVOKING).exists() {
        advance(root)?;
        end_withdrawal(root);
    }
    Ok(())
}
pub(super) struct Lease {
    pub(super) generation: u64,
    _file: File,
}
/// The caller must confirm that the generation is still current afterwards.
pub(super) fn lease(root: &Path, generation: u64) -> Option<Lease> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(3)
        .custom_flags(REPARSE)
        .open(root.join(format!("permissions-{generation}.lease")))
        .and_then(plain)
        .ok()
        .map(|file| Lease {
            generation,
            _file: file,
        })
}
/// True only when no process holds a lease older than the current generation.
pub(super) fn older_released(root: &Path) -> bool {
    let (Ok(current), Ok(entries)) = (generation(root), fs::read_dir(root)) else {
        return false;
    };
    for entry in entries {
        let Ok(entry) = entry else { return false };
        let name = entry.file_name();
        let Some(generation) = name
            .to_str()
            .and_then(|name| name.strip_prefix("permissions-"))
            .and_then(|name| name.strip_suffix(".lease"))
            .and_then(|name| name.parse::<u64>().ok())
        else {
            continue;
        };
        if generation < current {
            // Only an unheld lease can be opened without sharing. Remove it.
            match OpenOptions::new()
                .access_mode(DELETE_AND_READ_ATTRIBUTES)
                .share_mode(0)
                .custom_flags(REPARSE | DELETE_ON_CLOSE)
                .open(entry.path())
            {
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(_) => return false,
            }
        }
    }
    true
}
/// Wakes on a change in the permission directory, without busy polling.
pub(in crate::isolated_worker::package) struct Watch(Option<HANDLE>);
// SAFETY: the notification handle has no thread affinity.
unsafe impl Send for Watch {}
impl Watch {
    pub(in crate::isolated_worker::package) fn open(root: PathBuf) -> Self {
        let wide: Vec<u16> = root.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: terminated path; the handle is closed on drop.
        let handle = unsafe {
            FindFirstChangeNotificationW(
                wide.as_ptr(),
                0,
                FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE,
            )
        };
        Self((handle != INVALID_HANDLE_VALUE).then_some(handle))
    }
    pub(in crate::isolated_worker::package) fn wait(&self, limit: Duration) {
        let Some(handle) = self.0 else {
            std::thread::sleep(limit.min(Duration::from_millis(100)));
            return;
        };
        // SAFETY: an owned live notification handle.
        unsafe {
            if WaitForSingleObject(handle, limit.as_millis() as u32) == WAIT_OBJECT_0
                && FindNextChangeNotification(handle) == 0
            {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(handle) = self.0 {
            // SAFETY: an owned handle, closed once.
            unsafe { FindCloseChangeNotification(handle) };
        }
    }
}
