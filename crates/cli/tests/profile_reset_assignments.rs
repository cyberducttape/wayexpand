//! WX-1229B-06: a broken profile assignment file blocks the commands that
//! load it, and `profile reset-assignments` recovers without loading it.

use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn a_broken_assignment_file_can_be_recovered_from_the_cli() {
    let home = std::env::temp_dir().join(format!(
        "wayexpand-profile-reset-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let config_home = home.join("config");
    let directory = config_home.join("wayexpand");
    let profiles = directory.join("profiles");
    for path in [&home, &config_home, &directory, &profiles] {
        fs::create_dir_all(path).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::create_dir_all(home.join("runtime")).unwrap();
    fs::set_permissions(home.join("runtime"), fs::Permissions::from_mode(0o700)).unwrap();
    let config = directory.join("expansions.toml");
    fs::write(
        &config,
        "[[expansion]]\nid = \"3f0c1d9e-2f43-4b55-9a77-1c2d3e4f5a6b\"\ntrigger = \";sig\"\nreplacement = \"Home\"\n",
    )
    .unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
    let assignments = profiles.join("applications.toml");
    let broken = "[applications\nnot toml";
    fs::write(&assignments, broken).unwrap();
    fs::set_permissions(&assignments, fs::Permissions::from_mode(0o600)).unwrap();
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

    // The commands that load the file fail, and say how to get out.
    let listed = run(&["profile", "list"]);
    assert!(!listed.status.success());
    let stderr = String::from_utf8_lossy(&listed.stderr);
    assert!(stderr.contains("profile reset-assignments"), "{stderr}");
    // The owner's own terminal gets the parse detail to fix it by hand.
    assert!(
        stderr.contains("profile assignments are invalid:"),
        "{stderr}"
    );

    // Without a terminal, resetting needs --yes; nothing changes meanwhile.
    let refused = run(&["profile", "reset-assignments"]);
    assert!(!refused.status.success());
    assert_eq!(fs::read_to_string(&assignments).unwrap(), broken);

    let reset = run(&["profile", "reset-assignments", "--yes"]);
    assert!(
        reset.status.success(),
        "{}",
        String::from_utf8_lossy(&reset.stderr)
    );
    assert!(!assignments.exists());
    let kept: Vec<_> = fs::read_dir(&profiles)
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with("applications.toml.broken-"))
        .collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(fs::read_to_string(profiles.join(&kept[0])).unwrap(), broken);

    // Management works again.
    assert!(run(&["profile", "list"]).status.success());
    assert!(run(&["profile", "create", "work"]).status.success());
    let assigned = run(&["profile", "assign-app", "org.example.app", "work"]);
    assert!(
        assigned.status.success(),
        "{}",
        String::from_utf8_lossy(&assigned.stderr)
    );
    fs::remove_dir_all(&home).unwrap();
}
