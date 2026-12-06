//! 固定した llama.cpp（`pinned::RELEASE`）の C API を、実行時に読み込んで呼ぶ。
//!
//! 読み込む前に、実行フォルダー内のすべての DLL を固定のハッシュ表と照合し、表にない
//! DLL があれば拒否する。構造体は `include/llama.h`（b13024）の配置に合わせる。版を
//! 上げるときは配置と既定値の検査（[`check_defaults`]）を更新する。

use std::{
    ffi::{CString, c_char, c_void},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
};

use windows_sys::Win32::{
    Foundation::{FreeLibrary, HMODULE},
    System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LoadLibraryExW,
    },
};

use crate::{
    pinned,
    protocol::{ErrorCode, Request, Response, TokenCheck},
    sha256_file,
};

type Token = i32;

/// `struct llama_model_params`（80バイト）。値渡し・値返しのため、余裕を持たせた領域に置く。
#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct ModelParams([u8; 256]);
/// `struct llama_context_params`（176バイト）。
#[repr(C, align(8))]
#[derive(Clone, Copy)]
struct ContextParams([u8; 512]);

const MODEL_TENSOR_SPLIT: usize = 40;
const MODEL_PROGRESS_CALLBACK: usize = 48;
const MODEL_KV_OVERRIDES: usize = 64;
const CONTEXT_N_CTX: usize = 0;
const CONTEXT_N_BATCH: usize = 4;
const CONTEXT_N_UBATCH: usize = 8;
const CONTEXT_N_SEQ_MAX: usize = 12;
const CONTEXT_N_THREADS: usize = 28;
const CONTEXT_N_THREADS_BATCH: usize = 32;
const CONTEXT_CB_EVAL: usize = 88;
const CONTEXT_ABORT_CALLBACK: usize = 128;

/// `struct llama_model_kv_override`（264バイト）。
#[repr(C)]
struct KvOverride {
    tag: i32,
    key: [u8; 128],
    value: OverrideValue,
}

#[repr(C)]
union OverrideValue {
    int: i64,
    boolean: bool,
    text: [u8; 128],
}

const KV_OVERRIDE_INT: i32 = 0;
const KV_OVERRIDE_BOOL: i32 = 2;
const KV_OVERRIDE_STR: i32 = 3;

/// `struct llama_batch`（56バイト）。
#[repr(C)]
#[derive(Clone, Copy)]
struct Batch {
    n_tokens: i32,
    token: *mut Token,
    embd: *mut f32,
    pos: *mut i32,
    n_seq_id: *mut i32,
    seq_id: *mut *mut i32,
    logits: *mut i8,
}

type LogCallback = unsafe extern "C" fn(i32, *const c_char, *mut c_void);

struct Api {
    backend_init: unsafe extern "C" fn(),
    log_set: unsafe extern "C" fn(Option<LogCallback>, *mut c_void),
    load_all_from_path: unsafe extern "C" fn(*const c_char),
    model_default_params: unsafe extern "C" fn() -> ModelParams,
    context_default_params: unsafe extern "C" fn() -> ContextParams,
    model_load_from_file: unsafe extern "C" fn(*const c_char, ModelParams) -> *mut c_void,
    model_free: unsafe extern "C" fn(*mut c_void),
    init_from_model: unsafe extern "C" fn(*mut c_void, ContextParams) -> *mut c_void,
    free: unsafe extern "C" fn(*mut c_void),
    model_get_vocab: unsafe extern "C" fn(*const c_void) -> *const c_void,
    vocab_n_tokens: unsafe extern "C" fn(*const c_void) -> i32,
    vocab_bos: unsafe extern "C" fn(*const c_void) -> Token,
    vocab_is_eog: unsafe extern "C" fn(*const c_void, Token) -> bool,
    tokenize:
        unsafe extern "C" fn(*const c_void, *const c_char, i32, *mut Token, i32, bool, bool) -> i32,
    token_to_piece: unsafe extern "C" fn(*const c_void, Token, *mut c_char, i32, i32, bool) -> i32,
    batch_init: unsafe extern "C" fn(i32, i32, i32) -> Batch,
    batch_free: unsafe extern "C" fn(Batch),
    decode: unsafe extern "C" fn(*mut c_void, Batch) -> i32,
    get_logits_ith: unsafe extern "C" fn(*mut c_void, i32) -> *mut f32,
    get_memory: unsafe extern "C" fn(*const c_void) -> *mut c_void,
    memory_clear: unsafe extern "C" fn(*mut c_void, bool),
    n_ctx: unsafe extern "C" fn(*const c_void) -> u32,
}

#[derive(Debug)]
pub enum LoadError {
    /// 実行フォルダーに、固定の表にないDLL、またはハッシュの合わないDLLがある。
    UnpinnedLibrary(String),
    MissingLibrary(String),
    MissingSymbol(&'static str),
    /// 既定値が想定と違い、構造体の配置が版と合っていない可能性がある。
    LayoutMismatch(&'static str),
    Model,
    Context,
    Io(std::io::Error),
}

impl From<std::io::Error> for LoadError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// モデルごとに読み込み時のメタデータ上書きを決める、本体が用意した既知の組み合わせ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelProfile {
    /// zenz（GPT-2系、文字単位＋バイト単位BPE）。公式 llama.cpp は前処理設定
    /// `gpt2-small-japanese-char` を知らないため `default` に置き換え、BOS を付ける。
    Zenz,
}

impl ModelProfile {
    pub fn parse(name: &str) -> Option<Self> {
        (name == "zenz").then_some(Self::Zenz)
    }

    fn overrides(self) -> Vec<KvOverride> {
        match self {
            Self::Zenz => vec![
                text_override("tokenizer.ggml.pre", "default"),
                bool_override("tokenizer.ggml.add_bos_token", true),
                terminator(),
            ],
        }
    }
}

fn key(name: &str) -> [u8; 128] {
    let mut key = [0; 128];
    key[..name.len()].copy_from_slice(name.as_bytes());
    key
}

fn text_override(name: &str, value: &str) -> KvOverride {
    let mut text = [0; 128];
    text[..value.len()].copy_from_slice(value.as_bytes());
    KvOverride {
        tag: KV_OVERRIDE_STR,
        key: key(name),
        value: OverrideValue { text },
    }
}

fn bool_override(name: &str, value: bool) -> KvOverride {
    let mut override_ = KvOverride {
        tag: KV_OVERRIDE_BOOL,
        key: key(name),
        value: OverrideValue { text: [0; 128] },
    };
    override_.value.boolean = value;
    override_
}

fn terminator() -> KvOverride {
    KvOverride {
        tag: KV_OVERRIDE_INT,
        key: [0; 128],
        value: OverrideValue { int: 0 },
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// 実行フォルダーの DLL をすべて固定の表と照合する。
pub fn verify_runtime(directory: &Path) -> Result<(), LoadError> {
    let mut seen = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.to_ascii_lowercase().ends_with(".dll") {
            continue;
        }
        let expected = pinned::expected_sha256(&name)
            .ok_or_else(|| LoadError::UnpinnedLibrary(name.clone()))?;
        if !entry.file_type()?.is_file() || sha256_file(&entry.path())? != expected {
            return Err(LoadError::UnpinnedLibrary(name));
        }
        seen.push(name.to_ascii_lowercase());
    }
    for required in ["llama.dll", "ggml.dll", "ggml-base.dll", "libomp.dll"] {
        if !seen.iter().any(|name| name == required) {
            return Err(LoadError::MissingLibrary(required.into()));
        }
    }
    Ok(())
}

struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.0) };
    }
}

fn load(path: &Path) -> Result<Library, LoadError> {
    let module = unsafe {
        LoadLibraryExW(
            wide(path).as_ptr(),
            ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(LoadError::MissingLibrary(path.display().to_string()));
    }
    Ok(Library(module))
}

macro_rules! symbol {
    ($library:expr, $name:literal) => {{
        let address = unsafe { GetProcAddress($library.0, concat!($name, "\0").as_ptr()) };
        match address {
            Some(address) => unsafe { std::mem::transmute::<_, _>(address) },
            None => return Err(LoadError::MissingSymbol($name)),
        }
    }};
}

unsafe extern "C" fn quiet(_: i32, _: *const c_char, _: *mut c_void) {}

fn read<T: Copy>(bytes: &[u8], offset: usize) -> T {
    unsafe { ptr::read_unaligned(bytes.as_ptr().add(offset) as *const T) }
}

fn write<T>(bytes: &mut [u8], offset: usize, value: T) {
    unsafe { ptr::write_unaligned(bytes.as_mut_ptr().add(offset) as *mut T, value) }
}

/// 既定値で配置を確かめる。合わなければ読み込まない（安全側に倒す）。
fn check_defaults(model: &ModelParams, context: &ContextParams) -> Result<(), LoadError> {
    let pointer_null = |bytes: &[u8], offset| read::<usize>(bytes, offset) == 0;
    if !pointer_null(&model.0, MODEL_TENSOR_SPLIT)
        || !pointer_null(&model.0, MODEL_PROGRESS_CALLBACK)
        || !pointer_null(&model.0, MODEL_KV_OVERRIDES)
    {
        return Err(LoadError::LayoutMismatch("llama_model_params"));
    }
    let n_batch: u32 = read(&context.0, CONTEXT_N_BATCH);
    let n_ubatch: u32 = read(&context.0, CONTEXT_N_UBATCH);
    let n_seq_max: u32 = read(&context.0, CONTEXT_N_SEQ_MAX);
    if n_batch == 0
        || n_ubatch == 0
        || n_ubatch > n_batch
        || n_seq_max != 1
        || !pointer_null(&context.0, CONTEXT_CB_EVAL)
        || !pointer_null(&context.0, CONTEXT_ABORT_CALLBACK)
    {
        return Err(LoadError::LayoutMismatch("llama_context_params"));
    }
    Ok(())
}

/// 固定DLLの照合・読み込み・シンボルの取得・既定値の配置確認までを行う。
/// 各シンボルの型は Api の項目の型で決まる（llama.h の宣言に合わせて定義済み）。
#[allow(clippy::missing_transmute_annotations)]
fn prepare(runtime: &Path) -> Result<(Api, Vec<Library>, ModelParams, ContextParams), LoadError> {
    // LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR は絶対パスを要求する。
    let runtime = &std::path::absolute(runtime)?;
    verify_runtime(runtime)?;
    let ggml = load(&runtime.join("ggml.dll"))?;
    let llama = load(&runtime.join("llama.dll"))?;
    let api = Api {
        backend_init: symbol!(llama, "llama_backend_init"),
        log_set: symbol!(llama, "llama_log_set"),
        load_all_from_path: symbol!(ggml, "ggml_backend_load_all_from_path"),
        model_default_params: symbol!(llama, "llama_model_default_params"),
        context_default_params: symbol!(llama, "llama_context_default_params"),
        model_load_from_file: symbol!(llama, "llama_model_load_from_file"),
        model_free: symbol!(llama, "llama_model_free"),
        init_from_model: symbol!(llama, "llama_init_from_model"),
        free: symbol!(llama, "llama_free"),
        model_get_vocab: symbol!(llama, "llama_model_get_vocab"),
        vocab_n_tokens: symbol!(llama, "llama_vocab_n_tokens"),
        vocab_bos: symbol!(llama, "llama_vocab_bos"),
        vocab_is_eog: symbol!(llama, "llama_vocab_is_eog"),
        tokenize: symbol!(llama, "llama_tokenize"),
        token_to_piece: symbol!(llama, "llama_token_to_piece"),
        batch_init: symbol!(llama, "llama_batch_init"),
        batch_free: symbol!(llama, "llama_batch_free"),
        decode: symbol!(llama, "llama_decode"),
        get_logits_ith: symbol!(llama, "llama_get_logits_ith"),
        get_memory: symbol!(llama, "llama_get_memory"),
        memory_clear: symbol!(llama, "llama_memory_clear"),
        n_ctx: symbol!(llama, "llama_n_ctx"),
    };
    let directory =
        CString::new(runtime.to_string_lossy().as_bytes()).map_err(|_| LoadError::Model)?;
    unsafe {
        (api.log_set)(Some(quiet), ptr::null_mut());
        (api.backend_init)();
        (api.load_all_from_path)(directory.as_ptr());
    }
    let model_params = unsafe { (api.model_default_params)() };
    let context_params = unsafe { (api.context_default_params)() };
    check_defaults(&model_params, &context_params)?;
    Ok((api, vec![llama, ggml], model_params, context_params))
}

/// モデルなしの自己点検。固定DLLが読み込め、必要なシンボルがあり、構造体の配置が
/// 版と合っていることを確かめる（CI・配布物の確認用）。
pub fn self_check(runtime: &Path) -> Result<(), LoadError> {
    prepare(runtime).map(|_| ())
}

pub struct Options {
    pub threads: i32,
    pub context: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            threads: 4,
            context: 512,
        }
    }
}

/// 読み込んだモデルと文脈。1つの要求ずつ順に処理する。
pub struct Engine {
    api: Api,
    model: *mut c_void,
    context: *mut c_void,
    vocab: *const c_void,
    n_vocab: usize,
    n_ctx: usize,
    bos: Token,
    // 解放は Drop で明示的に行う。DLL はモデル・文脈の解放後に閉じる。
    _libraries: Vec<Library>,
}

impl Engine {
    /// `runtime` は固定DLLのフォルダー、`model` は登録済みモデルの複製。
    pub fn open(
        runtime: &Path,
        model: &Path,
        profile: ModelProfile,
        options: Options,
    ) -> Result<Self, LoadError> {
        let (api, libraries, mut model_params, mut context_params) = prepare(runtime)?;
        let model_path =
            CString::new(model.to_string_lossy().as_bytes()).map_err(|_| LoadError::Model)?;
        let overrides = profile.overrides();
        write(&mut model_params.0, MODEL_KV_OVERRIDES, overrides.as_ptr());
        let model = unsafe { (api.model_load_from_file)(model_path.as_ptr(), model_params) };
        drop(overrides);
        if model.is_null() {
            return Err(LoadError::Model);
        }
        let context_size = options.context.clamp(64, 4096);
        write(&mut context_params.0, CONTEXT_N_CTX, context_size);
        write(&mut context_params.0, CONTEXT_N_BATCH, context_size);
        write(&mut context_params.0, CONTEXT_N_UBATCH, context_size);
        let threads = options.threads.clamp(1, 16);
        write(&mut context_params.0, CONTEXT_N_THREADS, threads);
        write(&mut context_params.0, CONTEXT_N_THREADS_BATCH, threads);
        let context = unsafe { (api.init_from_model)(model, context_params) };
        if context.is_null() {
            unsafe { (api.model_free)(model) };
            return Err(LoadError::Context);
        }
        let vocab = unsafe { (api.model_get_vocab)(model) };
        let n_vocab = unsafe { (api.vocab_n_tokens)(vocab) }.max(0) as usize;
        let n_ctx = unsafe { (api.n_ctx)(context) } as usize;
        let bos = unsafe { (api.vocab_bos)(vocab) };
        Ok(Self {
            api,
            model,
            context,
            vocab,
            n_vocab,
            n_ctx,
            bos,
            _libraries: libraries,
        })
    }

    fn tokenize(&self, text: &str) -> Result<Vec<Token>, ErrorCode> {
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let capacity = text.len() + 8;
        let mut tokens = vec![0; capacity];
        let count = unsafe {
            (self.api.tokenize)(
                self.vocab,
                text.as_ptr() as *const c_char,
                text.len() as i32,
                tokens.as_mut_ptr(),
                capacity as i32,
                false,
                false,
            )
        };
        if count < 0 {
            return Err(ErrorCode::InferenceFailed);
        }
        tokens.truncate(count as usize);
        Ok(tokens)
    }

    fn piece_bytes(&self, token: Token) -> Vec<u8> {
        let mut buffer = [0u8; 64];
        let length = unsafe {
            (self.api.token_to_piece)(
                self.vocab,
                token,
                buffer.as_mut_ptr() as *mut c_char,
                buffer.len() as i32,
                0,
                false,
            )
        };
        buffer[..length.clamp(0, 64) as usize].to_vec()
    }

    fn piece(&self, token: Token) -> String {
        String::from_utf8_lossy(&self.piece_bytes(token)).into_owned()
    }

    /// 前の要求の状態を消し、`tokens` を先頭から読み込む。`logits_from` 以降の位置の
    /// 出力を求める。
    fn evaluate(&self, tokens: &[Token], logits_from: usize) -> Result<(), ErrorCode> {
        if tokens.is_empty() || tokens.len() > self.n_ctx {
            return Err(ErrorCode::ContextExceeded);
        }
        unsafe { (self.api.memory_clear)((self.api.get_memory)(self.context), true) };
        let batch = unsafe { (self.api.batch_init)(tokens.len() as i32, 0, 1) };
        if batch.token.is_null() {
            return Err(ErrorCode::InferenceFailed);
        }
        unsafe {
            for (index, token) in tokens.iter().enumerate() {
                *batch.token.add(index) = *token;
                *batch.pos.add(index) = index as i32;
                *batch.n_seq_id.add(index) = 1;
                **batch.seq_id.add(index) = 0;
                *batch.logits.add(index) = (index >= logits_from) as i8;
            }
        }
        let mut submitted = batch;
        submitted.n_tokens = tokens.len() as i32;
        let status = unsafe { (self.api.decode)(self.context, submitted) };
        unsafe { (self.api.batch_free)(batch) };
        if status != 0 {
            return Err(ErrorCode::InferenceFailed);
        }
        Ok(())
    }

    /// 1トークンを追加で読み込む（生成用）。
    fn append(&self, token: Token, position: usize) -> Result<(), ErrorCode> {
        if position >= self.n_ctx {
            return Err(ErrorCode::ContextExceeded);
        }
        let batch = unsafe { (self.api.batch_init)(1, 0, 1) };
        if batch.token.is_null() {
            return Err(ErrorCode::InferenceFailed);
        }
        unsafe {
            *batch.token = token;
            *batch.pos = position as i32;
            *batch.n_seq_id = 1;
            **batch.seq_id = 0;
            *batch.logits = 1;
        }
        let mut submitted = batch;
        submitted.n_tokens = 1;
        let status = unsafe { (self.api.decode)(self.context, submitted) };
        unsafe { (self.api.batch_free)(batch) };
        if status != 0 {
            return Err(ErrorCode::InferenceFailed);
        }
        Ok(())
    }

    /// 位置 `index`（読み込んだ並びでの位置）の出力の、最も確からしいトークンと対数正規化項。
    fn distribution(&self, index: usize) -> Result<(&[f32], Token, f32), ErrorCode> {
        let logits = unsafe { (self.api.get_logits_ith)(self.context, index as i32) };
        if logits.is_null() || self.n_vocab == 0 {
            return Err(ErrorCode::InferenceFailed);
        }
        let logits = unsafe { std::slice::from_raw_parts(logits, self.n_vocab) };
        let (best, max) = logits.iter().enumerate().fold(
            (0, f32::NEG_INFINITY),
            |(best, max), (token, &value)| {
                if value > max {
                    (token, value)
                } else {
                    (best, max)
                }
            },
        );
        let log_sum = max
            + logits
                .iter()
                .map(|value| (value - max).exp())
                .sum::<f32>()
                .ln();
        Ok((logits, best as Token, log_sum))
    }

    fn prompt_tokens(&self, prompt: &str) -> Result<Vec<Token>, ErrorCode> {
        let mut tokens = vec![self.bos];
        tokens.extend(self.tokenize(prompt)?);
        Ok(tokens)
    }

    pub fn verify(&self, prompt: &str, candidate: &str) -> Result<Response, ErrorCode> {
        let mut tokens = self.prompt_tokens(prompt)?;
        let start = tokens.len();
        let candidate_tokens = self.tokenize(candidate)?;
        tokens.extend(&candidate_tokens);
        self.evaluate(&tokens, start - 1)?;
        let mut checks = Vec::with_capacity(candidate_tokens.len());
        let mut first_mismatch = None;
        for (offset, token) in candidate_tokens.iter().enumerate() {
            let (logits, best, log_sum) = self.distribution(start - 1 + offset)?;
            let matched = best == *token;
            if !matched && first_mismatch.is_none() {
                first_mismatch = Some(offset);
            }
            checks.push(TokenCheck {
                piece: self.piece(*token),
                logprob: logits
                    .get(*token as usize)
                    .map_or(f32::NEG_INFINITY, |value| value - log_sum),
                matched,
                expected: (!matched).then(|| self.piece(best)),
            });
        }
        let (logits, _, log_sum) = self.distribution(tokens.len() - 1)?;
        let end_logprob = logits
            .iter()
            .enumerate()
            .filter(|(token, _)| unsafe { (self.api.vocab_is_eog)(self.vocab, *token as Token) })
            .map(|(_, value)| value - log_sum)
            .fold(f32::NEG_INFINITY, f32::max);
        Ok(Response::Verify {
            tokens: checks,
            first_mismatch,
            end_logprob,
        })
    }

    pub fn generate(
        &self,
        prompt: &str,
        prefix: &str,
        max_tokens: u32,
    ) -> Result<Response, ErrorCode> {
        let mut tokens = self.prompt_tokens(prompt)?;
        tokens.extend(self.tokenize(prefix)?);
        self.evaluate(&tokens, tokens.len() - 1)?;
        let mut position = tokens.len();
        let mut last = position - 1;
        let mut bytes = Vec::new();
        let mut produced = 0;
        let mut ended = false;
        while produced < max_tokens {
            let (_, best, _) = self.distribution(last)?;
            if unsafe { (self.api.vocab_is_eog)(self.vocab, best) } {
                ended = true;
                break;
            }
            bytes.extend(self.piece_bytes(best));
            produced += 1;
            self.append(best, position)?;
            // 1トークンだけ読み込んだので、出力は並びの先頭（0番）にある。
            last = 0;
            position += 1;
        }
        Ok(Response::Generate {
            text: String::from_utf8_lossy(&bytes).into_owned(),
            tokens: produced,
            ended,
        })
    }

    pub fn handle(&self, request: &Request) -> Response {
        let result = request.validate().and_then(|()| match request {
            Request::Verify { prompt, candidate } => self.verify(prompt, candidate),
            Request::Generate {
                prompt,
                prefix,
                max_tokens,
            } => self.generate(prompt, prefix, *max_tokens),
        });
        result.unwrap_or_else(|code| Response::Error { code })
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        unsafe {
            (self.api.free)(self.context);
            (self.api.model_free)(self.model);
        }
    }
}

/// 試験・診断用：実行フォルダーの既定の場所。
pub fn default_runtime_directory(workspace: &Path) -> PathBuf {
    workspace
        .join("target")
        .join("tools")
        .join(format!("llama-{}", pinned::RELEASE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_layout_matches_llama_h() {
        assert_eq!(std::mem::size_of::<KvOverride>(), 264);
        assert_eq!(std::mem::offset_of!(KvOverride, value), 136);
        assert_eq!(std::mem::size_of::<Batch>(), 56);
        let overrides = ModelProfile::Zenz.overrides();
        assert_eq!(overrides.len(), 3);
        assert_eq!(&overrides[0].key[..18], b"tokenizer.ggml.pre");
        assert_eq!(overrides[2].key[0], 0);
        assert_eq!(ModelProfile::parse("zenz"), Some(ModelProfile::Zenz));
        assert_eq!(ModelProfile::parse("other"), None);
    }

    #[test]
    fn unknown_or_tampered_libraries_are_refused() {
        let directory = std::env::temp_dir().join(format!("diy-ime-llama-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("evil.dll"), b"x").unwrap();
        assert!(matches!(
            verify_runtime(&directory),
            Err(LoadError::UnpinnedLibrary(name)) if name == "evil.dll"
        ));
        std::fs::remove_file(directory.join("evil.dll")).unwrap();
        std::fs::write(directory.join("llama.dll"), b"not the pinned build").unwrap();
        assert!(matches!(
            verify_runtime(&directory),
            Err(LoadError::UnpinnedLibrary(name)) if name == "llama.dll"
        ));
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
