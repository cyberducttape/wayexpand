//! X11 backends: focused-window tracking through the window manager's EWMH
//! properties, the X server's active XKB layout, text output through the
//! XTEST extension, and reading the `CLIPBOARD` selection.
//!
//! Everything here talks to the X server named by `DISPLAY` with the
//! session's own credentials (`XAUTHORITY`), as any X client does. X11 lets
//! every client of a display read every key and synthesize input, so these
//! backends need no extra privilege; they are only ever selected in an X11
//! session.

mod clipboard;
mod layout;
mod tracker;
mod xtest;

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use rustix::event::{poll, PollFd, PollFlags, Timespec};
use thiserror::Error;
use x11rb::{
    connection::Connection as _,
    protocol::{xproto::ConnectionExt as _, Event},
    rust_connection::RustConnection,
};

pub use clipboard::read_clipboard;
#[doc(hidden)]
pub use clipboard::{serve_clipboard_for_tests, TestClipboardOwner};
pub use layout::{CapsLockMismatch, X11KeyboardLayout, X11LayoutSnapshot};
pub use tracker::{X11WindowTracker, BACKEND_NAME as WINDOW_TRACKER_NAME};
pub use xtest::{LayoutSource, XTestInjector, BACKEND_NAME as XTEST_BACKEND_NAME};

/// Probe the complete XTEST output prerequisites without synthesizing input:
/// X server connection, XTEST, XKEYBOARD, and a server keymap that agrees with
/// the published layout names at every group and level.
pub fn probe_output() -> Result<(), X11Error> {
    let snapshot = layout::probe_snapshot()?;
    let source_snapshot = snapshot.clone();
    let mut injector = XTestInjector::connect(Box::new(move || Some(source_snapshot.clone())))?;
    injector
        .ensure_layout()
        .map_err(|error| X11Error::Protocol(error.to_string()))
}

#[derive(Debug, Error)]
pub enum X11Error {
    #[error("could not connect to the X server: {0}")]
    Connect(String),
    #[error("the X server does not offer the {0} extension")]
    MissingExtension(&'static str),
    #[error("no EWMH window manager publishes _NET_ACTIVE_WINDOW on this display")]
    NoWindowManager,
    #[error("X11 protocol error: {0}")]
    Protocol(String),
    #[error("cancelled")]
    Cancelled,
}

impl From<x11rb::errors::ConnectionError> for X11Error {
    fn from(error: x11rb::errors::ConnectionError) -> Self {
        Self::Protocol(error.to_string())
    }
}

impl From<x11rb::errors::ReplyError> for X11Error {
    fn from(error: x11rb::errors::ReplyError) -> Self {
        Self::Protocol(error.to_string())
    }
}

/// Whether this process's environment names an X11 session: a `DISPLAY` and
/// no Wayland display. Xwayland also sets `DISPLAY` inside Wayland sessions,
/// where none of these backends may be used.
pub fn is_x11_session() -> bool {
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    set("DISPLAY")
        && !set("WAYLAND_DISPLAY")
        && !set("WAYLAND_SOCKET")
        && !std::env::var("XDG_SESSION_TYPE").is_ok_and(|kind| kind.eq_ignore_ascii_case("wayland"))
}

fn connect(cancelled: Option<&AtomicBool>) -> Result<(RustConnection, usize), X11Error> {
    check_cancelled(cancelled)?;
    if !is_x11_session() {
        return Err(X11Error::Connect("this is not an X11 session".into()));
    }
    RustConnection::connect(None).map_err(|error| X11Error::Connect(error.to_string()))
}

fn check_cancelled(cancelled: Option<&AtomicBool>) -> Result<(), X11Error> {
    if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        Err(X11Error::Cancelled)
    } else {
        Ok(())
    }
}

fn intern(conn: &RustConnection, name: &str) -> Result<u32, X11Error> {
    Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
}

/// The next event, waiting until `deadline` at most. X errors for requests
/// whose replies were not awaited (a window that closed before a property
/// was read) arrive here as events and are dropped.
fn next_event(conn: &RustConnection, deadline: Instant) -> Result<Option<Event>, X11Error> {
    loop {
        match conn.poll_for_event()? {
            Some(Event::Error(_)) => continue,
            Some(event) => return Ok(Some(event)),
            None => {}
        }
        let now = Instant::now();
        if now >= deadline {
            return Ok(None);
        }
        conn.flush()?;
        let wait = (deadline - now).min(Duration::from_millis(500));
        let timeout = Timespec {
            tv_sec: wait.as_secs() as _,
            tv_nsec: wait.subsec_nanos() as _,
        };
        let mut fds = [PollFd::new(conn.stream(), PollFlags::IN)];
        match poll(&mut fds, Some(&timeout)) {
            Ok(_) | Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(X11Error::Protocol(error.to_string())),
        }
        if fds[0]
            .revents()
            .intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL)
            && !fds[0].revents().contains(PollFlags::IN)
        {
            return Err(X11Error::Protocol(
                "the X server closed the connection".into(),
            ));
        }
    }
}
