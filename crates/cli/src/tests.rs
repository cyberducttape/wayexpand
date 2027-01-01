use super::*;

/// `status` without a service says so and names the next step, and does not
/// call WayExpand stopped while an IBus engine expands on its own.
#[test]
fn a_missing_service_is_reported_with_the_next_step() {
    use crate::commands::daemon::not_running_message;
    use crate::services::{ServiceInventory, UnitState, UserService};
    let installed = ServiceInventory::from_states(vec![(
        UserService::InputMethod,
        UnitState {
            installed: true,
            ..UnitState::default()
        },
    )]);
    let message = not_running_message("no such file", false, &installed);
    assert!(
        message.contains("is not running (no such file)"),
        "{message}"
    );
    assert!(message.contains("run `wayexpand setup`"), "{message}");
    let message = not_running_message("no such file", true, &installed);
    assert!(message.contains("wayexpand ibus status"), "{message}");
    assert!(!message.contains("wayexpand setup"), "{message}");
}
use crate::doctor::backends::{
    automatic_selection_is_ready, capture_path_available, capture_readiness, display_session_flags,
};
use crate::doctor::certification::certification_selection_status;
use crate::doctor::files::existing_control_socket_is_healthy;
use crate::doctor::json::{
    production_readiness, protocol_probe_report, GNOME_APP_FILTER_SUPPORT_DETAIL,
};
use crate::doctor::policy::{
    absolute_command_policy_diagnostic, composition_policy_diagnostic,
    exclusive_capture_policy_diagnostic, print_policy_diagnostics_json,
};
use crate::doctor::status::{
    runtime_capabilities_from_status, status_as_json, status_schema_compatible,
};
use crate::setup::setup_backend_for_mode_with_layout_fallback;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn unknown_command_recovery_uses_the_current_installation_path() {
    let cli = "'/opt/Way Expand/bin/wayexpand'";
    assert_eq!(
        unknown_command_message_with("docotr", cli),
        "unknown command \"docotr\"; did you mean `'/opt/Way Expand/bin/wayexpand' doctor`?"
    );
    assert_eq!(
        unknown_command_message_with("not-a-command", cli),
        "unknown command \"not-a-command\"; run `'/opt/Way Expand/bin/wayexpand' help` for the list of commands"
    );
}

#[test]
fn doctor_app_filter_support_does_not_overstate_gnome_shell_compatibility() {
    assert!(GNOME_APP_FILTER_SUPPORT_DETAIL.contains("GNOME Shell 46, 48, 50, and 51"));
    assert!(!GNOME_APP_FILTER_SUPPORT_DETAIL.contains("GNOME 45+"));
}

#[test]
fn live_explain_requires_matching_daemon_build_and_status_schema() {
    let cli_commit = "tested-cli-build";
    let cli_version = crate::build_info::VERSION;
    let current = format!(
        "running\nstatus_schema={}\ndaemon_commit={}\ndaemon_version={}\n",
        CONTROL_STATUS_SCHEMA, cli_commit, cli_version
    );
    let current_result =
        crate::commands::system::live_explain_build_gate(&current, cli_commit, cli_version);
    if cli_version.contains(".dirty-unknown") {
        assert!(current_result.unwrap().contains("cannot be verified"));
    } else {
        assert_eq!(current_result, None);
    }

    let stale = format!(
        "running\nstatus_schema={}\ndaemon_commit=older-build\ndaemon_version=old-version\n",
        CONTROL_STATUS_SCHEMA
    );
    let stale_result =
        crate::commands::system::live_explain_build_gate(&stale, cli_commit, cli_version).unwrap();
    if cli_version.contains(".dirty-unknown") {
        assert!(stale_result.contains("cannot be verified"));
    } else {
        assert!(stale_result.contains("differs from this CLI"));
        assert!(stale_result.contains("active installation"));
    }

    let unknown = format!("running\nstatus_schema={}\n", CONTROL_STATUS_SCHEMA);
    assert!(
        crate::commands::system::live_explain_build_gate(&unknown, cli_commit, cli_version)
            .unwrap()
            .contains("cannot be verified")
    );

    let source_archive = format!(
        "running\nstatus_schema={}\ndaemon_commit=unknown\n",
        CONTROL_STATUS_SCHEMA
    );
    assert!(crate::commands::system::live_explain_build_gate(
        &source_archive,
        "unknown",
        cli_version
    )
    .unwrap()
    .contains("cannot be verified"));

    let dirty_identity_unknown = format!(
        "running\nstatus_schema={}\ndaemon_commit={}\ndaemon_version=1.3.3-dev+{}.dirty-unknown\n",
        CONTROL_STATUS_SCHEMA, cli_commit, cli_commit
    );
    assert!(crate::commands::system::live_explain_build_gate(
        &dirty_identity_unknown,
        cli_commit,
        cli_version
    )
    .unwrap()
    .contains("cannot be verified"));

    let incompatible = format!(
        "running\nstatus_schema={}\ndaemon_commit={}\n",
        CONTROL_STATUS_SCHEMA - 1,
        cli_commit
    );
    assert!(crate::commands::system::live_explain_build_gate(
        &incompatible,
        cli_commit,
        cli_version
    )
    .unwrap()
    .contains("status protocol differs from this CLI"));
}

#[test]
fn doctor_protocol_probe_report_distinguishes_available_and_missing_globals() {
    let capabilities = wayexpand_backend_selection::Capabilities {
        has_input_method_v2: false,
        has_virtual_keyboard: true,
        has_window_tracker: false,
        compositor: wayexpand_backend_selection::Compositor::KdePlasma,
        ..Default::default()
    };
    let probes = protocol_probe_report(&capabilities, true);
    assert_eq!(probes["input_method_v2"]["status"], "unavailable");
    assert_eq!(probes["wlroots_virtual_keyboard"]["status"], "available");
    assert_eq!(probes["kwin_window_tracker"]["status"], "unavailable");

    let kde_without_wayland = wayexpand_backend_selection::Capabilities {
        compositor: wayexpand_backend_selection::Compositor::KdePlasma,
        ..Default::default()
    };
    let probes = protocol_probe_report(&kde_without_wayland, false);
    assert_eq!(probes["input_method_v2"]["status"], "not_applicable");
    assert_eq!(
        probes["wlroots_virtual_keyboard"]["status"],
        "not_applicable"
    );
    assert_eq!(probes["kwin_window_tracker"]["status"], "not_applicable");

    for compositor in [
        wayexpand_backend_selection::Compositor::Sway,
        wayexpand_backend_selection::Compositor::Hyprland,
        wayexpand_backend_selection::Compositor::Niri,
    ] {
        let tracked = wayexpand_backend_selection::Capabilities {
            has_window_tracker: true,
            compositor,
            ..Default::default()
        };
        let probes = protocol_probe_report(&tracked, true);
        assert_eq!(
            probes["compositor_ipc_window_tracker"]["status"],
            "available"
        );
        assert_eq!(
            probes["kwin_window_tracker"]["status"], "not_applicable",
            "a Sway, Hyprland or niri tracker is not the KWin bridge"
        );
        let untracked = wayexpand_backend_selection::Capabilities {
            compositor,
            ..Default::default()
        };
        let probes = protocol_probe_report(&untracked, true);
        assert_eq!(
            probes["compositor_ipc_window_tracker"]["status"],
            "unavailable"
        );
        assert_eq!(probes["cosmic_window_tracker"]["status"], "not_applicable");
    }

    let cosmic = wayexpand_backend_selection::Capabilities {
        has_window_tracker: true,
        compositor: wayexpand_backend_selection::Compositor::Cosmic,
        ..Default::default()
    };
    let probes = protocol_probe_report(&cosmic, true);
    assert_eq!(probes["cosmic_window_tracker"]["status"], "available");
    assert_eq!(
        probes["compositor_ipc_window_tracker"]["status"], "not_applicable",
        "COSMIC's tracker is a Wayland protocol, not an IPC socket"
    );
    assert_eq!(
        protocol_probe_report(&cosmic, false)["cosmic_window_tracker"]["status"],
        "not_applicable"
    );
    assert_eq!(
        probes["wlr_toplevel_window_tracker"]["status"],
        "not_applicable"
    );

    let labwc = wayexpand_backend_selection::Capabilities {
        has_window_tracker: true,
        compositor: wayexpand_backend_selection::Compositor::Labwc,
        ..Default::default()
    };
    let probes = protocol_probe_report(&labwc, true);
    assert_eq!(probes["wlr_toplevel_window_tracker"]["status"], "available");
    assert_eq!(
        probes["compositor_ipc_window_tracker"]["status"],
        "not_applicable"
    );
    assert_eq!(probes["x11_window_tracker"]["status"], "not_applicable");

    // X11 has no Wayland display; its EWMH tracker is still probed.
    let x11 = wayexpand_backend_selection::Capabilities {
        has_window_tracker: true,
        has_x11_output: true,
        compositor: wayexpand_backend_selection::Compositor::X11,
        ..Default::default()
    };
    let probes = protocol_probe_report(&x11, false);
    assert_eq!(probes["x11_window_tracker"]["status"], "available");
    assert_eq!(probes["x11_xtest_output"]["status"], "available");
    assert_eq!(probes["input_method_v2"]["status"], "not_applicable");
    let untracked = wayexpand_backend_selection::Capabilities {
        compositor: wayexpand_backend_selection::Compositor::X11,
        ..Default::default()
    };
    assert_eq!(
        protocol_probe_report(&untracked, false)["x11_window_tracker"]["status"],
        "unavailable"
    );
    assert_eq!(
        protocol_probe_report(&untracked, false)["x11_xtest_output"]["status"],
        "unavailable"
    );
}

#[test]
fn doctor_policy_json_reports_absolute_command_requirement() {
    let policy = OrganizationPolicy {
        safe_mode: false,
        require_absolute_commands: true,
        ..OrganizationPolicy::default()
    };
    let diagnostics = print_policy_diagnostics_json(&Ok(policy));

    assert_eq!(
        diagnostics["policy"]["require_absolute_commands"],
        serde_json::Value::Bool(true)
    );
    assert_eq!(
        diagnostics["policy"]["require_exclusive_capture"],
        serde_json::Value::Bool(false)
    );
    assert_eq!(
        absolute_command_policy_diagnostic(&OrganizationPolicy {
            safe_mode: false,
            require_absolute_commands: true,
            ..OrganizationPolicy::default()
        }),
        Some("Require absolute command paths: audit only")
    );
}

#[test]
fn doctor_policy_json_reports_broker_only_requirement() {
    let policy = OrganizationPolicy {
        safe_mode: true,
        require_broker_actions: true,
        ..OrganizationPolicy::default()
    };
    let diagnostics = print_policy_diagnostics_json(&Ok(policy));
    assert_eq!(
        diagnostics["policy"]["require_broker_actions"],
        serde_json::Value::Bool(true)
    );
}

#[test]
fn effective_policy_report_distinguishes_audit_enforcement_and_unsupported() {
    let report = crate::doctor::policy::effective_policy_report(&OrganizationPolicy {
        disable_commands: true,
        require_composition_aware: true,
        ..OrganizationPolicy::default()
    });
    assert_eq!(report["mode"], "audit_only");
    assert_eq!(
        report["controls"]["disable_commands"]["status"],
        "audit_only"
    );
    assert_eq!(report["controls"]["disable_commands"]["effective"], false);
    assert_eq!(
        report["controls"]["require_composition_aware"]["status"],
        "audit_only"
    );
    assert_eq!(
        report["unsupported_controls"][0],
        "require_composition_aware"
    );
}

#[test]
fn effective_policy_report_marks_safe_mode_and_socket_controls_enforced() {
    let report = crate::doctor::policy::effective_policy_report(&OrganizationPolicy {
        safe_mode: true,
        disable_control_socket_mutations: true,
        disable_commands: true,
        ..OrganizationPolicy::default()
    });
    assert_eq!(report["mode"], "enforcement");
    assert_eq!(report["controls"]["disable_commands"]["status"], "enforced");
    assert_eq!(
        report["controls"]["disable_control_socket_mutations"]["status"],
        "enforced"
    );
    assert_eq!(report["audit_only_controls"].as_array().unwrap().len(), 0);
}

#[test]
fn doctor_policy_json_reports_exclusive_capture_requirement() {
    let policy = OrganizationPolicy {
        safe_mode: true,
        require_exclusive_capture: true,
        ..OrganizationPolicy::default()
    };
    let diagnostics = print_policy_diagnostics_json(&Ok(policy.clone()));
    assert_eq!(
        diagnostics["policy"]["require_exclusive_capture"],
        serde_json::Value::Bool(true)
    );
    assert_eq!(
        exclusive_capture_policy_diagnostic(&policy),
        Some("Require exclusive keyboard capture: enforced")
    );
    assert_eq!(
        exclusive_capture_policy_diagnostic(&OrganizationPolicy {
            safe_mode: false,
            ..policy
        }),
        Some("Require exclusive keyboard capture: audit only")
    );
}

#[test]
fn doctor_policy_reports_external_composition_requirement() {
    let policy = OrganizationPolicy {
        safe_mode: true,
        require_composition_aware: true,
        ..OrganizationPolicy::default()
    };
    let diagnostics = print_policy_diagnostics_json(&Ok(policy.clone()));
    assert_eq!(
        diagnostics["policy"]["require_composition_aware"],
        serde_json::Value::Bool(true)
    );
    assert_eq!(
        composition_policy_diagnostic(&policy),
        Some("Require external IME/preedit awareness: enforced")
    );
    assert_eq!(
        composition_policy_diagnostic(&OrganizationPolicy {
            safe_mode: false,
            ..policy
        }),
        Some("Require external IME/preedit awareness: audit only")
    );
}

#[test]
fn production_readiness_never_promotes_capabilities_to_certification() {
    let report = production_readiness(&serde_json::json!({
        "available": true,
        "compatible": true,
        "commit_matches": true,
        "state": "connected",
        "capabilities": {
            "exclusive_capture": true,
            "sensitive_field_detection": true,
            "composition_awareness": true,
            "layout_awareness": true,
            "key_passthrough": true,
            "exact_window_identity": true,
            "atomic_replacement": true,
            "full_unicode": true
        }
    }));
    assert_eq!(report["status"], "uncertified");
    assert_eq!(report["certified"], false);
    assert_eq!(report["live_route"], true);
    assert_eq!(
        report["blockers"],
        serde_json::json!(["reviewed compositor/client certification evidence"])
    );
}

#[test]
fn production_readiness_reports_limited_live_capabilities() {
    let report = production_readiness(&serde_json::json!({
        "available": true,
        "compatible": true,
        "commit_matches": true,
        "state": "connected",
        "capabilities": {
            "exclusive_capture": false,
            "sensitive_field_detection": false,
            "composition_awareness": false,
            "layout_awareness": false,
            "key_passthrough": false,
            "exact_window_identity": true,
            "atomic_replacement": false,
            "full_unicode": false
        }
    }));
    assert_eq!(report["status"], "limited");
    assert_eq!(report["certified"], false);
    assert_eq!(report["capabilities"]["exclusive_capture"], false);
    let blockers = report["blockers"].as_array().unwrap();
    assert!(blockers.len() >= 5);
    assert!(blockers.contains(&serde_json::json!("external IME/preedit awareness")));
    assert!(blockers.contains(&serde_json::json!("exclusive keyboard capture")));
}

#[test]
fn backup_rejects_a_fifo_source_without_blocking_and_copies_files_exactly() {
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory =
        wayexpand_core::short_temp_dir().join(format!("wayexpand-backup-fifo-{suffix}"));
    fs::create_dir(&directory).unwrap();
    let fifo = directory.join("config.toml");
    let path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: `path` is a valid NUL-terminated path for this call.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
    let error = create_backup(&fifo, &directory.join("fifo.bak")).unwrap_err();
    assert!(error.to_string().contains("not a regular file"));
    assert!(!directory.join("fifo.bak").exists());

    let source = directory.join("source.toml");
    fs::write(&source, "[[expansion]]\n").unwrap();
    create_backup(&source, &directory.join("source.bak")).unwrap();
    assert_eq!(
        fs::read(directory.join("source.bak")).unwrap(),
        fs::read(&source).unwrap()
    );
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn backup_refuses_existing_destination_atomically() {
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let source = wayexpand_core::short_temp_dir().join(format!("wayexpand-backup-source-{suffix}"));
    let destination =
        wayexpand_core::short_temp_dir().join(format!("wayexpand-backup-dest-{suffix}"));
    fs::write(&source, "source").unwrap();
    fs::write(&destination, "existing").unwrap();

    let error = create_backup(&source, &destination).unwrap_err();
    assert!(error.to_string().contains("creating configuration backup"));
    assert_eq!(fs::read_to_string(&destination).unwrap(), "existing");

    let _ = fs::remove_file(source);
    let _ = fs::remove_file(destination);
}

#[test]
fn status_json_preserves_types_and_ignores_banner() {
    let value = status_as_json(
        "running\nsource=stdin\nroute_id=stdin-test\nstatus_schema=11\ndaemon_commit=test-commit\npaused=true\nbackend_policy_blocked=true\ncommand_queue_depth=3\nconfig_state=ok\ncapture_sensitive_focus=false\nwindow_tracker_connected=true\nwindow_identity_exact=true\ninject_full_unicode=true\nclipboard_reads_total=6\nclipboard_read_max_duration_us=125000\n",
    )
    .unwrap();
    assert_eq!(value["response"], "running");
    assert_eq!(value["source"], "stdin");
    assert_eq!(value["route_id"], "stdin-test");
    assert_eq!(value["status_schema"], 11);
    assert_eq!(value["daemon_commit"], "test-commit");
    assert_eq!(value["paused"], true);
    assert_eq!(value["backend_policy_blocked"], true);
    assert_eq!(value["command_queue_depth"], 3);
    assert_eq!(value["config_state"], "ok");
    assert_eq!(value["capture_sensitive_focus"], false);
    assert_eq!(value["window_tracker_connected"], true);
    assert_eq!(value["inject_full_unicode"], true);
    assert_eq!(value["clipboard_reads_total"], 6);
    assert_eq!(value["clipboard_read_max_duration_us"], 125_000);
}

#[test]
fn status_json_parses_recent_output_outcomes_and_keeps_application_result_explicit() {
    let value = status_as_json(
        r#"running
recent_expansion_outcomes=[{"completion":"applied","application_result":"unverified","transaction_id":"8f91c2"}]
recent_expansion_failures=[{"completion":"partial_write","application_result":"unknown"}]
injection_latency_profiles={"libei_keysym_fallback":{"sample_count":1}}
"#,
    )
    .unwrap();

    let outcomes = value["recent_expansion_outcomes"]
        .as_array()
        .expect("outcomes follow the documented JSON array contract");
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0]["completion"], "applied");
    assert_eq!(outcomes[0]["application_result"], "unverified");
    assert_eq!(outcomes[0]["transaction_id"], "8f91c2");
    assert_eq!(
        value["recent_expansion_failures"][0]["application_result"],
        "unknown"
    );
    assert_eq!(
        value["injection_latency_profiles"]["libei_keysym_fallback"]["sample_count"],
        1
    );

    // A daemon predating application_result must not make an acknowledged
    // output look verified merely because the field is absent.
    let legacy = status_as_json(
        r#"running
recent_expansion_outcomes=[{"completion":"applied","insertion_attempted":true}]
recent_expansion_failures=[{"completion":"partial_write","insertion_attempted":true}]
"#,
    )
    .unwrap();
    assert_eq!(
        legacy["recent_expansion_outcomes"][0]["application_result"],
        "unverified"
    );
    assert_eq!(
        legacy["recent_expansion_failures"][0]["application_result"],
        "unknown"
    );
}

#[test]
fn status_json_omits_ambiguous_duplicate_fields() {
    let value = status_as_json(
        "running\nstatus_schema=13\ndaemon_commit=real-build\ndaemon_commit=spoofed-build\npaused=false\npaused=true\n",
    )
    .unwrap();

    assert_eq!(value["status_schema"], 13);
    assert!(value.get("daemon_commit").is_none());
    assert!(value.get("paused").is_none());
}

#[test]
fn doctor_explains_verified_compatibility_and_blocked_insertion() {
    let insertion =
        |status: serde_json::Value| crate::doctor::status::insertion_from_status(&status);
    let verified = insertion(serde_json::json!({
        "insertion_assurance": "verified",
        "compatibility_mode": "off",
        "focus_assurance": "protocol",
        "output_refused_total": 0,
        "output_last_refusal": "none",
    }));
    assert!(verified["explanation"]
        .as_str()
        .unwrap()
        .starts_with("target-text verified:"));
    assert_eq!(verified["replacement_assurance"], "verified");
    assert!(verified["last_refusal"].is_null());

    let tracked = insertion(serde_json::json!({
        "replacement_assurance": "focus-tracked-best-effort",
        "compatibility_mode": "tracked-focus",
        "focus_assurance": "tracker",
        "output_refused_total": 0,
        "output_last_refusal": "none",
    }));
    assert!(tracked["explanation"]
        .as_str()
        .unwrap()
        .contains("cannot verify that the text at the cursor"));

    let unverified = insertion(serde_json::json!({
        "replacement_assurance": "unverified",
        "compatibility_mode": "untracked-focus",
        "focus_assurance": "unconfirmed",
    }));
    assert!(unverified["explanation"]
        .as_str()
        .unwrap()
        .starts_with("unverified replacement:"));

    let compatibility = insertion(serde_json::json!({
        "insertion_assurance": "compatibility",
        "compatibility_mode": "untracked-focus",
        "focus_assurance": "unconfirmed",
        "output_refused_total": 2,
        "output_last_refusal": "focus-changed",
    }));
    let explanation = compatibility["explanation"].as_str().unwrap();
    assert!(explanation.contains("without seeing the field's text"));
    assert!(explanation.contains("focus cannot be confirmed"));
    assert_eq!(compatibility["refused_total"], 2);
    assert_eq!(compatibility["last_refusal"], "focus-changed");

    let blocked = insertion(serde_json::json!({
        "insertion_assurance": "blocked",
        "compatibility_mode": "off",
    }));
    assert!(blocked["explanation"]
        .as_str()
        .unwrap()
        .contains("compatibility_mode"));
    let readiness = crate::doctor::json::production_readiness(&serde_json::json!({
        "insertion": blocked,
    }));
    assert!(readiness["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|blocker| blocker
            .as_str()
            .unwrap()
            .contains("typed expansions are refused")));
}

#[test]
fn doctor_reports_current_session_capabilities_separately_with_recovery_steps() {
    let report = crate::doctor::status::session_capabilities_from_status(
        &serde_json::json!({
            "state": "connected",
            "source": "evdev",
            "backend": "libei",
            "capture_exclusive": false,
            "capture_reliable_key_state": true,
            "capture_layout_aware": false,
            "capture_layout_state": "unavailable",
            "capture_sensitive_focus": false,
            "window_tracker_connected": true,
            "window_identity_exact": true,
            "window_tracker_state": "connected",
            "window_tracker_reconnect_attempts_total": 2,
            "window_tracker_disconnects_total": 1,
            "window_tracker_last_failure_reason": "tracker_disconnected",
            "window_tracker_last_connected_unix": 1794268800,
            "window_tracker_reconnect_backoff_ms": 0,
            "focus_assurance": "tracker",
            "inject_insertion_mode": "ei_text",
            "inject_full_unicode": true,
            "inject_atomic_replace": false,
            "replacement_assurance": "focus-tracked-best-effort",
            "compatibility_mode": "tracked-focus",
        }),
        &crate::services::ServiceInventory::default(),
    );

    assert_eq!(report["capture_source"], "evdev");
    assert_eq!(report["injection_backend"], "libei");
    assert_eq!(report["capture"]["status"], "active-shared");
    assert_eq!(report["capture"]["layout_state"], "unavailable");
    assert_eq!(report["injection"]["status"], "active");
    assert_eq!(report["focus_tracking"]["status"], "exact-window-tracked");
    assert_eq!(report["window_tracker_lifecycle"]["state"], "connected");
    assert_eq!(report["window_tracker_lifecycle"]["disconnects_total"], 1);
    assert_eq!(
        report["window_tracker_lifecycle"]["last_failure_reason"],
        "tracker_disconnected"
    );
    assert_eq!(report["password_field_protection"]["status"], "unavailable");
    assert_eq!(report["replacement_assurance"]["status"], "best-effort");
    assert_eq!(report["end_to_end_certified"], false);
    for key in [
        "capture",
        "injection",
        "focus_tracking",
        "password_field_protection",
        "replacement_assurance",
    ] {
        assert!(
            !report[key]["next_steps"].as_array().unwrap().is_empty(),
            "{key}"
        );
    }
}

#[test]
fn doctor_explains_that_terminal_scoped_evdev_leaves_other_apps_to_ibus() {
    let snapshot = |terminal_apps_only: bool| {
        serde_json::json!({
            "state": "connected",
            "source": "evdev",
            "backend": "libei",
            "capture_sensitive_focus": false,
            "terminal_apps_only": terminal_apps_only,
        })
    };
    let services = crate::services::ServiceInventory::default();
    let scoped =
        crate::doctor::status::session_capabilities_from_status(&snapshot(true), &services);
    let global =
        crate::doctor::status::session_capabilities_from_status(&snapshot(false), &services);
    // The JSON status stays "unavailable": the route still cannot see
    // password fields, including password prompts inside a terminal.
    assert_eq!(scoped["password_field_protection"]["status"], "unavailable");
    assert_eq!(global["password_field_protection"]["status"], "unavailable");
    let summary = scoped["password_field_protection"]["summary"]
        .as_str()
        .unwrap();
    assert!(summary.contains("settings.terminal_apps"), "{summary}");
    let details = scoped["password_field_protection"]["details"]
        .as_str()
        .unwrap();
    assert!(details.contains("sudo"), "{details}");
    assert!(!global["password_field_protection"]["summary"]
        .as_str()
        .unwrap()
        .contains("terminal_apps"));
}

#[test]
fn doctor_does_not_claim_capabilities_without_a_live_route() {
    let report = crate::doctor::status::session_capabilities_from_status(
        &serde_json::Value::Null,
        &crate::services::ServiceInventory::default(),
    );
    assert_eq!(report["capture"]["status"], "unavailable");
    assert_eq!(report["injection"]["status"], "unavailable");
    assert_eq!(report["focus_tracking"]["status"], "unavailable");
    assert_eq!(report["password_field_protection"]["status"], "unknown");
    assert_eq!(report["replacement_assurance"]["status"], "unknown");
}

#[test]
fn doctor_reports_stalled_output_with_route_specific_recovery() {
    let services = crate::services::ServiceInventory::from_states(vec![(
        crate::services::UserService::Evdev,
        crate::services::UnitState {
            installed: true,
            enabled: true,
            unit_file_state: "enabled".into(),
            active: true,
            failed: false,
        },
    )]);
    let stalled = crate::doctor::status::output_health_from_status(
        &serde_json::json!({
            "source": "evdev",
            "output_health": "stalled",
            "output_uncertain_total": 2,
            "output_partial_total": 1,
            "output_retiring_workers": 1,
            "output_stalled_ms": 9000,
        }),
        &services,
    );
    assert_eq!(stalled["health"], "stalled");
    assert_eq!(stalled["uncertain_transactions_total"], 2);
    assert_eq!(stalled["partial_insertions_total"], 1);
    assert!(stalled["recovery"]
        .as_str()
        .unwrap()
        .contains("systemctl --user restart wayexpand-evdev.service"));
    let readiness = crate::doctor::json::production_readiness(&serde_json::json!({
        "available": true,
        "output": stalled,
    }));
    assert!(readiness["blockers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|blocker| blocker.as_str().unwrap().contains("stalled output worker")));

    let recovering = crate::doctor::status::output_health_from_status(
        &serde_json::json!({
            "output_health": "recovering",
        }),
        &services,
    );
    assert!(recovering["recovery"].is_null());
}

#[test]
fn status_schema_rejects_missing_or_newer_incompatible_daemons() {
    assert!(status_schema_compatible(
        &serde_json::json!({ "status_schema": CONTROL_STATUS_SCHEMA })
    ));
    assert!(!status_schema_compatible(&serde_json::json!({})));
    assert!(!status_schema_compatible(
        &serde_json::json!({ "status_schema": 7 })
    ));
    assert!(!status_schema_compatible(
        &serde_json::json!({ "status_schema": CONTROL_STATUS_SCHEMA + 1 })
    ));
    assert!(!status_schema_compatible(
        &serde_json::json!({ "status_schema": "1" })
    ));
}

#[test]
fn status_json_parses_optional_effective_sandbox_snapshot() {
    let status = status_as_json(
        "running\nsandbox_security={\"pid\":42,\"no_new_privileges\":true,\"address_families\":{\"unix\":\"allowed\"}}\n",
    )
    .unwrap();
    assert_eq!(status["sandbox_security"]["pid"], 42);
    assert_eq!(
        status["sandbox_security"]["no_new_privileges"],
        serde_json::Value::Bool(true)
    );
    assert_eq!(
        status["sandbox_security"]["address_families"]["unix"],
        "allowed"
    );
}

#[test]
fn upgrade_status_distinguishes_current_stale_and_incompatible_daemons() {
    let current = crate::doctor::status::upgrade_status_from_snapshot(&serde_json::json!({
        "daemon_commit": crate::build_info::COMMIT,
        "daemon_version": crate::build_info::VERSION,
        "status_schema": CONTROL_STATUS_SCHEMA,
        "state": "connected",
        "source": "input-method",
        "backend": "input-method-v2",
    }));
    let identity_unverified = crate::doctor::status::daemon_build_unknown(
        Some(crate::build_info::COMMIT),
        Some(crate::build_info::VERSION),
    );
    if identity_unverified {
        assert_eq!(current["status"], "unverified");
        assert_eq!(current["commit_matches"], false);
    } else {
        assert_eq!(current["status"], "current");
        assert_eq!(
            current["commit_matches"],
            crate::build_info::COMMIT != "unknown"
        );
    }
    assert_eq!(current["compatible"], true);

    let stale = crate::doctor::status::upgrade_status_from_snapshot(&serde_json::json!({
        "daemon_commit": "older-build",
        "daemon_version": "1.3.2-dev+older-build",
        "status_schema": CONTROL_STATUS_SCHEMA,
    }));
    let stale_identity_unverified = crate::doctor::status::daemon_build_unknown(
        Some("older-build"),
        Some("1.3.2-dev+older-build"),
    );
    let stale_status = if stale_identity_unverified {
        "unverified"
    } else {
        "restart-required"
    };
    assert_eq!(stale["status"], stale_status);
    assert_eq!(stale["commit_matches"], false);
    if stale_identity_unverified {
        assert!(stale["action"]
            .as_str()
            .unwrap()
            .contains("cannot be verified"));
    } else {
        let action = stale["action"].as_str().unwrap();
        assert!(action.contains("Verify that this CLI matches the active installation"));
        assert!(action.contains("same launch method"));
        assert!(action.contains("updated binary"));
        assert!(action.contains("systemd"));
    }

    let incompatible = crate::doctor::status::upgrade_status_from_snapshot(
        &serde_json::json!({ "daemon_commit": crate::build_info::COMMIT }),
    );
    assert_eq!(incompatible["status"], "incompatible");
    assert_eq!(incompatible["compatible"], false);
    assert!(incompatible["action"]
        .as_str()
        .unwrap()
        .contains("before deciding whether a restart is needed"));

    let unavailable = crate::doctor::status::upgrade_status_unavailable();
    assert_eq!(unavailable["status"], "unavailable");
    assert_eq!(unavailable["daemon"]["available"], false);
}

#[test]
fn certification_separates_capture_and_injection_capabilities() {
    let status = status_as_json(
        "running\nsource=evdev\nbackend=libei\ncapture_sensitive_focus=false\ncapture_exclusive=false\nwindow_tracker_state=reconnecting\nwindow_tracker_reconnect_attempts_total=3\nwindow_tracker_disconnects_total=2\nwindow_tracker_last_failure_reason=tracker_disconnected\nwindow_tracker_last_connected_unix=1794268800\nwindow_tracker_reconnect_backoff_ms=1000\ninject_full_unicode=true\ninject_atomic_replace=false\n",
    )
    .unwrap();
    let capabilities = runtime_capabilities_from_status(&status);
    assert_eq!(capabilities["capture"]["sensitive_focus"], false);
    assert_eq!(capabilities["capture"]["exclusive"], false);
    assert_eq!(
        capabilities["capture"]["composition_aware"],
        serde_json::Value::Null
    );
    assert_eq!(capabilities["injection"]["full_unicode"], true);
    assert_eq!(capabilities["injection"]["atomic_replace"], false);
    assert_eq!(
        capabilities["window_context"]["tracker_state"],
        "reconnecting"
    );
    assert_eq!(
        capabilities["window_context"]["tracker_reconnect_attempts_total"],
        3
    );
    assert_eq!(
        capabilities["window_context"]["tracker_last_failure_reason"],
        "tracker_disconnected"
    );
}

/// Contract test for docs/COMPATIBILITY.md's `wayexpand status --json`
/// section: the exact daemon status line documented there as the
/// "Stable" example must still produce exactly the documented field
/// set (no more, no less) and types. If this fails, either the
/// implementation changed in a way that needs a compatibility note, or
/// the documentation needs to be updated to match -- either way it
/// should not be silently discovered by a user's integration breaking.
#[test]
fn status_json_matches_documented_stable_contract() {
    let daemon_response = "running\n\
         source=input-method\n\
         backend=input-method-v2\n\
         route_id=input-method-v2\n\
         backend_mode=unknown\n\
         status_schema=49\n\
         daemon_commit=test-commit\n\
         daemon_version=1.3.3-dev+test-commit\n\
         daemon_instance_id=1234-5678\n\
         state=connected\n\
         route_available=true\n\
         matching_available=true\n\
         matching_unavailable_reason=none\n\
         backend_policy_blocked=false\n\
         paused=false\n\
         config=/home/user/.config/wayexpand/expansions.toml\n\
         config_state=ok\n\
         config_active_path=/home/user/.config/wayexpand/expansions.toml\n\
         config_generation=1\n\
         config_loaded_at_unix=1\n\
         config_fingerprint=sha256:abc123\n\
         config_last_successful_reload_unix=1\n\
         config_enabled_expansions=1\n\
         config_disabled_expansions=0\n\
         config_generate_only_expansions=0\n\
         config_last_reload_failure=none\n\
         config_validation_error_count=0\n\
         config_validation_errors=none\n\
         config_watcher=active\n\
         capture_sensitive_focus=true\n\
         capture_exclusive=true\n\
         capture_reliable_key_state=true\n\
         capture_key_passthrough=false\n\
         capture_composition_aware=false\n\
         capture_local_compose_aware=true\n\
         capture_layout_aware=true\n\
         capture_layout_state=tracked\n\
         window_tracker_connected=false\n\
         window_tracker_state=unavailable\n\
         window_tracker_updates_total=0\n\
         window_context_available=false\n\
         window_app_id_available=false\n\
         window_process_executable_available=false\n\
         window_process_name_available=false\n\
         window_process_identity_state=not-requested\n\
         window_tracker_reconnect_attempts_total=0\n\
         window_tracker_disconnects_total=0\n\
         window_tracker_last_failure_reason=none\n\
         window_tracker_last_connected_unix=0\n\
         window_tracker_reconnect_backoff_ms=0\n\
         window_tracker_identity_source=unavailable\n\
         window_identity_exact=false\n\
         inject_atomic_replace=true\n\
         inject_full_unicode=true\n\
         inject_layout_checked_text=false\n\
         inject_cursor_reposition=false\n\
         inject_key_passthrough=false\n\
         inject_insertion_mode=ei_text\n\
         inject_max_text_chars=0\n\
         inject_expected_throughput_chars_per_sec=0\n\
         command_worker_threads=0\n\
         hotkey_worker_threads=0\n\
         command_queue_depth=0\n\
         command_in_flight=0\n\
         expansion_command_queue_depth=0\n\
         expansion_command_in_flight=0\n\
         hotkey_queue_depth=0\n\
         hotkey_in_flight=0\n\
         command_queue_rejected_total=0\n\
         command_timeout_total=0\n\
         command_cancelled_total=0\n\
         command_failure_total=0\n\
         injection_latency_sample_count=0\n\
         injection_latency_window_count=0\n\
         injection_latency_mean_us=0\n\
         injection_latency_p50_us=0\n\
         injection_latency_p95_us=0\n\
         injection_latency_p99_us=0\n\
         injection_latency_dropped_total=0\n\
         injection_latency_profile_dropped_total=0\n\
         injection_latency_profiles={}\n\
         matcher_latency_sample_count=0\n\
         matcher_latency_window_count=0\n\
         matcher_latency_dropped_total=0\n\
         matcher_latency_p50_us=0\n\
         matcher_latency_p95_us=0\n\
         matcher_latency_p99_us=0\n\
         usage_flush_max_duration_us=25\n\
         usage_flushes_total=12\n\
         usage_serialized_bytes_total=8192\n\
         usage_directory_sync_failures_total=0\n\
         usage_flush_failures_total=1\n\
         usage_queue_rejected_total=2\n\
         usage_worker_failures_total=0\n\
         usage_events_recorded_total=20\n\
         usage_events_persisted_total=18\n\
         usage_events_dropped_total=2\n\
         clipboard_worker_threads=1\n\
         clipboard_reads_in_flight=0\n\
         clipboard_reads_total=4\n\
         clipboard_read_failures_total=1\n\
         clipboard_deadline_misses_total=2\n\
         clipboard_read_max_duration_us=150000\n\
         output_health=ok\n\
         output_uncertain_total=1\n\
         output_retiring_workers=0\n\
         recovery_withdrawals_unconfirmed=0\n\
         recovery_withdrawals_untracked_total=0\n\
         recovery_withdrawals_tracking=complete\n\
         output_stalled_ms=0\n\
         backend_shutdown_workers_active=0\n\
         backend_shutdown_workers_started_total=0\n\
         backend_shutdown_workers_acknowledged_total=0\n\
         backend_shutdown_workers_timed_out_total=0\n\
         backend_shutdown_workers_failed_total=0\n\
         output_partial_total=0\n\
         partial_write_total=0\n\
         insertion_assurance=verified\n\
         replacement_assurance=verified\n\
         compatibility_mode=off\n\
         focus_assurance=protocol\n\
         output_refused_total=3\n\
         output_last_refusal=focus-changed\n\
         output_unsupported_total=7\n\
         output_last_unsupported=unicode\n\
         recent_expansion_failures=[]\n\
         recent_expansion_outcomes=[]\n\
         suppressed_expansions_total=0\n\
         input_events_total=42\n\
         evdev_raw_key_events_total=84\n\
         evdev_layout_unavailable_key_events_total=0\n\
         evdev_stale_key_events_total=0\n\
         matcher_evaluations_total=5\n\
         matches_found_total=2\n\
         expansion_attempts_total=2\n\
         expansion_output_acknowledgements_total=1\n\
         expansions_rejected_total=1\n\
         diagnostic_events_dropped_total=0\n\
         input_connection_state=connected\n\
         output_connection_state=connected\n\
         input_last_connected_unix=1\n\
         output_last_connected_unix=1\n\
         input_last_disconnect_reason=none\n\
         output_last_disconnect_reason=none\n\
         input_reconnect_attempts=0\n\
         output_reconnect_attempts=0\n\
         input_reconnect_backoff_ms=0\n\
         output_reconnect_backoff_ms=0\n\
         last_output_acknowledged_unix=1\n\
         output_queue_latency_sample_count=0\n\
         output_queue_latency_window_count=0\n\
         output_queue_latency_p50_us=0\n\
         output_queue_latency_p95_us=0\n\
         output_queue_latency_p99_us=0\n\
         output_queue_latency_dropped_total=0\n\
         output_interrupt_to_backend_return_sample_count=0\n\
         output_interrupt_to_backend_return_window_count=0\n\
         output_interrupt_to_backend_return_p50_us=0\n\
         output_interrupt_to_backend_return_p95_us=0\n\
         output_interrupt_to_backend_return_p99_us=0\n\
         output_interrupt_to_backend_return_dropped_total=0\n\
         output_reconnect_total=1\n\
         input_reconnect_total=2\n\
         input_connection_failures_total=0\n\
         output_connection_failures_total=0\n\
         input_overflow_total=3\n\
         evdev_quarantined_events_total=7\n\
         evdev_keyboard_access=partial\n\
         input_method_boundary_discarded_key_presses_total=11\n\
         control_rejected_total=4\n\
         memory_rss_kib=5\n\
         memory_high_water_kib=6\n\
         command_containment=cgroup\n\
         command_containment_mode=required-cgroup\n\
         command_containment_self_test=passed\n\
         command_cleanup_pending_jobs=0\n\
         command_cleanup_failed_attempts=0\n\
         command_cleanup_degraded=false\n\
         connect_workers_active=0\n\
         connect_workers_started_total=0\n\
         connect_workers_completed_total=0\n\
         connect_workers_cancelled_total=0\n\
         connect_workers_rejected_total=0\n\
         sandbox_security={\"no_new_privileges\":true}\n\
         terminal_apps_only=false\n\
         profile_assignments_unavailable=false\n\
         capture_app_scope_state=unrestricted\n\
         raw_capture_fallback_enabled=false\n\
         raw_capture_app_count=0\n\
         terminal_paste=off\n\
         terminal_paste_destination=none\n\
         terminal_paste_shortcut=none\n\
         formatted_paste_route=false\n\
         formatted_paste_shortcut=none\n\
         last_delivery_method=not_tracked\n\
         last_delivery_shortcut=none\n\
         terminal_paste_total=0\n\
         terminal_paste_fallbacks_total=0\n\
         terminal_paste_unread_total=0\n\
         terminal_paste_dispatch_window_transfers_total=0\n\
         terminal_paste_last_failure=none\n\
         terminal_paste_last_stage=none\n\
         terminal_paste_target_insertion=unknown";
    let value = status_as_json(daemon_response).unwrap();
    let object = value.as_object().expect("status --json returns an object");
    let contract: serde_json::Value =
        serde_json::from_str(include_str!("../../../tests/contracts/status-json.json"))
            .expect("status contract fixture must be valid JSON");
    assert_eq!(contract["schema_version"], 29);
    assert_eq!(contract["daemon_control_schema"], CONTROL_STATUS_SCHEMA);
    assert_ne!(
        contract["schema_version"],
        contract["daemon_control_schema"]
    );
    let documented_fields = contract["fields"]
        .as_object()
        .expect("status contract fields must be an object")
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let actual_fields = object
        .keys()
        .map(|key| key.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let documented_fields = documented_fields
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>();
    let undocumented = actual_fields
        .difference(&documented_fields)
        .copied()
        .collect::<Vec<_>>();
    let no_longer_emitted = documented_fields
        .difference(&actual_fields)
        .copied()
        .collect::<Vec<_>>();
    assert!(
        undocumented.is_empty() && no_longer_emitted.is_empty(),
        "status --json stable contract drift: undocumented fields {undocumented:?}; documented but not emitted {no_longer_emitted:?}"
    );
    assert_eq!(value["response"], "running");
    assert_eq!(value["source"], "input-method");
    assert_eq!(value["backend"], "input-method-v2");
    assert_eq!(value["backend_mode"], "unknown");
    assert_eq!(value["state"], "connected");
    assert_eq!(value["route_available"], true);
    assert_eq!(value["matching_available"], true);
    assert_eq!(value["matching_unavailable_reason"], "none");
    assert_eq!(value["suppressed_expansions_total"], 0);
    assert_eq!(value["input_connection_failures_total"], 0);
    assert_eq!(value["output_interrupt_to_backend_return_sample_count"], 0);
    assert_eq!(value["output_interrupt_to_backend_return_p95_us"], 0);
    assert_eq!(value["output_connection_failures_total"], 0);
    assert_eq!(value["command_worker_threads"], 0);
    assert_eq!(value["hotkey_worker_threads"], 0);
    assert_eq!(value["paused"], false);
    assert_eq!(
        value["config"],
        "/home/user/.config/wayexpand/expansions.toml"
    );
    assert_eq!(value["config_state"], "ok");
    assert_eq!(value["command_queue_depth"], 0);
    assert_eq!(value["command_in_flight"], 0);
    assert_eq!(value["expansion_command_queue_depth"], 0);
    assert_eq!(value["expansion_command_in_flight"], 0);
    assert_eq!(value["hotkey_queue_depth"], 0);
    assert_eq!(value["hotkey_in_flight"], 0);
    assert_eq!(value["command_queue_rejected_total"], 0);
    assert_eq!(value["command_timeout_total"], 0);
    assert_eq!(value["command_cancelled_total"], 0);
    assert_eq!(value["command_failure_total"], 0);
    assert_eq!(value["usage_flush_max_duration_us"], 25);
    assert_eq!(value["usage_flushes_total"], 12);
    assert_eq!(value["usage_serialized_bytes_total"], 8192);
    assert_eq!(value["usage_directory_sync_failures_total"], 0);
    assert_eq!(value["usage_flush_failures_total"], 1);
    assert_eq!(value["usage_queue_rejected_total"], 2);
    assert_eq!(value["clipboard_worker_threads"], 1);
    assert_eq!(value["clipboard_reads_in_flight"], 0);
    assert_eq!(value["clipboard_reads_total"], 4);
    assert_eq!(value["clipboard_read_failures_total"], 1);
    assert_eq!(value["clipboard_deadline_misses_total"], 2);
    assert_eq!(value["clipboard_read_max_duration_us"], 150_000);
    assert_eq!(value["output_uncertain_total"], 1);
    assert_eq!(value["insertion_assurance"], "verified");
    assert_eq!(value["replacement_assurance"], "verified");
    assert_eq!(value["compatibility_mode"], "off");
    assert_eq!(value["focus_assurance"], "protocol");
    assert_eq!(value["output_refused_total"], 3);
    assert_eq!(value["output_last_refusal"], "focus-changed");
    assert_eq!(value["output_unsupported_total"], 7);
    assert_eq!(value["output_last_unsupported"], "unicode");
    assert_eq!(value["expansion_output_acknowledgements_total"], 1);
    assert!(value.get("expansions_applied_total").is_none());
    assert_eq!(value["last_output_acknowledged_unix"], 1);
    assert!(value.get("last_successful_insertion_unix").is_none());
    assert_eq!(value["output_reconnect_total"], 1);
    assert_eq!(value["input_reconnect_total"], 2);
    assert_eq!(value["input_overflow_total"], 3);
    assert_eq!(value["evdev_quarantined_events_total"], 7);
    assert_eq!(
        value["input_method_boundary_discarded_key_presses_total"],
        11
    );
    assert_eq!(value["control_rejected_total"], 4);
    assert_eq!(value["memory_rss_kib"], 5);
    assert_eq!(value["memory_high_water_kib"], 6);
}

#[test]
fn stable_cli_shape_fixture_is_valid_and_includes_status_contract() {
    let contract: serde_json::Value = serde_json::from_str(include_str!(
        "../../../tests/contracts/cli-json-shapes.json"
    ))
    .expect("CLI contract fixture must be valid JSON");
    assert_eq!(contract["backend_list_schema"], 2);
    assert_eq!(
        contract["backend_list_route"],
        serde_json::json!([
            "id",
            "label",
            "capture",
            "injection",
            "standing",
            "reason",
            "assessment",
            "trigger_precondition",
            "output_transaction",
            "application_result",
            "replacement_guarantee",
            "atomic_replace",
            "destination_identity_available",
            "destination_identity_verified",
            "physical_input_interruption_observable",
            "physical_input_interruption_verified",
            "recovery_outcome_known",
            "production_integrity_ready",
            "production_integrity_gaps",
            "sensitive_field_state_observable",
            "sensitive_field_detection"
        ])
    );
    assert_eq!(
        contract["doctor_route"],
        serde_json::json!([
            "id",
            "label",
            "standing",
            "reason",
            "capture",
            "injection",
            "certification",
            "trigger_precondition",
            "output_transaction",
            "application_result",
            "replacement_guarantee",
            "atomic_replace",
            "destination_identity_available",
            "destination_identity_verified",
            "physical_input_interruption_observable",
            "physical_input_interruption_verified",
            "recovery_outcome_known",
            "production_integrity_ready",
            "production_integrity_gaps",
            "sensitive_field_state_observable",
            "sensitive_field_protection",
            "assessment"
        ])
    );
    assert_eq!(
        contract["debug_focused_app"],
        serde_json::json!([
            "focused_app_id",
            "focused_process_executable",
            "focused_process_name",
            "daemon_status_schema",
            "daemon_schema_compatible",
            "capture_app_scope_state",
            "terminal_apps_only",
            "window_tracker_connected",
            "window_context_available",
            "window_app_id_available",
            "window_process_executable_available",
            "window_process_name_available",
            "matching_status",
            "problem_id",
            "suggested_action"
        ])
    );
    let doctor_fields = contract["doctor"]
        .as_array()
        .expect("doctor contract must be an array")
        .iter()
        .map(|field| field.as_str().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        doctor_fields,
        [
            "healthy",
            "wayland",
            "desktop",
            "config",
            "control_socket",
            "daemon",
            "production_readiness",
            "action_broker",
            "policy",
            "backends",
            "protocol_probes",
            "capabilities",
            "automatic_selection",
            "setup_recommendation",
            "capture_readiness",
        ]
        .into_iter()
        .collect()
    );
    let health_fields = contract["health"]
        .as_array()
        .expect("health contract must be an array")
        .iter()
        .map(|field| field.as_str().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        health_fields,
        [
            "schema_version",
            "healthy",
            "operational_state",
            "exit_code",
            "reason",
            "readiness",
            "errors",
            "application_coverage",
            "route_safety",
            "configuration",
            "route",
            "daemon",
            "output_integrity",
        ]
        .into_iter()
        .collect()
    );
    assert_eq!(
        crate::commands::health::HEALTH_SCHEMA,
        contract["health_schema"].as_u64().unwrap() as u32
    );
    for (key, expected) in [
        ("health_readiness", vec!["operational", "route_safety"]),
        (
            "health_operational_readiness",
            vec!["state", "ready", "exit_code"],
        ),
        ("health_route_safety_readiness", vec!["state", "ready"]),
    ] {
        let fields = contract[key]
            .as_array()
            .expect("health nested contract must be an array")
            .iter()
            .map(|field| field.as_str().unwrap())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(fields, expected.iter().copied().collect());
    }
    let security_fields = contract["doctor_security"]
        .as_array()
        .expect("security doctor contract must be an array")
        .iter()
        .map(|field| field.as_str().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        security_fields,
        [
            "schema",
            "profile",
            "readiness",
            "gates",
            "execution_sandbox_readiness",
            "input_privacy_readiness",
            "configuration_integrity_readiness",
            "action_broker_availability_readiness",
            "target_integrity_readiness",
            "daemon_runtime",
            "host_namespace_context",
            "healthy",
            "checks",
        ]
        .into_iter()
        .collect()
    );
    assert_eq!(
        crate::doctor::security::SECURITY_REPORT_SCHEMA,
        contract["doctor_security_schema"]
            .as_u64()
            .expect("security report schema must be a number")
    );
    let security_gates = contract["doctor_security_gates"]
        .as_array()
        .expect("security gate contract must be an array")
        .iter()
        .map(|field| field.as_str().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        security_gates,
        [
            "execution_sandbox",
            "input_privacy",
            "configuration_integrity",
            "action_broker_availability",
            "target_integrity",
        ]
        .into_iter()
        .collect()
    );
    let gate_report_fields = contract["doctor_security_gate_report"]
        .as_array()
        .expect("security gate report contract must be an array")
        .iter()
        .map(|field| field.as_str().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        gate_report_fields,
        [
            "readiness",
            "observed_readiness",
            "required",
            "applicable",
            "checks",
            "unavailable_checks",
            "unavailable_evidence",
            "verified_failures",
        ]
        .into_iter()
        .collect()
    );
    let security_runtime_fields = contract["doctor_security_runtime"]
        .as_array()
        .expect("security runtime contract must be an array")
        .iter()
        .map(|field| field.as_str().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        security_runtime_fields,
        [
            "status_schema",
            "expected_status_schema",
            "schema_compatible",
            "daemon_commit",
            "upgrade",
        ]
        .into_iter()
        .collect()
    );
    let status_fields = contract["status"]
        .as_array()
        .expect("status contract must be an array")
        .iter()
        .map(|field| field.as_str().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        status_fields,
        [
            "response",
            "source",
            "backend",
            "backend_mode",
            "state",
            "capture_app_scope_state",
            "paused",
            "config",
            "config_state",
            "capture_sensitive_focus",
            "capture_exclusive",
            "capture_reliable_key_state",
            "capture_key_passthrough",
            "capture_composition_aware",
            "capture_local_compose_aware",
            "capture_layout_aware",
            "capture_layout_state",
            "window_tracker_connected",
            "window_identity_exact",
            "inject_atomic_replace",
            "inject_full_unicode",
            "inject_cursor_reposition",
            "inject_key_passthrough",
            "inject_insertion_mode",
            "inject_max_text_chars",
            "inject_expected_throughput_chars_per_sec",
            "command_queue_depth",
            "command_in_flight",
            "expansion_command_queue_depth",
            "expansion_command_in_flight",
            "hotkey_queue_depth",
            "hotkey_in_flight",
            "command_queue_rejected_total",
            "command_timeout_total",
            "command_cancelled_total",
            "command_failure_total",
            "injection_latency_sample_count",
            "injection_latency_window_count",
            "injection_latency_mean_us",
            "injection_latency_p50_us",
            "injection_latency_p95_us",
            "injection_latency_p99_us",
            "injection_latency_dropped_total",
            "injection_latency_profile_dropped_total",
            "injection_latency_profiles",
            "output_interrupt_to_backend_return_sample_count",
            "output_interrupt_to_backend_return_window_count",
            "output_interrupt_to_backend_return_p50_us",
            "output_interrupt_to_backend_return_p95_us",
            "output_interrupt_to_backend_return_p99_us",
            "output_interrupt_to_backend_return_dropped_total",
            "matcher_latency_sample_count",
            "matcher_latency_window_count",
            "matcher_latency_dropped_total",
            "matcher_latency_p50_us",
            "matcher_latency_p95_us",
            "matcher_latency_p99_us",
            "window_process_identity_state",
            "usage_flush_max_duration_us",
            "usage_flushes_total",
            "usage_serialized_bytes_total",
            "usage_directory_sync_failures_total",
            "usage_flush_failures_total",
            "usage_queue_rejected_total",
            "usage_worker_failures_total",
            "usage_events_recorded_total",
            "usage_events_persisted_total",
            "usage_events_dropped_total",
            "clipboard_worker_threads",
            "clipboard_reads_in_flight",
            "clipboard_reads_total",
            "clipboard_read_failures_total",
            "clipboard_deadline_misses_total",
            "clipboard_read_max_duration_us",
            "output_health",
            "output_uncertain_total",
            "output_partial_total",
            "partial_write_total",
            "output_retiring_workers",
            "output_stalled_ms",
            "backend_shutdown_workers_active",
            "backend_shutdown_workers_started_total",
            "backend_shutdown_workers_acknowledged_total",
            "backend_shutdown_workers_timed_out_total",
            "backend_shutdown_workers_failed_total",
            "insertion_assurance",
            "compatibility_mode",
            "focus_assurance",
            "output_refused_total",
            "output_last_refusal",
            "output_unsupported_total",
            "output_last_unsupported",
            "recent_expansion_failures",
            "replacement_assurance",
            "output_reconnect_total",
            "input_reconnect_total",
            "expansion_output_acknowledgements_total",
            "input_overflow_total",
            "last_output_acknowledged_unix",
            "evdev_quarantined_events_total",
            "input_method_boundary_discarded_key_presses_total",
            "control_rejected_total",
            "memory_rss_kib",
            "memory_high_water_kib",
        ]
        .into_iter()
        .collect()
    );
}

#[test]
fn json_flag_is_recognized_in_any_position() {
    let mut args = vec!["expansions.toml".to_string(), "--json".to_string()];
    assert!(take_json_flag(&mut args));
    assert_eq!(args, vec!["expansions.toml".to_string()]);

    let mut args = vec!["--json".to_string(), "expansions.toml".to_string()];
    assert!(take_json_flag(&mut args));
    assert_eq!(args, vec!["expansions.toml".to_string()]);

    let mut args = vec!["expansions.toml".to_string()];
    assert!(!take_json_flag(&mut args));
    assert_eq!(args, vec!["expansions.toml".to_string()]);
}

#[test]
fn setup_modes_do_not_promote_unavailable_paths() {
    let no_devices = wayexpand_backend_selection::Capabilities {
        has_input_method_v2: false,
        has_virtual_keyboard: true,
        has_direct_libei_socket: false,
        has_dev_input: false,
        has_uinput: false,
        uinput_seat_supported: false,
        has_keyboard_layout_provider: false,
        dev_input_permission_required: false,
        dev_input_detection_incomplete: false,
        dev_input_partially_denied: false,
        dev_input_partially_unverified: false,
        has_window_tracker: false,
        has_x11_output: false,
        compositor: wayexpand_backend_selection::Compositor::Gnome,
    };
    let policy = OrganizationPolicy::default();
    assert!(setup_backend_for_mode("maximum", &no_devices, &policy).is_err());
    assert!(setup_backend_for_mode("experimental", &no_devices, &policy).is_err());
    let incomplete_devices = wayexpand_backend_selection::Capabilities {
        dev_input_detection_incomplete: true,
        ..no_devices.clone()
    };
    let error = setup_backend_for_mode("maximum", &incomplete_devices, &policy).unwrap_err();
    assert!(error
        .to_string()
        .contains("WX-EVDEV-DEVICE-DETECTION-INCOMPLETE"));

    let experimental = wayexpand_backend_selection::Capabilities {
        has_input_method_v2: true,
        ..no_devices
    };
    assert_eq!(
        setup_backend_for_mode("experimental", &experimental, &policy).unwrap(),
        "input-method"
    );

    // Sway and Hyprland have no EIS server; the input method passes keys
    // through its own virtual keyboard instead, so it needs that protocol.
    for compositor in [
        wayexpand_backend_selection::Compositor::Sway,
        wayexpand_backend_selection::Compositor::Hyprland,
    ] {
        let wlroots = wayexpand_backend_selection::Capabilities {
            compositor,
            ..experimental
        };
        assert_eq!(
            setup_backend_for_mode("experimental", &wlroots, &policy).unwrap(),
            "input-method"
        );
        let without_virtual_keyboard = wayexpand_backend_selection::Capabilities {
            has_virtual_keyboard: false,
            ..wlroots
        };
        assert!(
            setup_backend_for_mode("experimental", &without_virtual_keyboard, &policy).is_err()
        );
    }

    let unsupported_compositor = wayexpand_backend_selection::Capabilities {
        compositor: wayexpand_backend_selection::Compositor::River,
        ..experimental
    };
    assert!(setup_backend_for_mode("experimental", &unsupported_compositor, &policy).is_err());
}

#[test]
fn maximum_setup_offers_permission_guidance_for_raw_input() {
    let permission_pending = wayexpand_backend_selection::Capabilities {
        has_virtual_keyboard: true,
        dev_input_permission_required: true,
        compositor: wayexpand_backend_selection::Compositor::Sway,
        ..Default::default()
    };
    assert_eq!(
        setup_backend_for_mode(
            "maximum",
            &permission_pending,
            &OrganizationPolicy::default()
        )
        .unwrap(),
        "evdev"
    );
}

#[test]
fn maximum_setup_only_names_the_uinput_route_when_it_could_work() {
    let policy = OrganizationPolicy::default();
    let usable = wayexpand_backend_selection::Capabilities {
        has_uinput: true,
        uinput_seat_supported: true,
        compositor: wayexpand_backend_selection::Compositor::River,
        ..Default::default()
    };
    assert!(crate::setup::uinput_alternative(&usable, &policy).contains("--backend evdev-uinput"));
    for unusable in [
        wayexpand_backend_selection::Capabilities {
            has_uinput: false,
            ..usable.clone()
        },
        wayexpand_backend_selection::Capabilities {
            uinput_seat_supported: false,
            ..usable.clone()
        },
        wayexpand_backend_selection::Capabilities {
            compositor: wayexpand_backend_selection::Compositor::Mir,
            ..usable.clone()
        },
    ] {
        assert_eq!(crate::setup::uinput_alternative(&unusable, &policy), "");
    }
    let libei_only = OrganizationPolicy {
        safe_mode: true,
        allowed_backends: vec!["libei".into()],
        ..Default::default()
    };
    assert_eq!(crate::setup::uinput_alternative(&usable, &libei_only), "");
}

#[test]
fn maximum_setup_accepts_static_layout_fallback_on_new_desktops() {
    let policy = OrganizationPolicy::default();
    for compositor in [
        wayexpand_backend_selection::Compositor::Cosmic,
        wayexpand_backend_selection::Compositor::Niri,
        wayexpand_backend_selection::Compositor::Labwc,
        wayexpand_backend_selection::Compositor::Wayfire,
        wayexpand_backend_selection::Compositor::Mir,
        wayexpand_backend_selection::Compositor::Unknown,
    ] {
        let capabilities = wayexpand_backend_selection::Capabilities {
            has_virtual_keyboard: true,
            has_dev_input: true,
            compositor,
            ..Default::default()
        };
        assert!(
            setup_backend_for_mode_with_layout_fallback("maximum", &capabilities, &policy, true,)
                .is_ok(),
            "{compositor:?}"
        );
    }
}

#[test]
fn setup_modes_respect_runtime_backend_policy_names() {
    let capabilities = wayexpand_backend_selection::Capabilities {
        has_input_method_v2: true,
        has_direct_libei_socket: true,
        has_dev_input: true,
        dev_input_permission_required: false,
        compositor: wayexpand_backend_selection::Compositor::Gnome,
        ..Default::default()
    };
    // Input-method-v2 cannot run without its key pass-through (libei
    // here), so allowing it alone does not allow the route.
    let input_method_only = OrganizationPolicy {
        safe_mode: true,
        allowed_backends: vec!["input-method-v2".into()],
        ..Default::default()
    };
    assert!(setup_backend_for_mode("experimental", &capabilities, &input_method_only).is_err());
    let input_method_with_pass_through = OrganizationPolicy {
        allowed_backends: vec!["input-method-v2".into(), "libei".into()],
        ..input_method_only.clone()
    };
    assert_eq!(
        setup_backend_for_mode(
            "experimental",
            &capabilities,
            &input_method_with_pass_through
        )
        .unwrap(),
        "input-method"
    );
    assert!(
        setup_backend_for_mode("maximum", &capabilities, &input_method_with_pass_through).is_ok()
    );
    assert!(setup_backend_for_mode("maximum", &capabilities, &input_method_only).is_err());
    let exclusive_only = OrganizationPolicy {
        safe_mode: true,
        require_exclusive_capture: true,
        ..Default::default()
    };
    assert!(setup_backend_for_mode("maximum", &capabilities, &exclusive_only).is_err());
    assert_eq!(
        setup_backend_for_mode("experimental", &capabilities, &exclusive_only).unwrap(),
        "input-method"
    );

    // Allowing input-method-v2 does not allow IBus; it must be named.
    assert!(!setup_backend_allowed(&input_method_only, "ibus"));
    let with_ibus = OrganizationPolicy {
        allowed_backends: vec!["input-method-v2".into(), "ibus".into()],
        ..Default::default()
    };
    assert!(setup_backend_allowed(&with_ibus, "ibus"));
    // IBus replacement is not atomic, so a safe-mode atomic requirement
    // rules it out; audit mode only reports the gap.
    assert!(!setup_backend_allowed(
        &OrganizationPolicy {
            safe_mode: true,
            require_atomic_replace: true,
            ..Default::default()
        },
        "ibus"
    ));
    assert!(setup_backend_allowed(
        &OrganizationPolicy {
            require_atomic_replace: true,
            ..Default::default()
        },
        "ibus"
    ));

    let raw_only = OrganizationPolicy {
        safe_mode: true,
        allowed_backends: vec!["libei".into()],
        ..Default::default()
    };
    assert!(setup_backend_for_mode("experimental", &capabilities, &raw_only).is_err());
    assert_eq!(
        setup_backend_for_mode("maximum", &capabilities, &raw_only).unwrap(),
        "evdev"
    );

    let wlroots_only = OrganizationPolicy {
        safe_mode: true,
        allowed_backends: vec!["wlroots".into()],
        ..Default::default()
    };
    assert!(setup_backend_for_mode("maximum", &capabilities, &wlroots_only).is_err());
}

#[test]
fn recommended_mode_never_selects_evdev_even_when_available() {
    let capabilities = wayexpand_backend_selection::Capabilities {
        has_direct_libei_socket: true,
        has_dev_input: true,
        dev_input_permission_required: false,
        ..Default::default()
    };
    let recommendation = recommended_setup_backend(&capabilities, &OrganizationPolicy::default());
    assert_ne!(recommendation.backend, "evdev");
}

#[test]
fn setup_can_recommend_ibus_when_the_component_is_installed_but_not_loaded_yet() {
    let capabilities = wayexpand_backend_selection::Capabilities {
        compositor: wayexpand_backend_selection::Compositor::Gnome,
        ..Default::default()
    };
    let recommendation = crate::setup::recommended_setup_backend_with_ibus(
        &capabilities,
        true,
        &OrganizationPolicy::default(),
    );
    assert_eq!(recommendation.backend, "ibus");
}

#[test]
fn setup_recommends_portal_route_after_authorization_when_ibus_is_unavailable() {
    let capabilities = wayexpand_backend_selection::Capabilities {
        compositor: wayexpand_backend_selection::Compositor::Gnome,
        has_input_method_v2: true,
        ..Default::default()
    };
    let recommendation = crate::setup::recommended_setup_backend_with_ibus(
        &capabilities,
        false,
        &OrganizationPolicy::default(),
    );
    assert_eq!(recommendation.backend, "input-method");
    assert!(recommendation.detail.contains("authorize typing"));
    assert!(recommendation
        .detail
        .contains("raw keyboard capture will stay off"));
}

#[test]
fn capture_readiness_never_promotes_a_probe_to_verified() {
    let capabilities = wayexpand_backend_selection::Capabilities {
        has_input_method_v2: true,
        ..Default::default()
    };
    assert_eq!(
        capture_readiness(&capabilities, false, &OrganizationPolicy::default()),
        (
            "available-to-try",
            "a protocol or IBus probe succeeded; live client typing is not verified"
        )
    );
}

#[test]
fn capture_readiness_reports_raw_keyboard_permission_as_an_optional_action() {
    let capabilities = wayexpand_backend_selection::Capabilities {
        dev_input_permission_required: true,
        ..Default::default()
    };
    let (state, detail) = capture_readiness(&capabilities, false, &OrganizationPolicy::default());
    assert_eq!(state, "permission-required");
    assert!(detail.contains("explicit active-seat permission"));
    assert!(detail.contains("password fields"));
}

#[test]
fn doctor_reports_partially_accessible_keyboards() {
    let partial = wayexpand_backend_selection::Capabilities {
        has_dev_input: true,
        dev_input_partially_denied: true,
        ..Default::default()
    };
    assert_eq!(
        crate::doctor::json::raw_keyboard_access_state(&partial),
        "partial"
    );
    let full = wayexpand_backend_selection::Capabilities {
        has_dev_input: true,
        ..Default::default()
    };
    assert_eq!(
        crate::doctor::json::raw_keyboard_access_state(&full),
        "available"
    );
    assert!(crate::doctor::backends::PARTIAL_KEYBOARD_ACCESS_WARNING.contains("will not expand"));
    let unverified = wayexpand_backend_selection::Capabilities {
        has_dev_input: true,
        dev_input_partially_unverified: true,
        ..Default::default()
    };
    assert_eq!(
        crate::doctor::json::raw_keyboard_access_state(&unverified),
        "partial_unverified"
    );
}

#[test]
fn partial_keyboard_warnings_follow_the_route() {
    use crate::doctor::backends::{
        partial_keyboard_access_notice, raw_capture_route_selected,
        PARTIAL_KEYBOARD_ACCESS_WARNING, UNVERIFIED_KEYBOARD_ACCESS_WARNING,
    };
    let partial = wayexpand_backend_selection::Capabilities {
        has_dev_input: true,
        dev_input_partially_denied: true,
        ..Default::default()
    };
    let unverified = wayexpand_backend_selection::Capabilities {
        has_dev_input: true,
        dev_input_partially_unverified: true,
        ..Default::default()
    };
    // IBus and input-method routes never read /dev/input.
    assert!(!raw_capture_route_selected(Some("ibus")));
    assert!(!raw_capture_route_selected(Some("input-method")));
    assert!(raw_capture_route_selected(Some("evdev")));
    assert_eq!(partial_keyboard_access_notice(&partial, false), None);
    assert_eq!(
        partial_keyboard_access_notice(&partial, true).map(|notice| notice.0),
        Some(PARTIAL_KEYBOARD_ACCESS_WARNING)
    );
    assert_eq!(
        partial_keyboard_access_notice(&unverified, true).map(|notice| notice.0),
        Some(UNVERIFIED_KEYBOARD_ACCESS_WARNING)
    );
    assert_eq!(
        partial_keyboard_access_notice(&wayexpand_backend_selection::Capabilities::default(), true),
        None
    );
}

#[test]
fn capture_readiness_does_not_recommend_permissions_for_unknown_devices() {
    let capabilities = wayexpand_backend_selection::Capabilities {
        dev_input_detection_incomplete: true,
        ..Default::default()
    };
    let (state, detail) = capture_readiness(&capabilities, false, &OrganizationPolicy::default());
    assert_eq!(state, "detection-incomplete");
    assert!(detail.contains("no permission change is recommended"));
}

#[test]
fn certification_does_not_call_stdin_only_selection_available() {
    assert_eq!(certification_selection_status("stdin"), "unsupported");
    assert_eq!(certification_selection_status("ibus"), "available");
    assert_eq!(certification_selection_status("none"), "failed");
}

#[test]
fn human_capture_readiness_accepts_ibus_as_the_only_path() {
    assert!(capture_path_available(true, 0, 0));
    assert!(!capture_path_available(false, 0, 0));
}

#[test]
fn doctor_health_requires_a_graphical_session() {
    assert!(!display_session_flags(false, false, false));
    assert!(display_session_flags(true, false, false));
    assert!(display_session_flags(false, true, false));
    assert!(display_session_flags(false, false, true));
}

#[test]
fn control_socket_health_rejects_missing_regular_and_insecure_paths() {
    let unique = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock must be after the Unix epoch")
            .as_nanos()
    );
    let root = wayexpand_core::short_temp_dir().join(format!("wx-sock-{unique}"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let missing = root.join("missing.sock");
    assert!(!existing_control_socket_is_healthy(&missing));

    let regular = root.join("regular.sock");
    std::fs::write(&regular, b"not a socket").unwrap();
    assert!(!existing_control_socket_is_healthy(&regular));

    let socket = root.join("wayexpand.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::fs::set_permissions(&socket, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    assert!(existing_control_socket_is_healthy(&socket));
    drop(listener);

    let insecure_parent = root.join("insecure");
    std::fs::create_dir(&insecure_parent).unwrap();
    std::fs::set_permissions(
        &insecure_parent,
        std::os::unix::fs::PermissionsExt::from_mode(0o777),
    )
    .unwrap();
    let insecure_socket = insecure_parent.join("wayexpand.sock");
    let insecure_listener = std::os::unix::net::UnixListener::bind(&insecure_socket).unwrap();
    std::fs::set_permissions(
        &insecure_socket,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .unwrap();
    assert!(!existing_control_socket_is_healthy(&insecure_socket));
    drop(insecure_listener);
    std::fs::set_permissions(
        &insecure_parent,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn installed_ibus_is_available_to_try_not_certified() {
    let (state, detail) =
        capture_readiness(&Default::default(), true, &OrganizationPolicy::default());
    assert_eq!(state, "available-to-try");
    assert!(detail.contains("live client typing is not verified"));
}

#[test]
fn capture_readiness_hides_policy_disallowed_paths() {
    let capabilities = wayexpand_backend_selection::Capabilities {
        has_input_method_v2: true,
        has_virtual_keyboard: true,
        has_direct_libei_socket: true,
        has_dev_input: true,
        dev_input_permission_required: false,
        ..Default::default()
    };
    let policy = OrganizationPolicy {
        allowed_backends: vec!["none".into()],
        ..Default::default()
    };
    let (state, _) = capture_readiness(&capabilities, true, &policy);
    assert!(matches!(state, "unavailable" | "not-probed"));
}

#[test]
fn automatic_selection_health_requires_policy_permission() {
    let policy = OrganizationPolicy {
        allowed_backends: vec!["wlroots".into()],
        ..Default::default()
    };
    assert!(!automatic_selection_is_ready("evdev", "libei", &policy));
    assert!(automatic_selection_is_ready("evdev", "wlroots", &policy));
    assert!(!automatic_selection_is_ready("stdin", "wlroots", &policy));
}

#[test]
fn output_probe_without_a_capture_source_is_not_a_ready_path() {
    let capabilities = wayexpand_backend_selection::Capabilities {
        has_virtual_keyboard: true,
        ..Default::default()
    };
    let (state, detail) = capture_readiness(&capabilities, false, &OrganizationPolicy::default());
    assert!(matches!(state, "unavailable" | "not-probed"));
    assert!(
        detail.contains("no non-invasive source and output path")
            || detail.contains("no active Wayland session was detected")
    );
}

#[test]
fn preview_app_option_accepts_equals_and_separate_values() {
    let mut equals = vec![
        "--preview-app=thunderbird".to_string(),
        "config".to_string(),
    ];
    assert_eq!(
        take_option(&mut equals, "--preview-app").unwrap(),
        Some("thunderbird".into())
    );
    assert_eq!(equals, vec!["config"]);

    let mut separate = vec!["--preview-app".to_string(), "konsole".to_string()];
    assert_eq!(
        take_option(&mut separate, "--preview-app").unwrap(),
        Some("konsole".into())
    );
    assert!(separate.is_empty());
}

#[test]
fn exit_codes_follow_typed_categories_not_error_wording() {
    assert_eq!(
        exit_code_for(&usage_error("daemon socket unavailable")),
        EXIT_USAGE
    );
    assert_eq!(
        exit_code_for(&config_error("daemon socket unavailable")),
        EXIT_CONFIG
    );
    assert_eq!(
        exit_code_for(&daemon_error("configuration invalid: parse error")),
        EXIT_DAEMON
    );
    assert_eq!(
        exit_code_for(&anyhow::anyhow!("usage: this is unclassified")),
        1
    );
}

#[test]
fn help_registry_covers_every_dispatched_command() {
    // Every command `run` dispatches must have help, a typo suggestion
    // target, and a completion entry.
    let source = include_str!("main.rs");
    let start = source.find("fn run()").expect("run function");
    let end = source[start..]
        .find("\nfn help_command")
        .expect("end of run")
        + start;
    let mut missing = Vec::new();
    for piece in source[start..end].split("Some(\"").skip(1) {
        let name = &piece[..piece.find('"').expect("closing quote")];
        if name.starts_with('-') {
            continue;
        }
        if help::find(name).is_none() {
            missing.push(name.to_owned());
        }
    }
    assert!(missing.is_empty(), "commands without help: {missing:?}");
}

#[test]
fn man_page_documents_every_command() {
    let manual = include_str!("../../../docs/wayexpand.1");
    let missing: Vec<&str> = help::COMMANDS
        .iter()
        .map(|command| command.name)
        .filter(|name| {
            !manual.lines().any(|line| {
                line.starts_with(".B ")
                    && line[3..]
                        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
                        .any(|word| word == *name)
            })
        })
        .collect();
    assert!(missing.is_empty(), "docs/wayexpand.1 lacks: {missing:?}");
}

#[test]
fn pack_and_profile_help_list_their_management_actions() {
    let pack = help::plain_command_help(help::find("pack").unwrap(), "x");
    assert!(pack.contains("pack search <query>"), "{pack}");
    assert!(pack.contains("<catalog>/<pack-id>"), "{pack}");
    assert!(pack.contains("lint|test|diff|search|inspect"), "{pack}");
    assert!(pack.contains("rollback|import|verify|sign"), "{pack}");
    let profile = help::plain_command_help(help::find("profile").unwrap(), "x");
    for action in [
        "profile list",
        "create|switch|remove",
        "assign-app",
        "unassign-app",
    ] {
        assert!(profile.contains(action), "{profile}");
    }
}

#[test]
fn leftover_options_are_unknown_options_not_config_paths() {
    let error = args::config_path_arg("--bogus").unwrap_err();
    assert_eq!(exit_code_for(&error), EXIT_USAGE);
    assert!(error.to_string().contains("unknown option"));
    assert_eq!(
        args::config_path_arg("./-odd.toml").unwrap(),
        Path::new("./-odd.toml")
    );
}

#[test]
fn missing_configuration_names_the_path_and_keeps_the_config_exit_code() {
    let path = Path::new("/nonexistent/wayexpand/expansions.toml");
    let error = config_load_error(path, Config::load(path).unwrap_err());
    assert_eq!(exit_code_for(&error), EXIT_CONFIG);
    assert!(error
        .to_string()
        .starts_with(&format!("no configuration file at {}", path.display())));
}

#[test]
fn repeated_default_backups_get_distinct_names() {
    let directory = wayexpand_core::short_temp_dir()
        .join(format!("wayexpand-backup-names-{}", std::process::id()));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).unwrap();
    let source = directory.join("expansions.toml");
    fs::write(&source, "").unwrap();

    let first = default_backup_destination(&source);
    assert_eq!(first, directory.join("expansions.toml.bak"));
    create_backup(&source, &first).unwrap();
    let second = default_backup_destination(&source);
    assert_eq!(second, directory.join("expansions.toml.bak.2"));
    create_backup(&source, &second).unwrap();
    assert_eq!(
        default_backup_destination(&source),
        directory.join("expansions.toml.bak.3")
    );
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn unclassified_errors_keep_their_cause() {
    let error = normalize_error(
        Err::<(), _>(io::Error::new(io::ErrorKind::AlreadyExists, "File exists"))
            .context("creating configuration backup /x")
            .unwrap_err(),
    );
    assert_eq!(
        error.to_string(),
        "creating configuration backup /x: File exists"
    );
    assert_eq!(exit_code_for(&error), 1);
}

fn metric_lines_are_well_formed(text: &str) {
    for line in text.lines() {
        if line.starts_with("# HELP ") || line.starts_with("# TYPE ") {
            continue;
        }
        let (name_and_labels, value) = line.rsplit_once(' ').expect("sample has a value");
        assert!(value.parse::<f64>().is_ok(), "bad value in {line:?}");
        let name = name_and_labels.split('{').next().unwrap();
        assert!(
            name.starts_with("wayexpand_")
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
            "bad metric name in {line:?}"
        );
    }
}

#[test]
fn metrics_export_status_counters_without_content() {
    let snapshot = serde_json::json!({
        "response": "running",
        "route_id": "kde-evdev-libei",
        "source": "evdev",
        "backend": "libei",
        "state": "connected",
        "config_state": "ok",
        "output_health": "ok",
        "output_partial_total": 2,
        "partial_write_total": 2,
        "route_available": true,
        "matching_available": true,
        "paused": false,
        "window_tracker_connected": true,
        "window_tracker_state": "reconnecting",
        "window_tracker_reconnect_attempts_total": 3,
        "window_tracker_disconnects_total": 2,
        "window_tracker_last_failure_reason": "tracker_disconnected",
        "window_tracker_last_connected_unix": 1794268800,
        "window_tracker_reconnect_backoff_ms": 1000,
        "command_queue_depth": 2,
        "command_worker_threads": 1,
        "hotkey_worker_threads": 1,
        "connect_workers_active": 1,
        "clipboard_worker_threads": 1,
        "suppressed_expansions_total": 4,
        "input_connection_failures_total": 5,
        "output_connection_failures_total": 6,
        "output_reconnect_total": 3,
        "future_counter_total": "7",
        "config": "/home/user/secret-project/expansions.toml",
        "recent_expansion_outcomes": "[{\"trigger\":\";pw\"}]",
    });
    let upgrade = serde_json::json!({"commit_matches": true});
    let text = commands::metrics::render_metrics(
        Some(&snapshot),
        &upgrade,
        &commands::metrics::ConfigMetrics::Valid {
            files_loaded: 2,
            expansions: 10,
            hotkeys: 1,
            policy_violations: 0,
        },
    );
    metric_lines_are_well_formed(&text);
    for expected in [
        "wayexpand_daemon_up 1",
        "wayexpand_daemon_build_matches 1",
        "wayexpand_daemon_route_info{route_id=\"kde-evdev-libei\",source=\"evdev\",backend=\"libei\",state=\"connected\"} 1",
        "wayexpand_daemon_window_tracker_info{state=\"reconnecting\",last_failure_reason=\"tracker_disconnected\"} 1",
        "wayexpand_daemon_window_tracker_last_connected_unix 1794268800",
        "wayexpand_daemon_window_tracker_reconnect_backoff_milliseconds 1000",
        "wayexpand_daemon_window_tracker_reconnect_attempts_total 3",
        "wayexpand_daemon_window_tracker_disconnects_total 2",
        "wayexpand_daemon_command_queue_depth 2",
        "wayexpand_daemon_route_available 1",
        "wayexpand_daemon_matching_available 1",
        "wayexpand_daemon_command_worker_threads 1",
        "wayexpand_daemon_hotkey_worker_threads 1",
        "wayexpand_daemon_connection_workers_active 1",
        "wayexpand_daemon_clipboard_worker_threads 1",
        "wayexpand_daemon_suppressed_expansions_total 4",
        "wayexpand_daemon_input_connection_failures_total 5",
        "wayexpand_daemon_output_connection_failures_total 6",
        "# TYPE wayexpand_daemon_output_reconnect_total counter",
        "wayexpand_daemon_output_reconnect_total 3",
        "wayexpand_daemon_output_partial_insertions_total 2",
        "wayexpand_daemon_partial_write_total 2",
        "wayexpand_daemon_future_counter_total 7",
        "wayexpand_config_valid 1",
        "wayexpand_config_expansions 10",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    assert!(!text.contains("secret-project"));
    assert!(!text.contains(";pw"));
}

#[test]
fn metrics_escape_labels_and_report_a_stopped_daemon() {
    let snapshot = serde_json::json!({
        "response": "running",
        "route_id": "odd\"route\\\nid",
    });
    let text = commands::metrics::render_metrics(
        Some(&snapshot),
        &serde_json::json!({}),
        &commands::metrics::ConfigMetrics::Invalid,
    );
    metric_lines_are_well_formed(&text);
    assert!(text.contains("route_id=\"odd\\\"route\\\\\\nid\""));
    assert!(text.contains("wayexpand_config_valid 0"));
    assert!(!text.contains("wayexpand_config_expansions"));

    let stopped = commands::metrics::render_metrics(
        None,
        &crate::doctor::status::upgrade_status_unavailable(),
        &commands::metrics::ConfigMetrics::Invalid,
    );
    metric_lines_are_well_formed(&stopped);
    assert!(stopped.contains("wayexpand_daemon_up 0"));
    assert!(stopped.contains("wayexpand_daemon_build_matches 0"));
    assert!(!stopped.contains("wayexpand_daemon_route_info"));
}

#[test]
fn doctor_describes_the_control_service_beside_ibus_by_what_each_part_does() {
    let control = serde_json::json!({
        "state": "connected",
        "source": "stdin",
        "backend": "libei",
        "capture_sensitive_focus": false,
        "inject_insertion_mode": "libei keysym fallback",
        "inject_full_unicode": false,
        "replacement_assurance": "blocked",
    });
    let services = crate::services::ServiceInventory::default();
    let beside_ibus =
        crate::doctor::status::session_capabilities_with(&control, &services, &|| true);
    assert_eq!(beside_ibus["service_role"], "ibus-control-companion");
    assert_eq!(beside_ibus["capture"]["status"], "ibus-engine");
    assert_eq!(
        beside_ibus["password_field_protection"]["status"],
        "ibus-content-type"
    );
    assert_eq!(
        beside_ibus["replacement_assurance"]["status"],
        "ibus-surrounding-text"
    );
    assert!(beside_ibus["injection"]["summary"]
        .as_str()
        .unwrap()
        .starts_with("For quick insert and hotkeys only"));

    // Without a selected IBus route nothing expands, and the report stays
    // the daemon's own.
    let alone = crate::doctor::status::session_capabilities_with(&control, &services, &|| false);
    assert_eq!(alone["capture"]["status"], "simulated");
    assert_eq!(alone["replacement_assurance"]["status"], "blocked");
    assert!(alone.get("service_role").is_none());

    // A capturing daemon is never relabelled, even with IBus selected.
    let evdev = serde_json::json!({"state": "connected", "source": "evdev", "backend": "libei"});
    let report = crate::doctor::status::session_capabilities_with(&evdev, &services, &|| true);
    assert_ne!(report["capture"]["status"], "ibus-engine");
    // Nor is a disconnected control service.
    let down = serde_json::json!({"state": "disconnected", "source": "stdin"});
    let report = crate::doctor::status::session_capabilities_with(&down, &services, &|| true);
    assert!(report.get("service_role").is_none());
}

/// `wayexpand status` at a terminal answers in words: running, expanding or
/// why not, which library, and where to look next.
/// WX-1230B-08: on the IBus route the status states the pause the engine
/// is actually under, not only that the control service is paused.
#[test]
fn the_ibus_route_status_states_the_pause_in_effect() {
    use crate::commands::daemon::companion_pause_line;
    use wayexpand_backend_ibus::pause::PauseAgreement as A;
    use wayexpand_backend_ibus::pause::RouteEnginePause as E;
    let line = |agreement: Option<A>, service_paused: bool| {
        companion_pause_line(&agreement.map_or(E::NoStatus, E::Engine), service_paused)
    };
    assert_eq!(line(Some(A::Running), true), None);
    assert!(line(Some(A::Paused), false)
        .unwrap()
        .contains("paused everywhere"));
    assert!(line(Some(A::PausePending), true)
        .unwrap()
        .contains("may still expand"));
    assert!(line(Some(A::ResumePending), false)
        .unwrap()
        .contains("still applies the pause"));
    assert!(line(Some(A::Unknown), false)
        .unwrap()
        .contains("counts as paused"));
    assert!(line(Some(A::Unsupported), false)
        .unwrap()
        .contains("predates"));
    assert!(line(None, true).unwrap().contains("reports no status yet"));
    assert_eq!(line(None, false), None);
    for agreement in [A::Paused, A::PausePending, A::ResumePending, A::Unknown] {
        assert!(!line(Some(agreement), true)
            .unwrap()
            .contains("this service is paused"));
    }
    // WX-1230E-10: several engines never read as "paused everywhere".
    let ambiguous = companion_pause_line(
        &E::Ambiguous("2 WayExpand IBus engines are running (processes 1, 2)".into()),
        true,
    )
    .unwrap();
    assert!(ambiguous.contains("cannot be confirmed"), "{ambiguous}");
    assert!(!ambiguous.contains("paused everywhere"), "{ambiguous}");
}

#[test]
fn human_status_says_whether_and_why_not_expanding() {
    let paused = serde_json::json!({
        "state": "running", "source": "input-method", "backend": "input-method-v2",
        "paused": true, "matching_available": false,
        "config": "/home/u/.config/wayexpand/expansions.toml", "config_state": "ok",
        "config_enabled_expansions": 3
    });
    let text = crate::commands::daemon::human_status(&paused);
    assert!(text.starts_with("WayExpand is running."), "{text}");
    assert!(text.contains("Expanding: no, paused"), "{text}");
    assert!(text.contains("3 snippet(s) enabled"), "{text}");
    assert!(text.contains("wayexpand debug"), "{text}");

    let disconnected = serde_json::json!({
        "state": "running", "source": "evdev", "backend": "libei",
        "paused": false, "matching_available": false,
        "matching_unavailable_reason": "capture_disconnected", "config_state": "reload-rejected",
        "config": "/x.toml"
    });
    let text = crate::commands::daemon::human_status(&disconnected);
    assert!(text.contains("no keyboard capture is connected"), "{text}");
    assert!(text.contains("last edit rejected"), "{text}");

    let ready =
        serde_json::json!({"state": "running", "paused": false, "matching_available": true});
    assert!(crate::commands::daemon::human_status(&ready).contains("Expanding: yes"));
    // WX-1229D-12: policy refusals are explained; a pending library load
    // is not a rejected edit.
    let policy = serde_json::json!({
        "state": "running", "paused": false, "matching_available": false,
        "matching_unavailable_reason": "organization_policy_route_incompatible",
        "config": "/x.toml", "config_state": "loading"
    });
    let text = crate::commands::daemon::human_status(&policy);
    assert!(text.contains("organization's policy"), "{text}");
    assert!(text.contains("— loading"), "{text}");
    assert!(!text.contains("rejected"), "{text}");
    let loading = serde_json::json!({
        "state": "running", "paused": false, "matching_available": false,
        "matching_unavailable_reason": "configuration_unhealthy",
        "config": "/x.toml", "config_state": "loading"
    });
    let text = crate::commands::daemon::human_status(&loading);
    assert!(
        text.contains("waiting for the snippet library to load"),
        "{text}"
    );
    assert!(!text.contains("did not load"), "{text}");
}

/// `wayexpand debug` on the IBus route: the control companion's missing
/// capture is by design, not a WX-INPUT-001 fault.
#[test]
fn the_ibus_companion_is_not_a_capture_fault() {
    let companion = serde_json::json!({
        "source": "stdin", "state": "running",
        "route_available": false, "matching_available": false
    });
    assert!(!crate::diagnostics::daemon_cannot_match(&companion, true));
    assert!(crate::diagnostics::daemon_cannot_match(&companion, false));
    let healthy = serde_json::json!({"route_available": true, "matching_available": true});
    assert!(!crate::diagnostics::daemon_cannot_match(&healthy, false));
}

/// A bare `wayexpand` starts with where you stand and one next command.
#[test]
fn bare_wayexpand_says_where_you_stand() {
    use crate::where_you_stand_line as line;
    assert!(line(false, None, false).contains("wayexpand setup"));
    assert!(line(true, None, false).contains("not running"));
    let paused = serde_json::json!({"paused": true, "matching_available": false});
    assert!(line(true, Some(&paused), false).contains("wayexpand resume"));
    let off = serde_json::json!({"paused": false, "matching_available": false});
    assert!(line(true, Some(&off), false).contains("not expanding"));
    assert!(line(true, Some(&off), true).contains("wayexpand why"));
    let on = serde_json::json!({"paused": false, "matching_available": true});
    assert!(line(true, Some(&on), false).contains("wayexpand why"));
    // WX-1229D-12: a live daemon serving a custom configuration outranks
    // the missing default file.
    assert!(line(false, Some(&on), false).contains("running"));
    // On the IBus route the service's pause is not the engine's.
    let companion_paused = line(true, Some(&paused), true);
    assert!(
        companion_paused.contains("ibus status"),
        "{companion_paused}"
    );
    assert!(!companion_paused.starts_with("WayExpand is paused"));
}

/// WX-1229D-12: `why` takes a trigger after `--` (so it may start with
/// `-`), and a trigger check has no JSON form.
#[test]
fn why_accepts_dash_triggers_after_the_terminator() {
    use crate::commands::why::parse_why_args as parse;
    let args = |list: &[&str]| {
        list.iter()
            .map(|value| (*value).to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(parse(args(&[])).unwrap(), (false, None));
    assert_eq!(parse(args(&["--json"])).unwrap(), (true, None));
    assert_eq!(
        parse(args(&[";sig"])).unwrap(),
        (false, Some(";sig".into()))
    );
    assert_eq!(
        parse(args(&["--", "-sig"])).unwrap(),
        (false, Some("-sig".into()))
    );
    assert_eq!(
        parse(args(&["--", "--json"])).unwrap(),
        (false, Some("--json".into()))
    );
    for refused in [
        &["-sig"][..],
        &[";sig", "--json"],
        &["--json", "--", "-sig"],
        &["--", "a", "b"],
        &[";a", ";b"],
    ] {
        assert!(parse(args(refused)).is_err(), "{refused:?}");
    }
}

/// WX-1229D-11: with IBus selected, a refused consent is an error finding in
/// the default `debug` report even though the control companion is healthy;
/// with IBus not the route, the same check is not a finding.
#[test]
fn debug_reports_ibus_consent_refusals_only_on_the_ibus_route() {
    use wayexpand_backend_ibus::chain;
    let report = chain::IbusChainReport {
        desktop: chain::IbusDesktop::Gnome,
        checks: vec![chain::IbusCheck {
            id: "consent",
            title: "Replacements are allowed",
            state: chain::IbusCheckState::Fail,
            problem_id: None,
            detail: "compatibility_mode is \"off\"".into(),
            fix: Some("run `wayexpand setup --backend ibus`".into()),
            remediation: None,
        }],
        activity: None,
    };
    let findings = crate::diagnostics::ibus_route_findings(&report, true);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].id, "WX-POLICY-001");
    assert!(matches!(
        findings[0].severity,
        crate::diagnostics::Severity::Error
    ));
    assert!(crate::diagnostics::ibus_route_findings(&report, false).is_empty());
}

/// WX-1229C-08: a run finishing a GNOME setup paused for logout names each
/// recorded choice it does not repeat, instead of silently finishing with
/// a different plan.
#[test]
fn a_finishing_run_names_the_choices_it_does_not_repeat() {
    use wayexpand_core::{gnome_setup_plan, CompatibilityMode::TrackedFocus};
    let paused = gnome_setup_plan(TrackedFocus, true, true, "1.0+abc");
    let changes = crate::commands::system::describe_plan_changes(
        &paused,
        &gnome_setup_plan(TrackedFocus, true, false, "1.0+abc"),
    );
    assert_eq!(changes.len(), 1);
    assert!(changes[0].contains("not repeated") && changes[0].contains("currently unavailable"));
    // IBus setup refuses `--evdev-apps`, so the advice must not suggest it.
    assert!(!changes[0].contains("--evdev-apps"), "{}", changes[0]);
    assert!(crate::commands::system::describe_plan_changes(&paused, &paused).is_empty());
}

/// WX-1229D-09: reading the plan's compatibility mode leaves a legacy
/// configuration (snippets without IDs) byte for byte unchanged.
#[test]
fn a_setup_plan_does_not_migrate_a_legacy_config() {
    let suffix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = wayexpand_core::short_temp_dir().join(format!("wayexpand-plan-legacy-{suffix}"));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("config.toml");
    let legacy = "[settings]\ncompatibility_mode = 'tracked-focus'\n\
                  [[expansion]]\ntrigger = ';sig'\nreplacement = 'Best'\n";
    std::fs::write(&path, legacy).unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    if let Err(error) = Config::load_read_only(&path) {
        panic!("{}", error.safe_summary());
    }
    assert_eq!(
        crate::commands::system::plan_compatibility_mode(&path),
        wayexpand_core::CompatibilityMode::TrackedFocus
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), legacy);
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        1,
        "no backup or sidecar was written"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
