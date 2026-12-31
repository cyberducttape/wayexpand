//! WX-1230E-08: `profile list` calls a profile valid only when `profile
//! switch` would accept it: judged with the snippet layers the daemon and
//! the IBus engine merge on top (here an installed pack), not only the
//! profile file and `snippets.d`.

use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
    process::Command,
};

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
    // WX-1231G-06: the same list as schema-versioned JSON, with the
    // state and its detail apart.
    let json = run(&["profile", "list", "--json"]);
    assert!(json.status.success());
    let json: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(json["schema"], 1);
    assert_eq!(json["owned"], true);
    let rows = json["profiles"].as_array().unwrap();
    let clash = rows.iter().find(|row| row["name"] == "clash").unwrap();
    assert_eq!(clash["state"], "invalid");
    assert_eq!(clash["detail"], "conflicts with the other snippet layers");
    let fine = rows.iter().find(|row| row["name"] == "fine").unwrap();
    assert_eq!(fine["state"], "valid");
    assert!(fine["detail"].is_null());
    // WX-1230F-06: a linked profile is invalid; an unreadable primary makes
    // the others unknown, never valid; and list changes nothing.
    std::os::unix::fs::symlink(profiles.join("fine.toml"), profiles.join("linked.toml")).unwrap();
    let good_primary = fs::read(&primary).unwrap();
    private_file(&primary, "not valid = [toml");
    let snapshot = |dir: &Path| {
        let mut entries: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| {
                let path = entry.unwrap().path();
                let meta = fs::symlink_metadata(&path).unwrap();
                (path.clone(), meta.len(), meta.mode(), fs::read(&path).ok())
            })
            .collect();
        entries.sort();
        entries
    };
    let before = (snapshot(&library), snapshot(&profiles));
    let listed = run(&["profile", "list"]);
    assert!(listed.status.success());
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    assert!(
        listed.contains("  fine [unknown: the primary library could not be read"),
        "{listed}"
    );
    assert!(
        listed.contains("  linked [invalid: not a regular file of this user]"),
        "{listed}"
    );
    assert!(!listed.contains("[valid]"), "{listed}");
    assert_eq!((snapshot(&library), snapshot(&profiles)), before);
    assert!(!run(&["profile", "switch", "linked"]).status.success());
    fs::remove_file(profiles.join("linked.toml")).unwrap();
    fs::write(&primary, good_primary).unwrap();

    // `switch` agrees with what `list` said.
    assert!(!run(&["profile", "switch", "clash"]).status.success());
    let switched = run(&["profile", "switch", "fine"]);
    assert!(
        switched.status.success(),
        "{}",
        String::from_utf8_lossy(&switched.stderr)
    );
    // The active profile is judged as the others, by what a switch would
    // accept; a served library that does not load is noted once.
    let listed = run(&["profile", "list"]);
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    assert!(listed.contains("* fine [valid]"), "{listed}");
    private_file(
        &primary,
        "[[expansion]]\ntrigger = \";;team\"\nreplacement = \"mine\"\n",
    );
    private_file(
        &profiles.join("calm.toml"),
        "[[expansion]]\ntrigger = \";calm\"\nreplacement = \"Calm\"\n",
    );
    let listed = run(&["profile", "list"]);
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    assert!(listed.contains("* fine [valid]"), "{listed}");
    // The primary's own clash: the note names the way out, not `clash`
    // (accepted by a switch, but failing the same way).
    assert!(
        listed.contains("note: the served library does not load with the other snippet layers"),
        "{listed}"
    );
    assert!(
        listed.contains("of the profiles listed as valid, a switch to calm"),
        "{listed}"
    );
    // WX-1231G-03: `clash` fails as the primary does, so a switch may
    // leave for it; but an application assigned to it would pause, so the
    // assignment is refused. `calm` loads and is assigned.
    let assigned = run(&["profile", "assign-app", "org.example.App", "clash"]);
    assert!(!assigned.status.success());
    assert!(
        String::from_utf8_lossy(&assigned.stderr).contains("the application would pause"),
        "{}",
        String::from_utf8_lossy(&assigned.stderr)
    );
    assert!(!profiles.join("applications.toml").exists());
    let assigned = run(&["profile", "assign-app", "org.example.App", "calm"]);
    assert!(
        assigned.status.success(),
        "{}",
        String::from_utf8_lossy(&assigned.stderr)
    );
    assert!(run(&["profile", "unassign-app", "org.example.App"])
        .status
        .success());
    // With no profile active a switch would not save the library first.
    let marker = profiles.join("active");
    let active_name = fs::read(&marker).unwrap();
    fs::remove_file(&marker).unwrap();
    let listed = run(&["profile", "list"]);
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    assert!(
        listed.contains(
            "no profile is active, so a switch first saves the current library as a profile"
        ),
        "{listed}"
    );
    fs::write(&marker, active_name).unwrap();
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
    // Two packs defining one trigger: every profile alike, with the note.
    private_file(
        &primary,
        "[[expansion]]\ntrigger = \";fine\"\nreplacement = \"Fine\"\n",
    );
    let second = data_home.join("wayexpand/packs/other");
    private_dir(&second);
    private_dir(&second.join("snippets"));
    private_file(
        &second.join("wayexpand-pack.toml"),
        "format_version = 1\nid = \"o\"\nversion = \"1\"\nname = \"O\"\npublisher = \"P\"\n",
    );
    private_file(
        &second.join("snippets/main.toml"),
        "[[expansion]]\ntrigger = \";;team\"\nreplacement = \"from the other pack\"\n",
    );
    private_file(
        &profiles.join("other.toml"),
        "[[expansion]]\ntrigger = \";other\"\nreplacement = \"Other\"\n",
    );
    let listed = run(&["profile", "list"]);
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    assert!(listed.contains("* fine [valid]"), "{listed}");
    assert!(
        listed.contains("note: the served library does not load with the other snippet layers"),
        "{listed}"
    );
    assert!(
        listed.contains("no profile listed as valid would load with them either"),
        "{listed}"
    );
    assert!(listed.contains("  other [valid]"), "{listed}");
    fs::remove_dir_all(&home).unwrap();
}
