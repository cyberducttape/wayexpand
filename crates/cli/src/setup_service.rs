//! What setup does around starting a capture service: give the systemd user
//! manager this session's desktop environment, and confirm that the daemon
//! actually came up on the requested route.
//!
//! The daemon runs under the systemd user manager, whose environment is not
//! the session's: a manager started before the compositor, or left over from
//! an earlier session, can lack the active display variables or carry another
//! compositor's IPC socket. Setup probes capabilities from its own
//! environment, so without this the recommended route could be one the
//! service cannot reach. And `systemctl start` returns once a `Type=simple`
//! unit is spawned, which proves nothing about the connection the daemon
//! makes afterwards.

use std::{
    collections::BTreeMap,
    env,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::{bail, Result};
use wayexpand_core::{DaemonStatus, CONTROL_STATUS_SCHEMA};

/// Session variables the service reads to reach and identify the desktop.
/// They are imported when this session has them and the manager does not
/// (or has another value).
const SESSION_VARIABLES: [&str; 18] = [
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "XAUTHORITY",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
    "SWAYSOCK",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "NIRI_SOCKET",
    "LABWC_PID",
    "MIRACLESOCK",
    "WAYEXPAND_SEAT",
    // The GUI can be opened on a non-default library; the daemon must load
    // that same source for its setup readiness check to be meaningful.
    "WAYEXPAND_CONFIG",
    // Explicit direct EIS configuration takes precedence over portal
    // discovery and must reach the same backend process setup probed.
    "LIBEI_SOCKET",
    // Explicit single-layout fallback for evdev desktops without a live
    // compositor layout provider. These are synchronized as a complete set.
    "WAYEXPAND_XKB_FALLBACK_LAYOUT",
    "WAYEXPAND_XKB_FALLBACK_VARIANT",
    "WAYEXPAND_XKB_FALLBACK_MODEL",
    "WAYEXPAND_XKB_FALLBACK_OPTIONS",
    // Experimental protocol opt-in for River and otherwise unclassified
    // compositors; it is never inferred from protocol presence alone.
    "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH",
];

/// Compositor IPC variables that select a window tracker. One left in the
/// manager from another session would make the service treat this desktop
/// as that compositor, so it is removed when this session does not set it.
const SESSION_SPECIFIC_VARIABLES: [&str; 10] = [
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "XAUTHORITY",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
    "SWAYSOCK",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "NIRI_SOCKET",
    "LABWC_PID",
    "MIRACLESOCK",
];

// These settings are an all-or-nothing WayExpand configuration. If a later
// setup session omits one, remove the manager's old value so layout variants,
// models, options, and experimental consent cannot leak across sessions.
const REPLACE_ON_ABSENCE_VARIABLES: [&str; 5] = [
    "WAYEXPAND_XKB_FALLBACK_LAYOUT",
    "WAYEXPAND_XKB_FALLBACK_VARIANT",
    "WAYEXPAND_XKB_FALLBACK_MODEL",
    "WAYEXPAND_XKB_FALLBACK_OPTIONS",
    "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH",
];

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct EnvironmentChanges {
    pub(crate) import: Vec<&'static str>,
    pub(crate) unset: Vec<&'static str>,
}

impl EnvironmentChanges {
    fn is_empty(&self) -> bool {
        self.import.is_empty() && self.unset.is_empty()
    }
}

/// Parse `systemctl --user show-environment`. Values systemd had to escape
/// (`$'...'`) are kept as written; they then differ from the session's and
/// are imported again, which is harmless.
fn parse_manager_environment(output: &str) -> BTreeMap<&str, &str> {
    output
        .lines()
        .filter_map(|line| line.split_once('='))
        .collect()
}

/// Decide what to import and remove. `session` is this process's value of a
/// variable; nothing is decided without a Wayland or X11 display, because
/// then setup is not running inside the graphical session it would describe.
pub(crate) fn environment_changes(
    session: impl Fn(&str) -> Option<String>,
    manager: &BTreeMap<&str, &str>,
) -> Option<EnvironmentChanges> {
    let has_display = |name| session(name).is_some_and(|value| !value.is_empty());
    if !has_display("WAYLAND_DISPLAY") && !has_display("DISPLAY") {
        return None;
    }
    let mut changes = EnvironmentChanges::default();
    for name in SESSION_VARIABLES {
        if let Some(value) = session(name).filter(|value| !value.is_empty()) {
            if manager.get(name).copied() != Some(value.as_str()) {
                changes.import.push(name);
            }
        }
    }
    for name in SESSION_SPECIFIC_VARIABLES {
        if session(name).is_none_or(|value| value.is_empty()) && manager.contains_key(name) {
            changes.unset.push(name);
        }
    }
    for name in REPLACE_ON_ABSENCE_VARIABLES {
        if session(name).is_none_or(|value| value.is_empty())
            && manager.contains_key(name)
            && !changes.unset.contains(&name)
        {
            changes.unset.push(name);
        }
    }
    Some(changes)
}

fn session_value(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}

fn has_unconfirmed_direct_libei_socket(
    session_socket: Option<&str>,
    manager: &BTreeMap<&str, &str>,
) -> bool {
    session_socket.is_none() && manager.contains_key("LIBEI_SOCKET")
}

/// Bring the manager's environment in line with this session's, for the
/// variables above only, and say what changed.
pub(crate) fn sync_session_environment() -> Result<bool> {
    if session_value("WAYLAND_DISPLAY").is_none() && session_value("DISPLAY").is_none() {
        println!("Setup is not running inside a Wayland or X11 session (neither WAYLAND_DISPLAY nor DISPLAY is set), so it left the systemd user environment unchanged.");
        return Ok(false);
    }
    let Some(output) =
        crate::setup_ibus::command_output("systemctl", &["--user", "show-environment"])
    else {
        bail!("could not read the systemd user environment (`systemctl --user show-environment` failed); the service may not reach this session");
    };
    let manager = parse_manager_environment(&output);
    if has_unconfirmed_direct_libei_socket(session_value("LIBEI_SOCKET").as_deref(), &manager) {
        bail!("the systemd user manager has an explicit LIBEI_SOCKET, but this setup session does not. WayExpand preserved that setting; set LIBEI_SOCKET in this session to confirm it or remove it deliberately with `systemctl --user unset-environment LIBEI_SOCKET` before setup. This prevents setup and the service from silently selecting different EIS endpoints");
    }
    let Some(changes) = environment_changes(session_value, &manager) else {
        return Ok(false);
    };
    if changes.is_empty() {
        return Ok(false);
    }
    if graphical_session_count_for_current_user()? > 1 {
        bail!("more than one graphical session is active for this user; systemd --user has one shared environment, so setup left it unchanged. Log out other graphical sessions and retry, or configure a per-session service instance.");
    }
    let mut imported = false;
    if !changes.import.is_empty() {
        let mut arguments = vec!["--user", "import-environment"];
        arguments.extend(changes.import.iter().copied());
        if !crate::setup::run_setup_command("systemctl", &arguments)?.success() {
            if !restore_manager_values(&changes.import, &manager) {
                bail!("systemd rejected session environment import and rollback also failed; inspect `systemctl --user show-environment` before retrying");
            }
            bail!("could not give the systemd user manager this session's environment; no service was started");
        }
        imported = true;
        println!(
            "Gave the WayExpand service this session's {} (systemctl --user import-environment).",
            changes.import.join(", ")
        );
    }
    if !changes.unset.is_empty() {
        let mut arguments = vec!["--user", "unset-environment"];
        arguments.extend(changes.unset.iter().copied());
        if !crate::setup::run_setup_command("systemctl", &arguments)?.success() {
            let rollback_imports = !imported || restore_manager_values(&changes.import, &manager);
            let rollback_unsets = restore_manager_values(&changes.unset, &manager);
            let rollback_ok = rollback_imports && rollback_unsets;
            if !rollback_ok {
                bail!("could not remove stale session variables, and rollback of imported variables also failed; the systemd user environment may be partially changed. Restore it with `systemctl --user show-environment` and restart setup");
            }
            bail!("could not remove another session's compositor variables from the systemd user environment; no service was started");
        }
        println!(
            "Removed {} from the systemd user environment: this session does not set {}, so it belongs to another desktop session.",
            changes.unset.join(", "),
            if changes.unset.len() == 1 { "it" } else { "them" }
        );
    }
    if crate::diagnostics::persistent_environment_line(
        wayexpand_backend_selection::probe_capabilities().compositor,
    )
    .is_some()
    {
        println!("To refresh these session variables automatically at each graphical login, run `wayexpand setup --persist-session-environment`. This installs a reversible user autostart entry; remove it with `wayexpand setup --remove-session-integration`.");
    }
    Ok(true)
}

/// `systemd --user` is shared by every graphical login for a UID. Changing
/// compositor variables while two sessions are active can redirect services
/// belonging to the other session, so do not guess which one owns the manager.
fn graphical_session_count_for_current_user() -> Result<usize> {
    let Some(username) = env::var("USER").ok().filter(|value| !value.is_empty()) else {
        bail!("could not identify the current user to check graphical sessions; left the shared systemd user environment unchanged");
    };
    let Some(list) = crate::setup_ibus::command_output(
        "loginctl",
        &["list-sessions", "--no-legend", "--no-pager"],
    ) else {
        bail!("could not inspect graphical sessions with loginctl; left the shared systemd user environment unchanged");
    };
    let sessions = list
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let id = fields.next()?;
            let _uid = fields.next()?;
            let owner = fields.next()?;
            (owner == username).then_some(id)
        })
        .collect::<Vec<_>>();
    let mut graphical = 0;
    for id in sessions {
        let Some(kind) = crate::setup_ibus::command_output(
            "loginctl",
            &["show-session", id, "--property=Type", "--value"],
        ) else {
            bail!("could not inspect session {id} with loginctl; left the shared systemd user environment unchanged");
        };
        graphical += usize::from(matches!(kind.trim(), "wayland" | "x11"));
    }
    Ok(graphical)
}

#[cfg(test)]
fn graphical_session_count(
    list: &str,
    username: &str,
    mut session_type: impl FnMut(&str) -> Option<String>,
) -> usize {
    list.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let id = fields.next()?;
            let _uid = fields.next()?;
            let owner = fields.next()?;
            (owner == username).then_some(id)
        })
        .filter(|id| session_type(id).is_some_and(|kind| matches!(kind.trim(), "wayland" | "x11")))
        .count()
}

/// Restore the previous values of variables imported before a later setup
/// step failed. `import-environment` reads the child process environment, so
/// this also restores values without feeding systemd's escaped display form
/// back to it as a literal.
fn restore_manager_values(names: &[&str], previous: &BTreeMap<&str, &str>) -> bool {
    let mut success = true;
    for name in names {
        if let Some(value) = previous.get(name) {
            let ok = crate::setup::run_setup_command_with_env(
                "systemctl",
                &["--user", "import-environment", name],
                &[(name, value)],
            )
            .is_ok_and(|status| status.success());
            success &= ok;
        } else {
            let ok = crate::setup::run_setup_command(
                "systemctl",
                &["--user", "unset-environment", name],
            )
            .is_ok_and(|status| status.success());
            success &= ok;
        }
    }
    success
}

const SESSION_AUTOSTART_MARKER: &str =
    "# Managed by WayExpand; remove with `wayexpand setup --remove-session-integration`.";

fn session_autostart_path() -> Option<PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("HOME")
                .filter(|path| !path.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })?;
    base.is_absolute()
        .then(|| base.join("autostart/wayexpand-session-environment.desktop"))
}

fn desktop_cli_executable() -> Result<PathBuf> {
    let running = env::current_exe()?;
    let running_canonical = fs::canonicalize(&running).unwrap_or_else(|_| running.clone());
    let candidates = [
        env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/bin/wayexpand")),
        Some(PathBuf::from("/usr/bin/wayexpand")),
        Some(PathBuf::from("/usr/local/bin/wayexpand")),
    ];
    for candidate in candidates.into_iter().flatten() {
        if candidate.is_file()
            && fs::canonicalize(&candidate).is_ok_and(|resolved| resolved == running_canonical)
        {
            // Keep a stable installer symlink such as ~/.local/bin/wayexpand
            // intact so the login entry follows upgrades.
            return Ok(candidate);
        }
    }
    if let Some(path) = env::var_os("PATH") {
        for directory in env::split_paths(&path) {
            let candidate = directory.join("wayexpand");
            if candidate.is_file()
                && fs::canonicalize(&candidate).is_ok_and(|resolved| resolved == running_canonical)
            {
                return Ok(candidate);
            }
        }
    }
    if running.file_name().is_some_and(|name| name == "wayexpand") {
        return Ok(running);
    }
    bail!("could not find the installed `wayexpand` CLI to create the session integration")
}

fn desktop_exec_quote(value: &str) -> String {
    format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    )
}

/// Install a reversible XDG autostart entry. The user opts in explicitly;
/// every new graphical login then synchronizes this session's manager env and
/// restarts an already-running WayExpand route so the service sees the new
/// compositor sockets.
pub(crate) fn install_session_autostart() -> Result<PathBuf> {
    let path = session_autostart_path().ok_or_else(|| {
        anyhow::anyhow!("could not resolve the user's absolute XDG config directory")
    })?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if path.exists() {
        let existing = fs::read_to_string(&path)?;
        if !existing.contains(SESSION_AUTOSTART_MARKER) {
            bail!(
                "{} already exists and is not managed by WayExpand; leaving it untouched",
                path.display()
            );
        }
    }
    let executable = desktop_cli_executable()?;
    let executable = executable
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("the WayExpand executable path is not valid UTF-8"))?;
    if executable.chars().any(char::is_control) {
        bail!("the WayExpand executable path contains control characters and cannot be written safely to a desktop entry");
    }
    let contents = format!(
        "[Desktop Entry]\nType=Application\nName=WayExpand session environment\nComment=Refresh WayExpand's compositor connection at login\nX-GNOME-Autostart-enabled=true\n{SESSION_AUTOSTART_MARKER}\nExec={} setup --sync-session\nTerminal=false\n",
        desktop_exec_quote(executable)
    );
    let temporary = path.with_extension(format!("desktop.tmp.{}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()?;
    fs::set_permissions(&temporary, fs::Permissions::from_mode(0o644))?;
    if let Err(error) = fs::rename(&temporary, &path) {
        let _ = fs::remove_file(&temporary);
        return Err(error.into());
    }
    Ok(path)
}

pub(crate) fn remove_session_autostart() -> Result<bool> {
    let Some(path) = session_autostart_path() else {
        return Ok(false);
    };
    if !path.exists() {
        return Ok(false);
    }
    let existing = fs::read_to_string(&path)?;
    if !existing.contains(SESSION_AUTOSTART_MARKER) {
        bail!(
            "{} is not managed by WayExpand; leaving it untouched",
            path.display()
        );
    }
    fs::remove_file(path)?;
    Ok(true)
}

pub(crate) fn sync_session_and_restart() -> Result<()> {
    if !sync_session_environment()? {
        return Ok(());
    }
    for service in [
        "wayexpand.service",
        "wayexpand-input-method.service",
        "wayexpand-evdev.service",
    ] {
        let Some((status, output)) = crate::setup_ibus::command_output_with_status(
            "systemctl",
            &["--user", "is-active", service],
        ) else {
            continue;
        };
        if status.success()
            && output.trim() == "active"
            && !crate::setup::run_setup_command("systemctl", &["--user", "restart", service])?
                .success()
        {
            bail!("session variables were synchronized, but {service} could not be restarted; run `wayexpand status` and restart that service manually");
        }
    }
    Ok(())
}

const AUTHORIZATION_REASON: &str =
    "waiting for the desktop-controlled typing connection; approve the permission prompt if one appears";

/// What the daemon's status says about the route setup just started.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RouteReadiness {
    /// Connected and able to consider a replacement in the current context.
    Ready { matching_note: Option<String> },
    /// The route is healthy, but an application-scoped route needs a
    /// compatible application before the user can run the first test.
    AwaitingCompatibleApplication { reason: String },
    /// Capture is connected, but setup cannot honestly call this route ready.
    ConnectedButBlocked { reason: String, remediation: String },
    /// Not there yet; `reason` names what is missing.
    Waiting {
        reason: String,
        authorization_required: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExpectedSetupRoute {
    pub(crate) source: String,
    pub(crate) route_id: String,
    pub(crate) backend: String,
    pub(crate) config_path: PathBuf,
    pub(crate) build_commit: String,
    pub(crate) build_version: String,
}

fn escape_status_value(value: &str) -> String {
    value.chars().flat_map(char::escape_default).collect()
}

/// Judge a status snapshot. `expected_source` is the capture the started
/// unit runs (`input-method` or `evdev`).
pub(crate) fn assess_route_status(
    status: &DaemonStatus,
    expected: &ExpectedSetupRoute,
) -> RouteReadiness {
    let waiting = |reason: &str| RouteReadiness::Waiting {
        reason: reason.to_owned(),
        authorization_required: false,
    };
    let waiting_for_authorization = || RouteReadiness::Waiting {
        reason: AUTHORIZATION_REASON.to_owned(),
        authorization_required: true,
    };
    if status.status_schema() != Some(CONTROL_STATUS_SCHEMA)
        || !crate::doctor::status::build_identities_match(
            status.field("daemon_commit"),
            status.field("daemon_version"),
            &expected.build_commit,
            &expected.build_version,
        )
    {
        return waiting("the running daemon is not this WayExpand build");
    }
    if status.field("source") != Some(expected.source.as_str()) {
        return waiting(&format!(
            "the daemon is not capturing through {}",
            expected.source
        ));
    }
    if status.field("route_id") != Some(expected.route_id.as_str()) {
        return waiting(&format!(
            "the daemon selected route {}, expected {}",
            status.field("route_id").unwrap_or("unknown"),
            expected.route_id
        ));
    }
    if status.field("backend") != Some(expected.backend.as_str()) {
        return waiting(&format!(
            "the daemon selected backend {}, expected {}",
            status.field("backend").unwrap_or("unknown"),
            expected.backend
        ));
    }
    match status.field("state") {
        Some("connected") => {}
        Some("authorization_required" | "waiting_for_authorization") => {
            return waiting_for_authorization();
        }
        _ => return waiting("the capture connection is not established"),
    }
    if status.bool_field("backend_policy_blocked") == Some(true) {
        return waiting("organization policy blocks this route");
    }
    if status.field("config_state") != Some("ok") {
        return waiting("the daemon could not load the configuration");
    }
    if status
        .u64_field("config_generation")
        .is_none_or(|value| value == 0)
        || status
            .u64_field("config_loaded_at_unix")
            .is_none_or(|value| value == 0)
    {
        return waiting("the daemon did not publish a loaded configuration generation");
    }
    let expected_path = escape_status_value(&expected.config_path.to_string_lossy());
    if status.field("config_active_path") != Some(expected_path.as_str()) {
        return waiting(&format!(
            "the daemon loaded configuration {}, expected {}",
            status.field("config_active_path").unwrap_or("unknown"),
            expected.config_path.display()
        ));
    }
    // The daemon's top-level `state` describes capture and can remain
    // `connected` while libei is still establishing output through the
    // RemoteDesktop portal. Output connection progress is published
    // separately; treat an active libei connection attempt as a possible
    // permission prompt so setup does not time out before the portal's
    // bounded 30-second request completes.
    if status.bool_field("route_available") != Some(true)
        && status.field("backend") == Some("libei")
        && status.field("output_connection_state") == Some("reconnecting")
    {
        return waiting_for_authorization();
    }
    if status.bool_field("route_available") != Some(true) {
        return waiting(match status.field("matching_unavailable_reason") {
            Some("keyboard_layout_unavailable") => "the keyboard layout is unavailable",
            _ => "no output route for replacements is available",
        });
    }
    match status.field("matching_unavailable_reason") {
        Some("none") if status.bool_field("matching_available") == Some(true) => {
            RouteReadiness::Ready {
                matching_note: None,
            }
        }
        None | Some("none") => RouteReadiness::ConnectedButBlocked {
            reason: "the daemon did not publish a complete matching-readiness result".into(),
            remediation: "restart WayExpand and check `wayexpand status --json`".into(),
        },
        Some("application_scope_unknown") => RouteReadiness::AwaitingCompatibleApplication {
            reason: "the focused application's identity is not available".into(),
        },
        Some("application_scope_denied") => RouteReadiness::AwaitingCompatibleApplication {
            reason: "the focused application is outside the configured application scope".into(),
        },
        Some("paused") => RouteReadiness::ConnectedButBlocked {
            reason: "WayExpand is paused".into(),
            remediation: "run `wayexpand resume`, then retry setup".into(),
        },
        Some("replacement_not_admitted") => RouteReadiness::ConnectedButBlocked {
            reason: "the active safety policy does not admit replacement on this route".into(),
            remediation: "review `wayexpand status` and choose a supported safe route or policy"
                .into(),
        },
        Some("organization_policy_route_incompatible") => RouteReadiness::ConnectedButBlocked {
            reason: "organization policy blocks replacement on this route".into(),
            remediation: "ask the administrator to configure a compatible route".into(),
        },
        Some(reason) => RouteReadiness::ConnectedButBlocked {
            reason: format!("matching is unavailable ({reason})"),
            remediation: "run `wayexpand status` and `wayexpand doctor` for details".into(),
        },
    }
}

fn unit_failed(service: &str) -> bool {
    crate::setup_ibus::command_output("systemctl", &["--user", "is-failed", service])
        .is_some_and(|state| state.trim() == "failed")
}

/// Wait (bounded) until the daemon serves `expected_source` with an output
/// route. This is not an insertion test: setup's application test remains
/// the step that verifies text.
pub(crate) fn wait_for_route_ready(service: &str, expected: &ExpectedSetupRoute) -> Result<()> {
    const READY_TIMEOUT: Duration = Duration::from_secs(20);
    // A desktop portal prompt waits for a person.
    const AUTHORIZATION_TIMEOUT: Duration = Duration::from_secs(120);
    const POLL: Duration = Duration::from_millis(250);
    let started = Instant::now();
    let mut deadline = started + READY_TIMEOUT;
    let mut announced_authorization = false;
    let mut last_reason = String::from("the daemon did not answer on its control socket");
    loop {
        if unit_failed(service) {
            last_reason = "the service exited".to_owned();
            break;
        }
        if let Ok(response) = crate::doctor::status::read_daemon_status() {
            let status = DaemonStatus::parse(&response);
            match assess_route_status(&status, expected) {
                RouteReadiness::Ready { matching_note } => {
                    println!(
                        "The service is running on the expected {} route, backend {}, and configuration {}.",
                        expected.route_id,
                        expected.backend,
                        expected.config_path.display()
                    );
                    if let Some(note) = matching_note {
                        println!(
                            "Matching is not active yet ({note}); `wayexpand status` explains it."
                        );
                    }
                    return Ok(());
                }
                RouteReadiness::AwaitingCompatibleApplication { reason } => {
                    println!("The service is connected, but matching is waiting for a compatible application: {reason}.");
                    println!("Continue setup and run the first expansion test in an application allowed by your snippet's application scope.");
                    return Ok(());
                }
                RouteReadiness::ConnectedButBlocked {
                    reason,
                    remediation,
                } => {
                    println!("SETUP RESULT: ACTION REQUIRED");
                    bail!("WX-SETUP-SERVICE-002: {service} is connected, but cannot expand: {reason}; {remediation}");
                }
                RouteReadiness::Waiting {
                    reason,
                    authorization_required,
                } => {
                    if authorization_required {
                        deadline = started + AUTHORIZATION_TIMEOUT;
                        if !announced_authorization {
                            println!("WAYEXPAND_SETUP_PROGRESS=desktop_permission_required");
                            println!("WayExpand is waiting for the desktop-controlled typing connection. Approve a permission prompt if one appears.");
                            announced_authorization = true;
                        }
                    } else if announced_authorization {
                        // The attempt left the pending-authorization state
                        // without becoming ready. Do not keep the longer
                        // portal allowance after it entered ordinary failure
                        // or backoff.
                        deadline = started + READY_TIMEOUT;
                    }
                    last_reason = reason;
                }
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(POLL);
    }
    println!("SETUP RESULT: ACTION REQUIRED");
    bail!(
        "WX-SETUP-SERVICE-001: {service} started, but the daemon is not ready: {last_reason}. Check `journalctl --user -u {service}` and `wayexpand doctor`."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session<'a>(values: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            values
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn graphical_session_count_ignores_other_users_and_ttys() {
        let list = "1 1000 stephan seat0 tty2\n2 1000 stephan seat1 tty3\n3 1001 other seat0 tty1\n4 1000 stephan - pts/0\n";
        assert_eq!(
            graphical_session_count(list, "stephan", |id| match id {
                "1" | "2" => Some("wayland".to_owned()),
                "3" => Some("x11".to_owned()),
                _ => Some("tty".to_owned()),
            }),
            2
        );
    }

    #[test]
    fn missing_and_stale_session_variables_are_imported() {
        let manager = parse_manager_environment("WAYLAND_DISPLAY=wayland-1\nHOME=/home/u\n");
        let changes = environment_changes(
            session(&[
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("XDG_CURRENT_DESKTOP", "sway"),
                ("SWAYSOCK", "/run/user/1000/sway-ipc.sock"),
            ]),
            &manager,
        )
        .unwrap();
        assert_eq!(
            changes.import,
            ["WAYLAND_DISPLAY", "XDG_CURRENT_DESKTOP", "SWAYSOCK"]
        );
        assert!(changes.unset.is_empty());
    }

    #[test]
    fn another_sessions_compositor_socket_is_removed() {
        let manager = parse_manager_environment(
            "WAYLAND_DISPLAY=wayland-0\nXDG_CURRENT_DESKTOP=KDE\nSWAYSOCK=/run/user/1000/old.sock\n",
        );
        let changes = environment_changes(
            session(&[
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("XDG_CURRENT_DESKTOP", "KDE"),
            ]),
            &manager,
        )
        .unwrap();
        assert!(changes.import.is_empty());
        assert_eq!(changes.unset, ["SWAYSOCK"]);
    }

    #[test]
    fn another_sessions_desktop_identity_is_removed() {
        let manager = parse_manager_environment(
            "WAYLAND_DISPLAY=wayland-0\nXDG_CURRENT_DESKTOP=GNOME\nXDG_SESSION_TYPE=wayland\n",
        );
        let changes =
            environment_changes(session(&[("WAYLAND_DISPLAY", "wayland-0")]), &manager).unwrap();
        assert_eq!(changes.unset, ["XDG_CURRENT_DESKTOP", "XDG_SESSION_TYPE"]);
    }

    #[test]
    fn empty_session_values_clear_stale_manager_values() {
        let manager = parse_manager_environment(
            "WAYLAND_DISPLAY=wayland-0\nSWAYSOCK=/run/user/1000/old.sock\n",
        );
        let changes = environment_changes(
            session(&[("WAYLAND_DISPLAY", "wayland-0"), ("SWAYSOCK", "")]),
            &manager,
        )
        .unwrap();
        assert_eq!(changes.unset, ["SWAYSOCK"]);
    }

    #[test]
    fn x11_session_imports_display_credentials_and_removes_stale_wayland_state() {
        let manager = parse_manager_environment(
            "WAYLAND_DISPLAY=wayland-0\nDISPLAY=:7\nXAUTHORITY=/tmp/old-cookie\nSWAYSOCK=/run/user/1000/old.sock\nXDG_CURRENT_DESKTOP=GNOME\nXDG_SESSION_TYPE=wayland\n",
        );
        let changes = environment_changes(
            session(&[
                ("DISPLAY", ":1"),
                ("XAUTHORITY", "/run/user/1000/xauth"),
                ("XDG_CURRENT_DESKTOP", "KDE"),
                ("XDG_SESSION_TYPE", "x11"),
            ]),
            &manager,
        )
        .unwrap();
        assert_eq!(
            changes.import,
            [
                "DISPLAY",
                "XAUTHORITY",
                "XDG_CURRENT_DESKTOP",
                "XDG_SESSION_TYPE"
            ]
        );
        assert_eq!(changes.unset, ["WAYLAND_DISPLAY", "SWAYSOCK"]);
    }

    #[test]
    fn nothing_changes_outside_a_graphical_session_or_when_in_step() {
        let manager = parse_manager_environment("SWAYSOCK=/run/user/1000/sway.sock\n");
        // An SSH or TTY shell describes no session: leave the manager alone.
        assert_eq!(environment_changes(session(&[]), &manager), None);
        assert_eq!(
            environment_changes(session(&[("WAYLAND_DISPLAY", "")]), &manager),
            None
        );
        let in_step = parse_manager_environment("WAYLAND_DISPLAY=wayland-0\n");
        assert_eq!(
            environment_changes(session(&[("WAYLAND_DISPLAY", "wayland-0")]), &in_step),
            Some(EnvironmentChanges::default())
        );
    }

    #[test]
    fn an_explicit_seat_is_imported_but_never_removed() {
        let manager =
            parse_manager_environment("WAYLAND_DISPLAY=wayland-0\nWAYEXPAND_SEAT=seat1\n");
        let changes =
            environment_changes(session(&[("WAYLAND_DISPLAY", "wayland-0")]), &manager).unwrap();
        assert_eq!(changes, EnvironmentChanges::default());
    }

    #[test]
    fn explicit_direct_libei_socket_is_imported_but_never_cleared() {
        let manager = parse_manager_environment("WAYLAND_DISPLAY=wayland-0\n");
        let changes = environment_changes(
            session(&[
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("LIBEI_SOCKET", "/run/user/1000/eis.sock"),
            ]),
            &manager,
        )
        .unwrap();
        assert_eq!(changes.import, ["LIBEI_SOCKET"]);
        assert!(changes.unset.is_empty());
    }

    #[test]
    fn gui_selected_configuration_path_reaches_the_service_manager() {
        let manager = parse_manager_environment("WAYLAND_DISPLAY=wayland-0\n");
        let changes = environment_changes(
            session(&[
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("WAYEXPAND_CONFIG", "/home/user/work/snippets.toml"),
            ]),
            &manager,
        )
        .unwrap();
        assert_eq!(changes.import, ["WAYEXPAND_CONFIG"]);
        assert!(changes.unset.is_empty());
    }

    #[test]
    fn explicit_xkb_fallback_reaches_the_evdev_service_manager() {
        let manager = parse_manager_environment("WAYLAND_DISPLAY=wayland-0\n");
        let changes = environment_changes(
            session(&[
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("WAYEXPAND_XKB_FALLBACK_LAYOUT", "de"),
                ("WAYEXPAND_XKB_FALLBACK_VARIANT", "nodeadkeys"),
            ]),
            &manager,
        )
        .unwrap();
        assert_eq!(
            changes.import,
            [
                "WAYEXPAND_XKB_FALLBACK_LAYOUT",
                "WAYEXPAND_XKB_FALLBACK_VARIANT"
            ]
        );
        assert!(changes.unset.is_empty());
    }

    #[test]
    fn experimental_virtual_keyboard_opt_in_reaches_the_service_manager() {
        let manager = parse_manager_environment("WAYLAND_DISPLAY=wayland-0\n");
        let changes = environment_changes(
            session(&[
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH", "1"),
            ]),
            &manager,
        )
        .unwrap();
        assert_eq!(changes.import, ["WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH"]);
        assert!(changes.unset.is_empty());
    }

    #[test]
    fn omitted_static_layout_and_experimental_opt_in_clear_stale_values() {
        let manager = parse_manager_environment(concat!(
            "WAYLAND_DISPLAY=wayland-0\n",
            "WAYEXPAND_XKB_FALLBACK_LAYOUT=de\n",
            "WAYEXPAND_XKB_FALLBACK_VARIANT=nodeadkeys\n",
            "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH=1\n",
        ));
        let changes =
            environment_changes(session(&[("WAYLAND_DISPLAY", "wayland-0")]), &manager).unwrap();
        assert_eq!(
            changes.unset,
            [
                "WAYEXPAND_XKB_FALLBACK_LAYOUT",
                "WAYEXPAND_XKB_FALLBACK_VARIANT",
                "WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH"
            ]
        );
    }

    #[test]
    fn manager_only_direct_libei_socket_requires_explicit_resolution() {
        let manager = parse_manager_environment("LIBEI_SOCKET=/run/user/1000/old-eis.sock\n");
        assert!(has_unconfirmed_direct_libei_socket(None, &manager));
        assert!(!has_unconfirmed_direct_libei_socket(
            Some("/run/user/1000/eis.sock"),
            &manager
        ));
    }

    #[test]
    fn autostart_executable_uses_desktop_entry_escaping() {
        assert_eq!(
            desktop_exec_quote("/home/alice/My App/wayexpand"),
            "\"/home/alice/My App/wayexpand\""
        );
        assert_eq!(
            desktop_exec_quote("/home/alice/100%/wayexpand"),
            "\"/home/alice/100%%/wayexpand\""
        );
    }

    fn status(fields: &str) -> DaemonStatus {
        DaemonStatus::parse(&format!("status_schema={CONTROL_STATUS_SCHEMA}\n{fields}"))
    }

    fn expected_input_method() -> ExpectedSetupRoute {
        ExpectedSetupRoute {
            source: "input-method".into(),
            route_id: "input-method-v2".into(),
            backend: "input-method-v2".into(),
            config_path: "/home/user/.config/wayexpand/expansions.toml".into(),
            build_commit: crate::build_info::COMMIT.into(),
            build_version: crate::build_info::VERSION.into(),
        }
    }

    fn expected_evdev() -> ExpectedSetupRoute {
        ExpectedSetupRoute {
            source: "evdev".into(),
            route_id: "kde-evdev-libei".into(),
            backend: "libei".into(),
            ..expected_input_method()
        }
    }

    fn ready_status(expected: &ExpectedSetupRoute) -> String {
        format!(
            "daemon_commit={}\ndaemon_version={}\nsource={}\nroute_id={}\nbackend={}\nstate=connected\nbackend_policy_blocked=false\nconfig_state=ok\nconfig_generation=1\nconfig_loaded_at_unix=1\nconfig_active_path={}\nroute_available=true\nmatching_available=true\nmatching_unavailable_reason=none\n",
            expected.build_commit,
            expected.build_version,
            expected.source,
            expected.route_id,
            expected.backend,
            escape_status_value(&expected.config_path.to_string_lossy()),
        )
    }

    #[test]
    fn a_connected_route_with_output_is_ready() {
        let expected = expected_input_method();
        assert_eq!(
            assess_route_status(&status(&ready_status(&expected)), &expected),
            RouteReadiness::Ready {
                matching_note: None
            }
        );
        let paused = ready_status(&expected).replace("reason=none", "reason=paused");
        assert!(matches!(
            assess_route_status(&status(&paused), &expected),
            RouteReadiness::ConnectedButBlocked { .. }
        ));
    }

    #[test]
    fn archive_build_identity_is_checked_by_the_setup_readiness_path() {
        let mut expected = expected_input_method();
        expected.build_commit = "unknown".into();
        expected.build_version = "1.3.7-src+0123456789abcdef0123456789abcdef".into();
        let ready = status(&ready_status(&expected));
        assert_eq!(
            assess_route_status(&ready, &expected),
            RouteReadiness::Ready {
                matching_note: None
            }
        );

        let stale = status(&ready_status(&expected).replace(
            &expected.build_version,
            "1.3.7-src+fedcba9876543210fedcba9876543210",
        ));
        assert!(matches!(
            assess_route_status(&stale, &expected),
            RouteReadiness::Waiting { reason, .. }
                if reason == "the running daemon is not this WayExpand build"
        ));
    }

    #[test]
    fn application_scopes_wait_for_a_compatible_test_application() {
        let expected = expected_input_method();
        for reason in ["application_scope_unknown", "application_scope_denied"] {
            let fields =
                ready_status(&expected).replace("reason=none", &format!("reason={reason}"));
            assert!(matches!(
                assess_route_status(&status(&fields), &expected),
                RouteReadiness::AwaitingCompatibleApplication { .. }
            ));
        }
    }

    #[test]
    fn replacement_admission_blockers_are_not_ready() {
        let expected = expected_input_method();
        for reason in [
            "replacement_not_admitted",
            "organization_policy_route_incompatible",
        ] {
            let fields =
                ready_status(&expected).replace("reason=none", &format!("reason={reason}"));
            assert!(matches!(
                assess_route_status(&status(&fields), &expected),
                RouteReadiness::ConnectedButBlocked { .. }
            ));
        }
    }

    #[test]
    fn missing_matching_readiness_is_not_reported_as_ready() {
        let expected = expected_input_method();
        let incomplete = ready_status(&expected).replace("matching_unavailable_reason=none\n", "");
        assert!(matches!(
            assess_route_status(&status(&incomplete), &expected),
            RouteReadiness::ConnectedButBlocked { .. }
        ));
    }

    #[test]
    fn started_is_not_ready() {
        let expected = expected_input_method();
        let ready = ready_status(&expected);
        let waiting = |fields: &str, expected: &ExpectedSetupRoute| {
            matches!(
                assess_route_status(&status(fields), expected),
                RouteReadiness::Waiting { .. }
            )
        };
        // Another build (the old daemon before the restart took effect).
        assert!(waiting(
            &ready.replace(
                &format!("daemon_commit={}\n", expected.build_commit),
                "daemon_commit=old\n"
            ),
            &expected
        ));
        // Another route than the one just started.
        assert!(waiting(
            &ready,
            &ExpectedSetupRoute {
                source: "evdev".into(),
                ..expected.clone()
            }
        ));
        assert!(waiting(
            &ready,
            &ExpectedSetupRoute {
                route_id: "other-route".into(),
                ..expected.clone()
            }
        ));
        assert!(waiting(
            &ready,
            &ExpectedSetupRoute {
                backend: "other-backend".into(),
                ..expected.clone()
            }
        ));
        assert!(waiting(
            &ready,
            &ExpectedSetupRoute {
                config_path: "/other/config.toml".into(),
                ..expected.clone()
            }
        ));
        // Another input method holds the compositor interface, or the
        // socket is unreachable: the daemon reports itself reconnecting.
        assert!(waiting(
            &ready.replace("state=connected", "state=reconnecting"),
            &expected
        ));
        // Mandatory pass-through or output is unavailable.
        assert!(waiting(
            &ready.replace("route_available=true", "route_available=false"),
            &expected
        ));
        assert!(waiting(
            &ready.replace(
                "backend_policy_blocked=false",
                "backend_policy_blocked=true"
            ),
            &expected
        ));
        assert!(waiting(
            &ready.replace("config_state=ok", "config_state=invalid"),
            &expected
        ));
        let portal = ready.replace("state=connected", "state=waiting_for_authorization");
        assert_eq!(
            assess_route_status(&status(&portal), &expected),
            RouteReadiness::Waiting {
                reason: AUTHORIZATION_REASON.into(),
                authorization_required: true,
            }
        );
    }

    #[test]
    fn libei_portal_connection_progress_is_reported_as_permission_wait() {
        let expected = expected_evdev();
        let pending = ready_status(&expected)
            .replace("route_available=true", "route_available=false")
            + "output_connection_state=reconnecting\n";
        assert_eq!(
            assess_route_status(&status(&pending), &expected),
            RouteReadiness::Waiting {
                reason: AUTHORIZATION_REASON.into(),
                authorization_required: true,
            }
        );

        let backoff = pending.replace(
            "output_connection_state=reconnecting",
            "output_connection_state=backoff",
        );
        assert!(matches!(
            assess_route_status(&status(&backoff), &expected),
            RouteReadiness::Waiting { reason, .. }
                if reason == "no output route for replacements is available"
        ));
    }
}
