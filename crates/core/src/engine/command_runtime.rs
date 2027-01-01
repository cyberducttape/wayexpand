//! Asynchronous command execution and hotkey action handling.
//!
//! Organizes worker threads for executing expansion commands and hotkey actions
//! with bounded queueing and timeout enforcement.

use std::{
    io::Read,
    process::{Child, ChildStderr, ChildStdout, Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
pub(super) use wayexpand_process_supervisor::{
    configure_process_group, ChildCgroup, ChildSupervisor,
};

use super::input_generation_matches;
use super::{
    BrokerOperation, BrokerProtocolFailure, BrokerUnavailableReason, CommandConfig,
    CommandEnvironment, CommandError, ProcessWaitFailure, ProcessWaitOperation,
    MAX_COMMAND_OUTPUT_BYTES, MINIMAL_COMMAND_PATH,
};
use zeroize::{Zeroize, Zeroizing};

/// Atomic counters shared by the expansion and hotkey workers. Keeping this
/// state with the runtime module makes queue accounting independent of the
/// engine's matching and transaction state.
pub(super) struct CommandMetricsState {
    pub(super) queue_depth: AtomicUsize,
    pub(super) in_flight: AtomicUsize,
    pub(super) queue_rejected_total: AtomicU64,
    pub(super) timeout_total: AtomicU64,
    pub(super) cancelled_total: AtomicU64,
    pub(super) failure_total: AtomicU64,
}

impl CommandMetricsState {
    pub(super) fn new() -> Self {
        Self {
            queue_depth: AtomicUsize::new(0),
            in_flight: AtomicUsize::new(0),
            queue_rejected_total: AtomicU64::new(0),
            timeout_total: AtomicU64::new(0),
            cancelled_total: AtomicU64::new(0),
            failure_total: AtomicU64::new(0),
        }
    }

    pub(super) fn record_error(&self, timeout: bool, cancelled: bool) {
        if timeout {
            self.timeout_total.fetch_add(1, Ordering::Relaxed);
        } else if cancelled {
            self.cancelled_total.fetch_add(1, Ordering::Relaxed);
        } else {
            self.failure_total.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(super) enum QueueSendError {
    Full,
    Unavailable,
}

/// Execute one configured command with bounded output, timeout enforcement,
/// and process-group cleanup. The engine owns policy decisions; this module
/// owns the process lifecycle and I/O mechanics.
pub fn run_command(command: &CommandConfig) -> Result<String, CommandError> {
    run_command_with_shutdown(command, None)
}

/// Execute a command that may be cancelled by its owner. Cancellation is
/// checked before spawning and while waiting; on Unix the whole process group
/// is killed before this function returns.
pub fn run_command_cancellable(
    command: &CommandConfig,
    cancelled: &AtomicBool,
) -> Result<String, CommandError> {
    run_command_with_shutdown(command, Some(cancelled))
}

pub(super) fn run_command_with_shutdown(
    command: &CommandConfig,
    shutdown: Option<&AtomicBool>,
) -> Result<String, CommandError> {
    run_command_with_parameters(command, &std::collections::HashMap::new(), shutdown)
}

pub(super) fn run_command_with_parameters(
    command: &CommandConfig,
    parameters: &std::collections::HashMap<String, String>,
    shutdown: Option<&AtomicBool>,
) -> Result<String, CommandError> {
    run_command_with_parameters_and_generation(command, parameters, shutdown, None, None)
}

/// The authorization a snippet form was opened under (WX-1230E-01).
/// The longest a form's broker request may take to write while it holds
/// the start gate, which pause and input also take (WX-1230F-08). Requests
/// are at most 1 MiB and a broker that reads writes them in milliseconds.
pub(super) const FORM_ADMISSION_BUDGET: Duration = Duration::from_millis(250);

pub(super) struct FormAuthorization<'a> {
    pub(super) current: &'a AtomicU64,
    pub(super) expected: u64,
    pub(super) gate: &'a std::sync::Mutex<()>,
}

/// Run a snippet form's action only while the form's authorization stands.
/// The check is linearized with the irreversible start: the process spawn,
/// or sending the broker request. A pause applied after that point cannot
/// undo the action; its output is still refused by the engine. A direct
/// command is also stopped if the authorization is revoked while it runs.
pub(super) fn run_form_command(
    command: &CommandConfig,
    parameters: &std::collections::HashMap<String, String>,
    shutdown: &AtomicBool,
    authorization: FormAuthorization<'_>,
) -> Result<String, CommandError> {
    if let Some(action_id) = &command.action {
        return run_broker_action(
            action_id,
            command,
            parameters,
            Some(shutdown),
            true,
            Some(&authorization),
        );
    }
    run_command_with_parameters_and_generation(
        command,
        parameters,
        Some(shutdown),
        Some((authorization.current, authorization.expected)),
        Some(authorization.gate),
    )
}

/// Execute an expansion command only while both the daemon runtime and the
/// input context that requested it remain current. The result is still
/// postflight-checked by the engine; this additional check stops a long-running
/// direct child process when focus/input changes instead of merely discarding
/// its eventual output.
pub(super) fn run_command_with_generation(
    command: &CommandConfig,
    shutdown: Option<&AtomicBool>,
    input_generation: &AtomicU64,
    command_start_gate: &std::sync::Mutex<()>,
    expected_generation: u64,
) -> Result<String, CommandError> {
    // Named actions are authorized and supervised by the separate broker.
    // Their lifetime follows that authorization and broker shutdown contract;
    // a focus change is not implicitly treated as revoking an approved action.
    if command.action.is_some() {
        return run_command_with_shutdown(command, shutdown);
    }
    run_command_with_parameters_and_generation(
        command,
        &std::collections::HashMap::new(),
        shutdown,
        Some((input_generation, expected_generation)),
        Some(command_start_gate),
    )
}

fn run_command_with_parameters_and_generation(
    command: &CommandConfig,
    parameters: &std::collections::HashMap<String, String>,
    shutdown: Option<&AtomicBool>,
    input_generation: Option<(&AtomicU64, u64)>,
    command_start_gate: Option<&std::sync::Mutex<()>>,
) -> Result<String, CommandError> {
    if let Some(action_id) = &command.action {
        return run_broker_action(action_id, command, parameters, shutdown, true, None);
    }
    if !parameters.is_empty() {
        return Err(CommandError::PolicyBlocked);
    }
    #[cfg(unix)]
    {
        let cancellation = CommandCancellation {
            shutdown,
            input_generation,
        };
        if cancellation.is_cancelled() {
            return Err(CommandError::StaleInput);
        }
        let mut process = Command::new(&command.program);
        configure_command_environment(&mut process, command);
        process
            .args(&command.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_process_group(&mut process);
        let cgroup =
            ChildCgroup::prepare(&mut process).map_err(|error| CommandError::SpawnFailed {
                detail: format!("could not establish command containment: {error}"),
            })?;
        // Containment setup can take time. Recheck immediately before the
        // irreversible spawn boundary so stale work does not launch merely
        // because its earlier preflight passed.
        let spawn_result =
            with_start_admission(&cancellation, command_start_gate, || process.spawn())?;
        let mut child = spawn_result.map_err(|error| CommandError::SpawnFailed {
            detail: error.to_string(),
        })?;
        let stdout = child.stdout.take().ok_or(CommandError::OutputChannelLost)?;
        let stderr = child.stderr.take().ok_or(CommandError::OutputChannelLost)?;
        run_command_unix(
            child,
            stdout,
            stderr,
            command.timeout_ms,
            &cancellation,
            cgroup,
        )
    }

    #[cfg(not(unix))]
    {
        let _ = (command, shutdown);
        unreachable!("wayexpand-core requires a Unix target")
    }
}

pub(super) struct CommandCancellation<'a> {
    pub(super) shutdown: Option<&'a AtomicBool>,
    pub(super) input_generation: Option<(&'a AtomicU64, u64)>,
}

/// Linearize the final context/shutdown check with the irreversible start.
/// The input reactor takes the same gate when it advances the generation.
/// Tests exercise this production boundary with generated event sequences.
fn with_start_admission<T>(
    cancellation: &CommandCancellation<'_>,
    gate: Option<&std::sync::Mutex<()>>,
    start: impl FnOnce() -> T,
) -> Result<T, CommandError> {
    if let Some(gate) = gate {
        let _admission = gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if cancellation.is_cancelled() {
            return Err(CommandError::StaleInput);
        }
        Ok(start())
    } else if cancellation.is_cancelled() {
        Err(CommandError::StaleInput)
    } else {
        Ok(start())
    }
}

impl CommandCancellation<'_> {
    fn is_cancelled(&self) -> bool {
        self.shutdown
            .is_some_and(|flag| flag.load(Ordering::Acquire))
            || self.input_generation.is_some_and(|(current, expected)| {
                !input_generation_matches(expected, current.load(Ordering::Acquire))
            })
    }
}

pub(super) fn run_broker_hotkey(
    command: &CommandConfig,
    shutdown: Option<&AtomicBool>,
) -> Result<(), CommandError> {
    let Some(action_id) = &command.action else {
        return Err(CommandError::PolicyBlocked);
    };
    run_broker_action(
        action_id,
        command,
        &std::collections::HashMap::new(),
        shutdown,
        false,
        None,
    )
    .map(|_| ())
}

pub(super) fn run_broker_action(
    action_id: &str,
    command: &CommandConfig,
    parameters: &std::collections::HashMap<String, String>,
    shutdown: Option<&AtomicBool>,
    capture_stdout: bool,
    authorization: Option<&FormAuthorization<'_>>,
) -> Result<String, CommandError> {
    let deadline = Instant::now() + Duration::from_millis(command.timeout_ms);
    let revoked = || {
        authorization.is_some_and(|authorization| {
            authorization.current.load(Ordering::Acquire) != authorization.expected
        })
    };
    if shutdown.is_some_and(|flag| flag.load(Ordering::Acquire)) || revoked() {
        return Err(CommandError::StaleInput);
    }
    let socket = std::env::var_os("WAYEXPAND_ACTION_BROKER_SOCKET")
        .or_else(|| {
            std::env::var_os("XDG_RUNTIME_DIR").map(|dir| {
                std::path::PathBuf::from(dir)
                    .join("wayexpand-broker.sock")
                    .into_os_string()
            })
        })
        .ok_or(CommandError::BrokerUnavailable {
            reason: BrokerUnavailableReason::SocketNotConfigured,
        })?;
    let mut client = wayexpand_broker_client::BrokerClient::connect(socket).map_err(|error| {
        CommandError::BrokerUnavailable {
            reason: BrokerUnavailableReason::Connect {
                detail: error.to_string(),
            },
        }
    })?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(CommandError::Timeout);
    }
    client
        .set_io_timeout(remaining)
        .map_err(|error| broker_command_error(BrokerOperation::SetIoTimeout, error))?;
    let env_vars = command
        .pass_env
        .iter()
        .filter_map(|name| {
            std::env::var(name)
                .ok()
                .map(|value| format!("{name}={value}"))
        })
        .collect();
    let mut request = wayexpand_broker_client::ActionRequest {
        action_id: action_id.to_owned(),
        timeout_ms: command.timeout_ms,
        inherit_env: false,
        env_vars,
        stdout_capture: capture_stdout,
        parameters: parameters
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect(),
    };
    let sent = match authorization {
        None => client.send_request(&request),
        Some(authorization) => {
            // Admission is the whole request written while the gate is
            // held, so a pause applied under the gate either precedes it
            // (refused here) or follows a request already handed over.
            // The gate also serializes pause and input, so the write is
            // bounded by FORM_ADMISSION_BUDGET, never by the command's
            // timeout: a broker that stops reading costs the reactor at
            // most that, and the action fails instead (WX-1230F-08).
            let _admission = authorization.gate.lock().unwrap_or_else(|p| p.into_inner());
            let now = Instant::now();
            if revoked()
                || shutdown.is_some_and(|flag| flag.load(Ordering::Acquire))
                || now >= deadline
            {
                for value in request.parameters.values_mut() {
                    value.zeroize();
                }
                return Err(if now >= deadline {
                    CommandError::Timeout
                } else {
                    CommandError::StaleInput
                });
            }
            client.send_request_until(&request, deadline.min(now + FORM_ADMISSION_BUDGET))
        }
    };
    // Parameters are form values the user typed; wipe this copy too.
    for value in request.parameters.values_mut() {
        value.zeroize();
    }
    sent.map_err(|error| broker_command_error(BrokerOperation::SendRequest, error))?;
    if authorization.is_some() {
        // The response wait is outside the gate, on the command's deadline.
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !remaining.is_zero() {
            client
                .set_io_timeout(remaining)
                .map_err(|error| broker_command_error(BrokerOperation::SetIoTimeout, error))?;
        }
    }
    match client
        .recv_response_until(deadline, shutdown)
        .map_err(|error| broker_command_error(BrokerOperation::ReceiveResponse, error))?
    {
        wayexpand_broker_client::ActionResponse::Success(output) if capture_stdout => {
            broker_output_text(output)
        }
        wayexpand_broker_client::ActionResponse::Success(_) => Ok(String::new()),
        wayexpand_broker_client::ActionResponse::Error(error) => {
            Err(CommandError::BrokerRejected(error))
        }
    }
}

fn broker_command_error(
    operation: BrokerOperation,
    error: wayexpand_broker_client::IpcError,
) -> CommandError {
    match error {
        wayexpand_broker_client::IpcError::DeadlineExceeded => CommandError::Timeout,
        wayexpand_broker_client::IpcError::Cancelled => CommandError::StaleInput,
        other if other.is_timeout() => CommandError::Timeout,
        wayexpand_broker_client::IpcError::ConnectionClosed => CommandError::BrokerProtocol {
            operation,
            reason: BrokerProtocolFailure::ConnectionClosed,
        },
        wayexpand_broker_client::IpcError::MessageTooLarge(size, limit) => {
            CommandError::BrokerProtocol {
                operation,
                reason: BrokerProtocolFailure::MessageTooLarge { size, limit },
            }
        }
        wayexpand_broker_client::IpcError::Json(error) => CommandError::BrokerProtocol {
            operation,
            reason: BrokerProtocolFailure::InvalidJson {
                detail: error.to_string(),
            },
        },
        wayexpand_broker_client::IpcError::Io(error) => CommandError::BrokerProtocol {
            operation,
            reason: BrokerProtocolFailure::Io {
                detail: error.to_string(),
            },
        },
    }
}

fn broker_output_text(
    mut output: wayexpand_broker_client::ActionOutput,
) -> Result<String, CommandError> {
    // The broker deliberately keeps a successful protocol response when
    // output is bounded, but a text expansion must never inject an incomplete
    // stdout value as if it were complete. Broker stderr is not returned as
    // expansion text or copied into the public command error.
    if output.stdout_truncated {
        return Err(CommandError::OutputTooLarge);
    }
    Ok(std::mem::take(&mut output.stdout))
}

#[cfg(unix)]
pub(super) fn run_command_unix(
    child: Child,
    mut stdout: ChildStdout,
    mut stderr: ChildStderr,
    timeout_ms: u64,
    cancellation: &CommandCancellation<'_>,
    cgroup: Option<ChildCgroup>,
) -> Result<String, CommandError> {
    let mut guard = ChildSupervisor::new_with_cgroup(child, cgroup);
    set_nonblocking_stdout(&stdout)?;
    set_nonblocking_stderr(&stderr)?;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    // Command output may contain secrets even when the command ultimately
    // fails. Zeroizing owns every accumulated byte across all early returns.
    let mut bytes = Zeroizing::new(Vec::new());
    let mut stdout_eof = false;
    let mut stderr_eof = false;

    let status = loop {
        if cancellation.is_cancelled() {
            return Err(CommandError::StaleInput);
        }
        if !stdout_eof {
            stdout_eof =
                read_available_stdout(&mut stdout, &mut bytes, Some(deadline), cancellation)?;
        }
        if !stderr_eof {
            stderr_eof = read_available_stderr(&mut stderr)?;
        }
        if guard
            .has_exited()
            .map_err(|error| CommandError::WaitFailed {
                operation: ProcessWaitOperation::Observe,
                reason: ProcessWaitFailure::Io {
                    detail: error.to_string(),
                },
            })?
        {
            // On Linux this observation uses waitid(WNOWAIT), so the
            // leader remains a zombie and its PID/PGID cannot be recycled
            // while the process group is cleaned up. Only reap after the
            // group kill. The short delay is a one-time grace period, not a
            // polling interval: it lets a just-started descendant finish
            // deliberately moving into its own session (setsid) before the
            // leader's group is killed.
            thread::sleep(Duration::from_millis(10));
            guard.kill_group();
            break guard.reap().map_err(|error| CommandError::WaitFailed {
                operation: ProcessWaitOperation::Reap,
                reason: ProcessWaitFailure::Io {
                    detail: error.to_string(),
                },
            })?;
        }
        if Instant::now() < deadline {
            wait_for_command_event(
                (!stdout_eof).then_some(&stdout),
                (!stderr_eof).then_some(&stderr),
                guard.pidfd(),
                deadline,
                cancellation.shutdown.is_some() || cancellation.input_generation.is_some(),
            )?;
        } else {
            return Err(CommandError::Timeout);
        }
    };
    let drain_deadline = Instant::now() + Duration::from_millis(100);
    while (!stdout_eof || !stderr_eof) && Instant::now() < drain_deadline {
        stdout_eof = read_available_stdout(&mut stdout, &mut bytes, None, cancellation)?;
        stderr_eof = read_available_stderr(&mut stderr)?;
        if !stdout_eof || !stderr_eof {
            wait_for_command_event(
                (!stdout_eof).then_some(&stdout),
                (!stderr_eof).then_some(&stderr),
                None,
                drain_deadline,
                false,
            )?;
        }
    }
    if !status.success() {
        return Err(CommandError::NonZeroExit {
            code: status.code(),
        });
    }
    if !stdout_eof {
        return Err(CommandError::IncompleteOutput);
    }
    command_output_text(bytes)
}

/// Appends to a zeroizing accumulator. `Vec::extend_from_slice` would free
/// the previous allocation unwiped whenever it grows, so growth copies into a
/// larger buffer and wipes the old one first.
fn extend_zeroizing(bytes: &mut Zeroizing<Vec<u8>>, data: &[u8]) {
    let needed = bytes.len().saturating_add(data.len());
    if needed > bytes.capacity() {
        let mut grown = Vec::with_capacity(needed.max(bytes.capacity().saturating_mul(2)));
        grown.extend_from_slice(bytes);
        drop(Zeroizing::new(std::mem::replace(&mut **bytes, grown)));
    }
    bytes.extend_from_slice(data);
}

/// Trims line endings while the bytes are still in their zeroizing owner,
/// validates UTF-8 without consuming that owner, then transfers the same
/// allocation into the successful result. Error paths retain RAII wiping.
fn command_output_text(mut bytes: Zeroizing<Vec<u8>>) -> Result<String, CommandError> {
    while matches!(bytes.last(), Some(b'\r' | b'\n')) {
        let last = bytes.len() - 1;
        bytes[last].zeroize();
        bytes.truncate(last);
    }
    if std::str::from_utf8(&bytes).is_err() {
        return Err(CommandError::InvalidUtf8);
    }

    let bytes = std::mem::take(&mut *bytes);
    match String::from_utf8(bytes) {
        Ok(output) => Ok(output),
        Err(error) => {
            // The preceding validation makes this unreachable absent a
            // programming error, but keep even this defensive path private.
            let mut invalid = Zeroizing::new(error.into_bytes());
            invalid.zeroize();
            Err(CommandError::InvalidUtf8)
        }
    }
}

#[cfg(unix)]
fn set_nonblocking_stdout(stdout: &ChildStdout) -> Result<(), CommandError> {
    let fd = stdout.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 {
        return Err(CommandError::OutputChannelLost);
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(CommandError::OutputChannelLost);
    }
    Ok(())
}

#[cfg(unix)]
fn set_nonblocking_stderr(stderr: &ChildStderr) -> Result<(), CommandError> {
    let fd = stderr.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 {
        return Err(CommandError::OutputChannelLost);
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(CommandError::OutputChannelLost);
    }
    Ok(())
}

/// Wait until an open output pipe or the child's pidfd is ready, or the
/// deadline passes. Pass `None` for a pipe that already reached EOF: a hung-up
/// pipe stays readable forever, so polling it again would spin until the child
/// exits (a command may close stdout and keep running). Negative descriptors
/// are ignored by poll(2).
#[cfg(unix)]
fn wait_for_command_event(
    stdout: Option<&ChildStdout>,
    stderr: Option<&ChildStderr>,
    pidfd: Option<&OwnedFd>,
    deadline: Instant,
    cancellation_watch: bool,
) -> Result<(), CommandError> {
    let mut fds = [
        libc::pollfd {
            fd: stdout.map_or(-1, AsRawFd::as_raw_fd),
            events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
            revents: 0,
        },
        libc::pollfd {
            fd: stderr.map_or(-1, AsRawFd::as_raw_fd),
            events: libc::POLLIN | libc::POLLHUP | libc::POLLERR,
            revents: 0,
        },
    ];
    if let Some(pidfd) = pidfd {
        // The extra entry is only used on Linux, where pidfd readiness means
        // the child exited and avoids periodic waitpid polling entirely.
        let mut all_fds = [
            fds[0],
            fds[1],
            libc::pollfd {
                fd: pidfd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        poll_fds(&mut all_fds, deadline, cancellation_watch)?;
    } else {
        poll_fds(&mut fds, deadline, cancellation_watch)?;
    }
    Ok(())
}

#[cfg(unix)]
fn poll_fds(
    fds: &mut [libc::pollfd],
    deadline: Instant,
    cancellation_watch: bool,
) -> Result<(), CommandError> {
    // An AtomicBool cannot be included in poll's wait set. Keep cancellation
    // responsive without allowing repeated EINTR retries to extend the
    // command deadline. The cap is itself an absolute deadline.
    let poll_deadline = if cancellation_watch {
        deadline.min(Instant::now() + Duration::from_millis(50))
    } else {
        deadline
    };
    loop {
        let timeout_ms = poll_deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(i32::MAX as u128)
            .try_into()
            .unwrap_or(i32::MAX);
        let result = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if result >= 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(CommandError::OutputChannelLost);
        }
    }
}

#[cfg(unix)]
fn read_available_stdout(
    stdout: &mut ChildStdout,
    bytes: &mut Zeroizing<Vec<u8>>,
    deadline: Option<Instant>,
    cancellation: &CommandCancellation<'_>,
) -> Result<bool, CommandError> {
    // The stack buffer can temporarily contain the same sensitive output as
    // the accumulator, so wipe it on every return path as well.
    let mut buffer = Zeroizing::new([0_u8; 8192]);
    for _ in 0..STDOUT_READS_PER_DRAIN {
        if cancellation.is_cancelled() {
            return Err(CommandError::StaleInput);
        }
        if deadline.is_some_and(|limit| Instant::now() >= limit) {
            return Err(CommandError::Timeout);
        }
        match stdout.read(&mut buffer[..]) {
            Ok(0) => return Ok(true),
            Ok(count) => {
                extend_zeroizing(bytes, &buffer[..count]);
                if bytes.len() > MAX_COMMAND_OUTPUT_BYTES {
                    return Err(CommandError::OutputTooLarge);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            Err(_) => return Err(CommandError::OutputChannelLost),
        }
    }
    Ok(false)
}

#[cfg(unix)]
const STDERR_READS_PER_DRAIN: usize = 64;

#[cfg(unix)]
const STDOUT_READS_PER_DRAIN: usize = 64;

#[cfg(unix)]
fn read_available_stderr(stderr: &mut ChildStderr) -> Result<bool, CommandError> {
    let mut buffer = [0_u8; 4096];
    // Child diagnostics may contain credentials, URLs, or user text, so stderr
    // is drained only to prevent pipe backpressure and is never retained.
    // The per-call budget returns control to the caller's deadline check even
    // when a child writes continuously.
    for _ in 0..STDERR_READS_PER_DRAIN {
        match stderr.read(&mut buffer) {
            Ok(0) => return Ok(true),
            Ok(count) => buffer[..count].zeroize(),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            Err(_) => return Err(CommandError::OutputChannelLost),
        }
    }
    Ok(false)
}

pub(super) fn configure_command_environment(process: &mut Command, command: &CommandConfig) {
    if command.environment == CommandEnvironment::Inherit {
        return;
    }
    process.env_clear();
    for name in ["HOME", "USER", "LANG"] {
        if let Some(value) = std::env::var_os(name) {
            process.env(name, value);
        }
    }
    for name in &command.pass_env {
        if let Some(value) = std::env::var_os(name) {
            process.env(name, value);
        }
    }
    process.env("PATH", MINIMAL_COMMAND_PATH);
}

/// How long a snippet form may stay open before it is abandoned.
const FORM_TIMEOUT: Duration = Duration::from_secs(600);
use crate::limits::MAX_FORM_OUTPUT_BYTES;

/// The program that shows snippet forms. `WAYEXPAND_FORM_HELPER` overrides
/// it (tests, custom installs). Under systemd the GUI is started through
/// `systemd-run --user` so it runs outside the daemon's sandbox, whose
/// memory, task, and W^X limits a graphical client cannot live with.
struct FormHelperCommand {
    program: String,
    args: Vec<String>,
    transient_unit: Option<String>,
}

static FORM_UNIT_SEQUENCE: AtomicU64 = AtomicU64::new(1);

fn form_helper_command() -> FormHelperCommand {
    if let Some(program) = std::env::var_os("WAYEXPAND_FORM_HELPER") {
        return FormHelperCommand {
            program: program.to_string_lossy().into_owned(),
            args: Vec::new(),
            transient_unit: None,
        };
    }
    if std::env::var_os("INVOCATION_ID").is_some() {
        let unit = format!(
            "wayexpand-form-{}-{}.service",
            std::process::id(),
            FORM_UNIT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        );
        return FormHelperCommand {
            program: "systemd-run".into(),
            args: [
                "--user",
                "--quiet",
                "--wait",
                "--pipe",
                "--collect",
                "--unit",
                &unit,
                "--",
                "wayexpand-gui",
            ]
            .map(String::from)
            .to_vec(),
            transient_unit: Some(unit),
        };
    }
    FormHelperCommand {
        program: "wayexpand-gui".into(),
        args: Vec::new(),
        transient_unit: None,
    }
}

const FORM_OUTPUT_READS_PER_DRAIN: usize = 64;

#[cfg(unix)]
fn read_available_form_output(
    stdout: &mut ChildStdout,
    bytes: &mut Zeroizing<Vec<u8>>,
    shutdown: Option<&AtomicBool>,
) -> Result<bool, CommandError> {
    // Form output carries the values the user typed into the form.
    let mut buffer = Zeroizing::new([0_u8; 8192]);
    for _ in 0..FORM_OUTPUT_READS_PER_DRAIN {
        if shutdown.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(CommandError::StaleInput);
        }
        match stdout.read(&mut buffer[..]) {
            Ok(0) => return Ok(true),
            Ok(count) => {
                extend_zeroizing(bytes, &buffer[..count]);
                if bytes.len() > MAX_FORM_OUTPUT_BYTES {
                    return Err(CommandError::OutputTooLarge);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            Err(_) => return Err(CommandError::OutputChannelLost),
        }
    }
    Ok(false)
}

#[cfg(unix)]
fn run_bounded_systemctl(args: &[&str]) {
    let Ok(mut child) = Command::new("systemctl")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let deadline = Instant::now() + Duration::from_millis(100);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
}

#[cfg(unix)]
fn transient_unit_shutdown_commands(unit: &str) -> [Vec<String>; 2] {
    [
        // Every process of the unit is systemctl kill's default target;
        // --kill-whom= is not spelled out because systemd before 252 named
        // it --kill-who= and rejects the newer spelling.
        ["--user", "kill", "--signal=SIGKILL", unit]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        ["--user", "stop", "--no-block", unit]
            .into_iter()
            .map(str::to_owned)
            .collect(),
    ]
}

#[cfg(unix)]
pub(super) fn stop_transient_unit(unit: Option<&str>) {
    let Some(unit) = unit else {
        return;
    };
    // The transient service runs in a systemd-owned cgroup, separate from the
    // systemd-run wrapper's process group. Stop must therefore target every
    // process in that unit explicitly. The unit name is unique to this form
    // helper (PID plus sequence number), so a force-kill cannot affect another
    // WayExpand operation.
    for command in transient_unit_shutdown_commands(unit) {
        let args = command.iter().map(String::as_str).collect::<Vec<_>>();
        run_bounded_systemctl(&args);
    }
}

#[cfg(unix)]
fn terminate_form_helper_in_order(stop_wrapper: impl FnOnce(), stop_unit: impl FnOnce()) {
    // Stop the systemd-run client first so it cannot submit a late unit-start
    // request after the unit cleanup has already run.
    stop_wrapper();
    stop_unit();
}

#[cfg(unix)]
fn terminate_form_helper(guard: &mut ChildSupervisor, unit: Option<&str>) {
    // systemd-run owns a separate transient cgroup; stopping the wrapper's
    // group does not terminate GUI descendants in that cgroup.
    terminate_form_helper_in_order(
        || {
            guard.kill_group();
            let _ = guard.reap();
        },
        || stop_transient_unit(unit),
    );
}

/// Show a form for `fields` and return the entered values by field key.
/// The helper prints a JSON object and exits 0, or exits non-zero when the
/// user cancels. Values are checked: every field present, choices limited to
/// their options, no control characters other than tab and newline.
#[cfg(test)]
pub(super) fn run_form_helper(
    title: &str,
    fields: &[crate::FormField],
    shutdown: &AtomicBool,
) -> Result<crate::FormValues, CommandError> {
    run_form_helper_with_preview(title, fields, None, None, None, shutdown)
}

pub(super) fn run_form_helper_with_preview(
    title: &str,
    fields: &[crate::FormField],
    preview_template: Option<&str>,
    // For the preview. Only the style: arguments are visible to other
    // processes, so they do not carry what was typed. A helper from an older
    // release ignores it and previews the text without the casing.
    case_style: Option<super::CaseStyle>,
    context_notice: Option<&str>,
    shutdown: &AtomicBool,
) -> Result<crate::FormValues, CommandError> {
    let spec = serde_json::json!({
        "title": title,
        "fields": fields,
        "preview_template": preview_template,
        "case_style": case_style,
        "context_notice": context_notice,
    })
    .to_string();
    let helper = form_helper_command();
    let FormHelperCommand {
        program,
        mut args,
        transient_unit,
    } = helper;
    args.push("--form".into());
    args.push(spec);
    let mut process = Command::new(program);
    process
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_process_group(&mut process);
    let mut child = process.spawn().map_err(|error| CommandError::SpawnFailed {
        detail: error.to_string(),
    })?;
    // The helper was spawned with piped stdout. If the descriptor is
    // unexpectedly absent, still clean up the transient systemd unit before
    // returning; dropping the direct child alone does not own that cgroup.
    let mut stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let mut guard = ChildSupervisor::new(child);
            terminate_form_helper(&mut guard, transient_unit.as_deref());
            return Err(CommandError::OutputChannelLost);
        }
    };
    let mut guard = ChildSupervisor::new(child);
    if let Err(error) = set_nonblocking_stdout(&stdout) {
        terminate_form_helper(&mut guard, transient_unit.as_deref());
        return Err(error);
    }
    let mut bytes = Zeroizing::new(Vec::new());
    let mut stdout_eof = false;
    let deadline = Instant::now() + FORM_TIMEOUT;
    let status = loop {
        if !stdout_eof {
            stdout_eof = match read_available_form_output(&mut stdout, &mut bytes, Some(shutdown)) {
                Ok(eof) => eof,
                Err(error) => {
                    terminate_form_helper(&mut guard, transient_unit.as_deref());
                    return Err(error);
                }
            };
        }
        let has_exited = match guard.has_exited() {
            Ok(has_exited) => has_exited,
            Err(error) => {
                terminate_form_helper(&mut guard, transient_unit.as_deref());
                return Err(CommandError::WaitFailed {
                    operation: ProcessWaitOperation::TryWait,
                    reason: ProcessWaitFailure::Io {
                        detail: error.to_string(),
                    },
                });
            }
        };
        if has_exited {
            guard.kill_group();
            let status = match guard.reap() {
                Ok(status) => status,
                Err(error) => {
                    stop_transient_unit(transient_unit.as_deref());
                    return Err(CommandError::WaitFailed {
                        operation: ProcessWaitOperation::Reap,
                        reason: ProcessWaitFailure::Io {
                            detail: error.to_string(),
                        },
                    });
                }
            };
            break status;
        }
        if shutdown.load(Ordering::Acquire) || Instant::now() >= deadline {
            terminate_form_helper(&mut guard, transient_unit.as_deref());
            return Err(if shutdown.load(Ordering::Acquire) {
                CommandError::StaleInput
            } else {
                CommandError::Timeout
            });
        }
        thread::sleep(Duration::from_millis(50));
    };
    let drain_deadline = Instant::now() + Duration::from_millis(100);
    while !stdout_eof && Instant::now() < drain_deadline {
        stdout_eof = match read_available_form_output(&mut stdout, &mut bytes, None) {
            Ok(eof) => eof,
            Err(error) => {
                stop_transient_unit(transient_unit.as_deref());
                return Err(error);
            }
        };
        if !stdout_eof {
            thread::sleep(Duration::from_millis(5));
        }
    }
    if !stdout_eof {
        stop_transient_unit(transient_unit.as_deref());
        return Err(CommandError::IncompleteFormOutput);
    }
    if !status.success() {
        // Cancelled: the trigger stays as typed.
        stop_transient_unit(transient_unit.as_deref());
        return Err(CommandError::StaleInput);
    }
    if bytes.len() > MAX_FORM_OUTPUT_BYTES {
        stop_transient_unit(transient_unit.as_deref());
        return Err(CommandError::OutputTooLarge);
    }
    // Wiped on drop, including the values of fields this snippet did not ask
    // for, which are discarded below.
    let values: crate::FormValues = match serde_json::from_slice(&bytes) {
        Ok(values) => values,
        Err(_) => {
            stop_transient_unit(transient_unit.as_deref());
            return Err(CommandError::InvalidFormOutput);
        }
    };
    let mut checked = crate::FormValues::default();
    for field in fields {
        let value = values.get(&field.key).ok_or_else(|| {
            stop_transient_unit(transient_unit.as_deref());
            CommandError::InvalidFormOutput
        })?;
        if field.validate_value(value).is_err() {
            stop_transient_unit(transient_unit.as_deref());
            return Err(CommandError::InvalidFormOutput);
        }
        checked.insert(field.key.clone(), value.clone());
    }
    Ok(checked)
}

pub(super) fn normalize_form_action_parameters(
    fields: &std::collections::HashMap<String, String>,
) -> Result<crate::FormValues, CommandError> {
    let mut normalized = crate::FormValues::default();
    for (field_key, value) in fields {
        let Some((kind, name)) = field_key.split_once(':') else {
            return Err(CommandError::InvalidFormOutput);
        };
        if !matches!(kind, "field" | "date" | "choice")
            || name.is_empty()
            || name.len() > 32
            || !name.as_bytes()[0].is_ascii_lowercase()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
            || normalized.insert(name.to_owned(), value.clone())
        {
            return Err(CommandError::InvalidFormOutput);
        }
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_context_and_shutdown_sequences_gate_irreversible_command_start() {
        #[derive(Clone, Copy, Debug)]
        enum Event {
            TargetChanged,
            Shutdown,
            StartAttempt,
        }

        fn check(sequence: &[Event]) {
            let generation = AtomicU64::new(0);
            let shutdown = AtomicBool::new(false);
            let gate = std::sync::Mutex::new(());
            let mut attempted = false;
            let mut started = false;
            let mut stale_before_attempt = false;

            for event in sequence {
                match event {
                    Event::TargetChanged => {
                        let _guard = gate.lock().unwrap();
                        generation.fetch_add(1, Ordering::Release);
                    }
                    Event::Shutdown => {
                        let _guard = gate.lock().unwrap();
                        shutdown.store(true, Ordering::Release);
                    }
                    Event::StartAttempt if !attempted => {
                        attempted = true;
                        stale_before_attempt = shutdown.load(Ordering::Acquire)
                            || generation.load(Ordering::Acquire) != 0;
                        let cancellation = CommandCancellation {
                            shutdown: Some(&shutdown),
                            input_generation: Some((&generation, 0)),
                        };
                        let admission = with_start_admission(&cancellation, Some(&gate), || {
                            started = true;
                        });
                        assert_eq!(
                            admission.is_ok(),
                            !stale_before_attempt,
                            "start admission disagreed with event order: {sequence:?}"
                        );
                    }
                    Event::StartAttempt => {}
                }
            }

            assert_eq!(
                started,
                attempted && !stale_before_attempt,
                "irreversible operation crossed a prior invalidation: {sequence:?}"
            );
        }

        fn generate(prefix: &mut Vec<Event>, remaining: usize) {
            check(prefix);
            if remaining == 0 {
                return;
            }
            for event in [Event::TargetChanged, Event::Shutdown, Event::StartAttempt] {
                prefix.push(event);
                generate(prefix, remaining - 1);
                prefix.pop();
            }
        }

        generate(&mut Vec::new(), 7);
    }

    #[test]
    fn cancellation_metrics_are_separate_from_failures_and_timeouts() {
        let metrics = CommandMetricsState::new();

        metrics.record_error(false, true);
        assert_eq!(metrics.cancelled_total.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.failure_total.load(Ordering::Relaxed), 0);
        assert_eq!(metrics.timeout_total.load(Ordering::Relaxed), 0);

        metrics.record_error(false, false);
        assert_eq!(metrics.cancelled_total.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.failure_total.load(Ordering::Relaxed), 1);

        metrics.record_error(true, false);
        assert_eq!(metrics.timeout_total.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.failure_total.load(Ordering::Relaxed), 1);
    }

    #[cfg(unix)]
    #[test]
    fn nonzero_command_error_never_retains_or_displays_stderr() {
        let command = CommandConfig {
            action: None,
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "printf '%s' 'synthetic-secret-from-stderr' >&2; exit 23".into(),
            ],
            timeout_ms: 2_000,
            cache_ms: 0,
            environment: CommandEnvironment::Minimal,
            pass_env: Vec::new(),
        };

        let error = run_command(&command).unwrap_err();

        assert_eq!(error, CommandError::NonZeroExit { code: Some(23) });
        assert!(!error.to_string().contains("synthetic-secret-from-stderr"));
        assert!(!format!("{error:?}").contains("synthetic-secret-from-stderr"));
    }

    #[cfg(unix)]
    #[test]
    fn input_generation_change_terminates_a_running_direct_expansion_command() {
        use std::sync::{atomic::AtomicU64, Arc};

        let directory = std::env::temp_dir().join(format!(
            "wayexpand-generation-cancel-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let started = directory.join("started");
        let release = directory.join("release");
        let side_effect = directory.join("side-effect");
        let command = CommandConfig {
            action: None,
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                format!(
                    "printf started > '{}'; while [ ! -e '{}' ]; do sleep 0.01; done; printf ran > '{}'",
                    started.display(),
                    release.display(),
                    side_effect.display()
                ),
            ],
            timeout_ms: 10_000,
            cache_ms: 0,
            environment: CommandEnvironment::Minimal,
            pass_env: Vec::new(),
        };
        let generation = Arc::new(AtomicU64::new(7));
        let command_start_gate = Arc::new(std::sync::Mutex::new(()));
        let worker_generation = Arc::clone(&generation);
        let worker_start_gate = Arc::clone(&command_start_gate);
        let worker_command = command.clone();
        let worker = std::thread::spawn(move || {
            run_command_with_generation(
                &worker_command,
                None,
                &worker_generation,
                &worker_start_gate,
                7,
            )
        });

        let deadline = Instant::now() + Duration::from_secs(2);
        while !started.exists() {
            assert!(Instant::now() < deadline, "command did not start");
            thread::sleep(Duration::from_millis(5));
        }
        generation.store(8, Ordering::Release);

        assert_eq!(worker.join().unwrap(), Err(CommandError::StaleInput));
        // If cancellation returned while leaving a child alive, releasing it
        // now makes its side effect observable without relying on sleep timing.
        std::fs::write(&release, b"release").unwrap();
        thread::sleep(Duration::from_millis(50));
        assert!(
            !side_effect.exists(),
            "the process group continued after its input generation became stale"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn command_output_rejects_invalid_utf8_without_exposing_payload() {
        let bytes = Zeroizing::new(b"synthetic-command-secret\xff".to_vec());
        let error = command_output_text(bytes).unwrap_err();
        assert_eq!(error, CommandError::InvalidUtf8);
        assert!(!error.to_string().contains("synthetic-command-secret"));
        assert!(!format!("{error:?}").contains("synthetic-command-secret"));
    }

    #[test]
    fn command_output_trims_newlines_before_transferring_the_buffer() {
        let bytes = Zeroizing::new(b"sensitive output\r\n".to_vec());
        assert_eq!(command_output_text(bytes).unwrap(), "sensitive output");
    }

    #[test]
    fn form_action_parameters_drop_template_kind_prefixes() {
        let fields = [
            ("field:namespace".into(), "platform".into()),
            ("choice:environment".into(), "staging".into()),
            ("date:incident_date".into(), "2026-10-28".into()),
        ]
        .into_iter()
        .collect();
        let normalized = normalize_form_action_parameters(&fields).unwrap();
        assert_eq!(normalized.get("namespace").unwrap(), "platform");
        assert_eq!(normalized.get("environment").unwrap(), "staging");
        assert_eq!(normalized.get("incident_date").unwrap(), "2026-10-28");
    }

    #[test]
    fn form_action_parameters_reject_ambiguous_or_unsafe_names() {
        let duplicate = [
            ("field:host".into(), "one".into()),
            ("date:host".into(), "two".into()),
        ]
        .into_iter()
        .collect();
        assert!(normalize_form_action_parameters(&duplicate).is_err());
        let invalid = [("choice:prod|stage".into(), "prod".into())]
            .into_iter()
            .collect();
        assert!(normalize_form_action_parameters(&invalid).is_err());
    }

    fn output(
        stdout_truncated: bool,
        stderr_truncated: bool,
    ) -> wayexpand_broker_client::ActionOutput {
        wayexpand_broker_client::ActionOutput {
            exit_code: 0,
            stdout: "complete".into(),
            stderr: String::new(),
            stdout_truncated,
            stderr_truncated,
            duration_ms: 1,
        }
    }

    #[cfg(unix)]
    #[test]
    fn transient_form_cleanup_kills_the_unit_cgroup_then_stops_the_unit() {
        assert_eq!(
            transient_unit_shutdown_commands("wayexpand-form-42-7.service"),
            [
                vec![
                    "--user",
                    "kill",
                    "--signal=SIGKILL",
                    "wayexpand-form-42-7.service",
                ],
                vec![
                    "--user",
                    "stop",
                    "--no-block",
                    "wayexpand-form-42-7.service",
                ],
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn form_cleanup_stops_the_wrapper_before_the_transient_unit() {
        let steps = std::cell::RefCell::new(Vec::new());
        terminate_form_helper_in_order(
            || steps.borrow_mut().push("wrapper"),
            || steps.borrow_mut().push("unit"),
        );
        assert_eq!(steps.into_inner(), ["wrapper", "unit"]);
    }

    #[test]
    fn broker_truncated_stdout_is_not_injected() {
        assert_eq!(
            broker_output_text(output(true, false)),
            Err(CommandError::OutputTooLarge)
        );
    }

    #[test]
    fn broker_truncated_stderr_does_not_discard_complete_stdout() {
        assert_eq!(
            broker_output_text(output(false, true)),
            Ok("complete".into())
        );
    }

    #[test]
    fn broker_ipc_failures_remain_structured() {
        assert_eq!(
            broker_command_error(
                BrokerOperation::ReceiveResponse,
                wayexpand_broker_client::IpcError::ConnectionClosed,
            ),
            CommandError::BrokerProtocol {
                operation: BrokerOperation::ReceiveResponse,
                reason: BrokerProtocolFailure::ConnectionClosed,
            }
        );
    }

    #[test]
    fn broker_unavailability_preserves_the_missing_socket_reason() {
        let error = CommandError::BrokerUnavailable {
            reason: BrokerUnavailableReason::SocketNotConfigured,
        };
        assert!(matches!(
            &error,
            CommandError::BrokerUnavailable {
                reason: BrokerUnavailableReason::SocketNotConfigured
            }
        ));
        assert!(error.to_string().contains("socket is not configured"));
    }

    #[test]
    fn broker_rejections_remain_structured() {
        let error = wayexpand_broker_client::ActionError::ActionBlocked {
            action_id: "local-report".into(),
            reason: "disabled by policy".into(),
        };
        let command_error = CommandError::BrokerRejected(error.clone());
        assert_eq!(command_error, CommandError::BrokerRejected(error));
        assert!(command_error.to_string().contains("disabled by policy"));
    }
}
