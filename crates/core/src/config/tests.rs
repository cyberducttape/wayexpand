use super::storage::{parent_mode_is_secure, root_managed_parent_owner_allowed};
use super::*;
use std::os::unix::fs::PermissionsExt;

#[test]
fn safe_summary_does_not_echo_trigger_contents() {
    let error = ConfigError::DuplicateTrigger {
        trigger: "secret-trigger".into(),
        first: 1,
        second: 2,
    };
    let summary = error.safe_summary();
    assert!(summary.contains("1"));
    assert!(summary.contains("2"));
    assert!(!summary.contains("secret-trigger"));
}

#[test]
fn template_analysis_budget_rejects_generation_independent_of_expansion_order() {
    const EXPANSIONS: usize = 251;
    const VARIABLES_PER_EXPANSION: usize = 1_000;
    let replacement = "{{env:TOKEN}}".repeat(VARIABLES_PER_EXPANSION);
    let mut source = String::with_capacity(EXPANSIONS * (replacement.len() + 160));
    source.push_str("[settings]\ntemplate_env = [\"TOKEN\"]\n\n");
    for index in 0..EXPANSIONS {
        source.push_str(&format!(
            "[[expansion]]\nid = \"00000000-0000-4000-8000-{index:012x}\"\ntrigger = \";item{index}\"\nreplacement = {replacement:?}\nenabled = false\n\n"
        ));
    }
    let mut config: Config = toml::from_str(&source).unwrap();
    let first_error = config
        .validate_snapshot()
        .err()
        .expect("budget is exceeded");
    assert!(
        matches!(first_error, ConfigError::TemplateAnalysisLimit),
        "expected the template-analysis resource limit"
    );

    config.expansion.reverse();
    let reordered_error = config
        .validate_snapshot()
        .err()
        .expect("reordered budget is exceeded");
    assert!(
        matches!(reordered_error, ConfigError::TemplateAnalysisLimit),
        "reordering must reach the same template-analysis resource limit"
    );
    assert!(
        first_error.safe_summary() == reordered_error.safe_summary(),
        "the resource-limit diagnostic should be stable when entries are reordered"
    );
}

#[test]
fn safe_summary_does_not_echo_untrusted_parent_path() {
    let error = ConfigError::InsecureParentOwner {
        path: "/home/user/private/secret-configs".into(),
        uid: 1234,
    };
    let summary = error.safe_summary();
    // Neither the path nor the owner's uid: summaries are logged, and
    // `doctor` prints the uid beside the path itself.
    assert!(summary.contains("parent directory owner is not trusted"));
    assert!(!summary.contains("1234"));
    assert!(!summary.contains("secret-configs"));
}

#[test]
fn root_owned_world_writable_parent_mode_is_not_trusted() {
    // Ownership cannot make a directory safe when its mode grants write
    // access to group/other users; this is the regression behind the
    // parent-directory validation fix.
    assert!(!parent_mode_is_secure(0o0777));
    assert!(parent_mode_is_secure(0o1777));
    assert!(parent_mode_is_secure(0o0755));
}

#[test]
fn root_managed_configuration_requires_root_owned_parents() {
    assert!(root_managed_parent_owner_allowed(0));
    assert!(!root_managed_parent_owner_allowed(1000));
}

#[test]
fn unrelated_config_edit_preserves_explicit_default_settings_for_fleet_merge() {
    use crate::{CompatibilityMode, FleetConfig, OrganizationPolicy};
    use std::time::{SystemTime, UNIX_EPOCH};

    let root = std::env::temp_dir().join(format!(
        "wayexpand-config-preserve-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = root.join("config.toml");
    let source = r#"
[settings]
compatibility_mode = "off"
allow_clipboard = false

[[expansion]]
id = "c7a21bf3-4860-4985-b4e2-841b245d4a12"
trigger = ";hello"
replacement = "Hello"
enabled = true
"#;
    Config::save_atomic_text(&path, source).unwrap();
    let loaded = Config::load_versioned(&path).unwrap();
    let mut updated = loaded.config.clone();
    updated.expansion[0].enabled = false;

    updated
        .save_preserving_source_if_revision_matches(&path, &loaded.revision)
        .unwrap();

    let reloaded = Config::load_versioned(&path).unwrap();
    assert!(reloaded.source().contains("compatibility_mode = \"off\""));
    assert!(reloaded.source().contains("allow_clipboard = false"));
    let fleet = FleetConfig::load_standard_with_base_source_and_policy(
        reloaded.config.clone(),
        reloaded.source(),
        &OrganizationPolicy::default(),
        crate::LibraryLoadMode::Inspect,
    )
    .unwrap();
    assert_eq!(
        fleet.config.settings.compatibility_mode,
        CompatibilityMode::Off
    );
    assert!(!fleet.config.settings.allow_clipboard);
    assert!(!fleet.config.expansion[0].enabled);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn shared_mutation_api_distinguishes_explicit_default_from_inheritance() {
    use crate::{ConfigMutation, SettingKey};
    use std::time::{SystemTime, UNIX_EPOCH};

    let root = std::env::temp_dir().join(format!(
        "wayexpand-config-mutation-presence-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = root.join("config.toml");
    Config::save_atomic_text(&path, "# source comment\n").unwrap();

    let loaded = Config::load_versioned(&path).unwrap();
    Config::apply_mutation_if_revision_matches(
        &path,
        &loaded.revision,
        ConfigMutation::SetSetting {
            key: SettingKey::CompatibilityMode,
            value: toml::Value::String("off".into()),
        },
    )
    .unwrap();
    let explicit = Config::load_versioned(&path).unwrap();
    assert!(explicit.source().contains("compatibility_mode = \"off\""));
    assert!(explicit.source().contains("# source comment"));

    Config::apply_mutation_if_revision_matches(
        &path,
        &explicit.revision,
        ConfigMutation::InheritSetting {
            key: SettingKey::CompatibilityMode,
        },
    )
    .unwrap();
    let inherited = Config::load_versioned(&path).unwrap();
    assert!(!inherited.source().contains("compatibility_mode"));
    assert!(inherited.source().contains("# source comment"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn format_preserving_edit_normalizes_inline_settings_when_mutated() {
    use crate::CompatibilityMode;
    use std::time::{SystemTime, UNIX_EPOCH};

    let root = std::env::temp_dir().join(format!(
        "wayexpand-config-inline-settings-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = root.join("config.toml");
    let source = r#"settings = { compatibility_mode = "off", allow_clipboard = false }

[[expansion]]
id = "c7a21bf3-4860-4985-b4e2-841b245d4a12"
trigger = ";hello"
replacement = "Hello"
"#;
    Config::save_atomic_text(&path, source).unwrap();
    let loaded = Config::load_versioned(&path).unwrap();
    let mut updated = loaded.config.clone();
    updated.settings.compatibility_mode = CompatibilityMode::TrackedFocus;

    updated
        .save_preserving_source_if_revision_matches(&path, &loaded.revision)
        .unwrap();

    let reloaded = Config::load_versioned(&path).unwrap();
    assert_eq!(
        reloaded.config.settings.compatibility_mode,
        CompatibilityMode::TrackedFocus
    );
    assert!(!reloaded.config.settings.allow_clipboard);
    assert!(reloaded.source().contains("allow_clipboard = false"));
    assert!(reloaded
        .source()
        .contains("compatibility_mode = \"tracked-focus\""));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn format_preserving_expansion_edit_keeps_snippet_comments_and_decor() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let root = std::env::temp_dir().join(format!(
        "wayexpand-config-expansion-comments-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = root.join("config.toml");
    let source = r#"# Customer production procedures: review before editing.
[[expansion]]
id = "c7a21bf3-4860-4985-b4e2-841b245d4a12"
# Keep this trigger documented for the support team.
trigger = ";hello"
replacement = "Hello"
enabled = true # Disable only during the maintenance window.

# This second snippet has environment-specific operational notes.
[[expansion]]
id = "bcdb2ea8-90a2-4706-a66f-8c3b8183a7e4"
trigger = ";restartdb"
replacement = "systemctl restart customer-db"
enabled = true
"#;
    Config::save_atomic_text(&path, source).unwrap();
    let loaded = Config::load_versioned(&path).unwrap();
    let mut updated = loaded.config.clone();
    updated.expansion[0].enabled = false;

    updated
        .save_preserving_source_if_revision_matches(&path, &loaded.revision)
        .unwrap();

    let reloaded = Config::load_versioned(&path).unwrap();
    assert!(!reloaded.config.expansion[0].enabled);
    assert_eq!(reloaded.config.expansion[1].trigger, ";restartdb");
    for comment in [
        "Customer production procedures: review before editing.",
        "Keep this trigger documented for the support team.",
        "Disable only during the maintenance window.",
        "second snippet has environment-specific operational notes.",
    ] {
        assert!(
            reloaded.source().contains(comment),
            "missing comment: {comment}"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn generic_config_save_requires_admin_for_root_owned_target() {
    assert!(root_owned_target_requires_admin(0, 1000));
    assert!(!root_owned_target_requires_admin(0, 0));
    assert!(!root_owned_target_requires_admin(1000, 1000));
    assert!(!root_owned_target_requires_admin(1001, 1000));
}

#[test]
fn root_owned_config_below_user_owned_directory_is_rejected() {
    let uid = rustix::process::geteuid().as_raw();
    let parent = std::env::temp_dir().join(format!(
        "wayexpand-root-config-parent-{}-{}",
        std::process::id(),
        EXPANSION_ID_FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&parent).unwrap();
    if uid != 0 {
        assert!(matches!(
            validate_root_managed_parent_chain(&parent.join("expansions.toml")),
            Err(ConfigError::InsecureParentOwner { uid: owner, .. }) if owner == uid
        ));
    }
    fs::remove_dir(parent).unwrap();
}

#[test]
fn propagate_case_uppercase_variant_colliding_with_another_trigger_is_rejected() {
    // `:sig` with propagate_case generates the matcher variant `:SIG`,
    // which collides with the second expansion's literal `:SIG`
    // trigger even though neither configured `trigger` string is a
    // literal duplicate of the other.
    let error = Config::parse(
        r#"
        [[expansion]]
        trigger = ":sig"
        replacement = "regards"
        propagate_case = true

        [[expansion]]
        trigger = ":SIG"
        replacement = "something else"
        "#,
    )
    .unwrap_err();
    assert!(matches!(error, ConfigError::DuplicateTrigger { .. }));
}

#[test]
fn propagate_case_capitalized_variant_colliding_with_another_trigger_is_rejected() {
    // `:sig` with propagate_case also generates `:Sig` (capitalized).
    let error = Config::parse(
        r#"
        [[expansion]]
        trigger = ":sig"
        replacement = "regards"
        propagate_case = true

        [[expansion]]
        trigger = ":Sig"
        replacement = "something else"
        "#,
    )
    .unwrap_err();
    assert!(matches!(error, ConfigError::DuplicateTrigger { .. }));
}

#[test]
fn propagate_case_without_collision_is_accepted() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":sig"
        replacement = "regards"
        propagate_case = true

        [[expansion]]
        trigger = ":unrelated"
        replacement = "something else"
        "#,
    )
    .unwrap();
    assert_eq!(config.expansion.len(), 2);
}

#[test]
fn save_atomic_replaces_a_valid_configuration_and_keeps_private_mode() {
    let path =
        std::env::temp_dir().join(format!("wayexpand-config-save-{}.toml", std::process::id()));
    fs::write(
        &path,
        "[[expansion]]\ntrigger = \":x\"\nreplacement = \"old\"\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut config = Config::load(&path).unwrap();
    config.expansion[0].replacement = "new".into();
    config.save_atomic(&path).unwrap();
    let reloaded = Config::load(&path).unwrap();
    assert_eq!(reloaded.expansion[0].replacement, "new");
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    remove_with_lock(&path);
}

/// Saving leaves `.<name>.wayexpand.lock` beside the file; remove both so
/// test runs do not litter the temporary directory.
fn remove_with_lock(path: &std::path::Path) {
    let _ = fs::remove_file(path);
    if let Some(name) = path.file_name() {
        let _ = fs::remove_file(
            path.with_file_name(format!(".{}.wayexpand.lock", name.to_string_lossy())),
        );
    }
}

#[test]
fn versioned_load_uses_one_source_snapshot_and_rejects_stale_save() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-config-revision-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let source =
        "# retained source snapshot\n[[expansion]]\ntrigger = \":x\"\nreplacement = \"old\"\n";
    fs::write(&path, source).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

    let loaded = Config::load_versioned(&path).unwrap();
    assert_ne!(loaded.source(), source);
    assert!(loaded.source().contains("id = "));
    let reloaded = Config::load_versioned(&path).unwrap();
    assert_eq!(
        loaded.config.expansion[0].id,
        reloaded.config.expansion[0].id
    );
    let mut stale_candidate = loaded.config.clone();
    stale_candidate.expansion[0].replacement = "stale edit".into();

    let mut external = loaded.config.clone();
    external.expansion[0].replacement = "external edit".into();
    external.save_atomic(&path).unwrap();
    let error = stale_candidate
        .save_atomic_if_revision_matches(&path, &loaded.revision)
        .unwrap_err();
    assert!(matches!(error, ConfigError::RevisionConflict));
    assert_eq!(
        Config::load(&path).unwrap().expansion[0].replacement,
        "external edit"
    );

    let filename = path.file_name().unwrap().to_string_lossy();
    let lock_path = path.with_file_name(format!(".{filename}.wayexpand.lock"));
    fs::remove_file(path).unwrap();
    fs::remove_file(lock_path).unwrap();
}

#[test]
fn source_revision_check_detects_edits_without_reparsing_them() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-config-source-revision-{}-{}.toml",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::write(
        &path,
        "[[expansion]]\nid = '00000000-0000-4000-8000-000000000001'\ntrigger = ':x'\nreplacement = 'old'\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

    let loaded = Config::load_versioned(&path).unwrap();
    assert!(Config::source_matches_revision(&path, &loaded.revision).unwrap());

    fs::write(&path, "this is malformed TOML = [\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(!Config::source_matches_revision(&path, &loaded.revision).unwrap());
    fs::remove_file(path).unwrap();
}

#[test]
fn conditional_save_reports_reintroduced_legacy_content_as_conflict() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-config-legacy-conflict-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let legacy = "[[expansion]]\ntrigger = \":x\"\nreplacement = \"old\"\n";
    fs::write(&path, legacy).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let loaded = Config::load_versioned(&path).unwrap();

    // Another tool writes legacy (ID-less) content back.
    fs::write(&path, legacy).unwrap();
    let started = std::time::Instant::now();
    let error = loaded
        .config
        .save_atomic_if_revision_matches(&path, &loaded.revision)
        .unwrap_err();
    assert!(matches!(error, ConfigError::RevisionConflict), "{error:?}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "the save must not wait on its own lock"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), legacy);
    remove_with_lock(&path);
}

#[test]
fn legacy_config_in_unwritable_directory_loads_with_in_memory_ids() {
    if rustix::process::geteuid().is_root() {
        return; // root bypasses directory permissions
    }
    let directory = std::env::temp_dir().join(format!(
        "wayexpand-config-readonly-legacy-{}",
        std::process::id()
    ));
    let _ = fs::set_permissions(&directory, fs::Permissions::from_mode(0o700));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir(&directory).unwrap();
    let path = directory.join("expansions.toml");
    let legacy = "[[expansion]]\ntrigger = \":x\"\nreplacement = \"old\"\n";
    fs::write(&path, legacy).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o500)).unwrap();

    let loaded = Config::load_versioned(&path);
    let reloaded = Config::load_versioned(&path);

    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let loaded = loaded.unwrap();
    let reloaded = reloaded.unwrap();
    assert_eq!(loaded.config.expansion[0].trigger, ":x");
    assert!(!loaded.config.expansion[0].id.is_empty());
    assert_eq!(
        loaded.config.expansion[0].id,
        reloaded.config.expansion[0].id
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), legacy);
    fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn legacy_id_migration_only_adds_ids_and_preserves_source_semantics() {
    let directory = std::env::temp_dir().join(format!(
        "wayexpand-config-legacy-preserve-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.join("expansions.toml");
    let original = "[settings]\ncompatibility_mode = \"off\"\nallow_clipboard = false\n\n# My production troubleshooting command\n[[expansion]]\ntrigger = \";health\"\nreplacement = \"systemctl --failed\"\n";
    fs::write(&path, original).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

    let loaded = Config::load_versioned(&path).unwrap();
    let migrated = fs::read_to_string(&path).unwrap();

    assert!(migrated.contains("compatibility_mode = \"off\""));
    assert!(migrated.contains("allow_clipboard = false"));
    assert!(migrated.contains("# My production troubleshooting command"));
    assert!(migrated.contains("trigger = \";health\""));
    assert!(migrated.contains("replacement = \"systemctl --failed\""));
    assert!(migrated.contains(&format!("id = \"{}\"", loaded.config.expansion[0].id)));
    assert!(!migrated.contains("max_buffer_chars"));
    assert!(!migrated.contains("raw_capture_fallback_enabled"));
    assert_eq!(loaded.source(), migrated);

    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn concurrent_legacy_loaders_converge_on_persisted_ids() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-config-concurrent-legacy-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let filename = path.file_name().unwrap().to_string_lossy().into_owned();
    let lock_path = path.with_file_name(format!(".{filename}.wayexpand.lock"));
    let _ = fs::remove_file(&lock_path);
    fs::write(
        &path,
        "[[expansion]]\ntrigger = \":first\"\nreplacement = \"one\"\n\
         [[expansion]]\ntrigger = \":second\"\nreplacement = \"two\"\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

    let barrier = Arc::new(std::sync::Barrier::new(2));
    let first_path = path.clone();
    let first_barrier = barrier.clone();
    let first = std::thread::spawn(move || {
        first_barrier.wait();
        Config::load_versioned(first_path).unwrap()
    });
    let second_path = path.clone();
    let second_barrier = barrier;
    let second = std::thread::spawn(move || {
        second_barrier.wait();
        Config::load_versioned(second_path).unwrap()
    });

    let first_ids: Vec<_> = first
        .join()
        .unwrap()
        .config
        .expansion
        .into_iter()
        .map(|expansion| expansion.id)
        .collect();
    let second_ids: Vec<_> = second
        .join()
        .unwrap()
        .config
        .expansion
        .into_iter()
        .map(|expansion| expansion.id)
        .collect();
    assert_eq!(first_ids, second_ids);
    assert!(first_ids.iter().all(|id| is_uuid(id)));

    let persisted = Config::load_versioned(&path).unwrap();
    let persisted_ids: Vec<_> = persisted
        .config
        .expansion
        .into_iter()
        .map(|expansion| expansion.id)
        .collect();
    assert_eq!(first_ids, persisted_ids);

    fs::remove_file(path).unwrap();
    fs::remove_file(lock_path).unwrap();
}

#[test]
fn concurrent_conditional_writers_allow_only_one_revision_winner() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-config-concurrent-revision-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let initial =
        Config::parse("[[expansion]]\ntrigger = \":x\"\nreplacement = \"initial\"\n").unwrap();
    initial.save_atomic(&path).unwrap();
    let loaded = Config::load_versioned(&path).unwrap();
    let barrier = Arc::new(std::sync::Barrier::new(2));

    let mut first = loaded.config.clone();
    first.expansion[0].replacement = "first writer".into();
    let first_barrier = barrier.clone();
    let first_path = path.clone();
    let first_revision = loaded.revision.clone();
    let first = std::thread::spawn(move || {
        first_barrier.wait();
        first
            .save_atomic_if_revision_matches(first_path, &first_revision)
            .is_ok()
    });

    let mut second = loaded.config;
    second.expansion[0].replacement = "second writer".into();
    let second_barrier = barrier;
    let second_path = path.clone();
    let second_revision = loaded.revision;
    let second = std::thread::spawn(move || {
        second_barrier.wait();
        second
            .save_atomic_if_revision_matches(second_path, &second_revision)
            .is_ok()
    });

    assert_ne!(first.join().unwrap(), second.join().unwrap());
    let saved = Config::load(&path).unwrap();
    assert!(matches!(
        saved.expansion[0].replacement.as_str(),
        "first writer" | "second writer"
    ));
    let filename = path.file_name().unwrap().to_string_lossy();
    let lock_path = path.with_file_name(format!(".{filename}.wayexpand.lock"));
    fs::remove_file(path).unwrap();
    fs::remove_file(lock_path).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn stable_config_lock_serializes_writers_across_atomic_inode_replacement() {
    use std::{
        os::unix::fs::MetadataExt,
        sync::mpsc,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    let path = std::env::temp_dir().join(format!(
        "wayexpand-config-lock-replacement-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    Config::parse("[[expansion]]\ntrigger = ':x'\nreplacement = 'initial'\n")
        .unwrap()
        .save_atomic(&path)
        .unwrap();

    let filename = path.file_name().unwrap().to_string_lossy();
    let lock_path = path.with_file_name(format!(".{filename}.wayexpand.lock"));
    let lock_inode = fs::metadata(&lock_path).unwrap().ino();
    let target_inode = fs::metadata(&path).unwrap().ino();
    let held_lock = storage::ConfigWriteLock::acquire(&path).unwrap();

    // Model the lock holder committing a write. This deliberately calls the
    // low-level atomic replacement while retaining the lock, so the target
    // inode changes before the competing writer opens the configuration. A
    // lock attached to the replaceable target inode would not block it.
    Config::save_atomic_serialized(
        &path,
        b"[[expansion]]\ntrigger = ':x'\nreplacement = 'lock holder'\n",
    )
    .unwrap();
    assert_ne!(fs::metadata(&path).unwrap().ino(), target_inode);
    assert_eq!(fs::metadata(&lock_path).unwrap().ino(), lock_inode);

    let (attempted_tx, attempted_rx) = mpsc::channel();
    let (saved_tx, saved_rx) = mpsc::channel();
    let competing_path = path.clone();
    let competing_writer = std::thread::spawn(move || {
        attempted_tx.send(()).unwrap();
        let result = Config::save_atomic_text(
            &competing_path,
            "[[expansion]]\ntrigger = ':x'\nreplacement = 'competing writer'\n",
        );
        saved_tx.send(result.is_ok()).unwrap();
    });
    attempted_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(
        saved_rx.recv_timeout(Duration::from_millis(150)).is_err(),
        "the competing writer must wait on the lock surviving target replacement"
    );

    drop(held_lock);
    assert!(saved_rx.recv_timeout(Duration::from_secs(2)).unwrap());
    competing_writer.join().unwrap();
    assert_eq!(fs::metadata(&lock_path).unwrap().ino(), lock_inode);
    assert_eq!(
        Config::load(&path).unwrap().expansion[0].replacement,
        "competing writer"
    );

    fs::remove_file(path).unwrap();
    fs::remove_file(lock_path).unwrap();
}

#[test]
fn pre_category_config_without_new_fields_still_parses() {
    // A config written before `category`/`app_filter` existed: neither
    // field is present. `#[serde(default)]` must keep this loadable
    // indefinitely -- an old config file must never fail to parse just
    // because the schema grew new optional fields.
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":legacy"
        replacement = "still works"
        description = "written before category/app_filter existed"
        tags = ["old"]
        match_mode = "immediate"
        enabled = true
        "#,
    )
    .unwrap();
    let expansion = &config.expansion[0];
    assert_eq!(expansion.trigger, ":legacy");
    assert_eq!(expansion.category, "");
    assert!(expansion.app_filter.is_empty());
    assert!(is_uuid(&expansion.id));
}

#[test]
fn keystroke_limit_defaults_validates_and_is_omitted_at_its_default() {
    let config = Config::parse("").unwrap();
    assert_eq!(
        config.settings.keystroke_max_chars,
        DEFAULT_KEYSTROKE_MAX_CHARS
    );
    assert!(!toml::to_string(&config)
        .unwrap()
        .contains("keystroke_max_chars"));

    let config = Config::parse("[settings]\nkeystroke_max_chars = 1000\n").unwrap();
    assert_eq!(config.settings.keystroke_max_chars, 1000);
    assert!(toml::to_string(&config)
        .unwrap()
        .contains("keystroke_max_chars = 1000"));

    for value in [0, MAX_KEYSTROKE_MAX_CHARS + 1] {
        let error =
            Config::parse(&format!("[settings]\nkeystroke_max_chars = {value}\n")).unwrap_err();
        assert!(matches!(error, ConfigError::InvalidKeystrokeLimit { .. }));
        assert!(error.safe_summary().contains("keystroke_max_chars"));
    }
}

#[test]
fn generated_expansion_ids_are_unique_and_round_trip() {
    let config = Config::parse(
        "[[expansion]]\ntrigger=':one'\nreplacement='one'\n[[expansion]]\ntrigger=':two'\nreplacement='two'\n",
    )
    .unwrap();
    let first = config.expansion[0].id.clone();
    let second = config.expansion[1].id.clone();
    assert!(is_uuid(&first));
    assert_ne!(first, second);

    let encoded = toml::to_string(&config).unwrap();
    let decoded = Config::parse(&encoded).unwrap();
    assert_eq!(decoded.expansion[0].id, first);
    assert_eq!(decoded.expansion[1].id, second);
}

#[test]
fn expansion_ids_must_be_valid_and_unique() {
    let invalid =
        Config::parse("[[expansion]]\nid='not-a-uuid'\ntrigger=':one'\nreplacement='one'\n")
            .unwrap_err();
    assert!(matches!(
        invalid,
        ConfigError::InvalidExpansionId { index: 0 }
    ));

    let repeated = "[[expansion]]\nid='00000000-0000-4000-8000-000000000001'\ntrigger=':one'\nreplacement='one'\n[[expansion]]\nid='00000000-0000-4000-8000-000000000001'\ntrigger=':two'\nreplacement='two'\n";
    assert!(matches!(
        Config::parse(repeated),
        Err(ConfigError::DuplicateExpansionId {
            first: 0,
            second: 1
        })
    ));
}

#[test]
fn app_filter_rejects_empty_entries_and_excess_count() {
    let empty_entry = Config::parse(
        "[[expansion]]\ntrigger = \":x\"\nreplacement = \"y\"\napp_filter = [\"\"]\n",
    );
    assert!(matches!(
        empty_entry,
        Err(ConfigError::InvalidAppFilter { index: 0 })
    ));

    let too_many = format!(
        "[[expansion]]\ntrigger = \":x\"\nreplacement = \"y\"\napp_filter = [{}]\n",
        (0..MAX_APP_FILTERS + 1)
            .map(|n| format!("\"app{n}\""))
            .collect::<Vec<_>>()
            .join(", ")
    );
    assert!(matches!(
        Config::parse(&too_many),
        Err(ConfigError::InvalidAppFilter { index: 0 })
    ));
}

#[test]
fn app_filter_operators_and_safe_mode_are_explicit() {
    let exact = Config::parse(
        "[[expansion]]\ntrigger = ':x'\nreplacement = 'y'\napp_filter = ['app_id_exact:org.example.Editor']\n",
    )
    .unwrap();
    assert_eq!(
        exact.expansion[0].app_filter[0],
        "app_id_exact:org.example.Editor"
    );

    let weak = Config::parse(
        "[organization]\nsafe_mode = true\n[[expansion]]\ntrigger = ':x'\nreplacement = 'y'\napp_filter = ['app_id_glob:*editor*']\n",
    );
    assert!(matches!(
        weak,
        Err(ConfigError::InvalidAppFilter { index: 0 })
    ));

    let override_config = Config::parse(
        "[organization]\nsafe_mode = true\nallow_weak_app_filters = true\n[[expansion]]\ntrigger = ':x'\nreplacement = 'y'\napp_filter = ['title_contains:editor']\n",
    );
    assert!(override_config.is_ok());
}

#[test]
fn executable_path_filters_are_exact_and_reject_unsafe_paths() {
    let parsed = AppFilter::parse("process_executable_exact:/usr/bin/Konsole").unwrap();
    assert_eq!(
        parsed,
        AppFilter::ProcessExecutableExact("/usr/bin/Konsole".into())
    );
    for invalid in [
        "process_executable_exact:relative/program",
        "process_executable_exact:/usr/bin/../bin/konsole",
        "process_executable_exact:/usr/bin/./konsole",
        "app_id_exact:process-executable:/usr/bin/konsole",
    ] {
        assert!(AppFilter::parse(invalid).is_none(), "{invalid}");
    }
}

#[test]
fn process_name_filters_are_explicit_lower_assurance_and_bounded() {
    assert_eq!(
        AppFilter::parse("process_name_exact:Konsole"),
        Some(AppFilter::ProcessNameExact("konsole".into()))
    );
    assert!(AppFilter::ProcessNameExact("konsole".into()).is_weak());
    for invalid in [
        "process_name_exact:",
        "process_name_exact:konsole/ssh",
        "process_name_exact:konsole terminal",
        "process_name_exact:konsole\nbad",
        "process_name_exact:konsole😀",
        "process_name_exact:1234567890123456",
        "app_id_exact:process-name:konsole",
    ] {
        assert!(AppFilter::parse(invalid).is_none(), "{invalid:?}");
    }
}

#[test]
fn safe_mode_applies_weak_identity_policy_to_global_capture_scopes() {
    let terminal_name = Config::parse(
        "[organization]\nsafe_mode = true\n[settings]\nterminal_apps = ['process_name_exact:konsole']\n",
    );
    assert!(matches!(
        terminal_name,
        Err(ConfigError::InvalidTerminalApp { index: 0, .. })
    ));

    let raw_capture_glob = Config::parse(
        "[organization]\nsafe_mode = true\n[settings]\nraw_capture_apps = ['app_id_glob:org.example.*']\n",
    );
    assert!(matches!(
        raw_capture_glob,
        Err(ConfigError::InvalidRawCaptureApp { index: 0, .. })
    ));

    let explicitly_permitted = Config::parse(
        "[organization]\nsafe_mode = true\nallow_weak_app_filters = true\n[settings]\nterminal_apps = ['process_name_exact:konsole']\nraw_capture_apps = ['app_id_glob:org.example.*']\n",
    );
    assert!(explicitly_permitted.is_ok());

    let mut externally_managed =
        Config::parse("[settings]\nterminal_apps = ['process_name_exact:konsole']\n").unwrap();
    let administrator_policy = OrganizationPolicy {
        safe_mode: true,
        ..OrganizationPolicy::default()
    };
    assert!(matches!(
        externally_managed.apply_administrator_policy(&administrator_policy),
        Err(ConfigError::InvalidTerminalApp { index: 0, .. })
    ));
}

#[test]
fn organization_policy_can_require_absolute_command_paths() {
    let error = Config::parse(
        r#"
        [organization]
        safe_mode = true
        require_absolute_commands = true

        [[expansion]]
        trigger = ":git"
        replacement = ""
        command = { program = "git", args = ["status"] }
        "#,
    )
    .unwrap_err();
    assert!(matches!(
        error,
        ConfigError::InvalidCommand { index: 0, .. }
    ));

    let config = Config::parse(
        r#"
        [organization]
        safe_mode = true
        require_absolute_commands = true

        [[expansion]]
        trigger = ":git"
        replacement = ""
        command = { program = "/usr/bin/git", args = ["status"] }
        "#,
    )
    .unwrap();
    assert_eq!(
        config.expansion[0].command.as_ref().unwrap().program,
        "/usr/bin/git"
    );
}

#[test]
fn expansion_rejects_empty_named_action_ids() {
    let error = Config::parse(
        r#"
        [[expansion]]
        trigger = ":cluster"
        replacement = ""
        command = { action = "" }
        "#,
    )
    .unwrap_err();

    assert!(matches!(
        error,
        ConfigError::InvalidCommand { index: 0, .. }
    ));
}

#[test]
fn organization_policy_can_require_absolute_hotkey_command_paths() {
    let error = Config::parse(
        r#"
        [organization]
        safe_mode = true
        require_absolute_commands = true

        [[hotkey]]
        chord = "Ctrl+Alt+T"
        command = { program = "konsole" }
        "#,
    )
    .unwrap_err();
    assert!(matches!(error, ConfigError::InvalidHotkey { index: 0, .. }));
}

#[test]
fn require_broker_actions_rejects_direct_commands_but_accepts_named_actions() {
    let direct_expansion = Config::parse(
        r#"
        [organization]
        safe_mode = true
        require_broker_actions = true

        [[expansion]]
        trigger = ":cmd"
        replacement = "unused"
        command = { program = "/usr/bin/true" }
        "#,
    )
    .unwrap_err();
    assert!(matches!(
        direct_expansion,
        ConfigError::InvalidCommand { index: 0, .. }
    ));

    let direct_hotkey = Config::parse(
        r#"
        [organization]
        safe_mode = true
        require_broker_actions = true

        [[hotkey]]
        chord = "Ctrl+Alt+T"
        command = { program = "/usr/bin/true" }
        "#,
    )
    .unwrap_err();
    assert!(matches!(
        direct_hotkey,
        ConfigError::InvalidHotkey { index: 0, .. }
    ));

    let reviewed_action = Config::parse(
        r#"
        [organization]
        safe_mode = true
        require_broker_actions = true

        [[expansion]]
        trigger = ":cmd"
        replacement = "unused"
        command = { action = "approved-status" }

        [[hotkey]]
        chord = "Ctrl+Alt+T"
        command = { action = "approved-status" }
        "#,
    );
    assert!(reviewed_action.is_ok());
}

#[test]
fn require_broker_actions_is_audit_only_outside_safe_mode() {
    let config = Config::parse(
        r#"
        [organization]
        safe_mode = false
        require_broker_actions = true

        [[expansion]]
        trigger = ":cmd"
        replacement = "unused"
        command = { program = "/usr/bin/true" }
        "#,
    );
    assert!(config.is_ok());
}

#[test]
fn undo_chord_cannot_collide_with_an_enabled_hotkey() {
    let error = Config::parse(
        r#"
        [settings]
        undo_chord = "control + z"

        [[hotkey]]
        chord = "Ctrl+Z"
        command = { program = "/bin/true" }
        "#,
    )
    .unwrap_err();

    assert!(matches!(
        error,
        ConfigError::UndoHotkeyCollision { index: 0, chord } if chord == "Ctrl+Z"
    ));
}

#[test]
fn disabled_hotkey_may_match_the_undo_chord() {
    let config = Config::parse(
        r#"
        [settings]
        undo_chord = "Ctrl+Z"

        [[hotkey]]
        enabled = false
        chord = "control+z"
        command = { program = "/bin/true" }
        "#,
    )
    .unwrap();

    assert!(!config.hotkey[0].enabled);
}

#[test]
fn audit_policy_allows_relative_command_paths() {
    let config = Config::parse(
        r#"
        [organization]
        safe_mode = false
        require_absolute_commands = true

        [[expansion]]
        trigger = ":git"
        replacement = ""
        command = { program = "git", args = ["status"] }

        [[hotkey]]
        chord = "Ctrl+Alt+T"
        command = { program = "konsole" }
        "#,
    )
    .unwrap();
    assert!(config.organization.require_absolute_commands);
}

#[test]
fn command_path_violation_blocks_only_in_safe_mode() {
    let audit = OrganizationPolicy {
        safe_mode: false,
        require_absolute_commands: true,
        ..OrganizationPolicy::default()
    };
    assert!(audit.command_path_violation("git").is_some());
    assert!(!audit.command_path_is_blocked("git"));

    let safe = OrganizationPolicy {
        safe_mode: true,
        ..audit.clone()
    };
    assert!(safe.command_path_violation("git").is_some());
    assert!(safe.command_path_is_blocked("git"));
    assert!(!safe.command_path_is_blocked("/usr/bin/git"));
}

#[test]
fn capability_requirements_distinguish_atomic_and_sensitive_guarantees() {
    let policy = OrganizationPolicy {
        safe_mode: true,
        require_atomic_replace: true,
        require_sensitive_focus: true,
        ..OrganizationPolicy::default()
    };
    let conservative = crate::InjectorCapabilities::default();
    assert_eq!(
        policy.capability_violation(conservative, false).as_deref(),
        Some("selected injector cannot guarantee atomic replacement transactions")
    );

    let atomic = crate::InjectorCapabilities {
        atomic_replace: true,
        replacement_guarantee: crate::ReplacementGuarantee::Atomic,
        ..crate::InjectorCapabilities::default()
    };
    assert_eq!(
        policy.capability_violation(atomic, false).as_deref(),
        Some("selected input source cannot report password or sensitive-field focus")
    );
    assert!(policy.capability_violation(atomic, true).is_none());
    assert!(policy
        .capability_violation_for_source(
            atomic,
            crate::InputSourceCapabilities {
                sensitive_focus: true,
                exclusive_capture: true,
                ..crate::InputSourceCapabilities::default()
            }
        )
        .is_none());
    assert!(policy
        .capability_violation_for_source(
            atomic,
            crate::InputSourceCapabilities {
                exclusive_capture: true,
                ..crate::InputSourceCapabilities::default()
            }
        )
        .is_some_and(|violation| violation.contains("sensitive-field focus")));

    let inconsistent_atomic_declaration = crate::InjectorCapabilities {
        atomic_replace: true,
        replacement_guarantee: crate::ReplacementGuarantee::VerifiedSurroundingText,
        ..crate::InjectorCapabilities::default()
    };
    assert_eq!(
        policy
            .capability_violation(inconsistent_atomic_declaration, true)
            .as_deref(),
        Some("selected injector cannot guarantee atomic replacement transactions")
    );
}

#[test]
fn exclusive_capture_requirement_is_independent_and_enforced_only_in_safe_mode() {
    let policy = OrganizationPolicy {
        safe_mode: true,
        require_exclusive_capture: true,
        ..OrganizationPolicy::default()
    };
    let injector = crate::InjectorCapabilities {
        atomic_replace: true,
        replacement_guarantee: crate::ReplacementGuarantee::Atomic,
        ..crate::InjectorCapabilities::default()
    };
    assert_eq!(
        policy
            .capability_violation_for_source(injector, crate::InputSourceCapabilities::EVDEV)
            .as_deref(),
        Some("selected input source cannot capture keyboard input exclusively")
    );
    assert!(policy
        .capability_violation_for_source(injector, crate::InputSourceCapabilities::INPUT_METHOD_V2,)
        .is_none());

    let audit = OrganizationPolicy {
        safe_mode: false,
        ..policy.clone()
    };
    assert!(
        !audit
            .effective_enforcement_policy()
            .require_exclusive_capture
    );
    assert!(audit.is_active());
}

#[test]
fn external_composition_requirement_is_distinct_from_local_compose_and_audit_only() {
    let policy = OrganizationPolicy {
        safe_mode: true,
        require_composition_aware: true,
        ..OrganizationPolicy::default()
    };
    assert_eq!(
        policy
            .capability_violation_for_source(
                crate::InjectorCapabilities::default(),
                crate::InputSourceCapabilities::INPUT_METHOD_V2,
            )
            .as_deref(),
        Some("selected input source cannot observe active external IME/preedit composition")
    );
    assert!(policy
        .capability_violation_for_source(
            crate::InjectorCapabilities::default(),
            crate::InputSourceCapabilities {
                composition_aware: true,
                local_compose_aware: false,
                ..crate::InputSourceCapabilities::default()
            }
        )
        .is_none());

    let audit = OrganizationPolicy {
        safe_mode: false,
        ..policy
    };
    assert!(audit.is_active());
    assert!(
        !audit
            .effective_enforcement_policy()
            .require_composition_aware
    );
    assert!(audit
        .effective_enforcement_policy()
        .capability_violation_for_source(
            crate::InjectorCapabilities::default(),
            crate::InputSourceCapabilities::default(),
        )
        .is_none());

    let parsed: OrganizationPolicy =
        toml::from_str("safe_mode = true\nrequire_composition_aware = true\n").unwrap();
    assert!(parsed.require_composition_aware);
}

#[test]
fn minimum_replacement_guarantee_is_ordered_and_enforced_in_safe_mode() {
    use crate::ReplacementGuarantee::*;
    assert!(Unsupported < BestEffort && BestEffort < VerifiedSurroundingText);
    assert!(VerifiedSurroundingText < Atomic);
    let at = |guarantee| crate::InjectorCapabilities {
        replacement_guarantee: guarantee,
        ..crate::InjectorCapabilities::default()
    };
    let policy = OrganizationPolicy {
        safe_mode: true,
        minimum_replacement_guarantee: Some(VerifiedSurroundingText),
        ..OrganizationPolicy::default()
    };
    assert_eq!(
        policy.capability_violation(at(BestEffort), false).as_deref(),
        Some(
            "selected injector provides best-effort replacement; organization policy requires at least verified"
        )
    );
    assert!(policy
        .capability_violation(crate::InjectorCapabilities::default(), false)
        .is_some());
    assert!(policy
        .capability_violation(at(VerifiedSurroundingText), false)
        .is_none());
    assert!(policy.capability_violation(at(Atomic), false).is_none());

    // Audit mode reports nothing as enforceable.
    let audit = OrganizationPolicy {
        safe_mode: false,
        ..policy.clone()
    };
    assert!(audit
        .effective_enforcement_policy()
        .capability_violation(at(BestEffort), false)
        .is_none());
    assert!(audit.is_active());
}

#[test]
fn minimum_replacement_guarantee_parses_documented_values() {
    for (value, expected) in [
        ("best-effort", crate::ReplacementGuarantee::BestEffort),
        (
            "verified",
            crate::ReplacementGuarantee::VerifiedSurroundingText,
        ),
        ("atomic", crate::ReplacementGuarantee::Atomic),
    ] {
        let policy: OrganizationPolicy =
            toml::from_str(&format!("minimum_replacement_guarantee = \"{value}\"")).unwrap();
        assert_eq!(policy.minimum_replacement_guarantee, Some(expected));
        assert_eq!(expected.as_str(), value);
    }
    assert!(
        toml::from_str::<OrganizationPolicy>("minimum_replacement_guarantee = \"strong\"").is_err()
    );
}

#[test]
fn audit_policy_has_no_effective_enforcement_values() {
    let policy = OrganizationPolicy {
        safe_mode: false,
        disable_commands: true,
        disable_hotkeys: true,
        require_absolute_commands: true,
        disable_title_matching: true,
        max_replacement_size: 256,
        allowed_backends: vec!["none".into()],
        allowed_packs: vec!["managed".into()],
        ..OrganizationPolicy::default()
    };
    let effective = policy.effective_enforcement_policy();

    assert!(!effective.disable_commands);
    assert!(!effective.disable_hotkeys);
    assert!(!effective.require_absolute_commands);
    assert!(!effective.disable_title_matching);
    assert!(!effective.require_atomic_replace);
    assert!(!effective.require_sensitive_focus);
    assert!(!effective.require_composition_aware);
    assert_eq!(effective.max_replacement_size, 0);
    assert!(effective.allowed_backends.is_empty());
    assert!(effective.allowed_packs.is_empty());
    assert!(policy
        .expansion_policy_violation(512, false, "wayland")
        .is_some());
}

#[test]
fn applying_audit_policy_keeps_engine_limits_unrestricted() {
    let mut config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":ok"
        replacement = "ok"
        "#,
    )
    .unwrap();
    let policy = OrganizationPolicy {
        safe_mode: false,
        max_replacement_size: 256,
        ..OrganizationPolicy::default()
    };

    config.apply_administrator_policy(&policy).unwrap();
    assert_eq!(config.organization.max_replacement_size, 0);
}

#[test]
fn save_atomic_creates_missing_private_file() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-config-create-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let config = Config {
        expansion: Vec::new(),
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();
    assert_eq!(Config::load(&path).unwrap().expansion.len(), 0);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    remove_with_lock(&path);
}

#[test]
fn command_limit_messages_match_the_published_limits() {
    let command = |timeout_ms, cache_ms| CommandConfig {
        action: None,
        program: "/bin/true".into(),
        args: Vec::new(),
        timeout_ms,
        cache_ms,
        environment: CommandEnvironment::Minimal,
        pass_env: Vec::new(),
    };
    let limits = crate::COMMAND_LIMITS;
    assert!(validate_command_config(&command(limits.max_timeout_ms, limits.max_cache_ms)).is_ok());
    let timeout = validate_command_config(&command(limits.max_timeout_ms + 1, 0)).unwrap_err();
    assert!(
        timeout.contains(&limits.max_timeout_ms.to_string()),
        "{timeout}"
    );
    let cache = validate_command_config(&command(1, limits.max_cache_ms + 1)).unwrap_err();
    assert!(cache.contains(&limits.max_cache_ms.to_string()), "{cache}");
}

#[test]
fn backward_date_offsets_and_local_clock_variables_validate() {
    // Validation once rendered at the Unix epoch, where `{{date-1d}}`
    // underflowed and was rejected although it always renders at runtime.
    for replacement in [
        "{{date-1d}}",
        "{{datetime-1w}}",
        "{{time-90m}}",
        "{{local_date}}",
        "{{local_time}}",
        "{{local_datetime}}",
        "{{local_date-1d}}",
    ] {
        Config::parse(&format!(
            "[[expansion]]\ntrigger = \":t\"\nreplacement = \"{replacement}\""
        ))
        .unwrap_or_else(|error| panic!("{replacement} should validate: {error}"));
    }
}

#[test]
fn first_run_setup_creates_every_missing_directory_privately() {
    let root = std::env::temp_dir().join(format!(
        "wayexpand-ensure-config-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    // A fresh account without ~/.config yet.
    let path = root.join("home/.config/wayexpand/expansions.toml");

    Config::ensure_user_config(&path).expect("first-run setup loads what it created");

    for directory in ["home", "home/.config", "home/.config/wayexpand"] {
        let mode = fs::metadata(root.join(directory))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "{directory} was created with mode {mode:o}");
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn first_run_initializer_preserves_a_config_created_after_its_initial_read() {
    let root = std::env::temp_dir().join(format!(
        "wayexpand-ensure-config-race-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let path = root.join("expansions.toml");
    let first_launch_config =
        Config::parse("[[expansion]]\ntrigger = ':hello'\nreplacement = 'first launch edit'\n")
            .unwrap();
    first_launch_config.save_atomic(&path).unwrap();

    // Model the second process reaching the under-lock recheck after it had
    // already observed a missing file on its first read.
    let resolved = resolve_config_target(&path).unwrap();
    let _lock = ConfigWriteLock::acquire(&resolved).unwrap();
    Config::create_user_config_if_missing_locked(&resolved).unwrap();
    drop(_lock);

    let loaded = Config::load(&path).unwrap();
    assert_eq!(loaded.expansion.len(), 1);
    assert_eq!(loaded.expansion[0].replacement, "first launch edit");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn output_file_must_stay_below_the_current_directory() {
    let config_with = |output_file: &str| {
        format!(
            "[[expansion]]\ntrigger = \";;file\"\nreplacement = \"x\"\noutput_file = {}\n",
            toml::Value::String(output_file.to_owned())
        )
    };
    for valid in [
        "Dockerfile",
        ".github/workflows/ci.yml",
        "./site.yml",
        "roles/web/tasks/main.yml",
    ] {
        let config = Config::parse(&config_with(valid)).unwrap();
        assert_eq!(config.expansion[0].output_file.as_deref(), Some(valid));
    }
    for invalid in [
        "",
        "/etc/passwd",
        "../outside",
        "a/../../b",
        "dir/",
        ".",
        "a\nb",
    ] {
        assert!(
            matches!(
                Config::parse(&config_with(invalid)),
                Err(ConfigError::InvalidOutputFile { .. })
            ),
            "{invalid:?} must be rejected"
        );
    }
    let command_backed = "[[expansion]]\ntrigger = \";;file\"\nreplacement = \"\"\noutput_file = \"out\"\n[expansion.command]\nprogram = \"date\"\n";
    assert!(matches!(
        Config::parse(command_backed),
        Err(ConfigError::InvalidOutputFile { .. })
    ));
    // Absent by default and not written back.
    let plain = Config::parse("[[expansion]]\ntrigger = \";;x\"\nreplacement = \"x\"\n").unwrap();
    assert_eq!(plain.expansion[0].output_file, None);
    assert!(!toml::to_string(&plain).unwrap().contains("output_file"));
}
#[test]
fn validated_snapshot_retains_the_config_and_normalized_ids() {
    let config = Config::parse(
        "[[expansion]]\nid = 'A0000000-0000-4000-8000-000000000001'\ntrigger = ':x'\nreplacement = 'value'\n",
    )
    .unwrap();
    let snapshot = config.validate_snapshot().unwrap();

    assert_eq!(snapshot.config(), &config);
    assert_eq!(snapshot.normalized_ids().len(), config.expansion.len());
    assert!(snapshot
        .normalized_ids()
        .iter()
        .all(|id| id.bytes().all(|byte| !byte.is_ascii_uppercase())));
    assert_eq!(
        snapshot.normalized_ids()[0],
        "a0000000-0000-4000-8000-000000000001"
    );
}

#[test]
fn control_socket_only_policy_preserves_user_embedded_policy() {
    let mut config = Config::parse(
        r#"
        [organization]
        disable_clipboard = true

        [[expansion]]
        trigger = ":ok"
        replacement = "ok"
        "#,
    )
    .unwrap();
    // A root policy that only locks down the control socket.
    let policy = OrganizationPolicy {
        require_verified_insert_target: true,
        disable_control_socket_mutations: true,
        ..OrganizationPolicy::default()
    };

    config.apply_administrator_policy(&policy).unwrap();
    assert!(config.organization.disable_clipboard);
    assert!(config.organization.require_verified_insert_target);
    assert!(config.organization.disable_control_socket_mutations);
}

#[test]
fn terminal_paste_parses_and_decides_which_text_to_paste() {
    let config = Config::parse("[settings]\nterminal_paste = \"multiline\"\n").unwrap();
    assert_eq!(config.settings.terminal_paste, TerminalPaste::Multiline);
    assert_eq!(Settings::default().terminal_paste, TerminalPaste::Off);
    assert!(Config::parse("[settings]\nterminal_paste = \"sometimes\"\n").is_err());
    assert!(
        !toml::to_string(&Settings::default())
            .unwrap()
            .contains("terminal_paste"),
        "the default is omitted so older readers still load saved configs"
    );

    assert!(!TerminalPaste::Off.pastes("a\nb", 8));
    assert!(TerminalPaste::Always.pastes("short", 8));
    assert!(!TerminalPaste::Always.pastes("", 8));
    assert!(TerminalPaste::Multiline.pastes("line one\nline two", 1000));
    assert!(TerminalPaste::Multiline.pastes("carriage\rreturn", 1000));
    assert!(!TerminalPaste::Multiline.pastes("one line", 1000));
    assert!(
        TerminalPaste::Multiline.pastes("longer than the typing limit", 8),
        "text the keystroke route would refuse is pasted instead"
    );
}

#[test]
fn relative_output_paths_are_literal_normalized_and_contained() {
    use std::path::PathBuf;
    assert_eq!(
        crate::relative_output_path("./site.yml").unwrap(),
        PathBuf::from("site.yml")
    );
    assert_eq!(
        crate::relative_output_path("roles/./web/tasks.yml").unwrap(),
        PathBuf::from("roles/web/tasks.yml")
    );
    assert_eq!(
        crate::relative_output_path("{{date}}.txt").unwrap(),
        PathBuf::from("{{date}}.txt")
    );
    for unsafe_path in ["/etc/passwd", "../out.yml", "a/../../b", "", "dir/"] {
        assert!(
            crate::relative_output_path(unsafe_path).is_err(),
            "{unsafe_path:?}"
        );
    }
}

#[test]
fn read_only_loads_and_validation_never_rewrite_legacy_files() {
    let directory =
        std::env::temp_dir().join(format!("wayexpand-config-read-only-{}", std::process::id()));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(directory.join("snippets.d")).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(
        directory.join("snippets.d"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    // Legacy (ID-less) snippets with a comment and hand formatting, which a
    // migration would replace with canonical TOML.
    let primary_text =
        "# my snippets\n[[expansion]]\ntrigger   = \":x\"\nreplacement = \"old\" # keep\n";
    let layer_text = "# a layer\n[[expansion]]\ntrigger = \":y\"\nreplacement = \"layer\"\n";
    let primary = directory.join("expansions.toml");
    let layer = directory.join("snippets.d/extra.toml");
    for (path, text) in [(&primary, primary_text), (&layer, layer_text)] {
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let listing = || {
        let mut names: Vec<_> = fs::read_dir(&directory)
            .unwrap()
            .chain(fs::read_dir(directory.join("snippets.d")).unwrap())
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let before = listing();

    let loaded = Config::load_read_only(&primary).unwrap();
    let reloaded = Config::load_read_only(&primary).unwrap();
    assert_eq!(loaded.config.expansion.len(), 1);
    assert!(
        !loaded.config.expansion[0].id.is_empty(),
        "legacy snippets still get an in-memory ID"
    );
    assert_eq!(
        loaded.config.expansion[0].id, reloaded.config.expansion[0].id,
        "read-only loads of the same source must retain the same compatibility identity"
    );
    let copied = directory.join("copied.toml");
    fs::write(&copied, primary_text).unwrap();
    fs::set_permissions(&copied, fs::Permissions::from_mode(0o600)).unwrap();
    assert_ne!(
        loaded.config.expansion[0].id,
        Config::load_read_only(&copied).unwrap().config.expansion[0].id,
        "identical legacy text in a different source should have a separate identity"
    );
    fs::remove_file(copied).unwrap();
    Config::validate_library_files(&primary).unwrap();
    Config::validate_layer_files(&primary).unwrap();

    assert_eq!(fs::read_to_string(&primary).unwrap(), primary_text);
    assert_eq!(fs::read_to_string(&layer).unwrap(), layer_text);
    assert_eq!(
        listing(),
        before,
        "no lock or temporary file is left behind"
    );

    // The adopting loader still migrates the active library.
    Config::load_versioned(&primary).unwrap();
    assert_ne!(fs::read_to_string(&primary).unwrap(), primary_text);
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn read_only_loading_revalidates_only_after_assigning_legacy_ids() {
    let directory = std::env::temp_dir().join(format!(
        "wayexpand-read-only-validation-count-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();

    let persisted = directory.join("persisted.toml");
    fs::write(
        &persisted,
        "[[expansion]]\nid = \"00000000-0000-4000-8000-000000000001\"\ntrigger = \":id\"\nreplacement = \"value\"\n",
    )
    .unwrap();
    fs::set_permissions(&persisted, fs::Permissions::from_mode(0o600)).unwrap();
    super::validation::reset_validation_calls_for_test();
    Config::load_read_only(&persisted).unwrap();
    assert_eq!(super::validation::validation_calls_for_test(), 1);

    let legacy = directory.join("legacy.toml");
    fs::write(
        &legacy,
        "[[expansion]]\ntrigger = \":legacy\"\nreplacement = \"value\"\n",
    )
    .unwrap();
    fs::set_permissions(&legacy, fs::Permissions::from_mode(0o600)).unwrap();
    super::validation::reset_validation_calls_for_test();
    Config::load_read_only(&legacy).unwrap();
    assert_eq!(
        super::validation::validation_calls_for_test(),
        2,
        "legacy ID assignment needs one follow-up validation after the parse validation"
    );
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn read_only_legacy_duplicate_triggers_get_distinct_stable_ids() {
    let directory = std::env::temp_dir().join(format!(
        "wayexpand-duplicate-legacy-id-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.join("config.toml");
    let source = r#"[[expansion]]
trigger = ";hello"
replacement = "Hello"
enabled = true

[[expansion]]
trigger = ";hello"
replacement = "Alternative greeting"
enabled = false
"#;
    fs::write(&path, source).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

    let first = Config::load_read_only(&path).unwrap();
    let second = Config::load_read_only(&path).unwrap();
    assert_eq!(first.config.expansion.len(), 2);
    assert_ne!(
        first.config.expansion[0].id, first.config.expansion[1].id,
        "duplicate legacy triggers still need distinct snippet identities"
    );
    assert_eq!(
        first
            .config
            .expansion
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        second
            .config
            .expansion
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        "read-only compatibility identities should be stable for an unchanged source"
    );
    assert!(first.config.expansion[0].enabled);
    assert!(!first.config.expansion[1].enabled);
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn format_preserving_edits_add_change_keep_and_remove_snippet_html() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let root = std::env::temp_dir().join(format!(
        "wayexpand-config-html-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = root.join("config.toml");
    let source = r#"# Signatures
[[expansion]]
id = "c7a21bf3-4860-4985-b4e2-841b245d4a12"
trigger = ";sig"
replacement = "Best regards"
"#;
    Config::save_atomic_text(&path, source).unwrap();
    let edit = |change: &dyn Fn(&mut ExpansionConfig)| {
        let loaded = Config::load_versioned(&path).unwrap();
        let mut updated = loaded.config.clone();
        change(&mut updated.expansion[0]);
        updated
            .save_preserving_source_if_revision_matches(&path, &loaded.revision)
            .unwrap();
        Config::load_versioned(&path).unwrap().config.expansion[0].clone()
    };
    let added = edit(&|snippet| snippet.html = Some("<b>Best</b> regards".into()));
    assert_eq!(added.html.as_deref(), Some("<b>Best</b> regards"));
    let changed = edit(&|snippet| snippet.html = Some("<i>Best</i> regards".into()));
    assert_eq!(changed.html.as_deref(), Some("<i>Best</i> regards"));
    let described = edit(&|snippet| {
        snippet.description = "Email signature".into();
        snippet.tags = vec!["email".into()];
    });
    assert_eq!(described.html.as_deref(), Some("<i>Best</i> regards"));
    assert_eq!(described.description, "Email signature");
    let removed = edit(&|snippet| snippet.html = None);
    assert_eq!(removed.html, None);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("# Signatures"));
    assert!(!text.contains("html"));
    let _ = std::fs::remove_dir_all(&root);
}

fn onboarding_pick(source: &str) -> Option<String> {
    let config: Config = toml::from_str(source).unwrap();
    config
        .onboarding_test_expansion()
        .map(|expansion| expansion.trigger.clone())
}

const TUTORIAL: &str =
    "[[expansion]]\ntrigger = ';hello'\nreplacement = 'WayExpand is working!'\ntags = ['tutorial']\n";

#[test]
fn onboarding_accepts_the_immediate_tutorial_and_greeting() {
    assert_eq!(onboarding_pick(TUTORIAL).as_deref(), Some(";hello"));
    assert_eq!(
        onboarding_pick(
            "[[expansion]]\ntrigger = ';;hello'\nreplacement = 'Hello from Wayland!'\n"
        )
        .as_deref(),
        Some(";;hello")
    );
}

#[test]
fn onboarding_rejects_snippets_a_single_typed_trigger_cannot_verify() {
    for extra in [
        "match_mode = 'word-boundary'\n",
        "enabled = false\n",
        "command = { program = '/usr/bin/printf', args = ['x'] }\n",
        "html = '<b>WayExpand</b> is working!'\n",
        "app_filter = ['org.kde.kate']\n",
    ] {
        assert_eq!(
            onboarding_pick(&format!("{TUTORIAL}{extra}")),
            None,
            "{extra}"
        );
    }
    assert_eq!(
        onboarding_pick(
            "[[expansion]]\ntrigger = ';;hello'\nreplacement = 'Hello from Wayland!'\nmatch_mode = 'word-boundary'\n"
        ),
        None
    );
}

#[test]
fn onboarding_finds_the_greeting_under_an_alias_and_prefers_the_tutorial() {
    assert_eq!(
        onboarding_pick(
            "[[expansion]]\ntrigger = ';hi'\naliases = [';;hello']\nreplacement = 'Hello from Wayland!'\n"
        )
        .as_deref(),
        Some(";hi")
    );
    assert_eq!(
        onboarding_pick(&format!(
            "[[expansion]]\ntrigger = ';;hello'\nreplacement = 'Hello from Wayland!'\n\n{TUTORIAL}"
        ))
        .as_deref(),
        Some(";hello")
    );
}

#[test]
fn onboarding_skips_a_trigger_that_a_longer_trigger_extends() {
    const GREETING: &str =
        "[[expansion]]\ntrigger = ';;hello'\nreplacement = 'Hello from Wayland!'\n";
    // The greeting would wait for ;;hello-world, so nothing is chosen.
    assert_eq!(
        onboarding_pick(&format!(
            "{GREETING}\n[[expansion]]\ntrigger = ';;hello-world'\nreplacement = 'Hello World!'\n"
        )),
        None
    );
    // The tutorial overlapped by a longer alias of another snippet.
    assert_eq!(
        onboarding_pick(&format!(
            "{TUTORIAL}\n[[expansion]]\ntrigger = ';x'\naliases = [';hello-there']\nreplacement = 'x'\n"
        )),
        None
    );
    // A disabled longer trigger does not make the engine wait.
    assert_eq!(
        onboarding_pick(&format!(
            "{GREETING}\n[[expansion]]\ntrigger = ';;hello-world'\nreplacement = 'Hello World!'\nenabled = false\n"
        ))
        .as_deref(),
        Some(";;hello")
    );
    // An unambiguous alternative is chosen: the tutorial is overlapped, the
    // greeting is not.
    assert_eq!(
        onboarding_pick(&format!(
            "{TUTORIAL}\n{GREETING}\n[[expansion]]\ntrigger = ';hello!'\nreplacement = 'x'\n"
        ))
        .as_deref(),
        Some(";;hello")
    );
}

fn onboarding_check(source: &str, trigger: &str) -> crate::OnboardingTriggerResult {
    let config: Config = toml::from_str(source).unwrap();
    config.verify_onboarding_trigger(trigger)
}

#[test]
fn onboarding_refuses_a_trigger_another_snippet_interrupts() {
    use crate::OnboardingTriggerResult::*;
    const GREETING: &str =
        "[[expansion]]\ntrigger = ';;hello'\nreplacement = 'Hello from Wayland!'\n";
    let with = |extra: &str| format!("{GREETING}\n[[expansion]]\n{extra}\n");
    // ;he completes after the fourth character, and nothing typed next
    // extends it: it expands before the greeting is complete.
    let earlier = with("trigger = ';he'\nreplacement = 'x'");
    assert_eq!(onboarding_check(&earlier, ";;hello"), EarlierLiteralMatch);
    assert_eq!(onboarding_pick(&earlier), None);
    // The same holds for a snippet limited to some application, since the
    // test may be typed there.
    assert_eq!(
        onboarding_check(
            &with("trigger = ';he'\nreplacement = 'x'\napp_filter = ['org.kde.kate']"),
            ";;hello"
        ),
        EarlierLiteralMatch
    );
    // A regex matching part of the way through.
    let regex = with("trigger = ';;h'\nmatch_mode = 'regex'\nreplacement = 'x'");
    assert_eq!(onboarding_check(&regex, ";;hello"), EarlierRegexMatch);
    assert_eq!(onboarding_pick(&regex), None);
    // A word-boundary trigger followed by a non-word character fires...
    assert_eq!(
        onboarding_check(
            "[[expansion]]\ntrigger = ';a-b'\nreplacement = 'x'\n\n\
             [[expansion]]\ntrigger = 'a'\nmatch_mode = 'word-boundary'\nreplacement = 'y'\n",
            ";a-b"
        ),
        EarlierLiteralMatch
    );
    // ...but not one followed by a letter that continues its word.
    assert_eq!(
        onboarding_check(
            &with("trigger = 'he'\nmatch_mode = 'word-boundary'\nreplacement = 'x'"),
            ";;hello"
        ),
        Ready
    );
    // A disabled interrupting snippet does not count.
    assert_eq!(
        onboarding_check(
            &with("trigger = ';he'\nreplacement = 'x'\nenabled = false"),
            ";;hello"
        ),
        Ready
    );
}

#[test]
fn onboarding_follows_the_engines_longest_match_rules() {
    use crate::OnboardingTriggerResult::*;
    // A shorter trigger the greeting extends waits for it, as the engine
    // does for trigger families such as :a and :address.
    assert_eq!(
        onboarding_check(
            &format!("{TUTORIAL}\n[[expansion]]\ntrigger = ';he'\nreplacement = 'x'\n"),
            ";hello"
        ),
        Ready
    );
    // A shorter trigger that ends the typed text loses to the longer one.
    assert_eq!(
        onboarding_check(
            &format!("{TUTORIAL}\n[[expansion]]\ntrigger = 'hello'\nreplacement = 'x'\n"),
            ";hello"
        ),
        Ready
    );
    assert_eq!(
        onboarding_check(
            &format!("{TUTORIAL}\n[[expansion]]\ntrigger = ';hello-world'\nreplacement = 'x'\n"),
            ";hello"
        ),
        RequiresContinuation
    );
    assert_eq!(onboarding_check(TUTORIAL, ";nothing"), Unavailable);
    assert_eq!(
        onboarding_check(&format!("{TUTORIAL}enabled = false\n"), ";hello"),
        Unavailable
    );
}

/// The simulation must agree with the engine itself: typing the trigger
/// into a fresh engine expands it on the last character, and nothing
/// before, exactly when the check reports `Ready`.
#[test]
fn onboarding_check_agrees_with_the_engine() {
    const GREETING: &str =
        "[[expansion]]\ntrigger = ';;hello'\nreplacement = 'Hello from Wayland!'\n";
    let cases: Vec<(String, &str)> = [
        ("", ";;hello"),
        ("trigger = ';he'\nreplacement = 'x'", ";;hello"),
        (
            "trigger = ';;h'\nmatch_mode = 'regex'\nreplacement = 'x'",
            ";;hello",
        ),
        (
            "trigger = ';'\nmatch_mode = 'word-boundary'\nreplacement = 'x'",
            ";;hello",
        ),
        (
            "trigger = 'he'\nmatch_mode = 'word-boundary'\nreplacement = 'x'",
            ";;hello",
        ),
        ("trigger = ';;he'\nreplacement = 'x'", ";;hello"),
        ("trigger = 'hello'\nreplacement = 'x'", ";;hello"),
        ("trigger = 'l'\nreplacement = 'x'", ";;hello"),
        ("trigger = ';;hello-world'\nreplacement = 'x'", ";;hello"),
        (
            "trigger = ';x'\naliases = ['ell']\nreplacement = 'x'",
            ";;hello",
        ),
        (
            "trigger = 'el'\nreplacement = 'x'\npropagate_case = true",
            ";;hello",
        ),
    ]
    .into_iter()
    .map(|(extra, trigger)| {
        let source = if extra.is_empty() {
            GREETING.to_owned()
        } else {
            format!("{GREETING}\n[[expansion]]\n{extra}\n")
        };
        (source, trigger)
    })
    .collect();
    for (source, trigger) in cases {
        let config: Config = toml::from_str(&source).unwrap();
        let simulated = config.verify_onboarding_trigger(trigger);
        let mut engine = crate::ExpansionEngine::new(config).unwrap();
        let count = trigger.chars().count();
        let mut fired = Vec::new();
        for (position, character) in trigger.chars().enumerate() {
            for result in engine.process(crate::InputEvent::TextChar(character)) {
                fired.push((position, result.trigger.to_string()));
            }
        }
        let engine_ready = fired == [(count - 1, trigger.to_owned())];
        assert_eq!(
            simulated == crate::OnboardingTriggerResult::Ready,
            engine_ready,
            "{source}: simulated {simulated:?}, engine fired {fired:?}"
        );
    }
}

#[test]
fn onboarding_follows_disabled_groups_like_the_engine() {
    use crate::OnboardingTriggerResult::*;
    const GREETING: &str =
        "[[expansion]]\ntrigger = ';;hello'\nreplacement = 'Hello from Wayland!'\n";
    let disabled =
        |groups: &str, body: &str| format!("[settings]\ndisabled_groups = [{groups}]\n\n{body}");
    // The greeting or tutorial in a disabled group never expands.
    let greeting_off = disabled("'work'", &format!("{GREETING}group = 'work'\n"));
    assert_eq!(onboarding_check(&greeting_off, ";;hello"), Unavailable);
    assert_eq!(onboarding_pick(&greeting_off), None);
    let tutorial_off = disabled("'work'", &format!("{TUTORIAL}group = 'work'\n"));
    assert_eq!(onboarding_pick(&tutorial_off), None);
    // A longer trigger or an interrupting regex in a disabled group does
    // not get in the way.
    let longer_off = disabled(
        "'work'",
        &format!(
            "{GREETING}\n[[expansion]]\ntrigger = ';;hello-world'\nreplacement = 'x'\ngroup = 'work'\n"
        ),
    );
    assert_eq!(onboarding_pick(&longer_off).as_deref(), Some(";;hello"));
    let regex_off = disabled(
        "'work'",
        &format!(
            "{GREETING}\n[[expansion]]\ntrigger = ';;h'\nmatch_mode = 'regex'\nreplacement = 'x'\ngroup = 'work'\n"
        ),
    );
    assert_eq!(onboarding_pick(&regex_off).as_deref(), Some(";;hello"));
    // Re-enabling the group restores the conflicts and the greeting.
    let regex_on = disabled(
        "",
        &format!(
            "{GREETING}\n[[expansion]]\ntrigger = ';;h'\nmatch_mode = 'regex'\nreplacement = 'x'\ngroup = 'work'\n"
        ),
    );
    assert_eq!(onboarding_check(&regex_on, ";;hello"), EarlierRegexMatch);
    let greeting_on = disabled("", &format!("{GREETING}group = 'work'\n"));
    assert_eq!(onboarding_pick(&greeting_on).as_deref(), Some(";;hello"));
}

/// WE-002: a longer trigger in a disabled group must not be counted as the
/// continuation that holds back a shorter, interrupting one.
#[test]
fn onboarding_does_not_rely_on_a_disabled_continuation() {
    let source = "[settings]\ndisabled_groups = ['inactive']\n\n\
        [[expansion]]\ntrigger = ';;hello'\nreplacement = 'Hello from Wayland!'\n\n\
        [[expansion]]\ntrigger = ';he'\nreplacement = 'Unexpected expansion'\n\n\
        [[expansion]]\ntrigger = ';hellx'\nreplacement = 'Inactive expansion'\ngroup = 'inactive'\n";
    assert_eq!(
        onboarding_check(source, ";;hello"),
        crate::OnboardingTriggerResult::EarlierLiteralMatch
    );
    assert_eq!(onboarding_pick(source), None);
    // With the group enabled, ;he waits for ;hellx and then gives way.
    let enabled = source.replace("disabled_groups = ['inactive']", "disabled_groups = []");
    assert_eq!(
        onboarding_check(&enabled, ";;hello"),
        crate::OnboardingTriggerResult::Ready
    );
}

#[test]
fn one_onboarding_matcher_checks_several_triggers_independently() {
    let config: Config = toml::from_str(&format!(
        "{TUTORIAL}\n[[expansion]]\ntrigger = ';;bye'\nreplacement = 'Bye'\n\n\
         [[expansion]]\ntrigger = 'by'\nreplacement = 'x'\n"
    ))
    .unwrap();
    let mut matcher = crate::OnboardingMatcher::new(&config).unwrap();
    for _ in 0..2 {
        // by expands partway through ;;bye; ;hello is unaffected.
        assert_eq!(
            matcher.verify(";hello"),
            crate::OnboardingTriggerResult::Ready
        );
        assert_eq!(
            matcher.verify(";;bye"),
            crate::OnboardingTriggerResult::EarlierLiteralMatch
        );
    }
    // A new trigger may be added only where typing it expands nothing.
    assert!(matcher.can_add(";wxtest"));
    assert!(!matcher.can_add(";h"), "an existing trigger starts with it");
    assert!(!matcher.can_add(";goodbye"), "by expands partway");
}

/// WE-007: application filters are kept, and the trigger must work in every
/// focus context, not in an imaginary one where every filter applies.
#[test]
fn onboarding_checks_every_focus_context_application_filters_create() {
    use crate::OnboardingTriggerResult::*;
    const GREETING: &str =
        "[[expansion]]\ntrigger = ';;hello'\nreplacement = 'Hello from Wayland!'\n";
    // ;he waits for ;hellx only in Kate; elsewhere it fires partway.
    let kate_continuation = format!(
        "{GREETING}\n[[expansion]]\ntrigger = ';he'\nreplacement = 'x'\n\n\
         [[expansion]]\ntrigger = ';hellx'\nreplacement = 'Kate only'\napp_filter = ['org.kde.kate']\n"
    );
    assert_eq!(
        onboarding_check(&kate_continuation, ";;hello"),
        EarlierLiteralMatch
    );
    assert_eq!(onboarding_pick(&kate_continuation), None);
    // An interrupter limited to Kate, with its continuation limited to
    // another application: in Kate alone it fires partway.
    let split = format!(
        "{GREETING}\n[[expansion]]\ntrigger = ';he'\nreplacement = 'x'\napp_filter = ['org.kde.kate']\n\n\
         [[expansion]]\ntrigger = ';hellx'\nreplacement = 'y'\napp_filter = ['org.gnome.gedit']\n"
    );
    assert_eq!(onboarding_check(&split, ";;hello"), EarlierLiteralMatch);
    // The same through a title filter and a process filter.
    for filter in ["title_contains:inbox", "process_name_exact:konsole"] {
        let source = format!(
            "{GREETING}\n[[expansion]]\ntrigger = ';he'\nreplacement = 'x'\napp_filter = ['{filter}']\n"
        );
        assert_eq!(
            onboarding_check(&source, ";;hello"),
            EarlierLiteralMatch,
            "{filter}"
        );
    }
    // A filtered snippet that typing never reaches does not matter.
    let unrelated = format!(
        "{GREETING}\n[[expansion]]\ntrigger = 'zz'\nreplacement = 'x'\napp_filter = ['org.kde.kate']\n"
    );
    assert_eq!(onboarding_check(&unrelated, ";;hello"), Ready);
    // A simple glob is posed and checked like an exact ID.
    let glob = format!(
        "{GREETING}\n[[expansion]]\ntrigger = ';he'\nreplacement = 'x'\napp_filter = ['app_id_glob:org.kde.*']\n"
    );
    assert_eq!(onboarding_check(&glob, ";;hello"), EarlierLiteralMatch);
}

/// WE-AUDIT-006: a snippet none of whose spellings fit in the rolling
/// buffer is refused with the length needed; one spelling that fits is
/// enough, counted in its composed form.
#[test]
fn triggers_longer_than_the_buffer_are_refused() {
    let error = Config::parse(
        "[settings]\nmax_buffer_chars = 4\n\n\
         [[expansion]]\ntrigger = \";;address\"\nreplacement = \"123 Example Street\"\n",
    )
    .unwrap_err();
    assert!(matches!(
        error,
        ConfigError::TriggerLongerThanBuffer {
            index: 0,
            length: 9,
            maximum: 4
        }
    ));
    assert!(error.to_string().contains("at least 9"));
    assert!(!error.safe_summary().contains("address"));

    // An alias that fits, a trigger exactly as long as the buffer, and a
    // decomposed spelling whose composed form fits are all reachable.
    for config in [
        "[settings]\nmax_buffer_chars = 4\n\n\
         [[expansion]]\ntrigger = \";;address\"\naliases = [\";adr\"]\nreplacement = \"x\"\n",
        "[settings]\nmax_buffer_chars = 4\n\n\
         [[expansion]]\ntrigger = \";adr\"\nreplacement = \"x\"\n",
        "[settings]\nmax_buffer_chars = 4\n\n\
         [[expansion]]\ntrigger = \":e\u{301}t\u{e9}\"\nreplacement = \"x\"\n",
        // Regex triggers have no fixed length.
        "[settings]\nmax_buffer_chars = 4\n\n\
         [[expansion]]\ntrigger = 'ticket[0-9]+'\nmatch_mode = \"regex\"\nreplacement = \"x\"\n",
    ] {
        assert!(Config::parse(config).is_ok(), "{config}");
    }

    // Disabled groups are checked too, so enabling one stays valid.
    assert!(Config::parse(
        "[settings]\nmax_buffer_chars = 4\ndisabled_groups = [\"work\"]\n\n\
         [[expansion]]\ntrigger = \";;address\"\ngroup = \"work\"\nreplacement = \"x\"\n",
    )
    .is_err());
}

/// An edit to the default library is refused when the served library
/// would not load with it, unless it already failed in exactly the same way
/// before the edit (WX-1228-08: an existing, unrelated failure must not
/// switch the check off for an edit that adds a different one).
#[test]
fn edits_that_break_loading_with_other_layers_are_refused() {
    use crate::{EffectiveLibrary, EffectiveLibraryError, FleetError};

    let old = "[[expansion]]\ntrigger = \";mine\"\nreplacement = \"mine\"\n";
    let new = "[[expansion]]\ntrigger = \";mine\"\nreplacement = \"mine\"\n\n[[expansion]]\ntrigger = \";team\"\nreplacement = \"clash\"\n";
    let new_config = Config::parse(new).unwrap();
    let served = |config: Config| {
        Ok(EffectiveLibrary {
            config,
            layered: true,
            fleet: None,
        })
    };
    let team_clash = || {
        EffectiveLibraryError::Layers(FleetError::DuplicateTrigger {
            trigger: ";team".into(),
            message: "duplicate".into(),
            existing_file: "/pack/team.toml".into(),
        })
    };
    let org_broken = || {
        EffectiveLibraryError::Layers(FleetError::InvalidOrganizationDirectory {
            path: "/etc/wayexpand/snippets.d".into(),
        })
    };
    // Stands in for a pack that already defines `;team`.
    let pack_has_team = |config: Config, _: &str| {
        if config.expansion.iter().any(|e| e.trigger == ";team") {
            Err(team_clash())
        } else {
            served(config)
        }
    };
    let error = layers_still_load_with(old, new, &new_config, pack_has_team).unwrap_err();
    assert!(matches!(error, ConfigError::LayerConflict { .. }));
    assert!(!error.safe_summary().contains(";team"));

    let unrelated = Config::parse(&old.replace(
        ";mine\"\nreplacement = \"mine",
        ";mine\"\nreplacement = \"edited",
    ))
    .unwrap();
    assert!(layers_still_load_with(old, old, &unrelated, pack_has_team).is_ok());

    // Broken the same way before and after: the edit is not the cause.
    let already_broken = |_: Config, _: &str| Err(org_broken());
    assert!(layers_still_load_with(old, new, &new_config, already_broken).is_ok());

    // Broken before, and the edit adds a different failure: refused.
    let broken_then_clash = |config: Config, _: &str| {
        if config.expansion.iter().any(|e| e.trigger == ";team") {
            Err(team_clash())
        } else {
            Err(org_broken())
        }
    };
    assert!(matches!(
        layers_still_load_with(old, new, &new_config, broken_then_clash),
        Err(ConfigError::LayerConflict { .. })
    ));

    // An unreadable policy fails the same way before and after.
    let no_policy = |_: Config, _: &str| Err(EffectiveLibraryError::Policy("unreadable".into()));
    assert!(layers_still_load_with(old, new, &new_config, no_policy).is_ok());
}

/// WX-1229-07: `Ctrl++` explains how to write the plus key in validation
/// errors and their summaries, for hotkeys and the undo chord alike.
#[test]
fn a_literal_plus_chord_tells_how_to_write_the_plus_key() {
    let hotkey =
        Config::parse("[[hotkey]]\nchord = \"Ctrl++\"\ncommand = { program = \"/bin/true\" }\n")
            .unwrap_err();
    assert!(hotkey.to_string().contains("Ctrl+plus"), "{hotkey}");
    assert!(hotkey.safe_summary().contains("Ctrl+plus"));
    let undo = Config::parse("[settings]\nundo_chord = \"Ctrl++\"\n").unwrap_err();
    assert!(undo.to_string().contains("Ctrl+plus"), "{undo}");
    assert!(undo.safe_summary().contains("Ctrl+plus"));
}

/// The legacy ID migration persists the IDs read-only loads already use,
/// so an editor or picker opened before activation keeps its snippets.
#[test]
fn legacy_id_migration_persists_the_read_only_ids() {
    let directory = std::env::temp_dir().join(format!(
        "wayexpand-config-legacy-same-ids-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.join("expansions.toml");
    fs::write(
        &path,
        "[[expansion]]\ntrigger = \";a\"\nreplacement = \"a\"\n\n[[expansion]]\ntrigger = \";a\"\nreplacement = \"b\"\nenabled = false\n\n[[expansion]]\ntrigger = \";c\"\nreplacement = \"c\"\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let ids = |config: &Config| -> Vec<String> {
        config.expansion.iter().map(|e| e.id.clone()).collect()
    };
    let read_only = ids(&Config::load_read_only(&path).unwrap().config);
    let migrated = Config::load_versioned(&path).unwrap();
    assert!(migrated.source().contains("id = "));
    assert_eq!(ids(&migrated.config), read_only);
    fs::remove_dir_all(&directory).unwrap();
}

/// WX-1229B-02: a legacy file that is valid but would exceed the size limit
/// once its IDs are added is left byte-for-byte unchanged, still loads, and
/// gets the IDs a later migration would write.
#[test]
fn legacy_id_migration_never_writes_an_unloadable_file() {
    let directory = std::env::temp_dir().join(format!(
        "wayexpand-config-legacy-too-large-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.join("expansions.toml");
    let body = "[[expansion]]\ntrigger = \";a\"\nreplacement = \"a\"\n";
    // A comment pads the file to just below the limit; the added `id` line
    // (44 bytes) pushes it over.
    let padding = crate::limits::MAX_CONFIG_BYTES - body.len() - 12;
    let original = format!("#{}\n{body}", "x".repeat(padding - 2));
    assert!(original.len() <= crate::limits::MAX_CONFIG_BYTES);
    fs::write(&path, &original).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let read_only = Config::load_read_only(&path).unwrap().config.expansion[0]
        .id
        .clone();

    let loaded = Config::load_versioned(&path).unwrap();
    assert_eq!(loaded.config.expansion[0].id, read_only);
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    // Loading again behaves the same way.
    assert_eq!(
        Config::load_versioned(&path).unwrap().config.expansion[0].id,
        read_only
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    fs::remove_dir_all(&directory).unwrap();
}

/// A legacy file served with fallback IDs (its migration would not load) can
/// still be edited by the IDs it was loaded with, and the size limit still
/// applies to the result.
#[test]
fn legacy_fallback_ids_address_source_edits() {
    let directory = std::env::temp_dir().join(format!(
        "wayexpand-config-legacy-fallback-edit-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.join("expansions.toml");
    let body = format!(
        "[[expansion]]\ntrigger = \";a\"\nreplacement = \"a\"\n\n[[expansion]]\ntrigger = \";b\"\nreplacement = \"{}\"\n",
        "b".repeat(300)
    );
    let padding = crate::limits::MAX_CONFIG_BYTES - body.len() - 12;
    let original = format!("#{}\n{body}", "x".repeat(padding - 2));
    fs::write(&path, &original).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let loaded = Config::load_versioned(&path).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        original,
        "fallback taken"
    );

    // Growing the file past the limit is refused as too large, not as an
    // unknown snippet, and nothing is written.
    let mut grown = loaded.config.expansion[0].clone();
    grown.enabled = false;
    let error = Config::apply_mutation_if_revision_matches(
        &path,
        &loaded.revision,
        ConfigMutation::UpdateSnippet(grown),
    )
    .unwrap_err();
    assert!(
        !matches!(error, ConfigError::FormatPreservingEdit),
        "{error:?}"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), original);

    // Shrinking a snippet by its loaded ID succeeds and keeps every ID.
    let mut shrunk = loaded.config.expansion[1].clone();
    shrunk.replacement = "b".into();
    Config::apply_mutation_if_revision_matches(
        &path,
        &loaded.revision,
        ConfigMutation::UpdateSnippet(shrunk),
    )
    .unwrap();
    let saved = Config::load_versioned(&path).unwrap().config;
    assert_eq!(saved.expansion[1].replacement, "b");
    assert_eq!(saved.expansion[0].id, loaded.config.expansion[0].id);
    assert_eq!(saved.expansion[1].id, loaded.config.expansion[1].id);
    fs::remove_dir_all(&directory).unwrap();
}
