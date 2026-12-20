//! Native-only framing for one bounded resource-aware Worker invocation.
use super::adapter::{ArtifactCapture, ResourceRangeRequest, ResourceRangeSession};
use crate::execution_control::DecimalId;
use std::io::{self, Read, Write};

pub(super) const MAGIC: &[u8; 8] = b"DIYRNG01";
const BUILD_MAGIC: &[u8; 8] = b"DIYBLD01";
/// #501: optional announcement before MAGIC of read-only sections the Worker
/// maps and reads itself. Never sent for builds.
const MAP_MAGIC: &[u8; 8] = b"DIYMAP01";
const MAX_MAPS: u32 = 16;
/// Reads the Host served, for the development integration probe only.
#[cfg(feature = "resource-integration-probe")]
pub(super) static HOST_READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(super) const MAX_INPUT: usize = 8 * 1024 * 1024;
pub(super) const MAX_READ: usize = 64 * 1024;
const READ: u8 = 1;
const DATA: u8 = 2;
const RESULT: u8 = 3;
const CHUNK: u8 = 4;
const ACK: u8 = 5;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid bounded resource frame")
}

fn number<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn length(input: &mut impl Read, cap: usize) -> io::Result<usize> {
    let length = u32::from_le_bytes(number(input)?) as usize;
    if length > cap {
        return Err(invalid());
    }
    Ok(length)
}

pub(super) trait ResourceReader {
    fn read_resource(&mut self, resource: u32, offset: u64, length: u32) -> io::Result<Vec<u8>>;
    fn emit_artifact(&mut self, bytes: &[u8]) -> io::Result<()>;
}

pub(super) struct Client<R, W> {
    input: R,
    output: W,
    next_request: u64,
    failed: bool,
    building: bool,
    artifact_offset: u64,
    local: Local,
}

/// #501: sections announced by the Host, mapped read-only in this Worker, and
/// the call's whole read budget. With no maps the Host alone keeps the budget.
#[derive(Default)]
struct Local {
    maps: Vec<LocalMap>,
    budget: Option<(u32, u32, u64)>,
    reads: u32,
    bytes: u64,
}
struct LocalMap {
    resource: u32,
    length: u64,
    handle: windows_sys::Win32::Foundation::HANDLE,
    view: windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS,
}
impl Drop for LocalMap {
    fn drop(&mut self) {
        use windows_sys::Win32::{Foundation::CloseHandle, System::Memory::UnmapViewOfFile};
        // SAFETY: owned view (possibly null) and owned handle from the Host.
        unsafe {
            if !self.view.Value.is_null() {
                UnmapViewOfFile(self.view);
            }
            CloseHandle(self.handle);
        }
    }
}
impl LocalMap {
    /// Maps the whole section read-only; on failure the handle is still closed.
    fn open(resource: u32, handle: u64, length: u64) -> Option<Self> {
        use windows_sys::Win32::System::Memory::{
            FILE_MAP_READ, MEMORY_BASIC_INFORMATION, MapViewOfFile, VirtualQuery,
        };
        let mut map = Self {
            resource,
            length,
            handle: handle as usize as windows_sys::Win32::Foundation::HANDLE,
            view: windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                Value: std::ptr::null_mut(),
            },
        };
        let size = usize::try_from(length).ok().filter(|l| *l > 0)?;
        // SAFETY: the Host duplicated this section handle into us with
        // FILE_MAP_READ only; a wrong value fails here and is closed by Drop.
        map.view = unsafe { MapViewOfFile(map.handle, FILE_MAP_READ, 0, 0, size) };
        if map.view.Value.is_null() {
            return None;
        }
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // The view must really cover the announced length.
        let queried = unsafe {
            VirtualQuery(
                map.view.Value,
                &mut info,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        (queried != 0 && info.RegionSize >= size).then_some(map)
    }
    fn read(&self, offset: u64, length: u32) -> Option<Vec<u8>> {
        let end = offset
            .checked_add(u64::from(length))
            .filter(|e| *e <= self.length)?;
        // SAFETY: [offset, end) lies inside the live read-only view.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (self.view.Value as *const u8).add(offset as usize),
                (end - offset) as usize,
            )
        };
        Some(bytes.to_vec())
    }
}

fn read_maps(input: &mut impl Read) -> io::Result<Local> {
    let count = u32::from_le_bytes(number(input)?);
    if count == 0 || count > MAX_MAPS {
        return Err(invalid());
    }
    let budget = (
        u32::from_le_bytes(number(input)?),
        u32::from_le_bytes(number(input)?),
        u64::from_le_bytes(number(input)?),
    );
    let mut local = Local {
        budget: Some(budget),
        ..Local::default()
    };
    for _ in 0..count {
        let resource = u32::from_le_bytes(number(input)?);
        let handle = u64::from_le_bytes(number(input)?);
        let length = u64::from_le_bytes(number(input)?);
        if resource == 0 || local.maps.iter().any(|m| m.resource == resource) {
            return Err(invalid());
        }
        // A section that cannot be mapped is read through the Host instead.
        if let Some(map) = LocalMap::open(resource, handle, length) {
            local.maps.push(map);
        }
    }
    Ok(local)
}

impl<R: Read, W: Write> Client<R, W> {
    pub(super) fn start(input: R, output: W) -> io::Result<(Self, Vec<u8>)> {
        Self::start_mode(input, output, false)
    }
    pub(super) fn start_build(input: R, output: W) -> io::Result<(Self, Vec<u8>)> {
        Self::start_mode(input, output, true)
    }
    fn start_mode(mut input: R, mut output: W, building: bool) -> io::Result<(Self, Vec<u8>)> {
        let magic = if building { BUILD_MAGIC } else { MAGIC };
        let mut first = number::<8>(&mut input)?;
        let mut local = Local::default();
        if !building && &first == MAP_MAGIC {
            local = read_maps(&mut input)?;
            first = number::<8>(&mut input)?;
        }
        if &first != magic {
            return Err(invalid());
        }
        let length = length(&mut input, MAX_INPUT)?;
        let mut request = vec![0; length];
        input.read_exact(&mut request)?;
        output.write_all(magic)?;
        output.flush()?;
        Ok((
            Self {
                input,
                output,
                next_request: 1,
                failed: false,
                building,
                artifact_offset: 0,
                local,
            },
            request,
        ))
    }

    pub(super) fn finish(mut self, reply: &[u8]) -> io::Result<()> {
        self.write_reply(reply)?;
        if self.input.read(&mut [0])? != 0 {
            return Err(invalid());
        }
        Ok(())
    }
    /// Only the native retained loop may keep this connection across calls.
    pub(super) fn finish_retained(mut self, reply: &[u8]) -> io::Result<()> {
        self.write_reply(reply)
    }
    fn write_reply(&mut self, reply: &[u8]) -> io::Result<()> {
        if self.failed || reply.len() > MAX_INPUT {
            return Err(invalid());
        }
        self.output.write_all(&[RESULT])?;
        self.output.write_all(&(reply.len() as u32).to_le_bytes())?;
        self.output.write_all(reply)?;
        self.output.flush()?;
        Ok(())
    }

    fn exchange(&mut self, resource: u32, offset: u64, requested: u32) -> io::Result<Vec<u8>> {
        if self.failed || resource == 0 || requested == 0 || requested as usize > MAX_READ {
            return Err(invalid());
        }
        let id = self.next_request;
        DecimalId::new(id).map_err(|_| invalid())?;
        self.next_request = id.checked_add(1).ok_or_else(invalid)?;
        self.output.write_all(&[READ])?;
        self.output.write_all(&id.to_le_bytes())?;
        self.output.write_all(&resource.to_le_bytes())?;
        self.output.write_all(&offset.to_le_bytes())?;
        self.output.write_all(&requested.to_le_bytes())?;
        self.output.flush()?;
        if number::<1>(&mut self.input)? != [DATA]
            || u64::from_le_bytes(number(&mut self.input)?) != id
            || length(&mut self.input, MAX_READ)? != requested as usize
        {
            return Err(invalid());
        }
        let mut bytes = vec![0; requested as usize];
        self.input.read_exact(&mut bytes)?;
        Ok(bytes)
    }
    /// Mapped resources are read here; others through the Host. When the Host
    /// announced maps, this Worker enforces the whole call budget for both.
    fn read_any(&mut self, resource: u32, offset: u64, length: u32) -> io::Result<Vec<u8>> {
        if self.failed || resource == 0 || length == 0 || length as usize > MAX_READ {
            return Err(invalid());
        }
        if let Some((reads, per_read, total)) = self.local.budget {
            let bytes = self.local.bytes + u64::from(length);
            if self.local.reads >= reads || length > per_read || bytes > total {
                return Err(invalid());
            }
            self.local.reads += 1;
            self.local.bytes = bytes;
        }
        if let Some(map) = self.local.maps.iter().find(|m| m.resource == resource) {
            return map.read(offset, length).ok_or_else(invalid);
        }
        self.exchange(resource, offset, length)
    }
    fn emit(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.failed || !self.building || bytes.is_empty() || bytes.len() > MAX_READ {
            return Err(invalid());
        }
        let offset = self.artifact_offset;
        let next = offset.checked_add(bytes.len() as u64).ok_or_else(invalid)?;
        self.output.write_all(&[CHUNK])?;
        self.output.write_all(&offset.to_le_bytes())?;
        self.output.write_all(&(bytes.len() as u32).to_le_bytes())?;
        self.output.write_all(bytes)?;
        self.output.flush()?;
        if number::<1>(&mut self.input)? != [ACK]
            || u64::from_le_bytes(number(&mut self.input)?) != offset
            || length(&mut self.input, MAX_READ)? != bytes.len()
        {
            return Err(invalid());
        }
        self.artifact_offset = next;
        Ok(())
    }
}

impl<R: Read, W: Write> ResourceReader for Client<R, W> {
    fn emit_artifact(&mut self, bytes: &[u8]) -> io::Result<()> {
        let result = self.emit(bytes);
        if result.is_err() {
            self.failed = true;
        }
        result
    }
    fn read_resource(&mut self, resource: u32, offset: u64, length: u32) -> io::Result<Vec<u8>> {
        let result = self.read_any(resource, offset, length);
        if result.is_err() {
            self.failed = true;
        }
        result
    }
}

/// Write `parts` as one frame: a single write when coalescing, otherwise the
/// original one write per field. The bytes on the wire are identical.
fn write_frame(output: &mut impl Write, parts: &[&[u8]], coalesce: bool) -> io::Result<()> {
    if coalesce {
        let mut frame = Vec::with_capacity(parts.iter().map(|part| part.len()).sum());
        for part in parts {
            frame.extend_from_slice(part);
        }
        output.write_all(&frame)?;
    } else {
        for part in parts {
            output.write_all(part)?;
        }
    }
    output.flush()
}

pub(super) fn serve(
    output: impl Read,
    input: impl Write,
    request: &[u8],
    session: &mut ResourceRangeSession,
    worker: Option<u32>,
) -> io::Result<Vec<u8>> {
    serve_mode(
        output, input, None, request, session, None, true, MAX_INPUT, worker,
    )
}
pub(super) fn serve_build(
    output: impl Read,
    input: impl Write,
    request: &[u8],
    session: &mut ResourceRangeSession,
    capture: &mut ArtifactCapture,
) -> io::Result<Vec<u8>> {
    serve_mode(
        output,
        input,
        None,
        request,
        session,
        Some(capture),
        true,
        MAX_INPUT,
        None,
    )
}
/// Separate header/acknowledgement exchange, kept for the retained test Parent.
#[cfg(test)]
pub(super) fn serve_retained(
    output: impl Read,
    input: impl Write,
    request: &[u8],
    session: &mut ResourceRangeSession,
    max_reply: usize,
) -> io::Result<Vec<u8>> {
    serve_mode(
        output,
        input,
        None,
        request,
        session,
        None,
        false,
        max_reply.min(MAX_INPUT),
        None,
    )
}
/// Retained call with its 20-byte call header sent in the same write as the
/// request (#223). The Worker acknowledgement must equal `header` exactly.
pub(super) fn serve_retained_with_header(
    output: impl Read,
    input: impl Write,
    header: &[u8],
    request: &[u8],
    session: &mut ResourceRangeSession,
    max_reply: usize,
    worker: Option<u32>,
) -> io::Result<Vec<u8>> {
    serve_mode(
        output,
        input,
        Some(header),
        request,
        session,
        None,
        false,
        max_reply.min(MAX_INPUT),
        worker,
    )
}

/// #501: duplicates the session's mapped sections into the Worker `pid` and
/// encodes their announcement, or nothing when no resource is mapped.
fn announce(session: &mut ResourceRangeSession, pid: u32) -> io::Result<Vec<u8>> {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{OpenProcess, PROCESS_DUP_HANDLE},
    };
    // SAFETY: plain open of our own live child; closed below.
    let process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, pid) };
    if process.is_null() {
        return Ok(Vec::new());
    }
    let result = session.worker_maps(process);
    // SAFETY: handle opened above.
    unsafe { CloseHandle(process) };
    let (maps, (reads, per_read, total)) = result.map_err(|_| invalid())?;
    if maps.is_empty() {
        return Ok(Vec::new());
    }
    let mut frame = MAP_MAGIC.to_vec();
    frame.extend((maps.len() as u32).to_le_bytes());
    frame.extend(reads.to_le_bytes());
    frame.extend(per_read.to_le_bytes());
    frame.extend(total.to_le_bytes());
    for (resource, handle, length) in maps {
        frame.extend(resource.to_le_bytes());
        frame.extend(handle.to_le_bytes());
        frame.extend(length.to_le_bytes());
    }
    Ok(frame)
}
#[allow(clippy::too_many_arguments)]
fn serve_mode(
    mut output: impl Read,
    mut input: impl Write,
    header: Option<&[u8]>,
    request: &[u8],
    session: &mut ResourceRangeSession,
    mut capture: Option<&mut ArtifactCapture>,
    require_eof: bool,
    max_reply: usize,
    worker: Option<u32>,
) -> io::Result<Vec<u8>> {
    session.check_current().map_err(|_| invalid())?;
    if request.len() > MAX_INPUT {
        return Err(invalid());
    }
    let magic = if capture.is_some() {
        BUILD_MAGIC
    } else {
        MAGIC
    };
    let coalesce = header.is_some();
    let request_length = (request.len() as u32).to_le_bytes();
    let maps = match worker {
        Some(pid) if capture.is_none() => announce(session, pid)?,
        _ => Vec::new(),
    };
    write_frame(
        &mut input,
        &[
            header.unwrap_or_default(),
            &maps,
            magic,
            &request_length,
            request,
        ],
        coalesce,
    )?;
    if let Some(header) = header {
        if header.len() != 20 {
            return Err(invalid());
        }
        let mut acknowledgement = [0; 20];
        output.read_exact(&mut acknowledgement)?;
        if acknowledgement.as_slice() != header {
            return Err(invalid());
        }
    }
    if &number::<8>(&mut output)? != magic {
        return Err(invalid());
    }
    loop {
        session.check_current().map_err(|_| invalid())?;
        match number::<1>(&mut output)?[0] {
            CHUNK => {
                let offset = u64::from_le_bytes(number(&mut output)?);
                let length = length(&mut output, MAX_READ)?;
                let capture = capture.as_deref_mut().ok_or_else(invalid)?;
                capture.reserve(offset, length).map_err(|_| invalid())?;
                let mut bytes = vec![0; length];
                output.read_exact(&mut bytes)?;
                session.check_current().map_err(|_| invalid())?;
                capture.append(&bytes).map_err(|_| invalid())?;
                session.check_current().map_err(|_| invalid())?;
                write_frame(
                    &mut input,
                    &[
                        &[ACK],
                        &offset.to_le_bytes(),
                        &(length as u32).to_le_bytes(),
                    ],
                    coalesce,
                )?;
            }
            READ => {
                let request_id = DecimalId::new(u64::from_le_bytes(number(&mut output)?))
                    .map_err(|_| invalid())?;
                let resource_id = u32::from_le_bytes(number(&mut output)?);
                let offset = u64::from_le_bytes(number(&mut output)?);
                let length = u32::from_le_bytes(number(&mut output)?);
                if length as usize > MAX_READ {
                    return Err(invalid());
                }
                #[cfg(feature = "resource-integration-probe")]
                HOST_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let bytes = session
                    .read(&ResourceRangeRequest {
                        request_id,
                        resource_id,
                        offset,
                        length,
                    })
                    .map_err(|_| invalid())?;
                session.check_current().map_err(|_| invalid())?;
                write_frame(
                    &mut input,
                    &[
                        &[DATA],
                        &request_id.get().to_le_bytes(),
                        &length.to_le_bytes(),
                        &bytes,
                    ],
                    coalesce,
                )?;
            }
            RESULT => {
                let length = length(&mut output, max_reply)?;
                let mut reply = vec![0; length];
                output.read_exact(&mut reply)?;
                session.check_current().map_err(|_| invalid())?;
                drop(input);
                if require_eof && output.read(&mut [0])? != 0 {
                    return Err(invalid());
                }
                session.check_current().map_err(|_| invalid())?;
                if let Some(capture) = capture.as_deref_mut() {
                    capture.complete_reply(&reply).map_err(|_| invalid())?;
                }
                return Ok(reply);
            }
            _ => return Err(invalid()),
        }
    }
}
