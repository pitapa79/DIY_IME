#![cfg(all(windows, target_arch = "x86_64"))]
#![allow(non_snake_case)]

use std::{
    cell::Cell,
    ffi::c_void,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
    ptr,
    rc::Rc,
    sync::{Mutex, MutexGuard},
};

use diy_ime2_ime_host::external::{GraphSelection, Observation};
use diy_ime2_runtime::graph::{Edge, Endpoint, Graph, NodeInstance};
use diy_ime2_tsf::{
    DllCanUnloadNow, DllGetClassObject, JAPANESE_LANGID, TEST_PROFILE_GUID, TEST_SERVICE_CLSID,
    keymap::{Command as ImeCommand, Key, Keymap},
};
use windows::Win32::{
    Foundation::{
        CLASS_E_CLASSNOTAVAILABLE, E_FAIL, E_UNEXPECTED, FreeLibrary, HMODULE, HWND, POINT,
        S_FALSE, S_OK,
    },
    System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoRegisterClassObject, CoRevokeClassObject, CoUninitialize, IClassFactory,
        REGCLS_MULTIPLEUSE,
    },
    System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
        LoadLibraryExW,
    },
    UI::{
        Input::KeyboardAndMouse::{GetFocus, GetKeyboardLayout, HKL, SetFocus},
        TextServices::{
            CLSID_TF_InputProcessorProfiles, CLSID_TF_ThreadMgr, ITfDisplayAttributeProvider,
            ITfDocumentMgr, ITfEditSession, ITfEditSession_Impl, ITfInputProcessorProfileMgr,
            ITfKeystrokeMgr, ITfLangBarItemButton, ITfLangBarItemMgr, ITfMessagePump,
            ITfTextInputProcessor, ITfThreadMgr, TF_CONTEXT_EDIT_CONTEXT_FLAGS, TF_ES_READWRITE,
            TF_ES_SYNC, TF_INPUTPROCESSORPROFILE, TF_IPPMF_ENABLEPROFILE, TF_IPPMF_FORPROCESS,
            TF_LBI_CLK_LEFT, TF_POPF_ALL, TF_PROFILETYPE_INPUTPROCESSOR, TF_RP_LOCALPROCESS,
            TF_URP_LOCALPROCESS,
        },
        WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP},
    },
};
use windows_core::{GUID, HRESULT, IUnknown, Interface, PCWSTR, Result, implement, s};

static PROCESS_PROFILE_TEST: Mutex<()> = Mutex::new(());

struct Apartment {
    _gate: MutexGuard<'static, ()>,
}

impl Apartment {
    fn open() -> Result<Self> {
        let gate = PROCESS_PROFILE_TEST.lock().unwrap();
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        Ok(Self { _gate: gate })
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

#[test]
fn class_factory_rejects_foreign_clsid_and_releases_failed_activation() -> Result<()> {
    let _apartment = Apartment::open()?;
    assert_eq!(DllCanUnloadNow(), S_OK);
    let mut raw = ptr::null_mut();
    let rejected = unsafe { DllGetClassObject(&GUID::zeroed(), &IClassFactory::IID, &mut raw) };
    assert_eq!(rejected, CLASS_E_CLASSNOTAVAILABLE);
    assert!(raw.is_null());
    unsafe { DllGetClassObject(&TEST_SERVICE_CLSID, &IClassFactory::IID, &mut raw).ok()? };
    let factory = unsafe { IClassFactory::from_raw(raw) };
    assert_eq!(DllCanUnloadNow(), S_FALSE);
    unsafe { factory.LockServer(true)? };
    let service: ITfTextInputProcessor = unsafe { factory.CreateInstance(None::<&IUnknown>)? };
    unsafe { factory.LockServer(false)? };
    drop(factory);
    assert_eq!(DllCanUnloadNow(), S_FALSE);

    let thread_manager: ITfThreadMgr =
        unsafe { CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER)? };
    let display: ITfDisplayAttributeProvider = service.cast()?;
    let enum_attributes = unsafe { display.EnumDisplayAttributeInfo()? };
    let mut attributes = [None];
    let mut fetched = 0;
    unsafe { enum_attributes.Next(&mut attributes, &mut fetched)? };
    assert_eq!(fetched, 1);
    let [first] = attributes;
    let info = first.ok_or(E_FAIL)?;
    let mut style = windows::Win32::UI::TextServices::TF_DISPLAYATTRIBUTE::default();
    unsafe { info.GetAttributeInfo(&mut style)? };
    assert_eq!(style.lsStyle, windows::Win32::UI::TextServices::TF_LS_SOLID);
    drop((display, enum_attributes, info));

    let error = unsafe { service.Activate(&thread_manager, 0) }.unwrap_err();
    assert_eq!(error.code(), E_UNEXPECTED);
    unsafe {
        service.Deactivate()?;
        service.Deactivate()?;
    }
    drop(service);
    assert_eq!(DllCanUnloadNow(), S_OK);
    Ok(())
}

#[implement(ITfEditSession)]
struct EditReceipt {
    context: windows::Win32::UI::TextServices::ITfContext,
    inserted: Rc<Cell<bool>>,
}

impl ITfEditSession_Impl for EditReceipt_Impl {
    fn DoEditSession(&self, cookie: u32) -> Result<()> {
        use windows::Win32::UI::TextServices::{
            INSERT_TEXT_AT_SELECTION_FLAGS, ITfInsertAtSelection,
        };
        let writer: ITfInsertAtSelection = self.context.cast()?;
        let text = [u16::from(b'a')];
        let range = unsafe {
            writer.InsertTextAtSelection(cookie, INSERT_TEXT_AT_SELECTION_FLAGS(0), &text)?
        };
        let mut buffer = [0; 2];
        let mut read = 0;
        unsafe { range.GetText(cookie, 0, &mut buffer, &mut read)? };
        self.inserted.set(read == 1 && buffer[0] == text[0]);
        Ok(())
    }
}

#[test]
fn real_tsf_document_round_trips_text_inside_the_edit_session() -> Result<()> {
    let _apartment = Apartment::open()?;
    let thread_manager: ITfThreadMgr =
        unsafe { CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER)? };
    let client = unsafe { thread_manager.Activate()? };
    let document = unsafe { thread_manager.CreateDocumentMgr()? };
    let mut context = None;
    let mut owner_cookie = 0;
    unsafe {
        document.CreateContext(
            client,
            0,
            None::<&IUnknown>,
            &mut context,
            &mut owner_cookie,
        )?;
    }
    let context = context.expect("real TSF context");
    let inserted = Rc::new(Cell::new(false));
    let session: ITfEditSession = EditReceipt {
        context: context.clone(),
        inserted: inserted.clone(),
    }
    .into();
    unsafe {
        document.Push(&context)?;
        thread_manager.SetFocus(&document)?;
        let flags = TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READWRITE.0);
        context.RequestEditSession(client, &session, flags)?.ok()?;
        assert!(inserted.get());
        document.Pop(TF_POPF_ALL)?;
        thread_manager.Deactivate()?;
    }
    Ok(())
}

struct LocalProfile {
    manager: ITfInputProcessorProfileMgr,
    language: u16,
    live: bool,
    active: bool,
}

impl LocalProfile {
    fn register(
        manager: ITfInputProcessorProfileMgr,
        language: u16,
        enabled: bool,
    ) -> Result<Self> {
        let description: Vec<u16> = "DIY IME stage A process-local test"
            .encode_utf16()
            .collect();
        unsafe {
            manager.RegisterProfile(
                &TEST_SERVICE_CLSID,
                language,
                &TEST_PROFILE_GUID,
                &description,
                &[],
                0,
                HKL::default(),
                0,
                enabled,
                TF_RP_LOCALPROCESS,
            )?;
        }
        Ok(Self {
            manager,
            language,
            live: true,
            active: false,
        })
    }

    fn activate(&mut self, enable_for_user: bool) -> Result<()> {
        let flags = TF_IPPMF_FORPROCESS
            | if enable_for_user {
                TF_IPPMF_ENABLEPROFILE
            } else {
                0
            };
        let result = unsafe {
            (self.manager.vtable().ActivateProfile)(
                self.manager.as_raw(),
                TF_PROFILETYPE_INPUTPROCESSOR,
                self.language,
                &TEST_SERVICE_CLSID,
                &TEST_PROFILE_GUID,
                HKL::default(),
                flags,
            )
        };
        if result == S_FALSE {
            return Err(windows_core::Error::new(
                E_FAIL,
                "ActivateProfile returned S_FALSE for the test profile",
            ));
        }
        result.ok().map_err(|error| {
            windows_core::Error::new(error.code(), "ActivateProfile failed for the test profile")
        })?;
        self.active = true;
        Ok(())
    }

    fn remove(&mut self) -> Result<()> {
        if self.active {
            unsafe {
                self.manager.DeactivateProfile(
                    TF_PROFILETYPE_INPUTPROCESSOR,
                    self.language,
                    &TEST_SERVICE_CLSID,
                    &TEST_PROFILE_GUID,
                    HKL::default(),
                    TF_IPPMF_FORPROCESS,
                )?;
            }
            self.active = false;
        }
        if self.live {
            unsafe {
                self.manager.UnregisterProfile(
                    &TEST_SERVICE_CLSID,
                    self.language,
                    &TEST_PROFILE_GUID,
                    TF_URP_LOCALPROCESS,
                )?;
            }
            self.live = false;
        }
        Ok(())
    }
}

impl Drop for LocalProfile {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

fn profile_exists(manager: &ITfInputProcessorProfileMgr) -> bool {
    let mut profile = TF_INPUTPROCESSORPROFILE::default();
    (unsafe {
        manager
            .GetProfile(
                TF_PROFILETYPE_INPUTPROCESSOR,
                JAPANESE_LANGID,
                &TEST_SERVICE_CLSID,
                &TEST_PROFILE_GUID,
                HKL::default(),
                &mut profile,
            )
            .is_ok()
    }) && profile.clsid == TEST_SERVICE_CLSID
        && profile.guidProfile == TEST_PROFILE_GUID
}

#[test]
fn process_local_profile_registration_and_removal() -> Result<()> {
    let _apartment = Apartment::open()?;
    let manager: ITfInputProcessorProfileMgr =
        unsafe { CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)? };
    assert!(!profile_exists(&manager));
    let mut profile = LocalProfile::register(manager.clone(), JAPANESE_LANGID, false)?;
    assert!(profile_exists(&manager));
    profile.remove()?;
    assert!(!profile_exists(&manager));
    Ok(())
}

struct Window(HWND);

impl Drop for Window {
    fn drop(&mut self) {
        let _ = unsafe { DestroyWindow(self.0) };
    }
}

struct ClassRegistration(u32);

impl Drop for ClassRegistration {
    fn drop(&mut self) {
        let _ = unsafe { CoRevokeClassObject(self.0) };
    }
}

struct TestLibrary(HMODULE);

impl TestLibrary {
    fn open(path: &Path) -> Result<Self> {
        assert!(path.is_absolute(), "use an absolute test DLL path");
        let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let library = unsafe {
            LoadLibraryExW(
                PCWSTR(wide.as_ptr()),
                None,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )?
        };
        Ok(Self(library))
    }

    fn factory(&self) -> Result<IClassFactory> {
        type GetClass =
            unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;
        let symbol = unsafe { GetProcAddress(self.0, s!("DllGetClassObject")) }.ok_or(E_FAIL)?;
        let get_class: GetClass = unsafe { std::mem::transmute(symbol) };
        let mut factory = ptr::null_mut();
        unsafe {
            get_class(&TEST_SERVICE_CLSID, &IClassFactory::IID, &mut factory).ok()?;
            Ok(IClassFactory::from_raw(factory))
        }
    }
}

impl Drop for TestLibrary {
    fn drop(&mut self) {
        // The DLL's COM objects may still exist when a test unwinds. Let process
        // exit unload it in that case, and never unload code that TSF holds.
        if library_idle(self.0) == Some(true) {
            let _ = unsafe { FreeLibrary(self.0) };
        }
    }
}

enum ProfileSource<'a> {
    ProcessLocal,
    ProcessLocalDll(&'a Path),
    Machine,
}

enum WindowChecks {
    Activation,
    Keys,
    RejectComposition,
    Conversion,
    Latency,
    Configured(Observation, Option<PathBuf>, [u16; 2], bool),
    Wired(Observation, bool),
    PendingSwitch,
    PendingFinalizeSwitch,
    RankedCandidates(Vec<String>),
    /// 辞書学習の確定イベント（#414）。
    Learning(Observation),
    Protection(Option<Observation>),
    FailedHost(Observation),
}

#[test]
fn private_window_selects_and_deactivates_the_test_service_through_tsf() -> Result<()> {
    exercise_test_window(ProfileSource::ProcessLocal, WindowChecks::Activation)
}

#[test]
#[ignore = "requires a foreground window on an interactive x64 Windows desktop"]
fn interactive_app_routes_ordinary_and_protected_input() -> Result<()> {
    exercise_test_window(ProfileSource::ProcessLocal, WindowChecks::Keys)
}

#[test]
#[ignore = "requires a foreground window on an interactive x64 Windows desktop"]
fn interactive_app_recovers_after_composition_is_refused() -> Result<()> {
    exercise_test_window(ProfileSource::ProcessLocal, WindowChecks::RejectComposition)
}

#[test]
#[ignore = "requires the temporary machine profile enabled for the current user and desktop foreground"]
fn interactive_machine_registered_app_routes_input() -> Result<()> {
    exercise_test_window(ProfileSource::Machine, WindowChecks::Keys)
}

#[test]
#[ignore = "requires the built TSF DLL with an adjacent Stage B Host and an interactive Windows desktop"]
fn interactive_process_local_dll_converts() -> Result<()> {
    let dll = test_dll_path();
    let dll = dll.as_path();
    eprintln!("process-local DLL: ordinary keys and document switch");
    exercise_test_window(ProfileSource::ProcessLocalDll(dll), WindowChecks::Keys)?;
    eprintln!("process-local DLL: conversion, candidates and finalization");
    exercise_test_window(
        ProfileSource::ProcessLocalDll(dll),
        WindowChecks::Conversion,
    )?;
    eprintln!("process-local DLL: protected input");
    exercise_test_window(
        ProfileSource::ProcessLocalDll(dll),
        WindowChecks::Protection(None),
    )
}

#[test]
#[ignore = "requires the built TSF DLL with an adjacent Stage B Host and an interactive Windows desktop"]
fn interactive_process_local_dll_switches_during_conversion() -> Result<()> {
    let dll = test_dll_path();
    exercise_test_window(ProfileSource::ProcessLocalDll(&dll), WindowChecks::Keys)?;
    exercise_test_window(
        ProfileSource::ProcessLocalDll(&dll),
        WindowChecks::PendingSwitch,
    )
}

fn test_dll_path() -> PathBuf {
    std::env::var_os("DIY_IME_TEST_DLL")
        .expect("absolute path of staged test DLL")
        .into()
}

#[test]
#[ignore = "requires the built TSF DLL with an adjacent Stage B Host and an interactive Windows desktop"]
fn interactive_process_local_dll_conversion_only() -> Result<()> {
    exercise_test_window(
        ProfileSource::ProcessLocalDll(&test_dll_path()),
        WindowChecks::Conversion,
    )
}

#[test]
#[ignore = "requires the official synthetic Host fixture and a foreground Windows desktop"]
fn interactive_app_measures_candidate_latency() -> Result<()> {
    let exe = std::env::var_os("DIY_IME_TEST_HOST").expect("test Host executable");
    let config = std::env::var_os("DIY_IME_TEST_HOST_CONFIG").expect("test Host configuration");
    diy_ime2_tsf::set_test_host_configuration(exe.into(), config.into());
    exercise_test_window(ProfileSource::ProcessLocal, WindowChecks::Latency)
}

#[path = "support/latency.rs"]
mod latency;

#[test]
#[ignore = "requires the approved isolated Host fixture and an interactive Windows desktop"]
fn interactive_app_converts_through_official_host() -> Result<()> {
    let exe = std::env::var_os("DIY_IME_TEST_HOST").expect("test Host executable");
    let config = std::env::var_os("DIY_IME_TEST_HOST_CONFIG").expect("test Host configuration");
    let before = match std::env::var("DIY_IME_TEST_BEFORE_CONVERSION").as_deref() {
        Ok("activation") => Some(WindowChecks::Activation),
        Ok("keys") => Some(WindowChecks::Keys),
        Ok(_) | Err(std::env::VarError::NotUnicode(_)) => {
            panic!("DIY_IME_TEST_BEFORE_CONVERSION must be activation or keys");
        }
        Err(std::env::VarError::NotPresent) => None,
    };
    if let Some(checks) = before {
        diy_ime2_tsf::set_test_host_configuration(exe.clone().into(), config.clone().into());
        exercise_test_window(ProfileSource::ProcessLocal, checks)?;
    }
    diy_ime2_tsf::set_test_host_configuration(exe.into(), config.into());
    exercise_test_window(ProfileSource::ProcessLocal, WindowChecks::Conversion)
}

#[test]
#[ignore = "requires the approved isolated Host fixture and an interactive Windows desktop"]
fn interactive_app_uses_selected_graph_and_keymap_together() -> Result<()> {
    let executable = std::env::var_os("DIY_IME_TEST_HOST").expect("test Host executable");
    let file = std::env::var_os("DIY_IME_TEST_HOST_CONFIG").expect("test Host configuration");
    let make_node = |id: &str, kind: &str| NodeInstance {
        id: id.into(),
        kind: kind.into(),
        version: 1,
        config: None,
    };
    let graph = GraphSelection {
        original: None,
        ui: Default::default(),
        segments: None,
        reading: None,
        learns: false,
        graph: Graph {
            version: 1,
            nodes: vec![
                make_node("input", "input.text"),
                make_node("hiragana", "text.romaji-to-hiragana"),
            ],
            edges: vec![Edge {
                from: Endpoint::new("input", "out"),
                to: Endpoint::new("hiragana", "in"),
            }],
        },
        text: Endpoint::new("hiragana", "out"),
        candidates: None,
        preedit: Some(Endpoint::new("hiragana", "out")),
    };
    let keymap = Keymap::new(
        vec![
            (Key::Up, ImeCommand::Convert),
            (Key::Down, ImeCommand::Commit),
            (Key::Backspace, ImeCommand::DeleteLastGrapheme),
        ],
        vec![],
    )
    .expect("valid test keymap");
    let observation =
        diy_ime2_tsf::set_test_ime_profile(executable.into(), file.into(), graph, keymap);
    exercise_test_window(
        ProfileSource::ProcessLocal,
        WindowChecks::Configured(observation, None, ['か' as u16, 'な' as u16], true),
    )
}

#[test]
#[ignore = "requires a saved synthetic Editor profile and a foreground Windows desktop"]
fn interactive_app_uses_wired_dictionary_profile() -> Result<()> {
    let host = std::env::var_os("DIY_IME_TEST_STAGE_C_HOST").expect("installed test Host");
    let data = std::env::var_os("DIY_IME_TEST_STAGE_C_ROOT").expect("synthetic test data root");
    let set = match std::env::var("DIY_IME_TEST_STAGE_C_SOURCE").as_deref() {
        Ok("set") => true,
        Ok("wired") => false,
        _ => panic!("expected wired or set profile"),
    };
    let observation = diy_ime2_tsf::set_test_saved_ime_profile(host.into(), data.into());
    exercise_test_window(
        ProfileSource::ProcessLocal,
        WindowChecks::Wired(observation, set),
    )
}

#[test]
#[ignore = "requires a saved synthetic Editor profile and a foreground Windows desktop"]
fn interactive_app_uses_saved_editor_profile() -> Result<()> {
    let host = std::env::var_os("DIY_IME_TEST_STAGE_C_HOST").expect("installed test Host");
    let data = PathBuf::from(
        std::env::var_os("DIY_IME_TEST_STAGE_C_ROOT").expect("synthetic test data root"),
    );
    let observation = diy_ime2_tsf::set_test_saved_ime_profile(host.into(), data.clone());
    let expected = if std::env::var("DIY_IME_TEST_STAGE_C_SOURCE").as_deref() == Ok("optional") {
        ['ｶ' as u16, 'ﾅ' as u16]
    } else {
        ['か' as u16, 'な' as u16]
    };
    exercise_test_window(
        ProfileSource::ProcessLocal,
        WindowChecks::Configured(
            observation,
            Some(data.join("ime-profile.json")),
            expected,
            false,
        ),
    )?;
    // #410: the composition in this process's own window is remembered by file name only.
    let history = data.join("input-targets");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let entries = loop {
        let entries: Vec<String> = std::fs::read_dir(&history)
            .into_iter()
            .flatten()
            .filter_map(|entry| std::fs::read_to_string(entry.ok()?.path()).ok())
            .collect();
        if !entries.is_empty() || std::time::Instant::now() > deadline {
            break entries;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let own = std::env::current_exe()
        .unwrap()
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| format!("exe:{}", name.to_lowercase()));
    assert_eq!(entries.iter().map(Some).collect::<Vec<_>>(), [own.as_ref()]);
    Ok(())
}

#[test]
#[ignore = "requires the approved isolated Host fixture and an interactive Windows desktop"]
fn interactive_app_discards_pending_finalize_after_window_switch() -> Result<()> {
    let exe = std::env::var_os("DIY_IME_TEST_HOST").expect("test Host executable");
    let config = std::env::var_os("DIY_IME_TEST_HOST_CONFIG").expect("test Host configuration");
    diy_ime2_tsf::set_test_host_configuration(exe.into(), config.into());
    exercise_test_window(
        ProfileSource::ProcessLocal,
        WindowChecks::PendingFinalizeSwitch,
    )
}

#[test]
#[ignore = "requires the ranked dictionary fixture, expected candidates and an interactive Windows desktop"]
fn interactive_app_shows_and_commits_the_full_ranked_list() -> Result<()> {
    assert!(ranked_dictionary_fixture());
    let exe = std::env::var_os("DIY_IME_TEST_HOST").expect("test Host executable");
    let config = std::env::var_os("DIY_IME_TEST_HOST_CONFIG").expect("test Host configuration");
    let expected =
        std::env::var_os("DIY_IME_TEST_RANKED_EXPECTED").expect("expected candidate fixture");
    let expected = std::fs::read_to_string(expected)
        .unwrap()
        .split_terminator('\n')
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(expected.len(), 239);
    diy_ime2_tsf::set_test_host_configuration(exe.into(), config.into());
    exercise_test_window(
        ProfileSource::ProcessLocal,
        WindowChecks::RankedCandidates(expected),
    )
}

/// 候補一覧から確定したときだけ、確定1回につき確定イベントが1件届く（#414）。
#[test]
#[ignore = "requires the approved isolated Host fixture and an interactive Windows desktop"]
fn interactive_app_records_one_commit_event_per_candidate_commit() -> Result<()> {
    let exe = std::env::var_os("DIY_IME_TEST_HOST").expect("test Host executable");
    let config = std::env::var_os("DIY_IME_TEST_HOST_CONFIG").expect("test Host configuration");
    let mut graph: Graph = serde_json::from_str(include_str!(
        "../../../examples/graphs/official-dictionary.json"
    ))
    .unwrap();
    graph.nodes.push(NodeInstance {
        id: "ime".into(),
        kind: "ime.output".into(),
        version: 1,
        config: None,
    });
    for (from, port) in [
        (Endpoint::new("result", "out"), "text"),
        (Endpoint::new("dictionary", "out"), "candidates"),
        (Endpoint::new("hiragana", "out"), "reading"),
    ] {
        graph.edges.push(Edge {
            from,
            to: Endpoint::new("ime", port),
        });
    }
    let graph = GraphSelection::from_ime_output(graph).expect("IME output with a reading");
    assert!(graph.reading.is_some());
    let observation = diy_ime2_tsf::set_test_host_graph(exe.into(), config.into(), graph);
    exercise_test_window(
        ProfileSource::ProcessLocal,
        WindowChecks::Learning(observation),
    )
}

#[test]
#[ignore = "requires the approved isolated Host fixture and an interactive Windows desktop"]
fn interactive_app_enforces_protection() -> Result<()> {
    let exe = std::env::var_os("DIY_IME_TEST_HOST").expect("test Host executable");
    let config = std::env::var_os("DIY_IME_TEST_HOST_CONFIG").expect("test Host configuration");
    let observation = diy_ime2_tsf::set_test_host_configuration(exe.into(), config.into());
    exercise_test_window(
        ProfileSource::ProcessLocal,
        WindowChecks::Protection(Some(observation)),
    )
}

#[test]
#[ignore = "requires the approved isolated Host fixture and an interactive Windows desktop"]
fn interactive_app_recovers_after_host_startup_failure() -> Result<()> {
    let exe = PathBuf::from(std::env::var_os("DIY_IME_TEST_HOST").expect("test Host executable"));
    let config = PathBuf::from(
        std::env::var_os("DIY_IME_TEST_HOST_CONFIG").expect("test Host configuration"),
    );
    assert!(config.is_file(), "the recovery configuration must exist");
    let unavailable = config.join("nonexistent");
    let failed_start = Command::new(&exe)
        .arg(&unavailable)
        .output()
        .expect("start the real Host with the invalid configuration");
    assert!(
        !failed_start.status.success(),
        "the Host must reject that path"
    );
    let failed = diy_ime2_tsf::set_test_host_configuration(exe.clone(), unavailable);
    exercise_test_window(
        ProfileSource::ProcessLocal,
        WindowChecks::FailedHost(failed),
    )?;
    diy_ime2_tsf::set_test_host_configuration(exe, config);
    exercise_test_window(ProfileSource::ProcessLocal, WindowChecks::Conversion)
}

#[test]
#[ignore = "requires the temporarily installed Stage B profile and approved adjacent Host configuration"]
fn interactive_machine_registered_stage_b() -> Result<()> {
    exercise_test_window(ProfileSource::Machine, WindowChecks::Conversion)
}

#[test]
#[ignore = "requires the temporarily installed Stage B profile and approved adjacent Host configuration"]
fn interactive_machine_registered_stage_b_protection() -> Result<()> {
    exercise_test_window(ProfileSource::Machine, WindowChecks::Protection(None))
}

fn exercise_test_window(source: ProfileSource<'_>, checks: WindowChecks) -> Result<()> {
    let interactive = !matches!(checks, WindowChecks::Activation);
    let library = match source {
        ProfileSource::ProcessLocalDll(path) => Some(TestLibrary::open(path)?),
        ProfileSource::ProcessLocal | ProfileSource::Machine => None,
    };
    let machine_registered = matches!(source, ProfileSource::Machine);
    let _apartment = Apartment::open()?;
    let window = Window(unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            windows_core::w!("STATIC"),
            windows_core::w!("DIY IME TSF input verification"),
            if interactive {
                WS_OVERLAPPEDWINDOW
            } else {
                WS_POPUP
            },
            0,
            0,
            if interactive { 540 } else { 1 },
            if interactive { 180 } else { 1 },
            None,
            None,
            None,
            None,
        )?
    });
    let thread_manager: ITfThreadMgr =
        unsafe { CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER)? };
    let client = unsafe { thread_manager.Activate()? };
    let document = unsafe { thread_manager.CreateDocumentMgr()? };
    let mut context = None;
    let mut cookie = 0;
    let scope = Rc::new(Cell::new(IS_DEFAULT));
    let deny_writes = Rc::new(Cell::new(false));
    let deny_next_write = Rc::new(Cell::new(false));
    let composition = Rc::new(text_store::CompositionControl::default());
    let owner: ITextStoreACP = text_store::Store::new(window.0, scope.clone(), deny_writes.clone())
        .reject_one_write_with(deny_next_write.clone())
        .observe_composition_with(composition.clone())
        .into();
    let owner: IUnknown = owner.cast()?;
    unsafe {
        document.CreateContext(
            client,
            0,
            interactive.then_some(&owner),
            &mut context,
            &mut cookie,
        )?;
        document.Push(context.as_ref().expect("real TSF context"))?;
        associate_document(&thread_manager, window.0, Some(&document))?;
        // A hidden test-owned HWND is enough for the local registration path.
        if interactive {
            let _ = ShowWindow(window.0, SW_SHOW);
            bring_to_front(window.0);
        }
        let _ = SetFocus(window.0);
        assert_eq!(GetFocus(), window.0);
        thread_manager.SetFocus(&document)?;
    }

    let profiles: ITfInputProcessorProfileMgr =
        unsafe { CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)? };
    let language = (unsafe { GetKeyboardLayout(0) }.0 as usize & 0xffff) as u16;
    let (mut profile, registration) = if machine_registered {
        assert_eq!(
            language, JAPANESE_LANGID,
            "select the Japanese keyboard language first"
        );
        assert!(
            profile_exists(&profiles),
            "the temporary machine registration is required"
        );
        (
            LocalProfile {
                manager: profiles,
                language,
                live: false,
                active: false,
            },
            None,
        )
    } else {
        // Discover the calling process's active layout without changing desktop input settings.
        let factory = if let Some(library) = library.as_ref() {
            library.factory()?
        } else {
            let mut factory_ptr = ptr::null_mut();
            unsafe {
                DllGetClassObject(&TEST_SERVICE_CLSID, &IClassFactory::IID, &mut factory_ptr)
                    .ok()?;
                IClassFactory::from_raw(factory_ptr)
            }
        };
        let registration = ClassRegistration(unsafe {
            CoRegisterClassObject(
                &TEST_SERVICE_CLSID,
                &factory,
                CLSCTX_INPROC_SERVER,
                REGCLS_MULTIPLEUSE,
            )?
        });
        (
            LocalProfile::register(profiles, language, true)?,
            Some(registration),
        )
    };
    profile.activate(machine_registered)?;
    let keys: ITfKeystrokeMgr = thread_manager.cast()?;
    let test = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<()> {
        if interactive {
            wait_for_app_focus(&thread_manager)?;
            pump_until(&thread_manager, || {
                Ok(unsafe { keys.GetForeground() }
                    .is_ok_and(|service| service == TEST_SERVICE_CLSID))
            })
            .inspect_err(|_| {
                eprintln!("waiting for the test profile to become the TSF foreground service")
            })?;
        }
        assert_eq!(
            unsafe { keys.GetForeground() }
                .expect("query TSF foreground after activating test profile"),
            TEST_SERVICE_CLSID
        );
        if interactive {
            let context = context.as_ref().expect("real TSF context");
            verify_conversion_focus(&thread_manager, &document, &keys)?;
            assert_eq!(
                unsafe { context.GetActiveView()?.GetWnd()? },
                window.0,
                "the TSF edit context must be attached to the test window"
            );
            match &checks {
                WindowChecks::Latency => {
                    latency::measure(context, &document, &thread_manager, &keys, client)?
                }
                WindowChecks::RejectComposition => verify_composition_refusal(
                    context,
                    &thread_manager,
                    &keys,
                    client,
                    &composition,
                )?,
                WindowChecks::Protection(observation) => verify_protection(
                    context,
                    &thread_manager,
                    &keys,
                    client,
                    &scope,
                    observation.as_ref(),
                )?,
                WindowChecks::Conversion | WindowChecks::PendingSwitch => {
                    verify_conversion(
                        context,
                        &document,
                        &thread_manager,
                        &keys,
                        client,
                        &deny_writes,
                        &deny_next_write,
                    )?;
                    if matches!(checks, WindowChecks::PendingSwitch) {
                        verify_pending_document_switch(
                            context,
                            &document,
                            &thread_manager,
                            &keys,
                            client,
                        )?;
                    }
                }
                WindowChecks::Configured(observation, saved, expected, live_display) => {
                    verify_configured_profile(
                        context,
                        &thread_manager,
                        &keys,
                        client,
                        &scope,
                        &deny_writes,
                        (observation, saved.as_deref(), *expected, *live_display),
                    )?
                }
                WindowChecks::Wired(observation, set) => verify_wired_profile(
                    context,
                    &document,
                    &thread_manager,
                    &keys,
                    client,
                    &scope,
                    (observation, *set),
                )?,
                WindowChecks::PendingFinalizeSwitch => verify_pending_finalize_switch(
                    context,
                    &document,
                    &thread_manager,
                    &keys,
                    client,
                )?,
                WindowChecks::Learning(observation) => verify_learning_commits(
                    context,
                    &document,
                    &thread_manager,
                    &keys,
                    client,
                    observation,
                )?,
                WindowChecks::RankedCandidates(expected) => verify_ranked_candidates(
                    context,
                    &document,
                    &thread_manager,
                    &keys,
                    client,
                    expected,
                )?,
                WindowChecks::Keys | WindowChecks::FailedHost(_) => {
                    verify_key_edit(context, &keys, client, &scope, &deny_writes)?;
                    verify_document_switch(context, &document, &thread_manager, &keys, client)?;
                    if let WindowChecks::FailedHost(observation) = &checks {
                        assert_eq!(observation.dispatched(), 0);
                    }
                }
                WindowChecks::Activation => unreachable!("headless activation has no input checks"),
            }
        }
        Ok(())
    }));
    let removed = profile.remove();
    let foreground_released = unsafe { keys.GetForeground() }.and_then(|foreground| {
        if foreground == TEST_SERVICE_CLSID {
            Err(windows_core::Error::new(
                E_FAIL,
                "the test profile still owns the TSF foreground",
            ))
        } else {
            Ok(())
        }
    });
    let detached = associate_document(&thread_manager, window.0, None);
    let popped = unsafe { document.Pop(TF_POPF_ALL) };
    let deactivated = unsafe { thread_manager.Deactivate() };
    drop(keys);
    drop(profile);
    drop(context);
    drop(document);
    drop(owner);
    drop(registration);
    drop(window);
    let unloaded = if matches!(checks, WindowChecks::RejectComposition) {
        // Check after TSF and the COM apartment have both been shut down.
        drop(thread_manager);
        drop(_apartment);
        if DllCanUnloadNow() == S_OK {
            Ok(())
        } else {
            Err(windows_core::Error::new(
                E_FAIL,
                "the test service still has references after COM apartment teardown",
            ))
        }
    } else if machine_registered || library.is_some() {
        pump_until(&thread_manager, installed_service_idle)
    } else {
        pump_until(&thread_manager, || Ok(DllCanUnloadNow() == S_OK))
    };
    let cleanup = removed
        .and(foreground_released)
        .and(detached)
        .and(popped)
        .and(deactivated)
        .and(unloaded);
    if let Err(error) = &cleanup {
        eprintln!("TSF test cleanup failed: {error}");
    }
    match test {
        Ok(result) => result.and(cleanup),
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

use windows::Win32::{
    Foundation::{E_NOTIMPL, E_OUTOFMEMORY, E_POINTER, LPARAM, WPARAM},
    System::Com::CoTaskMemAlloc,
    UI::{
        Input::KeyboardAndMouse::{
            VK_A, VK_B, VK_BACK, VK_DOWN, VK_ESCAPE, VK_N, VK_RETURN, VK_SPACE, VK_TAB, VK_UP,
        },
        TextServices::{
            GUID_COMPARTMENT_KEYBOARD_DISABLED, GUID_PROP_ATTRIBUTE, IS_DEFAULT, IS_PASSWORD,
            ITextStoreACP, ITfCandidateListUIElement, ITfCompartmentMgr, ITfContext,
            ITfContextComposition, ITfContextOwnerCompositionServices, ITfInputScope,
            ITfInputScope_Impl, ITfRangeACP, InputScope, TF_ES_READ,
        },
        WindowsAndMessaging::{
            DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, SW_SHOW, SetForegroundWindow,
            ShowWindow, TranslateMessage, WS_OVERLAPPEDWINDOW,
        },
    },
};
use windows_core::{BSTR, VARIANT};

#[implement(ITfInputScope)]
struct AppScope(InputScope);

impl ITfInputScope_Impl for AppScope_Impl {
    fn GetInputScopes(&self, scopes: *mut *mut InputScope, count: *mut u32) -> Result<()> {
        if scopes.is_null() || count.is_null() {
            return Err(E_POINTER.into());
        }
        if self.0 == InputScope(-1) {
            return Err(E_FAIL.into());
        }
        let value = unsafe { CoTaskMemAlloc(size_of::<InputScope>()) }.cast::<InputScope>();
        if value.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        unsafe {
            value.write(self.0);
            scopes.write(value);
            count.write(1);
        }
        Ok(())
    }
    fn GetPhrase(&self, _: *mut *mut BSTR, _: *mut u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn GetRegularExpression(&self) -> Result<BSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetSRGS(&self) -> Result<BSTR> {
        Err(E_NOTIMPL.into())
    }
    fn GetXML(&self) -> Result<BSTR> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(ITfEditSession)]
struct ReadDocument {
    context: ITfContext,
    contents: Rc<Cell<(u32, [u16; 2])>>,
    caret: Rc<Cell<(i32, i32)>>,
    decorated: Rc<Cell<bool>>,
}

impl ITfEditSession_Impl for ReadDocument_Impl {
    fn DoEditSession(&self, cookie: u32) -> Result<()> {
        let start = unsafe { self.context.GetStart(cookie)? };
        let mut shifted = 0;
        let mut read = 0;
        let mut text = [0; 2];
        unsafe {
            start.ShiftEnd(cookie, 2, &mut shifted, ptr::null())?;
            start.GetText(cookie, 0, &mut text, &mut read)?;
        }
        self.contents.set((read, text));
        let mut selections = [windows::Win32::UI::TextServices::TF_SELECTION::default()];
        let mut count = 0;
        let result = unsafe {
            self.context.GetSelection(
                cookie,
                windows::Win32::UI::TextServices::TF_DEFAULT_SELECTION,
                &mut selections,
                &mut count,
            )
        };
        let [selection] = selections;
        let range = std::mem::ManuallyDrop::into_inner(selection.range).ok_or(E_FAIL)?;
        result?;
        assert_eq!(count, 1);
        let acp: ITfRangeACP = range.cast()?;
        let mut position = 0;
        let mut length = 0;
        unsafe { acp.GetExtent(&mut position, &mut length)? };
        self.caret.set((position, length));
        let at_start = unsafe { self.context.GetStart(cookie)? };
        unsafe { at_start.ShiftEnd(cookie, 1, &mut shifted, ptr::null())? };
        let value = unsafe {
            self.context
                .GetProperty(&GUID_PROP_ATTRIBUTE)?
                .GetValue(cookie, &at_start)?
        };
        self.decorated.set(
            (unsafe { value.as_raw().Anonymous.Anonymous.vt })
                == windows::Win32::System::Variant::VT_I4.0,
        );
        Ok(())
    }
}

/// The current COM reference count, for comparing before and after an operation.
fn reference_count(object: &impl Interface) -> u32 {
    let raw = object.as_raw();
    unsafe {
        let vtable = *raw.cast::<*const windows_core::IUnknown_Vtbl>();
        ((*vtable).AddRef)(raw);
        ((*vtable).Release)(raw)
    }
}

fn verify_composition_refusal(
    context: &ITfContext,
    thread_manager: &ITfThreadMgr,
    keys: &ITfKeystrokeMgr,
    client: u32,
    control: &text_store::CompositionControl,
) -> Result<()> {
    let flags = TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READ.0);
    let contents = Rc::new(Cell::new((0, [0; 2])));
    let reader: ITfEditSession = ReadDocument {
        context: context.clone(),
        contents: contents.clone(),
        caret: Rc::default(),
        decorated: Rc::default(),
    }
    .into();
    let compartments: ITfCompartmentMgr = context.cast()?;
    unsafe {
        compartments
            .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)?
            .SetValue(client, &VARIANT::from(0_i32))?;
        let a = WPARAM(usize::from(VK_A.0));
        let b = WPARAM(usize::from(VK_B.0));
        control.reject.set(true);
        assert!(keys.TestKeyDown(a, LPARAM(0))?.as_bool());
        let managers = reference_count(thread_manager);
        assert!(!keys.KeyDown(a, LPARAM(0))?.as_bool());
        assert_eq!(control.rejected.get(), 1);
        // Windows keeps the refused composition sink (#516). That sink must not
        // keep the thread manager alive as well.
        assert_eq!(reference_count(thread_manager), managers);
        assert!(!has_composition(context)?);
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(
            contents.get().0,
            0,
            "rejection must not modify the document"
        );

        control.reject.set(false);
        assert!(keys.KeyDown(b, LPARAM(0))?.as_bool());
        assert_eq!(control.started.get(), 1);
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get(), (1, [u16::from(b'b'), 0]));
        assert!(
            keys.KeyDown(WPARAM(usize::from(VK_ESCAPE.0)), LPARAM(0))?
                .as_bool()
        );
        assert_eq!(control.ended.get(), 1);
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get().0, 0);
    }
    Ok(())
}

fn verify_key_edit(
    context: &ITfContext,
    keys: &ITfKeystrokeMgr,
    client: u32,
    scope: &Cell<InputScope>,
    deny_writes: &Cell<bool>,
) -> Result<()> {
    let flags = TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READ.0);
    let contents = Rc::new(Cell::new((0, [0; 2])));
    let caret = Rc::new(Cell::new((0, 0)));
    let decorated = Rc::new(Cell::new(false));
    let reader: ITfEditSession = ReadDocument {
        context: context.clone(),
        contents: contents.clone(),
        caret: caret.clone(),
        decorated: decorated.clone(),
    }
    .into();
    let compartments: ITfCompartmentMgr = context.cast()?;
    unsafe {
        let key = WPARAM(usize::from(VK_A.0));
        scope.set(IS_DEFAULT);
        // Browsers can leave the disable compartment unset in ordinary fields.
        compartments
            .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)?
            .SetValue(client, &VARIANT::from(0_i32))?;
        compartments.ClearCompartment(client, &GUID_COMPARTMENT_KEYBOARD_DISABLED)?;
        scope.set(IS_PASSWORD);
        assert!(!keys.TestKeyDown(key, LPARAM(0))?.as_bool());
        assert!(!keys.KeyDown(key, LPARAM(0))?.as_bool());
        scope.set(IS_DEFAULT);
        assert!(keys.TestKeyDown(key, LPARAM(0))?.as_bool());
        assert!(keys.KeyDown(key, LPARAM(0))?.as_bool());
        assert!(
            keys.KeyDown(WPARAM(usize::from(VK_ESCAPE.0)), LPARAM(0))?
                .as_bool()
        );
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get(), (0, [0; 2]));

        let disabled = compartments.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)?;
        disabled.SetValue(client, &VARIANT::from(1_i32))?;
        assert!(!keys.TestKeyDown(key, LPARAM(0))?.as_bool());
        assert!(!keys.KeyDown(key, LPARAM(0))?.as_bool());
        disabled.SetValue(client, &VARIANT::from(0_i32))?;
        let tab = WPARAM(usize::from(VK_TAB.0));
        assert!(!keys.TestKeyDown(tab, LPARAM(0))?.as_bool());
        assert!(!keys.KeyDown(tab, LPARAM(0))?.as_bool());
        scope.set(IS_PASSWORD);
        assert!(!keys.TestKeyDown(key, LPARAM(0))?.as_bool());
        assert!(!keys.KeyDown(key, LPARAM(0))?.as_bool());
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(
            contents.get(),
            (0, [0; 2]),
            "protected input must not edit the TSF document"
        );
        scope.set(IS_DEFAULT);
        assert!(
            keys.TestKeyDown(key, LPARAM(0))?.as_bool(),
            "ordinary input recognition"
        );
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get(), (0, [0; 2]), "key inspection must not edit");
        assert!(
            keys.KeyDown(key, LPARAM(0))?.as_bool(),
            "key must be consumed by the TIP"
        );
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get(), (1, [u16::from(b'a'), 0]));
        assert_eq!(caret.get(), (1, 0));
        assert!(decorated.get());

        let second = WPARAM(usize::from(VK_B.0));
        deny_writes.set(true);
        assert!(keys.TestKeyDown(second, LPARAM(0))?.as_bool());
        assert!(!keys.KeyDown(second, LPARAM(0))?.as_bool());
        deny_writes.set(false);
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get(), (1, [u16::from(b'a'), 0]));
        assert!(keys.KeyDown(second, LPARAM(0))?.as_bool());
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get(), (2, [u16::from(b'a'), u16::from(b'b')]));
        assert_eq!(caret.get(), (2, 0));

        let back = WPARAM(usize::from(VK_BACK.0));
        assert!(keys.KeyDown(back, LPARAM(0))?.as_bool());
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get(), (1, [u16::from(b'a'), 0]));

        let compositions: ITfContextComposition = context.cast()?;
        let owner: ITfContextOwnerCompositionServices = context.cast()?;
        let mut views = [None];
        let mut fetched = 0;
        compositions
            .EnumCompositions()?
            .Next(&mut views, &mut fetched)?;
        assert_eq!(fetched, 1);
        owner.TerminateComposition(views[0].as_ref().expect("preedit composition"))?;
        assert!(!keys.KeyDown(back, LPARAM(0))?.as_bool());
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get(), (1, [u16::from(b'a'), 0]));
        assert!(keys.KeyDown(second, LPARAM(0))?.as_bool());
        let escape = WPARAM(usize::from(VK_ESCAPE.0));
        assert!(keys.KeyDown(escape, LPARAM(0))?.as_bool());
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get(), (1, [u16::from(b'a'), 0]));
        assert!(!keys.KeyDown(escape, LPARAM(0))?.as_bool());

        let write = TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READWRITE.0);
        change_selection(context, client, write, Some("𠮷"), 1, 1)?;
        assert!(
            !keys.TestKeyDown(key, LPARAM(0))?.as_bool(),
            "split surrogate"
        );
        assert!(!keys.KeyDown(key, LPARAM(0))?.as_bool());
        let original: Vec<_> = "𠮷".encode_utf16().collect();
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get().1.as_slice(), original);

        change_selection(context, client, write, None, 0, 2)?;
        assert!(keys.KeyDown(key, LPARAM(0))?.as_bool());
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get(), (1, [u16::from(b'a'), 0]));
        assert!(keys.KeyDown(back, LPARAM(0))?.as_bool());
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get().1.as_slice(), original);
        assert_eq!(
            caret.get(),
            (0, 2),
            "cancel restores the original selection"
        );

        change_selection(context, client, write, Some(""), 0, 0)?;
        assert!(keys.KeyDown(key, LPARAM(0))?.as_bool());
        scope.set(IS_PASSWORD);
        assert!(!keys.TestKeyDown(back, LPARAM(0))?.as_bool());
        assert!(!keys.KeyDown(back, LPARAM(0))?.as_bool());
        scope.set(IS_DEFAULT);
        assert!(
            !keys.KeyDown(back, LPARAM(0))?.as_bool(),
            "old preedit must stay invalid"
        );
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(
            contents.get(),
            (1, [u16::from(b'a'), 0]),
            "protected text must be unchanged"
        );

        change_selection(context, client, write, Some(""), 0, 0)?;
    }
    Ok(())
}

#[implement(ITfEditSession)]
struct ChangeSelection {
    context: ITfContext,
    replacement: Option<Vec<u16>>,
    start: i32,
    end: i32,
}

impl ITfEditSession_Impl for ChangeSelection_Impl {
    fn DoEditSession(&self, cookie: u32) -> Result<()> {
        use windows::Win32::UI::TextServices::{
            TF_AE_END, TF_ANCHOR_START, TF_SELECTION, TF_SELECTIONSTYLE,
        };
        unsafe {
            if let Some(replacement) = self.replacement.as_ref() {
                let all = self.context.GetStart(cookie)?;
                let end = self.context.GetEnd(cookie)?;
                all.ShiftEndToRange(cookie, &end, TF_ANCHOR_START)?;
                all.SetText(cookie, 0, replacement)?;
            }
            let range = self.context.GetStart(cookie)?;
            let acp: ITfRangeACP = range.cast()?;
            acp.SetExtent(self.start, self.end - self.start)?;
            let selection = TF_SELECTION {
                range: std::mem::ManuallyDrop::new(Some(range)),
                style: TF_SELECTIONSTYLE {
                    ase: TF_AE_END,
                    fInterimChar: false.into(),
                },
            };
            let outcome = self
                .context
                .SetSelection(cookie, std::slice::from_ref(&selection));
            drop(std::mem::ManuallyDrop::into_inner(selection.range));
            outcome
        }
    }
}

fn change_selection(
    context: &ITfContext,
    client: u32,
    flags: TF_CONTEXT_EDIT_CONTEXT_FLAGS,
    replacement: Option<&str>,
    start: i32,
    end: i32,
) -> Result<()> {
    let session: ITfEditSession = ChangeSelection {
        context: context.clone(),
        replacement: replacement.map(|text| text.encode_utf16().collect()),
        start,
        end,
    }
    .into();
    unsafe { context.RequestEditSession(client, &session, flags)?.ok() }
}

fn second_document(thread: &ITfThreadMgr, client: u32) -> Result<(ITfDocumentMgr, Window)> {
    let window = Window(unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            windows_core::w!("STATIC"),
            windows_core::w!("DIY IME TSF second document"),
            WS_OVERLAPPEDWINDOW,
            50,
            50,
            540,
            180,
            None,
            None,
            None,
            None,
        )?
    });
    let other = create_test_document(thread, client, window.0)?;
    associate_document(thread, window.0, Some(&other))?;
    Ok((other, window))
}

fn create_test_document(
    thread: &ITfThreadMgr,
    client: u32,
    window: HWND,
) -> Result<ITfDocumentMgr> {
    let store: ITextStoreACP =
        text_store::Store::new(window, Rc::new(Cell::new(IS_DEFAULT)), Rc::default()).into();
    let owner: IUnknown = store.cast()?;
    let other = unsafe { thread.CreateDocumentMgr()? };
    let mut context = None;
    let mut cookie = 0;
    unsafe {
        other.CreateContext(client, 0, &owner, &mut context, &mut cookie)?;
        other.Push(&context.ok_or(E_FAIL)?)?;
    }
    Ok(other)
}

fn associate_document(
    thread: &ITfThreadMgr,
    window: HWND,
    document: Option<&ITfDocumentMgr>,
) -> Result<()> {
    let mut previous = ptr::null_mut();
    unsafe {
        let document = document.map_or(ptr::null_mut(), Interface::as_raw);
        (thread.vtable().AssociateFocus)(thread.as_raw(), window, document, &mut previous).ok()?;
        if !previous.is_null() {
            drop(ITfDocumentMgr::from_raw(previous));
        }
    }
    Ok(())
}

fn focus_document(thread: &ITfThreadMgr, document: &ITfDocumentMgr) -> Result<()> {
    let window = unsafe { document.GetTop()?.GetActiveView()?.GetWnd()? };
    unsafe {
        let _ = ShowWindow(window, SW_SHOW);
        bring_to_front(window);
        let _ = SetFocus(window);
    }
    pump_until(thread, || unsafe {
        Ok(GetFocus() == window && thread.GetFocus().is_ok_and(|focused| &focused == document))
    })
    .inspect_err(|_| eprintln!("Windows did not focus the requested test document window"))
}

fn wait_for_conversion_request(
    thread: &ITfThreadMgr,
    document: &ITfDocumentMgr,
    keys: &ITfKeystrokeMgr,
    space: WPARAM,
) -> Result<()> {
    pump_until(thread, || unsafe {
        verify_conversion_focus(thread, document, keys)?;
        if !keys
            .TestKeyDown(WPARAM(usize::from(VK_BACK.0)), LPARAM(0))?
            .as_bool()
        {
            let context = document.GetTop()?;
            let compartments: ITfCompartmentMgr = context.cast()?;
            let flag = compartments
                .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)?
                .GetValue()?;
            let variant = flag.as_raw().Anonymous.Anonymous.vt;
            eprintln!(
                "Synthetic document after Backspace passthrough: keyboard flag variant={variant}, TSF composition present={}",
                has_composition(&context)?
            );
            return Err(windows_core::Error::new(
                E_FAIL,
                "the test service passed Backspace through while waiting for conversion",
            ));
        }
        Ok(keys.TestKeyDown(space, LPARAM(0))?.as_bool())
    })
    .inspect_err(|error| eprintln!("waiting for the Stage B adapter to accept conversion: {error}"))
}

fn verify_conversion_focus(
    thread: &ITfThreadMgr,
    document: &ITfDocumentMgr,
    keys: &ITfKeystrokeMgr,
) -> Result<()> {
    if !unsafe { thread.IsThreadFocus()? }.as_bool() || unsafe { thread.GetFocus()? } != *document {
        return Err(windows_core::Error::new(
            E_FAIL,
            "the test document lost the TSF foreground during conversion",
        ));
    }
    if unsafe { keys.GetForeground()? } != TEST_SERVICE_CLSID {
        return Err(windows_core::Error::new(
            E_FAIL,
            "the test profile lost the TSF foreground during conversion",
        ));
    }
    Ok(())
}

fn has_composition(context: &ITfContext) -> Result<bool> {
    let compositions: ITfContextComposition = context.cast()?;
    let mut views = [None];
    let mut fetched = 0;
    unsafe {
        compositions
            .EnumCompositions()?
            .Next(&mut views, &mut fetched)?
    };
    Ok(fetched != 0)
}

fn verify_document_switch(
    context: &ITfContext,
    document: &ITfDocumentMgr,
    thread: &ITfThreadMgr,
    keys: &ITfKeystrokeMgr,
    client: u32,
) -> Result<()> {
    let flags = TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READ.0);
    let contents = Rc::new(Cell::new((0, [0; 2])));
    let reader: ITfEditSession = ReadDocument {
        context: context.clone(),
        contents: contents.clone(),
        caret: Rc::default(),
        decorated: Rc::default(),
    }
    .into();
    let key = WPARAM(usize::from(VK_A.0));
    unsafe {
        assert!(keys.KeyDown(key, LPARAM(0))?.as_bool());
        let (other, _other_window) = second_document(thread, client)?;
        focus_document(thread, &other)?;
        focus_document(thread, document)?;
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(
            contents.get(),
            (0, [0; 2]),
            "focus loss must cancel old preedit"
        );
        other.Pop(TF_POPF_ALL)?;
        assert!(
            !keys
                .KeyDown(WPARAM(usize::from(VK_BACK.0)), LPARAM(0))?
                .as_bool()
        );
    }
    Ok(())
}

fn ranked_dictionary_fixture() -> bool {
    std::env::var("DIY_IME_TEST_RANKED").as_deref() == Ok("1")
}

fn first_kousui_candidate() -> &'static str {
    if ranked_dictionary_fixture() {
        "香水"
    } else {
        "降水"
    }
}

fn verify_conversion(
    context: &ITfContext,
    document: &ITfDocumentMgr,
    thread: &ITfThreadMgr,
    keys: &ITfKeystrokeMgr,
    client: u32,
    deny_writes: &Cell<bool>,
    deny_next_write: &Cell<bool>,
) -> Result<()> {
    let flags = TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READ.0);
    let contents = Rc::new(Cell::new((0, [0; 2])));
    let reader: ITfEditSession = ReadDocument {
        context: context.clone(),
        contents: contents.clone(),
        caret: Rc::default(),
        decorated: Rc::default(),
    }
    .into();
    let compartment_manager: ITfCompartmentMgr = context.cast()?;
    let space = WPARAM(usize::from(VK_SPACE.0));
    unsafe {
        compartment_manager
            .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)?
            .SetValue(client, &VARIANT::from(0_i32))?;
        for key in b"KOUSUI" {
            assert!(
                keys.KeyDown(WPARAM(usize::from(*key)), LPARAM(0))?
                    .as_bool()
            );
        }
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(
            contents.get(),
            (2, [u16::from(b'k'), u16::from(b'o')]),
            "the synthetic preedit must be displayed before waiting for the Host"
        );
        let waiting_for_request = std::time::Instant::now();
        wait_for_conversion_request(thread, document, keys, space)?;
        let request_accepted_ms = waiting_for_request.elapsed().as_millis();
        let conversion_started = std::time::Instant::now();
        assert!(keys.KeyDown(space, LPARAM(0))?.as_bool());
        let conversion_callback_us = conversion_started.elapsed().as_micros();
        deny_next_write.set(true);
        pump_until(thread, || {
            verify_conversion_focus(thread, document, keys)?;
            if !has_composition(context)? {
                return Err(windows_core::Error::new(
                    E_FAIL,
                    "TSF ended the composition before candidates appeared while the test document and profile had focus",
                ));
            }
            Ok(candidate_list(thread, document)?.is_some())
        })
        .inspect_err(|error| eprintln!("starting candidate list: {error}"))?;
        assert!(
            !deny_next_write.get(),
            "the test must reject one write before showing candidates"
        );
        eprintln!(
            "stage_b_request_accepted_ms={request_accepted_ms} space_callback_us={conversion_callback_us} space_to_candidates_ms={}",
            conversion_started.elapsed().as_millis()
        );
        let initial = candidate_list(thread, document)?.ok_or(E_FAIL)?;
        assert!(initial.IsShown()?.as_bool());
        assert!(initial.GetCount()? >= 3);
        let start = initial.GetSelection()?;
        if ranked_dictionary_fixture() {
            let expected = ["香水", "降水", "硬水", "幸水", "鉱水", "交綏"];
            assert_eq!(initial.GetCount()? as usize, expected.len());
            for (index, candidate) in expected.into_iter().enumerate() {
                assert_eq!(initial.GetString(index as u32)?.to_string(), candidate);
            }
        }
        assert_eq!(
            initial.GetString(start)?.to_string(),
            first_kousui_candidate()
        );
        for (key, forward) in [(VK_DOWN, true), (VK_SPACE, true), (VK_UP, false)] {
            let previous = initial.GetSelection()?;
            let count = initial.GetCount()?;
            let expected = if forward {
                (previous + 1) % count
            } else {
                (previous + count - 1) % count
            };
            assert!(
                keys.TestKeyDown(WPARAM(usize::from(key.0)), LPARAM(0))?
                    .as_bool()
            );
            assert_eq!(
                initial.GetSelection()?,
                previous,
                "inspection does not move selection"
            );
            assert!(
                keys.KeyDown(WPARAM(usize::from(key.0)), LPARAM(0))?
                    .as_bool()
            );
            assert_eq!(initial.GetSelection()?, expected);
            let text = initial.GetString(expected)?.to_string();
            let rendered: Vec<_> = text.encode_utf16().collect();
            context.RequestEditSession(client, &reader, flags)?.ok()?;
            assert_eq!(contents.get().1.as_slice(), rendered);
        }

        let escape = WPARAM(usize::from(VK_ESCAPE.0));
        assert!(keys.KeyDown(escape, LPARAM(0))?.as_bool());
        assert!(candidate_list(thread, document)?.is_none());
        assert_eq!(initial.GetCount()?, 0);
        assert!(initial.GetSelection().is_err());
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get(), (2, [u16::from(b'k'), u16::from(b'o')]));

        assert!(keys.KeyDown(space, LPARAM(0))?.as_bool());
        pump_until(thread, || Ok(candidate_list(thread, document)?.is_some()))
            .inspect_err(|_| eprintln!("candidate list after returning to raw input"))?;
        let enter = WPARAM(usize::from(VK_RETURN.0));
        let list = candidate_list(thread, document)?.ok_or(E_FAIL)?;
        assert!(
            keys.KeyDown(WPARAM(usize::from(VK_DOWN.0)), LPARAM(0))?
                .as_bool()
        );
        let expected: Vec<_> = list
            .GetString(list.GetSelection()?)?
            .to_string()
            .encode_utf16()
            .collect();

        deny_writes.set(true);
        assert!(keys.TestKeyDown(enter, LPARAM(0))?.as_bool());
        assert!(!keys.KeyDown(enter, LPARAM(0))?.as_bool());
        deny_writes.set(false);
        assert!(candidate_list(thread, document)?.is_some());
        assert!(keys.KeyDown(enter, LPARAM(0))?.as_bool());
        assert_eq!(list.GetCount()?, 0);
        assert!(!keys.KeyDown(enter, LPARAM(0))?.as_bool());
        assert!(!keys.KeyDown(escape, LPARAM(0))?.as_bool());
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get().1.as_slice(), expected);

        let write = TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READWRITE.0);
        change_selection(context, client, write, Some(""), 0, 0)?;
        pump_messages(thread)?;
        let n = WPARAM(usize::from(VK_N.0));
        assert!(keys.KeyDown(n, LPARAM(0))?.as_bool());
        let finalize_started = std::time::Instant::now();
        assert!(keys.KeyDown(enter, LPARAM(0))?.as_bool());
        let finalize_callback_us = finalize_started.elapsed().as_micros();
        assert!(keys.KeyDown(enter, LPARAM(0))?.as_bool());
        let nasal: Vec<_> = "ん".encode_utf16().collect();
        pump_until(thread, || {
            context.RequestEditSession(client, &reader, flags)?.ok()?;
            Ok(contents.get().0 == 1 && contents.get().1[..1] == nasal)
        })
        .inspect_err(|_| eprintln!("finalize result did not reach the active test document"))?;
        eprintln!(
            "stage_b_enter_callback_us={finalize_callback_us} enter_to_commit_ms={}",
            finalize_started.elapsed().as_millis()
        );
        assert!(!keys.KeyDown(enter, LPARAM(0))?.as_bool());
        assert!(!keys.KeyDown(escape, LPARAM(0))?.as_bool());
        assert!(candidate_list(thread, document)?.is_none());

        change_selection(context, client, write, Some(""), 0, 0)?;
        pump_messages(thread)?;
        assert!(keys.KeyDown(n, LPARAM(0))?.as_bool());
        assert!(keys.KeyDown(space, LPARAM(0))?.as_bool());
        pump_until(thread, || {
            context.RequestEditSession(client, &reader, flags)?.ok()?;
            Ok(contents.get().0 == 1 && contents.get().1[..1] == nasal)
        })
        .inspect_err(|_| eprintln!("Space did not resolve the pending romaji reading"))?;
        assert!(
            has_composition(context)?,
            "Space must leave the result uncommitted"
        );
        assert!(keys.KeyDown(enter, LPARAM(0))?.as_bool());
        pump_until(thread, || Ok(!has_composition(context)?))?;
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get().1[..1], nasal);

        change_selection(context, client, write, Some(""), 0, 0)?;
        pump_messages(thread)?;
        for key in b"KOUSUI" {
            assert!(
                keys.KeyDown(WPARAM(usize::from(*key)), LPARAM(0))?
                    .as_bool()
            );
        }
        assert!(keys.KeyDown(space, LPARAM(0))?.as_bool());
        pump_until(thread, || Ok(candidate_list(thread, document)?.is_some()))?;
        let old = candidate_list(thread, document)?.ok_or(E_FAIL)?;
        let (other, _other_window) = second_document(thread, client)?;
        focus_document(thread, &other)?;
        focus_document(thread, document)?;
        pump_messages(thread)?;
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get(), (0, [0; 2]));
        assert!(candidate_list(thread, document)?.is_none());
        assert_eq!(old.GetCount()?, 0);
        assert!(old.GetString(0).is_err());
        assert!(!keys.TestKeyDown(space, LPARAM(0))?.as_bool());
        other.Pop(TF_POPF_ALL)?;
    }
    Ok(())
}

fn verify_wired_profile(
    context: &ITfContext,
    document: &ITfDocumentMgr,
    thread: &ITfThreadMgr,
    keys: &ITfKeystrokeMgr,
    client: u32,
    scope: &Cell<InputScope>,
    (observation, set): (&Observation, bool),
) -> Result<()> {
    let flags = TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READ.0);
    let contents = Rc::new(Cell::new((0, [0; 2])));
    let reader: ITfEditSession = ReadDocument {
        context: context.clone(),
        contents: contents.clone(),
        caret: Rc::default(),
        decorated: Rc::default(),
    }
    .into();
    let compartments: ITfCompartmentMgr = context.cast()?;
    unsafe {
        compartments
            .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)?
            .SetValue(client, &VARIANT::from(0_i32))?;
        let press = |key: u16| -> Result<()> {
            assert!(keys.KeyDown(WPARAM(usize::from(key)), LPARAM(0))?.as_bool());
            Ok(())
        };
        let convert = || -> Result<()> {
            pump_until(thread, || {
                Ok(keys
                    .TestKeyDown(WPARAM(usize::from(b'K')), LPARAM(0))?
                    .as_bool())
            })?;
            for &key in b"KOUSUI" {
                press(u16::from(key))?;
            }
            // A selected graph consumes Convert while warming up without
            // forwarding input. Retry only until the first dispatch.
            let before = observation.dispatched();
            let mut retry = std::time::Instant::now();
            pump_until(thread, || {
                verify_conversion_focus(thread, document, keys)?;
                if observation.dispatched() > before {
                    return Ok(true);
                }
                if std::time::Instant::now() >= retry {
                    press(VK_UP.0)?;
                    retry = std::time::Instant::now() + std::time::Duration::from_millis(250);
                }
                Ok(false)
            })
        };
        let show = || -> Result<()> {
            convert()?;
            pump_until(thread, || Ok(candidate_list(thread, document)?.is_some()))?;
            let list = candidate_list(thread, document)?.ok_or(E_FAIL)?;
            assert_eq!(list.GetCount()?, if set { 2 } else { 1 });
            assert_eq!(list.GetSelection()?, 0);
            assert_eq!(list.GetString(0)?.to_string(), "香水");
            if set {
                assert_eq!(list.GetString(1)?.to_string(), "降水");
            }
            Ok(())
        };
        show()?;
        press(VK_ESCAPE.0)?;
        assert!(candidate_list(thread, document)?.is_none());
        press(VK_ESCAPE.0)?;
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get().0, 0);
        assert!(!has_composition(context)?);

        let other = create_test_document(thread, client, context.GetActiveView()?.GetWnd()?)?;
        convert()?;
        thread.SetFocus(&other)?;
        pump_messages(thread)?;
        assert!(candidate_list(thread, &other)?.is_none());
        assert!(!has_composition(&other.GetTop()?)?);
        thread.SetFocus(document)?;
        other.Pop(TF_POPF_ALL)?;
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get().0, 0);
        show()?;
        if set {
            press(VK_DOWN.0)?;
        }
        press(VK_RETURN.0)?;
        pump_until(thread, || Ok(!has_composition(context)?))?;
        assert!(candidate_list(thread, document)?.is_none());
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        let first = if set { '降' } else { '香' };
        assert_eq!(contents.get(), (2, [first as u16, '水' as u16]));
        scope.set(IS_PASSWORD);
        let before = observation.dispatched();
        for key in [u16::from(b'K'), VK_UP.0, VK_RETURN.0] {
            assert!(!keys.KeyDown(WPARAM(usize::from(key)), LPARAM(0))?.as_bool());
        }
        pump_messages(thread)?;
        assert_eq!(observation.dispatched(), before);
    }
    Ok(())
}

fn verify_configured_profile(
    context: &ITfContext,
    thread: &ITfThreadMgr,
    keys: &ITfKeystrokeMgr,
    client: u32,
    scope: &Cell<InputScope>,
    deny_writes: &Cell<bool>,
    (observation, saved, expected, live_display): (&Observation, Option<&Path>, [u16; 2], bool),
) -> Result<()> {
    let document = unsafe { context.GetDocumentMgr()? };
    let flags = TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READ.0);
    let contents = Rc::new(Cell::new((0, [0; 2])));
    let reader: ITfEditSession = ReadDocument {
        context: context.clone(),
        contents: contents.clone(),
        caret: Rc::default(),
        decorated: Rc::default(),
    }
    .into();
    let compartments: ITfCompartmentMgr = context.cast()?;
    let convert = WPARAM(usize::from(VK_UP.0));
    let commit = WPARAM(usize::from(VK_DOWN.0));
    unsafe {
        compartments
            .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)?
            .SetValue(client, &VARIANT::from(0_i32))?;
        // Saved profiles load on the message pump after the service gains focus.
        pump_until(thread, || {
            Ok(keys
                .TestKeyDown(WPARAM(usize::from(b'K')), LPARAM(0))?
                .as_bool())
        })
        .inspect_err(|_| eprintln!("configured profile did not accept initial key"))?;
        for key in b"KANA" {
            assert!(
                keys.KeyDown(WPARAM(usize::from(*key)), LPARAM(0))?
                    .as_bool()
            );
        }
        if live_display {
            pump_until(thread, || {
                context.RequestEditSession(client, &reader, flags)?.ok()?;
                Ok(contents.get() == (2, expected))
            })
            .inspect_err(|_| {
                eprintln!(
                    "live display timed out; dispatched={}, UTF-16 length={}",
                    observation.dispatched(),
                    contents.get().0
                );
            })?;
            assert!(has_composition(context)?);
            assert!(candidate_list(thread, &document)?.is_none());
        }
        for default_key in [VK_SPACE, VK_RETURN] {
            let key = WPARAM(usize::from(default_key.0));
            assert!(!keys.TestKeyDown(key, LPARAM(0))?.as_bool());
            assert!(!keys.KeyDown(key, LPARAM(0))?.as_bool());
        }
        wait_for_conversion_request(thread, &document, keys, convert)?;
        let already_dispatched = observation.dispatched();
        deny_writes.set(true);
        let handled = keys.KeyDown(convert, LPARAM(0));
        deny_writes.set(false);
        assert!(
            handled?.as_bool(),
            "a remapped conversion needs only a read edit session"
        );
        pump_until(thread, || {
            context.RequestEditSession(client, &reader, flags)?.ok()?;
            Ok(contents.get() == (2, expected)
                && (!live_display || observation.dispatched() > already_dispatched))
        })
        .inspect_err(|_| {
            eprintln!(
                "configured preview timed out; dispatched={}",
                observation.dispatched()
            )
        })?;
        assert!(has_composition(context)?);
        assert!(candidate_list(thread, &document)?.is_none());
        let commit_preview = || -> Result<()> {
            assert!(keys.TestKeyDown(commit, LPARAM(0))?.as_bool());
            assert!(keys.KeyDown(commit, LPARAM(0))?.as_bool());
            pump_until(thread, || Ok(!has_composition(context)?)).inspect_err(|_| {
                eprintln!(
                    "configured commit timed out; dispatched={}",
                    observation.dispatched()
                )
            })
        };
        if let Some(profile) = saved {
            let held = profile.with_extension("activation-test-backup");
            assert!(
                !held.exists(),
                "the synthetic profile backup must be absent"
            );
            std::fs::rename(profile, &held).expect("temporarily remove the synthetic profile");
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(commit_preview));
            std::fs::rename(held, profile).expect("restore the synthetic profile");
            match result {
                Ok(result) => result?,
                Err(panic) => std::panic::resume_unwind(panic),
            }
        } else {
            commit_preview()?;
        }
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get(), (2, expected));

        scope.set(IS_PASSWORD);
        let dispatched = observation.dispatched();
        for key in [WPARAM(usize::from(VK_A.0)), convert, commit] {
            assert!(!keys.TestKeyDown(key, LPARAM(0))?.as_bool());
            assert!(!keys.KeyDown(key, LPARAM(0))?.as_bool());
        }
        pump_messages(thread)?;
        assert_eq!(observation.dispatched(), dispatched);
        assert!(!has_composition(context)?);

        scope.set(IS_DEFAULT);
        let (other, _other_window) = second_document(thread, client)?;
        assert!(
            keys.KeyDown(WPARAM(usize::from(VK_A.0)), LPARAM(0))?
                .as_bool()
        );
        wait_for_conversion_request(thread, &document, keys, convert)?;
        assert!(keys.KeyDown(commit, LPARAM(0))?.as_bool());
        focus_document(thread, &other)?;
        focus_document(thread, &document)?;
        pump_messages(thread)?;
        assert!(!has_composition(context)?);
        assert!(!keys.TestKeyDown(commit, LPARAM(0))?.as_bool());
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get(), (2, expected));
        other.Pop(TF_POPF_ALL)?;
    }
    Ok(())
}

fn verify_pending_finalize_switch(
    context: &ITfContext,
    document: &ITfDocumentMgr,
    thread: &ITfThreadMgr,
    keys: &ITfKeystrokeMgr,
    client: u32,
) -> Result<()> {
    let flags = TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READ.0);
    let contents = Rc::new(Cell::new((0, [0; 2])));
    let reader: ITfEditSession = ReadDocument {
        context: context.clone(),
        contents: contents.clone(),
        caret: Rc::default(),
        decorated: Rc::default(),
    }
    .into();
    let n = WPARAM(usize::from(VK_N.0));
    let enter = WPARAM(usize::from(VK_RETURN.0));
    let space = WPARAM(usize::from(VK_SPACE.0));
    let compartments: ITfCompartmentMgr = context.cast()?;
    let (other, _other_window) = second_document(thread, client)?;
    unsafe {
        compartments
            .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)?
            .SetValue(client, &VARIANT::from(0_i32))?;
        assert!(keys.KeyDown(n, LPARAM(0))?.as_bool());
        wait_for_conversion_request(thread, document, keys, space)?;
        assert!(keys.KeyDown(enter, LPARAM(0))?.as_bool());
        focus_document(thread, &other)?;
        focus_document(thread, document)?;
        pump_messages(thread)?;
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(
            contents.get(),
            (0, [0; 2]),
            "pending finalize must not survive focus change"
        );
        other.Pop(TF_POPF_ALL)?;
        assert!(!keys.TestKeyDown(enter, LPARAM(0))?.as_bool());
    }
    Ok(())
}

fn verify_ranked_candidates(
    context: &ITfContext,
    document: &ITfDocumentMgr,
    thread: &ITfThreadMgr,
    keys: &ITfKeystrokeMgr,
    client: u32,
    expected: &[String],
) -> Result<()> {
    let compartments: ITfCompartmentMgr = context.cast()?;
    let space = WPARAM(usize::from(VK_SPACE.0));
    unsafe {
        compartments
            .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)?
            .SetValue(client, &VARIANT::from(0_i32))?;
        for key in b"KOU" {
            assert!(
                keys.KeyDown(WPARAM(usize::from(*key)), LPARAM(0))?
                    .as_bool()
            );
        }
        wait_for_conversion_request(thread, document, keys, space)?;
        assert!(keys.KeyDown(space, LPARAM(0))?.as_bool());
        pump_until(thread, || Ok(candidate_list(thread, document)?.is_some()))?;
        let list = candidate_list(thread, document)?.ok_or(E_FAIL)?;
        assert_eq!(list.GetCount()? as usize, expected.len());
        for (index, candidate) in expected.iter().enumerate() {
            assert_eq!(&list.GetString(index as u32)?.to_string(), candidate);
        }
        assert_eq!(list.GetSelection()?, 0);
        assert!(
            keys.KeyDown(WPARAM(usize::from(VK_UP.0)), LPARAM(0))?
                .as_bool()
        );
        assert_eq!(list.GetSelection()? as usize, expected.len() - 1);
        assert_eq!(list.GetCurrentPage()?, 29);
        assert!(
            keys.KeyDown(WPARAM(usize::from(VK_RETURN.0)), LPARAM(0))?
                .as_bool()
        );
        let contents = Rc::new(Cell::new((0, [0; 2])));
        let reader: ITfEditSession = ReadDocument {
            context: context.clone(),
            contents: contents.clone(),
            caret: Rc::default(),
            decorated: Rc::default(),
        }
        .into();
        let flags = TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READ.0);
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        let (len, buffer) = contents.get();
        let last: Vec<_> = expected.last().unwrap().encode_utf16().collect();
        assert_eq!(len as usize, last.len());
        assert_eq!(&buffer[..len as usize], last);
        assert!(candidate_list(thread, document)?.is_none());
    }
    Ok(())
}

fn verify_learning_commits(
    context: &ITfContext,
    document: &ITfDocumentMgr,
    thread: &ITfThreadMgr,
    keys: &ITfKeystrokeMgr,
    client: u32,
    observation: &Observation,
) -> Result<()> {
    let compartments: ITfCompartmentMgr = context.cast()?;
    let press = |key: u16| unsafe { keys.KeyDown(WPARAM(usize::from(key)), LPARAM(0)) };
    let space = WPARAM(usize::from(VK_SPACE.0));
    // 「こうすい」を変換して候補一覧を開き、`moves` 回だけ前へ動かす。選んだ候補を返す。
    let open_candidates = |moves: usize| -> Result<(usize, String)> {
        for key in b"KOUSUI" {
            assert!(press(u16::from(*key))?.as_bool());
        }
        wait_for_conversion_request(thread, document, keys, space)
            .inspect_err(|_| eprintln!("learning: the Host did not accept a conversion"))?;
        // 選んだ構成は Host の準備が済むまで Space を「準備待ち」として受け流す。
        // 変換が Host に届くまで、1秒ごとに押し直す。
        let dispatched = observation.dispatched();
        pump_until(thread, || {
            assert!(unsafe { keys.KeyDown(space, LPARAM(0))? }.as_bool());
            let next = std::time::Instant::now() + std::time::Duration::from_secs(1);
            while std::time::Instant::now() < next && observation.dispatched() == dispatched {
                std::thread::sleep(std::time::Duration::from_millis(20));
                pump_messages(thread)?;
            }
            Ok(observation.dispatched() > dispatched)
        })
        .inspect_err(|_| eprintln!("learning: no conversion reached the Host"))?;
        pump_until(thread, || Ok(candidate_list(thread, document)?.is_some())).inspect_err(
            |_| {
                eprintln!(
                    "learning: no candidate list; dispatched={}",
                    observation.dispatched()
                )
            },
        )?;
        for _ in 0..moves {
            assert!(press(VK_UP.0)?.as_bool());
        }
        let list = candidate_list(thread, document)?.ok_or(E_FAIL)?;
        let selected = unsafe { list.GetSelection()? } as usize;
        let surface = unsafe { list.GetString(selected as u32)? }.to_string();
        Ok((selected, surface))
    };
    let settle = |count: u64| -> Result<()> {
        // 確定イベントは Host の窓口で非同期に受け取る。届くまで待ち、届いた後も増えないことを見る。
        pump_until(thread, || Ok(observation.commits() >= count)).inspect_err(|_| {
            eprintln!(
                "learning: expected {count} commit events, received {}",
                observation.commits()
            )
        })?;
        let quiet = std::time::Instant::now() + std::time::Duration::from_millis(300);
        pump_until(thread, || Ok(std::time::Instant::now() >= quiet))?;
        assert_eq!(observation.commits(), count);
        Ok(())
    };
    unsafe {
        compartments
            .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)?
            .SetValue(client, &VARIANT::from(0_i32))?;
    }

    // 1. 選択を動かして確定：1件。
    let (selected, surface) = open_candidates(1)?;
    assert_ne!(selected, 0, "the list must hold more than one candidate");
    assert_eq!(
        observation.commits(),
        0,
        "showing and moving records nothing"
    );
    assert!(press(VK_RETURN.0)?.as_bool());
    settle(1)?;
    let (first, event) = observation.last_commit().unwrap();
    assert_eq!(event.reading, "こうすい");
    assert_eq!(event.surface, surface);
    assert_eq!((event.rank, event.moved), (selected, true));
    assert!(!has_composition(context)?);

    // 2. 候補一覧を出してから取り消す：0件。
    open_candidates(0)?;
    for _ in 0..3 {
        if !has_composition(context)? {
            break;
        }
        assert!(press(VK_ESCAPE.0)?.as_bool());
    }
    assert!(!has_composition(context)?);
    settle(1)?;

    // 3. 先頭のまま確定：もう1件。番号は前の件より大きい。
    let (selected, surface) = open_candidates(0)?;
    assert_eq!(selected, 0);
    assert!(press(VK_RETURN.0)?.as_bool());
    settle(2)?;
    let (second, event) = observation.last_commit().unwrap();
    assert!(second > first);
    assert_eq!(event.surface, surface);
    assert_eq!((event.rank, event.moved), (0, false));
    Ok(())
}

fn verify_pending_document_switch(
    context: &ITfContext,
    document: &ITfDocumentMgr,
    thread: &ITfThreadMgr,
    keys: &ITfKeystrokeMgr,
    client: u32,
) -> Result<()> {
    let flags = TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READ.0);
    let contents = Rc::new(Cell::new((0, [0; 2])));
    let reader: ITfEditSession = ReadDocument {
        context: context.clone(),
        contents: contents.clone(),
        caret: Rc::default(),
        decorated: Rc::default(),
    }
    .into();
    let n = WPARAM(usize::from(VK_N.0));
    let enter = WPARAM(usize::from(VK_RETURN.0));
    let space = WPARAM(usize::from(VK_SPACE.0));
    let nasal = ['ん' as u16];
    unsafe {
        // Switch documents in the same HWND before the conversion result is applied.
        let window = context.GetActiveView()?.GetWnd()?;
        let destination_document = create_test_document(thread, client, window)?;
        for key in b"KOUSUI" {
            assert!(
                keys.KeyDown(WPARAM(usize::from(*key)), LPARAM(0))?
                    .as_bool()
            );
        }
        assert!(keys.KeyDown(space, LPARAM(0))?.as_bool());
        assert!(candidate_list(thread, document)?.is_none());
        thread.SetFocus(&destination_document)?;
        let destination = destination_document.GetTop()?;
        let destination_compartments: ITfCompartmentMgr = destination.cast()?;
        destination_compartments
            .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)?
            .SetValue(client, &VARIANT::from(0_i32))?;
        pump_messages(thread)?;
        verify_conversion_focus(thread, &destination_document, keys)?;
        let destination_contents = Rc::new(Cell::new((0, [0; 2])));
        let destination_reader: ITfEditSession = ReadDocument {
            context: destination.clone(),
            contents: destination_contents.clone(),
            caret: Rc::default(),
            decorated: Rc::default(),
        }
        .into();
        destination
            .RequestEditSession(client, &destination_reader, flags)?
            .ok()?;
        assert_eq!(destination_contents.get().0, 0);
        assert!(candidate_list(thread, &destination_document)?.is_none());
        assert!(keys.KeyDown(n, LPARAM(0))?.as_bool());
        assert!(keys.KeyDown(enter, LPARAM(0))?.as_bool());
        pump_until(thread, || {
            verify_conversion_focus(thread, &destination_document, keys)?;
            assert!(candidate_list(thread, &destination_document)?.is_none());
            destination
                .RequestEditSession(client, &destination_reader, flags)?
                .ok()?;
            let (length, prefix) = destination_contents.get();
            assert!(
                length == 1 && (prefix[0] == u16::from(b'n') || prefix[..1] == nasal),
                "only the destination's new input or its result may appear"
            );
            if prefix[..1] == nasal {
                return Ok(true);
            }
            if !has_composition(&destination)? {
                return Err(windows_core::Error::new(
                    E_FAIL,
                    "TSF ended the destination composition before Enter committed its result",
                ));
            }
            Ok(false)
        })?;
        thread.SetFocus(document)?;
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get().0, 0);
        assert!(candidate_list(thread, document)?.is_none());
        destination_document.Pop(TF_POPF_ALL)?;
        assert!(!keys.TestKeyDown(enter, LPARAM(0))?.as_bool());
    }
    Ok(())
}

fn installed_service_idle() -> Result<bool> {
    use windows::Win32::{
        Foundation::ERROR_MOD_NOT_FOUND, System::LibraryLoader::GetModuleHandleExW,
    };
    use windows_core::w;
    let mut module = HMODULE::default();
    if let Err(error) = unsafe { GetModuleHandleExW(0, w!("diy_ime2_tsf.dll"), &mut module) } {
        return if error.code() == ERROR_MOD_NOT_FOUND.to_hresult() {
            Ok(true)
        } else {
            Err(error)
        };
    }
    let idle = library_idle(module);
    unsafe { FreeLibrary(module)? };
    idle.ok_or(E_FAIL.into())
}

fn library_idle(module: HMODULE) -> Option<bool> {
    unsafe { GetProcAddress(module, s!("DllCanUnloadNow")) }.map(|symbol| {
        let can_unload: unsafe extern "system" fn() -> HRESULT =
            unsafe { std::mem::transmute(symbol) };
        unsafe { can_unload() == S_OK }
    })
}

fn candidate_list(
    thread: &ITfThreadMgr,
    target: &ITfDocumentMgr,
) -> Result<Option<ITfCandidateListUIElement>> {
    use windows::Win32::UI::TextServices::ITfUIElementMgr;
    let manager: ITfUIElementMgr = thread.cast()?;
    unsafe {
        let elements = manager.EnumUIElements()?;
        loop {
            let mut item = [None];
            let mut fetched = 0;
            elements.Next(&mut item, &mut fetched)?;
            if fetched == 0 {
                return Ok(None);
            }
            let [element] = item;
            if let Some(element) = element
                && let Ok(list) = element.cast::<ITfCandidateListUIElement>()
                && list
                    .GetDocumentMgr()
                    .is_ok_and(|current| &current == target)
            {
                return Ok(Some(list));
            }
        }
    }
}

/// Moves the foreground to a test window this process created. Windows lets a
/// process take the foreground only while it shares input with the current
/// foreground thread, so a test started from a background console joins that
/// thread's input for the call. Only the test's own window is raised.
fn bring_to_front(window: HWND) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId,
    };
    unsafe {
        let foreground = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let current = GetCurrentThreadId();
        let joined = foreground != 0
            && foreground != current
            && AttachThreadInput(current, foreground, true).as_bool();
        let _ = BringWindowToTop(window);
        let _ = SetForegroundWindow(window);
        if joined {
            let _ = AttachThreadInput(current, foreground, false);
        }
    }
}

fn wait_for_app_focus(manager: &ITfThreadMgr) -> Result<()> {
    pump_until(
        manager,
        || Ok(unsafe { manager.IsThreadFocus()? }.as_bool()),
    )
    .inspect_err(|_| eprintln!("waiting for the TSF test window to gain foreground focus"))
}

#[test]
#[ignore = "requires the foreground Windows desktop for a probe of the built-in Edit control"]
fn interactive_native_edit_context_probe() -> Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{ES_PASSWORD, ES_READONLY};
    for (label, style) in [
        ("ordinary", 0),
        ("password", ES_PASSWORD as u32),
        ("read-only", ES_READONLY as u32),
    ] {
        eprintln!("Native Edit field classification: {label}");
        probe_native_edit_context(style)?;
    }
    Ok(())
}

fn probe_native_edit_context(style: u32) -> Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetWindowLongW, WINDOW_STYLE, WS_CHILD, WS_VISIBLE,
    };

    let _apartment = Apartment::open()?;
    let thread: ITfThreadMgr =
        unsafe { CoCreateInstance(&CLSID_TF_ThreadMgr, None, CLSCTX_INPROC_SERVER)? };
    let client = unsafe { thread.Activate()? };
    let window = Window(unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            windows_core::w!("STATIC"),
            windows_core::w!("DIY IME native Edit scope probe"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            460,
            150,
            None,
            None,
            None,
            None,
        )?
    });
    let edit = Window(unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            windows_core::w!("EDIT"),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
            10,
            10,
            400,
            35,
            window.0,
            None,
            None,
            None,
        )?
    });
    unsafe {
        let _ = ShowWindow(window.0, SW_SHOW);
        bring_to_front(window.0);
        let _ = SetFocus(edit.0);
    }
    let outcome = (|| -> Result<()> {
        wait_for_app_focus(&thread)?;
        assert_eq!(unsafe { GetFocus() }, edit.0);
        let actual_style = unsafe { GetWindowLongW(edit.0, GWL_STYLE) } as u32;
        assert_eq!(actual_style & style, style);
        eprintln!("Native Edit style flags: {actual_style:#x}");
        let document = unsafe { thread.GetFocus() };
        match document.and_then(|document| unsafe { document.GetTop() }) {
            Ok(context) => {
                let manager: ITfCompartmentMgr = context.cast()?;
                let disabled = unsafe {
                    manager
                        .GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)?
                        .GetValue()?
                };
                let variant = unsafe { disabled.as_raw().Anonymous.Anonymous.vt };
                eprintln!("Native Edit TSF keyboard-disabled value variant: {variant}");
                if variant == windows::Win32::System::Variant::VT_I4.0 {
                    eprintln!("Native Edit TSF keyboard-disabled flag: {}", unsafe {
                        disabled.as_raw().Anonymous.Anonymous.Anonymous.lVal
                    });
                }
                let ran = Rc::new(Cell::new(false));
                let session: ITfEditSession = NativeScopeProbe {
                    context: context.clone(),
                    ran: ran.clone(),
                }
                .into();
                let access = TF_CONTEXT_EDIT_CONTEXT_FLAGS(
                    TF_ES_SYNC.0 | windows::Win32::UI::TextServices::TF_ES_READ.0,
                );
                unsafe { context.RequestEditSession(client, &session, access)?.ok()? };
                assert!(
                    ran.get(),
                    "native InputScope probe edit session must execute"
                );
            }
            Err(error) => eprintln!("Native Edit did not expose a TSF context: {error}"),
        }
        Ok(())
    })();
    outcome.and(unsafe { thread.Deactivate() })
}

#[implement(ITfEditSession)]
struct NativeScopeProbe {
    context: windows::Win32::UI::TextServices::ITfContext,
    ran: Rc<Cell<bool>>,
}

impl ITfEditSession_Impl for NativeScopeProbe_Impl {
    fn DoEditSession(&self, cookie: u32) -> Result<()> {
        use std::mem::ManuallyDrop;
        use windows::Win32::{
            System::Com::CoTaskMemFree,
            UI::TextServices::{
                GUID_PROP_INPUTSCOPE, ITfInputScope, TF_DEFAULT_SELECTION, TF_SELECTION,
            },
        };
        self.ran.set(true);
        let mut selections = [TF_SELECTION::default()];
        let mut count = 0;
        unsafe {
            self.context
                .GetSelection(cookie, TF_DEFAULT_SELECTION, &mut selections, &mut count)?
        };
        let [selection] = selections;
        let range = ManuallyDrop::into_inner(selection.range).ok_or(E_FAIL)?;
        assert_eq!(count, 1);
        let property = unsafe { self.context.GetAppProperty(&GUID_PROP_INPUTSCOPE)? };
        let value = unsafe { property.GetValue(cookie, &range)? };
        eprintln!("Native Edit InputScope value variant: {}", unsafe {
            value.as_raw().Anonymous.Anonymous.vt
        });
        let scope = IUnknown::try_from(&value).and_then(|value| value.cast::<ITfInputScope>());
        match scope {
            Ok(scope) => {
                let mut values = ptr::null_mut();
                let mut count = 0;
                let result = unsafe { scope.GetInputScopes(&mut values, &mut count) };
                if result.is_ok() && !values.is_null() && (0..=32).contains(&count) {
                    let scopes = unsafe { std::slice::from_raw_parts(values, count as usize) };
                    eprintln!("Native Edit InputScope classifications: {scopes:?}");
                } else {
                    eprintln!("Native Edit InputScope classifications unavailable");
                }
                unsafe { CoTaskMemFree(Some(values.cast::<c_void>())) };
            }
            Err(_) => eprintln!("Native Edit did not expose ITfInputScope"),
        }
        Ok(())
    }
}

fn test_message_pump(thread: &ITfThreadMgr) -> Result<Option<ITfMessagePump>> {
    std::env::var_os("DIY_IME_TEST_TSF_MESSAGE_PUMP")
        .map(|_| thread.cast())
        .transpose()
}

fn pump_messages(thread: &ITfThreadMgr) -> Result<()> {
    dispatch_test_messages(test_message_pump(thread)?.as_ref())
}

fn dispatch_test_messages(pump: Option<&ITfMessagePump>) -> Result<()> {
    let trace_messages = std::env::var_os("DIY_IME_TEST_TRACE_MESSAGES").is_some();
    let mut message = MSG::default();
    unsafe {
        loop {
            let available = if let Some(pump) = pump {
                let mut available = windows::Win32::Foundation::BOOL::default();
                pump.PeekMessageW(
                    &mut message,
                    HWND::default(),
                    0,
                    0,
                    PM_REMOVE.0,
                    &mut available,
                )?;
                available
            } else {
                PeekMessageW(&mut message, None, 0, 0, PM_REMOVE)
            };
            if !available.as_bool() {
                return Ok(());
            }
            if trace_messages {
                eprintln!("TSF test dispatch Win32 message 0x{:04x}", message.message);
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

fn pump_until(thread: &ITfThreadMgr, mut ready: impl FnMut() -> Result<bool>) -> Result<()> {
    let pump = test_message_pump(thread)?;
    let limit = std::time::Instant::now() + std::time::Duration::from_secs(40);
    loop {
        dispatch_test_messages(pump.as_ref())?;
        if ready()? {
            return Ok(());
        }
        if std::time::Instant::now() >= limit {
            eprintln!("timed out waiting for the TSF test condition");
            return Err(E_FAIL.into());
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[path = "support/text_store.rs"]
mod text_store;

struct ProtectionReset(ITfLangBarItemButton);

impl Drop for ProtectionReset {
    fn drop(&mut self) {
        unsafe {
            if self.0.GetText().is_ok_and(|text| text == "保護入力 オン") {
                let _ = self
                    .0
                    .OnClick(TF_LBI_CLK_LEFT, POINT::default(), ptr::null());
            }
        }
    }
}

fn verify_protection(
    context: &ITfContext,
    thread: &ITfThreadMgr,
    keys: &ITfKeystrokeMgr,
    client: u32,
    scope: &Cell<InputScope>,
    observation: Option<&Observation>,
) -> Result<()> {
    let items: ITfLangBarItemMgr = thread.cast()?;
    let button = ProtectionReset(unsafe { items.GetItem(&diy_ime2_tsf::PROTECTION_ITEM)? }.cast()?);
    let compartment_manager: ITfCompartmentMgr = context.cast()?;
    let disable =
        unsafe { compartment_manager.GetCompartment(&GUID_COMPARTMENT_KEYBOARD_DISABLED)? };
    let flags = TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READ.0);
    let write = TF_CONTEXT_EDIT_CONTEXT_FLAGS(TF_ES_SYNC.0 | TF_ES_READWRITE.0);
    let contents = Rc::new(Cell::new((0, [0; 2])));
    let reader: ITfEditSession = ReadDocument {
        context: context.clone(),
        contents: contents.clone(),
        caret: Rc::default(),
        decorated: Rc::default(),
    }
    .into();
    let space = WPARAM(usize::from(VK_SPACE.0));
    let x = WPARAM(usize::from(b'X'));
    let letter = WPARAM(usize::from(VK_A.0));
    let before = observation.map(Observation::dispatched);

    unsafe {
        assert_eq!(button.0.GetText()?.to_string(), "保護入力 オフ");
        disable.SetValue(client, &VARIANT::from(0_i32))?;
        assert!(keys.KeyDown(letter, LPARAM(0))?.as_bool());
        let document = context.GetDocumentMgr()?;
        wait_for_conversion_request(thread, &document, keys, space)?;
        assert!(keys.KeyDown(space, LPARAM(0))?.as_bool());
        if let Some(observation) = observation {
            pump_until(
                thread,
                || Ok(observation.dispatched() > before.unwrap_or(0)),
            )?;
        } else {
            pump_until(thread, || Ok(candidate_list(thread, &document)?.is_some()))?;
        }

        let manual_started = std::time::Instant::now();
        button
            .0
            .OnClick(TF_LBI_CLK_LEFT, POINT::default(), ptr::null())?;
        assert_eq!(button.0.GetText()?.to_string(), "保護入力 オン");
        assert!(!keys.TestKeyDown(x, LPARAM(0))?.as_bool());
        assert!(!keys.KeyDown(x, LPARAM(0))?.as_bool());
        if let Some(observation) = observation {
            pump_until(thread, || Ok(observation.reaped() >= 1))?;
            eprintln!(
                "stage_b_manual_protection_to_host_reaped_ms={}",
                manual_started.elapsed().as_millis()
            );
        }
        let protected_count = observation.map(Observation::dispatched);
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get(), (0, [0; 2]));
        assert!(candidate_list(thread, &document)?.is_none());

        scope.set(IS_PASSWORD);
        button
            .0
            .OnClick(TF_LBI_CLK_LEFT, POINT::default(), ptr::null())?;
        assert_eq!(button.0.GetText()?.to_string(), "保護入力 オフ");
        assert!(!keys.TestKeyDown(x, LPARAM(0))?.as_bool());
        assert!(!keys.KeyDown(x, LPARAM(0))?.as_bool());
        // The application applies its ordinary fallback after TSF passes the key.
        change_selection(context, client, write, Some("x"), 1, 1)?;
        context.RequestEditSession(client, &reader, flags)?.ok()?;
        assert_eq!(contents.get(), (1, [u16::from(b'x'), 0]));

        scope.set(InputScope(-1));
        assert!(!keys.TestKeyDown(x, LPARAM(0))?.as_bool());
        assert!(!keys.KeyDown(x, LPARAM(0))?.as_bool());
        scope.set(IS_DEFAULT);
        disable.SetValue(client, &VARIANT::from(1_i32))?;
        assert!(!keys.KeyDown(x, LPARAM(0))?.as_bool());
        pump_messages(thread)?;
        assert_eq!(observation.map(Observation::dispatched), protected_count);
        assert!(candidate_list(thread, &document)?.is_none());

        disable.SetValue(client, &VARIANT::from(0_i32))?;
        change_selection(context, client, write, Some(""), 0, 0)?;
        pump_messages(thread)?;
        for key in b"KOUSUI" {
            assert!(
                keys.KeyDown(WPARAM(usize::from(*key)), LPARAM(0))?
                    .as_bool()
            );
        }
        wait_for_conversion_request(thread, &document, keys, space)?;
        assert_eq!(
            observation.map(Observation::dispatched),
            protected_count,
            "old input was replayed"
        );
        assert!(keys.KeyDown(space, LPARAM(0))?.as_bool());
        let expected: Vec<_> = first_kousui_candidate().encode_utf16().collect();
        pump_until(thread, || {
            context.RequestEditSession(client, &reader, flags)?.ok()?;
            Ok(contents.get().0 as usize == expected.len()
                && contents.get().1.as_slice() == expected)
        })?;
        assert_eq!(
            observation.map(Observation::dispatched),
            protected_count.map(|count| count + 1)
        );

        let previous = candidate_list(thread, &document)?.ok_or(E_FAIL)?;
        let reaped = observation.map(Observation::reaped);
        let automatic_started = std::time::Instant::now();
        scope.set(IS_PASSWORD);
        if let Some(observation) = observation {
            pump_until(thread, || Ok(observation.reaped() > reaped.unwrap_or(0)))?;
            eprintln!(
                "stage_b_automatic_protection_to_host_reaped_ms={}",
                automatic_started.elapsed().as_millis()
            );
        } else {
            pump_until(thread, || Ok(candidate_list(thread, &document)?.is_none()))?;
        }
        assert_eq!(button.0.GetText()?.to_string(), "保護入力 オフ");
        assert!(!keys.TestKeyDown(x, LPARAM(0))?.as_bool());
        assert!(!keys.KeyDown(x, LPARAM(0))?.as_bool());
        assert!(candidate_list(thread, &document)?.is_none());
        assert_eq!(previous.GetCount()?, 0);
        assert_eq!(
            observation.map(Observation::dispatched),
            protected_count.map(|count| count + 1)
        );
    }
    Ok(())
}
