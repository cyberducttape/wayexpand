//! Which process serves this session's Wayland display.
//!
//! An inherited environment variable shows that some compositor exists, not
//! that it owns the display this process draws on. The kernel names the
//! process at the other end of a Unix socket, so a fresh connection to
//! `$WAYLAND_DISPLAY` identifies the display's owner. Another compositor's
//! endpoint (labwc's PID, KWin's or GNOME Shell's bus name) belongs to this
//! session only when it is that same process.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

const DBUS_CONNECTION_TIMEOUT: Duration = Duration::from_secs(3);
const DBUS_METHOD_TIMEOUT: Duration = Duration::from_secs(1);

/// The display socket `var` names, as libwayland resolves it. `None` when
/// the display is passed as an inherited descriptor (`WAYLAND_SOCKET`) or
/// not named at all: its owner is then unknown.
pub(crate) fn display_socket_path(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let set = |name: &str| var(name).filter(|value| !value.is_empty());
    if set("WAYLAND_SOCKET").is_some() {
        return None;
    }
    let display = PathBuf::from(set("WAYLAND_DISPLAY")?);
    if display.is_absolute() {
        return Some(display);
    }
    let runtime = PathBuf::from(set("XDG_RUNTIME_DIR")?);
    runtime.is_absolute().then(|| runtime.join(display))
}

/// The PID of the process serving `socket`, if it runs as this user. Never
/// blocks: a compositor whose backlog is full counts as unknown.
pub(crate) fn socket_server_pid(socket: &Path) -> Option<u32> {
    use rustix::net::{
        connect, socket_with, sockopt::socket_peercred, AddressFamily, SocketAddrUnix, SocketFlags,
        SocketType,
    };
    let address = SocketAddrUnix::new(socket).ok()?;
    let fd = socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )
    .ok()?;
    connect(&fd, &address).ok()?;
    let peer = socket_peercred(&fd).ok()?;
    (peer.uid == rustix::process::getuid())
        .then(|| u32::try_from(peer.pid.as_raw_nonzero().get()).ok())
        .flatten()
}

/// The parent of `pid`, from field 4 of `/proc/<pid>/stat`.
pub(crate) fn parent_pid(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name (field 2) is parenthesized and may hold spaces.
    let after_name = &stat[stat.rfind(')')? + 1..];
    after_name.split_whitespace().nth(1)?.parse().ok()
}

/// Whether `owner` (of a compositor's bus name or IPC socket) is the process
/// serving the display, or its child: KWin's display socket is created by
/// `kwin_wayland_wrapper`, which runs `kwin_wayland` as its child.
pub(crate) fn served_by(display: u32, owner: u32, parent: impl Fn(u32) -> Option<u32>) -> bool {
    owner == display || parent(owner) == Some(display)
}

/// The PID of the process serving this session's Wayland display.
pub fn wayland_display_server_pid() -> Option<u32> {
    socket_server_pid(&display_socket_path(|name| std::env::var_os(name))?)
}

/// The PID of the session-bus connection that owns `name`, within bounded
/// time.
pub(crate) fn bus_name_owner_pid(name: &str) -> Option<u32> {
    let connect = async {
        zbus::connection::Builder::session()
            .ok()?
            .method_timeout(DBUS_METHOD_TIMEOUT)
            .build()
            .await
            .ok()
    };
    let deadline = async {
        async_io::Timer::after(DBUS_CONNECTION_TIMEOUT).await;
        None
    };
    let connection = zbus::blocking::Connection::from(futures_lite::future::block_on(
        futures_lite::future::race(connect, deadline),
    )?);
    connection
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetConnectionUnixProcessID",
            &(name,),
        )
        .ok()?
        .body()
        .deserialize::<u32>()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    fn env<'a>(pairs: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).into())
        }
    }

    #[test]
    fn parents_are_read_from_proc() {
        let me = std::process::id();
        assert_eq!(parent_pid(me), Some(std::os::unix::process::parent_id()));
        assert!(served_by(1, 2, |pid| (pid == 2).then_some(1)));
        assert!(!served_by(1, 3, |_| Some(2)));
    }

    #[test]
    fn the_display_socket_is_resolved_like_libwayland() {
        let runtime = [("XDG_RUNTIME_DIR", "/run/user/1000")];
        assert_eq!(display_socket_path(env(&runtime)), None, "no display named");
        assert_eq!(
            display_socket_path(env(&[
                ("XDG_RUNTIME_DIR", "/run/user/1000"),
                ("WAYLAND_DISPLAY", "wayland-1"),
            ])),
            Some(PathBuf::from("/run/user/1000/wayland-1"))
        );
        assert_eq!(
            display_socket_path(env(&[("WAYLAND_DISPLAY", "/tmp/nested/wayland-9")])),
            Some(PathBuf::from("/tmp/nested/wayland-9"))
        );
        // An inherited descriptor names no socket to ask.
        assert_eq!(
            display_socket_path(env(&[
                ("XDG_RUNTIME_DIR", "/run/user/1000"),
                ("WAYLAND_DISPLAY", "wayland-1"),
                ("WAYLAND_SOCKET", "3"),
            ])),
            None
        );
        assert_eq!(
            display_socket_path(env(&[
                ("XDG_RUNTIME_DIR", "relative"),
                ("WAYLAND_DISPLAY", "wayland-1"),
            ])),
            None
        );
    }

    #[test]
    fn the_kernel_names_the_process_serving_a_socket() {
        let directory =
            wayexpand_core::short_temp_dir().join(format!("wx-display-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let socket = directory.join("wayland-test");
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        assert_eq!(socket_server_pid(&socket), Some(std::process::id()));
        drop(listener);
        assert_eq!(socket_server_pid(&socket), None, "nobody serves it now");
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
