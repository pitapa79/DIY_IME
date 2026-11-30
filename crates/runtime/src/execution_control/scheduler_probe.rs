//! Private, opt-in ETW for synthetic Windows Host measurements. The event
//! header supplies PID/TID. Payloads contain association keys and QPC only.
use super::RunKey;
use std::{ffi::c_void, ptr, sync::OnceLock};

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

#[repr(C)]
struct Descriptor {
    id: u16,
    version: u8,
    channel: u8,
    level: u8,
    opcode: u8,
    task: u16,
    keyword: u64,
}

#[repr(C)]
struct Data {
    ptr: u64,
    size: u32,
    reserved: u32,
}

type EnableCallback =
    unsafe extern "system" fn(*const Guid, u32, u8, u64, u64, *const c_void, *mut c_void);

#[link(name = "advapi32")]
unsafe extern "system" {
    #[link_name = "EventRegister"]
    fn event_register(
        provider: *const Guid,
        callback: Option<EnableCallback>,
        context: *mut c_void,
        handle: *mut u64,
    ) -> u32;
    #[link_name = "EventEnabled"]
    fn event_enabled(handle: u64, descriptor: *const Descriptor) -> u8;
    #[link_name = "EventWrite"]
    fn event_write(
        handle: u64,
        descriptor: *const Descriptor,
        count: u32,
        data: *const Data,
    ) -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    #[link_name = "QueryPerformanceCounter"]
    fn query_performance_counter(ticks: *mut i64) -> i32;
}

const PROVIDER: Guid = Guid(
    0x8378c25b,
    0xfa75,
    0x4f71,
    [0x8e, 0xbc, 0xa1, 0x19, 0xee, 0xe8, 0x7e, 0x0a],
);
const KEYWORD: u64 = 1;
static HANDLE: OnceLock<u64> = OnceLock::new();

#[derive(Clone, Copy)]
pub(super) enum Phase {
    Admission = 1,
    Dispatch = 2,
    CompletionPrepare = 3,
    CompletionCommit = 4,
    Result = 5,
    WorkerThreadLaunch = 6,
}

pub(super) struct Span {
    handle: u64,
    phase: Phase,
    start: i64,
}

impl Span {
    pub(super) fn begin(phase: Phase) -> Option<Self> {
        let handle = *HANDLE.get_or_init(|| {
            if !env_is("DIY_EXPERIMENT_CORE_SCHEDULER_PROBE", "1")
                || !env_is("GITHUB_ACTIONS", "true")
                || !env_is("RUNNER_ENVIRONMENT", "github-hosted")
            {
                return 0;
            }
            let mut handle = 0;
            // SAFETY: the GUID and output are valid, and no callback or
            // context is installed. This registration lives until process exit.
            let status = unsafe { event_register(&PROVIDER, None, ptr::null_mut(), &mut handle) };
            if status == 0 { handle } else { 0 }
        });
        // SAFETY: nonzero handles come from EventRegister. The descriptor is
        // initialized and remains valid until EventEnabled returns.
        if handle == 0 || unsafe { event_enabled(handle, &phase.descriptor()) } == 0 {
            return None;
        }
        let start = qpc()?;
        Some(Self {
            handle,
            phase,
            start,
        })
    }

    pub(super) fn finish(self, key: &RunKey) {
        let Some(end) = qpc().filter(|end| *end > self.start) else {
            return;
        };
        let mut payload = [0u8; 88];
        payload[..32].copy_from_slice(key.session_epoch.as_str().as_bytes());
        payload[32..40].copy_from_slice(&key.plan_version.get().to_le_bytes());
        payload[40..48].copy_from_slice(&key.run_id.get().to_le_bytes());
        payload[48..56].copy_from_slice(&key.delivery_generation.get().to_le_bytes());
        payload[56..64].copy_from_slice(&key.input_revision.unwrap_or_default().to_le_bytes());
        payload[64..72].copy_from_slice(&self.start.to_le_bytes());
        payload[72..80].copy_from_slice(&end.to_le_bytes());
        payload[80] = u8::from(key.input_revision.is_some());
        let data = Data {
            ptr: payload.as_ptr() as usize as u64,
            size: payload.len() as u32,
            reserved: 0,
        };
        // SAFETY: EventWrite consumes the descriptor and payload synchronously.
        // The payload is initialized, bounded and contains no text input.
        unsafe { event_write(self.handle, &self.phase.descriptor(), 1, &data) };
    }
}

impl Phase {
    fn descriptor(self) -> Descriptor {
        Descriptor {
            id: self as u16,
            version: 0,
            channel: 0,
            level: 4,
            opcode: 0,
            task: 0,
            keyword: KEYWORD,
        }
    }
}

fn qpc() -> Option<i64> {
    let mut ticks = 0;
    // SAFETY: ticks is writable memory for one LARGE_INTEGER.
    (unsafe { query_performance_counter(&mut ticks) } != 0).then_some(ticks)
}

fn env_is(name: &str, expected: &str) -> bool {
    std::env::var_os(name).as_deref() == Some(std::ffi::OsStr::new(expected))
}
