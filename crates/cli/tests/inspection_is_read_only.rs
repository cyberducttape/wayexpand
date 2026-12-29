//! WX-1229-03: inspection commands never write to the library they read,
//! even when its files are legacy (snippets without IDs) and would be
//! migrated by an activating load.

use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

fn private_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn private_file(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

/// Contents, inode and modification time of every file under `root`.
fn snapshot(root: &Path) -> Vec<(PathBuf, Vec<u8>, u64, i64, i64)> {
    let mut out = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(path) = pending.pop() {
        let metadata = fs::symlink_metadata(&path).unwrap();
        if metadata.is_dir() {
            pending.extend(
                fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else {
            out.push((
                path.clone(),
                fs::read(&path).unwrap(),
                metadata.ino(),
                metadata.mtime(),
                metadata.mtime_nsec(),
            ));
        }
    }
    out.sort();
    out
}

#[test]
fn list_search_validate_and_metrics_leave_a_legacy_library_unchanged() {
    let home = std::env::temp_dir().join(format!(
        "wayexpand-inspection-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let config_home = home.join("config");
    let library = config_home.join("wayexpand");
    for directory in [&home, &config_home, &library, &library.join("snippets.d")] {
        private_dir(directory);
    }
    let config = library.join("expansions.toml");
    private_file(
        &config,
        "# kept as written\n[[expansion]]\ntrigger = \";mine\"\nreplacement = \"mine\"\n",
    );
    private_file(
        &library.join("snippets.d/team.toml"),
        "[[expansion]]\ntrigger = \";team\"\nreplacement = \"team\"\n",
    );
    let before = snapshot(&library);

    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_wayexpand"))
            .args(args)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &config_home)
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_RUNTIME_DIR", home.join("runtime"))
            .env_remove("WAYEXPAND_CONFIG")
            .output()
            .expect("run wayexpand");
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
        )
    };
    let (ok, listed) = run(&["list"]);
    assert!(ok && listed.contains(";mine"), "{listed}");
    let (ok, found) = run(&["search", "mine"]);
    assert!(ok && found.contains(";mine"), "{found}");
    assert!(run(&["validate"]).0);
    assert!(run(&["validate", "--fleet"]).0);
    assert!(run(&["fleet", "status"]).0);
    run(&["metrics"]);
    run(&["doctor"]);

    assert_eq!(
        before,
        snapshot(&library),
        "an inspection command changed the library"
    );
    let _ = fs::remove_dir_all(&home);
}
