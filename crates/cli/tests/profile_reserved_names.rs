//! WX-1229C-02: `profiles/applications.toml` is the assignment map, never a
//! profile. Profile commands refuse the name, `profile list` never shows
//! the map, and a library an older version wrote there is recovered with
//! its snippets.

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn private_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn private_file(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn the_assignment_map_is_never_a_profile() {
    let home = std::env::temp_dir().join(format!(
        "wayexpand-profile-reserved-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let config_home = home.join("config");
    let library = config_home.join("wayexpand");
    let profiles = library.join("profiles");
    for path in [
        &home,
        &config_home,
        &library,
        &profiles,
        &home.join("runtime"),
    ] {
        private_dir(path);
    }
    private_file(
        &library.join("expansions.toml"),
        "[[expansion]]\nid = \"3f0c1d9e-2f43-4b55-9a77-1c2d3e4f5a6b\"\ntrigger = \";sig\"\nreplacement = \"Home\"\n",
    );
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
    let map = profiles.join("applications.toml");

    // Refused before anything touches the file system.
    for args in [
        &["profile", "create", "applications"][..],
        &["profile", "switch", "applications"],
        &["profile", "remove", "applications"],
        &["profile", "assign-app", "org.example.app", "applications"],
    ] {
        let output = run(args);
        assert!(!output.status.success(), "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("reserved"), "{args:?}: {stderr}");
        assert!(!map.exists(), "{args:?} created the assignment map");
    }

    // A real assignment map is not listed as a profile.
    assert!(run(&["profile", "create", "work"]).status.success());
    assert!(run(&["profile", "assign-app", "org.example.app", "work"])
        .status
        .success());
    assert!(map.exists());
    let listed = run(&["profile", "list"]);
    assert!(listed.status.success());
    let stdout = String::from_utf8_lossy(&listed.stdout);
    assert!(stdout.contains("work"), "{stdout}");
    assert!(
        !stdout.lines().any(|line| line.contains("applications [")),
        "{stdout}"
    );

    // An assignment to the reserved name is rejected when loaded.
    private_file(
        &map,
        "[applications]\n\"org.example.app\" = \"applications\"\n",
    );
    assert!(!run(&["profile", "list"]).status.success());

    // A library an older version created there: reset keeps its snippets
    // and says how to restore it as a profile.
    let legacy = "[[expansion]]\nid = \"b7311c93-198e-4726-9785-4a82e419c466\"\ntrigger = \";old\"\nreplacement = \"kept\"\n";
    private_file(&map, legacy);
    let reset = run(&["profile", "reset-assignments", "--yes"]);
    assert!(
        reset.status.success(),
        "{}",
        String::from_utf8_lossy(&reset.stderr)
    );
    assert!(String::from_utf8_lossy(&reset.stdout).contains("holds snippets"));
    let backup = fs::read_dir(&profiles)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("applications.toml.broken-"))
        })
        .expect("backup kept");
    assert_eq!(fs::read_to_string(backup).unwrap(), legacy);
    assert!(run(&["profile", "list"]).status.success());
    fs::remove_dir_all(&home).unwrap();
}
