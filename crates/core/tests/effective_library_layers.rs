//! EffectiveLibrary against real standard layers. This is its own test
//! binary (one process) because it points XDG_CONFIG_HOME/XDG_DATA_HOME at
//! a private directory; keep a single #[test] here so nothing races it.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use wayexpand_core::{Config, EffectiveLibrary, OrganizationPolicy};

fn private_dir(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn private_file(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn the_served_library_matches_the_daemon() {
    let root = std::env::temp_dir().join(format!("wx-effective-layers-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    private_dir(&root);
    let config_home = root.join("config");
    let data_home = root.join("data");
    private_dir(&config_home);
    private_dir(&config_home.join("wayexpand"));
    private_dir(&config_home.join("wayexpand/snippets.d"));
    private_dir(&data_home);
    std::env::remove_var("WAYEXPAND_CONFIG");
    std::env::set_var("XDG_CONFIG_HOME", &config_home);
    std::env::set_var("XDG_DATA_HOME", &data_home);
    let path = wayexpand_core::default_config_path();
    assert!(path.starts_with(&config_home), "{path:?}");

    // The primary sets fcitx5_direct_commit to its default value on
    // purpose; a layer recommends the opposite.
    let primary = "[settings]\nfcitx5_direct_commit = false\n\n[[expansion]]\ntrigger = \";mine\"\nreplacement = \"mine\"\n";
    private_file(&path, primary);
    private_file(
        &config_home.join("wayexpand/snippets.d/team.toml"),
        "[settings]\nfcitx5_direct_commit = true\n\n[[expansion]]\ntrigger = \";team\"\nreplacement = \"team\"\n",
    );
    let policy = OrganizationPolicy::default();

    // Layers are served for the default library: the layer's snippet is
    // there, and the explicit default in the primary wins (WX-1228-09).
    let served = EffectiveLibrary::load_with_policy(&path, &policy).unwrap();
    assert!(served.layered);
    assert!(served.config.expansion.iter().any(|e| e.trigger == ";team"));
    assert!(!served.config.settings.fcitx5_direct_commit);

    // An editor holding the same library with an unsaved snippet change
    // resolves settings the same way, from the saved revision's text.
    let loaded = Config::load_read_only(&path).unwrap();
    let mut edited = loaded.config.clone();
    edited.expansion[0].replacement = "edited".into();
    let editing =
        EffectiveLibrary::with_primary_revision(&path, &policy, edited, &loaded.revision).unwrap();
    assert!(!editing.config.settings.fcitx5_direct_commit);
    assert!(editing
        .config
        .expansion
        .iter()
        .any(|e| e.trigger == ";team"));

    // Loading wrote nothing next to the primary file.
    let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .collect();
    assert_eq!(names.len(), 2, "{names:?}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), primary);

    // WX-1229-08: an inherited setting comes from a layer only when the
    // daemon serves the library with layers. The GUI resolves the edited
    // library's inherited compatibility mode this way.
    let compat = config_home.join("wayexpand/snippets.d/compat.toml");
    private_file(
        &compat,
        "[settings]\ncompatibility_mode = \"tracked-focus\"\n",
    );
    let inherited =
        EffectiveLibrary::with_primary(&path, &policy, Config::parse("").unwrap(), "").unwrap();
    assert_eq!(
        inherited.config.settings.compatibility_mode,
        wayexpand_core::CompatibilityMode::TrackedFocus
    );
    let provenance = inherited
        .fleet
        .as_ref()
        .and_then(|fleet| fleet.effective_settings_sources.get("compatibility_mode"))
        .unwrap();
    assert_eq!(provenance.file, "compat.toml");
    let standalone_dir = root.join("standalone");
    private_dir(&standalone_dir);
    let standalone = standalone_dir.join("expansions.toml");
    private_file(&standalone, "");
    let alone =
        EffectiveLibrary::with_primary(&standalone, &policy, Config::parse("").unwrap(), "")
            .unwrap();
    assert!(!alone.layered && alone.fleet.is_none());
    assert_eq!(
        alone.config.settings.compatibility_mode,
        wayexpand_core::CompatibilityMode::Off
    );
    std::fs::remove_file(&compat).unwrap();

    // Under WAYEXPAND_CONFIG the daemon serves that file alone, even when
    // it names the default path.
    std::env::set_var("WAYEXPAND_CONFIG", &path);
    let alone = EffectiveLibrary::load_with_policy(&path, &policy).unwrap();
    assert!(!alone.layered);
    assert!(!alone.config.expansion.iter().any(|e| e.trigger == ";team"));
    std::env::remove_var("WAYEXPAND_CONFIG");

    std::fs::remove_dir_all(&root).unwrap();
}
