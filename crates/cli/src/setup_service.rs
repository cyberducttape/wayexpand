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
    time::{Duration, Instant},
};

use anyhow::{bail, Result};
use wayexpand_core::{DaemonStatus, CONTROL_STATUS_SCHEMA};

/// Session variables the service reads to reach and identify the desktop.
/// They are imported when this session has them and the manager does not
/// (or has another value).
const SESSION_VARIABLES: [&str; 11] = [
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
    Some(changes)
}

fn session_value(name: &str) -> Option<String> {
    env::var(name).ok().filter(|value| !value.is_empty())
}

/// Bring the manager's environment in line with this session's, for the
/// variables above only, and say what changed.
pub(crate) fn sync_session_environment() -> Result<()> {
    if session_value("WAYLAND_DISPLAY").is_none() && session_value("DISPLAY").is_none() {
        println!("Setup is not running inside a Wayland or X11 session (neither WAYLAND_DISPLAY nor DISPLAY is set), so it left the systemd user environment unchanged.");
        return Ok(());
    }
    let Some(output) =
        crate::setup_ibus::command_output("systemctl", &["--user", "show-environment"])
    else {
        bail!("could not read the systemd user environment (`systemctl --user show-environment` failed); the service may not reach this session");
    };
    let manager = parse_manager_environment(&output);
    let Some(changes) = environment_changes(session_value, &manager) else {
        return Ok(());
    };
    if changes.is_empty() {
        return Ok(());
    }
    if !changes.import.is_empty() {
        let mut arguments = vec!["--user", "import-environment"];
        arguments.extend(changes.import.iter().copied());
        if !crate::setup::run_setup_command("systemctl", &arguments)?.success() {
            bail!("could not give the systemd user manager this session's environment; no service was started");
        }
        println!(
            "Gave the WayExpand service this session's {} (systemctl --user import-environment).",
            changes.import.join(", ")
        );
    }
    if !changes.unset.is_empty() {
        let mut arguments = vec!["--user", "unset-environment"];
        arguments.extend(changes.unset.iter().copied());
        if !crate::setup::run_setup_command("systemctl", &arguments)?.success() {
            bail!("could not remove another session's compositor variables from the systemd user environment; no service was started");
        }
        println!(
            "Removed {} from the systemd user environment: this session does not set {}, so it belongs to another desktop session.",
            changes.unset.join(", "),
            if changes.unset.len() == 1 { "it" } else { "them" }
        );
    }
    if let Some(line) = crate::diagnostics::persistent_environment_line(
        wayexpand_backend_selection::probe_capabilities().compositor,
    ) {
        println!("This lasts until you log out. To keep it, add this to your compositor's startup: {line}");
    }
    Ok(())
}

const AUTHORIZATION_REASON: &str =
    "waiting for the desktop-controlled typing connection; approve the permission prompt if one appears";

/// What the daemon's status says about the route setup just started.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RouteReadiness {
    /// Connected on the expected route, with an output route.
    Ready { matching_note: Option<String> },
    /// Not there yet; `reason` names what is missing.
    Waiting { reason: String },
}

/// Judge a status snapshot. `expected_source` is the capture the started
/// unit runs (`input-method` or `evdev`).
pub(crate) fn assess_route_status(
    status: &DaemonStatus,
    expected_source: &str,
    build_matches: bool,
) -> RouteReadiness {
    let waiting = |reason: &str| RouteReadiness::Waiting {
        reason: reason.to_owned(),
    };
    if status.status_schema() != Some(CONTROL_STATUS_SCHEMA) || !build_matches {
        return waiting("the running daemon is not this WayExpand build");
    }
    if status.field("source") != Some(expected_source) {
        return waiting(&format!(
            "the daemon is not capturing through {expected_source}"
        ));
    }
    match status.field("state") {
        Some("connected") => {}
        Some("authorization_required" | "waiting_for_authorization") => {
            return waiting(AUTHORIZATION_REASON);
        }
        _ => return waiting("the capture connection is not established"),
    }
    if status.bool_field("backend_policy_blocked") == Some(true) {
        return waiting("organization policy blocks this route");
    }
    if status.field("config_state") != Some("ok") {
        return waiting("the daemon could not load the configuration");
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
        return waiting(AUTHORIZATION_REASON);
    }
    if status.bool_field("route_available") != Some(true) {
        return waiting(match status.field("matching_unavailable_reason") {
            Some("keyboard_layout_unavailable") => "the keyboard layout is unavailable",
            _ => "no output route for replacements is available",
        });
    }
    let matching_note = match status.field("matching_unavailable_reason") {
        None | Some("none") => None,
        Some(reason) => Some(reason.to_owned()),
    };
    RouteReadiness::Ready { matching_note }
}

fn unit_failed(service: &str) -> bool {
    crate::setup_ibus::command_output("systemctl", &["--user", "is-failed", service])
        .is_some_and(|state| state.trim() == "failed")
}

/// Wait (bounded) until the daemon serves `expected_source` with an output
/// route. This is not an insertion test: setup's application test remains
/// the step that verifies text.
pub(crate) fn wait_for_route_ready(service: &str, expected_source: &str) -> Result<()> {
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
            let build_matches = crate::doctor::status::daemon_build_matches(
                status.field("daemon_commit"),
                status.field("daemon_version"),
            );
            match assess_route_status(&status, expected_source, build_matches) {
                RouteReadiness::Ready { matching_note } => {
                    println!(
                        "The service is running and connected on the {expected_source} route."
                    );
                    if let Some(note) = matching_note {
                        println!(
                            "Matching is not active yet ({note}); `wayexpand status` explains it."
                        );
                    }
                    return Ok(());
                }
                RouteReadiness::Waiting { reason } => {
                    if reason == AUTHORIZATION_REASON {
                        deadline = started + AUTHORIZATION_TIMEOUT;
                        if !announced_authorization {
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

    fn status(fields: &str) -> DaemonStatus {
        DaemonStatus::parse(&format!("status_schema={CONTROL_STATUS_SCHEMA}\n{fields}"))
    }

    const READY: &str = "source=input-method\nstate=connected\nbackend_policy_blocked=false\nconfig_state=ok\nroute_available=true\nmatching_unavailable_reason=none\n";

    #[test]
    fn a_connected_route_with_output_is_ready() {
        assert_eq!(
            assess_route_status(&status(READY), "input-method", true),
            RouteReadiness::Ready {
                matching_note: None
            }
        );
        let paused = READY.replace("reason=none", "reason=paused");
        assert_eq!(
            assess_route_status(&status(&paused), "input-method", true),
            RouteReadiness::Ready {
                matching_note: Some("paused".into())
            }
        );
    }

    #[test]
    fn started_is_not_ready() {
        let waiting = |fields: &str, source: &str, build: bool| {
            matches!(
                assess_route_status(&status(fields), source, build),
                RouteReadiness::Waiting { .. }
            )
        };
        // Another build (the old daemon before the restart took effect).
        assert!(waiting(READY, "input-method", false));
        // Another route than the one just started.
        assert!(waiting(READY, "evdev", true));
        // Another input method holds the compositor interface, or the
        // socket is unreachable: the daemon reports itself reconnecting.
        assert!(waiting(
            &READY.replace("state=connected", "state=reconnecting"),
            "input-method",
            true
        ));
        // Mandatory pass-through or output is unavailable.
        assert!(waiting(
            &READY.replace("route_available=true", "route_available=false"),
            "input-method",
            true
        ));
        assert!(waiting(
            &READY.replace(
                "backend_policy_blocked=false",
                "backend_policy_blocked=true"
            ),
            "input-method",
            true
        ));
        assert!(waiting(
            &READY.replace("config_state=ok", "config_state=invalid"),
            "input-method",
            true
        ));
        let portal = READY.replace("state=connected", "state=waiting_for_authorization");
        assert_eq!(
            assess_route_status(&status(&portal), "input-method", true),
            RouteReadiness::Waiting {
                reason: AUTHORIZATION_REASON.into()
            }
        );
    }

    #[test]
    fn libei_portal_connection_progress_is_reported_as_permission_wait() {
        let pending = READY
            .replace("source=input-method", "source=evdev\nbackend=libei")
            .replace("route_available=true", "route_available=false")
            + "output_connection_state=reconnecting\n";
        assert_eq!(
            assess_route_status(&status(&pending), "evdev", true),
            RouteReadiness::Waiting {
                reason: AUTHORIZATION_REASON.into()
            }
        );

        let backoff = pending.replace(
            "output_connection_state=reconnecting",
            "output_connection_state=backoff",
        );
        assert!(matches!(
            assess_route_status(&status(&backoff), "evdev", true),
            RouteReadiness::Waiting { reason }
                if reason == "no output route for replacements is available"
        ));
    }
}
