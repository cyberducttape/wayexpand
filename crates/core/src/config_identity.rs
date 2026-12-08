use crate::Config;
use sha2::Digest;
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::OnceLock,
};

/// Content-free, per-user identity for an effective WayExpand configuration.
/// A persistent owner-only HMAC key keeps this stable across daemon restarts
/// without exposing an unkeyed hash of private snippets in status output.
pub fn config_fingerprint(config: &Config) -> std::io::Result<String> {
    static KEY: OnceLock<Result<[u8; 32], String>> = OnceLock::new();
    let key = KEY.get_or_init(|| {
        fingerprint_key_path()
            .map_err(|error| error.to_string())
            .and_then(|path| load_or_create_key(&path).map_err(|error| error.to_string()))
    });
    let key = key.as_ref().map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("could not initialize config fingerprint key: {error}"),
        )
    })?;
    fingerprint_with_key(config, key)
}

fn fingerprint_with_key(config: &Config, key: &[u8; 32]) -> std::io::Result<String> {
    use std::fmt::Write as _;
    let serialized = serde_json::to_vec(config).map_err(std::io::Error::other)?;
    let mut inner = [0x36; 64];
    let mut outer = [0x5c; 64];
    for (index, byte) in key.iter().enumerate() {
        inner[index] ^= byte;
        outer[index] ^= byte;
    }
    let mut inner_hash = sha2::Sha256::new();
    inner_hash.update(inner);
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
    Ok(format!("sha256:{encoded}"))
}

fn fingerprint_key_path() -> std::io::Result<PathBuf> {
    let state_home = std::env::var_os("XDG_STATE_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|path| !path.is_empty())
                .map(|home| PathBuf::from(home).join(".local/state"))
        })
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "neither XDG_STATE_HOME nor HOME is available",
            )
        })?;
    Ok(state_home.join("wayexpand").join("config-fingerprint.key"))
}

fn load_or_create_key(path: &Path) -> std::io::Result<[u8; 32]> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "config fingerprint key has no parent directory",
        )
    })?;
    fs::create_dir_all(parent)?;
    let parent_metadata = fs::symlink_metadata(parent)?;
    if !parent_metadata.file_type().is_dir()
        || parent_metadata.uid() != unsafe { libc::geteuid() }
        || parent_metadata.permissions().mode() & 0o022 != 0
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "config fingerprint directory must be owned by this user and not writable by others",
        ));
    }
    match read_key(path) {
        Ok(key) => return Ok(key),
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        Err(_) => {}
    }

    let mut key = [0; 32];
    getrandom::fill(&mut key).map_err(std::io::Error::other)?;
    let mut options = fs::OpenOptions::new();
    options
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    match options.open(path) {
        Ok(mut file) => {
            if let Err(error) = file.write_all(&key).and_then(|()| file.sync_all()) {
                let _ = fs::remove_file(path);
                return Err(error);
            }
            drop(file);
            fs::File::open(parent)?.sync_all()?;
            Ok(key)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => read_key(path),
        Err(error) => Err(error),
    }
}

fn read_key(path: &Path) -> std::io::Result<[u8; 32]> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.len() != 32
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "config fingerprint key must be an owner-only regular file",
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
    use std::os::unix::fs::PermissionsExt;

    fn private_temp_dir() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "wayexpand-config-identity-{}-{}",
            std::process::id(),
            getrandom::u32().unwrap()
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
        assert!(fingerprint.starts_with("sha256:"));
        assert!(!fingerprint.contains("private one"));
        assert_eq!(fingerprint, fingerprint_with_key(&first, &key).unwrap());
        assert_ne!(fingerprint, fingerprint_with_key(&changed, &key).unwrap());
    }

    #[test]
    fn key_is_persistent_private_and_rejects_insecure_files() {
        let directory = private_temp_dir();
        let key_path = directory.join("config-fingerprint.key");
        let first = load_or_create_key(&key_path).unwrap();
        let second = load_or_create_key(&key_path).unwrap();
        assert_eq!(first, second);
        assert_eq!(
            fs::metadata(&key_path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let insecure = directory.join("insecure.key");
        fs::write(&insecure, [0u8; 32]).unwrap();
        fs::set_permissions(&insecure, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            load_or_create_key(&insecure).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );

        let link = directory.join("linked.key");
        std::os::unix::fs::symlink(&key_path, &link).unwrap();
        assert_eq!(
            load_or_create_key(&link).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        fs::remove_dir_all(directory).unwrap();
    }
}
