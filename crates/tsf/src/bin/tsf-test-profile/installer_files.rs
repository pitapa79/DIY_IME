use std::{
    fs, io,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
};

use windows::Win32::{
    Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS, WIN32_ERROR},
    Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW},
    System::RestartManager::{
        CCH_RM_SESSION_KEY, RmEndSession, RmGetList, RmRegisterResources, RmStartSession,
    },
};
use windows_core::{PCWSTR, PWSTR};

struct Session(u32);

impl Drop for Session {
    fn drop(&mut self) {
        let _ = unsafe { RmEndSession(self.0) };
    }
}

fn checked(result: WIN32_ERROR, operation: &str) -> Result<(), String> {
    if result == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!(
            "{operation}: {}",
            io::Error::from_raw_os_error(result.0 as i32)
        ))
    }
}

pub(crate) fn check_closed() -> Result<(), String> {
    let tool = std::env::current_exe().map_err(|error| error.to_string())?;
    let root = tool
        .parent()
        .and_then(|bin| bin.parent())
        .ok_or("No developer application directory")?;
    let mut files = Vec::new();
    for name in [
        "DIY_IME2.exe",
        "bin/diy-ime2-desktop-editor.exe",
        "bin/diy-ime2-external-host.exe",
        "bin/diy-ime2-wasm-worker.exe",
        "bin/diy-ime2-inference-worker.exe",
        "bin/diy-ime2-node-manager.exe",
        "bin/diy_ime2_tsf_developer.dll",
        "runtime/node.exe",
    ] {
        let path = root.join(name);
        match path.metadata() {
            Ok(_) => files.push(
                path.as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect::<Vec<_>>(),
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Cannot inspect installed file: {error}")),
        }
    }
    if files.is_empty() {
        return Ok(());
    }

    let mut handle = 0;
    let mut key = [0; CCH_RM_SESSION_KEY as usize + 1];
    checked(
        unsafe { RmStartSession(&mut handle, 0, PWSTR(key.as_mut_ptr())) },
        "Start installed-file usage check",
    )?;
    let session = Session(handle);
    let names: Vec<_> = files.iter().map(|path| PCWSTR(path.as_ptr())).collect();
    checked(
        unsafe { RmRegisterResources(session.0, Some(&names), None, None) },
        "Inspect installed application files",
    )?;
    let mut needed = 0;
    let mut supplied = 0;
    let mut reboot = 0;
    let result = unsafe { RmGetList(session.0, &mut needed, &mut supplied, None, &mut reboot) };
    if result == ERROR_MORE_DATA || needed != 0 || reboot != 0 {
        return Err(
            "Close the Editor and applications using the developer IME, then retry.".to_owned(),
        );
    }
    checked(result, "Check for applications using the developer IME")
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn is_version_name(name: &str) -> bool {
    let parts: Vec<_> = name.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty() && part.len() <= 5 && part.bytes().all(|b| b.is_ascii_digit())
        })
}

/// Removes version folders left by earlier developer installations, except the
/// one this tool belongs to. Files still loaded by running applications are
/// scheduled for removal at the next Windows restart. Best effort: maintenance
/// never fails because an old folder could not be removed yet.
pub(crate) fn prune_versions() {
    let Ok(tool) = std::env::current_exe() else {
        return;
    };
    let Some(own) = tool.parent().and_then(Path::parent) else {
        return;
    };
    let Some(versions) = own.parent() else {
        return;
    };
    let named = |path: &Path, expected: &str| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case(expected))
    };
    // Only act inside the side-by-side layout created by the developer MSI.
    if !named(versions, "versions")
        || !versions
            .parent()
            .is_some_and(|program| named(program, "DIY IME Developer"))
    {
        return;
    }
    let Ok(entries) = fs::read_dir(versions) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !is_version_name(name) || own.file_name() == path.file_name() {
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || !metadata.is_dir() {
            continue;
        }
        remove_tree(&path);
    }
}

fn schedule_removal(path: &Path) {
    let path = wide(path);
    let _ = unsafe {
        MoveFileExW(
            windows_core::PCWSTR(path.as_ptr()),
            windows_core::PCWSTR::null(),
            MOVEFILE_DELAY_UNTIL_REBOOT,
        )
    };
}

fn remove_tree(directory: &Path) {
    if let Ok(entries) = fs::read_dir(directory) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            let link = metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0;
            if metadata.is_dir() && !link {
                remove_tree(&path);
            } else if metadata.is_dir() {
                // Remove the link itself, never its target.
                if fs::remove_dir(&path).is_err() {
                    schedule_removal(&path);
                }
            } else if fs::remove_file(&path).is_err() {
                schedule_removal(&path);
            }
        }
    }
    // A directory is removed at restart after the files scheduled before it.
    if fs::remove_dir(directory).is_err() {
        schedule_removal(directory);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_installer_version_names_are_pruned() {
        for name in ["0.1.630", "1.0.0", "255.255.65535"] {
            assert!(super::is_version_name(name), "{name}");
        }
        for name in [
            "",
            "0.1",
            "0.1.2.3",
            "0..1",
            "a.b.c",
            "0.1.630-old",
            "..",
            "0.1.123456",
        ] {
            assert!(!super::is_version_name(name), "{name}");
        }
    }
}
