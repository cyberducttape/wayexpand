//! Client-only Unix-socket transport for the WayExpand Action Broker.

use serde::Serialize;
use serde_json::from_str;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use thiserror::Error;
pub use wayexpand_broker_protocol::{ActionError, ActionOutput, ActionRequest, ActionResponse};
pub use wayexpand_broker_protocol::{MAX_ACTION_ID_BYTES, MAX_OUTPUT_BYTES};
use zeroize::Zeroizing;

const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
const SOCKET_READ_TIMEOUT: Duration = Duration::from_secs(30);
const SOCKET_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const DEADLINE_POLL_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Connection closed")]
    ConnectionClosed,
    #[error("Message too large ({0} bytes, limit {1})")]
    MessageTooLarge(usize, usize),
    #[error("IPC deadline exceeded")]
    DeadlineExceeded,
    #[error("IPC operation cancelled")]
    Cancelled,
}

impl IpcError {
    pub fn is_timeout(&self) -> bool {
        matches!(self, Self::Io(error) if matches!(error.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock))
    }
}

/// Counts what a serializer writes, without keeping it.
struct ByteCount(usize);

impl Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn encode<T: Serialize>(message: &T) -> Result<Zeroizing<Vec<u8>>, IpcError> {
    // Sized first, then written into a buffer that never reallocates: a
    // growing Vec would free partial copies of form values unwiped, which
    // Zeroizing (wiping only the final buffer) does not reach.
    let mut count = ByteCount(0);
    serde_json::to_writer(&mut count, message)?;
    let mut json = Zeroizing::new(Vec::with_capacity(count.0));
    serde_json::to_writer(&mut *json, message)?;
    debug_assert_eq!(json.len(), count.0);
    let size = json.len().saturating_add(1);
    if size > MAX_MESSAGE_BYTES {
        return Err(IpcError::MessageTooLarge(size, MAX_MESSAGE_BYTES));
    }
    Ok(json)
}

/// Read one newline-delimited frame without allowing an unterminated frame to
/// grow past the protocol limit. `read_until` cannot be used here because it
/// appends all input before the caller gets a chance to inspect its size.
#[derive(Debug, PartialEq, Eq)]
enum FrameProgress {
    Eof,
    Progress,
    Complete,
}

fn read_bounded_chunk<R: BufRead>(
    reader: &mut R,
    frame: &mut Vec<u8>,
) -> Result<FrameProgress, IpcError> {
    let available = reader.fill_buf()?;
    if available.is_empty() {
        return Ok(FrameProgress::Eof);
    }
    let take = available
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(available.len(), |position| position + 1);
    if frame.len().saturating_add(take) > MAX_MESSAGE_BYTES {
        return Err(IpcError::MessageTooLarge(
            frame.len().saturating_add(take),
            MAX_MESSAGE_BYTES,
        ));
    }
    let complete = available[..take].last() == Some(&b'\n');
    frame.extend_from_slice(&available[..take]);
    reader.consume(take);
    Ok(if complete {
        FrameProgress::Complete
    } else {
        FrameProgress::Progress
    })
}

fn read_bounded_line<R: BufRead>(reader: &mut R) -> Result<Zeroizing<Vec<u8>>, IpcError> {
    let mut frame = Zeroizing::new(Vec::new());
    loop {
        match read_bounded_chunk(reader, &mut frame)? {
            FrameProgress::Eof if frame.is_empty() => {
                return Err(IpcError::ConnectionClosed);
            }
            FrameProgress::Eof | FrameProgress::Complete => return Ok(frame),
            FrameProgress::Progress => {}
        }
    }
}

/// Decode one bounded request frame. Kept public for protocol fuzzing and
/// compatibility with the broker's server-side validation.
pub fn decode_request_frame<R: BufRead>(reader: &mut R) -> Result<ActionRequest, IpcError> {
    let line = read_bounded_line(reader)?;
    // Like the broker: a request without its terminator was cut short.
    if line.last() != Some(&b'\n') {
        return Err(IpcError::ConnectionClosed);
    }
    let request: ActionRequest = serde_json::from_slice(&line)?;
    if request.action_id.is_empty() || request.action_id.len() > MAX_ACTION_ID_BYTES {
        return Err(IpcError::ConnectionClosed);
    }
    Ok(request)
}

pub struct BrokerClient {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
}

impl BrokerClient {
    pub fn connect<P: AsRef<Path>>(path: P) -> Result<Self, IpcError> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(SOCKET_READ_TIMEOUT))?;
        stream.set_write_timeout(Some(SOCKET_WRITE_TIMEOUT))?;
        let reader = BufReader::new(stream.try_clone()?);
        Ok(Self { stream, reader })
    }

    pub fn send_request(&mut self, request: &ActionRequest) -> Result<(), IpcError> {
        let json = encode(request)?;
        self.stream.write_all(&json)?;
        self.stream.write_all(b"\n")?;
        self.stream.flush()?;
        Ok(())
    }

    /// Send one request, finishing by `deadline` or failing with
    /// [`IpcError::DeadlineExceeded`]: the total time is bounded, not each
    /// write, so a broker that stops reading cannot hold the caller longer
    /// (WX-1230F-08). A request cut short, even right after its JSON body,
    /// lacks the terminator, and the broker refuses it. The socket's write timeout is left at the last value used.
    pub fn send_request_until(
        &mut self,
        request: &ActionRequest,
        deadline: Instant,
    ) -> Result<(), IpcError> {
        // The terminator is written separately: pushing it onto the frame
        // could reallocate and leave an unwiped copy of the form values in
        // freed memory, which Zeroizing does not reach.
        let frame = encode(request)?;
        for part in [frame.as_slice(), b"\n".as_slice()] {
            let mut written = 0;
            while written < part.len() {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(IpcError::DeadlineExceeded);
                }
                self.stream.set_write_timeout(Some(remaining))?;
                match self.stream.write(&part[written..]) {
                    Ok(0) => return Err(IpcError::ConnectionClosed),
                    Ok(count) => written += count,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        return Err(IpcError::DeadlineExceeded)
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(())
    }

    pub fn set_io_timeout(&self, timeout: Duration) -> Result<(), IpcError> {
        self.stream.set_read_timeout(Some(timeout))?;
        self.stream.set_write_timeout(Some(timeout))?;
        Ok(())
    }

    pub fn recv_response(&mut self) -> Result<ActionResponse, IpcError> {
        let frame = read_bounded_line(&mut self.reader)?;
        Ok(serde_json::from_slice(&frame)?)
    }

    pub fn recv_response_until(
        &mut self,
        deadline: Instant,
        cancelled: Option<&AtomicBool>,
    ) -> Result<ActionResponse, IpcError> {
        let mut frame = Zeroizing::new(Vec::new());
        loop {
            if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
                return Err(IpcError::Cancelled);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(IpcError::DeadlineExceeded);
            }
            self.stream
                .set_read_timeout(Some(remaining.min(DEADLINE_POLL_INTERVAL)))?;
            match read_bounded_chunk(&mut self.reader, &mut frame) {
                Ok(FrameProgress::Eof) => return Err(IpcError::ConnectionClosed),
                Ok(FrameProgress::Complete) => {
                    return Ok(from_str(
                        std::str::from_utf8(&frame)
                            .map_err(|_| IpcError::ConnectionClosed)?
                            .trim(),
                    )?)
                }
                Err(IpcError::Io(ref io_error))
                    if matches!(
                        io_error.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) => {}
                Err(error) => return Err(error),
                Ok(FrameProgress::Progress) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn oversized_unterminated_frames_are_rejected_before_allocation() {
        let mut reader = Cursor::new(vec![b'x'; MAX_MESSAGE_BYTES + 1]);
        let error = read_bounded_line(&mut reader).unwrap_err();
        assert!(matches!(
            error,
            IpcError::MessageTooLarge(_, MAX_MESSAGE_BYTES)
        ));
    }

    /// A request to a reading broker arrives as one terminated frame.
    #[test]
    fn a_deadline_send_writes_one_terminated_frame() {
        let (client_end, broker_end) = UnixStream::pair().unwrap();
        let reader = BufReader::new(client_end.try_clone().unwrap());
        let mut client = BrokerClient {
            stream: client_end,
            reader,
        };
        let request = ActionRequest {
            action_id: "a".into(),
            timeout_ms: 1000,
            inherit_env: false,
            env_vars: Vec::new(),
            stdout_capture: false,
            parameters: [("p".to_owned(), "v".to_owned())].into_iter().collect(),
        };
        client
            .send_request_until(&request, Instant::now() + Duration::from_secs(5))
            .unwrap();
        let decoded = decode_request_frame(&mut BufReader::new(broker_end)).unwrap();
        assert_eq!(decoded.action_id, "a");
        assert_eq!(decoded.parameters["p"], "v");
    }

    /// WX-1230F-08: a broker that accepts but never reads cannot hold a
    /// sender past its deadline, even with a frame larger than the socket
    /// buffer.
    #[test]
    fn a_send_to_a_broker_that_never_reads_ends_at_its_deadline() {
        let (client_end, _broker_end) = UnixStream::pair().unwrap();
        let reader = BufReader::new(client_end.try_clone().unwrap());
        let mut client = BrokerClient {
            stream: client_end,
            reader,
        };
        let request = ActionRequest {
            action_id: "a".into(),
            timeout_ms: 60_000,
            inherit_env: false,
            env_vars: Vec::new(),
            stdout_capture: false,
            parameters: [("p".to_owned(), "x".repeat(MAX_MESSAGE_BYTES - 1024))]
                .into_iter()
                .collect(),
        };
        let started = Instant::now();
        let result = client.send_request_until(&request, started + Duration::from_millis(200));
        assert!(
            matches!(result, Err(IpcError::DeadlineExceeded)),
            "{result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
