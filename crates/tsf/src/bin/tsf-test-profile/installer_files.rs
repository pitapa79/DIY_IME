use std::{io, os::windows::ffi::OsStrExt};

use windows::Win32::{
    Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS, WIN32_ERROR},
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
