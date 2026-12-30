//! Pause and resume that reach every process doing automatic expansion
//! (WX-1229D-01), shared by the CLI and the GUI.
//!
//! The daemon records the pause in the shared marker and applies it to its
//! own route; the IBus engine (another process) applies the marker to every
//! input context and publishes what it applied. A pause is reported only
//! once the engine, when one is running, has confirmed it.

use std::time::{Duration, Instant};

/// How long to wait for the IBus engine to confirm a pause or resume. The
/// engine looks at the marker every 100 ms.
pub const ENGINE_PAUSE_TIMEOUT: Duration = Duration::from_secs(3);

/// What the IBus engine did with a requested pause state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnginePause {
    /// No IBus engine is running (it reads the marker when it starts).
    NotRunning,
    /// The running engine applies the requested state to every context.
    Applied,
    /// The running engine predates the shared pause and ignores it.
    Unsupported,
    /// The engine did not confirm in time.
    NotApplied,
    /// Another pause or resume changed the state before the engine
    /// confirmed this one.
    Superseded,
    /// Whether an engine runs cannot be told: its status lives in
    /// `XDG_RUNTIME_DIR`, which is not set here.
    Unconfirmable,
}

/// The engine's answer, from its published status: `None` while the
/// requested state is not yet visible. `marker` is the pause marker as it
/// stands now (`None` when its location is unknown): the engine must
/// report that very marker, so an older status showing the same true or
/// false never confirms this request, and a marker another request has
/// changed since reports [`EnginePause::Superseded`].
fn engine_pause_now(paused: bool, marker: Option<Option<String>>) -> Option<EnginePause> {
    if crate::telemetry::status_path().is_none() {
        return Some(EnginePause::Unconfirmable);
    }
    match crate::telemetry::read_status() {
        Some(reading) if reading.live => {
            if marker
                .as_ref()
                .is_some_and(|current| current.is_some() != paused)
            {
                return Some(EnginePause::Superseded);
            }
            let status = reading.status;
            match status.expansion_paused {
                None => Some(EnginePause::Unsupported),
                Some(applied)
                    if applied == paused
                        && marker
                            .as_ref()
                            .is_none_or(|current| *current == status.expansion_pause_marker) =>
                {
                    Some(EnginePause::Applied)
                }
                Some(_) => None,
            }
        }
        _ => Some(EnginePause::NotRunning),
    }
}

/// Whether a live IBus engine publishes status here.
fn engine_live() -> bool {
    crate::telemetry::read_status().is_some_and(|reading| reading.live)
}

/// The pause the running IBus engine applies, for front ends that cannot
/// ask the daemon; `None` without a live engine that reports it.
pub fn engine_paused() -> Option<bool> {
    crate::telemetry::read_status()
        .filter(|reading| reading.live)
        .and_then(|reading| reading.status.expansion_paused)
}

/// Whether `error` means no daemon is listening (as opposed to a live
/// daemon that is busy or failed): only then may the marker be recorded
/// without it.
fn daemon_absent(error: &wayexpand_core::DaemonClientError) -> bool {
    matches!(
        error,
        wayexpand_core::DaemonClientError::Connect { source, .. }
            if matches!(
                source.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            )
    )
}

/// The message of an `error=<kind>\nmessage=<text>` control reply.
fn refusal(reply: &str) -> Option<String> {
    let rest = reply.strip_prefix("error=")?;
    Some(
        rest.lines()
            .find_map(|line| line.strip_prefix("message="))
            .unwrap_or("the WayExpand service refused the request")
            .trim()
            .to_owned(),
    )
}

/// Wait until the running IBus engine applies `paused`, or `timeout`.
pub fn await_engine_pause(paused: bool, timeout: Duration) -> EnginePause {
    let deadline = Instant::now() + timeout;
    let marker_path = wayexpand_core::expansion_pause_path();
    loop {
        let marker = marker_path
            .as_deref()
            .map(wayexpand_core::expansion_pause_marker_at);
        if let Some(answer) = engine_pause_now(paused, marker) {
            return answer;
        }
        if Instant::now() >= deadline {
            return EnginePause::NotApplied;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Pause (`true`) or resume automatic expansion everywhere: through the
/// daemon, or, while it is not running, by recording the shared marker for
/// a running IBus engine. Returns the line to show, or why it failed.
pub fn set_expansion_paused(paused: bool) -> Result<String, String> {
    let operation = if paused {
        wayexpand_core::DaemonOperation::Pause
    } else {
        wayexpand_core::DaemonOperation::Resume
    };
    let daemon = wayexpand_core::DaemonClient::from_environment()
        .and_then(|client| client.execute(operation));
    let reply = match daemon {
        Ok(reply) => {
            if let Some(message) = refusal(&reply) {
                return Err(message);
            }
            reply
        }
        // A live daemon that is busy or failed keeps its own pause state;
        // recording only the marker would leave the two disagreeing.
        Err(error) if !daemon_absent(&error) => return Err(error.to_string()),
        Err(daemon_error) => {
            let daemon_error = daemon_error.to_string();
            // No daemon: a running IBus engine still obeys the marker.
            if crate::telemetry::status_path().is_some() && !engine_live() {
                return Err(daemon_error);
            }
            // Without the daemon to enforce it, honour the administrator's
            // ban on control changes here; an unreadable policy refuses.
            match wayexpand_core::load_organization_policy() {
                Ok(policy) if !policy.disable_control_socket_mutations => {}
                Ok(_) => {
                    return Err("control changes are disabled by organization policy".to_owned())
                }
                Err(error) => {
                    return Err(format!(
                        "the organization policy could not be read: {error}"
                    ))
                }
            }
            wayexpand_core::set_expansion_paused(paused).map_err(|error| {
                format!("the WayExpand service is not running ({daemon_error}), and the pause could not be recorded for the IBus engine: {error}")
            })?;
            if paused { "paused\n" } else { "resumed\n" }.to_owned()
        }
    };
    describe(
        paused,
        reply,
        await_engine_pause(paused, ENGINE_PAUSE_TIMEOUT),
    )
}

fn describe(paused: bool, reply: String, engine: EnginePause) -> Result<String, String> {
    let what = if paused { "pause" } else { "resume" };
    match engine {
        EnginePause::NotRunning | EnginePause::Applied => Ok(reply),
        EnginePause::Unsupported => Err(format!(
            "the running WayExpand IBus engine predates the shared pause and does not {what}; restart it with `wayexpand ibus restart`, then try again"
        )),
        EnginePause::Unconfirmable => Err(format!(
            "the {what} was sent, but whether the WayExpand IBus engine applied it cannot be confirmed because XDG_RUNTIME_DIR is not set; run this from your desktop session"
        )),
        EnginePause::Superseded => Err(format!(
            "another pause or resume changed the state before the WayExpand IBus engine confirmed this {what}; run `wayexpand status` to see where it stands"
        )),
        EnginePause::NotApplied => Err(format!(
            "the WayExpand IBus engine did not confirm the {what} within {} s; run `wayexpand ibus status`",
            ENGINE_PAUSE_TIMEOUT.as_secs()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_confirmed_or_absent_engine_reports_success() {
        assert!(describe(true, "paused\n".into(), EnginePause::Applied).is_ok());
        assert!(describe(true, "paused\n".into(), EnginePause::NotRunning).is_ok());
        let old = describe(true, "paused\n".into(), EnginePause::Unsupported).unwrap_err();
        assert!(old.contains("ibus restart"), "{old}");
        let late = describe(false, "resumed\n".into(), EnginePause::NotApplied).unwrap_err();
        assert!(late.contains("did not confirm the resume"), "{late}");
        assert!(describe(true, "paused\n".into(), EnginePause::Unconfirmable).is_err());
        let raced = describe(true, "paused\n".into(), EnginePause::Superseded).unwrap_err();
        assert!(raced.contains("another pause or resume"), "{raced}");
    }

    #[test]
    fn only_an_absent_daemon_allows_the_marker_fallback() {
        use wayexpand_core::DaemonClientError as E;
        let connect = |kind| E::Connect {
            path: "/run/user/1/wayexpand.sock".into(),
            source: std::io::Error::from(kind),
        };
        assert!(daemon_absent(&connect(std::io::ErrorKind::NotFound)));
        assert!(daemon_absent(&connect(
            std::io::ErrorKind::ConnectionRefused
        )));
        assert!(!daemon_absent(&connect(
            std::io::ErrorKind::PermissionDenied
        )));
        assert!(!daemon_absent(&E::Busy));
        assert!(!daemon_absent(&E::Read {
            source: std::io::Error::from(std::io::ErrorKind::TimedOut)
        }));
    }

    #[test]
    fn every_control_refusal_is_an_error() {
        assert_eq!(
            refusal("error=pause\nmessage=could not record\n").as_deref(),
            Some("could not record")
        );
        assert!(refusal("error=policy\nmessage=disabled by policy\n").is_some());
        assert!(refusal("error=other\n").is_some());
        assert_eq!(refusal("paused\n"), None);
    }
}
