#![cfg(all(windows, target_arch = "x86_64"))]
#![allow(non_snake_case)]

mod candidates;
mod composition;
mod diagnostics;
mod display;
mod host;
mod profile;
mod protection;
mod register_window;
mod render;
pub use host::{
    set_test_host_configuration, set_test_host_graph, set_test_ime_profile,
    set_test_saved_ime_profile,
};
pub use protection::PROTECTION_ITEM;
mod document;
pub mod keymap;
mod service;
mod target;
mod windows_keys;

use std::{
    ffi::c_void,
    sync::atomic::{AtomicUsize, Ordering},
};

use windows::Win32::{
    Foundation::{
        BOOL, CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_POINTER, E_UNEXPECTED, S_FALSE,
        S_OK,
    },
    System::Com::{IClassFactory, IClassFactory_Impl},
    UI::TextServices::ITfTextInputProcessor,
};
use windows_core::{GUID, HRESULT, IUnknown, Interface, Result, implement};

/// Unique to the opt-in, x64 stage-A test service.
pub const TEST_SERVICE_CLSID: GUID = GUID::from_u128(0xeecf857d_82eb_4c57_9592_257f6ecf62f1);
pub const TEST_PROFILE_GUID: GUID = GUID::from_u128(0x8c73cb26_1ccf_45e1_a259_f29b674219e0);
pub const JAPANESE_LANGID: u16 = 0x0411;

#[cfg(not(feature = "developer-installer"))]
pub const SERVICE_CLSID: GUID = TEST_SERVICE_CLSID;
#[cfg(not(feature = "developer-installer"))]
pub const PROFILE_GUID: GUID = TEST_PROFILE_GUID;
#[cfg(feature = "developer-installer")]
pub const SERVICE_CLSID: GUID = GUID::from_u128(0xb155bd94_e6cd_4e4b_8ffb_0d6cde83aba3);
#[cfg(feature = "developer-installer")]
pub const PROFILE_GUID: GUID = GUID::from_u128(0xf83de279_5c9c_414b_9919_fda8a1d4e636);

static LIVE_OBJECTS: AtomicUsize = AtomicUsize::new(0);
static SERVER_LOCKS: AtomicUsize = AtomicUsize::new(0);

struct ModuleRef;

impl ModuleRef {
    fn new() -> Self {
        LIVE_OBJECTS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for ModuleRef {
    fn drop(&mut self) {
        LIVE_OBJECTS.fetch_sub(1, Ordering::SeqCst);
    }
}

#[implement(IClassFactory)]
struct Factory {
    _module: ModuleRef,
}

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Option<&IUnknown>,
        iid: *const GUID,
        output: *mut *mut c_void,
    ) -> Result<()> {
        if output.is_null() {
            return Err(E_POINTER.into());
        }
        // COM guarantees writable output storage when it is non-null.
        unsafe { output.write(std::ptr::null_mut()) };
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        if iid.is_null() {
            return Err(E_POINTER.into());
        }
        let service: ITfTextInputProcessor = service::TextService::new().into();
        unsafe { service.query(iid, output).ok() }
    }

    fn LockServer(&self, lock: BOOL) -> Result<()> {
        if lock.as_bool() {
            SERVER_LOCKS
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
                    count.checked_add(1)
                })
                .map_err(|_| E_UNEXPECTED)?;
        } else {
            SERVER_LOCKS
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
                    count.checked_sub(1)
                })
                .map_err(|_| E_UNEXPECTED)?;
        }
        Ok(())
    }
}

/// # Safety
/// Called by COM with readable GUIDs and writable space for one interface pointer.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    clsid: *const GUID,
    iid: *const GUID,
    output: *mut *mut c_void,
) -> HRESULT {
    if output.is_null() {
        return E_POINTER;
    }
    unsafe { output.write(std::ptr::null_mut()) };
    if clsid.is_null() || iid.is_null() {
        return E_POINTER;
    }
    if unsafe { *clsid } != SERVICE_CLSID {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    // The installed TIP must never start an elevated Host from its caller.
    #[cfg(any(feature = "developer-installer", feature = "agent-ime"))]
    if !normal_process_token() {
        return windows::Win32::Foundation::E_ACCESSDENIED;
    }
    let factory: IClassFactory = Factory {
        _module: ModuleRef::new(),
    }
    .into();
    unsafe { factory.query(iid, output) }
}

#[cfg(any(feature = "developer-installer", feature = "agent-ime"))]
fn normal_process_token() -> bool {
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = 0;
    let result = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
    }
    .is_ok();
    let _ = unsafe { CloseHandle(token) };
    result && elevation.TokenIsElevated == 0
}

#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if LIVE_OBJECTS.load(Ordering::SeqCst) == 0 && SERVER_LOCKS.load(Ordering::SeqCst) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}
