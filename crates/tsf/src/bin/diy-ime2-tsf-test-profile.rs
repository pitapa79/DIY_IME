#[cfg(all(windows, target_arch = "x86_64"))]
mod windows_probe {
    use diy_ime2_tsf::{JAPANESE_LANGID, PROFILE_GUID, SERVICE_CLSID};
    use windows::Win32::{
        Foundation::S_OK,
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        UI::{
            Input::KeyboardAndMouse::HKL,
            TextServices::{
                CLSID_TF_CategoryMgr, CLSID_TF_InputProcessorProfiles,
                GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER, GUID_TFCAT_TIP_KEYBOARD,
                GUID_TFCAT_TIPCAP_UIELEMENTENABLED, ITfCategoryMgr, ITfInputProcessorProfileMgr,
                ITfInputProcessorProfiles, TF_INPUTPROCESSORPROFILE, TF_PROFILETYPE_INPUTPROCESSOR,
            },
        },
    };
    use windows_core::{Interface, Result};

    #[cfg(feature = "developer-installer")]
    const DESCRIPTION: &str = "DIY IME (Developer)";
    #[cfg(all(feature = "agent-ime", not(feature = "developer-installer")))]
    const DESCRIPTION: &str = "DIY IME Agent";
    #[cfg(not(any(feature = "developer-installer", feature = "agent-ime")))]
    const DESCRIPTION: &str = "DIY IME Stage A (test)";

    struct Apartment;

    impl Apartment {
        fn initialize() -> Result<Self> {
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
            Ok(Self)
        }
    }

    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    fn registered(profiles: &ITfInputProcessorProfileMgr) -> bool {
        let mut info = TF_INPUTPROCESSORPROFILE::default();
        let result = unsafe {
            (profiles.vtable().GetProfile)(
                profiles.as_raw(),
                TF_PROFILETYPE_INPUTPROCESSOR,
                JAPANESE_LANGID,
                &SERVICE_CLSID,
                &PROFILE_GUID,
                HKL::default(),
                &mut info,
            )
        };
        result == S_OK && info.clsid == SERVICE_CLSID && info.guidProfile == PROFILE_GUID
    }

    fn check(result: Result<()>, operation: &str) -> std::result::Result<(), String> {
        result.map_err(|error| format!("{operation}: {error}"))
    }

    #[cfg(feature = "developer-installer")]
    fn remove_developer_service(
        user: &ITfInputProcessorProfiles,
    ) -> std::result::Result<(), String> {
        use windows::Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND},
            System::Registry::{HKEY_LOCAL_MACHINE, RegDeleteTreeW},
        };
        use windows_core::PCWSTR;

        // UnregisterProfile may leave the service's empty machine key. The
        // dedicated developer service ID never belongs to another product.
        let _ = unsafe { user.Unregister(&SERVICE_CLSID) };
        let mut key: Vec<u16> = format!(r"Software\Microsoft\CTF\TIP\{{{SERVICE_CLSID:?}}}")
            .encode_utf16()
            .collect();
        key.push(0);
        let result = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr())) };
        if result == ERROR_FILE_NOT_FOUND || result == ERROR_PATH_NOT_FOUND {
            return Ok(());
        }
        check(result.ok(), "remove the developer TSF service key")
    }

    pub fn run(command: &str) -> std::result::Result<(), String> {
        #[cfg(feature = "developer-installer")]
        if command == "check-closed" {
            return crate::installer_files::check_closed();
        }
        #[cfg(feature = "developer-installer")]
        if command == "prune-versions" {
            crate::installer_files::prune_versions();
            return Ok(());
        }
        let _apartment = Apartment::initialize().map_err(|error| error.to_string())?;
        let profiles: ITfInputProcessorProfileMgr = unsafe {
            CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)
        }
        .map_err(|error| error.to_string())?;
        let user: ITfInputProcessorProfiles = profiles.cast().map_err(|error| error.to_string())?;
        match command {
            "register" => {
                if registered(&profiles) {
                    #[cfg(feature = "developer-installer")]
                    return Ok(());
                    #[cfg(not(feature = "developer-installer"))]
                    return Err("test profile already exists".into());
                }
                let category: ITfCategoryMgr =
                    unsafe { CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER) }
                        .map_err(|error| error.to_string())?;
                #[cfg(feature = "developer-installer")]
                check(
                    unsafe { user.Register(&SERVICE_CLSID) },
                    "register the developer TSF service",
                )?;
                let description: Vec<_> = DESCRIPTION.encode_utf16().collect();
                check(
                    unsafe {
                        profiles.RegisterProfile(
                            &SERVICE_CLSID,
                            JAPANESE_LANGID,
                            &PROFILE_GUID,
                            &description,
                            &[],
                            0,
                            HKL::default(),
                            0,
                            false,
                            0,
                        )
                    },
                    "register TSF test profile",
                )?;
                let mut installed = Vec::new();
                for id in [
                    GUID_TFCAT_TIP_KEYBOARD,
                    GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
                    GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
                ] {
                    let result =
                        unsafe { category.RegisterCategory(&SERVICE_CLSID, &id, &SERVICE_CLSID) };
                    if let Err(error) = result {
                        for registered in installed {
                            let _ = unsafe {
                                category.UnregisterCategory(
                                    &SERVICE_CLSID,
                                    &registered,
                                    &SERVICE_CLSID,
                                )
                            };
                        }
                        let _ = unsafe {
                            profiles.UnregisterProfile(
                                &SERVICE_CLSID,
                                JAPANESE_LANGID,
                                &PROFILE_GUID,
                                0,
                            )
                        };
                        return Err(format!("register TSF test category: {error}"));
                    }
                    installed.push(id);
                }
                if !registered(&profiles) {
                    return Err("TSF did not return the installed profile".into());
                }
            }
            "remove" => {
                let category: ITfCategoryMgr =
                    unsafe { CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER) }
                        .map_err(|error| error.to_string())?;
                if registered(&profiles) {
                    let mut categories = Ok(());
                    for id in [
                        GUID_TFCAT_DISPLAYATTRIBUTEPROVIDER,
                        GUID_TFCAT_TIPCAP_UIELEMENTENABLED,
                        GUID_TFCAT_TIP_KEYBOARD,
                    ] {
                        let outcome = check(
                            unsafe {
                                category.UnregisterCategory(&SERVICE_CLSID, &id, &SERVICE_CLSID)
                            },
                            "unregister TSF test category",
                        );
                        categories = categories.and(outcome);
                    }
                    check(
                        unsafe {
                            profiles.UnregisterProfile(
                                &SERVICE_CLSID,
                                JAPANESE_LANGID,
                                &PROFILE_GUID,
                                0,
                            )
                        },
                        "unregister TSF test profile",
                    )
                    .and(categories)?;
                }
                #[cfg(feature = "developer-installer")]
                remove_developer_service(&user)?;
                if registered(&profiles) {
                    return Err("TSF still returns the test profile".into());
                }
            }
            #[cfg(not(feature = "developer-installer"))]
            "enable" | "disable" => {
                if !registered(&profiles) {
                    return Err("test profile is absent".into());
                }
                check(
                    unsafe {
                        user.EnableLanguageProfile(
                            &SERVICE_CLSID,
                            JAPANESE_LANGID,
                            &PROFILE_GUID,
                            command == "enable",
                        )
                    },
                    "set current-user opt-in for the test profile",
                )?;
            }
            "status" => {
                let present = registered(&profiles);
                let enabled = present
                    && unsafe {
                        user.IsEnabledLanguageProfile(
                            &SERVICE_CLSID,
                            JAPANESE_LANGID,
                            &PROFILE_GUID,
                        )
                        .map_err(|error| error.to_string())?
                    }
                    .as_bool();
                println!("registered={present} enabled_for_current_user={enabled}");
                #[cfg(feature = "developer-installer")]
                {
                    let description_visible = unsafe {
                        user.GetLanguageProfileDescription(
                            &SERVICE_CLSID,
                            JAPANESE_LANGID,
                            &PROFILE_GUID,
                        )
                    }
                    .is_ok_and(|description| !description.is_empty());
                    println!("profile_description_visible={description_visible}");
                }
            }
            #[cfg(feature = "developer-installer")]
            _ => return Err("expected register, remove, check-closed, or status".into()),
            #[cfg(not(feature = "developer-installer"))]
            _ => return Err("expected register, remove, enable, disable, or status".into()),
        }
        Ok(())
    }
}

#[cfg(all(windows, target_arch = "x86_64", feature = "developer-installer"))]
#[path = "tsf-test-profile/installer_files.rs"]
mod installer_files;

#[cfg(all(windows, target_arch = "x86_64"))]
fn main() -> std::process::ExitCode {
    let mut arguments = std::env::args().skip(1);
    let command = arguments.next();
    let outcome = if arguments.next().is_none() {
        windows_probe::run(command.as_deref().unwrap_or_default())
    } else {
        Err("expected exactly one command".into())
    };
    match outcome {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
fn main() -> std::process::ExitCode {
    eprintln!("The stage A test profile requires x64 Windows.");
    std::process::ExitCode::FAILURE
}
