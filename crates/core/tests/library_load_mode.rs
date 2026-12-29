//! WX-1229-03: inspecting or validating a library never writes to it;
//! only activation migrates legacy snippet IDs. This is its own test binary
//! (one process) because it points XDG_CONFIG_HOME/XDG_DATA_HOME at a
//! private directory; keep a single #[test] here so nothing races it.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use wayexpand_core::{
    CandidateLayers, Config, EffectiveLibrary, FleetConfig, LibraryLoadMode, OrganizationPolicy,
};

fn private_dir(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn private_file(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// Contents, inode and modification time of every file under `roots`, so
/// a write, a replacement, a lock or a temporary file all show up.
fn snapshot(roots: &[&Path]) -> Vec<(PathBuf, Vec<u8>, u64, i64, i64)> {
    fn walk(path: &Path, out: &mut Vec<(PathBuf, Vec<u8>, u64, i64, i64)>) {
        let metadata = std::fs::symlink_metadata(path).unwrap();
        if metadata.is_dir() {
            let mut entries: Vec<_> = std::fs::read_dir(path)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            entries.sort();
            for entry in entries {
                walk(&entry, out);
            }
        } else {
            out.push((
                path.to_path_buf(),
                std::fs::read(path).unwrap(),
                metadata.ino(),
                metadata.mtime(),
                metadata.mtime_nsec(),
            ));
        }
    }
    let mut out = Vec::new();
    for root in roots {
        walk(root, &mut out);
    }
    out
}

#[test]
fn inspection_and_validation_leave_legacy_libraries_unchanged() {
    let root = std::env::temp_dir().join(format!("wx-load-mode-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    private_dir(&root);
    let config_home = root.join("config");
    let data_home = root.join("data");
    let library = config_home.join("wayexpand");
    let layers = library.join("snippets.d");
    let pack = data_home.join("wayexpand/packs/team");
    for directory in [
        &config_home,
        &library,
        &layers,
        &data_home,
        &data_home.join("wayexpand"),
        &data_home.join("wayexpand/packs"),
        &pack,
        &pack.join("snippets"),
    ] {
        private_dir(directory);
    }
    std::env::remove_var("WAYEXPAND_CONFIG");
    std::env::set_var("XDG_CONFIG_HOME", &config_home);
    std::env::set_var("XDG_DATA_HOME", &data_home);
    let path = wayexpand_core::default_config_path();
    assert!(path.starts_with(&config_home), "{path:?}");

    // Every file is legacy: no snippet has an ID.
    private_file(
        &path,
        "# my snippets\n[[expansion]]\ntrigger = \";mine\"\nreplacement = \"mine\"\n",
    );
    private_file(
        &layers.join("team.toml"),
        "# team layer\n[[expansion]]\ntrigger = \";team\"\nreplacement = \"team\"\n",
    );
    private_file(
        &pack.join("wayexpand-pack.toml"),
        "format_version = 1\nid = \"team\"\nversion = \"1\"\nname = \"Team\"\npublisher = \"P\"\n",
    );
    private_file(
        &pack.join("snippets/main.toml"),
        "[[expansion]]\ntrigger = \";pack\"\nreplacement = \"pack\"\n",
    );
    let policy = OrganizationPolicy::default();
    let before = snapshot(&[&library, &pack]);

    // Inspection: what doctor, the GUI and metrics read.
    let inspected = EffectiveLibrary::load_with_policy(&path, &policy).unwrap();
    let triggers: Vec<_> = inspected
        .config
        .expansion
        .iter()
        .map(|expansion| expansion.trigger.as_str())
        .collect();
    for trigger in [";mine", ";team", ";pack"] {
        assert!(
            triggers.contains(&trigger),
            "{trigger} missing: {triggers:?}"
        );
    }
    // In-memory IDs are deterministic across inspections.
    let again = EffectiveLibrary::load_with_policy(&path, &policy).unwrap();
    let ids = |library: &EffectiveLibrary| {
        let mut ids: Vec<_> = library
            .config
            .expansion
            .iter()
            .map(|expansion| (expansion.trigger.clone(), expansion.id.clone()))
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(ids(&inspected), ids(&again));

    // Every public read-only entry point, including an explicit Inspect
    // fleet load and a candidate validation.
    let loaded = Config::load_read_only(&path).unwrap();
    FleetConfig::load_standard_with_base_source_and_policy(
        loaded.config.clone(),
        loaded.source(),
        &policy,
        LibraryLoadMode::Inspect,
    )
    .unwrap();
    FleetConfig::load_standard_candidate(
        loaded.config.clone(),
        loaded.source(),
        &policy,
        &CandidateLayers::default(),
        LibraryLoadMode::ValidateCandidate,
    )
    .unwrap();
    // Even a caller asking a candidate validation to activate gets a
    // read-only load.
    FleetConfig::load_standard_candidate(
        loaded.config.clone(),
        loaded.source(),
        &policy,
        &CandidateLayers::default(),
        LibraryLoadMode::Activate,
    )
    .unwrap();
    let mut edited = loaded.config.clone();
    edited.expansion[0].replacement = "edited".into();
    EffectiveLibrary::with_primary_revision(&path, &policy, edited, &loaded.revision).unwrap();
    Config::validate_library_files(&path).unwrap();
    Config::validate_layer_files(&path).unwrap();
    // A failed candidate validation writes nothing either.
    let broken = Config::parse("[[expansion]]\ntrigger = \";team\"\nreplacement = \"dup\"\n")
        .map(|mut config| {
            config.expansion[0].trigger = String::new();
            config
        })
        .unwrap();
    assert!(EffectiveLibrary::with_primary(&path, &policy, broken, "").is_err());

    assert_eq!(
        before,
        snapshot(&[&library, &pack]),
        "an inspection or validation changed a file"
    );

    // Activation (the daemon, the IBus engine) persists IDs to writable
    // legacy layer files, keeping their other content.
    FleetConfig::load_standard_with_base_source_and_policy(
        loaded.config.clone(),
        loaded.source(),
        &policy,
        LibraryLoadMode::Activate,
    )
    .unwrap();
    let layer = std::fs::read_to_string(layers.join("team.toml")).unwrap();
    assert!(layer.contains("id = "), "{layer}");
    assert!(layer.contains("# team layer"), "{layer}");
    let pack_snippets = std::fs::read_to_string(pack.join("snippets/main.toml")).unwrap();
    assert!(pack_snippets.contains("id = "), "{pack_snippets}");

    // After activation, inspection reads exactly the persisted IDs.
    let activated = Config::load_read_only(layers.join("team.toml")).unwrap();
    let inspected = EffectiveLibrary::load_with_policy(&path, &policy).unwrap();
    let team_id = |config: &Config| {
        config
            .expansion
            .iter()
            .find(|expansion| expansion.trigger == ";team")
            .map(|expansion| expansion.id.clone())
            .unwrap()
    };
    assert_eq!(team_id(&activated.config), team_id(&inspected.config));

    let _ = std::fs::remove_dir_all(&root);
}
