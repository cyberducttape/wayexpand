//! Backend availability, session detection, capture readiness, and automatic selection.

use super::policy::load_policy;
use crate::*;

pub(crate) fn session_description() -> &'static str {
    match env::var("XDG_SESSION_TYPE").ok().as_deref() {
        Some("wayland") if env::var_os("DISPLAY").is_some() => "Wayland (XWayland available)",
        Some("wayland") => "Wayland",
        Some("x11") => "X11",
        _ if env::var_os("WAYLAND_DISPLAY").is_some() => "Wayland",
        _ if env::var_os("DISPLAY").is_some() => "X11 or XWayland",
        _ => "not detected",
    }
}

/// An enabled evdev unit without its consent marker never starts, and
/// systemd records that as a skipped condition rather than a failure.
pub(crate) fn print_evdev_consent_diagnostics() -> bool {
    if !evdev_service_enabled() {
        return true;
    }
    match crate::setup::evdev_consent_marker() {
        Some(marker) if marker.exists() => true,
        marker => {
            println!(
                "{}: evdev service is enabled but inert because its raw-capture consent marker is missing",
                crate::setup::EVDEV_CONSENT_REQUIRED
            );
            let legacy = crate::setup::legacy_evdev_consent_marker()
                .filter(|legacy| Some(legacy) != marker.as_ref() && legacy.exists());
            match (&marker, legacy) {
                // Older installers honored XDG_CONFIG_HOME; the unit never did.
                (Some(marker), Some(legacy)) => println!(
                    "  Your consent is at its old location {}; move it where the service checks: mv {} {}",
                    legacy.display(),
                    legacy.display(),
                    marker.display()
                ),
                (Some(marker), None) => println!(
                    "  After reviewing docs/BACKENDS_SENSITIVE_FIELDS.md, create it with: install -m 0600 /dev/null {}",
                    marker.display()
                ),
                (None, _) => {}
            }
            println!("  Or disable it: systemctl --user disable wayexpand-evdev.service");
            false
        }
    }
}

/// One-line IBus verdict for doctor, naming the first broken link and its
/// fix; `wayexpand ibus status` prints every check.
fn print_ibus_route_summary(policy_allowed: bool) -> bool {
    let report = wayexpand_backend_ibus::chain::diagnose();
    if !report.installed_anywhere() {
        println!("IBus WayExpand engine: not installed (install the IBus component to use it)");
        return true;
    }
    if !policy_allowed {
        println!("IBus WayExpand engine: installed but disallowed by organization policy");
        return true;
    }
    let status = super::status::read_daemon_status()
        .ok()
        .and_then(|response| super::status::status_as_json(&response).ok());
    let overlap = crate::commands::ibus::RouteOverlap::from_status(status.as_ref());
    let route = crate::commands::ibus::report_json(&report, &overlap);
    if route["ready"].as_bool() == Some(true) {
        println!(
            "IBus route: ready (sensitive-field aware, verified non-atomic replacement); check an app with `wayexpand ibus watch`"
        );
        return true;
    } else if route["checks"].as_array().is_some_and(|checks| {
        checks
            .iter()
            .any(|check| check["id"] == "selected" && check["state"] == "pass")
    }) && !super::json::selected_ibus_has_problem(&route)
    {
        // `ready` also needs independently confirmed insertion, which IBus
        // cannot provide. A selected route without a route problem works.
        println!(
            "IBus route: working (selected, no route problem found; replacement in each application is not verified); check an app with `wayexpand ibus watch`"
        );
        return true;
    } else {
        // A live-shell toolkit environment warning is the actionable cause
        // when IBus itself is selected but GTK/Qt apps are not sending input.
        // Prefer it over downstream "no field input yet" evidence.
        let first_issue = primary_ibus_issue(&report);
        let (title, detail, fix) = match first_issue {
            Some(check) => (check.title, check.detail.clone(), check.fix.clone()),
            None => (
                "No second route expands the same keys",
                route["other_route"]["detail"]
                    .as_str()
                    .unwrap_or("")
                    .to_owned(),
                route["other_route"]["fix"].as_str().map(str::to_owned),
            ),
        };
        let problem_prefix = first_issue
            .and_then(|check| check.problem_id)
            .map(|problem_id| format!("{problem_id}: "))
            .unwrap_or_default();
        println!("IBus route: NOT READY — {problem_prefix}{title}: {detail}");
        if let Some(fix) = fix {
            println!("  Fix: {fix}");
        }
        println!("  Run `wayexpand ibus status` for every check.");
    }
    !super::json::selected_ibus_has_problem(&route)
}

fn primary_ibus_issue(
    report: &wayexpand_backend_ibus::chain::IbusChainReport,
) -> Option<&wayexpand_backend_ibus::chain::IbusCheck> {
    // Preserve hard failures first; a toolkit warning is the next useful
    // cause when the engine is selected but has not received field input.
    let readiness = report.readiness();
    let actionable_environment = (readiness.registered && readiness.selected)
        .then(|| report.check("desktop-shell-environment"))
        .flatten()
        .filter(|check| check.state != wayexpand_backend_ibus::chain::IbusCheckState::Pass);
    let actionable_scope_warning = report
        .check("manifest-scope")
        .filter(|check| check.state == wayexpand_backend_ibus::chain::IbusCheckState::Warn);
    report
        .first_failure()
        .or(actionable_scope_warning)
        .or(actionable_environment)
        // Otherwise the first route problem doctor counts, so the headline
        // never names a passing check.
        .or_else(|| {
            report.checks.iter().find(|check| {
                matches!(check.state.label(), "fail" | "warn" | "unknown")
                    && check.problem_id.is_some()
                    && !super::json::is_unverified_field_activity(&serde_json::json!({
                        "id": check.id,
                        "state": check.state.label(),
                    }))
            })
        })
}

fn evdev_service_enabled() -> bool {
    crate::setup::run_setup_command(
        "systemctl",
        &["--user", "is-enabled", "--quiet", "wayexpand-evdev.service"],
    )
    .is_ok_and(|status| status.success())
}

/// Whether this user's route reads raw `/dev/input`: the running daemon
/// reports evdev capture, or the evdev service is enabled. Partial keyboard
/// access matters only then; IBus and input-method routes never read it.
pub(crate) fn raw_capture_route_selected(live_source: Option<&str>) -> bool {
    match live_source {
        Some(source) => source == "evdev",
        None => evdev_service_enabled(),
    }
}

/// The partial-access warning and next step to print, if any.
pub(crate) fn partial_keyboard_access_notice(
    capabilities: &wayexpand_backend_selection::Capabilities,
    raw_capture_route: bool,
) -> Option<(&'static str, &'static str)> {
    if !raw_capture_route {
        None
    } else if capabilities.dev_input_partially_denied {
        Some((
            PARTIAL_KEYBOARD_ACCESS_WARNING,
            PARTIAL_KEYBOARD_ACCESS_NEXT_STEP,
        ))
    } else if capabilities.dev_input_partially_unverified {
        Some((
            UNVERIFIED_KEYBOARD_ACCESS_WARNING,
            UNVERIFIED_KEYBOARD_ACCESS_NEXT_STEP,
        ))
    } else {
        None
    }
}

pub(crate) const UNVERIFIED_KEYBOARD_ACCESS_WARNING: &str = "evdev keyboard access: PARTIAL, UNVERIFIED (at least one keyboard on this seat is readable, but another input device is inaccessible and could not be identified; if it is a keyboard, typing on it will not expand)";
pub(crate) const UNVERIFIED_KEYBOARD_ACCESS_NEXT_STEP: &str = "  Next step: if you type on a second keyboard and it never expands, preview the active-seat permission change with `sudo wayexpand-install-evdev-access --dry-run`; no permission change is recommended for an unidentified device otherwise.";

pub(crate) const PARTIAL_KEYBOARD_ACCESS_WARNING: &str = "evdev keyboard access: PARTIAL (at least one keyboard on this seat is readable, but another confirmed keyboard's event device is inaccessible; typing on that keyboard will not expand)";
pub(crate) const PARTIAL_KEYBOARD_ACCESS_NEXT_STEP: &str = "  Next step: preview the active-seat permission change with `sudo wayexpand-install-evdev-access --dry-run`, apply it only if you accept global keyboard observation, then unplug and reconnect the keyboard (or log out and back in). The readable keyboards keep working meanwhile.";

pub(crate) fn print_backend_diagnostics(include_experimental_input_method: bool) -> bool {
    let backends = discover_backends();
    for status in &backends {
        let detail = format!(
            "{}; implementation={}, availability={}, permission={}",
            status.detail,
            status.implementation(),
            status.availability(),
            status.permission()
        );
        println!("{:28} {:?} ({})", status.kind, status.state, detail);
    }
    if !display_session_available() {
        println!("IBus live readiness: NOT EVALUATED (the graphical session is not active).");
        println!("Desktop route readiness: NOT EVALUATED (no active Wayland or X11 display; run `wayexpand doctor` after logging in to test live capture).");
        return true;
    }
    let policy = load_policy().unwrap_or_else(|_| OrganizationPolicy {
        safe_mode: true,
        allowed_backends: vec!["none".into()],
        ..OrganizationPolicy::default()
    });
    if let Some(report) = crate::gnome_extension::doctor_report() {
        println!(
            "GNOME window tracker: {} — {}",
            if report["ready"] == true {
                "ready"
            } else {
                "NOT READY"
            },
            report["detail"].as_str().unwrap_or("")
        );
        if let Some(build) = report.get("build_identity") {
            println!(
                "  extension build: {} (disk {}, live {})",
                build["runtime_state"].as_str().unwrap_or("unknown"),
                build["on_disk"].as_str().unwrap_or("unavailable"),
                build["live"].as_str().unwrap_or("unverified")
            );
        }
        if let Some(fix) = report["fix"].as_str() {
            println!("  Fix: {fix}");
        }
    }
    let ibus_policy_allowed = setup_backend_allowed(&policy, "ibus");
    let ibus_installed = ibus_engine_available();
    let ibus_route_healthy = print_ibus_route_summary(ibus_policy_allowed);
    let live_capabilities = probe_capabilities();
    let wlroots_available = if live_capabilities.has_virtual_keyboard {
        println!("wlroots probe: virtual keyboard globals available");
        true
    } else {
        match WlrootsInjector::probe() {
            Ok(_) => {
                println!("wlroots probe: virtual keyboard globals available");
                true
            }
            Err(error) => {
                println!("wlroots probe: unavailable ({error})");
                false
            }
        }
    };
    let input_method_available = if include_experimental_input_method {
        if live_capabilities.has_input_method_v2 {
            println!("input-method-v2 probe: manager and seat connection succeeded");
            true
        } else {
            match InputMethodSource::probe() {
                Ok(_) => {
                    println!("input-method-v2 probe: manager and seat connection succeeded");
                    true
                }
                Err(error) => {
                    println!("input-method-v2 probe: unavailable ({error})");
                    false
                }
            }
        }
    } else {
        false
    };
    let evdev_readable = live_capabilities.has_dev_input;
    // Portal authorization is interactive. This desktop-name check is only a
    // provider candidate hint and is never counted as interface availability,
    // authorization, EIS connection, or injection readiness.
    let libei_plausible = libei_portal_candidate();

    // These are non-invasive protocol probes, not end-to-end typing tests.
    // Keep that distinction visible: a successful globals/seat probe cannot
    // prove that a real GTK or Qt client will preserve every key event.
    let mut available_combinations = Vec::new();
    let mut trial_combinations = Vec::new();
    let ibus_available = ibus_installed && ibus_policy_allowed;
    if input_method_available && policy.backend_allowed("input-method-v2") {
        available_combinations
            .push("--source=input-method (protocol probe passed; live typing unverified)");
    }
    if evdev_readable && wlroots_available && policy.backend_allowed("wlroots") {
        available_combinations.push(
            "--source=evdev --backend=wlroots (protocol probe passed; live insertion unverified)",
        );
    }
    if evdev_readable && libei_plausible && policy.backend_allowed("libei") {
        trial_combinations.push(
            "--source=evdev --backend=libei (available to try; interactive authorization required)",
        );
    }

    if !capture_path_available(
        ibus_available,
        available_combinations.len(),
        trial_combinations.len(),
    ) {
        if live_capabilities.dev_input_permission_required {
            println!("Capture readiness: RAW KEYBOARD PERMISSION REQUIRED (a keyboard on this seat is confirmed, but its event device is inaccessible)");
            println!("  Optional next step: inspect the active-seat permission change with `sudo wayexpand-install-evdev-access --dry-run`; apply it only if you accept global keyboard observation, including password fields, then log out and back in.");
        } else if live_capabilities.dev_input_detection_incomplete {
            println!("Capture readiness: DEVICE DETECTION INCOMPLETE (some inaccessible input-device metadata could not be read)");
            println!("  Next step: check that `/sys/class/input` and `/run/udev/data` are available, then run `wayexpand doctor` again. No permission change is recommended until a keyboard on this seat is confirmed.");
        } else if evdev_readable && !libei_plausible {
            println!("Capture readiness: NOT READY (no source+backend combination detected)");
            println!(
                "evdev is readable, but no output backend was detected: the wlroots probe \
                 failed and this desktop is not known to provide a libei portal."
            );
        } else {
            println!("Capture readiness: NOT READY (no source+backend combination detected)");
            println!(
                "Next step: use a compositor with input-method-v2 support, or \
                 `--source=evdev` (prefer active-seat logind/uaccess ACLs; the broader `input` \
                 group is a legacy fallback; see SECURITY.md for the \
                 sensitive-field tradeoff) paired with `--backend=wlroots` or `--backend=libei`."
            );
        }
        return false;
    }
    // The probes above describe routes this machine could use. A connected
    // daemon has already completed its route's authorization (for libei, the
    // portal consent), so report that instead of the heuristic guess.
    let live_status = crate::doctor::status::read_daemon_status()
        .ok()
        .and_then(|response| crate::doctor::status::status_as_json(&response).ok())
        .filter(|status| matches!(status["state"].as_str(), Some("connected" | "running")));
    let live_source = live_status
        .as_ref()
        .and_then(|status| status["source"].as_str().map(str::to_owned));
    let companion = live_status
        .as_ref()
        .is_some_and(crate::doctor::status::is_ibus_control_companion);
    let live_route = live_status.and_then(|status| {
        Some(format!(
            "{} capture → {} injection",
            status["source"].as_str()?,
            status["backend"].as_str()?
        ))
    });
    if live_route.is_some() && companion {
        println!(
            "Capture readiness: ACTIVE (the IBus engine is selected for expansions and the control service is connected for quick insert and hotkeys; typing in each application is not verified)"
        );
    } else if let Some(route) = &live_route {
        println!(
            "Capture readiness: ACTIVE (the running daemon reports {route} connected; end-to-end typing is not verified)"
        );
    } else if ibus_available && available_combinations.is_empty() && trial_combinations.is_empty() {
        println!(
            "Capture readiness: AVAILABLE TO TRY (IBus is installed; live client typing is not verified)"
        );
    } else if available_combinations.is_empty() && !trial_combinations.is_empty() {
        println!(
            "Capture readiness: AUTHORIZATION REQUIRED (libei was detected heuristically; interactive portal consent is required)"
        );
    } else if available_combinations.is_empty() {
        println!(
            "Capture readiness: AVAILABLE TO TRY (no backend was verified; interactive authorization required)"
        );
    } else {
        println!(
            "Capture readiness: AVAILABLE TO TRY (protocol probe passed; end-to-end typing is not verified)"
        );
    }
    if ibus_available {
        println!(
            "  available to try: IBus committed-text path (password/PIN awareness; live typing unverified)"
        );
    }
    println!(
        "Automatic selection: stdin + libei (raw evdev capture is disabled unless `--source=evdev` is explicitly selected){}",
        if live_route.is_some() {
            "; the running daemon's explicit route takes precedence"
        } else {
            ""
        }
    );
    if evdev_readable {
        println!(
            "evdev probe: readable, but not enabled automatically; explicit `--source=evdev` acknowledges global keyboard visibility"
        );
    }
    if let Some((warning, next_step)) = partial_keyboard_access_notice(
        &live_capabilities,
        raw_capture_route_selected(live_source.as_deref()),
    ) {
        println!("{warning}");
        println!("{next_step}");
    }
    for combination in &available_combinations {
        println!("  available to try: wayexpand-daemon {combination}");
    }
    for combination in &trial_combinations {
        println!("  available to try: wayexpand-daemon {combination}");
    }
    println!("Setup guidance:");
    if input_method_available {
        println!(
            "  experimental opt-in: systemctl --user enable --now wayexpand-input-method.service"
        );
        println!("  warning: unsupported non-text keys may be lost");
    }
    if evdev_readable {
        println!(
            "  explicit evdev: prefer the active-seat installer/uaccess grant; the input group is a broader legacy fallback, and password-field signaling is unavailable"
        );
    }
    if libei_plausible && evdev_readable {
        if let Some(path) = portal_token_path() {
            println!(
                "  libei portal token: {} (use `wayexpand portal reset` to re-authorize)",
                if path.is_file() {
                    "present"
                } else {
                    "not present"
                }
            );
        }
    }
    ibus_route_healthy && (ibus_available || !available_combinations.is_empty())
}

pub(crate) fn print_backend_selection_explain() {
    match explain_auto_selection() {
        Ok(explanation) => print!("{explanation}"),
        Err(error) => eprintln!("backend selection failed: {error}"),
    }
}

pub(crate) fn capture_path_available(
    ibus_available: bool,
    available_count: usize,
    trial_count: usize,
) -> bool {
    ibus_available || available_count > 0 || trial_count > 0
}

pub(crate) fn display_session_available() -> bool {
    display_session_flags(
        std::env::var_os("WAYLAND_DISPLAY").is_some(),
        std::env::var_os("WAYLAND_SOCKET").is_some(),
        std::env::var_os("DISPLAY").is_some(),
    )
}

pub(crate) fn display_session_flags(
    wayland_display: bool,
    wayland_socket: bool,
    x11_display: bool,
) -> bool {
    wayland_display || wayland_socket || x11_display
}

pub(crate) fn backend_policy_allowed(
    kind: BackendKind,
    policy: &OrganizationPolicy,
) -> Option<bool> {
    kind.policy_name()
        .map(|backend| policy.backend_allowed(backend))
}

pub(crate) fn automatic_selection_is_ready(
    source: &str,
    backend: &str,
    policy: &OrganizationPolicy,
) -> bool {
    source != "stdin"
        && policy.backend_allowed(wayexpand_core::policy_backend_name(source, backend))
}

/// Classify non-invasive session probes without calling them an end-to-end
/// guarantee. A protocol/global probe can establish that a path is worth
/// trying, but only a compositor/client harness can verify typing integrity.
pub(crate) fn capture_readiness(
    capabilities: &wayexpand_backend_selection::Capabilities,
    ibus_installed: bool,
    policy: &OrganizationPolicy,
) -> (&'static str, &'static str) {
    if (ibus_installed || capabilities.has_input_method_v2)
        && policy.backend_allowed("input-method-v2")
    {
        return (
            "available-to-try",
            "a protocol or IBus probe succeeded; live client typing is not verified",
        );
    }
    if capabilities.has_dev_input
        && capabilities.has_virtual_keyboard
        && policy.backend_allowed("wlroots")
    {
        return (
            "available-to-try",
            "evdev capture and a virtual-keyboard output probe succeeded; live typing is not verified",
        );
    }
    if capabilities.has_dev_input
        && capabilities.has_direct_libei_socket
        && policy.backend_allowed("libei")
    {
        return (
            "available-to-try",
            "evdev capture and a direct EIS socket were detected; live typing is not verified",
        );
    }
    if capabilities.has_dev_input && libei_portal_candidate() && policy.backend_allowed("libei") {
        return (
            "authorization-required",
            "evdev is readable and a libei portal candidate was detected; interactive authorization is required",
        );
    }
    if capabilities.dev_input_permission_required {
        return (
            "permission-required",
            "a keyboard assigned to the selected seat is confirmed but its input event node is inaccessible; raw capture requires an explicit active-seat permission change and observes keys globally, including password fields",
        );
    }
    if capabilities.dev_input_detection_incomplete {
        return (
            "detection-incomplete",
            "inaccessible input devices could not be classified because keyboard or seat metadata is missing; no permission change is recommended until the device can be identified",
        );
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("WAYLAND_SOCKET").is_none()
    {
        return (
            "not-probed",
            "no active Wayland session was detected; backend probes were skipped",
        );
    }
    (
        "unavailable",
        "no non-invasive source and output path was detected",
    )
}

#[cfg(test)]
mod ibus_summary_tests {
    use super::primary_ibus_issue;
    use wayexpand_backend_ibus::chain::{IbusChainReport, IbusCheck, IbusCheckState, IbusDesktop};

    fn check(id: &'static str, state: IbusCheckState) -> IbusCheck {
        IbusCheck {
            id,
            title: id,
            state,
            problem_id: None,
            detail: String::new(),
            fix: None,
            remediation: None,
        }
    }

    fn report(shell: IbusCheckState, desktop: IbusCheckState) -> IbusChainReport {
        IbusChainReport {
            desktop: IbusDesktop::KdeWayland,
            checks: vec![
                check("registered", IbusCheckState::Pass),
                check("selected", IbusCheckState::Pass),
                check("desktop", desktop),
                check("field-input", IbusCheckState::Unknown),
                check("desktop-shell-environment", shell),
            ],
            activity: None,
        }
    }

    #[test]
    fn doctor_prefers_plasma_environment_cause_over_missing_field_activity() {
        let report = report(IbusCheckState::Warn, IbusCheckState::Pass);
        assert_eq!(
            primary_ibus_issue(&report).map(|check| check.id),
            Some("desktop-shell-environment")
        );
    }

    #[test]
    fn doctor_surfaces_a_shared_ibus_manifest_bound_to_one_users_home() {
        let mut report = report(IbusCheckState::Pass, IbusCheckState::Pass);
        report.checks.insert(
            0,
            IbusCheck {
                id: "manifest-scope",
                title: "Shared IBus registration is multi-user safe",
                state: IbusCheckState::Fail,
                problem_id: Some("WX-IBUS-MULTIUSER-001"),
                detail: "shared manifest resolves into a user's home".into(),
                fix: Some("repair the shared IBus registration".into()),
                remediation: None,
            },
        );
        assert_eq!(
            primary_ibus_issue(&report).map(|check| check.id),
            Some("manifest-scope")
        );
    }

    #[test]
    fn doctor_preserves_hard_ibus_failures_ahead_of_environment_warnings() {
        let report = report(IbusCheckState::Warn, IbusCheckState::Fail);
        assert_eq!(
            primary_ibus_issue(&report).map(|check| check.id),
            Some("desktop")
        );
    }
}

/// What doctor says about Fcitx5 and the direct-commit bridge. Informational:
/// it never fails doctor, because the bridge is optional and off by default.
pub(crate) struct Fcitx5Assessment {
    pub(crate) state: &'static str,
    pub(crate) line: Option<String>,
    pub(crate) next: Option<&'static str>,
}

/// `enabled` is `settings.fcitx5_direct_commit`; `backend` is the running
/// daemon's output backend, when known. Only the libei route uses the bridge.
pub(crate) fn fcitx5_assessment(
    probe: &wayexpand_backend_libei::Fcitx5BridgeProbe,
    enabled: bool,
    backend: Option<&str>,
) -> Fcitx5Assessment {
    use wayexpand_backend_libei::Fcitx5BridgeProbe as Probe;
    let libei = backend == Some("libei");
    match probe {
        Probe::SessionBusUnavailable => Fcitx5Assessment {
            state: "unknown",
            line: enabled.then(|| "Fcitx5 direct commit: enabled, but the session bus could not be reached to look for the bridge".into()),
            next: None,
        },
        Probe::FcitxNotRunning => Fcitx5Assessment {
            state: "fcitx5-not-running",
            line: enabled.then(|| "Fcitx5 direct commit: enabled, but Fcitx5 is not running; the libei route types normally".into()),
            next: None,
        },
        Probe::BridgeMissing => Fcitx5Assessment {
            state: "bridge-missing",
            line: Some(if enabled {
                "Fcitx5 direct commit: enabled, but Fcitx5 has no compatible bridge loaded; the libei route types normally".into()
            } else {
                "Fcitx5: running without a compatible direct-commit bridge (optional)".into()
            }),
            next: enabled.then_some("Install and load a compatible Fcitx5 bridge addon, or set fcitx5_direct_commit = false; see docs/BACKENDS.md"),
        },
        Probe::Bridge { build_id } => {
            let (state, line, next) = match (enabled, libei) {
                (true, true) => (
                    "in-use",
                    format!("Fcitx5 direct commit: in use on the libei route (bridge {build_id})"),
                    None,
                ),
                (true, false) => (
                    "enabled-unused",
                    format!(
                        "Fcitx5 direct commit: enabled and the bridge ({build_id}) is loaded, but the current route ({}) does not use it",
                        backend.unwrap_or("unknown")
                    ),
                    Some("Only the libei output route uses the Fcitx5 bridge"),
                ),
                (false, _) => (
                    "available",
                    format!("Fcitx5 direct commit: a compatible bridge ({build_id}) is loaded but not enabled"),
                    Some("Set fcitx5_direct_commit = true to let the libei route commit through it; see docs/BACKENDS.md"),
                ),
            };
            Fcitx5Assessment {
                state,
                line: Some(line),
                next,
            }
        }
    }
}

pub(crate) fn fcitx5_probe_json(
    probe: &wayexpand_backend_libei::Fcitx5BridgeProbe,
    enabled: bool,
    backend: Option<&str>,
) -> serde_json::Value {
    use wayexpand_backend_libei::Fcitx5BridgeProbe as Probe;
    let assessment = fcitx5_assessment(probe, enabled, backend);
    serde_json::json!({
        "state": assessment.state,
        "setting_enabled": enabled,
        "fcitx5_running": match probe {
            Probe::SessionBusUnavailable => serde_json::Value::Null,
            Probe::FcitxNotRunning => false.into(),
            Probe::BridgeMissing | Probe::Bridge { .. } => true.into(),
        },
        "bridge_build_id": match probe {
            Probe::Bridge { build_id } => serde_json::Value::from(build_id.as_str()),
            _ => serde_json::Value::Null,
        },
        "detail": assessment.line,
        "next": assessment.next,
    })
}

/// Print the Fcitx5 line, if there is anything worth saying.
pub(crate) fn print_fcitx5_diagnostics(enabled: bool, backend: Option<&str>) {
    let probe = wayexpand_backend_libei::probe_fcitx5_bridge();
    let assessment = fcitx5_assessment(&probe, enabled, backend);
    if let Some(line) = assessment.line {
        println!("{line}");
        if let Some(next) = assessment.next {
            println!("  Next: {next}");
        }
    }
}

#[cfg(test)]
mod fcitx5_tests {
    use super::*;
    use wayexpand_backend_libei::Fcitx5BridgeProbe as Probe;

    fn bridge() -> Probe {
        Probe::Bridge {
            build_id: "0.3".into(),
        }
    }

    #[test]
    fn fcitx5_is_silent_unless_it_is_running_or_enabled() {
        for probe in [Probe::SessionBusUnavailable, Probe::FcitxNotRunning] {
            assert!(fcitx5_assessment(&probe, false, Some("libei"))
                .line
                .is_none());
            assert!(fcitx5_assessment(&probe, true, Some("libei"))
                .line
                .is_some());
        }
    }

    #[test]
    fn fcitx5_reports_whether_the_bridge_is_actually_used() {
        assert_eq!(
            fcitx5_assessment(&bridge(), true, Some("libei")).state,
            "in-use"
        );
        let unused = fcitx5_assessment(&bridge(), true, Some("input-method"));
        assert_eq!(unused.state, "enabled-unused");
        assert!(unused.line.unwrap().contains("input-method"));
        assert_eq!(
            fcitx5_assessment(&bridge(), false, Some("libei")).state,
            "available"
        );
        let missing = fcitx5_assessment(&Probe::BridgeMissing, true, Some("libei"));
        assert_eq!(missing.state, "bridge-missing");
        assert!(missing.next.is_some());
        assert!(fcitx5_assessment(&Probe::BridgeMissing, false, None)
            .next
            .is_none());
    }

    #[test]
    fn fcitx5_json_reports_running_and_build() {
        let report = fcitx5_probe_json(&bridge(), true, Some("libei"));
        assert_eq!(report["fcitx5_running"], true);
        assert_eq!(report["bridge_build_id"], "0.3");
        assert_eq!(report["state"], "in-use");
        let report = fcitx5_probe_json(&Probe::SessionBusUnavailable, false, None);
        assert!(report["fcitx5_running"].is_null());
    }
}
