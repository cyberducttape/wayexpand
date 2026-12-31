use super::*;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};
use wayexpand_core::InputEvent;

/// How long a test waits for the file watcher to report a save. Loaded CI
/// runners have taken over 3 s. A save the watcher truly missed is caught
/// only by the 60 s integrity check, so it still fails within this bound.
const WATCHER_DEADLINE: Duration = Duration::from_secs(10);

fn temporary_config() -> PathBuf {
    static NEXT_TEMP_CONFIG: AtomicU64 = AtomicU64::new(0);
    // Process, sequence and time, kept apart: XORing the time with the
    // sequence let two tests (or two parallel test processes, whose
    // sequences both start at 0) share a directory.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before epoch")
        .as_nanos();
    let sequence = NEXT_TEMP_CONFIG.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "wayexpand-reload-test-{}-{sequence}-{nanos}.toml",
        std::process::id()
    ))
}

fn isolated_temporary_config() -> (PathBuf, PathBuf) {
    let directory = std::env::temp_dir().join(format!(
        "wayexpand-reload-test-dir-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before epoch")
            .as_nanos()
    ));
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.join("expansions.toml");
    (directory, path)
}

fn config_text(replacement: &str) -> String {
    format!("[[expansion]]\ntrigger = \":x\"\nreplacement = {replacement:?}\n")
}

#[test]
fn fleet_limit_failures_retry_but_configuration_conflicts_do_not() {
    let limited = anyhow::Error::new(FleetError::LimitExceeded {
        resource: "source files",
        maximum: 10,
    });
    assert!(transient_reload_failure(&limited));

    let inaccessible = anyhow::Error::new(FleetError::Config(ConfigError::Read {
        path: "/etc/wayexpand/snippets.d".into(),
        source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
    }));
    assert!(transient_reload_failure(&inaccessible));

    let malformed = anyhow::Error::new(FleetError::DuplicateTrigger {
        trigger: "private trigger".into(),
        message: "duplicate".into(),
        existing_file: "snippets.toml".into(),
    });
    assert!(!transient_reload_failure(&malformed));
}

fn command_config_text(replacement: &str) -> String {
    format!(
        "[[expansion]]\ntrigger = \":x\"\nreplacement = {replacement:?}\ncommand = {{ program = \"/bin/true\" }}\n"
    )
}

#[test]
fn reload_admission_exhaustively_rejects_stale_path_and_source_snapshots() {
    // Exercise every independent mismatch at the production promotion gate:
    // requested path, file stamp, and fleet signature. A successful build is
    // admitted using the snapshot it read; a failed build is applied only if
    // the request's original snapshot remains current.
    for path_matches in [false, true] {
        for requested_stamp_matches in [false, true] {
            for built_stamp_matches in [false, true] {
                for requested_fleet_matches in [false, true] {
                    for built_fleet_matches in [false, true] {
                        let requested_stamp = 1_u8;
                        let current_stamp = if requested_stamp_matches { 1 } else { 2 };
                        let built_stamp = if built_stamp_matches {
                            current_stamp
                        } else if current_stamp == 1 {
                            2
                        } else {
                            1
                        };
                        let requested_fleet = 11_u64;
                        let current_fleet = if requested_fleet_matches { 11 } else { 12 };
                        let built_fleet = if built_fleet_matches {
                            current_fleet
                        } else if current_fleet == 11 {
                            12
                        } else {
                            11
                        };

                        let successful_build_is_admitted = reload_snapshot_is_current(
                            path_matches,
                            &requested_stamp,
                            &current_stamp,
                            requested_fleet,
                            current_fleet,
                            Some((&built_stamp, built_fleet)),
                        );
                        assert_eq!(
                            successful_build_is_admitted,
                            path_matches && built_stamp_matches && built_fleet_matches,
                            "successful-build admission must match the built snapshot"
                        );

                        let failed_build_is_admitted = reload_snapshot_is_current::<u8>(
                            path_matches,
                            &requested_stamp,
                            &current_stamp,
                            requested_fleet,
                            current_fleet,
                            None,
                        );
                        assert_eq!(
                            failed_build_is_admitted,
                            path_matches && requested_stamp_matches && requested_fleet_matches,
                            "failed-build reporting must belong to the still-current request"
                        );
                    }
                }
            }
        }
    }
}

fn wait_for_command_workers(config: &mut ReloadableConfig) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !config.engine.async_commands_enabled() {
        assert!(Instant::now() < deadline, "command workers did not restart");
        config.retry_async_workers();
        thread::sleep(Duration::from_millis(2));
    }
    assert!(!config.engine.commands_disabled());
}

#[test]
fn fleet_signature_tracks_same_size_nested_pack_rewrites() {
    let root = std::env::temp_dir().join(format!(
        "wayexpand-fleet-signature-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let nested = root.join("my-pack").join("foo.toml");
    fs::create_dir_all(nested.parent().unwrap()).unwrap();
    fs::write(&nested, "before").unwrap();
    assert_eq!(fs::metadata(&nested).unwrap().len(), 6);

    let before = fleet_signature_for([nested.clone()]);
    // Config editors save by writing a sibling and atomically renaming it
    // into place. Reproduce that replacement rather than relying on the
    // filesystem to expose sub-second ctime changes for an in-place write
    // (some Launchpad builders use filesystems with coarser metadata).
    let replacement = nested.with_extension("toml.new");
    fs::write(&replacement, "after!").unwrap();
    fs::rename(&replacement, &nested).unwrap();
    assert_eq!(fs::metadata(&nested).unwrap().len(), 6);
    let after = fleet_signature_for([nested.clone()]);

    assert_ne!(before, after);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn background_content_fingerprint_tracks_same_size_rewrites() {
    let root = std::env::temp_dir().join(format!(
        "wayexpand-config-fingerprint-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&root).unwrap();
    let config = root.join("expansions.toml");
    fs::write(&config, "before").unwrap();
    let before = file_content_fingerprint(&config);
    fs::write(&config, "after!").unwrap();
    assert_eq!(fs::metadata(&config).unwrap().len(), 6);
    let after = file_content_fingerprint(&config);

    assert_ne!(before, after);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn fleet_signature_never_blocks_on_a_fifo_named_like_a_layer() {
    let root = std::env::temp_dir().join(format!(
        "wayexpand-fleet-fifo-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&root).unwrap();
    let fifo = root.join("hang.toml");
    let link = root.join("link.toml");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(status.success());
    std::os::unix::fs::symlink(&fifo, &link).unwrap();

    let (done, finished) = std::sync::mpsc::channel();
    let paths = vec![fifo.clone(), link.clone()];
    thread::spawn(move || {
        let _ = done.send(fleet_signature_for(paths));
    });
    // Without a writer, a blocking open of the FIFO never returns.
    assert!(
        finished.recv_timeout(Duration::from_secs(5)).is_ok(),
        "fleet integrity probe blocked on a FIFO"
    );
    fs::remove_dir_all(root).unwrap();
}

/// Writes a fixture with an explicit private mode.    /// Writes a fixture with an explicit private mode. Relying on the
/// ambient umask fails under a default of 002 (Debian/Ubuntu
/// user-private-group setups), where the file lands group-writable 0664
/// and `Config::load` correctly refuses to load it.
fn write_config(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn reload_preserves_window_context_for_app_filtered_expansions() {
    use wayexpand_core::WindowContext;

    let path = temporary_config();
    write_config(
        &path,
        "[[expansion]]\ntrigger = \":x\"\nreplacement = \"y\"\napp_filter = [\"app_id_exact:org.kde.kate\"]\n",
    );
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    config.engine.set_current_window(Some(WindowContext {
        app_id: Some("org.kde.kate".into()),
        title: None,
        instance_id: None,
    }));

    // Any reload -- including one an unrelated GUI edit would trigger --
    // must not forget the window the user is actually still in.
    write_config(
        &path,
        "[[expansion]]\ntrigger = \":x\"\nreplacement = \"z\"\napp_filter = [\"app_id_exact:org.kde.kate\"]\n",
    );
    config.reload_now();
    config.finish_pending_reload();
    assert!(config.healthy());

    let result = config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "z");
    let _ = fs::remove_file(path);
}

#[test]
fn profile_path_switch_discards_an_obsolete_in_flight_library() {
    let (directory, base_path) = isolated_temporary_config();
    let profiles = directory.join("profiles");
    fs::create_dir(&profiles).unwrap();
    fs::set_permissions(&profiles, fs::Permissions::from_mode(0o700)).unwrap();
    let obsolete = profiles.join("work.toml");
    let selected = profiles.join("support.toml");
    write_config(&base_path, &config_text("base"));
    write_config(&obsolete, &config_text("work"));
    write_config(&selected, &config_text("support"));
    let mut config =
        ReloadableConfig::load_with_policy(&base_path, OrganizationPolicy::default()).unwrap();

    config.switch_path(obsolete);
    config.switch_path(selected.clone());
    assert_eq!(config.status_state(), "loading");
    config.finish_pending_reload();

    assert_eq!(config.path(), selected);
    assert!(config.healthy());
    assert_eq!(config.status_state(), "ok");
    let result = config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "support");

    let invalid = profiles.join("invalid.toml");
    write_config(&invalid, "not valid = [toml");
    config.switch_path(invalid);
    assert_eq!(config.status_state(), "loading");
    config.finish_pending_reload();
    assert_eq!(config.status_state(), "reload-rejected");
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn non_fleet_load_applies_administrator_absolute_command_policy() {
    let path = temporary_config();
    write_config(
        &path,
        r#"
        [[expansion]]
        trigger = ":cmd"
        replacement = ""
        [expansion.command]
        program = "printf"
        args = ["ok"]
        "#,
    );
    let policy = OrganizationPolicy {
        safe_mode: true,
        require_absolute_commands: true,
        ..OrganizationPolicy::default()
    };

    let error = match ReloadableConfig::load_with_policy(&path, policy) {
        Ok(_) => panic!("non-fleet load must enforce the administrator policy"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("absolute path"));
    let _ = fs::remove_file(path);
}

#[test]
fn non_fleet_audit_policy_allows_relative_command_programs() {
    let path = temporary_config();
    write_config(
        &path,
        r#"
        [[expansion]]
        trigger = ":cmd"
        replacement = ""
        [expansion.command]
        program = "printf"
        args = ["ok"]
        "#,
    );
    let policy = OrganizationPolicy {
        safe_mode: false,
        require_absolute_commands: true,
        ..OrganizationPolicy::default()
    };

    let config = ReloadableConfig::load_with_policy(&path, policy).unwrap();
    assert!(config.healthy());
    let _ = fs::remove_file(path);
}

#[test]
fn valid_reload_replaces_active_engine() {
    let path = temporary_config();
    write_config(&path, &config_text("old"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    write_config(&path, &config_text("new replacement"));
    config.reload_now();
    config.finish_pending_reload();
    assert!(config.healthy());

    let result = config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "new replacement");
    let _ = fs::remove_file(path);
}

#[test]
fn reload_enforcing_unavailable_route_capability_disables_expansion_until_policy_relaxes() {
    use wayexpand_core::{InjectorCapabilities, InputSourceCapabilities};

    let path = temporary_config();
    write_config(&path, &config_text("old"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    config.set_route_capabilities(
        InjectorCapabilities::default(),
        InputSourceCapabilities::default(),
    );
    assert!(config
        .engine
        .process(InputEvent::Text(":".into()))
        .is_empty());

    // A restrictive embedded policy arrives through the ordinary reload path.
    // The route is non-atomic, so even explicit compatibility consent cannot
    // make it satisfy this new organization requirement.
    write_config(
        &path,
        "[settings]\ncompatibility_mode = \"tracked-focus\"\n[organization]\nsafe_mode = true\nrequire_atomic_replace = true\n[[expansion]]\ntrigger = \":x\"\nreplacement = \"restricted\"\n",
    );
    config.reload_now();
    config.finish_pending_reload();
    assert!(config.healthy());
    assert!(config.engine.backend_policy_blocked());
    assert!(config
        .engine
        .process(InputEvent::Text("x".into()))
        .is_empty());

    // The block is derived from the effective policy and route contract, so a
    // later valid policy relaxation clears it on the next atomic promotion.
    write_config(&path, &config_text("available again"));
    config.reload_now();
    config.finish_pending_reload();
    assert!(!config.engine.backend_policy_blocked());
    let result = config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "available again");
    let _ = fs::remove_file(path);
}

#[test]
fn applying_reload_records_the_worker_source_revision() {
    let path = temporary_config();
    write_config(&path, &config_text("old"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    let engine = ExpansionEngine::new(Config::parse(&config_text("new")).unwrap()).unwrap();
    let revision = SourceRevision {
        primary: file_stamp(&path),
        fleet: 0x51_7a_9e,
        inherited: None,
    };

    config.apply_reload(
        Ok(BuiltConfig {
            engine,
            config_fingerprint: "sha256:test-reload".to_owned(),
            expansions: 1,
            enabled_expansions: 1,
            disabled_expansions: 0,
            generate_only_expansions: 0,
        }),
        revision,
    );

    assert_eq!(config.source_revision, Some(revision));
    let _ = fs::remove_file(path);
}

#[test]
fn invalid_reload_keeps_previous_engine() {
    let path = temporary_config();
    write_config(&path, &config_text("stable"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    write_config(&path, "[[expansion]]\ntrigger = ");
    config.reload_now();
    config.finish_pending_reload();
    assert!(!config.healthy());

    let result = config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "stable");
    let _ = fs::remove_file(path);
}

#[test]
fn missing_file_keeps_previous_engine_and_reloads_when_restored() {
    let path = temporary_config();
    write_config(&path, &config_text("before outage"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    fs::remove_file(&path).unwrap();
    config.reload_now();
    config.finish_pending_reload();
    let result = config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "before outage");

    write_config(&path, &config_text("after restore"));
    config.reload_now();
    config.finish_pending_reload();
    assert!(config.healthy());
    let result = config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "after restore");
    let _ = fs::remove_file(path);
}

#[test]
fn command_workers_restart_after_every_reload_without_overlapping() {
    let path = temporary_config();
    write_config(&path, &command_config_text("old"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    assert!(config.start_async_workers(false));
    assert!(config.engine.async_commands_enabled());
    assert!(!config.engine.commands_disabled());
    for replacement in ["one", "two", "three"] {
        write_config(&path, &command_config_text(replacement));
        config.reload_now();
        config.finish_pending_reload();
        wait_for_command_workers(&mut config);
        assert!(config.engine.async_commands_enabled(), "{replacement}");
        assert!(!config.engine.commands_disabled(), "{replacement}");
    }
    let _ = fs::remove_file(path);
}

#[test]
fn plain_text_configs_do_not_start_or_churn_command_workers_on_reload() {
    let path = temporary_config();
    write_config(&path, &config_text("old"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    assert!(config.start_async_workers(false));
    assert!(!config.engine.async_commands_enabled());

    for replacement in ["one", "two", "three"] {
        write_config(&path, &config_text(replacement));
        config.reload_now();
        config.finish_pending_reload();
        assert!(!config.engine.async_commands_enabled(), "{replacement}");
        assert!(!config.engine.commands_disabled(), "{replacement}");
    }
    let _ = fs::remove_file(path);
}

#[test]
fn commands_disabled_by_a_failed_worker_start_come_back_on_retry() {
    let path = temporary_config();
    write_config(&path, &command_config_text("old"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    // As after a failed start: commands off and a retry scheduled.
    config.async_workers = true;
    config.engine.set_commands_disabled(true);
    config.worker_retry_at = Some(Instant::now());
    config.retry_async_workers();
    assert!(config.engine.async_commands_enabled());
    assert!(!config.engine.commands_disabled());
    assert_eq!(config.worker_retry_at, None);

    // A reload after a failure also starts them, instead of carrying
    // the disabled state forward as it used to.
    config.engine.set_commands_disabled(true);
    write_config(&path, &command_config_text("new"));
    config.reload_now();
    config.finish_pending_reload();
    wait_for_command_workers(&mut config);
    assert!(config.engine.async_commands_enabled());
    assert!(!config.engine.commands_disabled());
    let _ = fs::remove_file(path);
}

#[test]
fn an_enforced_command_policy_survives_reloads() {
    let path = temporary_config();
    write_config(&path, &command_config_text("old"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    assert!(config.start_async_workers(true));
    assert!(config.engine.commands_disabled());
    write_config(&path, &command_config_text("new"));
    config.reload_now();
    config.finish_pending_reload();
    assert!(config.engine.commands_disabled());
    let deadline = Instant::now() + WATCHER_DEADLINE;
    while !config.engine.async_commands_enabled() {
        assert!(
            Instant::now() < deadline,
            "restricted workers did not restart"
        );
        config.retry_async_workers();
        thread::sleep(Duration::from_millis(2));
    }
    assert!(config.engine.async_commands_enabled());
    let _ = fs::remove_file(path);
}

#[test]
fn a_reload_is_built_off_the_caller_and_swapped_in_later() {
    let path = temporary_config();
    write_config(&path, &config_text("old"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    let waker = crate::waker::Waker::new().unwrap();
    config.set_waker(waker.clone());
    write_config(&path, &config_text("new"));

    config.reload_now();
    // The build runs elsewhere; until it is collected, typing keeps
    // using the running engine instead of waiting for it.
    assert!(config.in_flight.is_some());
    let result = config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "old");

    config.finish_pending_reload();
    let result = config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "new");
    assert!(config.healthy());
    let _ = fs::remove_file(path);
}

#[test]
fn state_changed_while_a_reload_builds_carries_into_the_new_engine() {
    let path = temporary_config();
    write_config(&path, &config_text("old"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    write_config(&path, &config_text("new"));

    config.reload_now();
    // Paused after the build started: the swap must not resume matching.
    config.engine.process(InputEvent::PauseChanged(true));
    config.finish_pending_reload();
    assert!(config
        .engine
        .process(InputEvent::Text(":x".into()))
        .is_empty());
    config.engine.process(InputEvent::PauseChanged(false));
    let result = config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "new");
    let _ = fs::remove_file(path);
}

#[test]
fn a_change_during_a_reload_is_built_after_it() {
    let path = temporary_config();
    write_config(&path, &config_text("old"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    write_config(&path, &config_text("first"));

    // Hand the reactor a completed first-generation build that has not
    // been collected yet. This makes the reload overlap deterministic:
    // the next request must queue a rebuild instead of racing a worker
    // thread that might finish before the second edit.
    let (sender, result) = mpsc::sync_channel(1);
    assert!(sender.send(ConfigWorkResult::Stale).is_ok());
    config.in_flight = Some(InFlightReload {
        result,
        path: path.clone(),
    });

    write_config(&path, &config_text("second"));
    config.reload_now();
    assert!(config.rebuild_after_in_flight);
    config.finish_pending_reload();
    let result = config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "second");
    let _ = fs::remove_file(path);
}

#[test]
fn a_completed_stale_snapshot_is_not_promoted() {
    let path = temporary_config();
    write_config(&path, &config_text("old"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();

    write_config(&path, &config_text("first"));
    let (sender, result) = mpsc::sync_channel(1);
    assert!(sender.send(ConfigWorkResult::Stale).is_ok());
    config.in_flight = Some(InFlightReload {
        result,
        path: path.clone(),
    });

    // The worker has completed a valid build, but the source changes
    // before the reactor gets a chance to collect and promote it.
    write_config(&path, &config_text("second"));
    config.collect_reload();
    assert!(config.in_flight.is_some());
    let still_active = config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap();
    assert_eq!(still_active.insert, "old");

    config.finish_pending_reload();
    let current = config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap();
    assert_eq!(current.insert, "second");
    let _ = fs::remove_file(path);
}

#[test]
fn in_place_same_size_edit_is_detected() {
    let path = temporary_config();
    write_config(&path, &config_text("old"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    write_config(&path, &config_text("new"));
    let deadline = Instant::now() + WATCHER_DEADLINE;
    let result = loop {
        config.reload_if_changed();
        let result = config
            .engine
            .process(InputEvent::Text(":x".into()))
            .pop()
            .unwrap();
        if result.insert == "new" {
            break result;
        }
        assert!(
            Instant::now() < deadline,
            "filesystem change was not observed"
        );
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(result.insert, "new");
    let _ = fs::remove_file(path);
}

#[test]
fn atomic_replacement_is_detected_by_watching_the_parent_directory() {
    let path = temporary_config();
    write_config(&path, &config_text("old"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    let replacement = path.with_extension("replacement");
    write_config(&replacement, &config_text("new"));
    fs::rename(&replacement, &path).unwrap();

    let deadline = Instant::now() + WATCHER_DEADLINE;
    loop {
        config.reload_if_changed();
        let result = config
            .engine
            .process(InputEvent::Text(":x".into()))
            .pop()
            .unwrap();
        if result.insert == "new" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "atomic replacement was not observed"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let _ = fs::remove_file(path);
}

#[test]
fn rapid_atomic_saves_promote_the_latest_valid_configuration() {
    let (directory, path, mut config) = watched_test_config();
    // Without a watcher (for example with the inotify instance limit
    // exhausted by parallel test runs) only the integrity poll notices the
    // saves. Then drive that poll instead: the latest save must still win.
    let polling = config._watcher.is_none();
    let poll_now = |config: &mut ReloadableConfig| {
        if polling {
            config.last_integrity_check = Instant::now() - INTEGRITY_CHECK_INTERVAL;
        }
    };
    for replacement in ["first", "second", "final"] {
        let temporary = directory.join("config.toml.tmp");
        write_config(&temporary, &config_text(replacement));
        fs::rename(&temporary, &path).unwrap();
        // Give the watcher a chance to mark the source dirty while reload
        // work can still be in flight. The reload path must not promote an
        // older snapshot over a newer atomic save.
        thread::sleep(Duration::from_millis(20));
        poll_now(&mut config);
        config.reload_if_changed();
    }

    let deadline = Instant::now() + WATCHER_DEADLINE;
    loop {
        poll_now(&mut config);
        config.reload_if_changed();
        config.finish_pending_reload();
        let result = config
            .engine
            .process(InputEvent::Text(":x".into()))
            .pop()
            .unwrap();
        if result.insert == "final" && config.healthy() {
            break;
        }
        // Which stage stalled: the watcher, the worker, or promotion.
        assert!(
            Instant::now() < deadline,
            "latest atomic save was not loaded: insert={:?} healthy={} watcher={} \
             dirty={} debounce_pending={} in_flight={} rebuild_after_in_flight={} \
             retry_due_at_set={}",
            result.insert,
            config.healthy(),
            config._watcher.is_some(),
            config.watch_dirty.load(Ordering::Acquire),
            config.watch_check_after.is_some(),
            config.in_flight.is_some(),
            config.rebuild_after_in_flight,
            config.retry_state.retry_at.is_some(),
        );
        thread::sleep(Duration::from_millis(10));
    }
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn invalid_configuration_followed_by_atomic_valid_save_recovers_without_restart() {
    let (directory, path, mut config) = watched_test_config();
    let temporary = directory.join("config.toml.tmp");
    write_config(&temporary, "[[expansion]]\ntrigger = ");
    fs::rename(&temporary, &path).unwrap();

    let rejected_deadline = Instant::now() + WATCHER_DEADLINE;
    while config.status_state() != "reload-rejected" {
        config.reload_if_changed();
        config.finish_pending_reload();
        assert!(
            Instant::now() < rejected_deadline,
            "invalid atomic save was not reported"
        );
        thread::sleep(Duration::from_millis(10));
    }

    write_config(&temporary, &config_text("recovered"));
    fs::rename(&temporary, &path).unwrap();
    let recovered_deadline = Instant::now() + WATCHER_DEADLINE;
    loop {
        config.reload_if_changed();
        config.finish_pending_reload();
        let result = config
            .engine
            .process(InputEvent::Text(":x".into()))
            .pop()
            .unwrap();
        if config.healthy() && result.insert == "recovered" {
            break;
        }
        assert!(
            Instant::now() < recovered_deadline,
            "valid atomic save did not recover after rejection"
        );
        thread::sleep(Duration::from_millis(10));
    }
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn only_changes_to_configuration_paths_request_a_rescan() {
    use notify::event::{AccessKind, AccessMode, CreateKind, EventKind, ModifyKind};
    let filter = WatchFilter {
        files: vec![PathBuf::from("/c/config.toml")],
        trees: vec![PathBuf::from("/c/snippets.d")],
    };
    let event = |kind, path: &str| Ok(notify::Event::new(kind).add_path(path.into()));
    let config = "/c/config.toml";
    let rescan = |event| event_requests_rescan(&event, &filter);
    assert!(!rescan(event(
        EventKind::Access(AccessKind::Open(AccessMode::Any)),
        config
    )));
    assert!(!rescan(event(
        EventKind::Access(AccessKind::Close(AccessMode::Read)),
        config
    )));
    assert!(rescan(event(
        EventKind::Access(AccessKind::Close(AccessMode::Write)),
        config
    )));
    assert!(rescan(event(EventKind::Modify(ModifyKind::Any), config)));
    assert!(rescan(event(
        EventKind::Create(CreateKind::File),
        "/c/snippets.d/work.toml"
    )));
    // Other files in the watched directory, such as usage statistics.
    assert!(!rescan(event(
        EventKind::Modify(ModifyKind::Any),
        "/c/usage-stats.json"
    )));
    assert!(!rescan(event(
        EventKind::Create(CreateKind::File),
        "/c/.config.toml.tmp.1"
    )));
    // Unattributable events and lost events still rescan.
    assert!(rescan(Ok(notify::Event::new(EventKind::Any))));
    assert!(rescan(Err(notify::Error::generic("lost"))));
}

/// A private watched directory: other tests writing their configs into the
/// shared temporary directory must not be visible to this one. It is 0700
/// because the loader refuses a group-writable parent.
fn watched_test_config() -> (PathBuf, PathBuf, ReloadableConfig) {
    let directory = temporary_config().with_extension("d");
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.join("config.toml");
    write_config(&path, &config_text("old"));
    let config = ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    // Let events from the initial write and load drain.
    thread::sleep(Duration::from_millis(200));
    config.watch_dirty.store(false, Ordering::Release);
    (directory, path, config)
}

/// Whether `:x` currently expands to `expected`.
fn inserts(config: &mut ReloadableConfig, expected: &str) -> bool {
    config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap()
        .insert
        == expected
}

/// Drive the reload loop with the integrity poll held off until `:x` expands
/// to `expected`, or fail with `what` after WATCHER_DEADLINE.
fn wait_for_insert_without_polling(config: &mut ReloadableConfig, expected: &str, what: &str) {
    let deadline = Instant::now() + WATCHER_DEADLINE;
    loop {
        config.last_integrity_check = Instant::now();
        config.reload_if_changed();
        config.finish_pending_reload();
        if inserts(config, expected) && config.healthy() {
            return;
        }
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn save_atomically(directory: &Path, path: &Path, replacement: &str) {
    let temporary = directory.join("config.toml.tmp");
    write_config(&temporary, &config_text(replacement));
    fs::rename(&temporary, path).unwrap();
}

/// WX-1226E-04, WX-1226F-04: a watcher that could not be started (for
/// example with the inotify instance limit exhausted) is tried again, an
/// edit saved while there was none is applied as soon as one starts, and
/// later edits arrive through it, all with the integrity poll held off.
#[test]
fn a_configuration_watcher_that_could_not_start_is_started_again() {
    let (directory, path, mut config) = watched_test_config();
    assert!(
        config._watcher.is_some(),
        "the configuration watcher did not start"
    );
    // Model a failed start whose retry is not due yet: nothing is tried.
    config._watcher = None;
    config.watcher_retry_at = Some(Instant::now() + Duration::from_secs(3600));
    config.last_integrity_check = Instant::now();
    config.reload_if_changed();
    config.finish_pending_reload();
    assert!(config.watcher_update.is_none());
    assert!(config._watcher.is_none());
    // Let the dropped watcher's event thread stop before the save.
    thread::sleep(Duration::from_millis(200));
    config.watch_dirty.store(false, Ordering::Release);

    // Saved while there is no watcher: with the poll held off, nothing
    // applies it.
    save_atomically(&directory, &path, "saved-while-polling");
    for _ in 0..30 {
        config.last_integrity_check = Instant::now();
        config.reload_if_changed();
        config.finish_pending_reload();
        thread::sleep(Duration::from_millis(10));
    }
    assert!(inserts(&mut config, "old"));

    // Once due, a new watcher starts and the missed save is applied at once.
    config.watcher_retry_at = Some(Instant::now());
    wait_for_insert_without_polling(
        &mut config,
        "saved-while-polling",
        "the save made without a watcher was not applied when one started",
    );
    assert!(config._watcher.is_some());
    assert_eq!(config.watcher_retry_at, None);

    // The new watcher delivers the next save.
    thread::sleep(Duration::from_millis(200));
    save_atomically(&directory, &path, "rewatched");
    wait_for_insert_without_polling(
        &mut config,
        "rewatched",
        "the restarted watcher did not deliver the save",
    );
    let _ = fs::remove_dir_all(directory);
}

/// A fleet layer directory created after the watcher started (the first
/// `wayexpand sync` creates the user's `snippets.d`), or removed and
/// recreated, had no watch, so edits in it waited for the integrity poll
/// until the daemon restarted. The comparison sees each change.
#[test]
fn fleet_directory_changes_are_detected() {
    let root = temporary_config().with_extension("d");
    fs::create_dir(&root).unwrap();
    let layer = root.join("snippets.d");
    let watcher = ConfigWatcher {
        _watcher: notify::recommended_watcher(|_: notify::Result<notify::Event>| {}).unwrap(),
        complete: true,
        fleet_directories: vec![(layer.clone(), files::directory_identity(&layer))],
        config_path: root.join("missing.toml"),
        resolved_parent: None,
        primary_path: None,
        resolved_primary_parent: None,
    };
    assert!(!watcher.layout_changed(), "still missing");
    fs::create_dir(&layer).unwrap();
    assert!(watcher.layout_changed(), "created");

    let watcher = ConfigWatcher {
        fleet_directories: vec![(layer.clone(), files::directory_identity(&layer))],
        ..watcher
    };
    assert!(!watcher.layout_changed(), "unchanged");
    // Keep the old inode alive so the new directory cannot reuse it.
    fs::rename(&layer, root.join("snippets.d.old")).unwrap();
    fs::create_dir(&layer).unwrap();
    assert!(watcher.layout_changed(), "recreated");
    fs::remove_dir(&layer).unwrap();
    assert!(watcher.layout_changed(), "removed");
    let _ = fs::remove_dir_all(root);
}

/// A symlinked library re-pointed into another directory was read from
/// there, but edits in that directory waited for the integrity poll: only
/// the old target's directory was watched. The watcher is replaced, and the
/// new one delivers the next save in the new directory.
#[test]
fn a_library_symlink_re_pointed_to_another_directory_is_watched_there() {
    let root = temporary_config().with_extension("d");
    let (first, second) = (root.join("first"), root.join("second"));
    for directory in [&root, &first, &second] {
        fs::create_dir(directory).unwrap();
        fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    write_config(&first.join("config.toml"), &config_text("first"));
    write_config(&second.join("config.toml"), &config_text("second"));
    let link = root.join("config.toml");
    std::os::unix::fs::symlink(first.join("config.toml"), &link).unwrap();
    let mut config =
        ReloadableConfig::load_with_policy(&link, OrganizationPolicy::default()).unwrap();
    assert!(inserts(&mut config, "first"));
    assert!(!config._watcher.as_ref().unwrap().layout_changed());

    let staged = root.join("config.toml.new");
    std::os::unix::fs::symlink(second.join("config.toml"), &staged).unwrap();
    fs::rename(&staged, &link).unwrap();
    assert!(config._watcher.as_ref().unwrap().layout_changed());
    config.fleet_check_at = Instant::now();
    wait_for_insert_without_polling(
        &mut config,
        "second",
        "the re-pointed library was not loaded",
    );
    let deadline = Instant::now() + WATCHER_DEADLINE;
    while config.watcher_update.is_some() || config._watcher.as_ref().unwrap().layout_changed() {
        assert!(
            Instant::now() < deadline,
            "no watcher for the new directory"
        );
        config.last_integrity_check = Instant::now();
        config.reload_if_changed();
        config.finish_pending_reload();
        thread::sleep(Duration::from_millis(10));
    }

    // An edit in the new target's directory arrives through the watcher.
    thread::sleep(Duration::from_millis(200));
    save_atomically(&second, &second.join("config.toml"), "edited-in-second");
    wait_for_insert_without_polling(
        &mut config,
        "edited-in-second",
        "an edit in the re-pointed library's directory was not delivered",
    );
    let _ = fs::remove_dir_all(root);
}

/// A complete watcher whose fleet layer directories changed is replaced
/// (no more than every FLEET_LAYOUT_CHECK_INTERVAL), and the new watcher
/// asks for a rescan when it is installed.
#[test]
fn a_complete_watcher_is_replaced_when_a_fleet_directory_appears() {
    let (directory, _path, mut config) = watched_test_config();
    let layer = directory.join("layer");
    config
        ._watcher
        .as_mut()
        .expect("the configuration watcher did not start")
        .fleet_directories = vec![(layer.clone(), None)];
    config.last_integrity_check = Instant::now();

    // Unchanged, or not due: nothing is started.
    config.fleet_check_at = Instant::now();
    config.reload_if_changed();
    assert!(config.watcher_update.is_none());
    fs::create_dir(&layer).unwrap();
    config.reload_if_changed();
    assert!(config.watcher_update.is_none(), "checked before it was due");

    config.fleet_check_at = Instant::now();
    config.reload_if_changed();
    assert!(
        config.watcher_update.is_some(),
        "no new watcher was started"
    );
    let deadline = Instant::now() + WATCHER_DEADLINE;
    while config.watcher_update.is_some() {
        assert!(
            Instant::now() < deadline,
            "the new watcher was not installed"
        );
        config.last_integrity_check = Instant::now();
        config.collect_watcher_update();
        thread::sleep(Duration::from_millis(10));
    }
    let installed = config._watcher.as_ref().expect("no watcher installed");
    assert!(installed.complete);
    assert!(!installed.layout_changed());
    assert!(
        config.watch_dirty.load(Ordering::Acquire),
        "no rescan requested"
    );
    let _ = fs::remove_dir_all(directory);
}

/// WX-1226F-01: after a library switch, an edit saved between the new
/// library's load and its watcher attaching is applied when the watcher
/// attaches, not at the next integrity poll.
#[test]
fn an_edit_before_a_switched_library_watcher_attaches_is_applied() {
    let (directory, _path, mut config) = watched_test_config();
    let second_directory = temporary_config().with_extension("d");
    fs::create_dir(&second_directory).unwrap();
    fs::set_permissions(&second_directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    let second = second_directory.join("config.toml");
    write_config(&second, &config_text("second"));

    config.switch_path(second.clone());
    // Hold the watcher handoff: the worker's own result is dropped, and the
    // test attaches a watcher itself once the edit below has been saved.
    let (handoff, receiver) = mpsc::sync_channel(1);
    config.watcher_update = Some(receiver);
    wait_for_insert_without_polling(&mut config, "second", "the switched library was not loaded");
    assert!(config._watcher.is_none());

    save_atomically(&second_directory, &second, "edited-before-attach");
    thread::sleep(Duration::from_millis(100));
    let watcher =
        start_config_watcher(&second, None, config.fleet, Arc::clone(&config.watch_dirty));
    assert!(watcher.is_some(), "the configuration watcher did not start");
    handoff.send((second.clone(), watcher)).unwrap();
    wait_for_insert_without_polling(
        &mut config,
        "edited-before-attach",
        "an edit saved before the switched library's watcher attached was not applied",
    );
    let _ = fs::remove_dir_all(directory);
    let _ = fs::remove_dir_all(second_directory);
}

#[test]
fn reading_the_watched_config_does_not_mark_it_dirty() {
    let (directory, path, config) = watched_test_config();
    if config._watcher.is_some() {
        let _ = fs::read(&path).unwrap();
        thread::sleep(Duration::from_millis(200));
        assert!(!config.watch_dirty.load(Ordering::Acquire));
    }
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn writing_a_sibling_file_does_not_mark_the_config_dirty() {
    let (directory, path, config) = watched_test_config();
    if config._watcher.is_some() {
        fs::write(directory.join("usage-stats.json"), "{}").unwrap();
        thread::sleep(Duration::from_millis(200));
        assert!(!config.watch_dirty.load(Ordering::Acquire));

        write_config(&path, &config_text("new"));
        thread::sleep(Duration::from_millis(200));
        assert!(config.watch_dirty.load(Ordering::Acquire));
    }
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn watcher_event_reloads_when_metadata_stamp_is_unchanged() {
    let path = temporary_config();
    write_config(&path, &config_text("old"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();

    // Model a filesystem whose timestamp granularity leaves the metadata
    // stamp unchanged after an in-place write. The watcher notification
    // must still cause a background read and validated engine swap.
    write_config(&path, &config_text("new"));
    config.watch_check_after = Some(Instant::now() - WATCH_DEBOUNCE);
    config.watch_dirty.store(true, Ordering::Release);
    config.reload_if_changed();
    config.finish_pending_reload();

    let result = config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "new");
    let _ = fs::remove_file(path);
}

#[test]
fn consistent_load_returns_the_stamp_for_the_loaded_file() {
    let path = temporary_config();
    write_config(&path, &config_text("stable read"));

    let (_config, stamp, _source) = load_consistent(&path).unwrap();
    assert_eq!(stamp, file_stamp(&path));

    let _ = fs::remove_file(path);
}

#[test]
fn unchanged_configuration_does_not_scan_until_integrity_deadline() {
    let (directory, path) = isolated_temporary_config();
    write_config(&path, &config_text("stable metadata"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();

    // The watcher is asynchronous and can keep delivering/coalescing its
    // initial directory event while other tests are creating temporary
    // configs. This test covers the integrity-polling path, not watcher
    // startup, so establish the steady-state inputs directly.
    config.watch_check_after = None;
    config.watch_dirty.store(false, Ordering::Release);

    let revision = config.source_revision.unwrap();
    config.last_integrity_check = Instant::now();
    config.reload_if_changed();
    assert_eq!(config.source_revision, Some(revision));
    assert!(config.watch_check_after.is_none());
    let _ = fs::remove_file(&path);
    let filename = path.file_name().unwrap().to_string_lossy();
    let _ = fs::remove_file(directory.join(format!(".{filename}.wayexpand.lock")));
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn integrity_fallback_detects_changes_when_no_watch_event_arrives() {
    let path = temporary_config();
    write_config(&path, &config_text("old"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    write_config(&path, &config_text("new"));
    config.last_integrity_check = Instant::now() - INTEGRITY_CHECK_INTERVAL;
    config.watch_dirty.store(false, Ordering::Release);
    config.reload_if_changed();
    config.finish_pending_reload();

    let result = config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "new");
    let _ = fs::remove_file(path);
}

#[test]
fn reload_while_a_command_runs_drops_its_result_and_keeps_typing_working() {
    let path = temporary_config();
    let release_child = path.with_extension("release-child");
    let child_side_effect = path.with_extension("child-side-effect");
    let release_child_arg = release_child.display();
    let child_side_effect_arg = child_side_effect.display();
    let slow = format!(
        "[[expansion]]\ntrigger = \":slow\"\nreplacement = \"\"\n\
         [expansion.command]\nprogram = \"/bin/sh\"\n\
         args = [\"-c\", \"while [ ! -e {release_child_arg} ]; do sleep 0.01; done; printf command-output; printf side-effect > {child_side_effect_arg}\"]\ntimeout_ms = 5000\n"
    );
    write_config(&path, &format!("{slow}{}", config_text("before")));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    assert!(config.engine.enable_async_commands());

    assert!(config
        .engine
        .process(InputEvent::Text(":slow".into()))
        .is_empty());
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while config.engine.command_metrics().command_in_flight == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "command did not start"
        );
        std::thread::sleep(Duration::from_millis(2));
    }

    // Reload a changed snippet while the command runs, and keep typing.
    write_config(&path, &format!("{slow}{}", config_text("after")));
    config.reload_now();
    config.finish_pending_reload();
    let typed = config.engine.process(InputEvent::Text(":x".into()));
    assert_eq!(typed.len(), 1);
    assert_eq!(typed[0].insert, "after");

    // The new worker pool is not enabled until the old engine has shut down.
    // That gives the test a synchronization point proving the old process
    // supervisor has observed cancellation before its side effect is released.
    wait_for_command_workers(&mut config);
    assert!(
        !child_side_effect.exists(),
        "the retired command process survived reload and performed its delayed side effect"
    );
    assert!(config.engine.drain_completed_commands().is_empty());

    // The reloaded engine still runs commands once the test releases its child.
    fs::write(&release_child, "release").unwrap();
    assert!(config
        .engine
        .process(InputEvent::Text(":slow".into()))
        .is_empty());
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let completed = loop {
        if let Some(result) = config.engine.drain_completed_commands().pop() {
            break result;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "reloaded command did not complete"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(completed.insert, "command-output");
    let _ = fs::remove_file(release_child);
    let _ = fs::remove_file(child_side_effect);
    let _ = fs::remove_file(path);
}

#[test]
fn reload_does_not_wait_for_a_blocked_command_worker_on_the_reactor() {
    let slow = "[[expansion]]\ntrigger = \":slow\"\nreplacement = \"\"\n\
                [expansion.command]\nprogram = \"/bin/sh\"\n\
                args = [\"-c\", \"sleep 10; printf stale-output\"]\ntimeout_ms = 5000\n";
    let path = temporary_config();
    write_config(&path, &format!("{slow}{}", config_text("before")));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    assert!(config.start_async_workers(false));
    assert!(config
        .engine
        .process(InputEvent::Text(":slow".into()))
        .is_empty());

    let deadline = Instant::now() + Duration::from_secs(2);
    while config.engine.command_metrics().command_in_flight == 0 {
        assert!(Instant::now() < deadline, "blocked command did not start");
        thread::sleep(Duration::from_millis(2));
    }

    write_config(&path, &config_text("reloaded"));
    config.reload_now();
    let mut slowest_reactor_turn = Duration::ZERO;
    // The worker's own speed is not under test (a loaded machine can take
    // seconds); each reactor turn staying short is.
    let deadline = Instant::now() + WATCHER_DEADLINE;
    while config.in_flight.is_some() {
        let turn_started = Instant::now();
        config.collect_reload();
        slowest_reactor_turn = slowest_reactor_turn.max(turn_started.elapsed());
        assert!(Instant::now() < deadline, "reload did not finish");
        if config.in_flight.is_some() {
            thread::sleep(Duration::from_millis(1));
        }
    }
    assert!(
        slowest_reactor_turn < Duration::from_millis(150),
        "reload application blocked the input reactor for {slowest_reactor_turn:?}"
    );

    let input_started = Instant::now();
    let typed = config.engine.process(InputEvent::Text(":x".into()));
    assert!(
        input_started.elapsed() < Duration::from_millis(150),
        "input processing waited for old worker teardown"
    );
    assert_eq!(typed[0].insert, "reloaded");
    assert!(
        !config.engine.async_commands_enabled(),
        "a text-only reload should not restart command workers"
    );
    assert!(config.engine.drain_completed_commands().is_empty());
    let _ = fs::remove_file(path);
}

#[test]
fn reload_preserves_runtime_safety_state() {
    // CRITICAL P0 SECURITY TEST: Verify that config reloads do NOT
    // lose sensitive_focus, user_paused, or composition state.
    //
    // A fresh ExpansionEngine defaults both to false, meaning:
    // - If sensitive_focus was true (password field), a reload would
    //   resume matching in that field until the next compositor event.
    // - If user_paused was true, a reload would appear to resume matching
    //   despite the control API still reporting pause.
    //
    // Composition state is equally critical: matching during a dead-key,
    // Compose, or IME preedit can corrupt the user's in-progress text.
    let path = temporary_config();
    write_config(&path, &config_text("initial"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();

    // Simulate entering a sensitive field and pausing the user.
    config.engine.set_sensitive_focus(true);
    config.engine.set_user_paused(true);
    config.engine.set_composition_active(true);
    assert!(config.engine.is_sensitive_focus());
    assert!(config.engine.is_user_paused());
    assert!(config.engine.is_composition_active());

    // Trigger a reload (e.g., from a GUI save).
    write_config(&path, &config_text("reloaded"));
    config.reload_now();
    config.finish_pending_reload();
    assert!(config.healthy());

    // CRITICAL: These states MUST be preserved across the reload.
    assert!(
        config.engine.is_sensitive_focus(),
        "sensitive_focus lost on reload - password field protection bypassed!"
    );
    assert!(
        config.engine.is_user_paused(),
        "user_paused lost on reload - pause state lost!"
    );
    assert!(
        config.engine.is_composition_active(),
        "composition_active lost on reload - matching resumed during preedit!"
    );
    let _ = fs::remove_file(path);
}

#[test]
fn composition_state_survives_reload_until_preedit_ends() {
    let path = temporary_config();
    write_config(&path, &config_text("initial"));
    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();

    config
        .engine
        .process(InputEvent::CompositionChanged { active: true });
    write_config(&path, &config_text("reloaded"));
    config.reload_now();
    config.finish_pending_reload();

    assert!(config.engine.is_composition_active());
    assert!(
        config
            .engine
            .process(InputEvent::Text(":x".into()))
            .is_empty(),
        "reload must not resume matching during active composition"
    );

    config
        .engine
        .process(InputEvent::CompositionChanged { active: false });
    let results = config.engine.process(InputEvent::Text(":x".into()));
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].insert, "reloaded");
    let _ = fs::remove_file(path);
}

#[test]
fn reload_diagnostics_do_not_echo_configuration_details() {
    let error = anyhow::Error::new(ConfigError::DuplicateTrigger {
        trigger: ":secret-trigger".into(),
        first: 1,
        second: 2,
    });
    let summary = safe_reload_error(&error);
    assert_eq!(summary, "duplicate trigger in expansions 1 and 2");
    assert!(!summary.contains("secret-trigger"));
}

/// A watcher that could not watch every configuration directory (here a
/// symlinked library's real directory, which inotify may not read) was
/// reported as active and never retried, leaving edits there to the
/// integrity poll for good. It is reported as partial, a retry that is
/// still partial keeps it, and one that covers everything replaces it.
#[test]
fn a_partial_configuration_watcher_is_retried_until_complete() {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        // Directory permissions do not restrict root.
        return;
    }
    let base = temporary_config().with_extension("d");
    let (links, real) = (base.join("links"), base.join("real"));
    fs::create_dir_all(&links).unwrap();
    fs::create_dir_all(&real).unwrap();
    // Private whatever the umask: under umask 0002 these would be 0775,
    // which configuration loading rightly refuses.
    for dir in [&base, &links, &real] {
        fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    // A failed assertion must not leave `real` search-only: nothing could
    // then delete it, not even `rm -rf`.
    struct Cleanup(PathBuf, PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.1, std::fs::Permissions::from_mode(0o700));
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(base.clone(), real.clone());
    let target = real.join("config.toml");
    write_config(&target, &config_text("old"));
    let path = links.join("config.toml");
    std::os::unix::fs::symlink(&target, &path).unwrap();
    // Search permission only: the library resolves and reads, but its
    // directory cannot be watched.
    fs::set_permissions(&real, std::fs::Permissions::from_mode(0o100)).unwrap();

    let mut config =
        ReloadableConfig::load_with_policy(&path, OrganizationPolicy::default()).unwrap();
    assert!(
        config
            ._watcher
            .as_ref()
            .is_some_and(|watcher| !watcher.complete),
        "the watcher should run but be partial"
    );
    let first_retry = config.watcher_retry_at.expect("a retry is scheduled");

    let retry_now = |config: &mut ReloadableConfig| {
        config.watcher_retry_at = Some(Instant::now());
        config.reload_if_changed();
        let deadline = Instant::now() + WATCHER_DEADLINE;
        while config.watcher_update.is_some() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
            config.reload_if_changed();
        }
        config.finish_pending_reload();
        assert!(config.watcher_update.is_none(), "the retry did not finish");
    };

    // Still partial: the current watcher is kept and the retry rescheduled.
    retry_now(&mut config);
    assert!(config
        ._watcher
        .as_ref()
        .is_some_and(|watcher| !watcher.complete));
    assert!(config.watcher_retry_at.is_some_and(|at| at > first_retry));

    // The directory becomes watchable: the next retry installs a complete
    // watcher and stops retrying.
    fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();
    retry_now(&mut config);
    assert!(config
        ._watcher
        .as_ref()
        .is_some_and(|watcher| watcher.complete));
    assert_eq!(config.watcher_retry_at, None);
}

/// WX-1229C-05: a profile is served with the primary library's
/// installation settings, so a profile written before IBus terminal
/// support or terminal paste was set up cannot turn them off for its
/// applications; the profile's own snippets and library settings stay.
/// Editing the primary's installation settings rebuilds the served profile.
#[test]
fn a_profile_inherits_the_primary_installation_settings() {
    let (directory, base_path) = isolated_temporary_config();
    let profiles = directory.join("profiles");
    fs::create_dir(&profiles).unwrap();
    fs::set_permissions(&profiles, fs::Permissions::from_mode(0o700)).unwrap();
    let profile = profiles.join("work.toml");
    write_config(
        &base_path,
        &format!(
            "[settings]\nibus_terminal_preedit = true\nterminal_paste = \"always\"\nmax_buffer_chars = 64\n{}",
            config_text("base")
        ),
    );
    write_config(
        &profile,
        &format!(
            "[settings]\nibus_terminal_preedit = false\nterminal_paste = \"off\"\nmax_buffer_chars = 96\n{}",
            config_text("work")
        ),
    );
    let mut config =
        ReloadableConfig::load_with_policy(&base_path, OrganizationPolicy::default()).unwrap();
    config.switch_path(profile.clone());
    config.finish_pending_reload();
    assert!(config.healthy());
    assert!(config.engine.ibus_terminal_preedit());
    assert_eq!(
        config.engine.terminal_paste(),
        wayexpand_core::TerminalPaste::Always
    );
    // Library settings and snippets are the profile's own.
    assert_eq!(config.engine.max_buffer_chars(), 96);
    let result = config
        .engine
        .process(InputEvent::Text(":x".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "work");

    // The primary's installation settings change: the profile follows.
    write_config(
        &base_path,
        &format!(
            "[settings]\nibus_terminal_preedit = false\nterminal_paste = \"off\"\n{}",
            config_text("base")
        ),
    );
    config.reload_now();
    config.finish_pending_reload();
    assert!(!config.engine.ibus_terminal_preedit());
    assert_eq!(
        config.engine.terminal_paste(),
        wayexpand_core::TerminalPaste::Off
    );

    // A primary that cannot be loaded fails the profile closed.
    write_config(&base_path, "not valid = [toml");
    config.reload_now();
    config.finish_pending_reload();
    assert_eq!(config.status_state(), "reload-rejected");
    fs::remove_dir_all(directory).unwrap();
}

/// WX-1230F-07: a served profile replaced by a link to a valid library is
/// refused, not read through: its snippets are never sourced, and the
/// profile fails closed. The primary keeps its symlink support.
#[test]
fn a_profile_replaced_by_a_link_is_not_served() {
    let (directory, base_path) = isolated_temporary_config();
    let profiles = directory.join("profiles");
    fs::create_dir(&profiles).unwrap();
    fs::set_permissions(&profiles, fs::Permissions::from_mode(0o700)).unwrap();
    write_config(&base_path, &config_text("base"));
    let outside = directory.join("outside.toml");
    write_config(&outside, &config_text("outside"));
    let profile = profiles.join("work.toml");
    write_config(&profile, &config_text("work"));
    let mut config =
        ReloadableConfig::load_with_policy(&base_path, OrganizationPolicy::default()).unwrap();
    config.switch_path(profile.clone());
    config.finish_pending_reload();
    assert!(config.healthy());

    fs::remove_file(&profile).unwrap();
    std::os::unix::fs::symlink(&outside, &profile).unwrap();
    config.reload_now();
    config.finish_pending_reload();
    assert_eq!(config.status_state(), "reload-rejected");
    let results = config.engine.process(InputEvent::Text(":x".into()));
    assert!(
        results.iter().all(|result| result.insert != "outside"),
        "a linked profile was read through"
    );
    fs::remove_dir_all(directory).unwrap();
}

/// WX-1229D-04: while a profile is served, an edit to the primary library's
/// installation settings reaches it through the watcher alone, with the
/// integrity poll held off and no explicit reload.
#[test]
fn a_served_profile_follows_primary_edits_without_a_reload() {
    let (directory, path, mut config) = watched_test_config();
    let profiles = directory.join("profiles");
    fs::create_dir(&profiles).unwrap();
    fs::set_permissions(&profiles, fs::Permissions::from_mode(0o700)).unwrap();
    let profile = profiles.join("work.toml");
    write_config(&profile, &config_text("work"));
    config.switch_path(profile.clone());
    wait_for_insert_without_polling(&mut config, "work", "the profile was not served");
    // Wait for the watcher for the profile (and its primary) to be installed.
    let deadline = Instant::now() + WATCHER_DEADLINE;
    while config.watcher_update.is_some() || config._watcher.is_none() {
        config.last_integrity_check = Instant::now();
        config.reload_if_changed();
        config.finish_pending_reload();
        assert!(
            Instant::now() < deadline,
            "the profile watcher was not installed"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        config.engine.terminal_paste(),
        wayexpand_core::TerminalPaste::default()
    );
    // Drain the rescan the watcher's installation requested, so only the
    // edit below can start the next build.
    let settle = Instant::now() + Duration::from_millis(500);
    while Instant::now() < settle
        || config.watch_check_after.is_some()
        || config.in_flight.is_some()
    {
        config.last_integrity_check = Instant::now();
        config.reload_if_changed();
        config.finish_pending_reload();
        assert!(Instant::now() < deadline, "the profile did not settle");
        thread::sleep(Duration::from_millis(10));
    }

    let temporary = directory.join("config.toml.tmp");
    write_config(
        &temporary,
        &format!(
            "[settings]\nterminal_paste = \"always\"\n{}",
            config_text("old")
        ),
    );
    fs::rename(&temporary, &path).unwrap();
    let deadline = Instant::now() + WATCHER_DEADLINE;
    loop {
        config.last_integrity_check = Instant::now();
        config.reload_if_changed();
        config.finish_pending_reload();
        if config.engine.terminal_paste() == wayexpand_core::TerminalPaste::Always {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the served profile did not follow the primary's installation settings"
        );
        thread::sleep(Duration::from_millis(10));
    }
    // Still the profile's own snippets.
    assert!(inserts(&mut config, "work"));
    fs::remove_dir_all(directory).unwrap();
}
