//! Focused-window trackers for compositors that publish focus over their own
//! IPC socket: Sway (i3-compatible IPC on `$SWAYSOCK`), Hyprland (the
//! line-based event socket under `$XDG_RUNTIME_DIR/hypr`) and niri (JSON
//! lines on `$NIRI_SOCKET`).
//!
//! Both trackers follow the same contract as the KWin and GNOME bridges:
//! they send an initial snapshot on connect, then one update per focus
//! change; `Some(None)` means focus left every application window (an empty
//! workspace, for example). Window titles are read only when the caller asks
//! for them, because ordinary `app_filter` matching needs only the app ID.
//! No tracker ever reports a title or app ID in an error message.

use std::io::{self, Read};
use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::{ffi::OsStrExt, net::UnixStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use thiserror::Error;
use wayexpand_core::{WindowContext, WindowTrackerError};

pub mod hyprland;
pub mod niri;
pub mod sway;

pub use hyprland::HyprlandWindowTracker;
pub use niri::{NiriKeyboardLayoutEvents, NiriKeyboardLayouts, NiriWindowTracker};
pub use sway::SwayWindowTracker;

/// Bound on every request/reply exchange used for probes and snapshots.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

/// Establish a Unix stream without allowing a full listener backlog to block
/// the focus path beyond its transaction deadline.
pub(crate) fn connect_until(path: &std::path::Path, deadline: Instant) -> io::Result<UnixStream> {
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "compositor IPC connection exceeded its deadline",
        ));
    }
    let path_bytes = path.as_os_str().as_bytes();
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if path_bytes.is_empty()
        || path_bytes.len() >= address.sun_path.len()
        || path_bytes.contains(&0)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "compositor socket path is empty, too long, or contains a NUL byte",
        ));
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (destination, source) in address.sun_path.iter_mut().zip(path_bytes) {
        *destination = *source as libc::c_char;
    }

    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
            0,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let result = unsafe {
        libc::connect(
            fd,
            (&address as *const libc::sockaddr_un).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if result != 0 {
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINPROGRESS | libc::EALREADY | libc::EINTR) => {
                wait_for_connect(fd, deadline)?;
            }
            // Linux reports a full AF_UNIX listen queue as EAGAIN. Fail
            // promptly; retrying focus IPC must not stall output admission.
            _ => return Err(error),
        }
    }
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "compositor IPC connection exceeded its deadline",
        ));
    }
    let stream = unsafe { UnixStream::from_raw_fd(owned.into_raw_fd()) };
    stream.set_nonblocking(false)?;
    Ok(stream)
}

fn wait_for_connect(fd: libc::c_int, deadline: Instant) -> io::Result<()> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "compositor IPC connection exceeded its deadline",
            ));
        }
        let timeout_ms = remaining
            .as_millis()
            .saturating_add(u128::from(
                !remaining.subsec_nanos().is_multiple_of(1_000_000),
            ))
            .clamp(1, libc::c_int::MAX as u128) as libc::c_int;
        let mut descriptor = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        let result = unsafe { libc::poll(&mut descriptor, 1, timeout_ms) };
        if result == 0 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "compositor IPC connection exceeded its deadline",
            ));
        }
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        let mut socket_error: libc::c_int = 0;
        let mut length = std::mem::size_of_val(&socket_error) as libc::socklen_t;
        let result = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&mut socket_error as *mut libc::c_int).cast(),
                &mut length,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error());
        }
        if socket_error == 0 {
            return Ok(());
        }
        if socket_error == libc::EINPROGRESS || socket_error == libc::EALREADY {
            continue;
        }
        return Err(io::Error::from_raw_os_error(socket_error));
    }
}

#[derive(Debug, Error)]
pub enum IpcWindowError {
    #[error("{0} is not set; this does not look like a {1} session")]
    NotInSession(&'static str, &'static str),
    #[error("could not reach the compositor IPC socket: {0}")]
    Io(#[from] io::Error),
    #[error("the compositor sent a reply WayExpand does not understand: {0}")]
    Protocol(String),
    #[error("the compositor refused the event subscription")]
    SubscriptionRefused,
    #[error("cancelled")]
    Cancelled,
}

pub(crate) fn check_cancelled(cancelled: Option<&AtomicBool>) -> Result<(), IpcWindowError> {
    if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        Err(IpcWindowError::Cancelled)
    } else {
        Ok(())
    }
}

pub(crate) fn lost(backend: &'static str, message: impl Into<String>) -> WindowTrackerError {
    WindowTrackerError {
        backend,
        message: message.into(),
        retryable: true,
    }
}

/// What a read attempt against a deadline produced.
pub(crate) enum Filled {
    /// At least one byte was appended.
    Data,
    /// The deadline passed with nothing new.
    TimedOut,
}

/// Append whatever the stream has to `buffer`, waiting at most until
/// `deadline`. A closed stream is an error: the compositor exited or
/// dropped this client.
pub(crate) fn fill_until(
    stream: &mut UnixStream,
    buffer: &mut Vec<u8>,
    deadline: Instant,
    limit: usize,
) -> io::Result<Filled> {
    let now = Instant::now();
    if now >= deadline {
        return Ok(Filled::TimedOut);
    }
    // A zero read timeout means "block forever" to the standard library.
    let wait = deadline.duration_since(now).max(Duration::from_millis(1));
    stream.set_read_timeout(Some(wait))?;
    let mut chunk = [0_u8; 16 * 1024];
    match stream.read(&mut chunk) {
        Ok(0) => Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the compositor closed the IPC connection",
        )),
        Ok(count) => {
            if buffer.len().saturating_add(count) > limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the compositor sent an oversized IPC message",
                ));
            }
            buffer.extend_from_slice(&chunk[..count]);
            Ok(Filled::Data)
        }
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            Ok(Filled::TimedOut)
        }
        Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(Filled::Data),
        Err(error) => Err(error),
    }
}

/// Build the context the engine sees. Empty strings mean "unknown".
pub(crate) fn window_context(
    app_id: Option<&str>,
    title: Option<&str>,
    instance_id: Option<String>,
) -> Option<WindowContext> {
    let app_id = app_id.map(str::trim).filter(|value| !value.is_empty());
    let title = title.filter(|value| !value.is_empty());
    if app_id.is_none() && title.is_none() {
        return None;
    }
    Some(WindowContext {
        app_id: app_id.map(str::to_owned),
        title: title.map(str::to_owned),
        instance_id,
    })
}

#[cfg(test)]
mod tests {
    use super::connect_until;
    use crate::test_support::TempDir;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixListener;
    use std::time::{Duration, Instant};

    #[test]
    fn expired_deadline_refuses_connection_before_socket_work() {
        let error = connect_until(
            std::path::Path::new("/definitely-not-a-wayexpand-socket"),
            Instant::now() - Duration::from_millis(1),
        )
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn saturated_unix_backlog_does_not_hold_the_focus_query() {
        let directory = TempDir::new();
        let socket = directory.path().join("ipc.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let result = unsafe { libc::listen(listener.as_raw_fd(), 1) };
        assert_eq!(result, 0);

        let mut queued = Vec::new();
        let mut backlog_full = false;
        for _ in 0..4096 {
            match connect_until(&socket, Instant::now() + Duration::from_secs(1)) {
                Ok(stream) => queued.push(stream),
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        || error.raw_os_error() == Some(libc::EAGAIN) =>
                {
                    backlog_full = true;
                    break;
                }
                Err(error) => panic!("unexpected connection error: {error}"),
            }
        }
        assert!(backlog_full, "the unaccepted Unix backlog should fill");

        let started = Instant::now();
        let result = connect_until(&socket, started + Duration::from_millis(200));
        let error = result.expect_err("a full Unix backlog must refuse another client");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(
            error.kind() == std::io::ErrorKind::WouldBlock
                || error.kind() == std::io::ErrorKind::TimedOut
        );
        drop(queued);
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Minimal self-cleaning temporary directory for socket paths.
    pub struct TempDir(PathBuf);

    impl TempDir {
        pub fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = wayexpand_core::short_temp_dir().join(format!(
                "wx-ipc-window-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
