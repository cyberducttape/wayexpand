//! WX-1229D-07: profile commands keep edits made to the current library.
//! `create` saves the current library into the previously active profile
//! before activating the new one, and switching to the already-active
//! profile leaves the current library alone.

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn private_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn private_file(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn library(replacement: &str) -> String {
    format!("[[expansion]]\nid = \"3f0c1d9e-2f43-4b55-9a77-1c2d3e4f5a6b\"\ntrigger = \";sig\"\nreplacement = \"{replacement}\"\n")
}

#[test]
fn profile_commands_keep_edits_to_the_current_library() {
    let home = std::env::temp_dir().join(format!(
        "wayexpand-profile-transactions-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let config_home = home.join("config");
    let directory = config_home.join("wayexpand");
    for path in [&home, &config_home, &directory, &home.join("runtime")] {
        private_dir(path);
    }
    let primary = directory.join("expansions.toml");
    let profiles = directory.join("profiles");
    private_file(&primary, &library("first"));
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_wayexpand"))
            .args(args)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &config_home)
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_RUNTIME_DIR", home.join("runtime"))
            .env_remove("WAYEXPAND_CONFIG")
            .env_remove("WAYEXPAND_SOCKET")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let replacement_in = |path: &Path| {
        wayexpand_core::Config::load_read_only(path)
            .unwrap()
            .config
            .expansion[0]
            .replacement
            .clone()
    };

    run(&["profile", "create", "work"]);
    // An edit to the current library while `work` is active...
    private_file(&primary, &library("edited"));
    // ...survives switching to `work` again (nothing is reloaded)...
    assert!(run(&["profile", "switch", "work"]).contains("already active"));
    assert_eq!(replacement_in(&primary).as_str(), "edited");
    // ...and is saved into `work` when another profile is created.
    run(&["profile", "create", "home"]);
    assert_eq!(
        replacement_in(&profiles.join("work.toml")).as_str(),
        "edited"
    );
    let marker = wayexpand_core::read_profile_marker(&profiles.join("active"))
        .unwrap()
        .unwrap();
    assert_eq!(marker.profile.as_deref(), Some("home"));

    // A switch back checkpoints `home` and restores `work`.
    private_file(&primary, &library("home-edit"));
    run(&["profile", "switch", "work"]);
    assert_eq!(
        replacement_in(&profiles.join("home.toml")).as_str(),
        "home-edit"
    );
    assert_eq!(replacement_in(&primary).as_str(), "edited");
    fs::remove_dir_all(&home).unwrap();
}
