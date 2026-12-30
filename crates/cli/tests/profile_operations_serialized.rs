//! WX-1229C-03: every profile operation checks and writes under one hold on
//! the profiles directory, so `assign-app` cannot commit an assignment to a
//! profile `remove` is deleting, two creates cannot both write, and two
//! switches cannot interleave. Proven deterministically: while this test
//! holds the lock, each operation waits, gives up (after its bounded wait)
//! and changes nothing; once released, the same operations succeed.

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn private_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn profile_operations_wait_for_the_profiles_directory() {
    let home = std::env::temp_dir().join(format!(
        "wayexpand-profile-serialized-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let config_home = home.join("config");
    let library = config_home.join("wayexpand");
    let profiles = library.join("profiles");
    for path in [&home, &config_home, &library, &home.join("runtime")] {
        private_dir(path);
    }
    let primary = library.join("expansions.toml");
    fs::write(
        &primary,
        "[[expansion]]\nid = \"3f0c1d9e-2f43-4b55-9a77-1c2d3e4f5a6b\"\ntrigger = \";sig\"\nreplacement = \"Home\"\n",
    )
    .unwrap();
    fs::set_permissions(&primary, fs::Permissions::from_mode(0o600)).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_wayexpand"))
            .args(args)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &config_home)
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_RUNTIME_DIR", home.join("runtime"))
            .env_remove("WAYEXPAND_CONFIG")
            .env_remove("WAYEXPAND_SOCKET")
            .output()
            .unwrap()
    };
    assert!(run(&["profile", "create", "work"]).status.success());
    assert!(run(&["profile", "create", "home"]).status.success());
    let snapshot = || {
        let mut entries: Vec<(String, Vec<u8>)> = fs::read_dir(&profiles)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| !entry.file_name().to_string_lossy().ends_with(".lock"))
            .map(|entry| {
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    fs::read(entry.path()).unwrap(),
                )
            })
            .collect();
        entries.sort();
        (entries, fs::read(&primary).unwrap())
    };

    let held = wayexpand_core::ProfileDirectoryLock::acquire(&profiles).unwrap();
    let before = snapshot();
    for args in [
        &["profile", "assign-app", "org.example.app", "work"][..],
        &["profile", "unassign-app", "org.example.app"],
        &["profile", "remove", "work"],
        &["profile", "create", "third"],
        &["profile", "switch", "work"],
    ] {
        let output = run(args);
        assert!(!output.status.success(), "{args:?} ran while held");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("another profile operation is in progress"),
            "{args:?}: {stderr}"
        );
        assert_eq!(snapshot(), before, "{args:?} changed something while held");
    }
    drop(held);

    // Released: assign, then remove is refused because of the assignment
    // it now sees under the same hold.
    assert!(run(&["profile", "assign-app", "org.example.app", "work"])
        .status
        .success());
    let removed = run(&["profile", "remove", "work"]);
    assert!(!removed.status.success());
    assert!(profiles.join("work.toml").exists());
    assert!(run(&["profile", "switch", "work"]).status.success());
    fs::remove_dir_all(&home).unwrap();
}
