//! Input target identification (#410, docs/input-target-identification.md).
//!
//! The text service runs inside the application that receives the input, so the
//! identifier is taken from this process only. The foreground window is never
//! used. An identifier selects among routes the user already approved; it is not
//! a permission and must not reach the Host, nodes or logs.

use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{self, Write},
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::OnceLock,
    time::SystemTime,
};

use windows::Win32::{
    Foundation::ERROR_SUCCESS,
    Storage::{
        FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT},
        Packaging::Appx::GetCurrentApplicationUserModelId,
    },
    System::Threading::{GetCurrentProcess, PROCESS_NAME_WIN32, QueryFullProcessImageNameW},
    UI::{TextServices::ITfContext, WindowsAndMessaging::GetWindowThreadProcessId},
};
use windows_core::PWSTR;

const MAX_ID_CHARS: usize = 160;
/// Upper bound of remembered applications. New ones are not added past it.
pub(crate) const MAX_HISTORY: usize = 256;
pub(crate) const HISTORY_DIRECTORY: &str = "input-targets";

/// Processes that lend input fields to other applications. Their own name says
/// nothing about the real target, so they are reported as unknown.
const SHARED_HOSTS: &[&str] = &[
    "applicationframehost.exe",
    "dllhost.exe",
    "rundll32.exe",
    "runtimebroker.exe",
    "svchost.exe",
    "textinputhost.exe",
];

/// A stable, local application identifier: `app:<AUMID>` for packaged
/// applications, `exe:<lower-case file name>` for desktop applications.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AppId(String);

impl AppId {
    #[cfg(test)]
    fn as_str(&self) -> &str {
        &self.0
    }

    fn valid_text(text: &str) -> bool {
        let count = text.chars().count();
        (1..=MAX_ID_CHARS).contains(&count)
            && !text
                .chars()
                .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '"' | '<' | '>' | '|'))
    }

    pub(crate) fn packaged(aumid: &str) -> Option<Self> {
        (Self::valid_text(aumid) && aumid.contains('!')).then(|| Self(format!("app:{aumid}")))
    }

    /// Only the file name is used: folders change on update and can contain the user name.
    pub(crate) fn desktop(image: &Path) -> Option<Self> {
        let name = image.file_name()?.to_str()?.to_lowercase();
        if !Self::valid_text(&name)
            || !name.ends_with(".exe")
            || SHARED_HOSTS.contains(&name.as_str())
        {
            return None;
        }
        Some(Self(format!("exe:{name}")))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InputTarget {
    App(AppId),
    Unknown,
}

fn process_identity() -> Option<&'static AppId> {
    static IDENTITY: OnceLock<Option<AppId>> = OnceLock::new();
    IDENTITY
        .get_or_init(|| packaged_identity().or_else(desktop_identity))
        .as_ref()
}

fn packaged_identity() -> Option<AppId> {
    let mut buffer = [0u16; MAX_ID_CHARS + 2];
    let mut length = buffer.len() as u32;
    // SAFETY: the buffer and its length outlive the call.
    let status =
        unsafe { GetCurrentApplicationUserModelId(&mut length, PWSTR(buffer.as_mut_ptr())) };
    if status != ERROR_SUCCESS {
        return None;
    }
    let text = buffer.get(..(length as usize).saturating_sub(1))?;
    AppId::packaged(&String::from_utf16(text).ok()?)
}

fn desktop_identity() -> Option<AppId> {
    let mut buffer = [0u16; 1024];
    let mut length = buffer.len() as u32;
    // SAFETY: the pseudo handle needs no closing; the buffer outlives the call.
    unsafe {
        QueryFullProcessImageNameW(
            GetCurrentProcess(),
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    }
    .ok()?;
    let path = PathBuf::from(OsString::from_wide(buffer.get(..length as usize)?));
    AppId::desktop(&path)
}

/// Identify the application that owns the document of `context`. The document
/// window must belong to this process; hosted or unavailable views are unknown.
/// Callers must not identify protected or unverified fields.
pub(crate) fn identify(context: &ITfContext) -> InputTarget {
    // SAFETY: COM calls on a live context; the window handle is only compared.
    let owned_here = unsafe {
        context
            .GetActiveView()
            .and_then(|view| view.GetWnd())
            .ok()
            .filter(|window| !window.0.is_null())
            .is_some_and(|window| {
                let mut pid = 0;
                GetWindowThreadProcessId(window, Some(&mut pid)) != 0 && pid == std::process::id()
            })
    };
    match owned_here.then(process_identity).flatten() {
        Some(id) => InputTarget::App(id.clone()),
        None => InputTarget::Unknown,
    }
}

fn history_name(id: &AppId) -> String {
    // FNV-1a, 64 bit. The name only spreads entries; the file holds the identifier.
    let hash = id.0.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    format!("{hash:016x}.txt")
}

fn plain_directory(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata)
            if metadata.is_dir()
                && metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 =>
        {
            Ok(())
        }
        Ok(_) => Err(io::Error::other(
            "input target history is not a plain folder",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => std::fs::create_dir(path),
        Err(error) => Err(error),
    }
}

fn open_existing(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        return Err(io::Error::other("input target entry is not a plain file"));
    }
    Ok(file)
}

/// Remember that DIY IME was used in `id`. Only the identifier is stored, never
/// text, titles, folders or times beyond the file's own modification time.
pub(crate) fn record(root: &Path, id: &AppId) -> io::Result<()> {
    let directory = root.join(HISTORY_DIRECTORY);
    plain_directory(&directory)?;
    let path = directory.join(history_name(id));
    match open_existing(&path) {
        Ok(file) => return file.set_modified(SystemTime::now()),
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        Err(_) => {}
    }
    if std::fs::read_dir(&directory)?.take(MAX_HISTORY).count() >= MAX_HISTORY {
        return Ok(());
    }
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(&path)
    {
        Ok(file) => file,
        // Another application recorded the same target at the same moment.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(error),
    };
    file.write_all(id.0.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_identifier_is_the_lower_case_file_name_only() {
        let id = AppId::desktop(Path::new(
            r"C:\Users\someone\AppData\Local\Discord\app-1.0.9200\Discord.exe",
        ))
        .unwrap();
        assert_eq!(id.as_str(), "exe:discord.exe");
        let updated = AppId::desktop(Path::new(
            r"C:\Users\other\Discord\app-1.0.9300\DISCORD.EXE",
        ))
        .unwrap();
        assert_eq!(id, updated);
    }

    #[test]
    fn shared_hosts_and_odd_names_are_not_identifiers() {
        for path in [
            r"C:\Windows\System32\ApplicationFrameHost.exe",
            r"C:\Windows\SystemApps\TextInputHost.exe",
            r"C:\Windows\System32\svchost.exe",
            r"C:\tools\script.bat",
            r"C:\tools\noextension",
        ] {
            assert!(AppId::desktop(Path::new(path)).is_none(), "{path}");
        }
        let long = format!(r"C:\{}.exe", "a".repeat(MAX_ID_CHARS));
        assert!(AppId::desktop(Path::new(&long)).is_none());
    }

    #[test]
    fn packaged_identifier_keeps_the_application_user_model_id() {
        let id = AppId::packaged("Microsoft.WindowsNotepad_8wekyb3d8bbwe!App").unwrap();
        assert_eq!(
            id.as_str(),
            "app:Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"
        );
        for rejected in ["", "NoApplicationPart", "bad\u{7}!App", "a/b!App"] {
            assert!(AppId::packaged(rejected).is_none(), "{rejected:?}");
        }
    }

    fn temporary_root(name: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "diy-ime-target-{name}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        root
    }

    #[test]
    fn history_stores_only_the_identifier_once() {
        let root = temporary_root("once");
        let id = AppId::desktop(Path::new(r"C:\Games\r5apex.exe")).unwrap();
        record(&root, &id).unwrap();
        record(&root, &id).unwrap();
        let entries: Vec<_> = std::fs::read_dir(root.join(HISTORY_DIRECTORY))
            .unwrap()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect();
        assert_eq!(entries, ["exe:r5apex.exe"]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_stops_growing_at_its_limit() {
        let root = temporary_root("limit");
        for index in 0..MAX_HISTORY + 3 {
            let id = AppId::desktop(Path::new(&format!(r"C:\a\app{index}.exe"))).unwrap();
            record(&root, &id).unwrap();
        }
        let count = std::fs::read_dir(root.join(HISTORY_DIRECTORY))
            .unwrap()
            .count();
        assert_eq!(count, MAX_HISTORY);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_refuses_a_redirected_folder() {
        let root = temporary_root("redirect");
        std::fs::write(root.join(HISTORY_DIRECTORY), b"not a folder").unwrap();
        let id = AppId::desktop(Path::new(r"C:\a\b.exe")).unwrap();
        assert!(record(&root, &id).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
