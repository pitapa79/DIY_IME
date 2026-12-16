use super::{Api, Bytes, Limits, P, Recorder, Runtime, create_engine};
use std::{ffi::CStr, ptr};

const MAX_ARTIFACT_BYTES: usize = 8 * 1024 * 1024;

// Compiler preference only. New releases stay on the default compiler until
// their serialized code has been checked with the existing loader and fuel.
pub(super) const FAST_MODULES: [&str; 4] = [
    "5de2eb4726ea1e1023f477a79eac7dff916bf27b2833372a968d32c34cac4f5b", // dictionary-exact
    "04225448f0175238897e342bb05197d2030c6236d633da9f8c0fcfbe42dc92a9", // romaji-to-hiragana
    "6183af838fce4553996962c47e36b71d6b3200272b92fd99798167dd5673da9c", // select-candidates
    "98945beff61252b3a3f45c508bd624ba5566eb53b1702fbb59cf06494dcbb23f", // stringify
];

// Covered by the Host's artifact digest. Never emitted for persistent code.
const WINCH_TAG: &[u8; 8] = b"DIYWCH01";

pub(in crate::isolated_worker) fn session_module(hash: &str) -> bool {
    FAST_MODULES.contains(&hash) && crate::isolated_worker::package::is_official_module(hash)
}

pub(in crate::isolated_worker) fn session_pair(a: &str, b: &str) -> bool {
    a != b && [a, b].into_iter().all(session_module)
}

/// The only input is a locked file containing two pinned modules. No Store,
/// guest invocation, configuration or dictionary data enters this process.
pub(super) fn compile_pair(api: &Api, limits: &Limits, frame: &[u8]) -> Result<Vec<u8>, String> {
    use crate::isolated_worker::batch_wire;
    let modules = batch_wire::decode(frame, Some(2))?;
    let a = digest(&modules[0])?;
    let b = digest(&modules[1])?;
    if !session_pair(&a, &b) {
        return Err("expected two distinct pinned session modules".into());
    }
    let first = compile(api, limits, &modules[0], true)?;
    let second = compile(api, limits, &modules[1], true)?;
    let reply = batch_wire::encode(&[a.into_bytes(), first, b.into_bytes(), second])?;
    if reply.len() > batch_wire::MAX_TOTAL_BYTES {
        return Err("compiler reply exceeds pipe bound".into());
    }
    Ok(reply)
}

pub(super) fn compile(
    api: &Api,
    limits: &Limits,
    wasm: &[u8],
    session_only: bool,
) -> Result<Vec<u8>, String> {
    let hash = digest(wasm)?;
    if !crate::isolated_worker::package::is_official_module(&hash) {
        return Err("module does not match a pinned official Wasm".into());
    }
    if session_only
        && FAST_MODULES.contains(&hash.as_str())
        && let Ok(mut code) = serialize_using(api, limits, wasm, super::create_winch_engine)
        && code.len() <= MAX_ARTIFACT_BYTES - WINCH_TAG.len()
    {
        code.splice(..0, WINCH_TAG.iter().copied());
        return Ok(code);
    }
    serialize_module(api, limits, wasm)
}

/// Native code of any module; production compiles only the fixed official one.
pub(super) fn serialize_module(api: &Api, limits: &Limits, wasm: &[u8]) -> Result<Vec<u8>, String> {
    serialize_using(api, limits, wasm, create_engine)
}

fn serialize_using(
    api: &Api,
    limits: &Limits,
    wasm: &[u8],
    new_engine: fn(&Api, &Limits) -> Result<P, String>,
) -> Result<Vec<u8>, String> {
    // Resolve before allocating engine resources. The DLL is already verified.
    let serialize: unsafe extern "C" fn(P, *mut Bytes) -> P =
        unsafe { symbol(api, c"wasmtime_module_serialize")? };
    let engine = new_engine(api, limits)?;
    let mut module = ptr::null_mut();
    // SAFETY: exact signatures from the pinned C API; all owned handles and
    // vectors are released before returning. No Store or guest is created.
    unsafe {
        let result = (|| {
            api.check(
                (api.module_new)(engine, wasm.as_ptr(), wasm.len(), &mut module),
                ptr::null_mut(),
            )?;
            let mut bytes = Bytes {
                size: 0,
                data: ptr::null_mut(),
            };
            api.check(serialize(module, &mut bytes), ptr::null_mut())?;
            let result = if bytes.data.is_null() || !(1..=MAX_ARTIFACT_BYTES).contains(&bytes.size)
            {
                Err("compiled artifact exceeds bound".into())
            } else {
                Ok(std::slice::from_raw_parts(bytes.data, bytes.size).to_vec())
            };
            (api.bytes_delete)(&mut bytes);
            result
        })();
        if !module.is_null() {
            (api.module_delete)(module);
        }
        (api.engine_delete)(engine);
        result
    }
}

pub(super) fn load<'a>(
    api: &'a Api,
    limits: &Limits,
    diagnostics: Option<&'a Recorder>,
    artifact: &[u8],
    expected: &str,
) -> Result<Runtime<'a>, String> {
    let mut code = prepare_code(api, limits, diagnostics, artifact, expected)?;
    code.instantiate()?;
    Ok(code)
}

/// The verified code without a Store's instance: callers instantiate per call.
pub(super) fn prepare<'a>(
    api: &'a Api,
    limits: &Limits,
    artifact: &[u8],
    expected: &str,
) -> Result<Runtime<'a>, String> {
    prepare_code(api, limits, None, artifact, expected)
}

fn prepare_code<'a>(
    api: &'a Api,
    limits: &Limits,
    diagnostics: Option<&'a Recorder>,
    artifact: &[u8],
    expected: &str,
) -> Result<Runtime<'a>, String> {
    verify_artifact(artifact, expected)?;
    if let Some(code) = artifact.strip_prefix(WINCH_TAG) {
        if code.is_empty() {
            return Err("empty session code".into());
        }
        return Runtime::prepare_module_using(
            api,
            limits,
            diagnostics,
            || super::create_winch_engine(api, limits),
            |engine, module| deserialize(api, code, engine, module),
        );
    }
    Runtime::prepare_module(api, limits, diagnostics, |engine, module| {
        deserialize(api, artifact, engine, module)
    })
}

fn verify_artifact(artifact: &[u8], expected: &str) -> Result<(), String> {
    if !(1..=MAX_ARTIFACT_BYTES).contains(&artifact.len()) || digest(artifact)? != expected {
        return Err("compiled bytes changed".into());
    }
    Ok(())
}

fn deserialize(api: &Api, artifact: &[u8], engine: P, module: &mut P) -> Result<(), String> {
    // SAFETY: the trusted Parent supplies a read-only asset generated by
    // its compile-only process from the fixed module with this same DLL
    // and compatible settings. Both callers verify the digest first.
    unsafe {
        let deserialize: unsafe extern "C" fn(P, *const u8, usize, *mut P) -> P =
            symbol(api, c"wasmtime_module_deserialize")?;
        api.check(
            deserialize(engine, artifact.as_ptr(), artifact.len(), module),
            ptr::null_mut(),
        )
    }
}

fn digest(bytes: &[u8]) -> Result<String, String> {
    crate::isolated_worker::adapter::sha256(bytes)
        .map_err(|_| "compiled asset SHA-256 failed".into())
}

pub(super) unsafe fn symbol<T: Copy>(api: &Api, name: &CStr) -> Result<T, String> {
    let pointer = unsafe { super::GetProcAddress(api._library.0, name.as_ptr().cast()) };
    if pointer.is_null() || std::mem::size_of::<T>() != std::mem::size_of_val(&pointer) {
        return Err("compiled module API unavailable".into());
    }
    // SAFETY: callers select the exact export signature from the pinned C API.
    Ok(unsafe { std::mem::transmute_copy(&pointer) })
}

#[cfg(test)]
fn conversion_modules() -> impl Iterator<Item = Vec<u8>> {
    let root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("distribution/official/packages");
    [
        "dictionary-exact",
        "romaji-to-hiragana",
        "select-candidates",
        "stringify",
    ]
    .into_iter()
    .zip(FAST_MODULES)
    .map(move |(name, expected)| {
        let bytes = std::fs::read(root.join(format!("text.{name}.diynode"))).unwrap();
        let len = u64::from_le_bytes(bytes[16..24].try_into().unwrap()) as usize;
        let wasm = bytes[bytes.len() - len..].to_vec();
        assert_eq!(digest(&wasm).unwrap(), expected);
        assert!(crate::isolated_worker::package::is_official_module(
            expected
        ));
        wasm
    })
}

#[test]
fn compiler_preference_matches_bundled_conversion_modules() {
    assert_eq!(conversion_modules().count(), 4);
    let [a, b, _, _] = FAST_MODULES;
    assert!(session_pair(a, b));
    assert!(!session_pair(a, a));
    assert!(!session_pair(a, &"0".repeat(64)));
    assert!(!session_pair(
        "105c0ceb2854dba27a747eae5faa6e393bb99a88ce5ab3048a468fa9add88134",
        b
    ));
}

#[test]
#[ignore = "requires the pinned Windows Wasmtime DLL"]
fn compile_pair_checks_both_modules_and_returns_separate_artifacts() {
    use crate::isolated_worker::batch_wire;
    let dll = std::env::var_os("DIY_RANGE_RUNTIME_DLL").unwrap();
    let api = Api::load(std::path::Path::new(&dll)).unwrap();
    let limits = Limits {
        fuel: Some(1),
        memory: Some(128 * 1024 * 1024),
        table_elements: None,
        tables: None,
        memories: None,
    };
    let mut modules: Vec<_> = conversion_modules().take(2).collect();
    let frame = batch_wire::encode(&modules).unwrap();
    let out = compile_pair(&api, &limits, &frame).unwrap();
    let reply = batch_wire::decode(&out, Some(4)).unwrap();
    for (pair, module) in reply.chunks_exact(2).zip(&modules) {
        assert_eq!(pair[0], digest(module).unwrap().as_bytes());
        let code = &pair[1];
        let error = load(&api, &limits, None, code, &digest(code).unwrap())
            .and_then(|mut guest| guest.invoke(b"{}"))
            .unwrap_err();
        assert!(error.contains("fuel"), "{error}");
    }
    modules[1][0] ^= 1;
    assert!(compile_pair(&api, &limits, &batch_wire::encode(&modules).unwrap()).is_err());
}

#[test]
#[ignore = "requires the pinned Windows Wasmtime DLL and AVX"]
fn winch_artifacts_preserve_verification_and_fuel() {
    let dll = std::env::var_os("DIY_RANGE_RUNTIME_DLL").unwrap();
    let api = Api::load(std::path::Path::new(&dll)).unwrap();
    let limits = Limits {
        fuel: Some(1),
        memory: Some(128 * 1024 * 1024),
        table_elements: None,
        tables: None,
        memories: None,
    };
    for wasm in conversion_modules() {
        let pin = digest(&wasm).unwrap();
        let mut altered = wasm.clone();
        altered[0] ^= 1;
        assert!(super::prepare_session_jit(&api, &limits, &altered, &pin).is_err());
        assert!(super::prepare_session_jit(&api, &limits, &wasm, "wrong").is_err());
        let jit = super::prepare_session_jit(&api, &limits, &wasm, &pin).unwrap();
        assert!(
            super::invoke_batch(jit, &limits, &[b"{}".to_vec()])
                .unwrap_err()
                .contains("fuel")
        );
        let code = compile(&api, &limits, &wasm, true).unwrap();
        assert!(code.starts_with(WINCH_TAG));
        let persistent = compile(&api, &limits, &wasm, false).unwrap();
        assert!(!persistent.starts_with(WINCH_TAG));
        prepare(&api, &limits, &persistent, &digest(&persistent).unwrap()).unwrap();
        let hash = digest(&code).unwrap();
        assert!(prepare(&api, &limits, &code, "wrong").is_err());
        prepare(&api, &limits, &code, &hash).unwrap();
        let error = load(&api, &limits, None, &code, &hash)
            .and_then(|mut guest| guest.invoke(b"{}"))
            .unwrap_err();
        assert!(error.contains("fuel"), "{error}");
    }
}
