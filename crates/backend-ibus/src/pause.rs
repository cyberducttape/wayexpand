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
}

/// The engine's answer, from its published status: `None` while the
/// requested state is not yet visible.
fn engine_pause_now(paused: bool) -> Option<EnginePause> {
    match crate::telemetry::read_status() {
        Some(reading) if reading.live => match reading.status.expansion_paused {
            None => Some(EnginePause::Unsupported),
            Some(applied) if applied == paused => Some(EnginePause::Applied),
            Some(_) => None,
        },
        _ => Some(EnginePause::NotRunning),
    }
}

/// Wait until the running IBus engine applies `paused`, or `timeout`.
pub fn await_engine_pause(paused: bool, timeout: Duration) -> EnginePause {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(answer) = engine_pause_now(paused) {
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
        .map_err(|error| error.to_string())
        .and_then(|client| client.execute(operation).map_err(|error| error.to_string()));
    let reply = match daemon {
        Ok(reply) => {
            if let Some(message) = reply
                .strip_prefix("error=policy\nmessage=")
                .or_else(|| reply.strip_prefix("error=pause\nmessage="))
            {
                return Err(message.trim().to_owned());
            }
            reply
        }
        Err(daemon_error) => {
            // No daemon: a running IBus engine still obeys the marker.
            if engine_pause_now(!paused) == Some(EnginePause::NotRunning)
                && engine_pause_now(paused) == Some(EnginePause::NotRunning)
            {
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
    }
}
