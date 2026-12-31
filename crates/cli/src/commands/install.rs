//! Installation readiness and narrowly scoped, non-consent repairs.
use super::Args;
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize)]
pub(crate) struct Check {
    pub(crate) component: &'static str,
    pub(crate) status: &'static str,
    pub(crate) path: String,
    pub(crate) detail: &'static str,
}

fn home() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}
fn resolve_xdg_home(value: Option<&std::ffi::OsStr>, fallback: PathBuf) -> PathBuf {
    value
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|value| value.is_absolute())
        .unwrap_or(fallback)
}
fn xdg_home_is_valid(value: Option<&std::ffi::OsStr>) -> bool {
    value
        .filter(|value| !value.is_empty())
        .is_none_or(|value| Path::new(value).is_absolute())
}
fn data_home() -> PathBuf {
    resolve_xdg_home(
        env::var_os("XDG_DATA_HOME").as_deref(),
        home().join(".local/share"),
    )
}
fn data_home_is_valid() -> bool {
    xdg_home_is_valid(env::var_os("XDG_DATA_HOME").as_deref())
}
fn config_home() -> PathBuf {
    resolve_xdg_home(
        env::var_os("XDG_CONFIG_HOME").as_deref(),
        home().join(".config"),
    )
}
fn config_home_is_valid() -> bool {
    xdg_home_is_valid(env::var_os("XDG_CONFIG_HOME").as_deref())
}
fn current() -> PathBuf {
    home().join(".local/lib/wayexpand/current")
}

fn component_contract_path(component: &str, field: &str) -> Option<PathBuf> {
    let contract: toml::Value =
        toml::from_str(include_str!("../../../../installer-components.toml")).ok()?;
    contract
        .get("components")?
        .get(component)?
        .get(field)?
        .as_str()
        .map(PathBuf::from)
}

fn ibus_component_candidates() -> Vec<PathBuf> {
    let system_directory = wayexpand_backend_ibus::chain::component_install_directory();
    let mut candidates = vec![
        current().join("ibus/wayexpand.xml"),
        system_directory.join("wayexpand.xml"),
        system_directory.join("wayexpand-ibus.xml"),
    ];
    if let Some(path) = component_contract_path("ibus", "package_path") {
        candidates.push(path);
    }
    candidates.push(PathBuf::from(
        "/usr/local/share/ibus/component/wayexpand-ibus.xml",
    ));
    candidates
}

fn ibus_engine_candidates() -> Vec<PathBuf> {
    let mut candidates = vec![current().join("bin/wayexpand-ibus")];
    if let Some(path) = component_contract_path("ibus", "package_install_exec_path") {
        candidates.push(path);
    }
    candidates.extend(candidates_for_binary("wayexpand-ibus"));
    candidates
}

fn candidates_for_binary(name: &str) -> Vec<PathBuf> {
    let mut paths = vec![
        PathBuf::from("/usr/bin").join(name),
        PathBuf::from("/usr/local/bin").join(name),
    ];
    if let Some(path) = env::var_os("PATH") {
        paths.extend(env::split_paths(&path).map(|dir| dir.join(name)));
    }
    paths
}

fn candidates(relative: &str) -> Vec<PathBuf> {
    let name = Path::new(relative).file_name().unwrap_or_default();
    let mut paths = vec![
        current().join(relative),
        PathBuf::from("/usr").join(relative),
        PathBuf::from("/usr/local").join(relative),
    ];
    if relative.starts_with("bin/") {
        if let Some(path) = env::var_os("PATH") {
            paths.extend(env::split_paths(&path).map(|dir| dir.join(name)));
        }
    }
    paths
}
fn find(relative: &str, executable: bool) -> Option<PathBuf> {
    candidates(relative).into_iter().find(|path| {
        fs::metadata(path)
            .is_ok_and(|m| m.is_file() && (!executable || m.permissions().mode() & 0o111 != 0))
    })
}
fn unit_available(name: &str) -> bool {
    [
        config_home().join("systemd/user"),
        PathBuf::from("/usr/lib/systemd/user"),
        PathBuf::from("/usr/local/lib/systemd/user"),
        PathBuf::from("/usr/share/wayexpand/systemd"),
    ]
    .iter()
    .any(|dir| dir.join(name).is_file())
        || current().join("systemd").join(name).is_file()
}

#[derive(Serialize)]
struct ReadinessCheck {
    component: String,
    status: String,
    detail: String,
    evidence: serde_json::Value,
}

fn readiness_check(
    component: impl Into<String>,
    status: impl Into<String>,
    detail: impl Into<String>,
    evidence: serde_json::Value,
) -> ReadinessCheck {
    ReadinessCheck {
        component: component.into(),
        status: status.into(),
        detail: detail.into(),
        evidence,
    }
}

fn integrated_readiness_status(checks: &[ReadinessCheck]) -> &'static str {
    if checks.iter().any(|check| {
        matches!(
            check.status.as_str(),
            "fail" | "unavailable" | "unknown" | "not_tested"
        )
    }) {
        "incomplete"
    } else if checks
        .iter()
        .any(|check| check.status.as_str() == "warning")
    {
        "degraded"
    } else {
        "pass"
    }
}

fn systemd_property(unit: &str, property: &str) -> Option<String> {
    crate::setup_ibus::command_output(
        "systemctl",
        &["--user", "show", "--property", property, "--value", unit],
    )
    .map(|value| value.trim().to_owned())
}

fn systemd_exec_readiness(load_state: &str, executable_ok: bool) -> (&'static str, &'static str) {
    if load_state != "loaded" {
        (
            "unavailable",
            "unit is not loaded; ExecStart check was skipped",
        )
    } else if executable_ok {
        ("pass", "loaded unit ExecStart resolves to an executable")
    } else {
        ("fail", "loaded unit ExecStart is missing or not executable")
    }
}

fn exec_start_program(value: &str) -> Option<PathBuf> {
    let path = value.split_once("path=")?.1.split(';').next()?.trim();
    let path = path.strip_prefix('{').unwrap_or(path).trim();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

fn resolved_executable(path: &Path) -> String {
    fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string()
}

fn package_managed_executable(path: &Path) -> bool {
    let path = path.to_string_lossy().into_owned();
    [("dpkg-query", "-S"), ("rpm", "-qf"), ("pacman", "-Qo")]
        .into_iter()
        .any(|(program, flag)| crate::setup_ibus::command_output(program, &[flag, &path]).is_some())
}

pub(crate) fn installation_method(path: Option<&Path>) -> &'static str {
    let Some(path) = path else {
        return "unknown";
    };
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = resolved.to_string_lossy();
    if text.contains("/target/debug/") || text.contains("/target/release/") {
        return "developer-build";
    }
    if let Some(origin) = resolved
        .ancestors()
        .find(|ancestor| ancestor.ends_with("bin"))
        .and_then(|bin| bin.parent())
        .and_then(|root| fs::read_to_string(root.join("share/wayexpand/install-origin")).ok())
    {
        match origin.trim() {
            "distribution-package" => return "distribution-package",
            "user-local-release-archive" => return "user-local-release-archive",
            "source-installation" => return "source-installation",
            "developer-build" => return "developer-build",
            _ => {}
        }
    }
    if package_managed_executable(&resolved) {
        return "distribution-package";
    }
    if text.contains("/.local/lib/wayexpand/") {
        "unknown"
    } else if text.starts_with("/usr/local/") || text.contains("/.cargo/bin/") {
        "source-installation"
    } else {
        "unknown"
    }
}

fn path_executable(name: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|path| {
            fs::metadata(path).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        })
}

fn installation_identity() -> serde_json::Value {
    let cli = env::current_exe().ok();
    let path_cli = path_executable("wayexpand");
    let source = crate::doctor::status::read_daemon_status()
        .ok()
        .and_then(|response| {
            wayexpand_core::DaemonStatus::parse(&response)
                .field("source")
                .map(str::to_owned)
        });
    let service = source
        .as_deref()
        .and_then(crate::services::UserService::for_source);
    let daemon = service
        .and_then(|service| systemd_property(service.unit(), "MainPID"))
        .and_then(|pid| pid.parse::<u32>().ok())
        .filter(|pid| *pid > 0)
        .and_then(|pid| fs::read_link(format!("/proc/{pid}/exe")).ok());
    let cli_resolved = cli.as_deref().map(resolved_executable);
    let path_resolved = path_cli.as_deref().map(resolved_executable);
    let daemon_resolved = daemon.as_deref().map(|path| path.display().to_string());
    let cli_method = installation_method(cli.as_deref());
    let path_method = installation_method(path_cli.as_deref());
    let daemon_method = installation_method(daemon.as_deref());
    let root = |value: &str| {
        let path = Path::new(value);
        let text = path.to_string_lossy();
        if text.contains("/.local/lib/wayexpand/") {
            path.ancestors()
                .find(|ancestor| ancestor.ends_with(".local/lib/wayexpand"))
                .map(Path::to_path_buf)
        } else if text.starts_with("/usr/local/") {
            Some(PathBuf::from("/usr/local"))
        } else if text.starts_with("/usr/") {
            Some(PathBuf::from("/usr"))
        } else if text.contains("/.local/") {
            path.ancestors()
                .find(|ancestor| ancestor.ends_with(".local"))
                .map(Path::to_path_buf)
        } else {
            path.parent().map(Path::to_path_buf)
        }
    };
    let path_shadow = cli_resolved
        .as_deref()
        .zip(path_resolved.as_deref())
        .is_some_and(|(running, resolved)| running != resolved);
    let mixed_cli_daemon = cli_resolved
        .as_deref()
        .zip(daemon_resolved.as_deref())
        .is_some_and(|(cli, daemon)| root(cli) != root(daemon));
    serde_json::json!({
        "cli_executable": cli_resolved,
        "path_executable": path_resolved,
        "daemon_executable": daemon_resolved,
        "daemon_service": service.map(crate::services::UserService::unit),
        "cli_method": cli_method,
        "path_method": path_method,
        "daemon_method": daemon_method,
        "path_shadow_detected": path_shadow,
        "mixed_cli_daemon_installation": mixed_cli_daemon,
    })
}

fn integrated_checks(ibus: &wayexpand_backend_ibus::chain::IbusChainReport) -> Vec<ReadinessCheck> {
    let mut checks = Vec::new();
    for unit in [
        "wayexpand-control.service",
        "wayexpand-input-method.service",
        "wayexpand-evdev.service",
    ] {
        let state = systemd_property(unit, "LoadState").unwrap_or_else(|| "unavailable".into());
        checks.push(readiness_check(
            format!("systemd:{unit}"),
            if state == "loaded" {
                "pass"
            } else {
                "unavailable"
            },
            if state == "loaded" {
                "recognized by the user systemd manager"
            } else {
                "not loaded by the user systemd manager"
            },
            serde_json::json!({"load_state":state}),
        ));
        // A unit systemd has not loaded has no ExecStart to check; reporting
        // that as a second failure would hide the real cause (not loaded).
        let exec_start = (state == "loaded")
            .then(|| systemd_property(unit, "ExecStart"))
            .flatten();
        let program = exec_start.as_deref().and_then(exec_start_program);
        let executable_ok = program.as_ref().is_some_and(|path| {
            fs::metadata(path).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        });
        let (exec_status, exec_detail) = systemd_exec_readiness(&state, executable_ok);
        checks.push(readiness_check(
            format!("systemd_exec:{unit}"),
            exec_status,
            exec_detail,
            serde_json::json!({"program":program.map(|path| path.display().to_string()),"exec_start":exec_start}),
        ));
    }
    let readiness = ibus.readiness();
    let manifest = ibus.check("manifest");
    let manifest_scope = ibus.check("manifest-scope");
    let registration_status = ibus_registration_status(
        readiness.registered,
        readiness.component_installed,
        manifest.map(|check| check.state),
        manifest_scope.map(|check| check.state),
    );
    checks.push(readiness_check(
        "ibus_registration",
        registration_status,
        if registration_status == "pass" {
            "IBus live registry and shared executable contract are ready"
        } else {
            "IBus registry presence does not establish a usable, multi-user-safe engine registration"
        },
        serde_json::json!({
            "component_installed":readiness.component_installed,
            "registered":readiness.registered,
            "manifest_scope":manifest_scope.map(|check| serde_json::json!({"state":format!("{:?}",check.state).to_lowercase(),"detail":check.detail})),
            "manifest":manifest.map(|check| serde_json::json!({"state":format!("{:?}",check.state).to_lowercase(),"detail":check.detail})),
        }),
    ));
    checks.extend(ibus_integration_checks(ibus));
    let identity = installation_identity();
    let mismatch = identity["path_shadow_detected"] == true
        || identity["mixed_cli_daemon_installation"] == true;
    checks.push(readiness_check(
        "installation_path_identity",
        if mismatch { "warning" } else { "pass" },
        if mismatch { "PATH, CLI, and running daemon resolve to different installations; PATH may be selecting an older executable" } else { "CLI PATH resolution and running daemon installation are consistent" },
        identity,
    ));
    if crate::setup_ibus::shared_engine_outdated() {
        checks.push(readiness_check(
            "ibus_shared_engine",
            "warning",
            "the system-wide IBus engine copy is from a different build than this installation; refresh it with `wayexpand setup --backend ibus --install-system-integration`",
            serde_json::json!({"outdated":true}),
        ));
    }
    checks
}

/// Copy the bounded, content-free desktop routing evidence into setup
/// readiness. A registered and running IBus engine does not imply that the
/// compositor routes application input to it.
fn ibus_integration_checks(
    ibus: &wayexpand_backend_ibus::chain::IbusChainReport,
) -> Vec<ReadinessCheck> {
    [
        "desktop",
        "manifest-scope",
        "gnome-session",
        "gnome-source-registered",
        "gnome-source-active",
        "toolkit-environment",
        "desktop-shell-environment",
    ]
    .into_iter()
    .filter_map(|id| {
        let check = ibus.check(id)?;
        let status = match check.state {
            wayexpand_backend_ibus::chain::IbusCheckState::Pass => "pass",
            wayexpand_backend_ibus::chain::IbusCheckState::Warn => "warning",
            wayexpand_backend_ibus::chain::IbusCheckState::Fail => "fail",
            wayexpand_backend_ibus::chain::IbusCheckState::Skip => "not_applicable",
            wayexpand_backend_ibus::chain::IbusCheckState::Unknown => "unknown",
        };
        Some(readiness_check(
            format!("ibus_route:{id}"),
            status,
            check.detail.clone(),
            serde_json::json!({
                "problem_id":check.problem_id,
                "remediation":check.fix,
            }),
        ))
    })
    .collect()
}

fn ibus_registration_status(
    registered: bool,
    component_installed: bool,
    manifest: Option<wayexpand_backend_ibus::chain::IbusCheckState>,
    manifest_scope: Option<wayexpand_backend_ibus::chain::IbusCheckState>,
) -> &'static str {
    use wayexpand_backend_ibus::chain::IbusCheckState;

    if !registered {
        return "unavailable";
    }
    if !component_installed {
        return "unavailable";
    }
    match (manifest, manifest_scope) {
        (Some(IbusCheckState::Fail), _) | (_, Some(IbusCheckState::Fail)) => "fail",
        (Some(IbusCheckState::Warn), _) | (_, Some(IbusCheckState::Warn)) => "warning",
        (Some(IbusCheckState::Pass), Some(IbusCheckState::Pass)) => "pass",
        _ => "unknown",
    }
}

fn operational_checks(
    ibus: &wayexpand_backend_ibus::chain::IbusReadiness,
    daemon: Option<&serde_json::Value>,
) -> Vec<ReadinessCheck> {
    let mut checks = Vec::new();
    let ibus_active = ibus.selected && ibus.engine_running;
    checks.push(readiness_check(
        "ibus_engine",
        if ibus_active { "pass" } else { "not_tested" },
        if ibus_active { "selected engine process is running; target text receipt/insertion remains a separate test" } else { "IBus engine activation has not been verified" },
        serde_json::json!({"selected":ibus.selected,"engine_running":ibus.engine_running,"text_received":ibus.text_received,"output_emitted_unverified":ibus.output_emitted_unverified}),
    ));
    checks.push(readiness_check(
        "ibus_field_input",
        if ibus.text_received {
            "pass"
        } else {
            "not_tested"
        },
        if ibus.text_received {
            "a normal IBus text field has supplied input telemetry"
        } else {
            "no normal text-field input has been verified by the IBus engine"
        },
        serde_json::json!({"text_received":ibus.text_received}),
    ));
    checks.push(readiness_check(
        "ibus_replacement_context",
        if ibus.replacement_context_received {
            "pass"
        } else if ibus.text_received {
            "unavailable"
        } else {
            "not_tested"
        },
        if ibus.replacement_context_received {
            "a recent normal IBus field supplied nonempty surrounding text"
        } else if ibus.text_received {
            "IBus received keys in a normal field, but the field has not supplied surrounding text needed for safe automatic replacement"
        } else {
            "no normal-field surrounding text has been observed; safe automatic replacement is unverified"
        },
        serde_json::json!({
            "replacement_context_received": ibus.replacement_context_received,
            "target_application_verified": false,
        }),
    ));
    checks.push(readiness_check(
        "ibus_output_emission",
        if ibus.output_emitted_unverified { "submitted_unverified" } else { "not_tested" },
        if ibus.output_emitted_unverified {
            "IBus reports replacement signals emitted; the target application's resulting text is unknown"
        } else {
            "no IBus expansion has been observed; actual target insertion remains unverified"
        },
        serde_json::json!({"output_emitted_unverified":ibus.output_emitted_unverified,"target_application_verified":false}),
    ));
    let daemon_ready = daemon.is_some_and(|status| {
        crate::doctor::status::status_schema_compatible(status)
            && crate::doctor::status::daemon_build_matches(
                status
                    .get("daemon_commit")
                    .and_then(serde_json::Value::as_str),
                status
                    .get("daemon_version")
                    .and_then(serde_json::Value::as_str),
            )
            && status
                .get("config_state")
                .and_then(serde_json::Value::as_str)
                == Some("ok")
            && status
                .get("config_generation")
                .and_then(serde_json::Value::as_u64)
                .is_some_and(|generation| generation > 0)
            && status
                .get("output_connection_state")
                .and_then(serde_json::Value::as_str)
                == Some("connected")
            && status
                .get("output_health")
                .and_then(serde_json::Value::as_str)
                == Some("ok")
    });
    let evidence = daemon.map_or(serde_json::Value::Null, |status| {
        serde_json::json!({
            "daemon_commit":status.get("daemon_commit"),
            "status_schema":status.get("status_schema"),
            "source":status.get("source"),
            "backend":status.get("backend"),
            "config_state":status.get("config_state"),
            "config_generation":status.get("config_generation"),
            "route_available":status.get("route_available"),
            "matching_available":status.get("matching_available"),
            "output_connection_state":status.get("output_connection_state"),
            "output_health":status.get("output_health"),
        })
    });
    checks.push(readiness_check(
        "daemon_runtime",
        if daemon_ready { "pass" } else { "unavailable" },
        if daemon_ready {
            "daemon status protocol, build, configuration, and output health verified"
        } else {
            "no healthy, version-compatible daemon status is available"
        },
        evidence,
    ));
    if let Some(scope_check) = evdev_capture_scope_check(daemon) {
        checks.push(scope_check);
    }
    checks.push(readiness_check(
        "target_insertion",
        "not_tested",
        "setup preflight never claims successful insertion; run the interactive desktop integration test",
        serde_json::json!({"verified":false}),
    ));
    checks
}

/// Report whether the running evdev route can match in the currently focused
/// application. A successful synthetic matcher self-test proves configured
/// allowlist entries work; it does not prove that KWin is supplying a live
/// application identity for this session.
fn evdev_capture_scope_check(daemon: Option<&serde_json::Value>) -> Option<ReadinessCheck> {
    let daemon = daemon?;
    if daemon.get("source").and_then(serde_json::Value::as_str) != Some("evdev")
        || daemon
            .get("terminal_apps_only")
            .and_then(serde_json::Value::as_bool)
            != Some(true)
    {
        return None;
    }

    let state = daemon
        .get("capture_app_scope_state")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let process_identity = daemon
        .get("window_process_identity_state")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let (status, detail, problem_id, remediation) = match (state, process_identity) {
        ("allowed", _) => (
            "pass",
            "the focused application is within the configured evdev capture allowlist",
            serde_json::Value::Null,
            serde_json::Value::Null,
        ),
        ("denied", _) => (
            "unavailable",
            "the focused application is outside the configured evdev allowlist; terminal-only matching is intentionally blocked here",
            serde_json::json!("WX-EVDEV-SCOPE-001"),
            serde_json::json!("wayexpand debug --focused-app-id --json"),
        ),
        ("unknown", "compositor-process-id") => (
            "unavailable",
            "KWin reported its own process ID instead of the focused client application ID; terminal-only matching is blocked before trigger matching or output",
            serde_json::json!("WX-EVDEV-FOCUS-006"),
            serde_json::json!("wayexpand debug --focused-app-id --json"),
        ),
        _ => (
            "unavailable",
            "the compositor has not supplied a focused application ID; terminal-only matching fails closed until focus identity is available",
            serde_json::json!("WX-EVDEV-FOCUS-001"),
            serde_json::json!("wayexpand debug --focused-app-id --json"),
        ),
    };
    Some(readiness_check(
        "evdev_capture_scope",
        status,
        detail,
        serde_json::json!({
            "scope_state":state,
            "window_tracker_state":daemon.get("window_tracker_state"),
            "window_tracker_updates_total":daemon.get("window_tracker_updates_total"),
            "window_context_available":daemon.get("window_context_available"),
            "window_app_id_available":daemon.get("window_app_id_available"),
            "window_process_identity_state":process_identity,
            "problem_id":problem_id,
            "remediation":remediation,
        }),
    ))
}
fn gnome_extension_install_check(path: Option<&Path>, package_install: bool) -> Check {
    let matching = path.is_some_and(crate::gnome_extension::matches_bundled);
    Check {
        component: "gnome_extension",
        status: if matching {
            "pass"
        } else if package_install {
            "fail"
        } else {
            "optional"
        },
        path: path.map_or_else(
            || "GNOME Shell extension".into(),
            |path| path.display().to_string(),
        ),
        detail: "package payload must match the bundled extension; GUI setup stages and enables the per-user copy and reports any required logout/login",
    }
}

pub(crate) fn checks() -> Vec<Check> {
    checks_for_config(&wayexpand_core::default_config_path())
}

fn checks_for_config(config_path: &Path) -> Vec<Check> {
    let mut out = Vec::new();
    out.push(Check {
        component: "xdg_config_home",
        status: if config_home_is_valid() {
            "pass"
        } else {
            "fail"
        },
        path: config_home().display().to_string(),
        detail: "XDG_CONFIG_HOME is absolute or defaults to ~/.config",
    });
    out.push(Check {
        component: "xdg_data_home",
        status: if data_home_is_valid() { "pass" } else { "fail" },
        path: data_home().display().to_string(),
        detail: "XDG_DATA_HOME is absolute or defaults to ~/.local/share",
    });
    for (id, relative, executable) in [
        ("cli", "bin/wayexpand", true),
        ("gui", "bin/wayexpand-gui", true),
        ("daemon", "bin/wayexpand-daemon", true),
        ("desktop", "desktop/wayexpand.desktop", false),
    ] {
        let path = if id == "desktop" {
            [
                current().join(relative),
                data_home().join("applications/wayexpand.desktop"),
                PathBuf::from("/usr/share/applications/wayexpand.desktop"),
                PathBuf::from("/usr/local/share/applications/wayexpand.desktop"),
            ]
            .into_iter()
            .find(|p| p.is_file())
        } else {
            find(relative, executable)
        };
        out.push(Check {
            component: id,
            status: if path.is_some() { "pass" } else { "fail" },
            path: path.map_or_else(|| relative.into(), |p| p.display().to_string()),
            detail: if executable {
                "installed executable"
            } else {
                "desktop launcher"
            },
        });
    }
    let ibus_path = ibus_component_candidates()
        .into_iter()
        .find(|p| p.is_file());
    out.push(Check {
        component: "ibus",
        status: if ibus_path.is_some() { "pass" } else { "fail" },
        path: ibus_path.map_or_else(|| "IBus component XML".into(), |p| p.display().to_string()),
        detail: "staged or shared system component available; XDG per-user component paths are not treated as registered",
    });
    let engine = ibus_engine_candidates().into_iter().find(|path| {
        fs::metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    });
    let gnome_extension_path = component_contract_path("gnome_extension", "package_path");
    let executable = env::current_exe().ok();
    let package_install = installation_method(executable.as_deref()) == "distribution-package";
    out.push(gnome_extension_install_check(
        gnome_extension_path.as_deref(),
        package_install,
    ));
    out.push(Check {
        component: "ibus_engine_executable",
        status: if engine.is_some() { "pass" } else { "fail" },
        path: engine.map_or_else(
            || "bin/wayexpand-ibus".into(),
            |path| path.display().to_string(),
        ),
        detail: "IBus engine executable is installed",
    });
    let contract_path = [
        current().join("share/wayexpand/installer-components.toml"),
        PathBuf::from("/usr/share/wayexpand/installer-components.toml"),
        PathBuf::from("/usr/local/share/wayexpand/installer-components.toml"),
    ]
    .into_iter()
    .find(|p| p.is_file());
    out.push(Check {
        component: "installer_contract",
        status: if contract_path.is_some() {
            "pass"
        } else {
            "fail"
        },
        path: contract_path.map_or_else(
            || "installer-components.toml".into(),
            |p| p.display().to_string(),
        ),
        detail: "shared component contract installed",
    });
    let icon = [
        current().join("icons/hicolor/128x128/apps/wayexpand.png"),
        data_home().join("icons/hicolor/128x128/apps/wayexpand.png"),
        PathBuf::from("/usr/share/icons/hicolor/128x128/apps/wayexpand.png"),
        PathBuf::from("/usr/local/share/icons/hicolor/128x128/apps/wayexpand.png"),
    ]
    .into_iter()
    .find(|p| p.is_file());
    out.push(Check {
        component: "icon",
        status: if icon.is_some() { "pass" } else { "fail" },
        path: icon.map_or_else(
            || "hicolor/128x128/apps/wayexpand.png".into(),
            |p| p.display().to_string(),
        ),
        detail: "application icon",
    });
    let mut default_config_candidates = component_contract_path("default_config_template", "path")
        .map(|path| vec![current().join(path)])
        .unwrap_or_else(|| vec![current().join("expansions.toml")]);
    if let Some(path) = component_contract_path("default_config_template", "package_path") {
        default_config_candidates.push(path);
    }
    default_config_candidates.extend([
        PathBuf::from("/usr/share/wayexpand/expansions.toml"),
        PathBuf::from("/usr/local/share/wayexpand/expansions.toml"),
    ]);
    let default_config_template = default_config_candidates.into_iter().find(|p| p.is_file());
    out.push(Check {
        component: "default_config_template",
        status: if default_config_template.is_some() {
            "pass"
        } else {
            "fail"
        },
        path: default_config_template.map_or_else(
            || "packaged default expansions.toml".into(),
            |p| p.display().to_string(),
        ),
        detail: "bundled starter configuration template available",
    });
    for (id, unit) in [
        ("control_service", "wayexpand-control.service"),
        ("input_method_service", "wayexpand-input-method.service"),
        ("evdev_service", "wayexpand-evdev.service"),
    ] {
        let found = unit_available(unit);
        out.push(Check {
            component: id,
            status: if found {
                "pass"
            } else if id == "evdev_service" {
                "optional"
            } else {
                "fail"
            },
            path: unit.into(),
            detail: if id == "evdev_service" {
                "optional; global capture requires explicit consent"
            } else {
                "user service unit available"
            },
        });
    }
    out.push(active_configuration_check(config_path));
    let contract: toml::Value =
        toml::from_str(include_str!("../../../../installer-components.toml"))
            .expect("checked-in installer component contract must be valid TOML");
    let known: std::collections::BTreeSet<&str> = out.iter().map(|c| c.component).collect();
    if let Some(components) = contract.get("components").and_then(toml::Value::as_table) {
        for (id, declaration) in components {
            if declaration.get("required").and_then(toml::Value::as_bool) == Some(true)
                && !known.contains(id.as_str())
            {
                out.push(Check {
                    component: "contract_implementation",
                    status: "fail",
                    path: id.clone(),
                    detail: "required manifest component has no install-check implementation",
                });
            }
        }
    }
    out
}

fn active_configuration_check(config_path: &Path) -> Check {
    match fs::symlink_metadata(config_path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Check {
            component: "active_configuration",
            status: "not_configured",
            path: config_path.display().to_string(),
            detail: "active configuration is not created yet; setup can create one from the bundled starter template",
        },
        _ if config_path.is_file()
            && wayexpand_core::Config::load_read_only(config_path).is_ok() =>
        {
            Check {
                component: "active_configuration",
                status: "pass",
                path: config_path.display().to_string(),
                detail: "user's active configuration exists and parses",
            }
        }
        _ => Check {
            component: "active_configuration",
            status: "fail",
            path: config_path.display().to_string(),
            detail: "user's active configuration exists but cannot be read or parsed",
        },
    }
}
fn print_report_for_config(title: &str, json: bool, config_path: &Path) -> Result<bool> {
    let rows = checks_for_config(config_path);
    let healthy = rows.iter().all(|r| r.status != "fail");
    let identity = installation_identity();
    if json {
        println!(
            "{}",
            serde_json::json!({"schema":2,"level":"installed","title":title,"ready":healthy,"installation_identity":identity,"checks":rows})
        );
    } else {
        println!("{title}");
        println!(
            "Installation method: CLI={} PATH={} daemon={}",
            identity["cli_method"].as_str().unwrap_or("unknown"),
            identity["path_method"].as_str().unwrap_or("unknown"),
            identity["daemon_method"].as_str().unwrap_or("unknown"),
        );
        if identity["path_shadow_detected"] == true {
            println!("WARNING: PATH resolves a different wayexpand executable than the one running this command.");
            println!(
                "  CLI:  {}",
                identity["cli_executable"].as_str().unwrap_or("unknown")
            );
            println!(
                "  PATH: {}",
                identity["path_executable"].as_str().unwrap_or("not found")
            );
        }
        if identity["mixed_cli_daemon_installation"] == true {
            println!("WARNING: CLI and running daemon belong to different installation roots.");
        }
        for r in &rows {
            print!(
                "{}",
                check_row(r.status, r.component, &format!("{} — {}", r.path, r.detail))
            );
        }
    }
    Ok(healthy)
}
pub(crate) fn install_check(args: Args) -> Result<()> {
    let mut json = false;
    let mut config_path = None;
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => json = true,
            "--config" if config_path.is_none() => {
                config_path = Some(PathBuf::from(
                    args.next().context("--config requires a path")?,
                ));
            }
            _ => bail!("usage: wayexpand install-check [--json] [--config PATH]"),
        }
    }
    let config_path = config_path.unwrap_or_else(wayexpand_core::default_config_path);
    if !print_report_for_config("WayExpand installation audit", json, &config_path)? {
        bail!("installation audit found missing required components")
    }
    Ok(())
}

fn setup_preflight_fields(ready_for_setup: bool) -> (bool, &'static str) {
    let state = if ready_for_setup {
        "ready_to_configure"
    } else {
        "prerequisites_incomplete"
    };
    (ready_for_setup, state)
}

fn activation_is_active(
    setup_backend: &str,
    configured_backend: Option<&str>,
    ibus: &wayexpand_backend_ibus::chain::IbusChainReport,
    daemon: Option<&serde_json::Value>,
) -> bool {
    if setup_backend == "ibus" {
        let selected_and_running = ibus.check("selected").is_some_and(|check| {
            check.state == wayexpand_backend_ibus::chain::IbusCheckState::Pass
        }) && ibus.check("engine").is_some_and(|check| {
            check.state == wayexpand_backend_ibus::chain::IbusCheckState::Pass
        });
        return selected_and_running
            && (ibus.desktop != wayexpand_backend_ibus::chain::IbusDesktop::Gnome
                || ibus.check("gnome-source-active").is_some_and(|check| {
                    check.state == wayexpand_backend_ibus::chain::IbusCheckState::Pass
                }));
    }
    if configured_backend != Some(setup_backend) {
        return false;
    }
    daemon.is_some_and(|status| {
        let source = status.get("source").and_then(serde_json::Value::as_str);
        let expected_source = match setup_backend {
            "evdev" => source == Some("evdev"),
            "input-method" => matches!(source, Some("input-method" | "input-method-v2")),
            _ => false,
        };
        expected_source
            && matches!(
                status.get("state").and_then(serde_json::Value::as_str),
                Some("connected" | "running")
            )
    })
}

/// Whether replacement consent is required and whether it is currently
/// present. Atomic verified routes need no compatibility consent; unknown
/// status remains `None` for the grant rather than looking like a denial.
fn replacement_consent_state(
    setup_backend: &str,
    ibus: &wayexpand_backend_ibus::chain::IbusChainReport,
    daemon: Option<&serde_json::Value>,
) -> (bool, Option<bool>) {
    use wayexpand_backend_ibus::chain::IbusCheckState;
    if setup_backend == "ibus" {
        let granted = ibus.check("consent").and_then(|check| match check.state {
            IbusCheckState::Pass => Some(true),
            IbusCheckState::Fail => Some(false),
            _ => None,
        });
        return (true, granted);
    }
    let atomic_verified = daemon.is_some_and(|status| {
        status
            .get("inject_atomic_replace")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
            && status
                .get("replacement_assurance")
                .and_then(serde_json::Value::as_str)
                == Some("verified")
    });
    if atomic_verified {
        return (false, Some(false));
    }
    let granted = daemon
        .and_then(|status| status.get("compatibility_mode"))
        .and_then(serde_json::Value::as_str)
        .map(|mode| mode != "off");
    (true, granted)
}

/// Choose the first repair that can unblock setup, rather than always
/// printing `setup --apply` when the first failed check requires a different
/// command. This is also serialized for automation clients.
#[derive(Clone, Copy)]
struct SetupActionContext<'a> {
    activation_active: bool,
    /// The selected route was set up before (running or configured). Until
    /// then `setup --apply` performs every route step itself, so a first-time
    /// user is sent there instead of to one of its repair subcommands.
    route_configured: bool,
    setup_backend: &'a str,
    recommendation_backend: &'a str,
    first_run_test_command: Option<&'a str>,
}

fn setup_next_action(
    integration: &[ReadinessCheck],
    operational: &[ReadinessCheck],
    terminal_match: &serde_json::Value,
    installation_ready: bool,
    route_available: bool,
    context: SetupActionContext<'_>,
) -> (String, String) {
    if let Some(identity) = integration
        .iter()
        .find(|check| check.component == "installation_path_identity")
        .map(|check| &check.evidence)
    {
        if identity["cli_method"] == "developer-build"
            && identity["path_method"] != "developer-build"
            && identity["path_shadow_detected"] == true
        {
            let installed_cli = identity["path_executable"]
                .as_str()
                .map(crate::commands::shell_single_quote);
            let command = installed_cli
                .as_deref()
                .map(|path| format!("{path} setup --check"))
                .unwrap_or_else(|| "wayexpand install-check".into());
            return (
                command,
                "This command is running from a developer build, which differs from the installed CLI and running daemon. Use the exact installed executable shown here to check the active installation before applying setup.".into(),
            );
        }
    }
    if context.setup_backend == "evdev" {
        if let Some(check) = operational
            .iter()
            .find(|check| check.component == "evdev_capture_scope" && check.status != "pass")
        {
            if let Some(remediation) = check.evidence["remediation"].as_str() {
                let safety_note = if check.evidence["problem_id"] == "WX-EVDEV-FOCUS-006" {
                    "Do not allowlist `kwin_wayland` or a window title. For immediate use, run `wayexpand-gui --picker --copy-only`, copy the snippet, and paste it in the target app."
                } else if check.evidence["problem_id"] == "WX-EVDEV-SCOPE-001" {
                    "Only add a verified terminal application ID to `settings.terminal_apps`; use Quick Picker to copy and paste meanwhile."
                } else {
                    "Follow the reported problem ID and suggested action; do not allowlist a compositor or window title. Use Quick Picker to copy and paste meanwhile."
                };
                return (
                    remediation.to_owned(),
                    format!(
                        "{}. {safety_note}",
                        check.detail.trim().trim_end_matches('.')
                    ),
                );
            }
        }
    }
    if context.setup_backend == "evdev" && terminal_match["status"] == "fail" {
        if let Some(remediation) = terminal_match["remediation"].as_str() {
            return (
                remediation.to_owned(),
                terminal_match["detail"]
                    .as_str()
                    .unwrap_or("The running daemon did not pass the terminal matching check.")
                    .to_owned(),
            );
        }
    }
    // An existing route is preserved by `setup` unless the user explicitly
    // chooses the recommendation. Do not tell them to repair IBus when the
    // activation command below will still configure a different backend.
    if context.route_configured
        && context.setup_backend == context.recommendation_backend
        && context.recommendation_backend == "ibus"
    {
        if let Some(check) = integration.iter().find(|check| {
            check.component.starts_with("ibus_route:")
                && check.status == "fail"
                && check.evidence["remediation"].as_str().is_some()
        }) {
            return (
                check.evidence["remediation"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                check.detail.clone(),
            );
        }
    }
    if !installation_ready {
        return (
            "wayexpand install-check".into(),
            "Required installation artifacts are missing; inspect the failed components and install or repair the package before activation.".into(),
        );
    }
    if !route_available {
        return (
            "wayexpand setup --apply".into(),
            "No policy-allowed input route is ready; setup will report the missing route prerequisite.".into(),
        );
    }
    if context.activation_active {
        if let Some(command) = context.first_run_test_command {
            return (
                command.to_owned(),
                "The selected input route is already running. Test a harmless trigger in the application you want to use; confirm the visible replacement there. Setup status alone does not verify application insertion.".into(),
            );
        }
        return (
            "wayexpand-gui".into(),
            "The route is already running. Open WayExpand, go to Test your first expansion, and choose Create test snippet. Then test it in the application you want to use; this uses a harmless tutorial, not one of your private snippets.".into(),
        );
    }
    let command = if context.setup_backend == "unavailable" {
        "wayexpand setup --apply".to_owned()
    } else {
        format!(
            "wayexpand setup --backend {} --apply",
            context.setup_backend
        )
    };
    (
        command,
        format!(
            "Activate the {} route; real application insertion still requires a separate test.",
            context.setup_backend
        ),
    )
}

/// Make setup's copyable next-step commands work when the user launched the
/// CLI by absolute path because its install directory is not on PATH.
pub(crate) fn make_cli_command_runnable(command: String) -> String {
    let Ok(current_executable) = env::current_exe() else {
        return command;
    };
    let path_directories = env::var_os("PATH")
        .map(|path| env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default();
    make_cli_command_runnable_from(command, &current_executable, &path_directories)
}

fn make_cli_command_runnable_from(
    command: String,
    current_executable: &Path,
    path_directories: &[PathBuf],
) -> String {
    let (binary, remainder) = if let Some(remainder) = command.strip_prefix("wayexpand ") {
        ("wayexpand", format!(" {remainder}"))
    } else if command == "wayexpand" {
        ("wayexpand", String::new())
    } else if let Some(remainder) = command.strip_prefix("wayexpand-gui ") {
        ("wayexpand-gui", format!(" {remainder}"))
    } else if command == "wayexpand-gui" {
        ("wayexpand-gui", String::new())
    } else {
        return command;
    };

    let executable = if binary == "wayexpand" {
        if current_executable
            .file_name()
            .and_then(|name| name.to_str())
            != Some("wayexpand")
        {
            return command;
        }
        current_executable.to_path_buf()
    } else {
        let Some(directory) = current_executable.parent() else {
            return command;
        };
        directory.join(binary)
    };
    if !fs::metadata(&executable)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    {
        return command;
    }

    let canonical_executable = fs::canonicalize(&executable).unwrap_or_else(|_| executable.clone());
    let available_by_name = path_directories.iter().any(|directory| {
        let candidate = directory.join(binary);
        fs::canonicalize(candidate).is_ok_and(|candidate| candidate == canonical_executable)
    });
    if available_by_name {
        return command;
    }

    format!(
        "{}{}",
        crate::commands::shell_single_quote(&executable.to_string_lossy()),
        remainder
    )
}

pub(crate) fn setup_check(json: bool, details: bool) -> Result<()> {
    let rows = checks();
    let caps = wayexpand_backend_selection::probe_capabilities();
    let policy = crate::doctor::policy::load_policy()?;
    // Setup can provision a missing registry entry. Prefer filesystem and
    // executable evidence here so the preflight does not start an IBus client
    // merely to decide whether IBus is a possible setup route.
    let ibus = wayexpand_backend_ibus::readiness();
    let recommendation = crate::setup::recommended_setup_backend_with_ibus(&caps, ibus, &policy);
    let route_plan = wayexpand_backend_selection::plan_routes(&caps, ibus, |route| {
        wayexpand_backend_selection::route_allowed_by_policy(&policy, route)
    });
    let ibus_report = wayexpand_backend_ibus::chain::diagnose();
    let ibus_readiness = ibus_report.readiness();
    let first_run_test_trigger =
        wayexpand_core::Config::load_read_only(wayexpand_core::default_config_path())
            .map(|loaded| loaded.config)
            .ok()
            .and_then(|config| crate::commands::system::setup_test_trigger(&config));
    let first_run_test_available = first_run_test_trigger.is_some();
    let daemon_status_response = crate::doctor::status::read_daemon_status().ok();
    let configured_backend = daemon_status_response.as_deref().and_then(|response| {
        crate::commands::system::existing_setup_backend_from_status(response, &policy, &caps)
    });
    let setup_backend = configured_backend.unwrap_or(recommendation.backend.as_str());
    let daemon_status = daemon_status_response
        .as_deref()
        .and_then(|response| crate::doctor::status::status_as_json(response).ok());
    let terminal_only_runtime = daemon_status
        .as_ref()
        .and_then(|status| status.get("terminal_apps_only"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let terminal_match = terminal_match_self_test(daemon_status.as_ref(), terminal_only_runtime);
    let integration = integrated_checks(&ibus_report);
    let operational = operational_checks(&ibus_readiness, daemon_status.as_ref());
    let installed = rows.iter().all(|r| r.status != "fail");
    // This means a policy-allowed route candidate exists. It does not mean
    // that its integration is active or that the route can currently match.
    let route_available = configured_backend.is_some() || recommendation.backend != "unavailable";
    let terminal_match_required = terminal_only_runtime;
    let terminal_match_ok = terminal_match
        .get("status")
        .and_then(|value| value.as_str())
        == Some("pass");
    let ready = installed && route_available && (!terminal_match_required || terminal_match_ok);
    let (ready_for_setup, preflight_state) = setup_preflight_fields(ready);
    let activation_active = activation_is_active(
        setup_backend,
        configured_backend,
        &ibus_report,
        daemon_status.as_ref(),
    );
    let manual_test_command = first_run_test_trigger.as_deref().map(|trigger| {
        make_cli_command_runnable(format!(
            "wayexpand debug --test {}",
            crate::commands::shell_single_quote(trigger)
        ))
    });
    let test_preview_command = first_run_test_trigger.as_deref().map(|trigger| {
        make_cli_command_runnable(format!(
            "wayexpand preview {}",
            crate::commands::shell_single_quote(trigger)
        ))
    });
    let route_configured = activation_active || configured_backend == Some(setup_backend);
    // WX-1229D-10: what persists on disk, independent of whether the
    // service runs or the input source is selected right now.
    let persistent = PersistentSetup {
        services_enabled: {
            let inventory = crate::services::ServiceInventory::probe();
            crate::services::UserService::ALL
                .iter()
                .any(|service| inventory.state(*service).enabled)
        },
        awaiting_logout: wayexpand_core::gnome_ibus_setup_resume_pending(
            &wayexpand_core::default_config_path(),
        ),
        ibus_registered: ibus_user_setup_evidence(&ibus_report),
    };
    let (next_action, next_action_reason) = setup_next_action(
        &integration,
        &operational,
        &terminal_match,
        installed,
        route_available,
        SetupActionContext {
            activation_active,
            route_configured,
            setup_backend,
            recommendation_backend: recommendation.backend.as_str(),
            first_run_test_command: manual_test_command.as_deref(),
        },
    );
    let next_action = make_cli_command_runnable(next_action);
    let activation_command = make_cli_command_runnable(if setup_backend == "unavailable" {
        "wayexpand setup --apply".to_owned()
    } else {
        format!("wayexpand setup --backend {setup_backend} --apply")
    });
    let activation_state = if activation_active {
        "running"
    } else if configured_backend == Some(setup_backend) {
        "configured"
    } else {
        "not_configured"
    };
    let (consent_required, consent_granted) =
        replacement_consent_state(setup_backend, &ibus_report, daemon_status.as_ref());
    let consent_summary = match (consent_required, consent_granted) {
        (false, _) => "not required by verified atomic replacement",
        (true, Some(true)) => "granted",
        (true, Some(false)) => "not granted",
        (true, None) => "unknown",
    };
    let recommended_route_command = configured_backend
        .filter(|backend| *backend != recommendation.backend.as_str())
        .map(|_| "wayexpand setup --mode recommended --apply".to_owned())
        .map(make_cli_command_runnable);
    if json {
        println!(
            "{}",
            serde_json::json!({
            "schema":2, "title":"WayExpand setup readiness",
                // Keep `ready` as a compatibility alias. It means only that
                // setup can be attempted; it has never verified a real-app
                // insertion. The explicit fields prevent JSON consumers from
                // treating preflight readiness as operational success.
                "ready":ready, "ready_for_setup":ready_for_setup, "setup_preflight_state":preflight_state,
                "readiness_levels":{
                    "installed":{"status":if installed {"pass"} else {"fail"},"checks":rows.iter().map(|row| serde_json::json!({"component":row.component,"status":row.status,"path":row.path,"detail":row.detail})).collect::<Vec<_>>()},
                    "integrated":{"status":integrated_readiness_status(&integration),"checks":integration},
                    "operational":{"status":if operational.iter().any(|check| check.component == "daemon_runtime" && check.status == "pass") || operational.iter().any(|check| check.component == "ibus_engine" && check.status == "pass") {"partial"} else {"not_ready"},"checks":operational},
                    "target_insertion":{"status":"not_tested","verified":false},
                    "terminal_matching_self_test":&terminal_match,
                },
                "installation_ready":installed,
                "route_available":route_available,
                // Compatibility alias; unlike readiness_levels, this only
                // means a route candidate exists and setup can select it.
                "route_ready":route_available,
                "installation_checks":rows,
                "desktop":{"session":crate::doctor::backends::session_description(),"recommended_input":recommendation.label,"recommended_backend":recommendation.backend,"recommended_route_command":recommended_route_command.as_deref(),"configured_backend":configured_backend,"setup_backend":setup_backend,"setup_backend_reason":if configured_backend.is_some() {"preserve_configured_route"} else {"automatic_recommendation"},"reason":recommendation.detail},
                "route_assessments":route_plan.routes.iter().map(|planned| serde_json::json!({
                    "id":planned.contract.id,
                    "standing":planned.standing.as_str(),
                    "reason":planned.reason,
                    "assessment":&planned.assessment,
                })).collect::<Vec<_>>(),
            "ibus_runtime":ibus_readiness,
                "terminal_matching_self_test":&terminal_match,
                "next_action":{"command":next_action,"reason":next_action_reason},
                "activation":{"state":activation_state,"detail":match activation_state {"running" => "input route process is running; this does not prove matching or application insertion", "configured" => "input route is configured but is not running", _ => "input route is not configured"},"required":!activation_active,"active":activation_active,"command":activation_command,"real_insertion_verified":false,"consent_required":consent_required,"consent_granted":consent_granted},
                "expansion_evidence":{"pattern_match":"not_tested","application_delivery":"not_tested","matcher_preview_proves_application_delivery":false},
                // This command is the test itself. Setup activation is
                // reported separately above so automation cannot mistake
                // configuring a route for proving application insertion.
                "first_run_test":{"command":manual_test_command,"manual_command":manual_test_command,"preview_command":test_preview_command,"selection":"enabled global static snippet selected by first-run order; the command and preview identify the exact trigger","available":first_run_test_available,"real_application_confirmation_required":true,"verified":false}
            })
        );
    } else if !details {
        println!(
            "{}",
            concise_setup_check(
                &next_action,
                &next_action_reason,
                ready,
                activation_active,
                persistent.state(route_configured)
            )
        );
    } else {
        println!("WayExpand Setup Check\n\nNext action: {next_action}");
        println!(
            "{}\n",
            crate::help::wrap(&next_action_reason, 8, crate::help::WIDTH)
        );
        println!("Evidence: installed artifacts:");
        for r in &rows {
            print!("{}", check_row(r.status, r.component, &r.path));
        }
        if setup_backend == "ibus" {
            println!("\nIntegration:");
        } else {
            println!(
                "\nIntegration (IBus checks describe an alternative route; selected route: {setup_backend}):"
            );
        }
        for check in &integration {
            print!(
                "{}",
                check_row(&check.status, &check.component, &check.detail)
            );
            if check.component == "installation_path_identity" {
                println!(
                    "                 CLI installation method: {}",
                    check.evidence["cli_method"].as_str().unwrap_or("unknown")
                );
                println!(
                    "                 PATH installation method: {}",
                    check.evidence["path_method"].as_str().unwrap_or("unknown")
                );
                println!(
                    "                 Daemon installation method: {}",
                    check.evidence["daemon_method"]
                        .as_str()
                        .unwrap_or("unknown")
                );
                println!(
                    "                 CLI: {}",
                    check.evidence["cli_executable"]
                        .as_str()
                        .unwrap_or("unknown")
                );
                println!(
                    "                 PATH: {}",
                    check.evidence["path_executable"]
                        .as_str()
                        .unwrap_or("not found")
                );
                println!(
                    "                 Daemon: {}",
                    check.evidence["daemon_executable"]
                        .as_str()
                        .unwrap_or("not running")
                );
            }
        }
        println!("\nOperational:");
        for check in &operational {
            print!(
                "{}",
                check_row(&check.status, &check.component, &check.detail)
            );
        }
        println!("\nTerminal matching self-test:");
        print!(
            "{}",
            check_row(
                terminal_match["status"].as_str().unwrap_or("unknown"),
                "terminal_matching",
                terminal_match["detail"]
                    .as_str()
                    .unwrap_or("could not evaluate terminal matching"),
            )
        );
        println!();
        for (label, value) in [
            ("Desktop:", crate::doctor::backends::session_description().to_string()),
            (
                "Recommended:",
                format!("{} ({})", recommendation.label, recommendation.detail),
            ),
            (
                "Configured route:",
                configured_backend.unwrap_or("none").to_owned(),
            ),
            (
                "Setup will use:",
                if configured_backend.is_some() {
                    format!("existing {setup_backend}")
                } else {
                    format!("recommended {setup_backend}")
                },
            ),
            ("Activation command:", activation_command.clone()),
            (
                "Input route:",
                match activation_state {
                    "running" => "process running; matching and application insertion are separate checks",
                    "configured" => "configured; not running",
                    _ => "not configured",
                }
                .to_owned(),
            ),
            ("Replacement consent:", consent_summary.to_owned()),
            (
                "Switch route:",
                recommended_route_command
                    .as_deref()
                    .unwrap_or("not needed")
                    .to_owned(),
            ),
            (
                "Preflight:",
                if ready {
                    "ready to configure"
                } else {
                    "prerequisites incomplete"
                }
                .to_owned(),
            ),
            ("Pattern match:", "NOT TESTED".to_owned()),
            ("Application insertion:", "NOT TESTED".to_owned()),
            (
                "Test command:",
                manual_test_command.clone().unwrap_or_else(|| {
                    "not available; create a harmless global static snippet in the GUI".into()
                }),
            ),
            (
                "Preview command:",
                test_preview_command.clone().unwrap_or_else(|| {
                    "not available until a testable snippet exists".into()
                }),
            ),
            (
                "First run:",
                if first_run_test_available {
                    "review the preview, then run the test command in a disposable text field and confirm the visible replacement"
                } else {
                    "open WayExpand → Test your first expansion → Create test snippet, then test it in the app you want to use"
                }
                .to_owned(),
            ),
        ] {
            print!("{}", labelled_row(label, &value));
        }
        print!(
            "{}",
            crate::help::wrap(
                "Preflight does not grant raw-input/portal consent or verify target-app insertion.",
                0,
                crate::help::WIDTH,
            )
        );
    }
    if !ready {
        if details || json {
            bail!("setup prerequisites are incomplete; see the failed checks")
        } else if persistent.state(route_configured) == SetupState::NotSetUp {
            bail!("WayExpand is not set up yet; run the command shown above")
        } else {
            bail!("setup prerequisites are incomplete; run `wayexpand setup --check --details` for the failed check")
        }
    }
    Ok(())
}

/// Setup evidence that persists across logins, read without relying on a
/// running service or the input source selected right now (WX-1229D-10).
#[derive(Clone, Copy, Debug, Default)]
struct PersistentSetup {
    /// A WayExpand user service is enabled.
    services_enabled: bool,
    /// A GNOME IBus setup was applied and waits for the user to log out.
    awaiting_logout: bool,
    /// The WayExpand IBus engine is installed and registered with IBus
    /// (selected or not).
    ibus_registered: bool,
}

/// How far setup got, for the one-line summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SetupState {
    /// Nothing WayExpand set up is present.
    NotSetUp,
    /// Applied; finishes after the user logs out and back in.
    AwaitingLogout,
    /// Set up before (an enabled service or the registered IBus engine),
    /// but not active now: stopped, or another input source is selected.
    ConfiguredInactive,
    /// The live route is the configured one.
    Configured,
}

impl PersistentSetup {
    fn state(self, route_configured: bool) -> SetupState {
        if self.awaiting_logout {
            SetupState::AwaitingLogout
        } else if route_configured {
            SetupState::Configured
        } else if self.services_enabled || self.ibus_registered {
            SetupState::ConfiguredInactive
        } else {
            SetupState::NotSetUp
        }
    }
}

/// Whether this user set the IBus route up, as opposed to a package having
/// installed the component system-wide. On GNOME that is WayExpand in the
/// user's input sources; elsewhere the registered component is all there is.
fn ibus_user_setup_evidence(report: &wayexpand_backend_ibus::chain::IbusChainReport) -> bool {
    use wayexpand_backend_ibus::chain::IbusCheckState;
    match report
        .check("gnome-source-registered")
        .map(|check| check.state)
    {
        Some(IbusCheckState::Pass) => true,
        Some(IbusCheckState::Skip) | None => {
            let readiness = report.readiness();
            readiness.registered && readiness.component_installed
        }
        Some(_) => false,
    }
}

fn concise_setup_check(
    next_action: &str,
    reason: &str,
    ready: bool,
    running: bool,
    setup: SetupState,
) -> String {
    // A pending continuation does not show whether the logout already
    // happened (it records the configuration, not a login), so the message
    // covers both stages and `wayexpand setup` resumes it either way.
    let next_action = if matches!(setup, SetupState::AwaitingLogout) && !(ready && running) {
        "wayexpand setup"
    } else {
        next_action
    };
    let state = match setup {
        _ if ready && running => "Set up and running — try a snippet to confirm",
        SetupState::AwaitingLogout => {
            "Almost set up — log out and back in if you have not yet, then run the command below to finish"
        }
        SetupState::NotSetUp if !running => "Not set up yet — the command below does it",
        SetupState::ConfiguredInactive if !running => {
            "Set up before, but not active now — the command below turns it back on"
        }
        _ if ready => "Ready to configure",
        _ => "Needs attention",
    };
    format!(
        "WayExpand setup check\n\n{state}\nNext: {next_action}\n{}\n\nThis check did not insert text into an application.\nFor the full report, run `wayexpand setup --check --details` (or `--json`).\n",
        crate::help::wrap(reason, 6, crate::help::WIDTH)
    )
}

/// Width of the status column in `setup --check` rows, including
/// "NOT CONFIGURED" and a separating space.
const CHECK_STATUS_COLUMN: usize = 16;

/// One `setup --check` row: status, check name and detail on one line when
/// it fits in 80 columns, otherwise the detail wrapped under the name.
fn check_row(status: &str, component: &str, detail: &str) -> String {
    let status = status.to_uppercase().replace('_', " ");
    let status_column = (CHECK_STATUS_COLUMN - 1).max(status.chars().count());
    let component_column = (CHECK_STATUS_COLUMN + 4).max(2 + status_column + 1);
    let head = format!("  {status:<status_column$} {component}");
    let one_line = format!("{head} — {detail}");
    if one_line.chars().count() <= crate::help::WIDTH {
        return format!("{one_line}\n");
    }
    format!(
        "{head}\n{}",
        crate::help::wrap(detail, component_column, crate::help::WIDTH)
    )
}

/// A `Label: value` summary line, the value wrapped under itself.
fn labelled_row(label: &str, value: &str) -> String {
    const MIN_COLUMN: usize = 13;
    // Longer labels are used by setup preflight. Keep at least one separating
    // space after the label instead of slicing the wrapped value at a fixed
    // byte offset that can land inside the label's display column.
    let column = MIN_COLUMN.max(label.chars().count() + 1);
    let wrapped = crate::help::wrap(value, column, crate::help::WIDTH);
    format!(
        "{label:<column$}{}",
        wrapped.get(column..).unwrap_or_default()
    )
}

/// Exercise the actual matching engine under terminal-only admission. This
/// catches regressions where the daemon is alive but terminal scoping or the
/// configured terminal application list prevents every expansion from
/// matching. No command-backed snippets are executed and no output is sent.
fn terminal_match_self_test(
    daemon_status: Option<&serde_json::Value>,
    terminal_only_runtime: bool,
) -> serde_json::Value {
    if terminal_only_runtime {
        // Do not send a command that may not exist to an older daemon. In
        // particular, older control servers can return a status string that
        // looks like malformed JSON, obscuring the real CLI/daemon mismatch.
        if daemon_status.is_some_and(|status| !daemon_build_matches_cli(status)) {
            return stale_daemon_terminal_match_report(daemon_status);
        }
        let response =
            crate::control_operation(wayexpand_core::DaemonOperation::TerminalMatchSelfTest);
        return parse_terminal_match_self_test(response, daemon_status);
    }
    let config_path = wayexpand_core::default_config_path();
    let configuration_source = "cli_default_path";
    // The daemon resolves terminal_apps and raw_capture_apps across the
    // snippet layers; test the library it serves.
    let config = match crate::errors::load_effective_config(&config_path) {
        Ok(config) => config,
        Err(error) => {
            return serde_json::json!({
                "status":"fail",
                "detail":format!("configuration could not be loaded: {error:#}"),
                "configuration_path":config_path,
                "configuration_source":configuration_source,
            })
        }
    };
    let mut report = terminal_match_self_test_for(&config);
    report["configuration_path"] = serde_json::json!(config_path);
    report["configuration_source"] = serde_json::json!(configuration_source);
    report
}

fn daemon_build_matches_cli(status: &serde_json::Value) -> bool {
    crate::doctor::status::build_identities_match(
        status
            .get("daemon_commit")
            .and_then(serde_json::Value::as_str),
        status
            .get("daemon_version")
            .and_then(serde_json::Value::as_str),
        crate::build_info::COMMIT,
        crate::build_info::VERSION,
    )
}

fn stale_daemon_terminal_match_report(
    daemon_status: Option<&serde_json::Value>,
) -> serde_json::Value {
    let mut report = serde_json::json!({
        "status": "fail",
        "problem_id": "WX-VERSION-001",
        "detail": "the running daemon is from a different or unverifiable build; its terminal matcher was not tested",
        // Setup preflight is read-only. Let the user inspect the restart or
        // rollback plan before any installation or service state changes.
        "remediation": "wayexpand upgrade --check",
        "configuration_source": "not_tested_stale_daemon"
    });
    if let Some(status) = daemon_status {
        if let Some(path) = status.get("config_active_path") {
            report["configuration_path"] = path.clone();
        }
        if let Some(commit) = status.get("daemon_commit") {
            report["daemon_commit"] = commit.clone();
        }
        if let Some(version) = status.get("daemon_version") {
            report["daemon_version"] = version.clone();
        }
    }
    report
}

fn parse_terminal_match_self_test(
    response: Result<String>,
    daemon_status: Option<&serde_json::Value>,
) -> serde_json::Value {
    let mut report = match response {
        Ok(response) => serde_json::from_str::<serde_json::Value>(&response).unwrap_or_else(|_| {
            serde_json::json!({
                "status":"fail",
                "detail":"the daemon returned an invalid terminal matching self-test response"
            })
        }),
        Err(error) => serde_json::json!({
            "status":"fail",
            "detail":format!("the live daemon matcher could not be checked: {error}")
        }),
    };
    if !matches!(
        report.get("status").and_then(serde_json::Value::as_str),
        Some("pass" | "fail")
    ) {
        report = serde_json::json!({
            "status":"fail",
            "detail":"the daemon returned an invalid terminal matching self-test status"
        });
    }
    report["configuration_source"] = serde_json::json!("daemon_live_matcher");
    if let Some(path) = daemon_status.and_then(|status| status.get("config_active_path")) {
        report["configuration_path"] = path.clone();
    }
    report
}

fn terminal_match_self_test_for(config: &wayexpand_core::Config) -> serde_json::Value {
    let raw_capture_apps = if config.settings.raw_capture_fallback_enabled {
        config.settings.raw_capture_apps.as_slice()
    } else {
        &[]
    };
    if config.settings.terminal_apps.is_empty() && raw_capture_apps.is_empty() {
        return serde_json::json!({"status":"not_applicable","detail":"no app identifiers are configured for the app-scoped evdev route"});
    }
    let mut engine = match wayexpand_core::ExpansionEngine::new(config.clone()) {
        Ok(engine) => engine,
        Err(error) => {
            return serde_json::json!({"status":"fail","detail":format!("matcher could not be built: {error}")})
        }
    };
    engine.set_terminal_apps_only(true);
    for terminal_filter in config
        .settings
        .terminal_apps
        .iter()
        .chain(raw_capture_apps.iter())
    {
        let app_id = terminal_filter
            .strip_prefix("app_id_exact:")
            .or_else(|| terminal_filter.strip_prefix("app_id_glob:"))
            .unwrap_or(terminal_filter);
        let app_id = if terminal_filter.starts_with("app_id_glob:") {
            app_id.replace('*', "terminal").replace('?', "x")
        } else {
            app_id.to_owned()
        };
        for expansion in config
            .expansion
            .iter()
            .filter(|item| item.is_keyboard_matchable() && item.command.is_none())
        {
            engine.process(wayexpand_core::InputEvent::Reset);
            engine.process(wayexpand_core::InputEvent::WindowChanged(Some(
                wayexpand_core::WindowContext {
                    app_id: Some(app_id.clone()),
                    ..Default::default()
                },
            )));
            let mut matches = Vec::new();
            for character in expansion.trigger.chars() {
                matches.extend(
                    engine.process(wayexpand_core::InputEvent::Text(character.to_string())),
                );
            }
            matches.extend(engine.process(wayexpand_core::InputEvent::Delimiter(' ')));
            if matches
                .iter()
                .any(|matched| matched.trigger.as_ref() == expansion.trigger)
            {
                return serde_json::json!({"status":"pass","detail":"a configured static expansion matched through app-scoped evdev admission","terminal_application_count":config.settings.terminal_apps.len(),"raw_capture_application_count":config.settings.raw_capture_apps.len()});
            }
        }
    }
    serde_json::json!({"status":"fail","detail":"no enabled static expansion matched for any configured evdev-owned application under app-scoped admission","terminal_application_count":config.settings.terminal_apps.len(),"raw_capture_application_count":config.settings.raw_capture_apps.len()})
}
pub(crate) fn repair(args: Args) -> Result<()> {
    let mut check = false;
    let mut apply = false;
    let mut json = false;
    let mut gnome_input_source = false;
    for arg in args {
        match arg.as_str() {
            "--check" => check = true,
            "--apply" => apply = true,
            "--json" => json = true,
            "--gnome-input-source" => gnome_input_source = true,
            _ => bail!(
                "usage: wayexpand repair --check|--apply [--json] | --gnome-input-source [--json]"
            ),
        }
    }
    if gnome_input_source {
        if check || apply {
            bail!("`--gnome-input-source` is a direct repair action; do not combine it with --check or --apply");
        }
        crate::setup_ibus::repair_gnome_input_source()?;
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "schema": 1,
                    "repair": "gnome-input-source",
                    "state": "pass",
                    "source_configuration": "pass",
                    "operational_readiness": "unknown",
                    "detail": "GNOME source is registered and active; real-field input still requires verification"
                })
            );
        } else {
            println!("WayExpand is registered and selected as GNOME's current IBus input source.");
            println!("Input from a normal text field has not been tested by this repair.");
        }
        return Ok(());
    }
    if check == apply {
        bail!("choose exactly one of --check or --apply")
    }
    let unit_dir = config_home().join("systemd/user");
    let source = current().join("systemd");
    let mut repairs = Vec::new();
    for unit in [
        "wayexpand-control.service",
        "wayexpand-input-method.service",
    ] {
        let dst = unit_dir.join(unit);
        let src = source.join(unit);
        // `exists()` follows symlinks, so a dangling link would be offered
        // as a repair that `--apply` then fails to create (EEXIST). Only
        // offer a link where nothing, not even a broken link, occupies the
        // path; replacing an existing entry is not an automatic repair.
        if fs::symlink_metadata(&dst).is_err() && src.is_file() {
            repairs.push((src, dst));
        }
    }
    if apply {
        fs::create_dir_all(&unit_dir)?;
        for (src, dst) in &repairs {
            std::os::unix::fs::symlink(src, dst)?;
        }
        if !repairs.is_empty() {
            let status =
                crate::setup::run_setup_command("systemctl", &["--user", "daemon-reload"])?;
            if !status.success() {
                bail!("systemd user manager rejected daemon-reload; created unit links remain available for inspection")
            }
        }
    }
    if json {
        println!(
            "{}",
            serde_json::json!({"schema":1,"mode":if apply{"apply"}else{"check"},"repairs":repairs.iter().map(|(_,dst)|serde_json::json!({"component":dst.file_name().unwrap_or_default().to_string_lossy(),"path":dst,"status":if apply{"repaired"}else{"available"}})).collect::<Vec<_>>(),"consent_required": ["raw evdev access","remote desktop portal access","IBus engine selection"]})
        );
    } else if repairs.is_empty() {
        println!("No automatic repairs are available.");
    } else {
        for (_, dst) in &repairs {
            println!(
                "{} {}",
                if apply {
                    "Repaired"
                } else {
                    "Repair available:"
                },
                dst.display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn recovery_commands_resolve_cli_and_gui_beside_a_path_without_path() {
        use std::{fs, path::PathBuf, time::SystemTime};

        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "wayexpand-executable-path-{}-{unique}",
            std::process::id()
        ));
        let install = root.join("Way Expand Install");
        fs::create_dir_all(&install).unwrap();
        let cli = install.join("wayexpand");
        let gui = install.join("wayexpand-gui");
        fs::write(&cli, "cli").unwrap();
        fs::write(&gui, "gui").unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&gui, fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(
            super::make_cli_command_runnable_from("wayexpand doctor".into(), &cli, &[],),
            format!("'{}' doctor", cli.display())
        );
        assert_eq!(
            super::make_cli_command_runnable_from("wayexpand-gui --picker".into(), &cli, &[],),
            format!("'{}' --picker", gui.display())
        );
        assert_eq!(
            super::make_cli_command_runnable_from(
                "wayexpand doctor".into(),
                &cli,
                &[PathBuf::from(&install)],
            ),
            "wayexpand doctor"
        );
        fs::set_permissions(&gui, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            super::make_cli_command_runnable_from("wayexpand-gui --picker".into(), &cli, &[],),
            "wayexpand-gui --picker"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn setup_check_rows_fit_80_columns_and_align_their_details() {
        let short = super::check_row("pass", "cli", "/usr/bin/wayexpand");
        assert_eq!(short, "  PASS            cli — /usr/bin/wayexpand\n");
        let long = super::check_row(
            "not_tested",
            "target_insertion",
            "setup preflight never claims successful insertion; run the interactive desktop integration test",
        );
        let lines: Vec<&str> = long.lines().collect();
        assert_eq!(lines[0], "  NOT TESTED      target_insertion");
        for line in &lines[1..] {
            assert!(line.starts_with(&" ".repeat(20)), "{line:?}");
            assert!(line.chars().count() <= crate::help::WIDTH, "{line:?}");
        }
        let unavailable = super::check_row("unavailable", "daemon_runtime", "x");
        assert!(
            unavailable.starts_with("  UNAVAILABLE     daemon_runtime"),
            "{unavailable:?}"
        );
        let not_configured = super::check_row("not_configured", "active_configuration", "x");
        assert!(
            not_configured.starts_with("  NOT CONFIGURED  active_configuration"),
            "{not_configured:?}"
        );
        let unverified = super::check_row(
            "submitted_unverified",
            "ibus_output_emission",
            "the backend signaled output, but target insertion remains unknown; inspect the target application before retrying this operation",
        );
        let lines: Vec<&str> = unverified.lines().collect();
        assert_eq!(lines[0], "  SUBMITTED UNVERIFIED ibus_output_emission");
        assert!(lines[1].starts_with(&" ".repeat(23)), "{:?}", lines[1]);
        let row = super::labelled_row("Recommended:", &"word ".repeat(30));
        for line in row.lines().skip(1) {
            assert!(line.starts_with(&" ".repeat(13)), "{line:?}");
        }
        assert!(row.starts_with("Recommended: word"));
    }

    #[test]
    fn concise_setup_check_reports_one_action_and_keeps_runtime_test_separate() {
        use super::SetupState::*;
        let check = super::concise_setup_check;
        let summary = check(
            "wayexpand upgrade --check",
            "The running daemon has a different build.",
            false,
            false,
            Configured,
        );
        assert!(check(
            "wayexpand debug --test ';;hello'",
            "running",
            true,
            true,
            Configured
        )
        .contains("Set up and running"));
        assert!(check(
            "wayexpand setup --apply",
            "not yet",
            true,
            false,
            Configured
        )
        .contains("Ready to configure"));
        assert!(check(
            "wayexpand setup --apply",
            "first run",
            false,
            false,
            NotSetUp
        )
        .contains("Not set up yet"));
        // WX-1229D-10: a route set up before is never "not set up".
        let inactive = check(
            "wayexpand setup --apply",
            "stopped",
            false,
            false,
            ConfiguredInactive,
        );
        assert!(inactive.contains("not active now"), "{inactive}");
        assert!(!inactive.contains("Not set up"));
        let waiting = check(
            "wayexpand ibus select",
            "logout",
            false,
            false,
            AwaitingLogout,
        );
        assert!(waiting.contains("if you have not yet"), "{waiting}");
        assert!(waiting.contains("Next: wayexpand setup\n"), "{waiting}");
        assert!(summary.contains("Needs attention"));
        assert!(summary.contains("Next: wayexpand upgrade --check"));
        assert!(summary.contains("did not insert text"));
        assert!(summary.contains("setup --check --details"));
        assert!(!summary.contains("Evidence: installed artifacts"));
    }

    /// WX-1229D-10: persistent evidence decides whether setup happened; an
    /// unselected IBus input source or a stopped service is not "missing".
    #[test]
    fn persistent_evidence_distinguishes_inactive_from_missing() {
        use super::{PersistentSetup, SetupState};
        let none = PersistentSetup::default();
        assert_eq!(none.state(false), SetupState::NotSetUp);
        assert_eq!(none.state(true), SetupState::Configured);
        let registered = PersistentSetup {
            ibus_registered: true,
            ..none
        };
        assert_eq!(registered.state(false), SetupState::ConfiguredInactive);
        let enabled = PersistentSetup {
            services_enabled: true,
            ..none
        };
        assert_eq!(enabled.state(false), SetupState::ConfiguredInactive);
        let waiting = PersistentSetup {
            awaiting_logout: true,
            ..none
        };
        assert_eq!(waiting.state(true), SetupState::AwaitingLogout);
    }

    use super::*;

    #[test]
    fn setup_preflight_fields_distinguish_ready_from_incomplete_prerequisites() {
        assert_eq!(setup_preflight_fields(true), (true, "ready_to_configure"));
        assert_eq!(
            setup_preflight_fields(false),
            (false, "prerequisites_incomplete")
        );
    }

    #[test]
    fn setup_check_tests_an_active_route_instead_of_reapplying_it() {
        let terminal_match = serde_json::json!({"status": "pass"});
        let (command, reason) = setup_next_action(
            &[],
            &[],
            &terminal_match,
            true,
            true,
            SetupActionContext {
                activation_active: true,
                route_configured: true,
                setup_backend: "evdev",
                recommendation_backend: "ibus",
                first_run_test_command: Some("wayexpand debug --test ';hello'"),
            },
        );
        assert_eq!(command, "wayexpand debug --test ';hello'");
        assert!(reason.contains("already running"));
        assert!(reason.contains("does not verify application insertion"));

        let (command, reason) = setup_next_action(
            &[],
            &[],
            &terminal_match,
            true,
            true,
            SetupActionContext {
                activation_active: true,
                route_configured: true,
                setup_backend: "evdev",
                recommendation_backend: "ibus",
                first_run_test_command: None,
            },
        );
        assert_eq!(command, "wayexpand-gui");
        assert!(reason.contains("Test your first expansion"));
        assert!(reason.contains("Create test snippet"));

        let (command, reason) = setup_next_action(
            &[],
            &[],
            &terminal_match,
            true,
            true,
            SetupActionContext {
                activation_active: false,
                route_configured: true,
                setup_backend: "evdev",
                recommendation_backend: "ibus",
                first_run_test_command: Some("wayexpand debug --test ';hello'"),
            },
        );
        assert_eq!(command, "wayexpand setup --backend evdev --apply");
        assert!(reason.contains("Activate the evdev route"));
    }

    /// A first-time user, before the IBus route was ever set up, is sent to
    /// `setup --apply` (which registers the input source itself), not to
    /// one of its repair subcommands.
    #[test]
    fn a_first_setup_is_sent_to_setup_not_to_a_repair() {
        let integration = [readiness_check(
            "ibus_route:gnome-source-registered",
            "fail",
            "GNOME's source list does not contain ('ibus', 'wayexpand')",
            serde_json::json!({"remediation":"wayexpand repair --gnome-input-source"}),
        )];
        let context = |route_configured| SetupActionContext {
            activation_active: false,
            route_configured,
            setup_backend: "ibus",
            recommendation_backend: "ibus",
            first_run_test_command: None,
        };
        let next = |route_configured| {
            setup_next_action(
                &integration,
                &[],
                &serde_json::json!({"status":"pass"}),
                true,
                true,
                context(route_configured),
            )
            .0
        };
        assert_eq!(next(false), "wayexpand setup --backend ibus --apply");
        // Once set up, a broken step gets its exact repair.
        assert_eq!(next(true), "wayexpand repair --gnome-input-source");
    }

    #[test]
    fn setup_check_does_not_prioritize_evdev_focus_over_an_active_ibus_route() {
        let operational = [readiness_check(
            "evdev_capture_scope",
            "unavailable",
            "KWin did not identify the focused client application",
            serde_json::json!({
                "problem_id":"WX-EVDEV-FOCUS-006",
                "remediation":"wayexpand debug --focused-app-id --json",
            }),
        )];
        let context = SetupActionContext {
            activation_active: true,
            route_configured: true,
            setup_backend: "ibus",
            recommendation_backend: "ibus",
            first_run_test_command: Some("wayexpand debug --test ';;hello'"),
        };

        let (command, reason) = setup_next_action(
            &[],
            &operational,
            &serde_json::json!({"status":"pass"}),
            true,
            true,
            context,
        );

        assert_eq!(command, "wayexpand debug --test ';;hello'");
        assert!(reason.contains("selected input route is already running"));
        assert!(!reason.contains("KWin"));

        let blocked_terminal_match = serde_json::json!({
            "status":"fail",
            "remediation":"wayexpand debug --focused-app-id --json",
            "detail":"terminal-only matching is blocked for the current focus",
        });
        let (command, reason) = setup_next_action(
            &[],
            &operational,
            &blocked_terminal_match,
            true,
            true,
            context,
        );
        assert_eq!(command, "wayexpand debug --test ';;hello'");
        assert!(reason.contains("selected input route is already running"));
        assert!(!reason.contains("terminal-only matching"));

        let (command, reason) = setup_next_action(
            &[],
            &operational,
            &blocked_terminal_match,
            true,
            true,
            SetupActionContext {
                setup_backend: "evdev",
                ..context
            },
        );
        assert_eq!(command, "wayexpand debug --focused-app-id --json");
        assert!(reason.contains("Do not allowlist `kwin_wayland`"));
    }

    #[test]
    fn integrated_readiness_does_not_promote_warnings_or_unknowns_to_pass() {
        let pass = || readiness_check("unit", "pass", "loaded", serde_json::Value::Null);
        let not_applicable = readiness_check(
            "optional",
            "not_applicable",
            "not used on this desktop",
            serde_json::Value::Null,
        );
        assert_eq!(
            integrated_readiness_status(&[pass(), not_applicable]),
            "pass"
        );

        let warning = readiness_check(
            "ibus_route",
            "warning",
            "recent helper crash",
            serde_json::Value::Null,
        );
        assert_eq!(integrated_readiness_status(&[pass(), warning]), "degraded");

        let unknown = readiness_check("input", "unknown", "not observed", serde_json::Value::Null);
        assert_eq!(
            integrated_readiness_status(&[pass(), unknown]),
            "incomplete"
        );
    }

    #[test]
    fn ibus_registry_presence_does_not_override_an_unsafe_shared_manifest() {
        use wayexpand_backend_ibus::chain::IbusCheckState;

        assert_eq!(
            ibus_registration_status(
                true,
                true,
                Some(IbusCheckState::Pass),
                Some(IbusCheckState::Fail),
            ),
            "fail"
        );
        assert_eq!(
            ibus_registration_status(
                true,
                true,
                Some(IbusCheckState::Pass),
                Some(IbusCheckState::Unknown),
            ),
            "unknown"
        );
        assert_eq!(
            ibus_registration_status(
                true,
                true,
                Some(IbusCheckState::Pass),
                Some(IbusCheckState::Pass),
            ),
            "pass"
        );
        assert_eq!(
            ibus_registration_status(
                true,
                true,
                Some(IbusCheckState::Fail),
                Some(IbusCheckState::Pass),
            ),
            "fail"
        );
        assert_eq!(
            ibus_registration_status(
                false,
                true,
                Some(IbusCheckState::Pass),
                Some(IbusCheckState::Pass),
            ),
            "unavailable"
        );
        assert_eq!(
            ibus_registration_status(
                true,
                false,
                Some(IbusCheckState::Pass),
                Some(IbusCheckState::Pass),
            ),
            "unavailable"
        );
        assert_eq!(
            ibus_registration_status(true, true, None, Some(IbusCheckState::Pass)),
            "unknown"
        );
    }

    #[test]
    fn setup_readiness_exposes_compositor_routing_failure_and_repair() {
        let report = wayexpand_backend_ibus::chain::IbusChainReport {
            desktop: wayexpand_backend_ibus::chain::IbusDesktop::KdeWayland,
            checks: vec![
                wayexpand_backend_ibus::chain::IbusCheck {
                    id: "desktop",
                    title: "KWin sends input to IBus",
                    state: wayexpand_backend_ibus::chain::IbusCheckState::Fail,
                    problem_id: Some("WX-KWIN-IBUS-001"),
                    detail: "KWin has no Virtual Keyboard configured".into(),
                    fix: Some("Select IBus Wayland in KWin settings".into()),
                    remediation: None,
                },
                wayexpand_backend_ibus::chain::IbusCheck {
                    id: "manifest-scope",
                    title: "Shared IBus registration is multi-user safe",
                    state: wayexpand_backend_ibus::chain::IbusCheckState::Fail,
                    problem_id: Some("WX-IBUS-MULTIUSER-001"),
                    detail: "shared manifest points into a user home".into(),
                    fix: Some("install the shared engine".into()),
                    remediation: None,
                },
            ],
            activity: None,
        };

        let checks = ibus_integration_checks(&report);
        let routing = checks
            .iter()
            .find(|check| check.component == "ibus_route:desktop")
            .expect("desktop routing evidence should be included");
        assert_eq!(routing.status, "fail");
        assert_eq!(routing.evidence["problem_id"], "WX-KWIN-IBUS-001");
        assert_eq!(
            routing.evidence["remediation"],
            "Select IBus Wayland in KWin settings"
        );
        assert!(routing.detail.contains("no Virtual Keyboard"));
        let manifest = checks
            .iter()
            .find(|check| check.component == "ibus_route:manifest-scope")
            .expect("shared IBus scope evidence should be included");
        assert_eq!(manifest.status, "fail");
        assert_eq!(manifest.evidence["problem_id"], "WX-IBUS-MULTIUSER-001");
    }

    #[test]
    fn setup_readiness_separates_a_running_engine_from_received_input() {
        let readiness = wayexpand_backend_ibus::chain::IbusReadiness {
            selected: true,
            engine_running: true,
            text_received: false,
            output_emitted_unverified: false,
            ..Default::default()
        };

        let checks = operational_checks(&readiness, None);
        assert_eq!(
            checks
                .iter()
                .find(|check| check.component == "ibus_engine")
                .unwrap()
                .status,
            "pass"
        );
        let field = checks
            .iter()
            .find(|check| check.component == "ibus_field_input")
            .unwrap();
        assert_eq!(field.status, "not_tested");
        assert!(field.detail.contains("no normal text-field input"));
        let replacement_context = checks
            .iter()
            .find(|check| check.component == "ibus_replacement_context")
            .unwrap();
        assert_eq!(replacement_context.status, "not_tested");
        assert!(replacement_context.detail.contains("surrounding text"));

        let input_without_surrounding = wayexpand_backend_ibus::chain::IbusReadiness {
            text_received: true,
            ..readiness
        };
        let input_checks = operational_checks(&input_without_surrounding, None);
        let replacement_context = input_checks
            .iter()
            .find(|check| check.component == "ibus_replacement_context")
            .unwrap();
        assert_eq!(replacement_context.status, "unavailable");
        assert!(replacement_context.detail.contains("IBus received keys"));
        assert_eq!(
            checks
                .iter()
                .find(|check| check.component == "ibus_output_emission")
                .unwrap()
                .status,
            "not_tested"
        );
    }

    #[test]
    fn setup_readiness_reports_unknown_evdev_focus_even_when_matcher_self_test_passes() {
        let status = serde_json::json!({
            "source":"evdev",
            "terminal_apps_only":true,
            "capture_app_scope_state":"unknown",
            "window_tracker_state":"connected",
            "window_tracker_updates_total":2,
            "window_context_available":false,
            "window_app_id_available":false,
        });
        let check = evdev_capture_scope_check(Some(&status)).unwrap();
        assert_eq!(check.status, "unavailable");
        assert_eq!(check.evidence["problem_id"], "WX-EVDEV-FOCUS-001");
        assert_eq!(check.evidence["scope_state"], "unknown");
        assert!(check.detail.contains("fails closed"));
        assert!(check.evidence["remediation"]
            .as_str()
            .unwrap()
            .contains("wayexpand debug --focused-app-id --json"));
    }

    #[test]
    fn setup_readiness_marks_evdev_scope_allowed_only_after_live_identity() {
        let status = serde_json::json!({
            "source":"evdev",
            "terminal_apps_only":true,
            "capture_app_scope_state":"allowed",
            "window_app_id_available":true,
        });
        let check = evdev_capture_scope_check(Some(&status)).unwrap();
        assert_eq!(check.status, "pass");
        assert!(check.evidence["problem_id"].is_null());
    }

    #[test]
    fn setup_readiness_omits_evdev_scope_when_the_route_is_not_restricted_evdev() {
        assert!(evdev_capture_scope_check(None).is_none());
        assert!(evdev_capture_scope_check(Some(&serde_json::json!({
            "source":"ibus",
            "terminal_apps_only":true,
            "capture_app_scope_state":"unknown",
        })))
        .is_none());
        assert!(evdev_capture_scope_check(Some(&serde_json::json!({
            "source":"evdev",
            "terminal_apps_only":false,
            "capture_app_scope_state":"unrestricted",
        })))
        .is_none());
    }

    #[test]
    fn terminal_matching_self_test_exercises_the_terminal_only_engine_gate() {
        let config = wayexpand_core::Config::parse(
            r#"
            [settings]
            terminal_apps = ["org.gnome.Terminal"]

            [[expansion]]
            trigger = ";;health"
            replacement = "read only check"
            "#,
        )
        .unwrap();
        let report = terminal_match_self_test_for(&config);
        assert_eq!(report["status"], "pass", "{report}");

        let blocked = wayexpand_core::Config::parse(
            r#"
            [settings]
            terminal_apps = ["org.gnome.Terminal"]

            [[expansion]]
            trigger = ";;health"
            replacement = "read only check"
            app_filter = ["app_id_exact:org.kde.konsole"]
            "#,
        )
        .unwrap();
        assert_eq!(terminal_match_self_test_for(&blocked)["status"], "fail");
    }

    #[test]
    fn evdev_app_self_test_only_claims_coverage_when_fallback_is_enabled() {
        let disabled = wayexpand_core::Config::parse(
            r#"
            [settings]
            raw_capture_apps = ["app_id_exact:org.mozilla.firefox"]

            [[expansion]]
            trigger = ";;health"
            replacement = "read only check"
            "#,
        )
        .unwrap();
        assert_eq!(
            terminal_match_self_test_for(&disabled)["status"],
            "not_applicable"
        );

        let enabled = wayexpand_core::Config::parse(
            r#"
            [settings]
            raw_capture_apps = ["app_id_exact:org.mozilla.firefox"]
            raw_capture_fallback_enabled = true

            [[expansion]]
            trigger = ";;health"
            replacement = "read only check"
            "#,
        )
        .unwrap();
        let report = terminal_match_self_test_for(&enabled);
        assert_eq!(report["status"], "pass", "{report}");
        assert_eq!(report["raw_capture_application_count"], 1);
    }

    #[test]
    fn terminal_matching_self_test_uses_the_live_daemon_matcher_result() {
        let path = "/home/operator/.config/wayexpand/expansions.toml";
        let daemon_status = serde_json::json!({"config_active_path":path});
        let report = parse_terminal_match_self_test(
            Ok(r#"{"status":"pass","detail":"live match succeeded"}"#.into()),
            Some(&daemon_status),
        );
        assert_eq!(report["status"], "pass");
        assert_eq!(report["configuration_source"], "daemon_live_matcher");
        assert_eq!(report["configuration_path"], path);

        let invalid = parse_terminal_match_self_test(Ok("{}".into()), None);
        assert_eq!(invalid["status"], "fail");
        let unavailable = parse_terminal_match_self_test(Err(anyhow::anyhow!("offline")), None);
        assert_eq!(unavailable["status"], "fail");
    }

    #[test]
    fn terminal_matching_self_test_reports_a_stale_daemon_before_calling_it() {
        let status = serde_json::json!({
            "daemon_commit": "older-daemon-build",
            "daemon_version": "1.3.3-dev+older-daemon-build",
            "config_active_path": "/home/operator/.config/wayexpand/expansions.toml"
        });
        assert!(!daemon_build_matches_cli(&status));

        let report = stale_daemon_terminal_match_report(Some(&status));
        assert_eq!(report["status"], "fail");
        assert_eq!(report["problem_id"], "WX-VERSION-001");
        assert_eq!(report["remediation"], "wayexpand upgrade --check");
        assert_eq!(report["configuration_source"], "not_tested_stale_daemon");
        assert_eq!(report["configuration_path"], status["config_active_path"]);
        assert!(report["detail"]
            .as_str()
            .unwrap()
            .contains("matcher was not tested"));
    }

    #[test]
    fn terminal_matching_self_test_accepts_a_matching_daemon_build() {
        assert!(crate::doctor::status::build_identities_match(
            Some("known-build"),
            Some("1.3.3-dev+known-build"),
            "known-build",
            "1.3.3-dev+known-build",
        ));
        assert!(!crate::doctor::status::build_identities_match(
            Some("known-build"),
            Some("1.3.3-dev+known-build.dirty-unknown"),
            "known-build",
            "1.3.3-dev+known-build.dirty-unknown",
        ));
    }

    #[test]
    fn xdg_home_resolution_matches_installers_for_empty_and_custom_values() {
        let fallback = PathBuf::from("/home/operator/.config");
        assert_eq!(resolve_xdg_home(None, fallback.clone()), fallback);
        assert_eq!(
            resolve_xdg_home(Some(std::ffi::OsStr::new("")), PathBuf::from("/fallback")),
            PathBuf::from("/fallback")
        );
        assert_eq!(
            resolve_xdg_home(
                Some(std::ffi::OsStr::new("relative/config")),
                PathBuf::from("/fallback")
            ),
            PathBuf::from("/fallback")
        );
        assert_eq!(
            resolve_xdg_home(
                Some(std::ffi::OsStr::new("/srv/operator/config")),
                PathBuf::from("/fallback")
            ),
            PathBuf::from("/srv/operator/config")
        );
        assert!(xdg_home_is_valid(None));
        assert!(xdg_home_is_valid(Some(std::ffi::OsStr::new(""))));
        assert!(!xdg_home_is_valid(Some(std::ffi::OsStr::new(
            "relative/config"
        ))));
        assert!(xdg_home_is_valid(Some(std::ffi::OsStr::new(
            "/srv/operator/config"
        ))));
    }

    #[test]
    fn install_origin_marker_distinguishes_source_and_release_archive() {
        let root = env::temp_dir().join(format!(
            "wayexpand-install-origin-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let binary = root.join("bin/wayexpand");
        fs::create_dir_all(binary.parent().unwrap()).unwrap();
        fs::create_dir_all(root.join("share/wayexpand")).unwrap();
        fs::write(&binary, "test executable").unwrap();
        for (origin, expected) in [
            ("source-installation", "source-installation"),
            ("user-local-release-archive", "user-local-release-archive"),
        ] {
            fs::write(root.join("share/wayexpand/install-origin"), origin).unwrap();
            assert_eq!(installation_method(Some(&binary)), expected);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn every_required_manifest_component_has_a_readiness_check() {
        let contract: toml::Value =
            toml::from_str(include_str!("../../../../installer-components.toml")).unwrap();
        let known: std::collections::BTreeSet<_> = checks()
            .into_iter()
            .map(|check| check.component.to_owned())
            .collect();
        for (id, declaration) in contract["components"].as_table().unwrap() {
            if declaration["required"].as_bool() == Some(true) {
                assert!(
                    known.contains(id),
                    "required component {id} has no readiness check"
                );
            }
        }
    }

    #[test]
    fn installation_audit_separates_bundled_template_from_active_configuration() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let config = std::env::temp_dir().join(format!(
            "wayexpand-install-template-check-{}-{}.toml",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let rows = checks_for_config(&config);
        let template = rows
            .iter()
            .find(|check| check.component == "default_config_template")
            .expect("bundled template check is present");
        let active = rows
            .iter()
            .find(|check| check.component == "active_configuration")
            .expect("active configuration check is present");
        assert!(template.detail.contains("template"));
        assert!(active.detail.contains("active configuration"));
        assert_ne!(template.component, active.component);
    }

    #[test]
    fn missing_user_configuration_does_not_block_first_setup_but_invalid_config_does() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-install-config-readiness-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&directory).unwrap();
        let config = directory.join("expansions.toml");

        let missing = active_configuration_check(&config);
        assert_eq!(missing.status, "not_configured");
        assert!(missing.detail.contains("bundled starter template"));
        assert!(!config.exists(), "preflight must not create user config");

        std::fs::write(&config, "not = [valid").unwrap();
        let invalid = active_configuration_check(&config);
        assert_eq!(invalid.status, "fail");
        assert!(invalid.detail.contains("cannot be read or parsed"));

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn packaged_gnome_extension_check_requires_the_bundled_payload() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-install-gnome-extension-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&directory).unwrap();

        assert_eq!(
            gnome_extension_install_check(Some(&directory), true).status,
            "fail"
        );
        assert_eq!(
            gnome_extension_install_check(None, false).status,
            "optional"
        );

        for (name, contents) in wayexpand_backend_gnome_window::extension_files() {
            std::fs::write(directory.join(name), contents).unwrap();
        }
        assert_eq!(
            gnome_extension_install_check(Some(&directory), true).status,
            "pass"
        );
        std::fs::write(directory.join("extension.js"), "stale package payload").unwrap();
        assert_eq!(
            gnome_extension_install_check(Some(&directory), true).status,
            "fail"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn ibus_contract_and_install_check_exclude_per_user_registration() {
        let contract: toml::Value =
            toml::from_str(include_str!("../../../../installer-components.toml")).unwrap();
        let ibus = &contract["components"]["ibus"];
        assert_eq!(ibus["user_registration"].as_bool(), Some(false));
        assert_eq!(ibus["path"].as_str(), Some("ibus/wayexpand.xml"));
        assert_eq!(
            ibus["package_path"].as_str(),
            Some("/usr/share/ibus/component/wayexpand-ibus.xml")
        );
        assert_eq!(
            ibus["package_install_exec"].as_str(),
            Some("wayexpand-ibus")
        );
        assert_eq!(
            ibus["package_install_exec_path"].as_str(),
            Some("/usr/bin/wayexpand-ibus")
        );
        assert!(ibus["registration"]
            .as_str()
            .unwrap()
            .contains("distribution packages install"));
        let extension = &contract["components"]["gnome_extension"];
        assert_eq!(extension["required"].as_bool(), Some(false));
        assert_eq!(
            extension["package_path"].as_str(),
            Some("/usr/share/gnome-shell/extensions/wayexpand-window-tracker@cyberducttape.github.io")
        );
        assert!(extension["activation"]
            .as_str()
            .unwrap()
            .contains("logout/login"));
        assert!(ibus_engine_candidates().contains(&PathBuf::from("/usr/bin/wayexpand-ibus")));
        let candidates = ibus_component_candidates();
        assert!(!candidates.contains(&data_home().join("ibus/component/wayexpand.xml")));
        assert!(candidates.contains(
            &wayexpand_backend_ibus::chain::component_install_directory().join("wayexpand.xml")
        ));
        let default_config = &contract["components"]["default_config_template"];
        assert_eq!(default_config["path"].as_str(), Some("expansions.toml"));
        assert_eq!(
            default_config["package_path"].as_str(),
            Some("/etc/wayexpand/expansions.toml.example")
        );
    }

    #[test]
    fn consent_gated_capture_is_optional_in_the_contract() {
        let contract: toml::Value =
            toml::from_str(include_str!("../../../../installer-components.toml")).unwrap();
        let evdev = &contract["components"]["evdev_service"];
        assert_eq!(evdev["required"].as_bool(), Some(false));
        assert_eq!(evdev["requires_consent"].as_bool(), Some(true));
    }

    #[test]
    fn unloaded_unit_skips_the_exec_check_instead_of_failing_it() {
        assert_eq!(systemd_exec_readiness("not-found", false).0, "unavailable");
        assert_eq!(systemd_exec_readiness("loaded", false).0, "fail");
        assert_eq!(systemd_exec_readiness("loaded", true).0, "pass");
    }

    #[test]
    fn systemd_exec_start_parser_reads_the_loaded_program_path() {
        assert_eq!(
            exec_start_program(
                "{ path=/home/operator/.local/lib/wayexpand/current/bin/wayexpand-daemon ; argv[]=/home/operator/.local/lib/wayexpand/current/bin/wayexpand-daemon --source=stdin ; }"
            ),
            Some(PathBuf::from(
                "/home/operator/.local/lib/wayexpand/current/bin/wayexpand-daemon"
            ))
        );
        assert_eq!(exec_start_program(""), None);
    }
}
