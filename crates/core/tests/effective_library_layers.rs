//! EffectiveLibrary against real standard layers. This is its own test
//! binary (one process) because it points XDG_CONFIG_HOME/XDG_DATA_HOME at
//! a private directory; keep a single #[test] here so nothing races it.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use wayexpand_core::{
    merge_imported_expansions_beside_layers, Config, EffectiveLibrary, OrganizationPolicy,
};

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

    // WX-1229-04: a layer overriding a primary snippet by stable ID with a
    // new trigger. The served library reserves the layer's trigger, so an
    // import of it is a conflict while unrelated snippets are added; an
    // override that keeps the primary entry exactly is not reported.
    let id = "a6211c93-198e-4726-9785-4a82e419c465";
    let unchanged = "b7311c93-198e-4726-9785-4a82e419c466";
    let primary = format!(
        "[[expansion]]\nid = \"{id}\"\ntrigger = \";old\"\nreplacement = \"old\"\n\n\
         [[expansion]]\nid = \"{unchanged}\"\ntrigger = \";same\"\nreplacement = \"same\"\n"
    );
    private_file(&path, &primary);
    private_file(
        &config_home.join("wayexpand/snippets.d/team.toml"),
        &format!(
            "[[expansion]]\nid = \"{id}\"\ntrigger = \";new\"\nreplacement = \"from the layer\"\n\n\
             [[expansion]]\nid = \"{unchanged}\"\ntrigger = \";same\"\nreplacement = \"same\"\n"
        ),
    );
    let loaded = Config::load_read_only(&path).unwrap();
    let served = EffectiveLibrary::load_with_policy(&path, &policy).unwrap();
    assert!(served.config.expansion.iter().any(|e| e.trigger == ";new"));
    assert!(!served.config.expansion.iter().any(|e| e.trigger == ";old"));
    let reserved = served.layer_expansions(&loaded.config);
    let reserved_triggers: Vec<_> = reserved.iter().map(|e| e.trigger.as_str()).collect();
    assert_eq!(reserved_triggers, [";new"], "{reserved_triggers:?}");

    let imported = Config::parse(
        "[[expansion]]\ntrigger = \";new\"\nreplacement = \"imported\"\n\n\
         [[expansion]]\ntrigger = \";other\"\nreplacement = \"other\"\n",
    )
    .unwrap();
    let (merged, stats, added) =
        merge_imported_expansions_beside_layers(&loaded.config, &reserved, &imported);
    assert_eq!((stats.added, stats.conflicts_kept), (1, 1));
    assert_eq!(added[0].trigger, ";other");
    // The merged primary, served with its layers, still loads.
    let source = toml::to_string_pretty(&merged).unwrap();
    EffectiveLibrary::with_primary(&path, &policy, merged, &source).unwrap();

    // WX-1229-05: one scope rule for every component. The daemon and the
    // IBus engine decide with `serves_standard_layers` too, so these are
    // the libraries they serve.
    //
    // The default library reached through a symlinked directory is the
    // default library.
    let linked = root.join("linked-config");
    std::os::unix::fs::symlink(config_home.join("wayexpand"), &linked).unwrap();
    let through_link = linked.join("expansions.toml");
    assert!(wayexpand_core::serves_standard_layers(&through_link));
    assert!(
        EffectiveLibrary::load_with_policy(&through_link, &policy)
            .unwrap()
            .layered
    );
    // Any other library is served alone, even inside the same directory.
    let custom = config_home.join("wayexpand/custom.toml");
    private_file(
        &custom,
        "[[expansion]]\ntrigger = \";c\"\nreplacement = \"c\"\n",
    );
    assert!(!wayexpand_core::serves_standard_layers(&custom));
    let alone = EffectiveLibrary::load_with_policy(&custom, &policy).unwrap();
    assert!(!alone.layered && alone.fleet.is_none());
    assert!(!alone.config.expansion.iter().any(|e| e.trigger == ";team"));
    // The default library's profiles are served with the layers, like
    // their primary, so a profile edit is checked against them: a profile
    // that redefines a layer's trigger does not load.
    let profiles = config_home.join("wayexpand/profiles");
    private_dir(&profiles);
    let work = profiles.join("work.toml");
    private_file(
        &work,
        "[[expansion]]\ntrigger = \";w\"\nreplacement = \"w\"\n",
    );
    assert!(wayexpand_core::serves_standard_layers(&work));
    let served = EffectiveLibrary::load_with_policy(&work, &policy).unwrap();
    assert!(served.layered);
    assert!(served.config.expansion.iter().any(|e| e.trigger == ";same"));
    private_file(
        &work,
        "[[expansion]]\ntrigger = \";same\"\nreplacement = \"mine\"\n",
    );
    assert!(EffectiveLibrary::load_with_policy(&work, &policy).is_err());
    // A relative path from inside the configuration directory names the
    // same profile.
    let previous_directory = std::env::current_dir().unwrap();
    std::env::set_current_dir(config_home.join("wayexpand")).unwrap();
    assert!(wayexpand_core::serves_standard_layers(Path::new(
        "profiles/work.toml"
    )));
    std::env::set_current_dir(config_home.join("wayexpand/profiles")).unwrap();
    for relative in ["../profiles/work.toml", "work.toml", "./work.toml"] {
        assert!(
            wayexpand_core::serves_standard_layers(Path::new(relative)),
            "{relative}"
        );
    }
    assert!(!wayexpand_core::serves_standard_layers(Path::new(
        "applications.toml"
    )));
    std::env::set_current_dir(previous_directory).unwrap();
    // The assignment file is not a library, and a custom library's
    // profiles are served alone like it.
    assert!(!wayexpand_core::serves_standard_layers(
        &profiles.join("applications.toml")
    ));
    let other_profiles = root.join("elsewhere/profiles");
    std::fs::create_dir_all(&other_profiles).unwrap();
    assert!(!wayexpand_core::serves_standard_layers(
        &other_profiles.join("work.toml")
    ));
    // WAYEXPAND_CONFIG selects a library to serve alone, even when it names
    // the default file.
    std::env::set_var("WAYEXPAND_CONFIG", &path);
    assert!(!wayexpand_core::serves_standard_layers(&path));
    assert!(
        !EffectiveLibrary::load_with_policy(&path, &policy)
            .unwrap()
            .layered
    );
    std::env::remove_var("WAYEXPAND_CONFIG");

    std::fs::remove_dir_all(&root).unwrap();
}
