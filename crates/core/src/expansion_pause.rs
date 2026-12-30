//! The user's expansion pause, shared by every process that matches
//! triggers (WX-1229D-01).
//!
//! On the IBus route the daemon is only a control service and the IBus
//! engine, a separate process, does the matching, so a pause kept in the
//! daemon's memory did not stop expansion. The pause is therefore a marker
//! file beside the control socket (`<socket>.paused`), in the user's private
//! runtime directory: the daemon writes or removes it when asked to pause or
//! resume and reads it at startup, and the IBus engine watches it, applies
//! it to every input context, and publishes what it applied in its status so
//! the CLI and GUI report a pause only once the engine has adopted it.
//!
//! The marker carries no content. It lives as long as the login session (the
//! runtime directory), like a pause the daemon held in memory, but survives a
//! restart of either process. Anything at the path that is not a plain file
//! counts as a pause (fail closed); resuming removes it without following it.

use std::{
    fs::OpenOptions,
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

/// The marker for the daemon reached through `socket_path`.
pub fn expansion_pause_path_for(socket_path: &Path) -> PathBuf {
    let mut name = socket_path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| "wayexpand.sock".into());
    name.push(".paused");
    socket_path.with_file_name(name)
}

/// The marker for the daemon this environment reaches (`WAYEXPAND_SOCKET`,
/// else `$XDG_RUNTIME_DIR/wayexpand.sock`); `None` without either.
pub fn expansion_pause_path() -> Option<PathBuf> {
    crate::DaemonClient::from_environment()
        .ok()
        .map(|client| expansion_pause_path_for(client.socket_path()))
}

/// Whether the marker at `path` asks for a pause. A plain file owned by this
/// user does; so does anything else found there (a symlink, a directory, a
/// file of another owner), so an unexpected object never silently resumes.
pub fn expansion_paused_at(path: &Path) -> bool {
    expansion_pause_marker_at(path).is_some()
}

/// Which pause the marker at `path` records: `None` while not paused, else
/// a token naming this particular marker (its device, inode and change
/// time), so a pause recorded after a resume never looks like the earlier
/// one. The IBus engine publishes the token it applied, and a pause or
/// resume is confirmed only against the marker it produced, never against
/// an older status that merely shows the same true or false.
pub fn expansion_pause_marker_at(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Some(format!(
            "{}:{}:{}.{:09}",
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec()
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        // Unreadable counts as paused (see `expansion_paused_at`).
        Err(_) => Some("unreadable".to_owned()),
    }
}

/// Whether the user paused expansion for this environment's daemon.
pub fn expansion_paused() -> bool {
    expansion_pause_path().is_some_and(|path| expansion_paused_at(&path))
}

/// Record (`true`) or clear (`false`) the pause at `path`. Creating never
/// follows a link and makes a private empty file; clearing removes whatever
/// is there without following it.
pub fn set_expansion_paused_at(path: &Path, paused: bool) -> io::Result<()> {
    if paused {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)
        {
            Ok(_) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                // Already paused, by this user's own private file or by an
                // unexpected object that also counts as a pause.
                Ok(())
            }
            Err(error) => Err(error),
        }
    } else {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

/// [`set_expansion_paused_at`] for this environment's daemon.
pub fn set_expansion_paused(paused: bool) -> io::Result<()> {
    let path = expansion_pause_path().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "XDG_RUNTIME_DIR or WAYEXPAND_SOCKET is required",
        )
    })?;
    set_expansion_paused_at(&path, paused)
}

/// Whether the marker is a private plain file of this user (a pause this
/// user recorded), for diagnostics; `false` when absent.
pub fn expansion_pause_marker_is_private(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| {
        metadata.file_type().is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o077 == 0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directory() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "wayexpand-pause-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&path).unwrap();
        path
    }

    #[test]
    fn the_marker_sits_beside_the_socket() {
        assert_eq!(
            expansion_pause_path_for(Path::new("/run/user/1000/wayexpand.sock")),
            Path::new("/run/user/1000/wayexpand.sock.paused")
        );
    }

    #[test]
    fn pause_and_resume_round_trip_and_never_follow_links() {
        let dir = directory();
        let marker = dir.join("wayexpand.sock.paused");
        assert!(!expansion_paused_at(&marker));
        set_expansion_paused_at(&marker, true).unwrap();
        assert!(expansion_paused_at(&marker));
        assert!(expansion_pause_marker_is_private(&marker));
        // Pausing twice is fine.
        set_expansion_paused_at(&marker, true).unwrap();
        set_expansion_paused_at(&marker, false).unwrap();
        assert!(!expansion_paused_at(&marker));
        set_expansion_paused_at(&marker, false).unwrap();

        // A symlink counts as a pause; pausing does not write through it and
        // resuming removes the link, not its target.
        let target = dir.join("target");
        std::fs::write(&target, "keep").unwrap();
        std::os::unix::fs::symlink(&target, &marker).unwrap();
        assert!(expansion_paused_at(&marker));
        assert!(!expansion_pause_marker_is_private(&marker));
        set_expansion_paused_at(&marker, true).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
        set_expansion_paused_at(&marker, false).unwrap();
        assert!(!expansion_paused_at(&marker));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn each_recorded_pause_has_its_own_marker_token() {
        let dir = directory();
        let marker = dir.join("wayexpand.sock.paused");
        assert_eq!(expansion_pause_marker_at(&marker), None);
        set_expansion_paused_at(&marker, true).unwrap();
        let first = expansion_pause_marker_at(&marker).unwrap();
        // Pausing again keeps the same marker.
        set_expansion_paused_at(&marker, true).unwrap();
        assert_eq!(expansion_pause_marker_at(&marker).as_ref(), Some(&first));
        // A resume and a new pause make a different one, even if the
        // filesystem reuses the inode.
        set_expansion_paused_at(&marker, false).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        set_expansion_paused_at(&marker, true).unwrap();
        let second = expansion_pause_marker_at(&marker).unwrap();
        assert_ne!(first, second);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
