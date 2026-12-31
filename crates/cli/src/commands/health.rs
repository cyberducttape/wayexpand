//! Stable operational health contract for service and fleet monitoring.

use super::Args;
use crate::errors::{classified_error, CliErrorKind};
use crate::*;

pub(crate) const HEALTH_SCHEMA: u32 = 9;

/// Report whether this daemon process has observed a partial or uncertain
/// output transaction. These lifetime counters are evidence requiring review,
/// not a statement that a particular application was or was not modified.
fn output_integrity(snapshot: Option<&serde_json::Value>) -> serde_json::Value {
    let uncertain = snapshot
        .and_then(|status| status.get("output_uncertain_total"))
        .and_then(serde_json::Value::as_u64);
    let partial = snapshot
        .and_then(|status| status.get("output_partial_total"))
        .and_then(serde_json::Value::as_u64);

    match (uncertain, partial) {
        (Some(uncertain), Some(partial)) if uncertain > 0 || partial > 0 => {
            serde_json::json!({
                "state":"output_integrity_review_required",
                "uncertain_total":uncertain,
                "partial_total":partial,
                "review_required":true
            })
        }
        (Some(uncertain), Some(partial)) => serde_json::json!({
            "state":"no_uncertain_output_observed",
            "uncertain_total":uncertain,
            "partial_total":partial,
            "review_required":false
        }),
        _ => serde_json::json!({
            "state":"unknown",
            "uncertain_total":uncertain,
            "partial_total":partial,
            "review_required":null
        }),
    }
}

fn classify_health(
    config_valid: bool,
    snapshot: Option<&serde_json::Value>,
) -> (&'static str, u8, &'static str, bool) {
    if !config_valid {
        return ("configuration_problem", 3, "configuration_invalid", false);
    }
    let Some(snapshot) = snapshot else {
        return ("unavailable", 2, "daemon_unreachable", false);
    };
    let matching = snapshot
        .get("matching_available")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let raw_state = snapshot.get("state").and_then(serde_json::Value::as_str);
    let unavailable_reason = snapshot
        .get("matching_unavailable_reason")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("status_incomplete");
    let output_health = snapshot
        .get("output_health")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let enabled_expansions = snapshot
        .get("config_enabled_expansions")
        .and_then(serde_json::Value::as_u64);
    let app_scoped_capture = snapshot
        .get("terminal_apps_only")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let capture_app_scope_state = snapshot
        .get("capture_app_scope_state")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    // WX-1229C-06: the daemon runs, but pauses every application until the
    // assignment file can be read.
    let profile_assignments_unavailable = snapshot
        .get("profile_assignments_unavailable")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let schema_compatible = snapshot
        .get("status_schema")
        .and_then(serde_json::Value::as_u64)
        == Some(u64::from(CONTROL_STATUS_SCHEMA));
    if !schema_compatible {
        ("degraded", 1, "daemon_protocol_incompatible", matching)
    } else if let Some(build_state) = daemon_build_state(snapshot) {
        match build_state {
            "unverified" => ("degraded", 1, "daemon_build_unverified", false),
            "mismatch" => ("degraded", 1, "daemon_build_mismatch", false),
            _ => unreachable!("only unverified or mismatched builds block health"),
        }
    } else if matches!(
        raw_state,
        Some("authorization_required" | "waiting_for_authorization")
    ) {
        (
            "waiting_for_authorization",
            4,
            "authorization_required",
            matching,
        )
    } else if profile_assignments_unavailable {
        (
            "configuration_problem",
            3,
            "profile_assignments_unavailable",
            false,
        )
    } else if matching && output_health == "ok" && enabled_expansions == Some(0) {
        (
            "configuration_problem",
            3,
            "no_enabled_expansions",
            matching,
        )
    } else if matching
        && output_health == "ok"
        && enabled_expansions.is_some()
        && app_scoped_capture
        && capture_app_scope_state == "unknown"
    {
        ("degraded", 1, "focus_identity_unavailable", matching)
    } else if matching && output_health == "ok" && enabled_expansions.is_some() {
        ("ready", 0, "none", matching)
    } else {
        let reason = if matching && output_health == "ok" && enabled_expansions.is_none() {
            "status_incomplete"
        } else {
            match unavailable_reason {
                "capture_disconnected" => "capture_disconnected",
                "keyboard_layout_unavailable" => "keyboard_layout_unavailable",
                "replacement_route_unavailable" => "replacement_route_unavailable",
                "paused" => "paused",
                "configuration_unhealthy" => "configuration_unhealthy",
                "replacement_not_admitted" => "replacement_not_admitted",
                "application_scope_unknown" => "focus_identity_unavailable",
                "application_scope_denied" => "application_scope_denied",
                "profile_assignments_unavailable" => "profile_assignments_unavailable",
                "none" => "output_not_healthy",
                _ => "status_incomplete",
            }
        };
        ("degraded", 1, reason, matching)
    }
}

/// Preserve compatibility with status fixtures and older daemons that publish
/// no build identity, but reject any explicit identity that cannot be trusted.
fn daemon_build_state(snapshot: &serde_json::Value) -> Option<&'static str> {
    use crate::doctor::status::{daemon_build_matches, daemon_build_unknown};

    let commit = snapshot
        .get("daemon_commit")
        .and_then(serde_json::Value::as_str);
    let version = snapshot
        .get("daemon_version")
        .and_then(serde_json::Value::as_str);
    if commit.is_none() && version.is_none() {
        return None;
    }
    if daemon_build_matches(commit, version) {
        None
    } else if daemon_build_unknown(commit, version) {
        Some("unverified")
    } else {
        Some("mismatch")
    }
}

fn application_coverage(snapshot: Option<&serde_json::Value>) -> serde_json::Value {
    let Some(snapshot) = snapshot else {
        return serde_json::json!({
            "scope":"unknown",
            "raw_capture_fallback_enabled":null,
            "raw_capture_app_count":null,
            "focused_app_scope_state":null,
            "terminal_only":null,
            "configured_app_scope_only":null,
            "desktop_wide":null,
            "browser_fields_covered":null,
            "daemon_route":null,
            "detail":"no trusted daemon status is available to describe application coverage"
        });
    };
    let raw_capture_fallback_enabled = snapshot
        .get("raw_capture_fallback_enabled")
        .and_then(serde_json::Value::as_bool);
    let raw_capture_app_count = snapshot
        .get("raw_capture_app_count")
        .and_then(serde_json::Value::as_u64);
    let app_scope_only = snapshot
        .get("terminal_apps_only")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let capture_app_scope_state = snapshot
        .get("capture_app_scope_state")
        .and_then(serde_json::Value::as_str);
    if app_scope_only {
        serde_json::json!({
            "scope":"daemon_route_configured_applications_only",
            "raw_capture_fallback_enabled":raw_capture_fallback_enabled,
            "raw_capture_app_count":raw_capture_app_count,
            "focused_app_scope_state":capture_app_scope_state,
            "terminal_only":null,
            "configured_app_scope_only":true,
            "desktop_wide":null,
            "browser_fields_covered":null,
            "daemon_route": {
                "desktop_wide":false,
                "browser_fields_covered":null
            },
            "detail":"the daemon route matches only its configured application allowlist, which may include explicitly assigned browsers as well as terminals; this status does not verify the active app ID, IBus arbitration, or insertion in a browser field"
        })
    } else {
        serde_json::json!({
            "scope":"active_route",
            "raw_capture_fallback_enabled":raw_capture_fallback_enabled,
            "raw_capture_app_count":raw_capture_app_count,
            "focused_app_scope_state":capture_app_scope_state,
            "terminal_only":false,
            "configured_app_scope_only":false,
            "desktop_wide":null,
            "browser_fields_covered":null,
            "daemon_route":null,
            "detail":"health describes the active daemon route; it does not certify input delivery in every application"
        })
    }
}

/// Summarize route-specific safety limits without making operational health
/// pretend to be the independent security-readiness report. These fields make
/// important limitations visible to monitoring that consumes `health` rather
/// than `status` or `doctor --security`.
fn route_safety(snapshot: Option<&serde_json::Value>) -> serde_json::Value {
    let Some(snapshot) = snapshot else {
        return serde_json::json!({
            "sensitive_field_signal":"unknown",
            "target_identity":"unknown",
            "window_identity":"unknown",
            "application_identity":"unknown",
            "replacement":"unknown",
            "production_certified":false,
            "readiness":{"state":"unknown","ready":false},
            "limitations":["daemon_status_unavailable"]
        });
    };

    let sensitive_focus = snapshot
        .get("capture_sensitive_focus")
        .and_then(serde_json::Value::as_bool);
    let atomic_replace = snapshot
        .get("inject_atomic_replace")
        .and_then(serde_json::Value::as_bool);
    let exact_identity = snapshot
        .get("window_identity_exact")
        .and_then(serde_json::Value::as_bool);
    let app_scoped = snapshot
        .get("terminal_apps_only")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let app_id_available = snapshot
        .get("window_app_id_available")
        .and_then(serde_json::Value::as_bool);
    let executable_available = snapshot
        .get("window_process_executable_available")
        .and_then(serde_json::Value::as_bool);
    let process_name_available = snapshot
        .get("window_process_name_available")
        .and_then(serde_json::Value::as_bool);
    let compatibility_mode = snapshot
        .get("compatibility_mode")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let mut limitations = Vec::new();

    let sensitive_field_signal = match sensitive_focus {
        Some(true) => "available",
        Some(false) => {
            limitations.push("input_privacy_unavailable");
            "unavailable"
        }
        None => {
            limitations.push("input_privacy_unknown");
            "unknown"
        }
    };

    let window_identity = match exact_identity {
        Some(true) => "exact",
        Some(false) => {
            limitations.push("target_identity_not_exact");
            "not_exact"
        }
        None => {
            limitations.push("target_identity_unknown");
            "unknown"
        }
    };

    let application_identity = match (
        app_id_available,
        executable_available,
        process_name_available,
    ) {
        (_, Some(true), _) => "executable_path",
        (_, _, Some(true)) => {
            limitations.push("application_identity_lower_assurance");
            "process_name_lower_assurance"
        }
        (Some(true), _, _) => "available",
        (Some(false), _, _) => {
            if app_scoped {
                limitations.push("application_identity_unavailable");
            }
            "unavailable"
        }
        (None, _, _) => {
            if app_scoped {
                limitations.push("application_identity_unknown");
            }
            "unknown"
        }
    };

    // For app-scoped capture, an exact KWin window token does not establish
    // which configured application owns that window. Report effective target
    // identity separately from the two evidence sources used to establish it.
    let target_identity =
        if app_scoped && !matches!(application_identity, "available" | "executable_path") {
            match application_identity {
                "unavailable" => "application_unavailable",
                _ => "unknown",
            }
        } else {
            window_identity
        };

    let replacement = match atomic_replace {
        Some(true) => "atomic",
        Some(false) if compatibility_mode == "off" => {
            limitations.push("non_atomic_automatic_replacement_refused");
            "non_atomic_refused_by_default"
        }
        Some(false) if matches!(compatibility_mode, "tracked-focus" | "untracked-focus") => {
            limitations.push("non_atomic_compatibility_override_enabled");
            "non_atomic_compatibility_override"
        }
        Some(false) | None => {
            limitations.push("replacement_guarantee_unknown");
            "unknown"
        }
    };

    // No runtime capability probe is a substitute for reviewed, real-session
    // certification. Keep this false until such evidence is explicitly
    // connected to the active route.
    let production_certified = false;
    limitations.push("route_not_production_certified");
    let has_known_limitation = limitations.iter().any(|limitation| {
        matches!(
            *limitation,
            "input_privacy_unavailable"
                | "target_identity_not_exact"
                | "application_identity_unavailable"
                | "non_atomic_automatic_replacement_refused"
                | "non_atomic_compatibility_override_enabled"
        )
    });
    let has_unknown_requirement = sensitive_focus.is_none()
        || atomic_replace.is_none()
        || exact_identity.is_none()
        || (app_scoped && app_id_available.is_none())
        || limitations.iter().any(|limitation| {
            matches!(
                *limitation,
                "input_privacy_unknown"
                    | "target_identity_unknown"
                    | "application_identity_unknown"
                    | "replacement_guarantee_unknown"
            )
        });
    let readiness_state = if has_known_limitation {
        "limited"
    } else if has_unknown_requirement {
        "unknown"
    } else if production_certified {
        "certified"
    } else {
        "uncertified"
    };
    serde_json::json!({
        "sensitive_field_signal":sensitive_field_signal,
        "target_identity":target_identity,
        "window_identity":window_identity,
        "application_identity":application_identity,
        "replacement":replacement,
        "compatibility_mode":compatibility_mode,
        "production_certified":production_certified,
        "readiness":{
            "state":readiness_state,
            "ready":production_certified && !has_known_limitation && !has_unknown_requirement
        },
        "limitations":limitations
    })
}

fn readiness_summary(
    operational_state: &str,
    operational_exit_code: u8,
    route_safety: &serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "operational": {
            "state": operational_state,
            "ready": operational_exit_code == 0,
            "exit_code": operational_exit_code
        },
        "route_safety": route_safety["readiness"].clone()
    })
}

/// The IBus route's own evidence, when setup selected it (WX-1230B-08).
/// On that route the IBus engine matches and replaces; the daemon, if any,
/// is a control companion that never captures, so its capture state says
/// nothing about whether expansion works.
#[derive(Debug, Clone, Copy)]
pub(crate) struct IbusRouteHealth {
    pub(crate) configuration: wayexpand_backend_ibus::chain::IbusCheckState,
    pub(crate) operational: wayexpand_backend_ibus::chain::IbusCheckState,
    pub(crate) pause: wayexpand_backend_ibus::pause::PauseAgreement,
    /// Several engines may expand, so one status file cannot speak for
    /// them: reported as itself, not as a pause (WX-1230F-01).
    pub(crate) engines_ambiguous: bool,
}

/// The IBus route's evidence, or `None` when setup selected another route
/// or none (the daemon's status then decides, as before).
fn ibus_route_health() -> Option<IbusRouteHealth> {
    use crate::route_topology::{Selection, Topology};
    let states = crate::setup_service::capture_route_states().ok()?;
    let enabled: Vec<&str> = states
        .iter()
        .filter(|(_, unit_file_state, _)| {
            matches!(unit_file_state.as_str(), "enabled" | "enabled-runtime")
        })
        .map(|(unit, _, _)| *unit)
        .collect();
    match crate::route_topology::select(
        &enabled,
        crate::route_topology::evdev_scoped(),
        wayexpand_backend_ibus::global_engine_selected(),
    ) {
        Selection::One(Topology::IbusOnly | Topology::IbusWithControl) => {}
        _ => return None,
    }
    let report = wayexpand_backend_ibus::chain::diagnose();
    use wayexpand_backend_ibus::pause::{PauseAgreement, RouteEnginePause};
    // Only the one engine serving this route speaks for it; several
    // engines cannot be judged from one status file (WX-1230E-10).
    let (pause, engines_ambiguous) = match wayexpand_backend_ibus::pause::route_engine_pause() {
        RouteEnginePause::Engine(agreement) => (agreement, false),
        RouteEnginePause::Ambiguous(_) => (PauseAgreement::Unknown, true),
        // Otherwise as before WX-1230E-10: the live reading, if any.
        RouteEnginePause::NoStatus => {
            let applied = report.activity.as_ref().filter(|reading| reading.live);
            (
                wayexpand_backend_ibus::pause::current_pause_agreement(
                    applied.and_then(|reading| reading.status.expansion_paused),
                    applied.and_then(|reading| reading.status.expansion_pause_operation.as_deref()),
                ),
                false,
            )
        }
    };
    Some(IbusRouteHealth {
        configuration: report.configuration_readiness(),
        operational: report.operational_readiness(),
        pause,
        engines_ambiguous,
    })
}

/// Health on the IBus route, from the engine's checks and the pause both
/// recorded and applied, never from the companion daemon's capture state.
fn classify_ibus_health(
    config_valid: bool,
    ibus: &IbusRouteHealth,
) -> (&'static str, u8, &'static str, bool) {
    use wayexpand_backend_ibus::chain::IbusCheckState as Check;
    use wayexpand_backend_ibus::pause::PauseAgreement as Pause;
    if !config_valid {
        return ("configuration_problem", 3, "configuration_invalid", false);
    }
    if ibus.configuration == Check::Fail || ibus.operational == Check::Fail {
        return ("degraded", 1, "ibus_not_ready", false);
    }
    if ibus.engines_ambiguous {
        // Not "paused": nothing may be paused, and the engines expand.
        return ("degraded", 1, "ibus_engines_ambiguous", false);
    }
    match ibus.pause {
        // A recorded pause, applied or not yet, or a state that cannot be
        // read (which counts as paused): report it, never "ready".
        Pause::Paused | Pause::PausePending | Pause::Unknown => ("degraded", 1, "paused", false),
        // A resume the engine has not applied yet: still paused in effect.
        Pause::ResumePending => ("degraded", 1, "paused", false),
        Pause::Running | Pause::Unsupported => ("ready", 0, "none", true),
    }
}

/// [`health_report_for_route`] judged by the daemon alone (tests and
/// fixtures).
#[cfg(test)]
fn health_report(
    config_path: &std::path::Path,
    config_valid: bool,
    daemon: Option<&serde_json::Value>,
) -> (serde_json::Value, &'static str, u8, &'static str, bool) {
    health_report_for_route(config_path, config_valid, daemon, None)
}

/// Whether the daemon's status fields may be trusted: not when its protocol
/// or build differs from this CLI's or cannot be verified.
fn daemon_status_trusted(daemon: Option<&serde_json::Value>) -> bool {
    // Judged as if the configuration were valid: an invalid one must not
    // hide a daemon of another build.
    !matches!(
        classify_health(true, daemon).2,
        "daemon_protocol_incompatible" | "daemon_build_unverified" | "daemon_build_mismatch"
    )
}

fn health_report_for_route(
    config_path: &std::path::Path,
    config_valid: bool,
    daemon: Option<&serde_json::Value>,
    ibus: Option<&IbusRouteHealth>,
) -> (serde_json::Value, &'static str, u8, &'static str, bool) {
    let (state, code, reason, matching_available) = match ibus {
        Some(ibus) => classify_ibus_health(config_valid, ibus),
        None => classify_health(config_valid, daemon),
    };
    // Whether the daemon's own fields may be read depends on the daemon,
    // even when the IBus engine decides health: a companion of another
    // build or protocol is never trusted.
    let status_trusted = daemon_status_trusted(daemon);
    let trusted_daemon = daemon.filter(|_| status_trusted);
    let safety = route_safety(trusted_daemon);
    let integrity = output_integrity(trusted_daemon);
    let errors = if code == 0 {
        Vec::<serde_json::Value>::new()
    } else {
        let (id, component, repair_available) = match reason {
            "configuration_invalid" => ("WX-CONFIG-001", "configuration", false),
            "configuration_unhealthy" => ("WX-CONFIG-001", "configuration", true),
            "no_enabled_expansions" => ("WX-CONFIG-002", "configuration", false),
            "profile_assignments_unavailable" => ("WX-IBUS-PROFILES-001", "configuration", true),
            "daemon_unreachable" => ("WX-SERVICE-001", "control-service", true),
            "authorization_required" => ("WX-PORTAL-001", "input-backend", false),
            "daemon_protocol_incompatible"
            | "daemon_build_unverified"
            | "daemon_build_mismatch" => ("WX-VERSION-001", "daemon", true),
            "status_incomplete" => ("WX-STATUS-001", "daemon-status", true),
            "capture_disconnected" | "keyboard_layout_unavailable" => {
                ("WX-INPUT-001", "input-backend", false)
            }
            "paused" => ("WX-INPUT-001", "matching", true),
            "ibus_not_ready" | "ibus_engines_ambiguous" => ("WX-IBUS-001", "ibus-engine", true),
            "replacement_not_admitted" => ("WX-POLICY-001", "replacement-policy", false),
            "focus_identity_unavailable" => (
                focus_identity_advice(daemon).problem_id,
                "input-scope",
                true,
            ),
            "application_scope_denied" => ("WX-EVDEV-FOCUS-002", "input-scope", true),
            _ => ("WX-OUTPUT-001", "output-backend", false),
        };
        vec![serde_json::json!({
            "id":id,
            "component":component,
            "message":match reason {
                "no_enabled_expansions" => "No enabled expansions are loaded by the daemon",
                "profile_assignments_unavailable" => "The application profile assignment file cannot be read, so matching is paused in every application",
                "configuration_unhealthy" => "The daemon rejected or has not loaded the active configuration",
                "paused" => "Expansion matching is paused",
                "ibus_not_ready" => "The WayExpand IBus engine route is not ready",
                "ibus_engines_ambiguous" => "More than one WayExpand IBus engine may be expanding, so whether expansion is paused cannot be confirmed",
                "replacement_not_admitted" => "Automatic replacement is refused by the active safety policy",
                "focus_identity_unavailable" => focus_identity_advice(daemon).message,
                "application_scope_denied" => "The focused application is outside the configured automatic-capture allowlist",
                "daemon_protocol_incompatible" => "The running daemon status schema is incompatible with this CLI",
                "daemon_build_unverified" => "The running daemon build cannot be verified against this CLI",
                "daemon_build_mismatch" => "The running daemon was built differently from this CLI",
                _ => reason,
            },
            "repair_available":repair_available,
            "suggested_action":match reason {
                "no_enabled_expansions" => "Enable or add an expansion, then run `wayexpand reload`",
                "profile_assignments_unavailable" => "Run `wayexpand profile reset-assignments` (it shows the problem, names a permission repair, or moves an unusable file aside and keeps it), or fix the file by hand and run `wayexpand reload`",
                "configuration_unhealthy" => "Run `wayexpand status --json` and `wayexpand validate`, correct configuration errors, then run `wayexpand reload`",
                "paused" => "Run `wayexpand resume`, then check `wayexpand health` again",
                "ibus_not_ready" => "Run `wayexpand ibus status` and follow the first failing check",
                "ibus_engines_ambiguous" => "Run `wayexpand status` to see which engine processes are running, then end the extra one or run `wayexpand ibus restart`",
                "replacement_not_admitted" => "Run `wayexpand policy check --json` and inspect `wayexpand status`; authorize non-atomic replacement only if you explicitly accept its risks",
                "focus_identity_unavailable" => focus_identity_advice(daemon).action,
                "application_scope_denied" => "Run `wayexpand debug --focused-app-id --json`, then add the intended application using an exact app ID or process-executable filter; do not broaden the allowlist",
                "daemon_protocol_incompatible" => "Run `wayexpand upgrade --check`; restart or upgrade the daemon only after reviewing the reported process and compatibility details",
                "daemon_build_unverified" | "daemon_build_mismatch" => "Run `wayexpand upgrade --check` with the CLI from the active installation, follow its report, then rerun `wayexpand health`",
                "status_incomplete" => "Run `wayexpand status --json` and check that the daemon reports loaded configuration counts",
                _ => "Run `wayexpand doctor` for diagnostic details",
            },
        })]
    };

    let report = serde_json::json!({
        "schema_version": HEALTH_SCHEMA,
        "healthy": code == 0,
        "operational_state": state,
        "exit_code": code,
        "reason": reason,
        "readiness": readiness_summary(state, code, &safety),
        "errors": errors,
        "output_integrity": integrity,
        "application_coverage": application_coverage(trusted_daemon),
        "route_safety": safety,
        "configuration": {
            "path": config_path,
            "valid": config_valid,
        },
        // WX-1230B-08: which evidence decided. On the IBus route the engine
        // decides; the daemon is a control companion that never captures.
        "route": match ibus {
            Some(ibus) => serde_json::json!({
                "selected": "ibus",
                "decided_by": "ibus_engine",
                "ibus_configuration": ibus.configuration.label(),
                "ibus_operational": ibus.operational.label(),
                "expansion_pause_state": ibus.pause.as_str(),
            }),
            None => serde_json::json!({ "decided_by": "daemon" }),
        },
        "daemon": daemon.map(|snapshot| serde_json::json!({
            "reachable": true,
            "status_schema": snapshot.get("status_schema"),
            "status_schema_compatible": snapshot.get("status_schema").and_then(serde_json::Value::as_u64) == Some(u64::from(CONTROL_STATUS_SCHEMA)),
            "commit": snapshot.get("daemon_commit"),
            "source": snapshot.get("source"),
            "backend": snapshot.get("backend"),
            "terminal_apps_only": snapshot.get("terminal_apps_only"),
            "raw_capture_fallback_enabled": snapshot.get("raw_capture_fallback_enabled"),
            "raw_capture_app_count": snapshot.get("raw_capture_app_count"),
            "capture_app_scope_state": snapshot.get("capture_app_scope_state"),
            "window_tracker_connected": snapshot.get("window_tracker_connected"),
            "window_context_available": snapshot.get("window_context_available"),
            "window_app_id_available": snapshot.get("window_app_id_available"),
            "window_process_executable_available": snapshot.get("window_process_executable_available"),
            "window_process_name_available": snapshot.get("window_process_name_available"),
            "enabled_expansions": snapshot.get("config_enabled_expansions"),
            "disabled_expansions": snapshot.get("config_disabled_expansions"),
            "generate_only_expansions": snapshot.get("config_generate_only_expansions"),
            "state": snapshot.get("state"),
            "output_health": snapshot.get("output_health"),
            "matching_available": matching_available,
            "matching_unavailable_reason": snapshot.get("matching_unavailable_reason"),
            "backend_policy_blocked": snapshot.get("backend_policy_blocked"),
            "production_certified": false,
        })).unwrap_or_else(|| serde_json::json!({"reachable": false})),
    });
    (report, state, code, reason, matching_available)
}

struct FocusIdentityAdvice {
    problem_id: &'static str,
    message: &'static str,
    action: &'static str,
}

fn focus_identity_advice(snapshot: Option<&serde_json::Value>) -> FocusIdentityAdvice {
    let compositor_pid = snapshot.is_some_and(|snapshot| {
        snapshot
            .get("window_process_identity_state")
            .and_then(serde_json::Value::as_str)
            == Some("compositor-process-id")
    });
    if compositor_pid {
        return FocusIdentityAdvice {
            problem_id: "WX-EVDEV-FOCUS-006",
            message: "KWin reported its own process ID for the focused compositor surface, not an application process",
            action: "Focus the actual terminal or browser window and rerun `wayexpand debug --focused-app-id --json`; do not allowlist `kwin_wayland` or use a window title as a substitute for client identity.",
        };
    }

    let process_name_only = snapshot.is_some_and(|snapshot| {
        snapshot
            .get("window_tracker_connected")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
            && snapshot
                .get("window_context_available")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            && snapshot
                .get("window_process_name_available")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            && snapshot
                .get("window_process_executable_available")
                .and_then(serde_json::Value::as_bool)
                != Some(true)
    });
    if process_name_only {
        return FocusIdentityAdvice {
            problem_id: "WX-EVDEV-FOCUS-004",
            message: "The focus tracker has only a mutable process name, which is lower assurance than an application ID or executable path",
            action: "Run `wayexpand debug --focused-app-id --json` to inspect the process identity. If your policy permits this weaker scope, add an exact `process_name_exact:<name>` filter and retest; do not use it where stable application identity is required.",
        };
    }

    let tracker_has_context_without_app_id = snapshot.is_some_and(|snapshot| {
        snapshot
            .get("window_tracker_connected")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
            && snapshot
                .get("window_context_available")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            && snapshot
                .get("window_app_id_available")
                .and_then(serde_json::Value::as_bool)
                == Some(false)
            && snapshot
                .get("window_process_executable_available")
                .and_then(serde_json::Value::as_bool)
                != Some(true)
    });

    if tracker_has_context_without_app_id {
        FocusIdentityAdvice {
            problem_id: "WX-EVDEV-FOCUS-001",
            message: "The window tracker is connected, but KWin has not supplied an application ID for the focused window; terminal-only matching remains suppressed",
            action: "Run `wayexpand debug --focused-app-id --json` and verify `window_app_id_available`; then inspect `wayexpand status --json` for tracker state. Keep terminal app scoping enabled while the focused app ID is unknown.",
        }
    } else {
        FocusIdentityAdvice {
            problem_id: "WX-EVDEV-FOCUS-001",
            message: "The app-scoped evdev route cannot verify the focused application",
            action: "Run `wayexpand debug --focused-app-id --json`, then `wayexpand debug --live --seconds 60` while testing a harmless trigger in a configured application; inspect the sanitized app_scope events and do not disable app-scoped capture as a workaround",
        }
    }
}

pub(crate) fn health_command(args: Args) -> Result<()> {
    let mut json = false;
    let mut details = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            "--details" => details = true,
            _ => usage_bail!("usage: wayexpand health [--details] [--json]"),
        }
    }

    let config_path = default_config_path();
    let config_valid = crate::doctor::served_config(&config_path).is_ok();
    let daemon_snapshot = crate::doctor::status::read_daemon_status()
        .and_then(|body| crate::doctor::status::status_as_json(&body));

    let daemon = daemon_snapshot.ok();
    let ibus = ibus_route_health();
    let (mut report, state, code, reason, matching_available) =
        health_report_for_route(&config_path, config_valid, daemon.as_ref(), ibus.as_ref());
    crate::commands::make_report_actions_runnable(&mut report);
    let daemon_status_trusted = daemon_status_trusted(daemon.as_ref());
    let safety = &report["route_safety"];

    if json {
        println!("{report}");
    } else {
        for line in health_summary(&report, state, reason) {
            println!("{line}");
        }
        if details {
            println!("Details:");
            println!("Reason code: {reason}");
            println!(
                "Configuration: {}",
                if config_valid { "valid" } else { "invalid" }
            );
            if let Some(daemon) = daemon.as_ref() {
                if daemon_status_trusted {
                    println!(
                        "Daemon: {} / {} (matching available: {}; production certified: no)",
                        daemon
                            .get("source")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("unknown"),
                        daemon
                            .get("backend")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("unknown"),
                        matching_available,
                    );
                    let coverage = application_coverage(Some(daemon));
                    println!(
                        "Application scope: {} — {}",
                        coverage["scope"].as_str().unwrap_or("unknown"),
                        coverage["detail"]
                            .as_str()
                            .unwrap_or("coverage unavailable"),
                    );
                    let limitations = safety["limitations"]
                        .as_array()
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(serde_json::Value::as_str)
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default();
                    println!("Route safety: {limitations}");
                    let integrity = &report["output_integrity"];
                    match integrity["state"].as_str().unwrap_or("unknown") {
                        "output_integrity_review_required" => println!(
                            "Output integrity: review required ({} uncertain, {} partial); the affected application result is unknown",
                            integrity["uncertain_total"].as_u64().unwrap_or(0),
                            integrity["partial_total"].as_u64().unwrap_or(0),
                        ),
                        "no_uncertain_output_observed" => println!(
                            "Output integrity: no partial or uncertain output recorded since daemon start"
                        ),
                        _ => println!("Output integrity: unknown"),
                    }
                } else {
                    println!("Daemon: reachable; route details are not trusted until the daemon build is verified.");
                }
            } else {
                println!("Daemon: unavailable");
            }
        }
    }

    if code == 0 {
        Ok(())
    } else {
        Err(classified_error(
            CliErrorKind::Health(code),
            format!("health state is {state}"),
        ))
    }
}

fn health_summary(report: &serde_json::Value, state: &str, fallback: &str) -> Vec<String> {
    let output_review_required = report
        .pointer("/output_integrity/review_required")
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    let mut lines = vec![format!("WayExpand health: {state}")];
    let problem = health_problem_text(report, fallback);
    if report
        .get("errors")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|errors| !errors.is_empty())
    {
        lines.push(format!("Problem: {problem}"));
    } else if output_review_required {
        lines.push("A previous insertion may be incomplete or uncertain.".into());
    } else {
        lines.push("No operational issue detected.".into());
    }
    if output_review_required {
        lines.push("Next: Inspect the target application before trying again.".into());
    } else if let Some(action) = health_next_action(report) {
        lines.push(format!("Next: {action}"));
    }
    lines
}

fn health_next_action(report: &serde_json::Value) -> Option<&str> {
    report
        .get("errors")?
        .as_array()?
        .first()?
        .get("suggested_action")?
        .as_str()
}

fn health_problem_text<'a>(report: &'a serde_json::Value, fallback: &'a str) -> &'a str {
    report
        .get("errors")
        .and_then(serde_json::Value::as_array)
        .and_then(|errors| errors.first())
        .and_then(|error| error.get("message"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or(fallback)
}

#[cfg(test)]
mod tests {
    use super::{
        application_coverage, classify_health, focus_identity_advice, health_next_action,
        health_problem_text, health_report, health_summary, output_integrity, readiness_summary,
        route_safety, HEALTH_SCHEMA,
    };
    use super::{classify_ibus_health, health_report_for_route, IbusRouteHealth};
    use crate::CONTROL_STATUS_SCHEMA;

    #[test]
    fn human_health_summary_can_show_one_actionable_recovery_step() {
        let report = serde_json::json!({
            "errors": [{
                "message": "The focused app is outside the selected list.",
                "suggested_action": "Run the supported recovery command."
            }]
        });
        assert_eq!(
            health_problem_text(&report, "application_scope_denied"),
            "The focused app is outside the selected list."
        );
        assert_eq!(
            health_next_action(&report),
            Some("Run the supported recovery command.")
        );
        assert_eq!(health_next_action(&serde_json::json!({"errors": []})), None);
        assert_eq!(
            health_problem_text(&serde_json::json!({"errors": []}), "status_incomplete"),
            "status_incomplete"
        );
    }

    #[test]
    fn short_health_output_hides_technical_details_but_keeps_uncertain_output_visible() {
        let degraded = serde_json::json!({
            "errors": [{
                "message": "The focused app is outside the selected list.",
                "suggested_action": "Open the application selector."
            }],
            "output_integrity": {"review_required": false}
        });
        assert_eq!(
            health_summary(&degraded, "degraded", "application_scope_denied"),
            [
                "WayExpand health: degraded",
                "Problem: The focused app is outside the selected list.",
                "Next: Open the application selector."
            ]
        );

        let uncertain = serde_json::json!({
            "errors": [{"suggested_action": "Change the route."}],
            "output_integrity": {"review_required": true}
        });
        assert_eq!(
            health_summary(&uncertain, "degraded", "output_uncertain"),
            [
                "WayExpand health: degraded",
                "Problem: output_uncertain",
                "Next: Inspect the target application before trying again."
            ]
        );

        let ready = serde_json::json!({
            "errors": [],
            "output_integrity": {"review_required": false}
        });
        assert_eq!(
            health_summary(&ready, "ready", "none"),
            ["WayExpand health: ready", "No operational issue detected."]
        );
    }

    #[test]
    fn emitted_health_report_matches_the_machine_readable_contract() {
        let contract: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../tests/contracts/cli-json-shapes.json"
        ))
        .expect("CLI JSON shape contract must be valid");
        let snapshot = serde_json::json!({
            "matching_available": true,
            "output_health": "ok",
            "state": "connected",
            "status_schema": crate::CONTROL_STATUS_SCHEMA,
            "config_enabled_expansions": 1,
            "config_generate_only_expansions": 2,
            "output_uncertain_total": 0,
            "output_partial_total": 0,
            "capture_sensitive_focus": false,
            "window_identity_exact": true,
            "inject_atomic_replace": false,
            "compatibility_mode": "off",
            "backend_policy_blocked": false
        });
        let (report, state, exit_code, reason, matching_available) = health_report(
            std::path::Path::new("/tmp/wayexpand/expansions.toml"),
            true,
            Some(&snapshot),
        );

        let keys = |value: &serde_json::Value| {
            value
                .as_object()
                .expect("contracted value must be an object")
                .keys()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>()
        };
        let expected = |key: &str| {
            contract[key]
                .as_array()
                .expect("contract entry must be an array")
                .iter()
                .map(|field| {
                    field
                        .as_str()
                        .expect("contract field must be a string")
                        .to_owned()
                })
                .collect::<std::collections::BTreeSet<_>>()
        };

        assert_eq!(keys(&report), expected("health"));
        assert_eq!(
            keys(&report["application_coverage"]),
            expected("health_application_coverage")
        );
        assert_eq!(
            keys(&report["route_safety"]),
            expected("health_route_safety")
        );
        assert_eq!(keys(&report["daemon"]), expected("health_daemon"));
        assert_eq!(
            report["schema_version"].as_u64(),
            Some(u64::from(HEALTH_SCHEMA))
        );
        assert_eq!(report["schema_version"], contract["health_schema"]);
        assert_eq!(keys(&report["readiness"]), expected("health_readiness"));
        assert_eq!(
            keys(&report["readiness"]["operational"]),
            expected("health_operational_readiness")
        );
        assert_eq!(
            keys(&report["readiness"]["route_safety"]),
            expected("health_route_safety_readiness")
        );
        assert_eq!(state, "ready");
        assert_eq!(exit_code, 0);
        assert_eq!(reason, "none");
        assert!(matching_available);
        assert_eq!(report["readiness"]["operational"]["ready"], true);
        assert_eq!(report["readiness"]["route_safety"]["state"], "limited");
        assert_eq!(report["readiness"]["route_safety"]["ready"], false);
        assert_eq!(
            report["output_integrity"]["state"],
            "no_uncertain_output_observed"
        );
        assert_eq!(report["output_integrity"]["review_required"], false);
    }

    #[test]
    fn partial_output_requires_review_without_relabeling_worker_liveness() {
        let snapshot = serde_json::json!({
            "matching_available": true,
            "output_health": "ok",
            "state": "connected",
            "status_schema": crate::CONTROL_STATUS_SCHEMA,
            "config_enabled_expansions": 1,
            "output_uncertain_total": 2,
            "output_partial_total": 1
        });
        let (report, state, exit_code, _, _) = health_report(
            std::path::Path::new("/tmp/wayexpand/expansions.toml"),
            true,
            Some(&snapshot),
        );

        assert_eq!(state, "ready");
        assert_eq!(exit_code, 0);
        assert_eq!(report["healthy"], true);
        assert_eq!(
            report["output_integrity"]["state"],
            "output_integrity_review_required"
        );
        assert_eq!(report["output_integrity"]["uncertain_total"], 2);
        assert_eq!(report["output_integrity"]["partial_total"], 1);
        assert_eq!(report["output_integrity"]["review_required"], true);
    }

    #[test]
    fn missing_output_integrity_counters_are_unknown_not_zero() {
        let integrity = output_integrity(Some(&serde_json::json!({
            "output_uncertain_total": 0
        })));
        assert_eq!(integrity["state"], "unknown");
        assert_eq!(integrity["uncertain_total"], 0);
        assert!(integrity["partial_total"].is_null());
        assert!(integrity["review_required"].is_null());
        assert_eq!(output_integrity(None)["state"], "unknown");
    }

    #[test]
    fn app_scoped_daemon_route_does_not_claim_terminal_only_or_browser_coverage() {
        let snapshot = serde_json::json!({
            "source":"evdev",
            "terminal_apps_only":true,
            "raw_capture_fallback_enabled":true,
            "raw_capture_app_count":14,
            "capture_app_scope_state":"allowed"
        });
        let coverage = application_coverage(Some(&snapshot));
        assert_eq!(
            coverage["scope"],
            "daemon_route_configured_applications_only"
        );
        assert!(coverage["desktop_wide"].is_null());
        assert_eq!(coverage["raw_capture_fallback_enabled"], true);
        assert_eq!(coverage["raw_capture_app_count"], 14);
        assert_eq!(coverage["focused_app_scope_state"], "allowed");
        assert!(coverage["browser_fields_covered"].is_null());
        assert!(coverage["terminal_only"].is_null());
        assert_eq!(coverage["daemon_route"]["desktop_wide"], false);
        assert!(coverage["daemon_route"]["browser_fields_covered"].is_null());
        assert!(coverage["detail"].as_str().unwrap().contains("not verify"));
    }

    #[test]
    fn older_or_missing_status_does_not_invent_application_coverage() {
        let coverage = application_coverage(None);
        assert_eq!(coverage["scope"], "unknown");
        assert!(coverage["raw_capture_fallback_enabled"].is_null());
        assert!(coverage["raw_capture_app_count"].is_null());
        assert!(coverage["focused_app_scope_state"].is_null());
        assert!(coverage["desktop_wide"].is_null());
        assert!(coverage["browser_fields_covered"].is_null());
    }

    #[test]
    fn health_exposes_non_atomic_compatibility_and_privacy_limits() {
        let snapshot = serde_json::json!({
            "capture_sensitive_focus": false,
            "window_identity_exact": false,
            "inject_atomic_replace": false,
            "compatibility_mode": "untracked-focus"
        });
        let safety = route_safety(Some(&snapshot));
        assert_eq!(safety["sensitive_field_signal"], "unavailable");
        assert_eq!(safety["target_identity"], "not_exact");
        assert_eq!(safety["replacement"], "non_atomic_compatibility_override");
        assert_eq!(safety["production_certified"], false);
        assert_eq!(safety["readiness"]["state"], "limited");
        assert_eq!(safety["readiness"]["ready"], false);
        assert!(safety["limitations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "non_atomic_compatibility_override_enabled"));
        assert!(safety["limitations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "input_privacy_unavailable"));
    }

    #[test]
    fn health_distinguishes_atomic_and_default_refusal_routes() {
        let atomic = route_safety(Some(&serde_json::json!({
            "capture_sensitive_focus": true,
            "window_identity_exact": true,
            "inject_atomic_replace": true,
            "compatibility_mode": "off"
        })));
        assert_eq!(atomic["sensitive_field_signal"], "available");
        assert_eq!(atomic["target_identity"], "exact");
        assert_eq!(atomic["replacement"], "atomic");
        assert_eq!(atomic["readiness"]["state"], "uncertified");
        assert_eq!(atomic["readiness"]["ready"], false);
        let refused = route_safety(Some(&serde_json::json!({
            "capture_sensitive_focus": false,
            "inject_atomic_replace": false,
            "compatibility_mode": "off"
        })));
        assert_eq!(refused["replacement"], "non_atomic_refused_by_default");
        let unknown_mode = route_safety(Some(&serde_json::json!({
            "inject_atomic_replace": false
        })));
        assert_eq!(unknown_mode["replacement"], "unknown");
        assert!(unknown_mode["limitations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "replacement_guarantee_unknown"));
        assert_eq!(unknown_mode["readiness"]["state"], "unknown");
    }

    #[test]
    fn app_scoped_route_does_not_confuse_exact_window_with_app_identity() {
        let safety = route_safety(Some(&serde_json::json!({
            "capture_sensitive_focus": false,
            "window_identity_exact": true,
            "window_app_id_available": false,
            "terminal_apps_only": true,
            "inject_atomic_replace": false,
            "compatibility_mode": "untracked-focus"
        })));
        assert_eq!(safety["window_identity"], "exact");
        assert_eq!(safety["application_identity"], "unavailable");
        assert_eq!(safety["target_identity"], "application_unavailable");
        assert_eq!(safety["readiness"]["state"], "limited");
        assert_eq!(safety["readiness"]["ready"], false);
        assert!(safety["limitations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "application_identity_unavailable"));
    }

    #[test]
    fn app_scoped_route_keeps_unknown_application_identity_unknown() {
        let safety = route_safety(Some(&serde_json::json!({
            "capture_sensitive_focus": true,
            "window_identity_exact": true,
            "terminal_apps_only": true,
            "inject_atomic_replace": true,
            "compatibility_mode": "off"
        })));
        assert_eq!(safety["window_identity"], "exact");
        assert_eq!(safety["application_identity"], "unknown");
        assert_eq!(safety["target_identity"], "unknown");
        assert_eq!(safety["readiness"]["state"], "unknown");
        assert!(safety["limitations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "application_identity_unknown"));
    }

    #[test]
    fn app_scoped_route_reports_executable_identity_without_disclosing_path() {
        let safety = route_safety(Some(&serde_json::json!({
            "capture_sensitive_focus": false,
            "window_identity_exact": true,
            "terminal_apps_only": true,
            "window_app_id_available": false,
            "window_process_executable_available": true,
            "inject_atomic_replace": false,
            "compatibility_mode": "tracked-focus"
        })));
        assert_eq!(safety["application_identity"], "executable_path");
        assert_eq!(safety["target_identity"], "exact");
        assert!(!safety.to_string().contains("/usr/bin"));
    }

    #[test]
    fn safety_readiness_never_promotes_missing_capabilities_or_uncertified_routes() {
        let unavailable = route_safety(None);
        assert_eq!(unavailable["readiness"]["state"], "unknown");
        assert_eq!(unavailable["readiness"]["ready"], false);

        let no_runtime_evidence = route_safety(Some(&serde_json::json!({})));
        assert_eq!(no_runtime_evidence["readiness"]["state"], "unknown");
        assert_eq!(no_runtime_evidence["readiness"]["ready"], false);

        let capable_but_uncertified = route_safety(Some(&serde_json::json!({
            "capture_sensitive_focus": true,
            "window_identity_exact": true,
            "inject_atomic_replace": true,
            "compatibility_mode": "off"
        })));
        assert_eq!(capable_but_uncertified["readiness"]["state"], "uncertified");
        assert_eq!(capable_but_uncertified["readiness"]["ready"], false);
    }

    /// WX-1230B-08: on the IBus route the engine decides health, never the
    /// control companion's capture state ("capture_disconnected" by
    /// design), and a pause recorded or applied is reported as paused.
    #[test]
    fn the_ibus_route_is_judged_by_its_engine_not_the_companion() {
        use wayexpand_backend_ibus::chain::IbusCheckState as Check;
        use wayexpand_backend_ibus::pause::PauseAgreement as Pause;
        let ibus = |configuration, operational, pause| IbusRouteHealth {
            configuration,
            operational,
            pause,
            engines_ambiguous: false,
        };
        // The companion's status, as the installed daemon publishes it.
        let companion = serde_json::json!({
            "source": "stdin",
            "route_id": "stdin-test",
            "state": "running",
            "matching_available": false,
            "matching_unavailable_reason": "capture_disconnected",
            "status_schema": CONTROL_STATUS_SCHEMA,
        });
        let path = std::path::Path::new("/tmp/expansions.toml");
        let ready = ibus(Check::Pass, Check::Unknown, Pause::Running);
        let (report, state, code, reason, matching) =
            health_report_for_route(path, true, Some(&companion), Some(&ready));
        assert_eq!((state, code, reason, matching), ("ready", 0, "none", true));
        assert_eq!(report["route"]["decided_by"], "ibus_engine");
        assert_eq!(report["route"]["expansion_pause_state"], "running");
        // Without the IBus route, the same status decides as before.
        let (report, state, _, reason, _) = health_report(path, true, Some(&companion));
        assert_eq!((state, reason), ("degraded", "capture_disconnected"));
        assert_eq!(report["route"]["decided_by"], "daemon");

        for pause in [
            Pause::Paused,
            Pause::PausePending,
            Pause::ResumePending,
            Pause::Unknown,
        ] {
            assert_eq!(
                classify_ibus_health(true, &ibus(Check::Pass, Check::Pass, pause)),
                ("degraded", 1, "paused", false),
                "{pause:?}"
            );
        }
        for (configuration, operational) in [(Check::Fail, Check::Pass), (Check::Pass, Check::Fail)]
        {
            let (state, code, reason, _) =
                classify_ibus_health(true, &ibus(configuration, operational, Pause::Running));
            assert_eq!((state, code, reason), ("degraded", 1, "ibus_not_ready"));
        }
        let (report, ..) = health_report_for_route(
            path,
            true,
            None,
            Some(&ibus(Check::Pass, Check::Fail, Pause::Running)),
        );
        assert_eq!(report["errors"][0]["id"], "WX-IBUS-001");
        // WX-1230F-01: ambiguous engines are their own reason, not "paused".
        let ambiguous = IbusRouteHealth {
            engines_ambiguous: true,
            ..ibus(Check::Pass, Check::Pass, Pause::Unknown)
        };
        assert_eq!(
            classify_ibus_health(true, &ambiguous),
            ("degraded", 1, "ibus_engines_ambiguous", false)
        );
        assert_eq!(
            classify_ibus_health(false, &ready).2,
            "configuration_invalid"
        );
        // A companion of another build is not trusted for its own fields,
        // although the engine decides health.
        let mut mismatched = companion.clone();
        mismatched["daemon_commit"] = "0000000".into();
        mismatched["daemon_version"] = "0.0.1".into();
        assert!(!super::daemon_status_trusted(Some(&mismatched)));
        assert!(super::daemon_status_trusted(Some(&companion)));
    }

    #[test]
    fn operational_health_does_not_imply_route_safety_readiness() {
        let safety = route_safety(Some(&serde_json::json!({
            "capture_sensitive_focus": false,
            "window_identity_exact": true,
            "inject_atomic_replace": false,
            "compatibility_mode": "untracked-focus"
        })));
        let readiness = readiness_summary("ready", 0, &safety);
        assert_eq!(readiness["operational"]["ready"], true);
        assert_eq!(readiness["operational"]["exit_code"], 0);
        assert_eq!(readiness["route_safety"]["state"], "limited");
        assert_eq!(readiness["route_safety"]["ready"], false);
    }

    #[test]
    fn health_codes_distinguish_readiness_and_configuration() {
        let ready = serde_json::json!({
            "matching_available": true,
            "output_health": "ok",
            "state": "connected",
            "status_schema": crate::CONTROL_STATUS_SCHEMA,
            "config_enabled_expansions": 2
        });
        assert_eq!(
            classify_health(true, Some(&ready)),
            ("ready", 0, "none", true)
        );
        assert_eq!(
            classify_health(false, Some(&ready)),
            ("configuration_problem", 3, "configuration_invalid", false)
        );
        assert_eq!(
            classify_health(true, None),
            ("unavailable", 2, "daemon_unreachable", false)
        );
    }

    #[test]
    fn app_scoped_health_degrades_when_focused_app_identity_is_unknown() {
        let snapshot = serde_json::json!({
            "matching_available": false,
            "matching_unavailable_reason": "application_scope_unknown",
            "output_health": "ok",
            "state": "connected",
            "status_schema": crate::CONTROL_STATUS_SCHEMA,
            "config_enabled_expansions": 281,
            "terminal_apps_only": true,
            "capture_app_scope_state": "unknown",
            "window_tracker_connected": true,
            "window_context_available": true,
            "window_app_id_available": false
        });
        let (report, state, exit_code, reason, matching_available) = health_report(
            std::path::Path::new("/tmp/wayexpand/expansions.toml"),
            true,
            Some(&snapshot),
        );

        assert_eq!(state, "degraded");
        assert_eq!(exit_code, 1);
        assert_eq!(reason, "focus_identity_unavailable");
        assert!(!matching_available);
        assert_eq!(report["healthy"], false);
        assert_eq!(report["errors"][0]["id"], "WX-EVDEV-FOCUS-001");
        assert_eq!(report["errors"][0]["component"], "input-scope");
        assert_eq!(
            report["errors"][0]["message"],
            "The window tracker is connected, but KWin has not supplied an application ID for the focused window; terminal-only matching remains suppressed"
        );
        assert!(report["errors"][0]["suggested_action"]
            .as_str()
            .unwrap()
            .contains("wayexpand debug --focused-app-id --json"));
        assert_eq!(report["daemon"]["window_tracker_connected"], true);
        assert_eq!(report["daemon"]["window_context_available"], true);
        assert_eq!(report["daemon"]["window_app_id_available"], false);
    }

    #[test]
    fn app_scoped_health_reports_outside_allowlist_separately() {
        let snapshot = serde_json::json!({
            "matching_available": false,
            "matching_unavailable_reason": "application_scope_denied",
            "output_health": "ok",
            "state": "connected",
            "status_schema": crate::CONTROL_STATUS_SCHEMA,
            "config_enabled_expansions": 12,
            "terminal_apps_only": true,
            "capture_app_scope_state": "outside_allowlist"
        });
        let (report, state, exit_code, reason, matching_available) = health_report(
            std::path::Path::new("/tmp/wayexpand/expansions.toml"),
            true,
            Some(&snapshot),
        );

        assert_eq!(state, "degraded");
        assert_eq!(exit_code, 1);
        assert_eq!(reason, "application_scope_denied");
        assert!(!matching_available);
        assert_eq!(report["errors"][0]["id"], "WX-EVDEV-FOCUS-002");
        assert_eq!(
            report["errors"][0]["message"],
            "The focused application is outside the configured automatic-capture allowlist"
        );
    }

    #[test]
    fn focus_identity_health_uses_generic_repair_when_tracker_evidence_is_incomplete() {
        let advice = focus_identity_advice(Some(&serde_json::json!({
            "window_tracker_connected": true,
            "window_context_available": false,
            "window_app_id_available": false
        })));

        assert_eq!(
            advice.message,
            "The app-scoped evdev route cannot verify the focused application"
        );
        assert!(advice
            .action
            .contains("wayexpand debug --live --seconds 60"));
        assert!(advice.action.contains("do not disable app-scoped capture"));

        let no_status = focus_identity_advice(None);
        assert_eq!(no_status.message, advice.message);
        assert_eq!(no_status.action, advice.action);
    }

    #[test]
    fn focus_identity_health_distinguishes_a_compositor_surface_from_client_identity() {
        let snapshot = serde_json::json!({
            "matching_available": true,
            "matching_unavailable_reason": "none",
            "output_health": "ok",
            "state": "connected",
            "status_schema": crate::CONTROL_STATUS_SCHEMA,
            "config_enabled_expansions": 1,
            "terminal_apps_only": true,
            "capture_app_scope_state": "unknown",
            "window_process_identity_state": "compositor-process-id"
        });
        let advice = focus_identity_advice(Some(&snapshot));
        assert_eq!(advice.problem_id, "WX-EVDEV-FOCUS-006");
        assert!(advice.message.contains("KWin reported its own process ID"));
        assert!(advice.action.contains("Focus the actual terminal"));

        let (report, _, _, _, _) = health_report(
            std::path::Path::new("/tmp/wayexpand/expansions.toml"),
            true,
            Some(&snapshot),
        );
        assert_eq!(report["errors"][0]["id"], "WX-EVDEV-FOCUS-006");
    }

    #[test]
    fn focus_identity_health_labels_mutable_process_names_as_lower_assurance() {
        let advice = focus_identity_advice(Some(&serde_json::json!({
            "window_tracker_connected": true,
            "window_context_available": true,
            "window_app_id_available": false,
            "window_process_executable_available": false,
            "window_process_name_available": true
        })));
        assert!(advice.message.contains("mutable process name"));
        assert!(advice.action.contains("process_name_exact:<name>"));
        assert!(advice.action.contains("stable application identity"));

        let safety = route_safety(Some(&serde_json::json!({
            "capture_sensitive_focus": false,
            "inject_atomic_replace": false,
            "window_identity_exact": true,
            "terminal_apps_only": true,
            "window_app_id_available": false,
            "window_process_executable_available": false,
            "window_process_name_available": true,
            "compatibility_mode": "untracked-focus"
        })));
        assert_eq!(
            safety["application_identity"],
            "process_name_lower_assurance"
        );
        assert!(safety["limitations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item == "application_identity_lower_assurance"));
        assert_ne!(safety["target_identity"], "verified");
    }

    #[test]
    fn app_scoped_health_is_degraded_when_focus_is_outside_allowlist() {
        let snapshot = serde_json::json!({
            "matching_available": false,
            "matching_unavailable_reason": "application_scope_denied",
            "output_health": "ok",
            "state": "connected",
            "status_schema": crate::CONTROL_STATUS_SCHEMA,
            "config_enabled_expansions": 281,
            "terminal_apps_only": true,
            "capture_app_scope_state": "outside_allowlist"
        });

        assert_eq!(
            classify_health(true, Some(&snapshot)),
            ("degraded", 1, "application_scope_denied", false)
        );
    }

    #[test]
    fn unreadable_profile_assignments_are_a_configuration_problem() {
        let status = serde_json::json!({
            "matching_available": false,
            "matching_unavailable_reason": "paused",
            "output_health": "ok",
            "state": "connected",
            "status_schema": crate::CONTROL_STATUS_SCHEMA,
            "config_enabled_expansions": 3,
            "profile_assignments_unavailable": true
        });
        let (report, state, exit_code, reason, _) = health_report(
            std::path::Path::new("/tmp/wayexpand/expansions.toml"),
            true,
            Some(&status),
        );
        assert_eq!(state, "configuration_problem");
        assert_eq!(exit_code, 3);
        assert_eq!(reason, "profile_assignments_unavailable");
        assert_eq!(report["errors"][0]["id"], "WX-IBUS-PROFILES-001");
        assert!(report["errors"][0]["suggested_action"]
            .as_str()
            .unwrap()
            .contains("reset-assignments"));
    }

    #[test]
    fn zero_enabled_expansions_is_a_configuration_problem() {
        let empty = serde_json::json!({
            "matching_available": true,
            "output_health": "ok",
            "state": "connected",
            "status_schema": crate::CONTROL_STATUS_SCHEMA,
            "config_enabled_expansions": 0
        });
        let (report, state, exit_code, reason, matching_available) = health_report(
            std::path::Path::new("/tmp/wayexpand/expansions.toml"),
            true,
            Some(&empty),
        );

        assert_eq!(state, "configuration_problem");
        assert_eq!(exit_code, 3);
        assert_eq!(reason, "no_enabled_expansions");
        assert!(matching_available);
        assert_eq!(report["healthy"], false);
        assert_eq!(report["errors"][0]["id"], "WX-CONFIG-002");
        assert_eq!(report["errors"][0]["component"], "configuration");
        assert_eq!(
            report["errors"][0]["suggested_action"],
            "Enable or add an expansion, then run `wayexpand reload`"
        );
        let contract: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../tests/contracts/cli-json-shapes.json"
        ))
        .expect("CLI JSON shape contract must be valid");
        let error_keys = report["errors"][0]
            .as_object()
            .expect("health error must be an object")
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        let expected_error_keys = contract["health_error"]
            .as_array()
            .expect("health error contract must be an array")
            .iter()
            .map(|field| {
                field
                    .as_str()
                    .expect("health error contract field must be a string")
                    .to_owned()
            })
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(error_keys, expected_error_keys);
        assert_eq!(report["daemon"]["enabled_expansions"], 0);
    }

    #[test]
    fn route_failure_takes_precedence_over_an_empty_library() {
        let snapshot = serde_json::json!({
            "matching_available": false,
            "matching_unavailable_reason": "capture_disconnected",
            "output_health": "ok",
            "state": "reconnecting",
            "status_schema": crate::CONTROL_STATUS_SCHEMA,
            "config_enabled_expansions": 0
        });
        assert_eq!(
            classify_health(true, Some(&snapshot)),
            ("degraded", 1, "capture_disconnected", false)
        );
    }

    #[test]
    fn health_does_not_claim_ready_when_expansion_count_is_missing() {
        let incomplete = serde_json::json!({
            "matching_available": true,
            "output_health": "ok",
            "state": "connected",
            "status_schema": crate::CONTROL_STATUS_SCHEMA
        });
        let (report, state, code, reason, matching) = health_report(
            std::path::Path::new("/tmp/wayexpand/expansions.toml"),
            true,
            Some(&incomplete),
        );
        assert_eq!(
            (state, code, reason, matching),
            ("degraded", 1, "status_incomplete", true)
        );
        assert_eq!(report["errors"][0]["id"], "WX-STATUS-001");
        assert_eq!(report["errors"][0]["component"], "daemon-status");
    }

    #[test]
    fn incompatible_daemon_schema_points_to_upgrade_preflight() {
        let stale = serde_json::json!({
            "matching_available": true,
            "output_health": "ok",
            "state": "connected",
            "status_schema": crate::CONTROL_STATUS_SCHEMA - 1,
            "config_enabled_expansions": 1
        });
        let (report, state, exit_code, reason, matching) = health_report(
            std::path::Path::new("/tmp/wayexpand/expansions.toml"),
            true,
            Some(&stale),
        );
        let error = &report["errors"][0];

        assert_eq!(state, "degraded");
        assert_eq!(exit_code, 1);
        assert_eq!(reason, "daemon_protocol_incompatible");
        assert!(matching);
        assert_eq!(error["id"], "WX-VERSION-001");
        assert_eq!(
            error["message"],
            "The running daemon status schema is incompatible with this CLI"
        );
        assert_eq!(
            error["suggested_action"],
            "Run `wayexpand upgrade --check`; restart or upgrade the daemon only after reviewing the reported process and compatibility details"
        );
    }

    #[test]
    fn explicit_daemon_build_mismatch_precedes_route_status_and_fails_closed() {
        let stale = serde_json::json!({
            "matching_available": false,
            "matching_unavailable_reason": "application_scope_denied",
            "output_health": "ok",
            "state": "connected",
            "status_schema": crate::CONTROL_STATUS_SCHEMA,
            "daemon_commit": "another-build",
            "daemon_version": "1.0.0",
            "config_enabled_expansions": 1,
            "output_uncertain_total": 0,
            "output_partial_total": 0,
            "capture_sensitive_focus": true,
            "window_identity_exact": true,
            "app_id_available": true,
            "inject_atomic_replace": true,
            "compatibility_mode": "off"
        });
        let (report, state, exit_code, reason, matching) = health_report(
            std::path::Path::new("/tmp/wayexpand/expansions.toml"),
            true,
            Some(&stale),
        );
        assert_eq!(
            (state, exit_code, reason, matching),
            ("degraded", 1, "daemon_build_mismatch", false)
        );
        assert_eq!(report["errors"][0]["id"], "WX-VERSION-001");
        assert_eq!(report["route_safety"]["sensitive_field_signal"], "unknown");
        assert_eq!(report["route_safety"]["window_identity"], "unknown");
        assert_eq!(report["output_integrity"]["state"], "unknown");
        assert_eq!(report["application_coverage"]["scope"], "unknown");
    }

    #[test]
    fn an_unverifiable_daemon_build_blocks_health_before_authorization_state() {
        let status = serde_json::json!({
            "matching_available": true,
            "output_health": "ok",
            "state": "authorization_required",
            "status_schema": crate::CONTROL_STATUS_SCHEMA,
            "daemon_commit": "unknown",
            "daemon_version": "unknown",
            "config_enabled_expansions": 1
        });
        assert_eq!(
            classify_health(true, Some(&status)),
            ("degraded", 1, "daemon_build_unverified", false)
        );
    }

    #[test]
    fn daemon_readiness_failures_map_to_their_own_diagnostic_domains() {
        let cases = [
            (
                "configuration_unhealthy",
                "WX-CONFIG-001",
                "configuration",
                "The daemon rejected or has not loaded the active configuration",
            ),
            (
                "paused",
                "WX-INPUT-001",
                "matching",
                "Expansion matching is paused",
            ),
            (
                "replacement_not_admitted",
                "WX-POLICY-001",
                "replacement-policy",
                "Automatic replacement is refused by the active safety policy",
            ),
        ];

        for (reason, expected_id, expected_component, expected_message) in cases {
            let snapshot = serde_json::json!({
                "matching_available": false,
                "matching_unavailable_reason": reason,
                "output_health": "ok",
                "state": "connected",
                "status_schema": crate::CONTROL_STATUS_SCHEMA,
                "config_enabled_expansions": 2
            });
            let (report, state, exit_code, reported_reason, matching) = health_report(
                std::path::Path::new("/tmp/wayexpand/expansions.toml"),
                true,
                Some(&snapshot),
            );
            let error = &report["errors"][0];

            assert_eq!(state, "degraded", "reason: {reason}");
            assert_eq!(exit_code, 1, "reason: {reason}");
            assert_eq!(reported_reason, reason, "reason: {reason}");
            assert!(!matching, "reason: {reason}");
            assert_eq!(error["id"], expected_id, "reason: {reason}");
            assert_eq!(error["component"], expected_component, "reason: {reason}");
            assert_eq!(error["message"], expected_message, "reason: {reason}");
            assert!(error["suggested_action"].as_str().is_some());
        }
    }

    #[test]
    fn health_does_not_confuse_degraded_or_authorization_states_with_ready() {
        let degraded = serde_json::json!({
            "matching_available": false,
            "matching_unavailable_reason": "keyboard_layout_unavailable",
            "output_health": "ok",
            "state": "connected",
            "status_schema": crate::CONTROL_STATUS_SCHEMA
        });
        assert_eq!(
            classify_health(true, Some(&degraded)),
            ("degraded", 1, "keyboard_layout_unavailable", false)
        );
        let authorization = serde_json::json!({
            "state":"waiting_for_authorization",
            "status_schema": crate::CONTROL_STATUS_SCHEMA
        });
        assert_eq!(
            classify_health(true, Some(&authorization)),
            (
                "waiting_for_authorization",
                4,
                "authorization_required",
                false
            )
        );
        let stale = serde_json::json!({
            "matching_available": true,
            "output_health": "ok",
            "state": "connected",
            "status_schema": crate::CONTROL_STATUS_SCHEMA - 1
        });
        assert_eq!(
            classify_health(true, Some(&stale)),
            ("degraded", 1, "daemon_protocol_incompatible", true)
        );
    }
}
