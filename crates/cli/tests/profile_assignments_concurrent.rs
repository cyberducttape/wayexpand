//! WX-1229-09: concurrent `wayexpand profile assign-app` runs (the GUI runs
//! the same command) never lose an assignment.

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

fn private_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn parallel_assignments_are_all_kept() {
    let home = std::env::temp_dir().join(format!(
        "wayexpand-profile-race-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let config_home = home.join("config");
    let library = config_home.join("wayexpand");
    for directory in [&home, &config_home, &library] {
        private_dir(directory);
    }
    let config = library.join("expansions.toml");
    fs::write(
        &config,
        "[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Home\"\n",
    )
    .unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
    let command = |args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_wayexpand"));
        command
            .args(args)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &config_home)
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_RUNTIME_DIR", home.join("runtime"))
            .env_remove("WAYEXPAND_CONFIG")
            // An exported socket would send these reloads to a live daemon.
            .env_remove("WAYEXPAND_SOCKET");
        command
    };
    let created = command(&["profile", "create", "work"]).output().unwrap();
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );

    let apps: Vec<String> = (0..8)
        .map(|index| format!("org.example.app{index}"))
        .collect();
    let children: Vec<_> = apps
        .iter()
        .map(|app| {
            command(&["profile", "assign-app", app, "work"])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in children {
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let saved = fs::read_to_string(library.join("profiles/applications.toml")).unwrap();
    for app in &apps {
        assert!(saved.contains(app.as_str()), "{app} lost:\n{saved}");
    }
    let leftovers: Vec<_> = fs::read_dir(library.join("profiles"))
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with(".applications-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    let _ = fs::remove_dir_all(&home);
}
