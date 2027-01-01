//! The user's expansion pause, shared by every process that matches
//! triggers (WX-1229D-01).
//!
//! On the IBus route the daemon is only a control service and the IBus
//! engine, a separate process, does the matching, so a pause kept in the
//! daemon's memory did not stop expansion. The pause is therefore a small
//! state file beside the control socket (`<socket>.paused`), in the user's
//! private runtime directory. Every pause and every resume is an operation
//! with its own revision (WX-1230-03): the file records the desired state,
//! the revision that set it, and an instance identifier chosen when the file
//! was created, so a revision is never reused even if the file is deleted
//! and created again. Processes that match triggers publish the operation
//! they have applied, and a requester confirms its own operation, never
//! whichever state happens to be current: after pause, resume and pause by
//! three clients, the first client's pause is superseded, not acknowledged
//! by the third one's.
//!
//! Writers serialize on `<socket>.paused.lock` (`flock`) and replace the
//! file atomically (`rename`), so readers see either the old or the new
//! state. The file lives as long as the login session (the runtime
//! directory), like a pause the daemon held in memory, but survives a
//! restart of either process. Anything at the path that is not a valid
//! private state file of this user counts as a pause with no operation to
//! confirm (fail closed); the next pause or resume replaces it without
//! following it.

use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const HEADER: &str = "wayexpand-pause 1";
/// Larger than any valid state file; a bigger one is not read.
const MAX_STATE_BYTES: u64 = 256;
/// How long a writer waits for another writer's lock. Writers hold it only
/// to read, write and rename a few bytes.
const LOCK_TIMEOUT: Duration = Duration::from_secs(2);

/// One recorded pause or resume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpansionPauseState {
    /// Chosen at random when the state file was created.
    pub instance: String,
    /// Increases with every pause and every resume, repeated ones included.
    pub revision: u64,
    pub paused: bool,
}

impl ExpansionPauseState {
    /// The identity of this operation, as matching processes publish the
    /// operation they applied: `<instance>:<revision>`.
    pub fn token(&self) -> String {
        format!("{}:{}", self.instance, self.revision)
    }
}

/// What the state file says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpansionPauseReading {
    /// No pause or resume was ever recorded: not paused.
    Absent,
    State(ExpansionPauseState),
    /// Unreadable, malformed, not a plain file, or not private to this
    /// user: counts as paused (fail closed), with no operation to confirm.
    Unknown,
}

impl ExpansionPauseReading {
    pub fn paused(&self) -> bool {
        match self {
            Self::Absent => false,
            Self::State(state) => state.paused,
            Self::Unknown => true,
        }
    }

    /// The operation in effect, when there is one.
    pub fn token(&self) -> Option<String> {
        match self {
            Self::State(state) => Some(state.token()),
            Self::Absent | Self::Unknown => None,
        }
    }
}

/// The state file for the daemon reached through `socket_path`.
pub fn expansion_pause_path_for(socket_path: &Path) -> PathBuf {
    let mut name = socket_path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_else(|| "wayexpand.sock".into());
    name.push(".paused");
    socket_path.with_file_name(name)
}

/// The state file for the daemon this environment reaches
/// (`WAYEXPAND_SOCKET`, else `$XDG_RUNTIME_DIR/wayexpand.sock`); `None`
/// without either.
pub fn expansion_pause_path() -> Option<PathBuf> {
    crate::DaemonClient::from_environment()
        .ok()
        .map(|client| expansion_pause_path_for(client.socket_path()))
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

/// Read the state file at `path`. Never follows a link.
pub fn read_expansion_pause_at(path: &Path) -> ExpansionPauseReading {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return ExpansionPauseReading::Absent
        }
        Err(_) => return ExpansionPauseReading::Unknown,
    };
    let private = file.metadata().is_ok_and(|metadata| {
        metadata.file_type().is_file()
            && metadata.uid() == euid()
            && metadata.mode() & 0o077 == 0
            && metadata.len() <= MAX_STATE_BYTES
    });
    if !private {
        return ExpansionPauseReading::Unknown;
    }
    let mut text = String::new();
    if file
        .take(MAX_STATE_BYTES + 1)
        .read_to_string(&mut text)
        .is_err()
    {
        return ExpansionPauseReading::Unknown;
    }
    parse_state(&text).map_or(ExpansionPauseReading::Unknown, ExpansionPauseReading::State)
}

fn parse_state(text: &str) -> Option<ExpansionPauseState> {
    let mut lines = text.strip_suffix('\n')?.split('\n');
    if lines.next()? != HEADER {
        return None;
    }
    let instance = lines.next()?.strip_prefix("instance=")?;
    let revision = lines.next()?.strip_prefix("revision=")?;
    let paused = match lines.next()?.strip_prefix("paused=")? {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    if lines.next().is_some()
        || instance.len() != 32
        || !instance
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        || revision.is_empty()
        || !revision.bytes().all(|byte| byte.is_ascii_digit())
        || revision.starts_with('0')
    {
        return None;
    }
    Some(ExpansionPauseState {
        instance: instance.to_owned(),
        revision: revision.parse().ok()?,
        paused,
    })
}

fn render_state(state: &ExpansionPauseState) -> String {
    format!(
        "{HEADER}\ninstance={}\nrevision={}\npaused={}\n",
        state.instance,
        state.revision,
        u8::from(state.paused)
    )
}

fn random_hex(bytes: usize) -> io::Result<String> {
    let mut buffer = vec![0_u8; bytes];
    File::open("/dev/urandom")?.read_exact(&mut buffer)?;
    Ok(buffer.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Whether the user paused expansion at `path` (an unreadable or unexpected
/// file counts as paused).
pub fn expansion_paused_at(path: &Path) -> bool {
    read_expansion_pause_at(path).paused()
}

/// Whether the user paused expansion for this environment's daemon.
pub fn expansion_paused() -> bool {
    expansion_pause_path().is_some_and(|path| expansion_paused_at(&path))
}

/// The writers' lock, held while it lives.
struct WriterLock(File);

impl WriterLock {
    fn acquire(path: &Path, timeout: Duration) -> io::Result<Self> {
        use std::os::fd::AsRawFd;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(with_suffix(path, ".lock"))?;
        let metadata = file.metadata()?;
        if !metadata.file_type().is_file() || metadata.uid() != euid() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the pause lock is not a private file of this user",
            ));
        }
        let deadline = Instant::now() + timeout;
        loop {
            // SAFETY: flock on a descriptor this function owns.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(Self(file));
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EWOULDBLOCK) {
                return Err(error);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "another pause or resume held the pause lock",
                ));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for WriterLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // An flock belongs to the open file description. A process spawned
        // by another thread while the lock is held keeps a copy of it until
        // it execs, so closing this descriptor alone could leave the lock
        // held. LOCK_UN releases it for every copy.
        // SAFETY: flock on a descriptor this lock owns.
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// Record a pause (`true`) or resume (`false`) at `path` as a new operation
/// and return it. Repeating the current state is still a new operation, so
/// its requester can confirm it. A missing or invalid file starts a new
/// instance. Never follows a link: the file is replaced by `rename`.
pub fn record_expansion_pause_at(path: &Path, paused: bool) -> io::Result<ExpansionPauseState> {
    record_expansion_pause_within(path, paused, LOCK_TIMEOUT)
}

/// [`record_expansion_pause_at`], waiting at most `timeout` for another
/// writer; past it nothing is recorded and the error is `TimedOut`, so a
/// caller with a deadline never records an operation its requester has
/// already given up on (WX-1230B-07).
pub fn record_expansion_pause_within(
    path: &Path,
    paused: bool,
    timeout: Duration,
) -> io::Result<ExpansionPauseState> {
    let _lock = WriterLock::acquire(path, timeout)?;
    let next = match read_expansion_pause_at(path) {
        ExpansionPauseReading::State(current) if current.revision < u64::MAX => {
            ExpansionPauseState {
                instance: current.instance,
                revision: current.revision + 1,
                paused,
            }
        }
        _ => ExpansionPauseState {
            instance: random_hex(16)?,
            revision: 1,
            paused,
        },
    };
    let temporary = with_suffix(
        path,
        &format!(".{}.{}.tmp", std::process::id(), random_hex(4)?),
    );
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temporary)
        .and_then(|mut file| file.write_all(render_state(&next).as_bytes()))
        .and_then(|()| std::fs::rename(&temporary, path));
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(next)
}

/// [`record_expansion_pause_at`] for this environment's daemon.
pub fn record_expansion_pause(paused: bool) -> io::Result<ExpansionPauseState> {
    let path = expansion_pause_path().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "XDG_RUNTIME_DIR or WAYEXPAND_SOCKET is required",
        )
    })?;
    record_expansion_pause_at(&path, paused)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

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
    fn the_state_sits_beside_the_socket() {
        assert_eq!(
            expansion_pause_path_for(Path::new("/run/user/1000/wayexpand.sock")),
            Path::new("/run/user/1000/wayexpand.sock.paused")
        );
    }

    #[test]
    fn every_pause_and_resume_is_its_own_operation() {
        let dir = directory();
        let path = dir.join("wayexpand.sock.paused");
        assert_eq!(
            read_expansion_pause_at(&path),
            ExpansionPauseReading::Absent
        );
        assert!(!expansion_paused_at(&path));
        let first = record_expansion_pause_at(&path, true).unwrap();
        assert_eq!((first.revision, first.paused), (1, true));
        assert_eq!(
            read_expansion_pause_at(&path),
            ExpansionPauseReading::State(first.clone())
        );
        // A repeated pause is a new operation of the same instance.
        let again = record_expansion_pause_at(&path, true).unwrap();
        assert_eq!(again.instance, first.instance);
        assert_eq!((again.revision, again.paused), (2, true));
        // pause -> resume -> pause: each its own token.
        let resume = record_expansion_pause_at(&path, false).unwrap();
        let pause = record_expansion_pause_at(&path, true).unwrap();
        assert!(!resume.paused && pause.paused);
        let tokens = [first.token(), again.token(), resume.token(), pause.token()];
        for (index, token) in tokens.iter().enumerate() {
            assert!(!tokens[index + 1..].contains(token), "{tokens:?}");
        }
        assert_eq!(read_expansion_pause_at(&path).token(), Some(pause.token()));
        // Private, and nothing but the lock is left beside it.
        let metadata = std::fs::symlink_metadata(&path).unwrap();
        assert_eq!(metadata.mode() & 0o777, 0o600);
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["wayexpand.sock.paused", "wayexpand.sock.paused.lock"]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A deleted and recreated file starts a new instance, so its revision
    /// 1 is never the token of an older operation.
    #[test]
    fn a_recreated_state_never_reuses_a_token() {
        let dir = directory();
        let path = dir.join("wayexpand.sock.paused");
        let old = record_expansion_pause_at(&path, true).unwrap();
        std::fs::remove_file(&path).unwrap();
        let new = record_expansion_pause_at(&path, true).unwrap();
        assert_eq!(new.revision, 1);
        assert_ne!(old.token(), new.token());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Anything unexpected counts as paused with no operation to confirm,
    /// and the next pause or resume replaces it without following it.
    #[test]
    fn unexpected_state_fails_closed_and_is_replaced_safely() {
        let dir = directory();
        let path = dir.join("wayexpand.sock.paused");
        let instance = "0123456789abcdef0123456789abcdef";
        for text in [
            String::new(),
            "paused\n".into(),
            "wayexpand-pause 1\ninstance=00\nrevision=1\npaused=0\n".into(),
            format!("wayexpand-pause 1\ninstance={instance}\nrevision=0\npaused=0\n"),
            format!("wayexpand-pause 1\ninstance={instance}\nrevision=01\npaused=0\n"),
            format!("wayexpand-pause 1\ninstance={instance}\nrevision=1\npaused=2\n"),
            format!("wayexpand-pause 1\ninstance={instance}\nrevision=1\npaused=0\nx\n"),
            format!("wayexpand-pause 1\ninstance={instance}\nrevision=1\npaused=0"),
            format!("wayexpand-pause 2\ninstance={instance}\nrevision=1\npaused=0\n"),
        ] {
            std::fs::write(&path, &text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(
                read_expansion_pause_at(&path),
                ExpansionPauseReading::Unknown,
                "{text:?}"
            );
            assert!(expansion_paused_at(&path));
        }
        // Valid content another user could have written counts as unknown.
        let valid = format!("wayexpand-pause 1\ninstance={instance}\nrevision=7\npaused=0\n");
        std::fs::write(&path, valid).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o620)).unwrap();
        assert_eq!(
            read_expansion_pause_at(&path),
            ExpansionPauseReading::Unknown
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            read_expansion_pause_at(&path).token(),
            Some(format!("{instance}:7"))
        );
        assert!(!expansion_paused_at(&path));
        std::fs::remove_file(&path).unwrap();

        // A symlink counts as paused; recording replaces the link, not its
        // target.
        let target = dir.join("target");
        std::fs::write(&target, "keep").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert_eq!(
            read_expansion_pause_at(&path),
            ExpansionPauseReading::Unknown
        );
        let resumed = record_expansion_pause_at(&path, false).unwrap();
        assert_eq!(resumed.revision, 1);
        assert!(!expansion_paused_at(&path));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
        assert!(!std::fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());

        // A directory cannot be replaced: the operation is refused, and it
        // still counts as paused.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("inside"), "").unwrap();
        assert!(record_expansion_pause_at(&path, false).is_err());
        assert!(expansion_paused_at(&path));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A copy of the lock's descriptor, as a process being spawned holds
    /// until it execs, does not keep the lock held once its owner is done.
    #[test]
    fn a_finished_writer_releases_the_lock_despite_a_copied_descriptor() {
        let dir = directory();
        let path = dir.join("wayexpand.sock.paused");
        let lock = WriterLock::acquire(&path, Duration::ZERO).unwrap();
        let copy = lock.0.try_clone().unwrap();
        assert!(WriterLock::acquire(&path, Duration::ZERO).is_err());
        drop(lock);
        assert!(WriterLock::acquire(&path, Duration::ZERO).is_ok());
        drop(copy);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Concurrent writers each get their own operation: no revision is
    /// handed out twice and none is lost. The wait is far longer than
    /// `LOCK_TIMEOUT`, since a slow machine can need more than that to get
    /// through all 80 operations; the timeout is not what this tests.
    #[test]
    fn concurrent_writers_get_distinct_revisions() {
        let dir = directory();
        let path = dir.join("wayexpand.sock.paused");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|index| {
                let path = path.clone();
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    (0..10)
                        .map(|_| {
                            record_expansion_pause_within(
                                &path,
                                index % 2 == 0,
                                Duration::from_secs(60),
                            )
                            .unwrap()
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut revisions: Vec<u64> = handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .map(|state| state.revision)
            .collect();
        revisions.sort_unstable();
        assert_eq!(revisions, (1..=80).collect::<Vec<_>>());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
