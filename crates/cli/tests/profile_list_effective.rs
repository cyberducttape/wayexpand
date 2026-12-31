//! WX-1230E-08: `profile list` calls a profile valid only when `profile
//! switch` would accept it: judged with the snippet layers the daemon and
//! the IBus engine merge on top (here an installed pack), not only the
//! profile file and `snippets.d`.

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
fn list_and_switch_agree_on_a_profile_that_conflicts_with_a_pack() {
    let home = std::env::temp_dir().join(format!(
        "wayexpand-profile-list-effective-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let config_home = home.join("config");
    let data_home = home.join("data");
    let library = config_home.join("wayexpand");
    let profiles = library.join("profiles");
    let pack = data_home.join("wayexpand/packs/team");
    for path in [
        &home,
        &config_home,
        &library,
        &profiles,
        &home.join("runtime"),
        &data_home,
        &data_home.join("wayexpand"),
        &data_home.join("wayexpand/packs"),
        &pack,
        &pack.join("snippets"),
    ] {
        private_dir(path);
    }
    private_file(
        &pack.join("wayexpand-pack.toml"),
        "format_version = 1\nid = \"t\"\nversion = \"1\"\nname = \"T\"\npublisher = \"P\"\n",
    );
    private_file(
        &pack.join("snippets/main.toml"),
        "[[expansion]]\ntrigger = \";;team\"\nreplacement = \"from the team pack\"\n",
    );
    let primary = library.join("expansions.toml");
    private_file(
        &primary,
        "[[expansion]]\ntrigger = \";home\"\nreplacement = \"Home\"\n",
    );
    // Valid on its own, but its trigger is the pack's: the served library
    // would not load with it.
    private_file(
        &profiles.join("clash.toml"),
        "[[expansion]]\ntrigger = \";;team\"\nreplacement = \"mine\"\n",
    );
    private_file(
        &profiles.join("fine.toml"),
        "[[expansion]]\ntrigger = \";fine\"\nreplacement = \"Fine\"\n",
    );
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_wayexpand"))
            .args(args)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &config_home)
            .env("XDG_DATA_HOME", &data_home)
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_RUNTIME_DIR", home.join("runtime"))
            .env_remove("WAYEXPAND_CONFIG")
            .env_remove("WAYEXPAND_SOCKET")
            .output()
            .unwrap()
    };
    let listed = run(&["profile", "list"]);
    assert!(listed.status.success());
    let listed = String::from_utf8_lossy(&listed.stdout);
    assert!(
        listed.contains("  clash [invalid: conflicts with the other snippet layers]"),
        "{listed}"
    );
    assert!(listed.contains("  fine [valid]"), "{listed}");
    // `switch` agrees with what `list` said.
    assert!(!run(&["profile", "switch", "clash"]).status.success());
    let switched = run(&["profile", "switch", "fine"]);
    assert!(
        switched.status.success(),
        "{}",
        String::from_utf8_lossy(&switched.stderr)
    );
    fs::remove_dir_all(&home).unwrap();
}
