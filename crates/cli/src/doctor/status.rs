//! Daemon status reading and its JSON representation.

use super::broker::broker_diagnostics;
use crate::*;

pub(crate) fn read_daemon_status() -> Result<String> {
    wayexpand_core::DaemonClient::from_environment()?
        .status()
        .map_err(Into::into)
}

pub(crate) struct CliInstallIdentity {
    pub(crate) active_user_install_detected: bool,
    pub(crate) cli_matches_active_user_install: Option<bool>,
    pub(crate) active_user_cli: Option<PathBuf>,
}

/// Compare the current executable with the content-addressed user install,
/// when that install is present. A source build or distribution package must
/// not infer that restarting the user service will make it match this CLI.
pub(crate) fn cli_install_identity() -> CliInstallIdentity {
    let active_user_cli = env::var_os("HOME").map(PathBuf::from).and_then(|home| {
        let current = home.join(".local/lib/wayexpand/current");
        let is_active_link = fs::symlink_metadata(&current)
            .ok()
            .is_some_and(|metadata| metadata.file_type().is_symlink());
        is_active_link.then(|| current.join("bin/wayexpand"))
    });
    let running_cli = env::current_exe().ok();
    let active_user_install_detected = active_user_cli.is_some();
    let cli_matches_active_user_install = active_user_cli
        .as_deref()
        .and_then(|active| executable_paths_match(active, running_cli.as_deref()));
    CliInstallIdentity {
        active_user_install_detected,
        cli_matches_active_user_install,
        active_user_cli,
    }
}

pub(crate) fn executable_paths_match(
    expected: &std::path::Path,
    actual: Option<&std::path::Path>,
) -> Option<bool> {
    let expected = expected.canonicalize().ok()?;
    let actual = actual?.canonicalize().ok()?;
    Some(expected == actual)
}

pub(crate) fn cli_install_recovery_advice(matches: Option<bool>) -> &'static str {
    match matches {
        Some(false) => "This CLI does not match the active user-local payload. Run `~/.local/lib/wayexpand/current/bin/wayexpand upgrade-status` to assess that installation before deciding whether a restart is needed.",
        Some(true) => "This CLI matches the active user-local payload. Run `wayexpand upgrade-status` for the service-specific recovery action before restarting.",
        None => "This CLI cannot verify its identity against the daemon's installation. Run `wayexpand upgrade-status` with the active installation's CLI before deciding whether a restart is needed.",
    }
}

pub(crate) fn status_as_json(response: &str) -> Result<serde_json::Value> {
    let mut object = serde_json::Map::new();
    let status = wayexpand_core::DaemonStatus::parse(response);
    if !status.response().is_empty() {
        object.insert("response".into(), status.response().into());
    }
    for (key, value) in status.fields() {
        let value = match value {
            "true" => serde_json::Value::Bool(true),
            "false" => serde_json::Value::Bool(false),
            value
                if matches!(
                    key,
                    "command_queue_depth"
                        | "command_worker_threads"
                        | "hotkey_worker_threads"
                        | "command_in_flight"
                        | "expansion_command_queue_depth"
                        | "expansion_command_in_flight"
                        | "hotkey_queue_depth"
                        | "hotkey_in_flight"
                        | "command_queue_rejected_total"
                        | "command_timeout_total"
                        | "command_cancelled_total"
                        | "command_failure_total"
                        | "status_schema"
                        | "config_generation"
                        | "config_validation_error_count"
                        | "config_loaded_at_unix"
                        | "config_last_successful_reload_unix"
                        | "config_enabled_expansions"
                        | "config_disabled_expansions"
                        | "config_generate_only_expansions"
                        | "window_tracker_reconnect_attempts_total"
                        | "window_tracker_disconnects_total"
                        | "window_tracker_updates_total"
                        | "window_tracker_last_connected_unix"
                        | "window_tracker_reconnect_backoff_ms"
                        | "input_events_total"
                        | "matcher_evaluations_total"
                        | "matches_found_total"
                        | "expansion_attempts_total"
                        | "expansion_output_acknowledgements_total"
                        | "expansions_rejected_total"
                        | "diagnostic_events_dropped_total"
                        | "input_last_connected_unix"
                        | "output_last_connected_unix"
                        | "input_reconnect_attempts"
                        | "output_reconnect_attempts"
                        | "input_reconnect_backoff_ms"
                        | "output_reconnect_backoff_ms"
                        | "last_output_acknowledged_unix"
                        | "output_queue_latency_sample_count"
                        | "output_queue_latency_window_count"
                        | "output_queue_latency_p50_us"
                        | "output_queue_latency_p95_us"
                        | "output_queue_latency_p99_us"
                        | "output_queue_latency_dropped_total"
                        | "suppressed_expansions_total"
                        | "input_connection_failures_total"
                        | "output_connection_failures_total"
                        | "inject_max_text_chars"
                        | "inject_expected_throughput_chars_per_sec"
                        | "injection_latency_sample_count"
                        | "injection_latency_window_count"
                        | "injection_latency_mean_us"
                        | "injection_latency_p50_us"
                        | "injection_latency_p95_us"
                        | "injection_latency_p99_us"
                        | "output_interrupt_to_backend_return_sample_count"
                        | "output_interrupt_to_backend_return_window_count"
                        | "output_interrupt_to_backend_return_p50_us"
                        | "output_interrupt_to_backend_return_p95_us"
                        | "output_interrupt_to_backend_return_p99_us"
                        | "output_interrupt_to_backend_return_dropped_total"
                        | "matcher_latency_sample_count"
                        | "matcher_latency_window_count"
                        | "matcher_latency_p50_us"
                        | "matcher_latency_p95_us"
                        | "matcher_latency_p99_us"
                        | "usage_flush_max_duration_us"
                        | "usage_flushes_total"
                        | "usage_serialized_bytes_total"
                        | "usage_directory_sync_failures_total"
                        | "usage_flush_failures_total"
                        | "usage_queue_rejected_total"
                        | "usage_worker_failures_total"
                        | "usage_events_recorded_total"
                        | "usage_events_persisted_total"
                        | "usage_events_dropped_total"
                        | "clipboard_worker_threads"
                        | "clipboard_reads_in_flight"
                        | "clipboard_reads_total"
                        | "clipboard_read_failures_total"
                        | "clipboard_deadline_misses_total"
                        | "clipboard_read_max_duration_us"
                        | "output_uncertain_total"
                        | "output_partial_total"
                        | "partial_write_total"
                        | "output_retiring_workers"
                        | "output_stalled_ms"
                        | "recovery_withdrawals_unconfirmed"
                        | "recovery_withdrawals_untracked_total"
                        | "backend_shutdown_workers_active"
                        | "backend_shutdown_workers_started_total"
                        | "backend_shutdown_workers_acknowledged_total"
                        | "backend_shutdown_workers_timed_out_total"
                        | "backend_shutdown_workers_failed_total"
                        | "output_reconnect_total"
                        | "output_unsupported_total"
                        | "input_reconnect_total"
                        | "input_overflow_total"
                        | "evdev_quarantined_events_total"
                        | "input_method_boundary_discarded_key_presses_total"
                        | "control_rejected_total"
                        | "memory_rss_kib"
                        | "memory_high_water_kib"
                        | "output_refused_total"
                ) =>
            {
                match value.parse::<u64>() {
                    Ok(number) => serde_json::Value::Number(number.into()),
                    Err(_) => value.into(),
                }
            }
            value if key == "injection_latency_profiles" => serde_json::from_str(value)
                .unwrap_or_else(|_| serde_json::Value::String(value.into())),
            value if key == "sandbox_security" => serde_json::from_str(value)
                .unwrap_or_else(|_| serde_json::Value::String(value.into())),
            value if key == "recent_expansion_failures" => parse_outcome_history(value),
            value if key == "recent_expansion_outcomes" => parse_outcome_history(value),
            _ => value.into(),
        };
        object.insert(key.to_owned(), value);
    }
    object.insert(
        "action_broker".into(),
        broker_diagnostics(
            Config::load_read_only(default_config_path())
                .map(|loaded| loaded.config)
                .ok()
                .as_ref(),
        ),
    );
    Ok(serde_json::Value::Object(object))
}

/// Older daemons may omit `application_result` from the content-free output
/// history. Preserve the field's contract for CLI consumers without
/// overstating what the older protocol could observe: an acknowledged output
/// is unverified at the application, while unknown states remain unknown.
fn parse_outcome_history(value: &str) -> serde_json::Value {
    let Ok(mut history) = serde_json::from_str::<serde_json::Value>(value) else {
        return serde_json::Value::String(value.into());
    };
    let Some(records) = history.as_array_mut() else {
        return history;
    };
    for record in records {
        let Some(fields) = record.as_object_mut() else {
            continue;
        };
        if fields.contains_key("application_result") {
            continue;
        }
        let completion = fields
            .get("completion")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        let insertion_attempted = fields
            .get("insertion_attempted")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let result = match completion {
            "applied" | "inserted; cursor placement failed" => "unverified",
            "partial_write" | "application outcome unknown" => "unknown",
            "not applied" if insertion_attempted => "not_applied",
            "not applied" => "not_attempted",
            _ if insertion_attempted => "unknown",
            _ => "not_attempted",
        };
        fields.insert("application_result".into(), result.into());
    }
    history
}

pub(crate) fn runtime_capabilities_from_status(snapshot: &serde_json::Value) -> serde_json::Value {
    let value = |key: &str| {
        snapshot
            .get(key)
            .cloned()
            .unwrap_or(serde_json::Value::Null)
    };
    serde_json::json!({
        "capture": {
            "sensitive_focus": value("capture_sensitive_focus"),
            "exclusive": value("capture_exclusive"),
            "reliable_key_state": value("capture_reliable_key_state"),
            "key_passthrough": value("capture_key_passthrough"),
            "composition_aware": value("capture_composition_aware"),
            "local_compose_aware": value("capture_local_compose_aware"),
            "layout_aware": value("capture_layout_aware"),
            "layout_state": value("capture_layout_state"),
        },
        "window_context": {
            "tracker_connected": value("window_tracker_connected"),
            "tracker_state": value("window_tracker_state"),
            "tracker_reconnect_attempts_total": value("window_tracker_reconnect_attempts_total"),
            "tracker_disconnects_total": value("window_tracker_disconnects_total"),
            "tracker_last_failure_reason": value("window_tracker_last_failure_reason"),
            "tracker_last_connected_unix": value("window_tracker_last_connected_unix"),
            "tracker_reconnect_backoff_ms": value("window_tracker_reconnect_backoff_ms"),
        },
        "injection": {
            "insertion_mode": value("inject_insertion_mode"),
            "max_text_chars": value("inject_max_text_chars"),
            "expected_throughput_chars_per_sec": value("inject_expected_throughput_chars_per_sec"),
            "atomic_replace": value("inject_atomic_replace"),
            "full_unicode": value("inject_full_unicode"),
            "cursor_reposition": value("inject_cursor_reposition"),
            "key_passthrough": value("inject_key_passthrough"),
        },
    })
}

/// Output-route health from a daemon status snapshot, with recovery
/// guidance when a retired output worker blocks reconnection.
pub(crate) fn output_health_from_status(
    snapshot: &serde_json::Value,
    services: &crate::services::ServiceInventory,
) -> serde_json::Value {
    let health = snapshot
        .get("output_health")
        .and_then(serde_json::Value::as_str);
    let restart =
        services.restart_advice(snapshot.get("source").and_then(serde_json::Value::as_str));
    let recovery = (health == Some("stalled")).then(|| {
        format!(
            "a retired output worker is still inside a compositor or portal call, so output \
             will not reconnect (a late operation could otherwise type into another window); \
             {restart}"
        )
    });
    serde_json::json!({
        "health": health,
        "uncertain_transactions_total": snapshot.get("output_uncertain_total"),
        "partial_insertions_total": snapshot.get("output_partial_total"),
        "retiring_workers": snapshot.get("output_retiring_workers"),
        "stalled_ms": snapshot.get("output_stalled_ms"),
        "recovery": recovery,
    })
}

/// How the daemon's output route is assured, with a plain explanation of
/// what that means for the user's text.
pub(crate) fn insertion_from_status(snapshot: &serde_json::Value) -> serde_json::Value {
    let text = |key: &str| snapshot.get(key).and_then(serde_json::Value::as_str);
    let assurance = text("replacement_assurance").or_else(|| text("insertion_assurance"));
    let mode = text("compatibility_mode").unwrap_or("off");
    let focus = text("focus_assurance");
    let explanation = match assurance {
        Some("verified") => Some(
            "target-text verified: the input method checks the field's own text before replacing a \
             trigger, and the edit is bound to that field"
                .to_owned(),
        ),
        Some("focus-tracked-best-effort") => Some(
            "focus-tracked best effort: the tracker confirms the focused window, but the route \
             cannot verify that the text at the cursor still matches the trigger"
                .to_owned(),
        ),
        Some("unverified") => Some(
            "unverified replacement: this explicitly allowed keystroke route cannot verify the \
             target field, focus, or text it erases"
                .to_owned(),
        ),
        Some("compatibility") => Some(format!(
            "legacy compatibility status ({mode}): keystrokes erase the trigger without seeing \
             the field's text; {}",
            match focus {
                Some("tracker") =>
                    "a window tracker confirms focus, but text and cursor remain unchecked",
                Some("unconfirmed") => "focus cannot be confirmed",
                Some("protocol") => "the protocol binds output to the text field",
                _ => "focus assurance is unknown",
            }
        )),
        Some("blocked") => Some(
            "blocked: this keystroke route cannot verify what it erases, so typed expansions \
             are refused. Use a verified route (`wayexpand setup`), or opt in with \
             `compatibility_mode = \"tracked-focus\"` (requires the KDE window tracker) or \
             `\"untracked-focus\"` under [settings]"
                .to_owned(),
        ),
        Some("unavailable") => Some("no output route is connected".to_owned()),
        _ => None,
    };
    let last_refusal = text("output_last_refusal").filter(|reason| *reason != "none");
    serde_json::json!({
        "assurance": assurance,
        "replacement_assurance": assurance,
        "compatibility_mode": text("compatibility_mode"),
        "focus": focus,
        "refused_total": snapshot.get("output_refused_total"),
        "last_refusal": last_refusal,
        "explanation": explanation,
    })
}

/// Whether the GNOME/IBus route is the selected input method, from the IBus
/// chain diagnosis (read once per process).
pub(crate) fn ibus_route_selected() -> bool {
    static SELECTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SELECTED.get_or_init(|| {
        wayexpand_backend_ibus::chain::diagnose()
            .checks
            .iter()
            .any(|check| {
                check.id == "selected"
                    && check.state == wayexpand_backend_ibus::chain::IbusCheckState::Pass
            })
    })
}

/// The running daemon is the control service (it reads no keyboard: source
/// `stdin`) beside a selected IBus route. Expansions are then matched and
/// committed by the IBus engine, and this daemon only types quick insert and
/// hotkey output, so its capture and replacement reports say nothing about
/// expansions. The IBus selection is read only when the source qualifies.
pub(crate) fn is_ibus_control_companion(snapshot: &serde_json::Value) -> bool {
    is_control_service(snapshot) && ibus_route_selected()
}

fn is_control_service(snapshot: &serde_json::Value) -> bool {
    matches!(
        snapshot.get("source").and_then(serde_json::Value::as_str),
        Some("stdin" | "control")
    ) && matches!(
        snapshot.get("state").and_then(serde_json::Value::as_str),
        Some("connected" | "running")
    )
}

/// Explain the five operational capabilities users most need to understand.
/// These describe the daemon's current report and deliberately do not claim
/// real-client certification based on protocol discovery alone.
pub(crate) fn session_capabilities_from_status(
    snapshot: &serde_json::Value,
    services: &crate::services::ServiceInventory,
) -> serde_json::Value {
    session_capabilities_with(snapshot, services, &ibus_route_selected)
}

/// [`session_capabilities_from_status`] with the IBus selection supplied,
/// so tests need no desktop session.
pub(crate) fn session_capabilities_with(
    snapshot: &serde_json::Value,
    services: &crate::services::ServiceInventory,
    ibus_selected: &dyn Fn() -> bool,
) -> serde_json::Value {
    let mut report = daemon_session_capabilities(snapshot, services);
    if is_control_service(snapshot) && ibus_selected() {
        describe_ibus_control_companion(&mut report);
    }
    report
}

/// Rewrite the capabilities of a control service beside IBus so they
/// describe what each part does: IBus captures and replaces for expansions,
/// the control service only types quick insert and hotkey output.
fn describe_ibus_control_companion(report: &mut serde_json::Value) {
    report["service_role"] = serde_json::json!("ibus-control-companion");
    report["capture"] = capability(
        "ibus-engine",
        "Expansions are captured by the WayExpand IBus engine in each application, not by this service.",
        "The running service is the control service: it reads no keyboard and handles the control socket, quick insert and hotkeys.",
        vec!["The IBus route report below covers the engine; check an application with `wayexpand ibus watch`."],
    );
    if let Some(summary) = report["injection"]["summary"].as_str() {
        report["injection"]["summary"] = serde_json::json!(format!(
            "For quick insert and hotkeys only: {summary} Expansions are committed by IBus."
        ));
    }
    report["password_field_protection"] = capability(
        "ibus-content-type",
        "IBus capture stays off until the focused field reports a non-sensitive content type.",
        "This relies on each application reporting its fields correctly; the control service captures no keys.",
        vec!["Never test with real credentials; check a password field with `wayexpand ibus watch`."],
    );
    report["replacement_assurance"] = capability(
        "ibus-surrounding-text",
        "IBus replaces a trigger only when the application's surrounding text matches it, then commits the expansion.",
        "The control service captures no keys and erases nothing; its keystroke-route assurance does not apply to expansions.",
        vec!["Replacement in each application is not verified; try a harmless snippet in the apps you use."],
    );
}

fn daemon_session_capabilities(
    snapshot: &serde_json::Value,
    services: &crate::services::ServiceInventory,
) -> serde_json::Value {
    let start_advice = services.start_advice();
    let text = |key: &str| snapshot.get(key).and_then(serde_json::Value::as_str);
    let boolean = |key: &str| snapshot.get(key).and_then(serde_json::Value::as_bool);
    let connected = matches!(text("state"), Some("connected" | "running"));
    let source = text("source");
    let backend = text("backend");
    let source_name = source.unwrap_or("unknown source");
    let backend_name = backend.unwrap_or("unknown backend");
    let unavailable = !connected;

    let mut capture = if unavailable {
        capability(
            "unavailable",
            "No connected capture route is reported by the daemon.",
            "Physical keyboard capture is not confirmed in this session.",
            vec![start_advice.as_str()],
        )
    } else if source == Some("stdin") {
        capability(
            "simulated",
            "The active source is stdin; this does not capture physical keyboard input.",
            "stdin is useful for tests and cannot establish desktop capture readiness.",
            vec!["Configure a supported input source with `wayexpand setup`, then inspect the new active route."],
        )
    } else if source.is_none() {
        capability(
            "unknown",
            "The daemon is connected but did not report its capture source.",
            "Capture behavior cannot be attributed to a route.",
            vec!["Check `wayexpand upgrade-status` and update the CLI and daemon together."],
        )
    } else {
        let exclusive = boolean("capture_exclusive");
        capability(
            match exclusive {
                Some(true) => "active-exclusive",
                Some(false) => "active-shared",
                None => "active-capability-unknown",
            },
            &format!("The daemon reports {source_name} capture connected."),
            &format!("Exclusive capture: {}. Key state reliable: {}. Layout state: {}.", display_bool(exclusive), display_bool(boolean("capture_reliable_key_state")), text("capture_layout_state").unwrap_or("unknown")),
            vec!["If layout state is unavailable, evdev disables layout-dependent matching and hotkeys. Choose an input route with compositor layout tracking to use those features.", "Try a harmless test snippet in the application you use; this live status does not certify physical key delivery across clients."],
        )
    };
    capture["layout_state"] = serde_json::json!(text("capture_layout_state"));

    let insertion_mode = text("inject_insertion_mode");
    let injection = if unavailable {
        capability(
            "unavailable",
            "No connected injection route is reported by the daemon.",
            "Text insertion cannot be confirmed in this session.",
            vec![start_advice.as_str()],
        )
    } else if let Some(mode) = insertion_mode {
        let full_unicode = boolean("inject_full_unicode");
        let summary = if mode.contains("keysym fallback") {
            format!("{backend_name} is inserting with {mode}; text is synthesized key by key and may be slow or limited for Unicode.")
        } else {
            format!("{backend_name} is inserting with {mode}.")
        };
        let steps = if mode.contains("keysym fallback") || full_unicode != Some(true) {
            vec!["Check portal authorization and `wayexpand backend`; use a direct-text insertion mode when the compositor offers one.", "Confirm exact output with a harmless ASCII and Unicode test in the target application."]
        } else {
            vec!["Confirm exact output in the target application with a harmless short snippet; negotiated support is not a real-client certification."]
        };
        capability(
            match full_unicode {
                Some(true) => "active",
                Some(false) => "active-limited",
                None => "active-capability-unknown",
            },
            &summary,
            &format!(
                "Full Unicode reported: {}. Atomic replace reported: {}. Insertion mode: {mode}.",
                display_bool(full_unicode),
                display_bool(boolean("inject_atomic_replace"))
            ),
            steps,
        )
    } else {
        capability(
            "unknown",
            "The daemon is connected but did not report its insertion mode.",
            "The route's text-insertion behavior is unknown to this doctor version.",
            vec!["Check `wayexpand upgrade-status` and update the CLI and daemon together."],
        )
    };

    let tracker = boolean("window_tracker_connected");
    let exact_identity = boolean("window_identity_exact");
    let focus_assurance = text("focus_assurance");
    let focus_tracking = if unavailable {
        capability(
            "unavailable",
            "Focus tracking cannot be assessed without a connected daemon route.",
            "No current focus observation is available.",
            vec!["Reconnect the daemon, then inspect focus tracking again."],
        )
    } else if focus_assurance == Some("protocol") {
        capability(
            "protocol-bound",
            "The active protocol binds output to the target text field.",
            "This is field-bound protocol behavior, not a window-tracker observation.",
            vec!["Use `wayexpand doctor --certify` for isolated route evidence and test the target client separately."],
        )
    } else if tracker == Some(true) && exact_identity == Some(true) {
        capability(
            "exact-window-tracked",
            "A connected tracker reports an exact focused-window identity.",
            "Window identity does not prove that the caret stayed beside the trigger.",
            vec!["Avoid clicking or switching focus while a delayed expansion is running; verify the result in your target client."],
        )
    } else if tracker == Some(true) {
        capability(
            "partial",
            "A tracker is connected, but exact window identity is not available.",
            "Application or title matching alone cannot distinguish every window.",
            vec!["Use a route that supplies exact window identity, or keep focus-tracked expansions disabled by policy."],
        )
    } else if tracker == Some(false) {
        capability(
            "unavailable",
            "No window-focus tracker is connected for this route.",
            "The input route may still have protocol-bound focus, but no independent window tracking is reported.",
            vec!["On KDE, start or repair the WayExpand KWin bridge; otherwise use a protocol-bound input-method route."],
        )
    } else {
        capability(
            "unknown",
            "The daemon did not report window-tracker state or protocol-bound focus assurance.",
            "Focus tracking must not be inferred from a connected capture or injection route.",
            vec!["Check `wayexpand upgrade-status` and update the CLI and daemon together."],
        )
    };

    let sensitive = boolean("capture_sensitive_focus");
    let password_protection = if unavailable {
        capability(
            "unknown",
            "Password-field protection cannot be assessed without an active capture route.",
            "No sensitive-focus capability report is available.",
            vec!["Reconnect the daemon and check `capture_sensitive_focus` in `wayexpand doctor --json`."],
        )
    } else if sensitive == Some(true) {
        capability(
            "signal-available-unverified",
            "The active input source reports sensitive-field awareness.",
            "The signal is available, but this status alone does not prove every target client exposes password fields correctly.",
            vec!["Treat this as an available signal, not a verified safety guarantee; check route-specific certification and never test with real credentials."],
        )
    } else if sensitive == Some(false) && boolean("terminal_apps_only") == Some(true) {
        capability(
            "unavailable",
            "The active input source cannot identify password fields, but this daemon acts only while a terminal listed in settings.terminal_apps is focused.",
            "Password prompts inside those terminals (for example sudo or ssh) are not detected. Other applications are left to the IBus route, which reports password fields.",
            vec!["Keep settings.terminal_apps limited to terminal emulators; pause WayExpand before typing a secret at a terminal prompt that could contain a trigger."],
        )
    } else if sensitive == Some(false) {
        capability(
            "unavailable",
            "The active input source cannot identify password or sensitive fields.",
            "Automatic expansion may observe and act on keystrokes in credential fields on this route.",
            vec!["Switch to input-method-v2 or an IBus route with sensitive-field signaling; otherwise disable global evdev capture when this risk is unacceptable."],
        )
    } else {
        capability(
            "unknown",
            "The daemon did not report sensitive-field awareness.",
            "Do not assume that password fields are protected.",
            vec!["Update CLI and daemon together, then inspect the active source's sensitive-focus capability."],
        )
    };

    let replacement = insertion_from_status(snapshot);
    let assurance = replacement["assurance"].as_str();
    let replacement_assurance = match assurance {
        Some("verified") => capability(
            "verified-protocol",
            replacement["explanation"].as_str().unwrap_or("Target text is verified by the active protocol."),
            "The protocol-level guarantee does not replace compositor and client certification.",
            vec!["Run a harmless replacement in each supported target application and review compositor certification evidence."],
        ),
        Some("focus-tracked-best-effort") => capability(
            "best-effort",
            replacement["explanation"].as_str().unwrap_or("Focus is tracked, but target text is not verified."),
            "The route cannot prove that the characters being erased still equal the trigger.",
            vec!["Use a verified or atomic route for higher assurance; otherwise enable only after accepting best-effort replacement."],
        ),
        Some("unverified") | Some("compatibility") => capability(
            "unverified",
            replacement["explanation"].as_str().unwrap_or("Replacement is not verified."),
            "The route cannot verify target text before erasing it.",
            vec!["Prefer a verified/atomic route; avoid enabling unverified replacement for important or destructive text."],
        ),
        Some("blocked") => capability(
            "blocked",
            replacement["explanation"].as_str().unwrap_or("Typed replacement is blocked by the current safety policy."),
            "No trigger text is erased when the route refuses an expansion.",
            vec!["Run `wayexpand setup` to select a safer route, or explicitly change compatibility policy only if best-effort behavior is acceptable."],
        ),
        Some("unavailable") => capability(
            "unavailable",
            "No injection route is currently connected.",
            "Replacement cannot run until output reconnects.",
            vec!["Restart the user daemon and inspect `wayexpand backend` for the failed route."],
        ),
        _ => capability(
            "unknown",
            "Replacement assurance was not reported by the daemon.",
            "Do not infer atomicity from backend availability.",
            vec!["Update the CLI and daemon together, then inspect `wayexpand doctor --json`."],
        ),
    };

    serde_json::json!({
        "session_state": text("state"),
        "capture_source": source,
        "injection_backend": backend,
        "end_to_end_certified": false,
        "certification_note": "Live capabilities are session status, not proof from an end-to-end test in each application.",
        "capture": capture,
        "injection": injection,
        "focus_tracking": focus_tracking,
        "window_tracker_lifecycle": {
            "state": text("window_tracker_state"),
            "reconnect_attempts_total": snapshot.get("window_tracker_reconnect_attempts_total"),
            "disconnects_total": snapshot.get("window_tracker_disconnects_total"),
            "last_failure_reason": text("window_tracker_last_failure_reason"),
            "last_connected_unix": snapshot.get("window_tracker_last_connected_unix"),
            "reconnect_backoff_ms": snapshot.get("window_tracker_reconnect_backoff_ms"),
        },
        "password_field_protection": password_protection,
        "replacement_assurance": replacement_assurance,
    })
}

fn capability(
    status: &str,
    summary: &str,
    details: &str,
    next_steps: Vec<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "status": status,
        "summary": summary,
        "details": details,
        "next_steps": next_steps,
    })
}

fn display_bool(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "not reported",
    }
}

pub(crate) fn runtime_route_summary(snapshot: &serde_json::Value) -> serde_json::Value {
    let text = |key: &str| snapshot.get(key).and_then(serde_json::Value::as_str);
    let number = |key: &str| snapshot.get(key).and_then(serde_json::Value::as_u64);
    let insertion_mode = text("inject_insertion_mode").or_else(|| text("backend_mode"));
    let latency = |prefix: &str| {
        serde_json::json!({
            "p50_us": number(&format!("{prefix}_latency_p50_us")),
            "p95_us": number(&format!("{prefix}_latency_p95_us")),
            "p99_us": number(&format!("{prefix}_latency_p99_us")),
            "sample_count": number(&format!("{prefix}_latency_sample_count")),
        })
    };
    serde_json::json!({
        "capture_source": text("source"),
        "injection_backend": text("backend"),
        "backend_mode": text("backend_mode"),
        "insertion_mode": insertion_mode,
        "keysym_fallback": insertion_mode.is_some_and(|mode| mode.contains("keysym fallback")),
        "sensitive_field_detection": snapshot.get("capture_sensitive_focus"),
        "evdev_quarantined_events_total": number("evdev_quarantined_events_total"),
        "injection_latency": latency("injection"),
        "matcher_latency": latency("matcher"),
        "injection_latency_profiles": snapshot
            .get("injection_latency_profiles")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
        "daemon_compatibility": upgrade_status_from_snapshot(snapshot),
    })
}

fn print_percentiles(label: &str, metrics: &serde_json::Value) {
    if let Some(line) = percentile_line(label, metrics) {
        println!("{line}");
    }
}

fn percentile_line(label: &str, metrics: &serde_json::Value) -> Option<String> {
    if metrics["sample_count"].as_u64().unwrap_or(0) == 0 {
        return None;
    }
    let percentile = |name: &str| match metrics[name].as_u64() {
        Some(value) => format!("{value} µs"),
        None => "n/a".to_owned(),
    };
    Some(format!(
        "{label}: p50 {}, p95 {}, p99 {}, {} samples",
        percentile("p50_us"),
        percentile("p95_us"),
        metrics["p99_us"]
            .as_u64()
            .map(|value| format!("{value} µs"))
            .unwrap_or_else(|| "n/a".to_owned()),
        metrics["sample_count"].as_u64().unwrap_or(0)
    ))
}

fn latency_profile_lines(profiles: &serde_json::Value) -> Vec<String> {
    let Some(modes) = profiles.as_object() else {
        return Vec::new();
    };
    modes
        .iter()
        .flat_map(|(mode, buckets)| {
            buckets
                .as_object()
                .into_iter()
                .flat_map(move |buckets| buckets.iter())
                .filter_map(move |(bucket, metrics)| {
                    percentile_line(
                        &format!("Backend latency ({mode}, {bucket} expansions)"),
                        metrics,
                    )
                })
        })
        .collect()
}

/// Print the running daemon's route and output health. Returns false when the
/// daemon reports a stalled output route, refuses typed expansions, or is
/// stale/incompatible with this CLI. An unreachable daemon is not a failure
/// here (doctor also runs before the service is started).
fn keysym_warning(scoped: bool) -> &'static str {
    if scoped {
        "Injection warning: keysym fallback types text key by key; Unicode coverage is limited and longer expansions take longer. With terminal_paste on, the apps this route serves receive replacements by clipboard paste instead."
    } else {
        "Injection warning: keysym fallback types text key by key; Unicode coverage is limited and longer expansions take longer."
    }
}

/// The app lists an app-scoped capture route serves.
fn scoped_app_lists(raw_capture_apps: bool) -> &'static str {
    if raw_capture_apps {
        "the apps listed in settings.terminal_apps and settings.raw_capture_apps"
    } else {
        "the terminals listed in settings.terminal_apps"
    }
}

pub(crate) fn print_output_health_diagnostics() -> bool {
    let Some(snapshot) = read_daemon_status()
        .ok()
        .and_then(|response| status_as_json(&response).ok())
    else {
        print_session_capabilities(&serde_json::Value::Null);
        return true;
    };
    let cleanup_degraded = snapshot["command_cleanup_degraded"]
        .as_bool()
        .unwrap_or(false);
    if cleanup_degraded {
        println!(
            "Command cleanup: DEGRADED ({} pending jobs, {} failed attempts); resolve stale cgroup cleanup and restart the daemon before running commands.",
            snapshot["command_cleanup_pending_jobs"].as_u64().unwrap_or(0),
            snapshot["command_cleanup_failed_attempts"].as_u64().unwrap_or(0)
        );
    }
    if snapshot["config_watcher"].as_str() == Some("polling") {
        println!(
            "Configuration watcher: UNAVAILABLE; edits are picked up within 60 seconds (run `wayexpand reload` to apply one now). The daemon retries every 30 seconds; a lasting failure usually means the inotify instance limit (fs.inotify.max_user_instances) is exhausted."
        );
    }
    if snapshot["config_watcher"].as_str() == Some("partial") {
        println!(
            "Configuration watcher: PARTIAL; a configuration directory could not be watched, so edits there are picked up within 60 seconds (run `wayexpand reload` to apply one now). The daemon retries every 30 seconds; a lasting failure usually means the inotify watch limit (fs.inotify.max_user_watches) is reached."
        );
    }
    let route = runtime_route_summary(&snapshot);
    let companion = is_ibus_control_companion(&snapshot);
    print_session_capabilities(&snapshot);
    if let (Some(source), Some(backend)) = (
        route["capture_source"].as_str(),
        route["injection_backend"].as_str(),
    ) {
        if companion {
            println!(
                "Active route: IBus engine for expansions; control service ({backend} output) for quick insert and hotkeys"
            );
        } else {
            println!("Active route: {source} capture → {backend} injection");
        }
    }
    if let Some(mode) = route["insertion_mode"].as_str() {
        println!("Injection mode: {mode}");
    }
    match snapshot["command_containment"].as_str() {
        Some("cgroup") => println!("Command containment: required per-command cgroup"),
        Some("process-group") => println!(
            "Command containment: explicit process-group compatibility mode (descendants \
             that call setsid() can outlive a command)"
        ),
        Some("invalid") => println!(
            "Command containment: invalid WAYEXPAND_PROCESS_CGROUP value; commands will not start"
        ),
        _ => {}
    }
    if let Some(mode) = snapshot["command_containment_mode"].as_str() {
        println!("Command containment policy: {mode}");
    }
    if let Some(detail) = route["backend_mode"].as_str() {
        if Some(detail) != route["insertion_mode"].as_str() {
            println!("Injection detail: {detail}");
        }
    }
    let terminal_apps_only = snapshot["terminal_apps_only"].as_bool() == Some(true);
    let raw_capture_apps = snapshot["raw_capture_fallback_enabled"].as_bool() == Some(true);
    if route["keysym_fallback"] == true {
        println!("{}", keysym_warning(terminal_apps_only));
    }
    if let Some(discarded) = route["evdev_quarantined_events_total"]
        .as_u64()
        .filter(|count| *count > 0)
    {
        println!(
            "Input note: {discarded} captured evdev event(s) were discarded after output to prevent stale triggers; retry a missed trigger once output settles."
        );
    }
    match route["sensitive_field_detection"].as_bool() {
        _ if companion => println!(
            "Sensitive-field detection: through IBus content types; the control service captures no keys"
        ),
        Some(true) => println!("Sensitive-field detection: available on the active capture route"),
        Some(false) if terminal_apps_only => println!(
            "Sensitive-field warning: the active capture route cannot identify password fields; it acts only in {}",
            scoped_app_lists(raw_capture_apps)
        ),
        Some(false) => println!(
            "Sensitive-field warning: the active capture route cannot identify password fields"
        ),
        None => println!("Sensitive-field detection: not reported by the active daemon"),
    }
    print_percentiles("Backend injection latency", &route["injection_latency"]);
    print_percentiles("Matcher latency", &route["matcher_latency"]);
    print_latency_profiles(&route["injection_latency_profiles"]);
    let daemon_status = route["daemon_compatibility"]["status"]
        .as_str()
        .unwrap_or("unverified");
    if daemon_status != "current" {
        println!(
            "Daemon compatibility: {daemon_status} — {}",
            route["daemon_compatibility"]["action"]
                .as_str()
                .unwrap_or("verify the daemon before relying on these diagnostics")
        );
    }
    let insertion = insertion_from_status(&snapshot);
    if companion {
        println!(
            "Replacement assurance: expansions are replaced by IBus; the control service captures no keys and erases nothing"
        );
    } else if let Some(explanation) = insertion["explanation"].as_str() {
        println!("Replacement assurance: {explanation}");
    }
    if let Some(refused) = insertion["refused_total"]
        .as_u64()
        .filter(|total| *total > 0)
    {
        println!(
            "Replacement refusals: {refused} expansion(s) refused before typing (last: {}); \
             nothing was erased or inserted for them",
            insertion["last_refusal"].as_str().unwrap_or("unknown")
        );
    }
    // The control service beside IBus never erases, so a keystroke route
    // refusing to erase is not a problem there.
    let insertion_ok = companion || insertion["assurance"].as_str() != Some("blocked");
    let output = output_health_from_status(&snapshot, &crate::services::ServiceInventory::probe());
    let Some(health) = output["health"].as_str() else {
        return insertion_ok && !cleanup_degraded;
    };
    println!(
        "Output route: {health} ({} uncertain transaction(s) since start)",
        output["uncertain_transactions_total"].as_u64().unwrap_or(0)
    );
    if output["uncertain_transactions_total"].as_u64().unwrap_or(0) > 0 {
        println!(
            "Output warning: some expansions may have been partially typed; they were not \
             retried. Check recently edited text."
        );
    }
    if let Some(recovery) = output["recovery"].as_str() {
        println!(
            "Output problem: stalled for {}ms; {recovery}",
            output["stalled_ms"].as_u64().unwrap_or(0)
        );
        return false;
    }
    insertion_ok && !cleanup_degraded && matches!(daemon_status, "current" | "unverified")
}

fn print_session_capabilities(snapshot: &serde_json::Value) {
    let report =
        session_capabilities_from_status(snapshot, &crate::services::ServiceInventory::probe());
    println!("Current-session capabilities (live status, not end-to-end certification):");
    for (key, label) in [
        ("capture", "Capture"),
        ("injection", "Injection"),
        ("focus_tracking", "Focus tracking"),
        ("password_field_protection", "Password-field protection"),
        ("replacement_assurance", "Replacement assurance"),
    ] {
        let check = &report[key];
        println!(
            "  {label}: {} — {}",
            check["status"].as_str().unwrap_or("unknown"),
            check["summary"].as_str().unwrap_or("No details reported")
        );
        if let Some(details) = check["details"].as_str() {
            println!("    {details}");
        }
        if let Some(steps) = check["next_steps"].as_array() {
            for step in steps.iter().filter_map(serde_json::Value::as_str) {
                println!("    Next: {step}");
            }
        }
    }
}

fn print_latency_profiles(profiles: &serde_json::Value) {
    for line in latency_profile_lines(profiles) {
        println!("{line}");
    }
}

pub(crate) fn status_schema_compatible(snapshot: &serde_json::Value) -> bool {
    snapshot
        .get("status_schema")
        .and_then(serde_json::Value::as_u64)
        == Some(u64::from(CONTROL_STATUS_SCHEMA))
}

/// Whether the daemon was built from the same commit as this CLI. A build
/// from a source archive without Git metadata (distribution packages, unless
/// `WAYEXPAND_BUILD_SHA` is set) reports `unknown`, and two such builds of
/// different releases would otherwise "match"; an unknown commit therefore
/// never counts as a match.
pub(crate) fn daemon_commit_matches(daemon_commit: Option<&str>) -> bool {
    commits_match(daemon_commit, crate::build_info::COMMIT)
}

/// Whether either side has no commit to compare, so a match cannot be shown.
pub(crate) fn daemon_commit_unknown(daemon_commit: Option<&str>) -> bool {
    commit_unknown(daemon_commit, crate::build_info::COMMIT)
}

/// Compare exact build versions when the daemon publishes them. The commit
/// fallback keeps compatibility with older daemons for clean builds; a dirty
/// CLI cannot claim an exact match from a shared Git commit alone.
pub(crate) fn daemon_build_matches(
    daemon_commit: Option<&str>,
    daemon_version: Option<&str>,
) -> bool {
    build_identities_match(
        daemon_commit,
        daemon_version,
        crate::build_info::COMMIT,
        crate::build_info::VERSION,
    )
}

pub(crate) fn build_identities_match(
    daemon_commit: Option<&str>,
    daemon_version: Option<&str>,
    cli_commit: &str,
    cli_version: &str,
) -> bool {
    if cli_version.contains(".dirty-unknown") {
        return false;
    }
    if let Some(version) = daemon_version {
        // A source archive has no commit stamp; its version includes a digest
        // of every build input. Equal digests therefore establish that both
        // binaries came from the same source tree.
        let same_source_tree = cli_commit == "unknown"
            && daemon_commit.is_none_or(|commit| commit == "unknown")
            && is_source_tree_version(cli_version);
        return (commits_match(daemon_commit, cli_commit) || same_source_tree)
            && version == cli_version
            && !version.contains(".dirty-unknown");
    }
    !cli_version.contains(".dirty.") && commits_match(daemon_commit, cli_commit)
}

pub(crate) fn daemon_build_unknown(
    daemon_commit: Option<&str>,
    daemon_version: Option<&str>,
) -> bool {
    if crate::build_info::VERSION.contains(".dirty-unknown") {
        return true;
    }
    if daemon_commit_unknown(daemon_commit) {
        return true;
    }
    daemon_version.is_some_and(|version| version == "unknown" || version.contains(".dirty-unknown"))
        || (daemon_version.is_none()
            && crate::build_info::VERSION.contains(".dirty.")
            && daemon_commit == Some(crate::build_info::COMMIT))
}

/// Whether `version` identifies its build by a digest of the whole source
/// tree (`X.Y.Z-src+<32 hex digits>`).
fn is_source_tree_version(version: &str) -> bool {
    version.split_once("-src+").is_some_and(|(_, digest)| {
        digest.len() == 32 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn commit_unknown(daemon: Option<&str>, cli: &str) -> bool {
    cli == "unknown" || daemon.is_none_or(|commit| commit == "unknown")
}

fn commits_match(daemon: Option<&str>, cli: &str) -> bool {
    !commit_unknown(daemon, cli) && daemon == Some(cli)
}

/// Compare the running daemon with the CLI that is reporting its status.
/// A responsive socket is not sufficient: the daemon may still be an older
/// installation with different safety or output semantics.
pub(crate) fn upgrade_status_from_snapshot(snapshot: &serde_json::Value) -> serde_json::Value {
    let daemon_commit = snapshot
        .get("daemon_commit")
        .and_then(serde_json::Value::as_str);
    let daemon_version = snapshot
        .get("daemon_version")
        .and_then(serde_json::Value::as_str);
    let compatible = status_schema_compatible(snapshot);
    let build_matches = daemon_build_matches(daemon_commit, daemon_version);
    let build_unknown = daemon_build_unknown(daemon_commit, daemon_version);
    let status = if !compatible {
        "incompatible"
    } else if build_unknown {
        "unverified"
    } else if !build_matches {
        "restart-required"
    } else {
        "current"
    };
    let action = match status {
        "incompatible" => "The running daemon does not speak this CLI's status protocol. First verify that this CLI belongs to the active installation; then run `upgrade-status` with that installation's CLI before deciding whether a restart is needed.",
        "restart-required" => {
            "The daemon build differs from this CLI. Verify that this CLI matches the active installation before restarting; if it does, restart using the same launch method and ensure the updated binary is used. If systemd manages it, restart the corresponding user service before relying on this CLI."
        }
        "unverified" => "This build identity cannot be verified against the running daemon. Verify that this CLI matches the active installation before restarting with the matching payload, then rerun this check.",
        _ => "The running daemon matches this CLI build.",
    };
    serde_json::json!({
        "status": status,
        "action": action,
        "cli": {
            "version": crate::build_info::VERSION,
            "commit": crate::build_info::COMMIT,
            "build_matches": build_matches,
        },
        "daemon": {
            "available": true,
            "commit": daemon_commit,
            "version": daemon_version,
            "status_schema": snapshot.get("status_schema"),
            "state": snapshot.get("state"),
            "source": snapshot.get("source"),
            "backend": snapshot.get("backend"),
        },
        "compatible": compatible,
        // A matching commit string is not verification when either side has
        // an explicitly unknown build identity (for example a source archive
        // without Git metadata). Keep the public result consistent with the
        // `unverified` status and `build_matches` field.
        "commit_matches": !build_unknown && daemon_commit_matches(daemon_commit),
        "build_matches": build_matches,
    })
}

pub(crate) fn upgrade_status_unavailable() -> serde_json::Value {
    serde_json::json!({
        "status": "unavailable",
        "action": "No daemon responded; start the appropriate user service, then rerun this command.",
        "cli": {
            "version": crate::build_info::VERSION,
            "commit": crate::build_info::COMMIT,
        },
        "daemon": {
            "available": false,
            "commit": serde_json::Value::Null,
            "status_schema": serde_json::Value::Null,
            "state": serde_json::Value::Null,
            "source": serde_json::Value::Null,
            "backend": serde_json::Value::Null,
        },
        "compatible": false,
        "commit_matches": false,
    })
}

#[cfg(test)]
mod runtime_route_tests {
    use super::*;

    #[test]
    fn runtime_route_summary_separates_fallback_and_latency_metrics() {
        let snapshot = serde_json::json!({
            "source": "evdev",
            "backend": "libei",
            "backend_mode": "ei_keyboard keysym fallback (12ms key pacing)",
            "inject_insertion_mode": "libei keysym fallback",
            "capture_sensitive_focus": false,
            "injection_latency_p50_us": 300_000,
            "injection_latency_p95_us": 1_200_000,
            "injection_latency_p99_us": 1_300_000,
            "injection_latency_sample_count": 12,
            "injection_latency_profiles": {
                "libei_keysym_fallback": {
                    "small": {
                        "sample_count": 8,
                        "window_count": 8,
                        "p50_us": 250_000,
                        "p95_us": 500_000,
                        "p99_us": 500_000
                    },
                    "medium": {
                        "sample_count": 4,
                        "window_count": 4,
                        "p50_us": 900_000,
                        "p95_us": 1_200_000,
                        "p99_us": 1_200_000
                    }
                }
            },
            "matcher_latency_p50_us": 4,
            "matcher_latency_p95_us": 12,
            "matcher_latency_p99_us": 20,
            "matcher_latency_sample_count": 500,
            "evdev_quarantined_events_total": 7,
            "status_schema": CONTROL_STATUS_SCHEMA,
            "daemon_commit": crate::build_info::COMMIT,
            "daemon_version": crate::build_info::VERSION,
        });

        let summary = runtime_route_summary(&snapshot);

        assert_eq!(summary["capture_source"], "evdev");
        assert_eq!(summary["injection_backend"], "libei");
        assert_eq!(summary["keysym_fallback"], true);
        assert_eq!(summary["sensitive_field_detection"], false);
        assert_eq!(summary["evdev_quarantined_events_total"], 7);
        assert_eq!(summary["injection_latency"]["p95_us"], 1_200_000);
        assert_eq!(summary["injection_latency"]["sample_count"], 12);
        assert_eq!(
            summary["injection_latency_profiles"]["libei_keysym_fallback"]["medium"]["p95_us"],
            1_200_000
        );
        assert_eq!(
            latency_profile_lines(&summary["injection_latency_profiles"]),
            [
                "Backend latency (libei_keysym_fallback, medium expansions): p50 900000 µs, p95 1200000 µs, p99 1200000 µs, 4 samples",
                "Backend latency (libei_keysym_fallback, small expansions): p50 250000 µs, p95 500000 µs, p99 500000 µs, 8 samples",
            ]
        );
        assert_eq!(summary["matcher_latency"]["p95_us"], 12);
        assert_eq!(summary["matcher_latency"]["sample_count"], 500);
        let expected_status = if daemon_build_unknown(
            Some(crate::build_info::COMMIT),
            Some(crate::build_info::VERSION),
        ) {
            "unverified"
        } else {
            "current"
        };
        assert_eq!(summary["daemon_compatibility"]["status"], expected_status);
    }

    #[test]
    fn runtime_route_summary_identifies_a_stale_daemon_build() {
        let snapshot = serde_json::json!({
            "status_schema": CONTROL_STATUS_SCHEMA,
            "daemon_commit": "old-build",
            "daemon_version": "1.3.2-dev+old-build",
        });

        let summary = runtime_route_summary(&snapshot);

        let expected_status =
            if daemon_build_unknown(Some("old-build"), Some("1.3.2-dev+old-build")) {
                "unverified"
            } else {
                "restart-required"
            };
        assert_eq!(summary["daemon_compatibility"]["status"], expected_status);
    }
}

#[cfg(test)]
mod commit_tests {
    use super::{
        build_identities_match, commit_unknown, commits_match, daemon_build_matches,
        daemon_build_unknown, upgrade_status_from_snapshot,
    };

    #[test]
    fn unknown_commits_never_match() {
        assert!(commits_match(Some("abc123"), "abc123"));
        assert!(!commits_match(Some("abc123"), "def456"));
        assert!(!commits_match(None, "abc123"));
        // Two source-archive builds of different releases both say unknown.
        assert!(!commits_match(Some("unknown"), "unknown"));
        assert!(!commits_match(Some("abc123"), "unknown"));
        assert!(commit_unknown(Some("unknown"), "abc123"));
        assert!(commit_unknown(None, "abc123"));
        assert!(!commit_unknown(Some("def456"), "abc123"));
    }

    #[test]
    fn archive_build_identity_requires_the_same_source_tree_digest() {
        let tree = "1.3.7-src+0123456789abcdef0123456789abcdef";
        let other = "1.3.7-src+fedcba9876543210fedcba9876543210";
        assert!(build_identities_match(
            Some("unknown"),
            Some(tree),
            "unknown",
            tree
        ));
        assert!(!build_identities_match(
            Some("unknown"),
            Some(other),
            "unknown",
            tree
        ));
        assert!(!build_identities_match(
            Some("unknown"),
            Some("1.3.7"),
            "unknown",
            "1.3.7"
        ));
        assert!(!build_identities_match(
            Some("unknown"),
            None,
            "unknown",
            tree
        ));
        let stamped = "1.3.7-dev+0123456789ab.src.0123456789abcdef0123456789abcdef";
        assert!(build_identities_match(
            Some("0123456789ab"),
            Some(stamped),
            "0123456789ab",
            stamped
        ));
        assert!(!build_identities_match(
            Some("0123456789ab"),
            Some("1.3.7-dev+0123456789ab.src.fedcba9876543210fedcba9876543210"),
            "0123456789ab",
            stamped
        ));
    }

    #[test]
    fn same_commit_with_a_different_dirty_build_version_requires_restart() {
        if daemon_build_unknown(
            Some(crate::build_info::COMMIT),
            Some(crate::build_info::VERSION),
        ) {
            return;
        }
        let snapshot = serde_json::json!({
            "status_schema": wayexpand_core::CONTROL_STATUS_SCHEMA,
            "daemon_commit": crate::build_info::COMMIT,
            "daemon_version": format!("{}-other-tree", crate::build_info::VERSION),
        });
        let report = upgrade_status_from_snapshot(&snapshot);
        assert_eq!(report["status"], "restart-required");
        assert_eq!(report["commit_matches"], true);
        assert_eq!(report["build_matches"], false);
    }

    #[test]
    fn dirty_cli_does_not_assume_a_legacy_same_commit_daemon_matches() {
        if daemon_build_unknown(Some(crate::build_info::COMMIT), None) {
            assert!(!daemon_build_matches(Some(crate::build_info::COMMIT), None));
            assert!(daemon_build_unknown(Some(crate::build_info::COMMIT), None));
        } else if crate::build_info::COMMIT != "unknown" {
            assert!(daemon_build_matches(Some(crate::build_info::COMMIT), None));
            assert!(!daemon_build_unknown(Some(crate::build_info::COMMIT), None));
        }
    }
}

#[cfg(test)]
mod scoped_route_wording_tests {

    #[test]
    fn archive_builds_match_only_with_the_same_source_tree() {
        let tree = "1.3.7-src+0123456789abcdef0123456789abcdef";
        let other = "1.3.7-src+fedcba9876543210fedcba9876543210";
        assert!(super::build_identities_match(
            Some("unknown"),
            Some(tree),
            "unknown",
            tree
        ));
        assert!(!super::build_identities_match(
            Some("unknown"),
            Some(other),
            "unknown",
            tree
        ));
        // A bare package version carries no source identity.
        assert!(!super::build_identities_match(
            Some("unknown"),
            Some("1.3.7"),
            "unknown",
            "1.3.7"
        ));
        // A daemon without a published version cannot be matched this way.
        assert!(!super::build_identities_match(
            Some("unknown"),
            None,
            "unknown",
            tree
        ));
        // A stamped archive is compared by commit and its full version.
        let stamped = "1.3.7-dev+0123456789ab.src.0123456789abcdef0123456789abcdef";
        assert!(super::build_identities_match(
            Some("0123456789ab"),
            Some(stamped),
            "0123456789ab",
            stamped
        ));
        assert!(!super::build_identities_match(
            Some("0123456789ab"),
            Some("1.3.7-dev+0123456789ab.src.fedcba9876543210fedcba9876543210"),
            "0123456789ab",
            stamped
        ));
    }
    use super::{keysym_warning, scoped_app_lists};

    #[test]
    fn scoped_route_wording_names_every_list_it_serves() {
        assert!(scoped_app_lists(true).contains("raw_capture_apps"));
        assert!(!scoped_app_lists(false).contains("raw_capture_apps"));
        assert!(keysym_warning(true).contains("clipboard paste"));
        assert!(!keysym_warning(false).contains("clipboard paste"));
    }
}
