//! Commands that talk to the running daemon over its control socket.

use super::Args;
use crate::*;
use std::io::IsTerminal;

/// What to say when nothing listens on the control socket: the next step,
/// not only the socket error. An IBus engine expands without the service,
/// so its absence alone does not mean WayExpand is off.
pub(crate) fn not_running_message(
    error: &str,
    ibus_engine_running: bool,
    services: &crate::services::ServiceInventory,
) -> String {
    let next = if ibus_engine_running {
        "WayExpand's IBus engine is running without it; see `wayexpand ibus status`.".to_owned()
    } else {
        services.start_advice()
    };
    format!("the WayExpand background service is not running ({error})\n{next}")
}

pub(crate) fn control_command(requested: &str, mut args: Args) -> Result<()> {
    let status_argument = args.next();
    let requested_json = status_argument.as_deref() == Some("--json");
    let requested_raw = requested == "status" && status_argument.as_deref() == Some("--raw");
    if status_argument.is_some() && !requested_json && !requested_raw {
        usage_bail!("usage: wayexpand {requested} [--json]");
    }
    if args.next().is_some() {
        usage_bail!("usage: wayexpand {requested} [--json]");
    }
    if matches!(requested, "pause" | "resume") {
        // Reaches the daemon and the IBus engine, and succeeds only once
        // the engine (when one runs) confirms (WX-1229D-01).
        let reply = wayexpand_backend_ibus::pause::set_expansion_paused(requested == "pause")
            .map_err(daemon_error)?;
        if requested_json {
            println!("{}", status_as_json(&reply)?);
        } else {
            print!("{reply}");
        }
        return Ok(());
    }
    let operation = match requested {
        "status" => wayexpand_core::DaemonOperation::Status,
        "focus" => wayexpand_core::DaemonOperation::Focus,
        "reload" => wayexpand_core::DaemonOperation::Reload,
        "pause" => wayexpand_core::DaemonOperation::Pause,
        "resume" => wayexpand_core::DaemonOperation::Resume,
        "stop" => wayexpand_core::DaemonOperation::Stop,
        _ => return Err(daemon_error("unknown daemon operation")),
    };
    let response = wayexpand_core::DaemonClient::from_environment()
        .and_then(|client| client.execute(operation))
        .map_err(|error| {
            daemon_error(if wayexpand_backend_ibus::pause::daemon_absent(&error) {
                not_running_message(
                    &error.to_string(),
                    wayexpand_backend_ibus::pause::engine_running(),
                    &crate::services::ServiceInventory::probe(),
                )
            } else {
                error.to_string()
            })
        })?;
    if let Some(message) = response
        .strip_prefix("error=policy\nmessage=")
        .map(str::trim)
    {
        return Err(daemon_error(message.to_owned()));
    }
    let build_warning = (requested == "status")
        .then(|| daemon_build_warning(&response, build_info::COMMIT, build_info::VERSION))
        .flatten();
    if requested_json {
        let mut status = status_as_json(&response)?;
        if requested == "status" {
            status["client_commit"] = serde_json::json!(build_info::COMMIT);
            status["client_version"] = serde_json::json!(build_info::VERSION);
            status["daemon_build_matches_client"] = serde_json::json!(daemon_build_matches(
                &response,
                build_info::COMMIT,
                build_info::VERSION
            ));
            status["daemon_build_warning"] = serde_json::json!(build_warning);
        }
        println!("{status}");
    } else if requested == "status" && !requested_raw && std::io::stdout().is_terminal() {
        // A person at a terminal gets a short answer; pipes and scripts keep
        // the full key=value report (also `--raw`).
        print!("{}", human_status(&status_as_json(&response)?));
        if let Some(warning) = build_warning {
            eprintln!("warning: {warning}");
        }
    } else {
        print!("{response}");
        if let Some(warning) = build_warning {
            eprintln!("warning: {warning}");
        }
    }
    Ok(())
}

/// The pause line for the IBus route: what the engine is under, from the
/// pause both recorded and applied, or (with no live engine status) what
/// this service holds. `None` when nothing is paused or pending.
pub(crate) fn companion_pause_line(
    engine: &wayexpand_backend_ibus::pause::RouteEnginePause,
    service_paused: bool,
) -> Option<String> {
    use wayexpand_backend_ibus::pause::PauseAgreement as A;
    use wayexpand_backend_ibus::pause::RouteEnginePause as E;
    let agreement = match engine {
        E::Engine(agreement) => Some(*agreement),
        E::NoStatus => None,
        // Never "paused everywhere" on one engine's word (WX-1230E-10).
        E::Ambiguous(reason) => {
            return Some(format!(
                "  Engines: more than one WayExpand IBus engine may be expanding, so a pause cannot be confirmed for all of them: {reason}.\n"
            ))
        }
    };
    Some(match agreement {
        Some(A::Running) => return None,
        Some(A::Paused) => "  Paused: expansion is paused everywhere. `wayexpand resume` resumes.\n",
        Some(A::PausePending) => "  Paused: a pause was requested, but the IBus engine has not applied it yet, so it may still expand; run `wayexpand pause` again or `wayexpand ibus restart`.\n",
        Some(A::ResumePending) => "  Paused: a resume was requested, but the IBus engine still applies the pause; run `wayexpand resume` again or `wayexpand ibus restart`.\n",
        Some(A::Unknown) => "  Paused: the recorded pause cannot be read, so it counts as paused; `wayexpand pause` or `wayexpand resume` records it again.\n",
        Some(A::Unsupported) => "  Pause: this IBus engine predates the shared pause; `wayexpand ibus restart` loads the installed one.\n",
        None if service_paused => "  Paused: expansion is paused; the IBus engine reports no status yet, so `wayexpand ibus status` shows whether it applied the pause. `wayexpand resume` resumes.\n",
        None => return None,
    }.to_owned())
}

/// A few lines a person can read: is it running, is it expanding (and if
/// not, why, in words), which library, and where to go next.
pub(crate) fn human_status(status: &serde_json::Value) -> String {
    let text = |key: &str| status.get(key).and_then(serde_json::Value::as_str);
    let flag = |key: &str| status.get(key).and_then(serde_json::Value::as_bool);
    let mut out = String::new();
    let companion = crate::doctor::status::is_ibus_control_companion(status);
    if companion {
        out.push_str("WayExpand is running on the IBus route.\n");
        out.push_str("  Expanding: done by the WayExpand IBus input source; check it with `wayexpand ibus status`.\n");
        out.push_str("  This service: Quick Picker and hotkey output.\n");
        // The engine, not this service, matches: state the pause it is
        // actually under, recorded and applied together (WX-1230B-08).
        // Only the one engine serving this route speaks for it (WX-1230E-10).
        let engine = wayexpand_backend_ibus::pause::route_engine_pause();
        if let Some(line) = companion_pause_line(&engine, flag("paused") == Some(true)) {
            out.push_str(&line);
        }
    } else {
        out.push_str(&format!(
            "WayExpand is {}.\n",
            match text("state") {
                Some("running" | "connected") => "running",
                Some(other) => other,
                None => "in an unknown state",
            }
        ));
        let expanding = match (flag("paused"), flag("matching_available")) {
            (Some(true), _) => "no, paused (run `wayexpand resume`)".to_owned(),
            (_, Some(true)) => "yes".to_owned(),
            (_, Some(false)) => format!(
                "no, {}",
                match text("matching_unavailable_reason").unwrap_or("unknown") {
                    "capture_disconnected" => "no keyboard capture is connected",
                    "keyboard_layout_unavailable" => "the keyboard layout is unknown",
                    "replacement_route_unavailable" =>
                        "no way to type the replacement is connected",
                    "replacement_not_admitted" => "the safety setting refuses replacing text here",
                    // The daemon reports this reason while the library is
                    // still loading too; only a finished load can have failed.
                    "configuration_unhealthy" if text("config_state") == Some("loading") =>
                        "waiting for the snippet library to load",
                    "configuration_unhealthy" => "the snippet library did not load",
                    "organization_policy_route_incompatible" =>
                        "your organization's policy does not allow this typing route",
                    "profile_assignments_unavailable" =>
                        "the application profile assignment file cannot be read (run `wayexpand profile reset-assignments`)",
                    "application_scope_unknown" => "the focused application is not identified",
                    "application_scope_denied" =>
                        "the focused application is not in the allowed list",
                    "paused" => "paused (run `wayexpand resume`)",
                    other => other,
                }
            ),
            _ => "unknown".to_owned(),
        };
        out.push_str(&format!("  Expanding: {expanding}\n"));
        if let (Some(source), Some(backend)) = (text("source"), text("backend")) {
            out.push_str(&format!(
                "  Route: reads keys with {source}, types with {backend}\n"
            ));
        }
    }
    if let Some(config) = text("config") {
        let snippets = status
            .get("config_enabled_expansions")
            .and_then(serde_json::Value::as_u64)
            .map(|count| format!(", {count} snippet(s) enabled"))
            .unwrap_or_default();
        let state = match text("config_state") {
            Some("ok") | None => String::new(),
            // A library switch (an application profile) or a reload is
            // still being loaded; nothing is wrong with it yet.
            Some("loading") => " — loading".to_owned(),
            Some("reload-rejected") => " — last edit rejected; run `wayexpand validate`".to_owned(),
            Some(other) => format!(" — {other}; run `wayexpand validate`"),
        };
        out.push_str(&format!("  Library: {config}{snippets}{state}\n"));
    }
    out.push_str("Problems: `wayexpand debug`   Everything: `wayexpand status --raw`\n");
    out
}

fn daemon_build_warning(
    response: &str,
    client_commit: &str,
    client_version: &str,
) -> Option<&'static str> {
    let status = wayexpand_core::DaemonStatus::parse(response);
    if status.status_schema() != Some(CONTROL_STATUS_SCHEMA) {
        Some("the running daemon's status protocol differs from this CLI; verify this CLI belongs to the active installation and use that installation's `upgrade-status` before deciding whether a restart is needed")
    } else {
        match daemon_build_matches(response, client_commit, client_version) {
            Some(true) => None,
            Some(false) => Some("the running daemon differs from this CLI; verify this CLI belongs to the active installation before updating or restarting the daemon"),
            None => Some("the running daemon build cannot be verified; verify this CLI belongs to the active installation before deciding whether to update or restart it"),
        }
    }
}

fn daemon_build_matches(response: &str, client_commit: &str, client_version: &str) -> Option<bool> {
    let status = wayexpand_core::DaemonStatus::parse(response);
    if status.status_schema() != Some(CONTROL_STATUS_SCHEMA) || client_commit == "unknown" {
        return None;
    }
    if client_version.contains(".dirty-unknown") {
        return None;
    }
    if let Some(daemon_version) = status.field("daemon_version") {
        if daemon_version == "unknown"
            || daemon_version.contains(".dirty-unknown")
            || status
                .field("daemon_commit")
                .is_none_or(|commit| commit == "unknown")
        {
            return None;
        }
        let daemon_commit = status.field("daemon_commit")?;
        return Some(daemon_commit == client_commit && daemon_version == client_version);
    }
    // Older daemons only publish the Git commit. That is adequate for a
    // clean build, but cannot prove identity for a source tree with edits.
    if client_version.contains(".dirty.") {
        return None;
    }
    status
        .field("daemon_commit")
        .filter(|commit| *commit != "unknown")
        .map(|daemon_commit| daemon_commit == client_commit)
}

pub(crate) fn insert_command(args: impl Iterator<Item = String>) -> Result<()> {
    const USAGE: &str = "usage: wayexpand insert [--verified] <trigger>";
    let (verified, trigger) = match args.collect::<Vec<_>>().as_slice() {
        [trigger] if trigger != "--verified" => (false, trigger.clone()),
        [flag, trigger] if flag == "--verified" => (true, trigger.clone()),
        _ => usage_bail!("{USAGE}"),
    };
    if trigger.is_empty() || trigger.chars().any(char::is_control) {
        usage_bail!("a trigger cannot be empty or contain control characters");
    }
    let operation = if verified {
        // Bind the insert to the window focused now; the daemon refuses it
        // if focus has moved by the time it would type.
        let response = control_operation(wayexpand_core::DaemonOperation::Focus)?;
        let focus = wayexpand_core::DaemonFocus::parse(&response)
            .ok_or_else(|| daemon_error("daemon returned an unreadable focus response"))?;
        let (generation, token) = focus.verified_target().ok_or_else(|| {
            daemon_error(
                "cannot verify the insert target: the window tracker does not report an exact \
                 identity for the focused window",
            )
        })?;
        wayexpand_core::DaemonOperation::InsertTarget {
            generation,
            token: token.to_owned(),
            trigger,
        }
    } else {
        wayexpand_core::DaemonOperation::Insert { trigger }
    };
    let response = control_operation(operation)?;
    if response.trim_end() != "insert scheduled" {
        return Err(daemon_error(format!(
            "daemon refused the insert: {}",
            response.trim_end()
        )));
    }
    println!("insert scheduled");
    Ok(())
}

#[cfg(test)]
mod status_build_tests {
    use super::{daemon_build_matches, daemon_build_warning};
    use wayexpand_core::CONTROL_STATUS_SCHEMA;

    #[test]
    fn status_warns_when_daemon_and_client_builds_do_not_match() {
        let status =
            format!("running\nstatus_schema={CONTROL_STATUS_SCHEMA}\ndaemon_commit=old-build\n");
        assert!(daemon_build_warning(&status, "new-build", "1.3.3-dev+new").is_some());
        assert!(daemon_build_warning(&status, "old-build", "1.3.3-dev+old").is_none());
        assert_eq!(
            daemon_build_matches(&status, "new-build", "1.3.3-dev+new"),
            Some(false)
        );
        assert_eq!(
            daemon_build_matches(&status, "old-build", "1.3.3-dev+old"),
            Some(true)
        );

        let dirty_version = "1.3.3-dev+old-build.dirty.1234567890abcdef";
        let same_commit_different_tree = format!(
            "running\nstatus_schema={CONTROL_STATUS_SCHEMA}\ndaemon_commit=old-build\ndaemon_version=1.3.3-dev+old-build.dirty.fedcba0987654321\n"
        );
        assert_eq!(
            daemon_build_matches(&same_commit_different_tree, "old-build", dirty_version),
            Some(false)
        );
        let warning =
            daemon_build_warning(&same_commit_different_tree, "old-build", dirty_version).unwrap();
        assert!(warning.contains("verify this CLI belongs to the active installation"));
        assert!(!warning.contains("restart it before relying"));
        let matching_dirty_tree = format!(
            "running\nstatus_schema={CONTROL_STATUS_SCHEMA}\ndaemon_commit=old-build\ndaemon_version={dirty_version}\n"
        );
        assert_eq!(
            daemon_build_matches(&matching_dirty_tree, "old-build", dirty_version),
            Some(true)
        );
    }

    #[test]
    fn status_warns_when_daemon_identity_is_unavailable_or_protocol_differs() {
        let missing_identity = format!("running\nstatus_schema={CONTROL_STATUS_SCHEMA}\n");
        assert!(daemon_build_warning(&missing_identity, "new-build", "1.3.3-dev+new").is_some());
        assert_eq!(
            daemon_build_matches(&missing_identity, "new-build", "1.3.3-dev+new"),
            None
        );

        for (daemon_commit, daemon_version) in [
            ("old-build", "unknown"),
            ("old-build", "1.3.3-dev+old-build.dirty-unknown"),
            ("unknown", "1.3.3-dev+old-build"),
        ] {
            let status = format!(
                "running\nstatus_schema={CONTROL_STATUS_SCHEMA}\ndaemon_commit={daemon_commit}\ndaemon_version={daemon_version}\n"
            );
            assert!(daemon_build_warning(&status, "old-build", "1.3.3-dev+old").is_some());
            assert_eq!(
                daemon_build_matches(&status, "old-build", "1.3.3-dev+old"),
                None,
                "{daemon_version} must be unverified, not mismatched"
            );
        }

        let legacy_same_commit =
            format!("running\nstatus_schema={CONTROL_STATUS_SCHEMA}\ndaemon_commit=old-build\n");
        assert_eq!(
            daemon_build_matches(
                &legacy_same_commit,
                "old-build",
                "1.3.3-dev+old-build.dirty.1234567890abcdef"
            ),
            None
        );

        let old_protocol = "running\nstatus_schema=1\ndaemon_commit=old-build\n";
        let warning = daemon_build_warning(old_protocol, "old-build", "1.3.3-dev+old")
            .expect("protocol mismatch should warn");
        assert!(warning.contains("verify this CLI belongs to the active installation"));
        assert!(!warning.contains("restart it before relying"));
        assert_eq!(
            daemon_build_matches(old_protocol, "old-build", "1.3.3-dev+old"),
            None
        );
    }
}
