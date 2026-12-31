//! Pause and resume that reach every process doing automatic expansion
//! (WX-1229D-01), shared by the CLI, the GUI and the TUI.
//!
//! Every pause and every resume is its own operation in the shared state
//! file (`wayexpand_core::record_expansion_pause_at`). The daemon records it
//! and acknowledges it once its own reactor has applied it; the IBus engine
//! (another process) applies it to every input context and publishes the
//! operation it applied. A request is reported as done only when its own
//! operation is confirmed (WX-1230-03), and only when each route that could
//! still expand has confirmed it (WX-1230-02): the absence of an engine's
//! status is not evidence that no engine runs.

use std::time::{Duration, Instant};

use wayexpand_core::{ExpansionPauseReading, ExpansionPauseState};

use crate::telemetry::IbusStatusReading;

/// How long to wait for the IBus engine to confirm a pause or resume. The
/// engine looks at the state every 100 ms.
pub const ENGINE_PAUSE_TIMEOUT: Duration = Duration::from_secs(3);

/// What became of a requested pause or resume in the IBus engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnginePause {
    /// No WayExpand IBus engine runs for this user (checked among the
    /// running processes, not inferred from missing status). One started
    /// later reads the state before it serves any input context.
    Absent,
    /// The one running engine applied this very operation.
    Applied,
    /// The running engine predates the shared pause and ignores it.
    Unsupported,
    /// An engine runs, but whether it applied the operation cannot be told:
    /// its status is missing, expired, from another process, or several
    /// engines run. The reason is for the user.
    Unconfirmed(String),
    /// The running engine did not apply the operation in time.
    TimedOut,
    /// Another pause or resume was recorded after this one.
    Superseded,
    /// Neither the engine's status nor the pause state can be found:
    /// `XDG_RUNTIME_DIR` is not set here.
    Unconfirmable,
}

/// One look at the engine: a final answer, or still waiting (with the
/// answer to give if time runs out).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Observation {
    Final(EnginePause),
    Pending(EnginePause),
}

/// Which pause state an engine follows and where it publishes its status,
/// resolved the way the engine resolves them (WX-1230E-02). Two processes
/// serve the same route when these agree, however their environments spell
/// them: an engine started with only `XDG_RUNTIME_DIR` and a client given
/// the default socket in `WAYEXPAND_SOCKET` read the same state file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RouteIdentity {
    /// The pause state file of the daemon socket the environment reaches.
    pause_state: std::path::PathBuf,
    /// The runtime directory the engine publishes its status in.
    status_directory: Option<std::path::PathBuf>,
}

/// How one engine process relates to this route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EngineRoute {
    /// It follows this route's pause state (or cannot be told apart from
    /// one that does: it counts, so a pause is never confirmed past it).
    This,
    /// It follows another socket's pause state but publishes into this
    /// route's status directory: same session, different scope.
    OtherInThisSession,
    /// Another session, or an engine that follows no pause state at all.
    Unrelated,
}

/// The engines found among the user's processes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct EngineScan {
    /// Engines serving this route.
    this_route: Vec<u32>,
    /// Engines in this session that follow another socket's pause.
    other_routes: Vec<u32>,
}

impl EngineScan {
    /// Why one engine's status cannot speak for every engine that may
    /// expand in this session (WX-1230F-01): several engines on this route,
    /// or any engine of this session that follows another socket's pause.
    /// The one rule used by pause confirmation, status and the GUI/TUI.
    fn ambiguity(&self) -> Option<String> {
        let pids = |pids: &[u32]| {
            pids.iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        if !self.other_routes.is_empty() {
            return Some(format!(
                "a WayExpand IBus engine for another WayExpand socket is running in this session (process {}) and does not follow this pause; pause or resume it through its own socket (WAYEXPAND_SOCKET), or end that process if it is left over",
                pids(&self.other_routes)
            ));
        }
        (self.this_route.len() > 1).then(|| {
            format!(
                "{} WayExpand IBus engines are running (processes {}); run `wayexpand ibus restart` so that one remains",
                self.this_route.len(),
                pids(&self.this_route)
            )
        })
    }
}

/// `path` with `.`, repeated and trailing separators removed, and the
/// existing part resolved (links, `..`), so equivalent spellings agree.
fn canonical_route_path(path: &std::path::Path) -> std::path::PathBuf {
    let lexical: std::path::PathBuf = path.components().collect();
    if let Ok(resolved) = std::fs::canonicalize(&lexical) {
        return resolved;
    }
    match (lexical.parent(), lexical.file_name()) {
        (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
            std::fs::canonicalize(parent).map_or(lexical.clone(), |parent| parent.join(name))
        }
        _ => lexical,
    }
}

/// The route an environment selects; `None` when it selects no pause
/// state (neither variable set) or one relative to an unknown directory.
fn route_identity(
    mut var: impl FnMut(&str) -> Option<std::ffi::OsString>,
) -> Option<RouteIdentity> {
    let socket = wayexpand_core::daemon_socket_path_from(&mut var)?;
    if !socket.is_absolute() {
        return None;
    }
    let status_directory = var("XDG_RUNTIME_DIR")
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from)
        .filter(|directory| directory.is_absolute())
        .map(|directory| canonical_route_path(&directory));
    Some(RouteIdentity {
        pause_state: canonical_route_path(&wayexpand_core::expansion_pause_path_for(&socket)),
        status_directory,
    })
}

/// One variable of a process environment (`/proc/<pid>/environ`).
fn environ_var(environ: &[u8], name: &str) -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::OsStrExt;
    let prefix = format!("{name}=");
    environ
        .split(|byte| *byte == 0)
        .find_map(|entry| entry.strip_prefix(prefix.as_bytes()))
        .map(|value| std::ffi::OsStr::from_bytes(value).to_os_string())
}

/// How an engine with environment `environ` relates to `ours`.
fn engine_route(environ: &[u8], ours: Option<&RouteIdentity>) -> EngineRoute {
    let selects_a_route = ["WAYEXPAND_SOCKET", "XDG_RUNTIME_DIR"]
        .iter()
        .any(|name| environ_var(environ, name).is_some_and(|value| !value.is_empty()));
    let Some(theirs) = route_identity(|name| environ_var(environ, name)) else {
        // A relative socket cannot be resolved from here: it may be ours.
        return if selects_a_route {
            EngineRoute::This
        } else {
            EngineRoute::Unrelated
        };
    };
    match ours {
        // This client's own route cannot be resolved (a relative socket):
        // any engine that selects a route may read the same pause state,
        // so it counts as this route, never as unrelated.
        None => EngineRoute::This,
        Some(ours) if theirs.pause_state == ours.pause_state => EngineRoute::This,
        // Unrelated only when both status directories are known and
        // differ: one that cannot be resolved may be this session's, and an
        // engine there keeps expanding through this pause (WX-1230F-01).
        Some(ours)
            if theirs.status_directory.is_none()
                || ours.status_directory.is_none()
                || theirs.status_directory == ours.status_directory =>
        {
            EngineRoute::OtherInThisSession
        }
        _ => EngineRoute::Unrelated,
    }
}

/// The user's processes whose command is `wayexpand-ibus`, by how they
/// relate to this route (WX-1230B-03, WX-1230E-02). Only a process that is
/// gone (exited during the scan) is skipped; any other failure to inspect
/// one is an error, never taken for absence. A process whose environment
/// cannot be read is counted as serving this route.
fn engine_processes() -> std::io::Result<EngineScan> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let gone = |error: &std::io::Error| {
        error.kind() == std::io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
    };
    let ours = route_identity(|name| std::env::var_os(name));
    let mut scan = EngineScan::default();
    for entry in std::fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(error) if gone(&error) => continue,
            Err(error) => return Err(error),
        };
        if metadata.uid() != uid {
            continue;
        }
        match std::fs::read_to_string(entry.path().join("comm")) {
            Ok(comm) if comm.trim_end() == "wayexpand-ibus" => {}
            Ok(_) => continue,
            Err(error) if gone(&error) => continue,
            Err(error) => return Err(error),
        }
        let route = match std::fs::read(entry.path().join("environ")) {
            Ok(environ) => engine_route(&environ, ours.as_ref()),
            Err(error) if gone(&error) => continue,
            // Unreadable but running: it may serve this route.
            Err(_) => EngineRoute::This,
        };
        match route {
            EngineRoute::This => scan.this_route.push(pid),
            EngineRoute::OtherInThisSession => scan.other_routes.push(pid),
            EngineRoute::Unrelated => {}
        }
    }
    Ok(scan)
}

/// Judge one look. `operation` is what was requested, `current` the shared
/// state now, `engines` the running engine processes and `status` the
/// engine status as read now.
fn observe(
    operation: &ExpansionPauseState,
    current: &ExpansionPauseReading,
    engines: &std::io::Result<EngineScan>,
    status: Option<&IbusStatusReading>,
) -> Observation {
    if current.token().as_deref() != Some(operation.token().as_str()) {
        return Observation::Final(EnginePause::Superseded);
    }
    let engines = match engines {
        Ok(engines) => engines,
        Err(error) => {
            return Observation::Final(EnginePause::Unconfirmed(format!(
                "the running processes could not be listed ({})",
                error.kind()
            )))
        }
    };
    // A resume with no engine on this route is done: nothing on this route
    // can still apply the pause, and an engine started later reads the
    // record. Another socket's engine never reads it, so it cannot make a
    // resume uncertain (a pause, which it would ignore, stays unconfirmed).
    if !operation.paused && engines.this_route.is_empty() {
        return Observation::Final(EnginePause::Absent);
    }
    if let Some(reason) = engines.ambiguity() {
        // One status file cannot confirm them all.
        return Observation::Final(EnginePause::Unconfirmed(reason));
    }
    let pid = match engines.this_route.as_slice() {
        [] => return Observation::Final(EnginePause::Absent),
        [pid] => *pid,
        _ => unreachable!("several engines are an ambiguity"),
    };
    let Some(reading) = status else {
        // A starting engine publishes shortly; keep waiting.
        return Observation::Pending(EnginePause::Unconfirmed(format!(
            "the WayExpand IBus engine (process {pid}) publishes no status"
        )));
    };
    if !reading.live || reading.status.pid != pid {
        // An older engine's status, not yet replaced by the running
        // engine's: never evidence for the engine running now.
        return Observation::Pending(EnginePause::Unconfirmed(format!(
            "the WayExpand IBus engine's status is from process {}, not from the running engine (process {pid})",
            reading.status.pid
        )));
    }
    let Some(applied) = reading.status.expansion_paused else {
        return Observation::Final(EnginePause::Unsupported);
    };
    if applied == operation.paused
        && reading.status.expansion_pause_operation.as_deref() == Some(operation.token().as_str())
    {
        Observation::Final(EnginePause::Applied)
    } else {
        Observation::Pending(EnginePause::TimedOut)
    }
}

/// Wait until the IBus engine applied `operation`, or `timeout`.
pub fn await_engine_pause(operation: &ExpansionPauseState, timeout: Duration) -> EnginePause {
    let Some(path) = wayexpand_core::expansion_pause_path() else {
        return EnginePause::Unconfirmable;
    };
    if crate::telemetry::status_path().is_none() {
        return EnginePause::Unconfirmable;
    }
    let deadline = Instant::now() + timeout;
    loop {
        let current = wayexpand_core::read_expansion_pause_at(&path);
        let engines = engine_processes();
        let status = crate::telemetry::read_status();
        match observe(operation, &current, &engines, status.as_ref()) {
            Observation::Final(answer) => return answer,
            Observation::Pending(answer) if Instant::now() >= deadline => return answer,
            Observation::Pending(_) => std::thread::sleep(Duration::from_millis(25)),
        }
    }
}

/// The pause in effect through the running IBus engine, for front ends
/// that cannot ask the daemon; `None` unless exactly one engine serves this
/// route, the status is its own (the same evidence a pause confirmation
/// needs, WX-1230B-03), and what it applies agrees with what is recorded:
/// a pending pause or resume is unknown, never shown as done (WX-1230B-08).
pub fn engine_paused() -> Option<bool> {
    let reading = crate::telemetry::read_status()?;
    let single = matches!(
        engine_processes(),
        Ok(scan) if scan.ambiguity().is_none() && scan.this_route.as_slice() == [reading.status.pid]
    );
    if !(reading.live && single) {
        return None;
    }
    match current_pause_agreement(
        reading.status.expansion_paused,
        reading.status.expansion_pause_operation.as_deref(),
    ) {
        PauseAgreement::Paused => Some(true),
        PauseAgreement::Running => Some(false),
        _ => None,
    }
}

/// The pause in effect through the IBus engine serving this route, for
/// status and health (WX-1230E-10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteEnginePause {
    /// The one engine serving this route published this verdict itself.
    Engine(PauseAgreement),
    /// No live status from the engine serving this route (none runs, it
    /// has not published yet, or the status is another process's).
    NoStatus,
    /// Several engines could follow this route, or one for another socket
    /// shares the session: one status file cannot speak for them. The
    /// reason is for the user.
    Ambiguous(String),
}

/// [`RouteEnginePause`] now. Never taken from an unrelated engine's status.
pub fn route_engine_pause() -> RouteEnginePause {
    let scan = match engine_processes() {
        Ok(scan) => scan,
        Err(error) => {
            return RouteEnginePause::Ambiguous(format!(
                "the running processes could not be listed ({})",
                error.kind()
            ))
        }
    };
    if let Some(reason) = scan.ambiguity() {
        return RouteEnginePause::Ambiguous(reason);
    }
    match crate::telemetry::read_status().filter(|reading| reading.live) {
        Some(reading) if scan.this_route.as_slice() == [reading.status.pid] => {
            RouteEnginePause::Engine(current_pause_agreement(
                reading.status.expansion_paused,
                reading.status.expansion_pause_operation.as_deref(),
            ))
        }
        _ => RouteEnginePause::NoStatus,
    }
}

/// The user's pause as asked for and as the IBus engine applies it, in one
/// verdict (WX-1230B-08): front ends must not show a pause that is only
/// requested as in effect, nor a running engine as expanding while a pause
/// is recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseAgreement {
    /// Neither recorded nor applied.
    Running,
    /// Recorded and applied by the engine, this very operation.
    Paused,
    /// A pause is recorded, but the engine has not applied it: expansion
    /// may still happen.
    PausePending,
    /// A resume is recorded, but the engine still applies a pause.
    ResumePending,
    /// The recorded state cannot be read; it counts as paused, but the
    /// engine's own state decides what happens.
    Unknown,
    /// The engine predates the shared pause.
    Unsupported,
}

impl PauseAgreement {
    /// Stable machine-readable name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Paused => "paused",
            Self::PausePending => "pause_pending",
            Self::ResumePending => "resume_pending",
            Self::Unknown => "unknown",
            Self::Unsupported => "unsupported",
        }
    }
}

/// Compare the recorded pause with what the engine reports it applied.
pub fn pause_agreement(
    recorded: &ExpansionPauseReading,
    applied: Option<bool>,
    applied_operation: Option<&str>,
) -> PauseAgreement {
    let Some(applied) = applied else {
        return PauseAgreement::Unsupported;
    };
    match recorded {
        ExpansionPauseReading::Unknown => PauseAgreement::Unknown,
        ExpansionPauseReading::Absent if applied => PauseAgreement::ResumePending,
        ExpansionPauseReading::Absent => PauseAgreement::Running,
        ExpansionPauseReading::State(state) => {
            let this_operation = applied_operation == Some(state.token().as_str());
            match (state.paused, applied) {
                (true, true) if this_operation => PauseAgreement::Paused,
                (true, _) => PauseAgreement::PausePending,
                (false, true) => PauseAgreement::ResumePending,
                (false, false) => PauseAgreement::Running,
            }
        }
    }
}

/// The verdict when no engine serving this route has published a usable
/// status: the recorded pause alone. A recorded pause that no engine has
/// confirmed is only requested; so is a recorded resume while an engine on
/// this route runs without a usable status, as pause confirmation treats it
/// (it may still apply the pause). A resume is done only with no engine on
/// this route.
pub fn recorded_pause_agreement() -> PauseAgreement {
    let recorded = wayexpand_core::expansion_pause_path()
        .map_or(ExpansionPauseReading::Absent, |path| {
            wayexpand_core::read_expansion_pause_at(&path)
        });
    // An unlistable process table counts as an engine running.
    let engine_running = !matches!(engine_processes(), Ok(scan) if scan.this_route.is_empty());
    recorded_only(&recorded, engine_running)
}

fn recorded_only(recorded: &ExpansionPauseReading, engine_running: bool) -> PauseAgreement {
    match recorded {
        ExpansionPauseReading::Unknown => PauseAgreement::Unknown,
        ExpansionPauseReading::Absent => PauseAgreement::Running,
        ExpansionPauseReading::State(state) if state.paused => PauseAgreement::PausePending,
        ExpansionPauseReading::State(_) if engine_running => PauseAgreement::ResumePending,
        ExpansionPauseReading::State(_) => PauseAgreement::Running,
    }
}

/// [`pause_agreement`] for this route's recorded state.
pub fn current_pause_agreement(
    applied: Option<bool>,
    applied_operation: Option<&str>,
) -> PauseAgreement {
    // Without a pause path nothing can be recorded, and the engine reads
    // the state as absent then; agree with it rather than claim a pause.
    let recorded = wayexpand_core::expansion_pause_path()
        .map_or(ExpansionPauseReading::Absent, |path| {
            wayexpand_core::read_expansion_pause_at(&path)
        });
    pause_agreement(&recorded, applied, applied_operation)
}

/// Whether `error` means no daemon is listening (as opposed to a live
/// daemon that is busy or failed): only then may the state be recorded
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

/// The operation a daemon's `paused` / `resumed` reply names.
fn reply_operation(reply: &str, paused: bool) -> Option<ExpansionPauseState> {
    let expected = if paused { "paused" } else { "resumed" };
    let mut lines = reply.lines();
    if lines.next()? != expected {
        return None;
    }
    let token = lines.find_map(|line| line.strip_prefix("pause_operation="))?;
    let (instance, revision) = token.split_once(':')?;
    Some(ExpansionPauseState {
        instance: instance.to_owned(),
        revision: revision.parse().ok()?,
        paused,
    })
}

/// The operation a daemon applied, from its reply, or why there is none.
fn daemon_operation(reply: &str, paused: bool, what: &str) -> Result<ExpansionPauseState, String> {
    if let Some(message) = refusal(reply) {
        return Err(message);
    }
    // The daemon applied it to its own route before replying.
    reply_operation(reply, paused).ok_or_else(|| {
        format!("the WayExpand service did not name the {what} it recorded, so it cannot be confirmed; restart the service so that it runs the installed version")
    })
}

/// The operation in effect after a direct record, given what a second
/// attempt to reach the daemon returned. A daemon that started meanwhile
/// may have read the state before the write (WX-1230B-02); it reads the
/// state only once its socket listens, so the second attempt reaches it,
/// and the operation it applies (and names) replaces the direct one. A
/// daemon that answers but does not confirm makes the operation unconfirmed:
/// it may be expanding, so success is never reported.
fn after_direct_record(
    direct: ExpansionPauseState,
    recheck: Result<String, wayexpand_core::DaemonClientError>,
    paused: bool,
    what: &str,
) -> Result<ExpansionPauseState, String> {
    match recheck {
        Err(error) if daemon_absent(&error) => Ok(direct),
        Err(error) => Err(format!(
            "the {what} was recorded, but the WayExpand service started meanwhile and did not confirm it: {error}; run `wayexpand status`"
        )),
        Ok(reply) => daemon_operation(&reply, paused, what),
    }
}

/// Pause (`true`) or resume automatic expansion everywhere: through the
/// daemon, or, while it is not running, by recording the shared state for a
/// running IBus engine. Returns the line to show, or why it failed.
pub fn set_expansion_paused(paused: bool) -> Result<String, String> {
    let what = if paused { "pause" } else { "resume" };
    let operation = if paused {
        wayexpand_core::DaemonOperation::Pause
    } else {
        wayexpand_core::DaemonOperation::Resume
    };
    let daemon = wayexpand_core::DaemonClient::from_environment()
        .and_then(|client| client.execute(operation.clone()));
    let recorded = match daemon {
        Ok(reply) => daemon_operation(&reply, paused, what)?,
        // A live daemon that is busy or failed keeps its own pause state;
        // recording only the shared state would leave the two disagreeing.
        Err(error) if !daemon_absent(&error) => return Err(error.to_string()),
        Err(daemon_error) => {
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
            // With neither the daemon nor an IBus engine on this route
            // running there is nothing to pause: report the daemon's error
            // rather than record a pause a service started later would
            // silently obey. An engine following another socket does not
            // read this route's pause, so it does not count.
            // A resume is always recorded: it can only clear a pause, and
            // without the daemon it is the only way to.
            if let Ok(engines) = engine_processes() {
                if engines.this_route.is_empty() && paused {
                    return Err(match engines.ambiguity() {
                        Some(reason) => {
                            format!("{daemon_error}; the {what} was not recorded: {reason}")
                        }
                        None => daemon_error.to_string(),
                    });
                }
            }
            // No daemon: a running IBus engine still obeys the state, and
            // one started later reads it.
            let direct = wayexpand_core::record_expansion_pause(paused).map_err(|error| {
                format!("the WayExpand service is not running ({daemon_error}), and the {what} could not be recorded: {error}")
            })?;
            after_direct_record(
                direct,
                wayexpand_core::DaemonClient::from_environment()
                    .and_then(|client| client.execute(operation)),
                paused,
                what,
            )?
        }
    };
    describe(paused, await_engine_pause(&recorded, ENGINE_PAUSE_TIMEOUT))
}

fn describe(paused: bool, engine: EnginePause) -> Result<String, String> {
    let what = if paused { "pause" } else { "resume" };
    match engine {
        EnginePause::Absent | EnginePause::Applied => {
            Ok(if paused { "paused\n" } else { "resumed\n" }.to_owned())
        }
        EnginePause::Unsupported => Err(format!(
            "the running WayExpand IBus engine predates the shared pause and does not {what}; restart it with `wayexpand ibus restart`, then try again"
        )),
        EnginePause::Unconfirmed(reason) => Err(format!(
            "the {what} was recorded, but whether the WayExpand IBus engine applied it cannot be confirmed: {reason}; run `wayexpand ibus status`"
        )),
        EnginePause::Unconfirmable => Err(format!(
            "the {what} cannot be confirmed because XDG_RUNTIME_DIR is not set; run this from your desktop session"
        )),
        EnginePause::Superseded => Err(format!(
            "another pause or resume was recorded before the WayExpand IBus engine confirmed this {what}; run `wayexpand status` to see where it stands"
        )),
        EnginePause::TimedOut => Err(format!(
            "the WayExpand IBus engine did not confirm the {what} within {} s; run `wayexpand ibus status`",
            ENGINE_PAUSE_TIMEOUT.as_secs()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTANCE: &str = "0123456789abcdef0123456789abcdef";

    fn operation(revision: u64, paused: bool) -> ExpansionPauseState {
        ExpansionPauseState {
            instance: INSTANCE.into(),
            revision,
            paused,
        }
    }

    fn state(revision: u64, paused: bool) -> ExpansionPauseReading {
        ExpansionPauseReading::State(operation(revision, paused))
    }

    /// With no status from this route's engine, the record alone decides:
    /// never `Unsupported` (which says the engine predates the pause).
    #[test]
    fn without_engine_status_the_record_alone_decides() {
        for engine in [false, true] {
            assert_eq!(
                recorded_only(&state(1, true), engine),
                PauseAgreement::PausePending
            );
            assert_eq!(
                recorded_only(&ExpansionPauseReading::Absent, engine),
                PauseAgreement::Running
            );
            assert_eq!(
                recorded_only(&ExpansionPauseReading::Unknown, engine),
                PauseAgreement::Unknown
            );
        }
        // A resume is done only when no engine on this route could still
        // apply the pause, as pause confirmation judges it.
        assert_eq!(
            recorded_only(&state(1, false), false),
            PauseAgreement::Running
        );
        assert_eq!(
            recorded_only(&state(1, false), true),
            PauseAgreement::ResumePending
        );
    }

    /// A resume with no engine on this route is done even past another
    /// socket's engine, which never reads this route's pause; a later
    /// operation still supersedes it.
    #[test]
    fn a_resume_with_no_engine_on_this_route_is_done() {
        let resume = operation(6, false);
        let scan = || {
            Ok(EngineScan {
                this_route: Vec::new(),
                other_routes: vec![77],
            })
        };
        assert_eq!(
            observe(&resume, &state(6, false), &scan(), None),
            Observation::Final(EnginePause::Absent)
        );
        assert_eq!(
            observe(&resume, &state(7, true), &scan(), None),
            Observation::Final(EnginePause::Superseded)
        );
        // An engine on this route still has to confirm a resume.
        let ours = Ok(EngineScan {
            this_route: vec![42],
            other_routes: Vec::new(),
        });
        assert!(matches!(
            observe(&resume, &state(6, false), &ours, None),
            Observation::Pending(_)
        ));
    }

    /// An engine status: `applied` is the published operation as
    /// `(revision, paused)`, `None` for an engine that predates the pause.
    fn status(pid: u32, live: bool, applied: Option<(u64, bool)>) -> IbusStatusReading {
        let mut status = crate::telemetry::IbusTelemetry::new().snapshot();
        status.pid = pid;
        status.expansion_paused = applied.map(|(_, paused)| paused);
        status.expansion_pause_operation =
            applied.map(|(revision, paused)| operation(revision, paused).token());
        IbusStatusReading { status, live }
    }

    fn look(
        requested: &ExpansionPauseState,
        current: &ExpansionPauseReading,
        engines: Vec<u32>,
        reading: Option<IbusStatusReading>,
    ) -> Observation {
        let scan = EngineScan {
            this_route: engines,
            other_routes: Vec::new(),
        };
        observe(requested, current, &Ok(scan), reading.as_ref())
    }

    #[test]
    fn only_the_engines_confirmation_of_this_operation_succeeds() {
        let pause = operation(5, true);
        let current = state(5, true);
        assert_eq!(
            look(
                &pause,
                &current,
                vec![40],
                Some(status(40, true, Some((5, true))))
            ),
            Observation::Final(EnginePause::Applied)
        );
        // The engine still applies the previous operation: keep waiting.
        assert_eq!(
            look(
                &pause,
                &current,
                vec![40],
                Some(status(40, true, Some((4, false))))
            ),
            Observation::Pending(EnginePause::TimedOut)
        );
        // An older engine that ignores the pause.
        assert_eq!(
            look(&pause, &current, vec![40], Some(status(40, true, None))),
            Observation::Final(EnginePause::Unsupported)
        );
    }

    /// WX-1230-02: a running engine without usable status is never taken
    /// for an absent one.
    #[test]
    fn a_running_engine_without_usable_status_is_never_absent() {
        let pause = operation(5, true);
        let current = state(5, true);
        let unconfirmed = |observation: Observation| {
            matches!(
                observation,
                Observation::Pending(EnginePause::Unconfirmed(_))
            )
        };
        // Missing status file: a delayed startup, or a failed writer.
        assert!(unconfirmed(look(&pause, &current, vec![40], None)));
        // Expired status of a process that exited, even one that once
        // applied this very operation.
        assert!(unconfirmed(look(
            &pause,
            &current,
            vec![41],
            Some(status(40, false, Some((5, true))))
        )));
        // A restarted engine: the old engine's acknowledgement does not
        // count for the new one, which has not published yet.
        assert!(unconfirmed(look(
            &pause,
            &current,
            vec![41],
            Some(status(40, true, Some((5, true))))
        )));
        // Once the new engine publishes the operation, it is applied.
        assert_eq!(
            look(
                &pause,
                &current,
                vec![41],
                Some(status(41, true, Some((5, true))))
            ),
            Observation::Final(EnginePause::Applied)
        );
        // Several engines (several IBus daemons) share one status file.
        assert!(matches!(
            look(&pause, &current, vec![40, 41], Some(status(40, true, Some((5, true))))),
            Observation::Final(EnginePause::Unconfirmed(reason))
                if reason.contains("2 WayExpand IBus engines")
        ));
        // Processes that cannot be listed prove nothing.
        assert!(matches!(
            observe(
                &pause,
                &current,
                &Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
                None
            ),
            Observation::Final(EnginePause::Unconfirmed(_))
        ));
    }

    /// No engine process: on a route without IBus the request succeeds
    /// without waiting, whatever stale status is left behind.
    #[test]
    fn no_engine_process_is_absence() {
        let pause = operation(5, true);
        assert_eq!(
            look(&pause, &state(5, true), Vec::new(), None),
            Observation::Final(EnginePause::Absent)
        );
        assert_eq!(
            look(
                &pause,
                &state(5, true),
                Vec::new(),
                Some(status(40, false, Some((1, false))))
            ),
            Observation::Final(EnginePause::Absent)
        );
    }

    /// WX-1230-03: pause, resume, pause by three clients. The engine
    /// acknowledges the third, which is no confirmation of the first, even
    /// though both ask for a pause.
    #[test]
    fn another_operations_acknowledgement_never_confirms_this_one() {
        let first = operation(5, true);
        let third_applied = Some(status(40, true, Some((7, true))));
        assert_eq!(
            look(&first, &state(7, true), vec![40], third_applied.clone()),
            Observation::Final(EnginePause::Superseded)
        );
        assert_eq!(
            look(
                &operation(7, true),
                &state(7, true),
                vec![40],
                third_applied
            ),
            Observation::Final(EnginePause::Applied)
        );
        // resume -> pause -> resume: the same, the other way round.
        assert_eq!(
            look(
                &operation(3, false),
                &state(5, false),
                vec![40],
                Some(status(40, true, Some((5, false))))
            ),
            Observation::Final(EnginePause::Superseded)
        );
        // A recreated state file (a new instance) supersedes too, and an
        // unreadable one confirms nothing.
        let other = ExpansionPauseReading::State(ExpansionPauseState {
            instance: "f".repeat(32),
            revision: 5,
            paused: true,
        });
        assert_eq!(
            look(
                &first,
                &other,
                vec![40],
                Some(status(40, true, Some((5, true))))
            ),
            Observation::Final(EnginePause::Superseded)
        );
        assert_eq!(
            look(&first, &ExpansionPauseReading::Unknown, Vec::new(), None),
            Observation::Final(EnginePause::Superseded)
        );
    }

    #[test]
    fn only_a_confirmed_operation_or_an_absent_engine_reports_success() {
        assert_eq!(describe(true, EnginePause::Applied).unwrap(), "paused\n");
        assert_eq!(describe(false, EnginePause::Absent).unwrap(), "resumed\n");
        let old = describe(true, EnginePause::Unsupported).unwrap_err();
        assert!(old.contains("ibus restart"), "{old}");
        let late = describe(false, EnginePause::TimedOut).unwrap_err();
        assert!(late.contains("did not confirm the resume"), "{late}");
        assert!(describe(true, EnginePause::Unconfirmable).is_err());
        let raced = describe(true, EnginePause::Superseded).unwrap_err();
        assert!(raced.contains("another pause or resume"), "{raced}");
        let unknown = describe(true, EnginePause::Unconfirmed("no status".into())).unwrap_err();
        assert!(
            unknown.contains("cannot be confirmed: no status"),
            "{unknown}"
        );
    }

    #[test]
    fn the_daemons_reply_names_the_operation() {
        let token = format!("pause_operation={INSTANCE}:9");
        assert_eq!(
            reply_operation(&format!("paused\n{token}\n"), true),
            Some(operation(9, true))
        );
        assert_eq!(
            reply_operation(&format!("resumed\n{token}\n"), false),
            Some(operation(9, false))
        );
        // A reply for the other state, or without an operation (an older
        // daemon, or one without a socket), names none.
        assert_eq!(reply_operation(&format!("resumed\n{token}\n"), true), None);
        assert_eq!(reply_operation("paused\n", true), None);
        assert_eq!(
            reply_operation(&format!("paused\npause_operation={INSTANCE}:x\n"), true),
            None
        );
    }

    /// WX-1230B-08: a pause shows as in effect only when the engine applied
    /// the recorded operation; anything else is pending, unknown or running.
    #[test]
    fn the_pause_shown_is_the_one_both_recorded_and_applied() {
        use PauseAgreement as A;
        let paused = state(3, true);
        let token = operation(3, true).token();
        let older = operation(2, true).token();
        assert_eq!(
            pause_agreement(&paused, Some(true), Some(&token)),
            A::Paused
        );
        assert_eq!(
            pause_agreement(&paused, Some(true), Some(&older)),
            A::PausePending
        );
        assert_eq!(pause_agreement(&paused, Some(false), None), A::PausePending);
        let resumed = state(4, false);
        assert_eq!(
            pause_agreement(&resumed, Some(true), Some(&token)),
            A::ResumePending
        );
        assert_eq!(pause_agreement(&resumed, Some(false), None), A::Running);
        let absent = ExpansionPauseReading::Absent;
        assert_eq!(pause_agreement(&absent, Some(false), None), A::Running);
        assert_eq!(pause_agreement(&absent, Some(true), None), A::ResumePending);
        let unknown = ExpansionPauseReading::Unknown;
        assert_eq!(pause_agreement(&unknown, Some(false), None), A::Unknown);
        assert_eq!(pause_agreement(&paused, None, None), A::Unsupported);
    }

    /// WX-1230B-03 / WX-1230E-02: an engine counts when it follows the same
    /// pause state, however its environment spells the route; an engine of
    /// another session does not block a pause, and one for another socket
    /// in this session is reported, never silently left out.
    #[test]
    fn engines_count_by_the_route_they_resolve_not_its_spelling() {
        use EngineRoute::{OtherInThisSession, This, Unrelated};
        let root = wayexpand_core::short_temp_dir()
            .join(format!("wayexpand-pause-route-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let runtime = root.join("run");
        std::fs::create_dir_all(&runtime).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&runtime, &link).unwrap();
        let other_session = root.join("other");
        let r = runtime.display().to_string();
        let ours = |vars: &[(&str, String)]| {
            route_identity(|name| {
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.into())
            })
        };
        let environ = |vars: &[(&str, String)]| {
            vars.iter()
                .flat_map(|(key, value)| format!("{key}={value}\0").into_bytes())
                .collect::<Vec<u8>>()
        };
        let default_route = ours(&[("XDG_RUNTIME_DIR", r.clone())]);
        let explicit_default = [
            ("XDG_RUNTIME_DIR", r.clone()),
            ("WAYEXPAND_SOCKET", format!("{r}/wayexpand.sock")),
        ];
        // Engine with only XDG_RUNTIME_DIR, client with the default socket
        // spelled out: one route (the audit's failing case).
        assert_eq!(
            engine_route(
                &environ(&[("XDG_RUNTIME_DIR", r.clone())]),
                ours(&explicit_default).as_ref()
            ),
            This
        );
        // Equivalent spellings: trailing slash, `.`, doubled separators, a
        // link to the directory, and an empty variable.
        for spelling in [
            vec![("XDG_RUNTIME_DIR", format!("{r}/"))],
            vec![("XDG_RUNTIME_DIR", format!("{r}/./"))],
            vec![("XDG_RUNTIME_DIR", r.replace('/', "//"))],
            vec![("XDG_RUNTIME_DIR", link.display().to_string())],
            vec![
                ("XDG_RUNTIME_DIR", r.clone()),
                ("WAYEXPAND_SOCKET", String::new()),
            ],
            vec![
                ("XDG_RUNTIME_DIR", r.clone()),
                ("WAYEXPAND_SOCKET", format!("{r}//wayexpand.sock")),
            ],
        ] {
            assert_eq!(
                engine_route(&environ(&spelling), default_route.as_ref()),
                This,
                "{spelling:?}"
            );
        }
        // A different socket in this session follows another pause state.
        assert_eq!(
            engine_route(
                &environ(&[
                    ("XDG_RUNTIME_DIR", r.clone()),
                    ("WAYEXPAND_SOCKET", format!("{r}/custom.sock")),
                ]),
                default_route.as_ref()
            ),
            OtherInThisSession
        );
        // An absolute socket elsewhere with no status directory of its own
        // (no XDG_RUNTIME_DIR) may be this session's: never left out.
        assert_eq!(
            engine_route(
                &environ(&[("WAYEXPAND_SOCKET", format!("{r}/custom.sock"))]),
                default_route.as_ref()
            ),
            OtherInThisSession
        );
        // Another session's runtime directory does not count.
        assert_eq!(
            engine_route(
                &environ(&[("XDG_RUNTIME_DIR", other_session.display().to_string())]),
                default_route.as_ref()
            ),
            Unrelated
        );
        // No route variables at all: it reads no pause state.
        assert_eq!(
            engine_route(b"HOME=/home/u\0", default_route.as_ref()),
            Unrelated
        );
        // A look-alike name is not the variable.
        assert_eq!(
            engine_route(
                &environ(&[("XDG_RUNTIME_DIR_OLD", r.clone())]),
                default_route.as_ref()
            ),
            Unrelated
        );
        // This client's route unresolvable: an engine with a route counts.
        assert_eq!(
            engine_route(&environ(&[("XDG_RUNTIME_DIR", r.clone())]), None),
            This
        );
        assert_eq!(engine_route(b"HOME=/home/u\0", None), Unrelated);
        // A relative socket cannot be resolved from here: it may be ours.
        assert_eq!(
            engine_route(
                &environ(&[("WAYEXPAND_SOCKET", "wx.sock".into())]),
                default_route.as_ref()
            ),
            This
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// WX-1230F-01: an engine on this route that applied the operation does
    /// not make the pause done while another socket's engine in this
    /// session keeps expanding; for a pause and for a resume alike.
    #[test]
    fn a_matching_engine_does_not_hide_another_sockets_engine() {
        for paused in [true, false] {
            let operation = operation(5, paused);
            let scan = EngineScan {
                this_route: vec![42],
                other_routes: vec![77],
            };
            let observed = observe(
                &operation,
                &state(5, paused),
                &Ok(scan.clone()),
                Some(&status(42, true, Some((5, paused)))),
            );
            assert!(
                matches!(&observed, Observation::Final(EnginePause::Unconfirmed(reason))
                    if reason.contains("77") && !reason.contains("ibus restart")),
                "{observed:?}"
            );
            // Missing status: still the ambiguity, not a wait for 42.
            assert!(matches!(
                observe(&operation, &state(5, paused), &Ok(scan.clone()), None),
                Observation::Final(EnginePause::Unconfirmed(_))
            ));
            assert!(scan.ambiguity().is_some());
        }
        // Only this route's engine: confirmed as before.
        let single = EngineScan {
            this_route: vec![42],
            other_routes: Vec::new(),
        };
        assert_eq!(single.ambiguity(), None);
        assert_eq!(
            observe(
                &operation(5, true),
                &state(5, true),
                &Ok(single),
                Some(&status(42, true, Some((5, true))))
            ),
            Observation::Final(EnginePause::Applied)
        );
    }

    /// WX-1230E-02: with no engine on this route but one for another socket
    /// in this session, a pause is not reported as done.
    #[test]
    fn another_sockets_engine_in_this_session_is_not_absence() {
        let pause = operation(5, true);
        let scan = EngineScan {
            this_route: Vec::new(),
            other_routes: vec![77],
        };
        assert!(matches!(
            observe(&pause, &state(5, true), &Ok(scan), None),
            Observation::Final(EnginePause::Unconfirmed(reason))
                if reason.contains("another WayExpand socket") && reason.contains("77")
        ));
    }

    /// WX-1230B-02: a daemon that started between the refused connection
    /// and the direct record is reached by the re-check; its operation
    /// replaces the direct one, and a daemon that answers without
    /// confirming makes the operation fail rather than succeed.
    #[test]
    fn a_daemon_started_during_a_direct_record_must_confirm_it() {
        use wayexpand_core::DaemonClientError as E;
        let direct = operation(4, true);
        let absent = || E::Connect {
            path: "/run/user/1/wayexpand.sock".into(),
            source: std::io::Error::from(std::io::ErrorKind::ConnectionRefused),
        };
        assert_eq!(
            after_direct_record(direct.clone(), Err(absent()), true, "pause"),
            Ok(direct.clone())
        );
        let applied = after_direct_record(
            direct.clone(),
            Ok(format!(
                "paused\npause_operation={}\n",
                operation(5, true).token()
            )),
            true,
            "pause",
        );
        assert_eq!(applied, Ok(operation(5, true)));
        for recheck in [
            Err(E::Busy),
            Ok("paused\n".to_owned()),
            Ok("error=pause\nmessage=did not apply it\n".to_owned()),
            Ok(format!(
                "resumed\npause_operation={}\n",
                operation(5, false).token()
            )),
        ] {
            assert!(after_direct_record(direct.clone(), recheck, true, "pause").is_err());
        }
    }

    #[test]
    fn only_an_absent_daemon_allows_the_state_fallback() {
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
