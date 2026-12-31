//! WX-1230E-03 / WX-1230F-02: a `profile switch` process killed at each
//! step (abort: no destructor, no rollback) never leads a later profile
//! command to checkpoint one profile's library over another's.
//!
//! Debug builds only: release builds compile the crash hook out, and CI
//! also runs the tests in release mode.
#![cfg(debug_assertions)]

use std::{fs, os::unix::fs::PermissionsExt, path::Path, process::Command};

fn private_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn private_file(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn snippet(trigger: &str) -> String {
    format!("[[expansion]]\ntrigger = \"{trigger}\"\nreplacement = \"x\"\n")
}

#[test]
fn a_switch_killed_at_any_step_never_overwrites_a_profile() {
    for point in [
        "after-checkpoint",
        "after-journal",
        "activation-refused",
        "activation-uncertain",
        "after-primary",
        "after-marker",
    ] {
        let home = std::env::temp_dir().join(format!(
            "wayexpand-profile-crash-{}-{point}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let library = home.join("wayexpand");
        let profiles = library.join("profiles");
        private_dir(&home);
        private_dir(&library);
        private_dir(&profiles);
        let primary = library.join("expansions.toml");
        private_file(&primary, &snippet(";home-live"));
        private_file(&profiles.join("home.toml"), &snippet(";home-old"));
        private_file(&profiles.join("work.toml"), &snippet(";work"));
        private_file(&profiles.join("active"), "home");
        let run = |args: &[&str], crash: Option<&str>| {
            let mut command = Command::new(env!("CARGO_BIN_EXE_wayexpand"));
            command
                .args(args)
                .arg(&primary)
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", home.join("config"))
                .env("XDG_DATA_HOME", home.join("data"))
                .env("XDG_STATE_HOME", home.join("state"))
                .env("XDG_RUNTIME_DIR", home.join("runtime"))
                .env_remove("WAYEXPAND_SOCKET")
                .env_remove("WAYEXPAND_TEST_PROFILE_CRASH");
            if let Some(point) = crash {
                command.env("WAYEXPAND_TEST_PROFILE_CRASH", point);
            }
            command.output().unwrap()
        };
        let crashed = run(&["profile", "switch", "work"], Some(point));
        assert!(
            !crashed.status.success(),
            "{point}: the switch was not killed"
        );
        // The next change, whatever the crash left, keeps both libraries.
        let next = run(&["profile", "switch", "home"], None);
        let read = |path: &Path| fs::read_to_string(path).unwrap();
        assert!(
            read(&profiles.join("work.toml")).contains(";work"),
            "{point}: work was overwritten: {}",
            String::from_utf8_lossy(&next.stderr)
        );
        let home_profile = read(&profiles.join("home.toml"));
        assert!(
            home_profile.contains(";home-live") || home_profile.contains(";home-old"),
            "{point}: home holds another profile's library"
        );
        if next.status.success() {
            assert!(read(&primary).contains(";home-live"), "{point}");
            let marker = wayexpand_core::read_profile_marker(&profiles.join("active"))
                .unwrap()
                .unwrap();
            assert_eq!(marker.profile.as_deref(), Some("home"), "{point}");
        }
        fs::remove_dir_all(&home).unwrap();
    }
}
