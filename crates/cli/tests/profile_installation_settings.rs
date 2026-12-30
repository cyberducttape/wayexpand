//! WX-1229C-05: `profile switch` keeps the installation settings that
//! `wayexpand setup` wrote to the primary library. A profile written before
//! IBus terminal support was set up brings its snippets, not its old
//! `ibus_terminal_preedit = false`.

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
fn switching_profiles_keeps_the_installation_settings() {
    let home = std::env::temp_dir().join(format!(
        "wayexpand-profile-installation-{}-{}",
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
    let primary = library.join("expansions.toml");
    private_file(
        &primary,
        "[settings]\nibus_terminal_preedit = true\n\n[[expansion]]\nid = \"3f0c1d9e-2f43-4b55-9a77-1c2d3e4f5a6b\"\ntrigger = \";sig\"\nreplacement = \"Home\"\n",
    );
    private_file(
        &profiles.join("old.toml"),
        "[settings]\nibus_terminal_preedit = false\nmax_buffer_chars = 96\n\n[[expansion]]\nid = \"7a1c2d3e-4f5a-4b6c-8d9e-0f1a2b3c4d5e\"\ntrigger = \";old\"\nreplacement = \"Old\"\n",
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
    let switched = run(&["profile", "switch", "old"]);
    assert!(
        switched.status.success(),
        "{}",
        String::from_utf8_lossy(&switched.stderr)
    );
    let active = fs::read_to_string(&primary).unwrap();
    assert!(active.contains("ibus_terminal_preedit = true"), "{active}");
    assert!(
        !active.contains("ibus_terminal_preedit = false"),
        "{active}"
    );
    assert!(active.contains("max_buffer_chars = 96"), "{active}");
    assert!(active.contains(";old"), "{active}");
    fs::remove_dir_all(&home).unwrap();
}
