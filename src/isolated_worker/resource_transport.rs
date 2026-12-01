//! Native-only framing for one bounded resource-aware Worker invocation.
use super::adapter::{ArtifactCapture, ResourceRangeRequest, ResourceRangeSession};
use crate::execution_control::DecimalId;
use std::io::{self, Read, Write};

pub(super) const MAGIC: &[u8; 8] = b"DIYRNG01";
const BUILD_MAGIC: &[u8; 8] = b"DIYBLD01";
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
        if &number::<8>(&mut input)? != magic {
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
        let result = self.exchange(resource, offset, length);
        if result.is_err() {
            self.failed = true;
        }
        result
    }
}

/// #223 evaluation: send the retained call header with the request in one
/// write and verify the exact Worker acknowledgement afterwards. Frames the
/// Parent writes during that call are also written with one write each.
pub(super) fn pipelined_header() -> bool {
    static FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FLAG.get_or_init(|| {
        std::env::var_os("DIY_EXPERIMENT_RETAINED_PIPELINED_HEADER").as_deref()
            == Some(std::ffi::OsStr::new("1"))
    })
}

/// #223 evaluation: the retained Parent reads Worker frames through a
/// connection-lifetime buffer instead of one pipe read per field.
pub(super) fn buffered_reads() -> bool {
    static FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FLAG.get_or_init(|| {
        std::env::var_os("DIY_EXPERIMENT_RETAINED_BUFFERED_READS").as_deref()
            == Some(std::ffi::OsStr::new("1"))
    })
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
) -> io::Result<Vec<u8>> {
    serve_mode(output, input, None, request, session, None, true, MAX_INPUT)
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
    )
}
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
    )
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
    write_frame(
        &mut input,
        &[header.unwrap_or_default(), magic, &request_length, request],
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
