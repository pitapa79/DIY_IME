#[cfg(all(windows, target_arch = "x86_64"))]
mod windows_replay {
    use diy_ime2_tsf::{JAPANESE_LANGID, TEST_PROFILE_GUID, TEST_SERVICE_CLSID};
    use std::{
        io::{self, Write},
        process::ExitCode,
    };
    use windows::Win32::{
        Foundation::S_OK,
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        UI::{
            Input::KeyboardAndMouse::HKL,
            TextServices::{
                CLSID_TF_InputProcessorProfiles, GUID_TFCAT_TIP_KEYBOARD,
                ITfInputProcessorProfileMgr, ITfInputProcessorProfiles, TF_INPUTPROCESSORPROFILE,
                TF_IPPMF_FORSESSION, TF_PROFILETYPE_INPUTPROCESSOR, TF_PROFILETYPE_KEYBOARDLAYOUT,
            },
        },
    };
    use windows_core::Interface;

    struct Apartment;

    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    pub fn main() -> ExitCode {
        match run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{error}");
                ExitCode::FAILURE
            }
        }
    }

    fn run() -> Result<(), Box<dyn std::error::Error>> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        let _apartment = Apartment;
        let manager: ITfInputProcessorProfileMgr = unsafe {
            CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)?
        };
        let profiles: ITfInputProcessorProfiles = manager.cast()?;
        let mut previous = TF_INPUTPROCESSORPROFILE::default();
        let found = unsafe {
            (manager.vtable().GetActiveProfile)(
                manager.as_raw(),
                &GUID_TFCAT_TIP_KEYBOARD,
                &mut previous,
            )
        };
        found.ok()?;
        if found != S_OK
            || ![TF_PROFILETYPE_INPUTPROCESSOR, TF_PROFILETYPE_KEYBOARDLAYOUT]
                .contains(&previous.dwProfileType)
        {
            return Err(
                "Could not identify the active input profile to restore after replay.".into(),
            );
        }
        let language = unsafe { profiles.GetCurrentLanguage()? };
        let argument = std::env::args().nth(1);
        if argument.as_deref() == Some("--status") {
            println!(
                "language={language:04x} profile={:?} class={:?}",
                previous.guidProfile, previous.clsid
            );
            return Ok(());
        }

        if argument.as_deref() != Some("--hold") {
            return Err("Expected --hold or --status.".into());
        }

        let selection = (|| -> Result<(), Box<dyn std::error::Error>> {
            if language != JAPANESE_LANGID {
                unsafe { profiles.ChangeCurrentLanguage(JAPANESE_LANGID)? };
            }
            let result = unsafe {
                (manager.vtable().ActivateProfile)(
                    manager.as_raw(),
                    TF_PROFILETYPE_INPUTPROCESSOR,
                    JAPANESE_LANGID,
                    &TEST_SERVICE_CLSID,
                    &TEST_PROFILE_GUID,
                    HKL::default(),
                    TF_IPPMF_FORSESSION,
                )
            };
            result.ok()?;
            if result != S_OK {
                return Err("The test input profile could not be selected.".into());
            }
            println!("ready");
            io::stdout().flush()?;
            let mut completion = String::new();
            io::stdin().read_line(&mut completion)?;
            Ok(())
        })();

        let restoration = (|| -> windows_core::Result<()> {
            if language != JAPANESE_LANGID {
                unsafe { profiles.ChangeCurrentLanguage(language)? };
            }
            let result = unsafe {
                (manager.vtable().ActivateProfile)(
                    manager.as_raw(),
                    previous.dwProfileType,
                    previous.langid,
                    &previous.clsid,
                    &previous.guidProfile,
                    previous.hkl,
                    TF_IPPMF_FORSESSION,
                )
            };
            if result != S_OK {
                return Err(windows_core::Error::from_hresult(result));
            }
            Ok(())
        })();
        restoration?;
        selection
    }
}
#[cfg(all(windows, target_arch = "x86_64"))]
fn main() -> std::process::ExitCode {
    windows_replay::main()
}

#[cfg(not(all(windows, target_arch = "x86_64")))]
fn main() -> std::process::ExitCode {
    eprintln!("IME replay requires Windows x64.");
    std::process::ExitCode::FAILURE
}
