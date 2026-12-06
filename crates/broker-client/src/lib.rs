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

fn encode<T: Serialize>(message: &T) -> Result<Zeroizing<Vec<u8>>, IpcError> {
    let json = Zeroizing::new(serde_json::to_vec(message)?);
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
}
