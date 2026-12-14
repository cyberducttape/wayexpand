use crate::Config;
use sha2::Digest;
use std::{
    collections::HashMap,
    ffi::CString,
    fs,
    io::{self, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

/// Content-free, per-user identity for an effective WayExpand configuration.
/// A persistent owner-only HMAC key keeps this stable across daemon restarts
/// without exposing an unkeyed hash of private snippets in status output.
pub fn config_fingerprint(config: &Config) -> io::Result<String> {
    let path = fingerprint_key_path()?;
    let key = cached_or_load_key(&path)?;
    fingerprint_with_key(config, &key)
}

fn cached_or_load_key(path: &Path) -> io::Result<[u8; 32]> {
    static KEYS: OnceLock<Mutex<HashMap<PathBuf, [u8; 32]>>> = OnceLock::new();
    let keys = KEYS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut keys = keys
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(key) = keys.get(path) {
        return Ok(*key);
    }
    // Cache successes only. A transient filesystem or permission failure must
    // be retryable on the next config reload or health assessment.
    let key = load_or_create_key(path)?;
    keys.insert(path.to_owned(), key);
    Ok(key)
}

fn fingerprint_with_key(config: &Config, key: &[u8; 32]) -> io::Result<String> {
    use std::fmt::Write as _;
    let serialized = serde_json::to_vec(config).map_err(io::Error::other)?;
    let mut inner = [0x36; 64];
    let mut outer = [0x5c; 64];
    for (index, byte) in key.iter().enumerate() {
        inner[index] ^= byte;
        outer[index] ^= byte;
    }
    let mut inner_hash = sha2::Sha256::new();
    inner_hash.update(inner);
    inner_hash.update(b"wayexpand-config-fingerprint:v1\0");
    inner_hash.update(serialized);
    let inner_digest = inner_hash.finalize();
    let mut outer_hash = sha2::Sha256::new();
    outer_hash.update(outer);
    outer_hash.update(inner_digest);
    let digest = outer_hash.finalize();
    let mut encoded = String::with_capacity(64);
    for byte in digest {
        let _ = write!(encoded, "{byte:02x}");
    }
    Ok(format!("hmac-sha256:v1:{encoded}"))
}

fn fingerprint_key_path() -> io::Result<PathBuf> {
    // This key coordinates IBus, the daemon and systemd-managed setup
    // processes. Those processes may inherit different XDG_STATE_HOME
    // values, so this security identity deliberately uses one account-stable
    // location. User data and transaction journals continue to honor XDG.
    let home = passwd_database_home().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "cannot resolve the account home for configuration identity",
        )
    })?;
    Ok(home
        .join(".local/state/wayexpand")
        .join("config-fingerprint.key"))
}

pub(crate) fn passwd_database_home() -> Option<PathBuf> {
    let uid = unsafe { libc::getuid() };
    use std::os::unix::ffi::OsStrExt;
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result = std::ptr::null_mut();
    let status = unsafe {
        libc::getpwuid_r(
            uid,
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() || entry.pw_dir.is_null() {
        return None;
    }
    let home = unsafe { std::ffi::CStr::from_ptr(entry.pw_dir) };
    let home = PathBuf::from(std::ffi::OsStr::from_bytes(home.to_bytes()));
    home.is_absolute().then_some(home)
}

fn load_or_create_key(path: &Path) -> io::Result<[u8; 32]> {
    // Separate threads in this process can race through the filesystem
    // publication path even though renameat2 protects competing processes.
    // Serialize key initialization locally, while retaining no-replace
    // publication as the cross-process arbiter.
    static KEY_CREATION_LOCK: Mutex<()> = Mutex::new(());
    let _guard = KEY_CREATION_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    load_or_create_key_locked(path)
}

fn load_or_create_key_locked(path: &Path) -> io::Result<[u8; 32]> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "config fingerprint key has no parent directory",
        )
    })?;
    fs::create_dir_all(parent)?;
    let metadata = fs::symlink_metadata(parent)?;
    let uid = unsafe { libc::getuid() };
    if !metadata.file_type().is_dir() || metadata.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "config fingerprint directory must be a real directory owned by this user",
        ));
    }
    // A previous WayExpand version may have created this application
    // directory with the normal 0755 umask. Tighten an owned directory rather
    // than making a valid user installation fail its next setup or restart.
    if metadata.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    match read_key(path, uid) {
        Ok(key) => return Ok(key),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    let mut key = [0; 32];
    getrandom::fill(&mut key).map_err(io::Error::other)?;
    let mut temporary = None;
    let mut file = None;
    for attempt in 0..32 {
        let candidate = parent.join(format!(
            ".config-fingerprint-{}-{attempt}.tmp",
            std::process::id()
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&candidate)
        {
            Ok(created) => {
                temporary = Some(candidate);
                file = Some(created);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    let temporary = temporary.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not reserve a temporary config fingerprint key file",
        )
    })?;
    let result = (|| {
        let mut file = file.expect("temporary path and file are created together");
        file.write_all(&key)?;
        file.sync_all()?;
        drop(file);
        match publish_noreplace(&temporary, path) {
            Ok(()) => {
                fs::File::open(parent)?.sync_all()?;
                Ok(key)
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => read_key(path, uid),
            Err(error) => Err(error),
        }
    })();
    if temporary.exists() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn publish_noreplace(temporary: &Path, destination: &Path) -> io::Result<()> {
    let temporary_c = CString::new(temporary.as_os_str().as_bytes()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "temporary key path contains NUL",
        )
    })?;
    let destination_c = CString::new(destination.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "key path contains NUL"))?;
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            temporary_c.as_ptr(),
            libc::AT_FDCWD,
            destination_c.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        return Ok(());
    }
    let rename_error = io::Error::last_os_error();
    if rename_error.raw_os_error() == Some(libc::EEXIST) {
        return Err(rename_error);
    }
    // Some filesystems or older kernels do not support renameat2. A hard link
    // in the same directory also publishes the already-synced inode atomically
    // without replacing a concurrently installed key.
    if matches!(
        rename_error.raw_os_error(),
        Some(libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP)
    ) {
        return match fs::hard_link(temporary, destination) {
            Ok(()) => fs::remove_file(temporary),
            Err(error) => Err(io::Error::new(
                error.kind(),
                format!(
                    "atomic fingerprint-key publication is unavailable (renameat2: {rename_error}; hard link: {error})"
                ),
            )),
        };
    }
    Err(rename_error)
}

fn read_key(path: &Path, uid: libc::uid_t) -> io::Result<[u8; 32]> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file()
        || metadata.uid() != uid
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.len() != 32
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "config fingerprint key {} must be a private 32-byte regular file owned by this user; preserve it and run `wayexpand setup --quarantine-session-settings` only for invalid session preferences",
                path.display()
            ),
        ));
    }
    let mut options = fs::OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    let mut file = options.open(path)?;
    let mut key = [0; 32];
    file.read_exact(&mut key)?;
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::PermissionsExt,
        thread,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn private_temp_dir() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "wayexpand-config-identity-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    #[test]
    fn fingerprint_is_content_free_stable_and_sensitive_to_changes() {
        let first =
            Config::parse("[[expansion]]\ntrigger = ':x'\nreplacement = 'private one'\n").unwrap();
        let changed =
            Config::parse("[[expansion]]\ntrigger = ':x'\nreplacement = 'private two'\n").unwrap();
        let key = [0x41; 32];
        let fingerprint = fingerprint_with_key(&first, &key).unwrap();
        assert!(fingerprint.starts_with("hmac-sha256:v1:"));
        assert!(!fingerprint.contains("private one"));
        assert_eq!(fingerprint, fingerprint_with_key(&first, &key).unwrap());
        assert_ne!(fingerprint, fingerprint_with_key(&changed, &key).unwrap());
    }

    #[test]
    fn fingerprint_path_is_account_stable() {
        assert_eq!(
            fingerprint_key_path().unwrap(),
            passwd_database_home()
                .unwrap()
                .join(".local/state/wayexpand/config-fingerprint.key")
        );
    }

    #[test]
    fn fingerprint_is_shared_across_processes_with_different_xdg_state_homes() {
        const HELPER: &str = "WAYEXPAND_FINGERPRINT_SUBPROCESS";
        const OUTPUT: &str = "WAYEXPAND_FINGERPRINT_OUTPUT";
        if std::env::var_os(HELPER).is_some() {
            let config = Config::parse(
                    "[[expansion]]\nid = '94957691-e191-4ca2-9a37-40fcb823223c'\ntrigger = ':x'\nreplacement = 'private'\n",
            )
            .unwrap();
            let output = std::env::var_os(OUTPUT).expect("parent provides output path");
            fs::write(output, config_fingerprint(&config).unwrap()).unwrap();
            return;
        }
        let directory = private_temp_dir();
        let run = |state: &str, output_path: &Path| {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "config_identity::tests::fingerprint_is_shared_across_processes_with_different_xdg_state_homes",
                    "--nocapture",
                ])
                .env(HELPER, "1")
                .env(OUTPUT, output_path)
                .env("XDG_STATE_HOME", state)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "fingerprint subprocess failed: stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
            fs::read_to_string(output_path).unwrap_or_else(|error| {
                panic!(
                    "subprocess did not publish its fingerprint: {error}; stdout={:?}",
                    String::from_utf8_lossy(&output.stdout)
                )
            })
        };
        assert_eq!(
            run(
                "/tmp/wayexpand-xdg-systemd",
                &directory.join("systemd-fingerprint")
            ),
            run(
                "/tmp/wayexpand-xdg-ibus",
                &directory.join("ibus-fingerprint")
            )
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn key_publication_is_atomic_private_stable_and_concurrent() {
        let directory = private_temp_dir();
        let path = directory.join("config-fingerprint.key");
        let mut workers = Vec::new();
        for _ in 0..8 {
            let path = path.clone();
            workers.push(thread::spawn(move || load_or_create_key(&path).unwrap()));
        }
        let keys = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>();
        assert!(keys.iter().all(|key| key == &keys[0]));
        let metadata = fs::symlink_metadata(&path).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert_eq!(metadata.len(), 32);
        assert_eq!(load_or_create_key(&path).unwrap(), keys[0]);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn interrupted_temporary_key_does_not_become_visible() {
        let directory = private_temp_dir();
        fs::write(
            directory.join(".config-fingerprint-interrupted.tmp"),
            [1, 2, 3],
        )
        .unwrap();
        let path = directory.join("config-fingerprint.key");
        assert_eq!(load_or_create_key(&path).unwrap().len(), 32);
        assert_eq!(fs::metadata(&path).unwrap().len(), 32);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn temporary_key_errors_are_retried_and_broad_owned_directory_is_fixed() {
        let base = private_temp_dir();
        let parent = base.join("wayexpand");
        fs::create_dir(&parent).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).unwrap();
        let path = parent.join("config-fingerprint.key");
        let first = load_or_create_key(&path).unwrap();
        assert_eq!(
            fs::metadata(&parent).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(load_or_create_key(&path).unwrap(), first);

        let blocked_parent = base.join("not-a-directory");
        fs::write(&blocked_parent, b"block").unwrap();
        let blocked_path = blocked_parent.join("config-fingerprint.key");
        assert!(load_or_create_key(&blocked_path).is_err());
        fs::remove_file(&blocked_parent).unwrap();
        fs::create_dir(&blocked_parent).unwrap();
        fs::set_permissions(&blocked_parent, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(load_or_create_key(&blocked_path).unwrap().len(), 32);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn invalid_or_symlink_key_is_rejected_without_replacing_it() {
        let directory = private_temp_dir();
        let invalid = directory.join("invalid.key");
        fs::write(&invalid, [1, 2, 3]).unwrap();
        fs::set_permissions(&invalid, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(load_or_create_key(&invalid).is_err());
        assert_eq!(fs::metadata(&invalid).unwrap().len(), 3);

        let valid = directory.join("valid.key");
        load_or_create_key(&valid).unwrap();
        let link = directory.join("linked.key");
        std::os::unix::fs::symlink(&valid, &link).unwrap();
        assert!(load_or_create_key(&link).is_err());
        fs::remove_dir_all(directory).unwrap();
    }
}
