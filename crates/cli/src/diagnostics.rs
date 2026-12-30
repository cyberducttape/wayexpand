//! Sanitized, stable-ID diagnostics shared by human and machine-readable CLI
//! troubleshooting. This module deliberately never reads or prints input text.
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Severity {
    Error,
    Warning,
    Info,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Component {
    Installation,
    Configuration,
    Service,
    Portal,
    Ibus,
    Input,
    Output,
    Version,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct DiagnosticFinding {
    pub(crate) id: &'static str,
    pub(crate) severity: Severity,
    pub(crate) component: Component,
    pub(crate) summary: String,
    pub(crate) evidence: Vec<String>,
    pub(crate) suggested_actions: Vec<String>,
}

fn finding(
    id: &'static str,
    severity: Severity,
    component: Component,
    summary: impl Into<String>,
    evidence: impl IntoIterator<Item = impl Into<String>>,
    actions: impl IntoIterator<Item = impl Into<String>>,
) -> DiagnosticFinding {
    DiagnosticFinding {
        id,
        severity,
        component,
        summary: summary.into(),
        evidence: evidence.into_iter().map(Into::into).collect(),
        suggested_actions: actions.into_iter().map(Into::into).collect(),
    }
}

/// Whether the daemon's own route is a fault worth reporting: it reports
/// that it cannot match, and it is not the IBus control companion, which
/// captures no typing by design.
/// Faults of the IBus engine that only matter while IBus is the selected
/// route: replacement consent refused, or profile assignments unavailable
/// in the live engine. The consent check also runs when IBus
/// is not the route, so these are gated on `selected`.
pub(crate) fn ibus_route_findings(
    ibus: &wayexpand_backend_ibus::chain::IbusChainReport,
    selected: bool,
) -> Vec<DiagnosticFinding> {
    let mut findings = Vec::new();
    if !selected {
        return findings;
    }
    if let Some(consent) = ibus
        .check("consent")
        .filter(|check| check.state == wayexpand_backend_ibus::chain::IbusCheckState::Fail)
    {
        findings.push(finding(
            "WX-POLICY-001",
            Severity::Error,
            Component::Configuration,
            "IBus refuses every replacement: replacing typed text is not allowed",
            [consent.detail.clone()],
            [consent
                .fix
                .clone()
                .unwrap_or_else(|| "run `wayexpand setup --backend ibus` and accept".into())],
        ));
    }
    match ibus.activity.as_ref() {
        Some(reading) if reading.live => {
            if let Some(profiles) = &reading.status.application_profiles {
                if profiles.assignments_unavailable {
                    findings.push(finding(
                        "WX-IBUS-PROFILES-001",
                        Severity::Error,
                        Component::Configuration,
                        "The IBus engine pauses every application: the profile assignment file cannot be read",
                        [profiles
                            .assignments_error
                            .clone()
                            .unwrap_or_else(|| "assignments unavailable".into())],
                        ["Run `wayexpand profile reset-assignments`."],
                    ));
                }
            }
        }
        // A missing or exited engine is reported by the readiness checks
        // above ("has not reported text from a focused field").
        _ => {}
    }
    findings
}

pub(crate) fn daemon_cannot_match(daemon: &serde_json::Value, ibus_companion: bool) -> bool {
    let unavailable =
        |key: &str| daemon.get(key).and_then(serde_json::Value::as_bool) == Some(false);
    !ibus_companion && (unavailable("route_available") || unavailable("matching_available"))
}

fn ibus_field_cannot_replace_finding() -> DiagnosticFinding {
    finding(
        "WX-IBUS-008",
        Severity::Warning,
        Component::Ibus,
        "This text field does not let WayExpand safely replace the trigger",
        ["WayExpand can hear typing here, but cannot safely change the field's text."],
        ["Try the same trigger in another text field. To use this field, open Quick Picker and copy a snippet to paste yourself."],
    )
}

/// Explain a terminal-only capture refusal without publishing application
/// identity. The focus CLI can provide more detail on request, but the normal
/// debug report must remain safe to attach to support tickets.
fn focused_scope_finding(daemon: &serde_json::Value) -> Option<DiagnosticFinding> {
    if matches!(
        daemon
            .get("window_tracker_identity_source")
            .and_then(serde_json::Value::as_str),
        Some("layer-may-own-keyboard-focus") | Some("toplevel-may-not-own-keyboard-focus")
    ) {
        return None;
    }
    if daemon
        .get("terminal_apps_only")
        .and_then(serde_json::Value::as_bool)
        != Some(true)
    {
        return None;
    }

    let scope = daemon
        .get("capture_app_scope_state")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let raw_capture_scope = daemon
        .get("raw_capture_fallback_enabled")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
        && daemon
            .get("raw_capture_app_count")
            .and_then(|count| {
                count
                    .as_u64()
                    .or_else(|| count.as_str()?.parse::<u64>().ok())
            })
            .is_some_and(|count| count > 0);
    let scope_name = if raw_capture_scope {
        "configured app scope"
    } else {
        "terminal-only scope"
    };
    if daemon
        .get("window_process_identity_state")
        .and_then(serde_json::Value::as_str)
        == Some("compositor-process-id")
    {
        return Some(finding(
            "WX-EVDEV-FOCUS-006",
            Severity::Error,
            Component::Input,
            "Terminal-only matching is suppressed because KWin reported a compositor surface",
            ["The reported process ID belongs to KWin, not to a focused application."],
            ["Focus the actual terminal or browser window and rerun `wayexpand debug --focused-app-id --json`; do not allowlist `kwin_wayland` or use a window title as a substitute for client identity."],
        ));
    }
    match scope {
        "allowed" | "unrestricted" => None,
        "outside_allowlist"
            if daemon
                .get("window_tracker_identity_source")
                .and_then(serde_json::Value::as_str)
                == Some("process-name") =>
        {
            Some(finding(
                "WX-EVDEV-FOCUS-004",
                Severity::Warning,
                Component::Input,
                format!("Matching is suppressed; only a mutable process name is available for the {scope_name}"),
                ["A process-name filter is lower assurance than an executable path and can be changed by the application."],
                ["Use `wayexpand debug --focused-app-id --json` to inspect the exact process name. If your policy permits this weaker identity, add an explicit `process_name_exact:<name>` filter and retest; otherwise use an application-ID-capable route or manual paste."],
            ))
        }
        "outside_allowlist" => Some(finding(
            "WX-EVDEV-FOCUS-002",
            Severity::Error,
            Component::Input,
            format!("Matching is suppressed for the focused application outside its {scope_name}"),
            ["The focused application does not match the configured capture scope."],
            [if raw_capture_scope {
                "Run `wayexpand debug --focused-app-id --json` to inspect the app ID. If you want raw keyboard capture in this app, add its verified ID to `[settings].raw_capture_apps`; otherwise use IBus or Quick Picker copy-and-paste."
            } else {
                "Run `wayexpand debug --focused-app-id --json` to inspect the scope decision; add only a verified exact application ID or executable path, then retest."
            }],
        )),
        _ if daemon
            .get("window_tracker_identity_source")
            .and_then(serde_json::Value::as_str)
            == Some("process-executable-unavailable") =>
        {
            Some(finding(
                "WX-EVDEV-FOCUS-003",
                Severity::Error,
                Component::Input,
                format!("The focused window cannot be authorized for the {scope_name}"),
                ["KWin provided a window process ID, but WayExpand could not verify its executable identity."],
                ["Run `wayexpand debug --focused-app-id --json` to confirm the host limitation. Do not weaken process permissions or replace exact scope with a title or wildcard; use an application-ID-capable route or manual paste, then retest."],
            ))
        }
        _ => Some(finding(
            "WX-EVDEV-FOCUS-001",
            Severity::Error,
            Component::Input,
            format!("Matching is suppressed because identity for the focused app is unknown in its {scope_name}"),
            ["The daemon cannot confirm that the focused window is in the configured application scope."],
            ["Focus the intended terminal and run `wayexpand debug --focused-app-id --json`. Keep terminal-only capture enabled; do not use a title or wildcard to bypass an unknown identity."],
        )),
    }
}

/// The compositor keeps withdrawing the input method, which on wlroots
/// compositors means another input method holds the seat. Omarchy, for
/// example, sets up Fcitx5 on Hyprland.
fn input_method_taken_finding(
    daemon: &serde_json::Value,
    fcitx5_running: Option<bool>,
) -> Option<DiagnosticFinding> {
    let field = |key: &str| daemon.get(key).and_then(serde_json::Value::as_str);
    if field("source") != Some("input-method")
        || field("input_last_disconnect_reason") != Some("input_method_unavailable")
        || field("input_connection_state") == Some("connected")
    {
        return None;
    }
    let mut evidence = vec![
        "The compositor sent input-method `unavailable`; the daemon keeps retrying.".to_owned(),
    ];
    let mut actions = Vec::new();
    if fcitx5_running == Some(true) {
        evidence.push("Fcitx5 is running in this session.".to_owned());
        actions.push("If you do not need Fcitx5, stop it and remove it from your session autostart, then restart wayexpand.service.".to_owned());
    } else {
        actions.push("Find and stop the other input method (Fcitx5, IBus, or an on-screen keyboard), then restart wayexpand.service.".to_owned());
    }
    actions.push("To keep the other input method, switch WayExpand to the evdev route: `wayexpand setup --mode maximum` (read docs/BACKENDS_SENSITIVE_FIELDS.md first).".to_owned());
    Some(finding(
        "WX-IM-TAKEN-001",
        Severity::Error,
        Component::Input,
        "Another input method holds the compositor's input-method interface, so WayExpand cannot read typing",
        evidence,
        actions,
    ))
}

fn compositor_focus_finding(daemon: &serde_json::Value) -> Option<DiagnosticFinding> {
    match daemon
        .get("window_tracker_identity_source")
        .and_then(serde_json::Value::as_str)
    {
        Some("layer-may-own-keyboard-focus") => Some(finding(
            "WX-HYPRLAND-LAYER-001",
            Severity::Warning,
            Component::Input,
            "Hyprland is withholding application identity while a layer surface may receive keyboard focus",
            ["This Hyprland version or configuration cannot distinguish interactive layers from ordinary panels."],
            ["Close the launcher, panel popup, or overlay and retry. If matching remains suppressed, use Quick Picker copy and paste or run `wayexpand debug --details` for the route assessment."],
        )),
        Some("toplevel-may-not-own-keyboard-focus") => Some(finding(
            "WX-COSMIC-TARGET-001",
            Severity::Warning,
            Component::Input,
            "COSMIC cannot confirm that the active application window owns keyboard focus",
            ["The compositor does not expose focused-surface identity; app-scoped snippets are disabled on this route."],
            ["Use an unscoped snippet only when appropriate, or select the scoped snippet in Quick Picker and copy it for manual paste."],
        )),
        _ => None,
    }
}

pub(crate) fn collect(trigger: Option<&str>) -> serde_json::Value {
    use crate::commands::install;
    let checks = install::checks();
    let config_path = wayexpand_core::default_config_path();
    let config_result = crate::doctor::served_config(&config_path);
    let (config_valid, expansion_count, enabled_count, config_reason) = match config_result {
        Ok(config) => {
            let count = config.expansion.len();
            let enabled = config
                .expansion
                .iter()
                .filter(|expansion| expansion.is_keyboard_matchable())
                .count();
            (true, count, enabled, None)
        }
        Err(error) => (false, 0, 0, Some(error)),
    };
    let policy = crate::doctor::policy::load_policy().ok();
    let capabilities = wayexpand_backend_selection::probe_capabilities();
    let recommendation = policy.as_ref().map(|policy| {
        crate::setup::recommended_setup_backend_with_ibus(
            &capabilities,
            wayexpand_backend_ibus::readiness(),
            policy,
        )
    });
    let ibus = wayexpand_backend_ibus::chain::diagnose();
    let ibus_readiness = ibus.readiness();
    let daemon = crate::doctor::status::read_daemon_status()
        .and_then(|response| crate::doctor::status::status_as_json(&response))
        .ok();
    let trigger_explanation = trigger.and_then(|typed| {
        if typed.is_empty() || typed.chars().any(char::is_control) {
            return None;
        }
        let config = crate::errors::load_effective_config(&config_path).ok()?;
        let policy = policy.as_ref()?;
        let mut engine = wayexpand_core::ExpansionEngine::new(config).ok()?;
        engine.apply_administrator_policy(policy).ok()?;
        let backend = daemon
            .as_ref()
            .and_then(|status| status.get("backend"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        serde_json::to_value(engine.explain_diagnostic(typed, backend)).ok()
    });
    let services = crate::services::ServiceInventory::probe();

    let mut findings = Vec::new();
    if let Some(finding) = daemon.as_ref().and_then(compositor_focus_finding) {
        findings.push(finding);
    }
    if let Some(finding) = daemon.as_ref().and_then(|daemon| {
        input_method_taken_finding(daemon, {
            use wayexpand_backend_libei::Fcitx5BridgeProbe as Probe;
            match wayexpand_backend_libei::probe_fcitx5_bridge() {
                Probe::SessionBusUnavailable => None,
                Probe::FcitxNotRunning => Some(false),
                Probe::BridgeMissing | Probe::Bridge { .. } => Some(true),
            }
        })
    }) {
        findings.push(finding);
    }
    if let Some(finding) = wayfire_input_method_finding(
        &capabilities,
        // Without a Wayland connection (for example over SSH) the probe
        // proves nothing.
        std::env::var_os("WAYLAND_DISPLAY").is_some_and(|value| !value.is_empty()),
    ) {
        findings.push(finding);
    }
    if capabilities.compositor == wayexpand_backend_selection::Compositor::Wayfire {
        // Wayfire exports the path of the configuration it loaded.
        let config = std::env::var_os("WAYFIRE_CONFIG_FILE")
            .filter(|path| !path.is_empty())
            .and_then(|path| std::fs::read_to_string(path).ok());
        if let Some(finding) = config.as_deref().and_then(wayfire_layer_focus_finding) {
            findings.push(finding);
        }
    }
    if let Some(finding) = ipc_window_tracker_environment_finding(
        capabilities.compositor,
        crate::setup_ibus::command_output("systemctl", &["--user", "show-environment"]).as_deref(),
    ) {
        findings.push(finding);
    }
    for check in &checks {
        if check.status == "fail" && check.component != "configuration" {
            let (id, component) = match check.component {
                "control_service" | "input_method_service" => {
                    ("WX-SERVICE-001", Component::Service)
                }
                "configuration" => ("WX-CONFIG-001", Component::Configuration),
                _ => ("WX-INSTALL-001", Component::Installation),
            };
            let action = if component == Component::Service {
                "wayexpand repair --check; reinstall if the service unit is absent"
            } else {
                "wayexpand install-check"
            };
            findings.push(finding(
                id,
                Severity::Error,
                component,
                format!(
                    "Required {} component is missing or not ready",
                    check.component
                ),
                [check.path.clone()],
                [action],
            ));
        }
    }
    if !config_valid {
        findings.push(finding(
            "WX-CONFIG-001",
            Severity::Error,
            Component::Configuration,
            "Configuration could not be loaded",
            [config_reason.unwrap_or_else(|| "configuration unavailable".into())],
            ["Run `wayexpand validate` and correct the reported configuration issue."],
        ));
    } else if enabled_count == 0 {
        findings.push(finding(
            "WX-CONFIG-002",
            Severity::Warning,
            Component::Configuration,
            "No enabled expansions are loaded",
            [format!(
                "{expansion_count} total expansion(s); zero enabled"
            )],
            ["Enable an expansion with `wayexpand set-enabled <trigger> on`."],
        ));
    }
    let plasma_environment = ibus
        .check("toolkit-environment")
        .filter(|check| check.state != wayexpand_backend_ibus::chain::IbusCheckState::Pass)
        .or_else(|| {
            ibus.check("desktop-shell-environment")
                .filter(|check| check.state != wayexpand_backend_ibus::chain::IbusCheckState::Pass)
        });
    let plasma_environment_blocked = plasma_environment.is_some();
    let ibus_input_path_blocked = !ibus_readiness.ibus_running
        || ibus.check("desktop").is_some_and(|check| {
            check.state == wayexpand_backend_ibus::chain::IbusCheckState::Fail
                && matches!(
                    check.problem_id,
                    Some("WX-KWIN-IBUS-001" | "WX-KWIN-IBUS-002")
                )
        });
    if let Some(check) = plasma_environment {
        findings.push(finding(
            "WX-IBUS-TOOLKIT-001",
            Severity::Warning,
            Component::Ibus,
            "Legacy GTK/Qt environment overrides conflict with Plasma's native IBus Wayland route",
            [check.detail.clone()],
            [check.fix.as_deref().unwrap_or(
                "Remove GTK_IM_MODULE and QT_IM_MODULE from Plasma login files, log out and back in, then rerun `wayexpand ibus status`.",
            )],
        ));
    }
    if let Some(check) = ibus.check("desktop") {
        if let Some(bridge_finding) = kwin_bridge_finding(check) {
            findings.push(bridge_finding);
        }
    }
    if let Some(check) = ibus
        .check("config-generation")
        .filter(|check| check.state == wayexpand_backend_ibus::chain::IbusCheckState::Fail)
    {
        findings.push(finding(
            "WX-IBUS-RELOAD-001",
            Severity::Error,
            Component::Ibus,
            "IBus contexts are not using the latest configuration generation",
            [check.detail.clone()],
            [check.fix.as_deref().unwrap_or(
                "Restart the WayExpand IBus engine from the desktop input-source controls, then rerun `wayexpand ibus status`.",
            )],
        ));
    }
    if !ibus_readiness.ibus_running {
        if let Some(check) = ibus.check("daemon") {
            if check.state == wayexpand_backend_ibus::chain::IbusCheckState::Fail {
                findings.push(finding(
                    "WX-IBUS-004",
                    Severity::Error,
                    Component::Ibus,
                    "The IBus daemon is not responding; browser and other IBus clients cannot reach WayExpand",
                    [check.detail.clone()],
                    [check.fix.as_deref().unwrap_or(
                        "Restore the desktop-managed IBus session, then run `wayexpand ibus status --json` and confirm the daemon check passes.",
                    )],
                ));
            }
        }
    }
    if !ibus_readiness.registered {
        findings.push(finding(
            "WX-IBUS-001",
            Severity::Warning,
            Component::Ibus,
            "IBus does not report the WayExpand engine as registered",
            [format!(
                "component installed: {}",
                ibus_readiness.component_installed
            )],
            ["Run `wayexpand setup --backend ibus`, then `wayexpand ibus status`."],
        ));
    } else if !ibus_readiness.selected {
        findings.push(finding(
            "WX-IBUS-002",
            Severity::Info,
            Component::Ibus,
            "The WayExpand IBus engine is registered but not selected",
            [format!("IBus running: {}", ibus_readiness.ibus_running)],
            ["Select WayExpand from the desktop input-method menu, then run `wayexpand ibus status`."],
        ));
    } else if !ibus_readiness.text_received
        && !plasma_environment_blocked
        && !ibus_input_path_blocked
    {
        findings.push(finding(
            "WX-IBUS-003",
            Severity::Warning,
            Component::Ibus,
            "The selected IBus engine has not reported text from a focused field",
            [format!("engine running: {}; text observed: {}", ibus_readiness.engine_running, ibus_readiness.text_received)],
            ["Focus a supported text editor and type harmless text, then run `wayexpand debug --live`."],
        ));
    } else if !ibus_readiness.replacement_context_received
        && !plasma_environment_blocked
        && !ibus_input_path_blocked
    {
        findings.push(ibus_field_cannot_replace_finding());
    }
    // WX-1229D-11: with IBus as the route, the IBus engine expands, so its
    // own refusals are the route's faults even though the control service
    // (which captures nothing) is healthy.
    findings.extend(ibus_route_findings(&ibus, ibus_readiness.selected));
    if let Some(daemon) = &daemon {
        if let Some(scope_finding) = focused_scope_finding(daemon) {
            findings.push(scope_finding);
        }
        let route_state = daemon.get("state").and_then(serde_json::Value::as_str);
        if matches!(route_state, Some("permission_required" | "portal_revoked")) {
            findings.push(finding(
                "WX-PORTAL-001",
                Severity::Warning,
                Component::Portal,
                if route_state == Some("portal_revoked") {
                    "Desktop input-emulation authorization was revoked"
                } else {
                    "Desktop input-emulation authorization is required"
                },
                [format!("route state: {}", route_state.unwrap_or("unknown"))],
                ["Review the expected desktop portal prompt; run `wayexpand backend test --injection` to request a harmless test session."],
            ));
        }
        // On the IBus route the running daemon is the control companion:
        // it captures no typing by design (the IBus engine expands), so its
        // "matching unavailable" is not a fault. The IBus checks above
        // report the expansion route instead.
        let ibus_companion = crate::doctor::status::is_ibus_control_companion(daemon);
        if daemon_cannot_match(daemon, ibus_companion) {
            findings.push(finding(
                "WX-INPUT-001",
                Severity::Error,
                Component::Input,
                "The active capture route cannot currently match text",
                [daemon.get("matching_unavailable_reason").and_then(serde_json::Value::as_str).unwrap_or("route reports matching unavailable")],
                ["Run `wayexpand explain-backend` and inspect the active route's layout and capture requirements."],
            ));
        }
        if !crate::doctor::status::daemon_build_matches(
            daemon
                .get("daemon_commit")
                .and_then(serde_json::Value::as_str),
            daemon
                .get("daemon_version")
                .and_then(serde_json::Value::as_str),
        ) {
            findings.push(finding(
                "WX-VERSION-001",
                Severity::Warning,
                Component::Version,
                "The running daemon and CLI build identities differ or cannot be verified",
                ["CLI and daemon build identities differ, or an older daemon cannot report an exact source-tree version"],
                ["Run `wayexpand upgrade --check`, then `wayexpand upgrade --apply`."],
            ));
        }
        if daemon
            .get("output_health")
            .and_then(serde_json::Value::as_str)
            == Some("stalled")
            || daemon
                .get("inject_insertion_mode")
                .and_then(serde_json::Value::as_str)
                == Some("unavailable")
        {
            findings.push(finding(
                "WX-OUTPUT-001",
                Severity::Error,
                Component::Output,
                "The output route is unavailable or stalled",
                [format!("output health: {}; insertion mode: {}", daemon.get("output_health").and_then(serde_json::Value::as_str).unwrap_or("unknown"), daemon.get("inject_insertion_mode").and_then(serde_json::Value::as_str).unwrap_or("unknown"))],
                ["Run `wayexpand doctor --json` and inspect the route-specific output recovery guidance."],
            ));
        }
        if daemon
            .get("output_uncertain_total")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
            > 0
        {
            findings.push(finding(
                "WX-OUTPUT-002",
                Severity::Warning,
                Component::Output,
                "One or more output transactions have an uncertain or partial result",
                [format!("{} uncertain transaction(s)", daemon["output_uncertain_total"])],
                ["Inspect `wayexpand status` and the target application before retrying any insertion."],
            ));
        }
    } else {
        let installed = crate::services::UserService::ALL
            .into_iter()
            .any(|service| services.state(service).installed);
        findings.push(finding(
            if installed { "WX-SERVICE-002" } else { "WX-INPUT-001" },
            Severity::Warning,
            if installed { Component::Service } else { Component::Input },
            if installed { "No WayExpand daemon responded; an installed service may be stopped" } else { "No input daemon is responding" },
            ["The local control socket did not return a status snapshot"],
            [if installed { "Run `wayexpand status`, then `wayexpand setup --apply` or restart the selected user service." } else { "Run `wayexpand setup --check`, then configure a supported route." }],
        ));
    }
    if recommendation
        .as_ref()
        .is_some_and(|route| route.backend == "unavailable")
    {
        findings.push(finding(
            "WX-INPUT-002",
            Severity::Warning,
            Component::Input,
            "No safe automatic input route is available in this session",
            [recommendation.as_ref().map(|route| route.detail.clone()).unwrap_or_default()],
            ["Review `wayexpand explain-backend`; do not enable global evdev capture unless its privacy tradeoff is acceptable."],
        ));
    }
    if findings.is_empty() {
        findings.push(finding(
            "WX-DEBUG-000",
            Severity::Info,
            Component::Input,
            "No current configuration or runtime failures were detected",
            ["This report does not prove correct insertion in a target application."],
            ["Test a harmless expansion in the application you intend to use."],
        ));
    }

    let ready = findings
        .iter()
        .all(|item| !matches!(item.severity, Severity::Error));
    let recommendation = recommendation.map(|route| {
        serde_json::json!({
            "backend":route.backend,"label":route.label,"reason":route.detail
        })
    });
    let output = daemon.as_ref().map(|status| {
        serde_json::json!({
            "route_available":status.get("route_available"),
            "insertion_mode":status.get("inject_insertion_mode"),
            "latency_p95_us":status.get("injection_latency_p95_us"),
            "latency_p99_us":status.get("injection_latency_p99_us"),
            "uncertain_transactions":status.get("output_uncertain_total"),
            "partial_writes":status.get("partial_write_total"),
            "tested_in_target_application":false
        })
    });
    serde_json::json!({
        "schema":1,
        "version":{"version":crate::build_info::VERSION,"commit":crate::build_info::COMMIT},
        "desktop":{"session":crate::doctor::backends::session_description(),"recommendation":recommendation},
        "configuration":{"valid":config_valid,"expansions":expansion_count,"enabled_expansions":enabled_count},
        "installation":checks,
        "input":{"daemon":daemon,"ibus":ibus.readiness()},
        "output":output,
        "services":crate::services::UserService::ALL.into_iter().map(|service| {
            let state=services.state(service);
            serde_json::json!({"unit":service.unit(),"installed":state.installed,"enabled":state.enabled,"active":state.active,"failed":state.failed})
        }).collect::<Vec<_>>(),
        "action_broker_resources":crate::services::broker_resource_headroom(),
        "daemon_resources":crate::services::daemon_resource_headroom(),
        "output_tested":false,
        "trigger_explanation":trigger_explanation,
        "ready":ready,
        "findings":findings,
        "privacy":{"raw_input_logged":false,"captured_trigger_logged":false,"replacement_logged":false,"clipboard_logged":false,"explicit_trigger_argument_included":trigger.is_some()}
    })
}

/// The startup line that gives the systemd user manager a compositor's session
/// variables at every login, for desktops whose sessions do not export them.
pub(crate) fn persistent_environment_line(
    compositor: wayexpand_backend_selection::Compositor,
) -> Option<&'static str> {
    use wayexpand_backend_selection::Compositor;
    Some(match compositor {
        Compositor::Sway => {
            "exec systemctl --user import-environment SWAYSOCK WAYLAND_DISPLAY XDG_CURRENT_DESKTOP"
        }
        Compositor::Hyprland => {
            "exec-once = systemctl --user import-environment HYPRLAND_INSTANCE_SIGNATURE WAYLAND_DISPLAY XDG_CURRENT_DESKTOP"
        }
        Compositor::Niri => {
            "spawn-sh-at-startup \"systemctl --user import-environment NIRI_SOCKET WAYLAND_DISPLAY XDG_CURRENT_DESKTOP\""
        }
        Compositor::Labwc => {
            "systemctl --user import-environment LABWC_PID WAYLAND_DISPLAY XDG_CURRENT_DESKTOP (in ~/.config/labwc/autostart)"
        }
        Compositor::Wayfire => {
            "under [autostart] in wayfire.ini: env = systemctl --user import-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP"
        }
        _ => return None,
    })
}

/// Sway, Hyprland and niri focus tracking reads the compositor's IPC socket,
/// and the service recognizes labwc by its PID or desktop name and Wayfire by
/// its desktop name; the WayExpand user service finds these only through
/// variables the session must export to systemd. A missing variable silently turns every `app_filter`
/// snippet off (they fail closed), so say so.
fn ipc_window_tracker_environment_finding(
    compositor: wayexpand_backend_selection::Compositor,
    manager_environment: Option<&str>,
) -> Option<DiagnosticFinding> {
    use wayexpand_backend_selection::Compositor;
    let (variable, desktop, config_line) = match compositor {
        Compositor::Sway => (
            "SWAYSOCK",
            "Sway",
            "exec systemctl --user import-environment SWAYSOCK WAYLAND_DISPLAY XDG_CURRENT_DESKTOP",
        ),
        Compositor::Hyprland => (
            "HYPRLAND_INSTANCE_SIGNATURE",
            "Hyprland",
            "exec-once = systemctl --user import-environment HYPRLAND_INSTANCE_SIGNATURE WAYLAND_DISPLAY XDG_CURRENT_DESKTOP",
        ),
        // niri-session exports this itself; the line is for other launchers.
        Compositor::Niri => (
            "NIRI_SOCKET",
            "niri",
            "spawn-sh-at-startup \"systemctl --user import-environment NIRI_SOCKET WAYLAND_DISPLAY XDG_CURRENT_DESKTOP\"",
        ),
        // labwc exports this on a DRM session; the line is for nested or
        // unusual launches. The tracker itself needs only WAYLAND_DISPLAY,
        // but the service picks it by desktop.
        Compositor::Labwc => (
            "LABWC_PID",
            "labwc",
            "systemctl --user import-environment LABWC_PID WAYLAND_DISPLAY XDG_CURRENT_DESKTOP (in ~/.config/labwc/autostart)",
        ),
        // Wayfire exports nothing to systemd itself.
        Compositor::Wayfire => (
            "XDG_CURRENT_DESKTOP",
            "Wayfire",
            "under [autostart] in wayfire.ini: env = systemctl --user import-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP",
        ),
        _ => return None,
    };
    // Unknown (no systemd user manager answer) is not evidence of a problem.
    let environment = manager_environment?;
    // The same parser the service uses to recognize its desktop.
    let exported_desktop = environment
        .lines()
        .find_map(|line| line.strip_prefix("XDG_CURRENT_DESKTOP="))
        .and_then(wayexpand_core::DesktopName::parse);
    match compositor {
        Compositor::Labwc if exported_desktop == Some(wayexpand_core::DesktopName::Labwc) => {
            return None
        }
        // Present but naming another desktop is still a problem here.
        Compositor::Wayfire if exported_desktop == Some(wayexpand_core::DesktopName::Wayfire) => {
            return None
        }
        Compositor::Wayfire => {}
        _ => {}
    }
    let wayfire_without_name = compositor == Compositor::Wayfire;
    let prefix = format!("{variable}=");
    if !wayfire_without_name
        && environment
            .lines()
            .any(|line| line.len() > prefix.len() && line.starts_with(&prefix))
    {
        return None;
    }
    Some(finding(
        "WX-WINDOW-ENV-001",
        Severity::Warning,
        Component::Service,
        format!(
            "The WayExpand service cannot see {variable}, so it cannot follow the focused {desktop} window and app-filtered snippets never expand"
        ),
        [format!("{variable} is missing from `systemctl --user show-environment`")],
        [
            format!("Add this line to your {desktop} config and log in again: {config_line}"),
            "Then run `systemctl --user restart wayexpand`.".to_owned(),
        ],
    ))
}

/// Wayfire ships input-method-v2 turned off, which leaves setup without its
/// recommended route; the cause is one configuration option.
fn wayfire_input_method_finding(
    capabilities: &wayexpand_backend_selection::Capabilities,
    wayland: bool,
) -> Option<DiagnosticFinding> {
    if capabilities.compositor != wayexpand_backend_selection::Compositor::Wayfire
        || !wayland
        || capabilities.has_input_method_v2
    {
        return None;
    }
    Some(finding(
        "WX-WAYFIRE-IM-001",
        Severity::Warning,
        Component::Service,
        "Wayfire has input-method-v2 turned off, so WayExpand's recommended route is unavailable",
        ["zwp_input_method_manager_v2 is not offered by the compositor".to_owned()],
        [
            "Run `wayexpand setup` in a terminal to add `enable_input_method_v2 = true` under [workarounds] in wayfire.ini, or add it yourself, then restart Wayfire.".to_owned(),
            "Then run `wayexpand setup` again.".to_owned(),
        ],
    ))
}

/// Wayfire keeps the last window activated while a launcher or other
/// layer-shell surface has keyboard focus unless
/// `workarounds/keep_last_toplevel_activated` is off. While it is on, the
/// window tracker cannot see focus leave the window, so `app_filter` cannot
/// fail closed under a launcher.
fn wayfire_layer_focus_finding(config: &str) -> Option<DiagnosticFinding> {
    let mut section = "";
    let mut keep_last_activated = true;
    for line in config.lines() {
        let line = line.trim();
        if let Some(name) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            section = name.trim();
        } else if section == "workarounds" {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim() == "keep_last_toplevel_activated" {
                    keep_last_activated = !value.trim().eq_ignore_ascii_case("false");
                }
            }
        }
    }
    keep_last_activated.then(|| {
        finding(
            "WX-WAYFIRE-FOCUS-001",
            Severity::Warning,
            Component::Service,
            "Wayfire keeps the last window activated while a launcher has keyboard focus, so app-filtered snippets for that window can expand in the launcher",
            ["workarounds/keep_last_toplevel_activated is not false in the loaded wayfire.ini".to_owned()],
            ["Add `keep_last_toplevel_activated = false` under [workarounds] in wayfire.ini; Wayfire applies it without a restart.".to_owned()],
        )
    })
}

fn kwin_bridge_finding(
    check: &wayexpand_backend_ibus::chain::IbusCheck,
) -> Option<DiagnosticFinding> {
    let id = check.problem_id?;
    let (summary, fallback) = match id {
        "WX-KWIN-IBUS-001" => (
            "KWin's IBus Wayland bridge is unavailable",
            "Run `wayexpand setup --apply --backend ibus`, which selects IBus Wayland in Plasma's Virtual Keyboard settings without logging out, then run `wayexpand ibus status --json`.",
        ),
        "WX-KWIN-IBUS-002" => (
            "KWin's IBus Wayland helper recently crashed",
            "Install the latest IBus package supported by your distribution, log out and back in, then rerun `wayexpand ibus status --json`. If the crash recurs, report its backtrace and exact package version to your distribution or IBus maintainers.",
        ),
        _ => return None,
    };
    Some(finding(
        id,
        Severity::Error,
        Component::Ibus,
        summary,
        [check.detail.clone()],
        [check.fix.as_deref().unwrap_or(fallback)],
    ))
}

fn concise_summary(report: &serde_json::Value) -> String {
    let mut output = String::new();
    let config_valid = report["configuration"]["valid"].as_bool() == Some(true);
    let route_available = report["input"]["daemon"]["route_available"].as_bool() == Some(true);
    let insertion_mode = report["output"]["insertion_mode"]
        .as_str()
        .unwrap_or("not available");
    let findings = report["findings"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if let Some(explanation) = report
        .get("trigger_explanation")
        .filter(|value| !value.is_null())
    {
        let checks = explanation["checks"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if let Some(failed) = checks.iter().find(|check| check["status"] == "fail") {
            output.push_str(&format!(
                "Trigger preview: blocked at {}\n",
                failed["name"].as_str().unwrap_or("a matching check")
            ));
            if let Some(detail) = failed["detail"].as_str() {
                output.push_str(detail);
                output.push('\n');
            }
        } else {
            output.push_str("Trigger preview: match checks passed; see the readiness finding before relying on insertion.\n");
        }
    }
    // Runtime readings from a mismatched or unverified daemon may be stale.
    // Resolve that installation identity problem before interpreting backend
    // findings gathered from it, even though the identity finding is a
    // warning rather than an error.
    let primary = findings
        .iter()
        .find(|finding| finding["id"] == "WX-VERSION-001")
        .or_else(|| {
            findings
                .iter()
                .find(|finding| finding["severity"] == "error")
        })
        .or_else(|| findings.first());
    if let Some(primary) = primary {
        let heading = if primary["id"] == "WX-VERSION-001" || primary["severity"] == "error" {
            "WayExpand needs attention"
        } else if primary["severity"] == "warning" {
            "WayExpand has one thing to check"
        } else {
            "WayExpand status"
        };
        output.push_str(heading);
        output.push('\n');
        output.push_str(
            primary["summary"]
                .as_str()
                .unwrap_or("A setup check needs attention."),
        );
        output.push('\n');
        if let Some(action) = primary["suggested_actions"]
            .as_array()
            .and_then(|actions| actions.first())
            .and_then(serde_json::Value::as_str)
        {
            output.push_str(&format!("Next: {action}\n"));
        }
    } else if !config_valid {
        output.push_str("WayExpand needs attention: configuration is invalid.\n");
        output.push_str(
            "Next: run `wayexpand validate` and follow the reported configuration error.\n",
        );
    } else if !route_available || insertion_mode == "not available" {
        output.push_str("WayExpand is configured, but the live route is not ready.\n");
        output.push_str("Next: run `wayexpand setup --check` for the exact missing step.\n");
    } else {
        output
            .push_str("WayExpand is ready for a real-app test; insertion has not been verified.\n");
        output.push_str("Next: run `wayexpand debug --test` in a disposable text field and confirm the result.\n");
    }
    output.push_str("For the complete report, run `wayexpand debug --details` (or `--json`).\n");
    output
}

pub(crate) fn print(report: &serde_json::Value, json: bool, details: bool) -> anyhow::Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(report)?);
        return Ok(());
    }
    if !details {
        print!("{}", concise_summary(report));
        return Ok(());
    }
    println!("WayExpand Debug Report\n───────────────────────────────────────────────");
    println!(
        "Version:       {} ({})",
        report["version"]["version"].as_str().unwrap_or("unknown"),
        report["version"]["commit"].as_str().unwrap_or("unknown")
    );
    println!(
        "Desktop:       {}",
        report["desktop"]["session"].as_str().unwrap_or("unknown")
    );
    println!(
        "Configuration: {}, {} enabled of {}",
        if report["configuration"]["valid"] == true {
            "valid"
        } else {
            "invalid"
        },
        report["configuration"]["enabled_expansions"]
            .as_u64()
            .unwrap_or(0),
        report["configuration"]["expansions"].as_u64().unwrap_or(0)
    );
    println!("\nINSTALLATION");
    for check in report["installation"].as_array().into_iter().flatten() {
        let (marker, state) = match check["status"].as_str().unwrap_or("unknown") {
            "pass" => ("✓", ""),
            "fail" => ("✗", ""),
            "optional" => ("·", " (not required)"),
            status => (
                "?",
                if status == "unknown" {
                    " (unknown)"
                } else {
                    ""
                },
            ),
        };
        println!(
            "  {marker} {}{state}",
            check["component"].as_str().unwrap_or("component")
        );
    }
    println!("\nINPUT");
    println!(
        "  Daemon: {}",
        report["input"]["daemon"]["state"]
            .as_str()
            .unwrap_or("not responding")
    );
    println!(
        "  IBus selected: {}",
        report["input"]["ibus"]["selected"]
            .as_bool()
            .unwrap_or(false)
    );
    println!("\nOUTPUT");
    println!(
        "  Insertion mode: {}",
        report["output"]["insertion_mode"]
            .as_str()
            .unwrap_or("not available")
    );
    println!("  Integration test: not performed; output acceptance in a target application is unverified\n");
    if let Some(explanation) = report.get("trigger_explanation").filter(|v| !v.is_null()) {
        println!("TRIGGER MATCH PREVIEW");
        println!(
            "  Would expand: {}",
            explanation["checks"]
                .as_array()
                .is_some_and(|checks| checks.iter().all(|check| check["status"] != "fail"))
        );
        for check in explanation["checks"].as_array().into_iter().flatten() {
            println!(
                "  {} {}: {}",
                if check["status"] == "pass" {
                    "✓"
                } else if check["status"] == "fail" {
                    "✗"
                } else {
                    "·"
                },
                check["name"].as_str().unwrap_or("check"),
                check["detail"].as_str().unwrap_or("")
            );
        }
    }
    for finding in report["findings"].as_array().into_iter().flatten() {
        let severity = finding["severity"]
            .as_str()
            .unwrap_or("info")
            .to_uppercase();
        println!(
            "[{severity}] {} — {}",
            finding["id"].as_str().unwrap_or("WX-UNKNOWN"),
            finding["summary"].as_str().unwrap_or("diagnostic finding")
        );
        for action in finding["suggested_actions"]
            .as_array()
            .into_iter()
            .flatten()
        {
            println!("  Next: {}", action.as_str().unwrap_or(""));
        }
    }
    println!(
        "\nCaptured sensitive input, trigger text, replacements, and clipboard contents are never printed. An explicitly supplied --trigger is analyzed without rendering its replacement."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        compositor_focus_finding, concise_summary, focused_scope_finding,
        ibus_field_cannot_replace_finding, ipc_window_tracker_environment_finding,
        kwin_bridge_finding, wayfire_input_method_finding, wayfire_layer_focus_finding, Component,
        Severity,
    };
    use wayexpand_backend_ibus::chain::{IbusCheck, IbusCheckState};

    fn check(problem_id: &'static str) -> IbusCheck {
        IbusCheck {
            id: "desktop",
            title: "KWin sends input to IBus",
            state: IbusCheckState::Fail,
            problem_id: Some(problem_id),
            detail: "sanitized bridge diagnostic".into(),
            fix: Some("specific repair and retest".into()),
            remediation: None,
        }
    }

    #[test]
    fn doctor_preserves_kwin_bridge_problem_ids_and_remediation() {
        for id in ["WX-KWIN-IBUS-001", "WX-KWIN-IBUS-002"] {
            let finding = kwin_bridge_finding(&check(id)).unwrap();
            assert_eq!(finding.id, id);
            assert_eq!(finding.severity, Severity::Error);
            assert_eq!(finding.component, Component::Ibus);
            assert_eq!(finding.evidence, ["sanitized bridge diagnostic"]);
            assert_eq!(finding.suggested_actions, ["specific repair and retest"]);
        }
    }

    #[test]
    fn sway_and_hyprland_warn_when_the_service_cannot_find_the_ipc_socket() {
        use wayexpand_backend_selection::Compositor;
        let missing = ipc_window_tracker_environment_finding(
            Compositor::Sway,
            Some("WAYLAND_DISPLAY=wayland-1\nSWAYSOCK=\n"),
        )
        .expect("an empty SWAYSOCK is missing");
        assert_eq!(missing.id, "WX-WINDOW-ENV-001");
        assert!(missing.suggested_actions[0].contains("import-environment SWAYSOCK"));
        assert!(ipc_window_tracker_environment_finding(
            Compositor::Sway,
            Some("SWAYSOCK=/run/user/1000/sway-ipc.1000.42.sock\n"),
        )
        .is_none());
        let hyprland =
            ipc_window_tracker_environment_finding(Compositor::Hyprland, Some("PATH=/usr/bin\n"))
                .expect("Hyprland without its signature");
        assert!(hyprland.suggested_actions[0].contains("HYPRLAND_INSTANCE_SIGNATURE"));
        assert!(ipc_window_tracker_environment_finding(Compositor::Hyprland, None).is_none());
        let niri =
            ipc_window_tracker_environment_finding(Compositor::Niri, Some("PATH=/usr/bin\n"))
                .expect("niri without its socket");
        assert!(niri.suggested_actions[0].contains("NIRI_SOCKET"));
        let labwc = ipc_window_tracker_environment_finding(
            Compositor::Labwc,
            Some("XDG_CURRENT_DESKTOP=LXQt\n"),
        )
        .expect("labwc without its PID");
        assert!(labwc.suggested_actions[0].contains("LABWC_PID"));
        assert!(ipc_window_tracker_environment_finding(
            Compositor::Labwc,
            Some("XDG_CURRENT_DESKTOP=labwc:wlroots\n"),
        )
        .is_none());
        let wayfire = ipc_window_tracker_environment_finding(
            Compositor::Wayfire,
            Some("XDG_CURRENT_DESKTOP=GNOME\n"),
        )
        .expect("Wayfire under another desktop name");
        assert!(wayfire.suggested_actions[0].contains("[autostart]"));
        assert!(ipc_window_tracker_environment_finding(
            Compositor::Wayfire,
            Some("XDG_CURRENT_DESKTOP=Wayfire:wlroots\n"),
        )
        .is_none());
        assert!(ipc_window_tracker_environment_finding(
            Compositor::Wayfire,
            Some("XDG_CURRENT_DESKTOP=LXDE-pi-wayfire\n"),
        )
        .is_none());
        assert!(
            ipc_window_tracker_environment_finding(
                Compositor::Wayfire,
                Some("XDG_CURRENT_DESKTOP=not-wayfire\n"),
            )
            .is_some(),
            "the service would not recognize this name either"
        );
        assert!(ipc_window_tracker_environment_finding(Compositor::KdePlasma, Some("")).is_none());
    }

    #[test]
    fn a_withdrawn_input_method_names_the_conflict() {
        let daemon = serde_json::json!({
            "source": "input-method",
            "input_last_disconnect_reason": "input_method_unavailable",
            "input_connection_state": "backoff",
        });
        let finding = super::input_method_taken_finding(&daemon, Some(true)).expect("finding");
        assert_eq!(finding.id, "WX-IM-TAKEN-001");
        assert!(finding.evidence.iter().any(|line| line.contains("Fcitx5")));
        assert!(super::input_method_taken_finding(&daemon, None)
            .expect("finding")
            .suggested_actions[0]
            .contains("Find and stop"));
        let mut connected = daemon.clone();
        connected["input_connection_state"] = "connected".into();
        assert!(super::input_method_taken_finding(&connected, Some(true)).is_none());
        let mut lost = daemon.clone();
        lost["input_last_disconnect_reason"] = "transport_lost".into();
        assert!(super::input_method_taken_finding(&lost, Some(true)).is_none());
        let mut evdev = daemon;
        evdev["source"] = "evdev".into();
        assert!(super::input_method_taken_finding(&evdev, Some(true)).is_none());
    }

    #[test]
    fn compositor_focus_limitations_have_specific_findings() {
        for (source, problem, phrase) in [
            (
                "layer-may-own-keyboard-focus",
                "WX-HYPRLAND-LAYER-001",
                "layer surface",
            ),
            (
                "toplevel-may-not-own-keyboard-focus",
                "WX-COSMIC-TARGET-001",
                "cannot confirm",
            ),
        ] {
            let daemon = serde_json::json!({
                "terminal_apps_only": true,
                "window_tracker_identity_source": source,
            });
            let finding = compositor_focus_finding(&daemon)
                .expect("known compositor focus limitation should be visible");
            assert_eq!(finding.id, problem);
            assert!(finding.summary.contains(phrase));
            assert!(focused_scope_finding(&daemon).is_none());
        }
    }

    #[test]
    fn wayfire_layer_focus_finding_reads_only_the_workarounds_option() {
        assert!(
            wayfire_layer_focus_finding("").is_some(),
            "the default is on"
        );
        assert!(wayfire_layer_focus_finding(
            "[core]\nplugins = foreign-toplevel\n[workarounds]\nkeep_last_toplevel_activated = false\n"
        )
        .is_none());
        assert!(wayfire_layer_focus_finding(
            "[workarounds]\nkeep_last_toplevel_activated = true\n"
        )
        .is_some());
        assert!(
            wayfire_layer_focus_finding("[other]\nkeep_last_toplevel_activated = false\n")
                .is_some(),
            "the key counts only in [workarounds]"
        );
    }

    #[test]
    fn wayfire_without_input_method_v2_names_its_option() {
        use wayexpand_backend_selection::{Capabilities, Compositor};
        let mut wayfire = Capabilities {
            compositor: Compositor::Wayfire,
            ..Default::default()
        };
        let finding = wayfire_input_method_finding(&wayfire, true).expect("finding");
        assert!(finding.suggested_actions[0].contains("enable_input_method_v2"));
        assert!(wayfire_input_method_finding(&wayfire, false).is_none());
        wayfire.has_input_method_v2 = true;
        assert!(wayfire_input_method_finding(&wayfire, true).is_none());
        let sway = Capabilities {
            compositor: Compositor::Sway,
            ..Default::default()
        };
        assert!(wayfire_input_method_finding(&sway, true).is_none());
    }

    #[test]
    fn doctor_ignores_unrelated_kwin_check_ids() {
        assert!(kwin_bridge_finding(&check("WX-IBUS-001")).is_none());
    }

    #[test]
    fn concise_debug_prioritizes_an_error_and_gives_one_action() {
        let summary = concise_summary(&serde_json::json!({
            "configuration": {"valid": true},
            "input": {"daemon": {"route_available": true}},
            "output": {"insertion_mode": "clipboard"},
            "findings": [
                {"severity": "warning", "summary": "Low priority", "suggested_actions": ["Ignore"]},
                {"severity": "error", "summary": "The route is blocked", "suggested_actions": ["Run setup"]},
                {"severity": "error", "summary": "Another error", "suggested_actions": ["Other action"]}
            ]
        }));
        assert!(summary.contains("The route is blocked"));
        assert!(summary.contains("Next: Run setup"));
        assert!(!summary.contains("Low priority"));
        assert!(!summary.contains("Other action"));
    }

    #[test]
    fn ibus_field_diagnostic_uses_plain_language_and_a_manual_fallback() {
        let finding = ibus_field_cannot_replace_finding();
        assert!(finding.summary.contains("text field"));
        assert!(!finding.summary.contains("IBus"));
        assert!(!finding.summary.contains("surrounding"));
        assert!(finding.suggested_actions[0].contains("Quick Picker"));
        assert!(!finding.suggested_actions[0].contains("IBus"));
        assert!(!finding.suggested_actions[0].contains("surrounding"));
    }

    #[test]
    fn concise_debug_prioritizes_daemon_version_before_runtime_findings() {
        let summary = concise_summary(&serde_json::json!({
            "configuration": {"valid": true},
            "input": {"daemon": {"route_available": true}},
            "output": {"insertion_mode": "clipboard"},
            "findings": [
                {"id": "WX-IBUS-RELOAD-001", "severity": "error", "summary": "IBus generation is stale", "suggested_actions": ["Restart IBus"]},
                {"id": "WX-VERSION-001", "severity": "warning", "summary": "Daemon and CLI differ", "suggested_actions": ["Update the daemon"]}
            ]
        }));
        assert!(summary.starts_with("WayExpand needs attention\n"));
        assert!(summary.contains("Daemon and CLI differ"));
        assert!(summary.contains("Next: Update the daemon"));
        assert!(!summary.contains("IBus generation is stale"));
    }

    #[test]
    fn concise_debug_never_claims_insertion_from_matching_alone() {
        let summary = concise_summary(&serde_json::json!({
            "configuration": {"valid": true},
            "input": {"daemon": {"route_available": true}},
            "output": {"insertion_mode": "clipboard"},
            "findings": [],
            "trigger_explanation": {"checks": [{"name": "trigger", "status": "pass"}]}
        }));
        assert!(summary.contains("match checks passed"));
        assert!(summary.contains("insertion has not been verified"));
        assert!(summary.contains("debug --test"));
        assert!(!summary.contains("inserted successfully"));
    }

    #[test]
    fn terminal_scope_diagnostics_distinguish_unknown_allowlist_and_host_denial() {
        let unknown = focused_scope_finding(&serde_json::json!({
            "terminal_apps_only": true,
            "capture_app_scope_state": "unknown"
        }))
        .unwrap();
        assert_eq!(unknown.id, "WX-EVDEV-FOCUS-001");
        assert_eq!(unknown.component, Component::Input);
        assert!(unknown
            .suggested_actions
            .iter()
            .any(|action| action.contains("debug --focused-app-id --json")));

        let denied = focused_scope_finding(&serde_json::json!({
            "terminal_apps_only": true,
            "capture_app_scope_state": "unknown",
            "window_tracker_identity_source": "process-executable-unavailable",
            "focused_app_id": "process-executable-exact:/home/user/private-terminal",
            "window_title": "secret production session"
        }))
        .unwrap();
        assert_eq!(denied.id, "WX-EVDEV-FOCUS-003");
        assert!(denied
            .suggested_actions
            .iter()
            .any(|action| action.contains("Do not weaken process permissions")));
        let serialized = serde_json::to_string(&denied).unwrap();
        assert!(!serialized.contains("private-terminal"));
        assert!(!serialized.contains("secret production session"));

        let outside = focused_scope_finding(&serde_json::json!({
            "terminal_apps_only": true,
            "capture_app_scope_state": "outside_allowlist"
        }))
        .unwrap();
        assert_eq!(outside.id, "WX-EVDEV-FOCUS-002");
        assert!(outside.summary.contains("terminal-only scope"));

        let browser_scope = focused_scope_finding(&serde_json::json!({
            "terminal_apps_only": true,
            "raw_capture_fallback_enabled": true,
            "raw_capture_app_count": "16",
            "capture_app_scope_state": "outside_allowlist"
        }))
        .unwrap();
        assert!(browser_scope.summary.contains("configured app scope"));
        assert!(!browser_scope.summary.contains("terminal-only"));
        assert!(browser_scope
            .suggested_actions
            .iter()
            .any(|action| action.contains("settings].raw_capture_apps")));

        let process_name = focused_scope_finding(&serde_json::json!({
            "terminal_apps_only": true,
            "capture_app_scope_state": "outside_allowlist",
            "window_tracker_identity_source": "process-name"
        }))
        .unwrap();
        assert_eq!(process_name.id, "WX-EVDEV-FOCUS-004");
        let serialized = serde_json::to_string(&process_name).unwrap();
        assert!(serialized.contains("mutable process name"));
        assert!(serialized.contains("process_name_exact:<name>"));
        assert!(!serialized.contains("konsole"));

        let compositor = focused_scope_finding(&serde_json::json!({
            "terminal_apps_only": true,
            "capture_app_scope_state": "unknown",
            "window_process_identity_state": "compositor-process-id"
        }))
        .unwrap();
        assert_eq!(compositor.id, "WX-EVDEV-FOCUS-006");
        assert!(compositor
            .suggested_actions
            .iter()
            .any(|action| action.contains("do not allowlist `kwin_wayland`")));
        let serialized = serde_json::to_string(&compositor).unwrap();
        assert!(!serialized.contains("focused-window-pid"));

        assert!(focused_scope_finding(&serde_json::json!({
            "terminal_apps_only": false,
            "capture_app_scope_state": "unknown"
        }))
        .is_none());
        assert!(focused_scope_finding(&serde_json::json!({
            "terminal_apps_only": true,
            "capture_app_scope_state": "allowed"
        }))
        .is_none());
    }
}
