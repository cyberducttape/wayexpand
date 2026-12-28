//! Input source connection and reconnection logic.
//!
//! Handles:
//! - Input-method-v2 backend with libei key pass-through
//! - Evdev source connection with device discovery
//! - Exponential backoff retry logic
//! - Adaptive polling intervals based on command queue depth

use anyhow::Result;
use std::{
    io,
    path::Path,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tracing::{info, warn};
use wayexpand_backend_evdev::EvdevSource;
use wayexpand_backend_input_method::{InputMethodError, InputMethodSource};
use wayexpand_core::{CommandMetrics, OrganizationPolicy, TextInjector};

/// A line read from the pipe-driven source. The generation lets output
/// checkpoints distinguish the line currently being matched from any later
/// input, including a line already queued before the reactor starts matching.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StdinLine {
    pub generation: u64,
    pub text: String,
}

/// Shared, content-free input epoch used to stop non-atomic output when a
/// later stdin line arrives. The reader only advances `observed`; the reactor
/// publishes the line currently being processed in `baseline`.
#[derive(Clone, Default)]
pub(crate) struct StdinInputMonitor {
    observed: std::sync::Arc<AtomicU64>,
    baseline: std::sync::Arc<AtomicU64>,
}

impl StdinInputMonitor {
    pub(crate) fn begin_line(&self, generation: u64) {
        self.baseline.store(generation, Ordering::Release);
    }

    pub(crate) fn next_generation(&self) -> u64 {
        self.observed.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub(crate) fn interrupted(&self) -> bool {
        stdin_generation_is_stale(
            self.observed.load(Ordering::Acquire),
            self.baseline.load(Ordering::Acquire),
        )
    }

    pub(crate) fn observed_generation(&self) -> u64 {
        self.observed.load(Ordering::Acquire)
    }
}

fn stdin_generation_is_stale(observed: u64, baseline: u64) -> bool {
    observed > baseline
}

#[cfg(all(test, feature = "loom-tests"))]
mod loom_models {
    use loom::sync::atomic::{AtomicUsize, Ordering};
    use loom::sync::Arc;
    use loom::thread;

    use super::stdin_generation_is_stale;

    /// A queued later line invalidates every output checkpoint after it is
    /// observed. An output unit whose checkpoint passed before the line was
    /// published may still be in flight, but no subsequent checkpoint can
    /// authorize more output.
    #[test]
    fn later_stdin_generation_blocks_following_output_checkpoints() {
        loom::model(|| {
            let observed = Arc::new(AtomicUsize::new(1));
            let baseline = 1;
            let emitted = Arc::new(AtomicUsize::new(0));
            let emitted_after_invalidation = Arc::new(AtomicUsize::new(0));
            let worker_observed = Arc::clone(&observed);
            let worker_emitted = Arc::clone(&emitted);
            let worker_late = Arc::clone(&emitted_after_invalidation);
            let worker = thread::spawn(move || {
                for _ in 0..2 {
                    if stdin_generation_is_stale(
                        worker_observed.load(Ordering::Acquire) as u64,
                        baseline,
                    ) {
                        return;
                    }
                    thread::yield_now();
                    worker_emitted.fetch_add(1, Ordering::Release);
                    if stdin_generation_is_stale(
                        worker_observed.load(Ordering::Acquire) as u64,
                        baseline,
                    ) {
                        worker_late.fetch_add(1, Ordering::Release);
                    }
                }
            });

            let reader_observed = Arc::clone(&observed);
            let reader = thread::spawn(move || {
                thread::yield_now();
                reader_observed.store(2, Ordering::Release);
            });

            worker.join().expect("modeled output worker panicked");
            reader.join().expect("modeled stdin reader panicked");
            assert!(stdin_generation_is_stale(
                observed.load(Ordering::Acquire) as u64,
                baseline,
            ));
            assert!(emitted.load(Ordering::Acquire) <= 2);
            assert!(
                emitted_after_invalidation.load(Ordering::Acquire) <= 1,
                "only the output unit already in flight may finish after invalidation"
            );
        });
    }
}

/// Low-latency polling while command/hotkey work is queued or running.
const ACTIVE_COMPLETION_POLL_INTERVAL: Duration = Duration::from_millis(10);
/// The stdin test/pipe source uses `recv_timeout`, which cannot be woken by
/// the control socket. Keep control requests responsive without a 250 ms wait.
const IDLE_STDIN_POLL_INTERVAL: Duration = Duration::from_millis(20);
/// Idle maintenance cadence for reload/pause/stop checks.
pub(crate) const IDLE_MAINTENANCE_INTERVAL: Duration = Duration::from_millis(250);

use crate::output_loop::OutputConnectError;
use crate::{control, status};

/// Start the stdin input source used by the testable/pipe-driven daemon mode.
///
/// Reading is isolated from the reactor because stdin has no useful polling
/// timeout on all supported platforms. The bounded channel keeps a producer
/// that writes faster than the matcher from consuming unbounded memory.
pub fn spawn_stdin_reader(monitor: StdinInputMonitor) -> Result<mpsc::Receiver<StdinLine>> {
    let (sender, receiver) = mpsc::sync_channel(crate::MAX_PENDING_INPUT_LINES);
    thread::Builder::new()
        .name("wayexpand-stdin-reader".into())
        .spawn(move || {
            let mut reader = io::BufReader::new(io::stdin().lock());
            loop {
                match crate::read_bounded_line(&mut reader) {
                    Ok(Some(line)) => {
                        let line = StdinLine {
                            generation: monitor.next_generation(),
                            text: line,
                        };
                        if sender.send(line).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        warn!(%error, "stdin line rejected");
                    }
                }
            }
        })
        .map_err(|error| anyhow::anyhow!("could not start stdin reader: {error}"))?;
    Ok(receiver)
}

/// Determine polling interval based on async work queue depth.
pub fn input_poll_interval(metrics: CommandMetrics) -> Duration {
    if metrics.command_queue_depth > 0 || metrics.command_in_flight > 0 {
        ACTIVE_COMPLETION_POLL_INTERVAL
    } else {
        IDLE_STDIN_POLL_INTERVAL
    }
}

/// Connect to input-method-v2 with mandatory libei key pass-through.
///
/// The input-method-v2 source may receive an exclusive keyboard grab. It must
/// therefore never be created successfully without a working pass-through
/// injector: a retryable libei outage means no input-method source exists and
/// normal keyboard events remain with the compositor/application.
pub fn connect_input_method_session(
    control: &control::ControlServer,
    config_path: &Path,
    config_healthy: bool,
    persist_portal_token: bool,
    portal_token_path: Option<&Path>,
    policy: &OrganizationPolicy,
) -> Result<InputMethodSource, InputMethodError> {
    check_input_method_policy(policy)?;
    if uses_virtual_keyboard_pass_through() {
        return connect_virtual_keyboard_input_method(control, config_path, config_healthy);
    }
    // Establish pass-through before creating the input-method source. This
    // ordering is the keyboard-safety boundary: once the source exists, the
    // compositor is allowed to grant it an exclusive keyboard grab.
    let key_injector =
        crate::output_loop::connect_cancelled_on_stop(&control.stop_requested, |cancellation| {
            crate::output_loop::connect_output_backend_with_cancellation(
                "libei",
                persist_portal_token,
                false,
                portal_token_path,
                cancellation,
            )
        })
        .map_err(|error| key_pass_through_failure(control, config_path, config_healthy, error))?;
    attach_key_pass_through(control, config_path, config_healthy, key_injector)
}

/// Compositors without a usable direct EIS socket can pass unsupported keys
/// through a virtual keyboard on the input method's Wayland connection.
/// River and unknown compositors require the explicit experimental opt-in;
/// Mir is excluded because synthetic keys can feed back into its grab.
/// An explicitly configured EIS socket keeps the libei path.
pub fn uses_virtual_keyboard_pass_through() -> bool {
    wayexpand_backend_selection::input_method_uses_virtual_keyboard_pass_through(
        wayexpand_backend_selection::Compositor::detect(),
        wayexpand_core::direct_libei_socket_discovered(),
    )
}

/// Connect input-method-v2 with same-client virtual-keyboard pass-through.
/// The source refuses to register the input method unless the compositor
/// offers the virtual keyboard first, so no grab can lack a delivery path.
pub fn connect_virtual_keyboard_input_method(
    control: &control::ControlServer,
    config_path: &Path,
    config_healthy: bool,
) -> Result<InputMethodSource, InputMethodError> {
    let source = InputMethodSource::connect_with_virtual_keyboard_pass_through()?;
    let backend_mode = source
        .key_pass_through_status_detail()
        .unwrap_or("virtual-keyboard pass-through");
    status::set_daemon_status_with_mode(
        control,
        "input-method",
        "input-method-v2",
        "connected",
        config_path,
        config_healthy,
        backend_mode,
        CommandMetrics::default(),
    );
    Ok(source)
}

/// Refuse input-method capture when policy prohibits its mandatory key
/// pass-through backend (libei, or the wlroots virtual keyboard on Sway and
/// Hyprland).
pub fn check_input_method_policy(policy: &OrganizationPolicy) -> Result<(), InputMethodError> {
    // The same resolution setup, doctor and the route planner use.
    let pass_through = wayexpand_backend_selection::input_method_pass_through_backend(
        wayexpand_backend_selection::Compositor::detect(),
        wayexpand_core::direct_libei_socket_discovered(),
    );
    if pass_through == "wlroots" {
        if policy.safe_mode && !policy.backend_allowed("wlroots") {
            let violation = format!(
                "backend 'wlroots' is not in allowed list: {:?}",
                policy.allowed_backends
            );
            crate::policy::log_violation(policy, &violation);
            return Err(InputMethodError::Protocol(
                "organization policy prohibits input-method-v2 because its virtual-keyboard "
                    .to_owned()
                    + "key pass-through is mandatory for safe keyboard capture",
            ));
        }
        return Ok(());
    }
    if !policy.backend_allowed("libei") {
        let violation = format!(
            "backend 'libei' is not in allowed list: {:?}",
            policy.allowed_backends
        );
        crate::policy::log_violation(policy, &violation);
        if libei_policy_blocks(policy) {
            return Err(InputMethodError::Protocol(
                "organization policy prohibits input-method-v2 because libei key ".to_owned()
                    + "pass-through is mandatory for safe keyboard capture",
            ));
        }
        info!("audit mode permits libei key pass-through with a disallowed backend");
    }
    Ok(())
}

/// Classify a failed libei key pass-through connection for input-method
/// capture, publishing the reconnecting state when it will be retried.
pub fn key_pass_through_failure(
    control: &control::ControlServer,
    config_path: &Path,
    config_healthy: bool,
    error: OutputConnectError,
) -> InputMethodError {
    if error.retryable {
        warn!(%error, "libei unavailable; input-method capture will remain disabled until it recovers");
        status::set_daemon_status_direct(
            control,
            "input-method",
            "input-method-v2",
            "reconnecting",
            config_path,
            config_healthy,
        );
        InputMethodError::PassThrough {
            message: error.message,
            retryable: true,
        }
    } else {
        InputMethodError::Protocol(format!("libei unavailable: {}", error.message))
    }
}

/// Create the input-method source on top of a connected key pass-through.
pub fn attach_key_pass_through(
    control: &control::ControlServer,
    config_path: &Path,
    config_healthy: bool,
    key_injector: Box<dyn TextInjector>,
) -> Result<InputMethodSource, InputMethodError> {
    let backend_mode = key_injector.status_detail();
    let source = InputMethodSource::connect_with_key_pass_through(key_injector)?;
    status::set_daemon_status_with_mode(
        control,
        "input-method",
        "input-method-v2",
        "connected",
        config_path,
        config_healthy,
        backend_mode,
        CommandMetrics::default(),
    );
    Ok(source)
}

/// Check if libei is blocked by policy.
pub fn libei_policy_blocks(policy: &OrganizationPolicy) -> bool {
    policy.safe_mode && !policy.backend_allowed("libei")
}

/// Connect to input-method-v2 with exponential backoff retry.
pub fn connect_input_method_with_retry(
    control: &control::ControlServer,
    config_path: &Path,
    config_healthy: bool,
    persist_portal_token: bool,
    portal_token_path: Option<&Path>,
    policy: &OrganizationPolicy,
) -> Result<InputMethodSource> {
    let mut retry_delay = Duration::from_millis(250);
    loop {
        match connect_input_method_session(
            control,
            config_path,
            config_healthy,
            persist_portal_token,
            portal_token_path,
            policy,
        ) {
            Ok(source) => {
                return Ok(source);
            }
            Err(error) if error.is_retryable() => {
                crate::counters::note_input_connection_failure();
                warn!(%error, ?retry_delay, "input-method unavailable at startup; retrying");
                // Build this through the shared status writer like every other
                // transition. Hand-formatting it here dropped `backend_mode`
                // and all nine command-metric fields from the documented
                // control-socket contract, and asserted `paused=false` and
                // `config_state=ok` regardless of whether the user had paused
                // or the last reload had been rejected.
                status::set_daemon_status_direct(
                    control,
                    "input-method",
                    "input-method-v2",
                    "reconnecting",
                    config_path,
                    config_healthy,
                );
                if !wait_for_retry(&control.stop_requested, retry_delay) {
                    anyhow::bail!("input-method startup cancelled while waiting to reconnect");
                }
                retry_delay = next_retry_delay(retry_delay);
            }
            Err(error) => {
                return Err(anyhow::anyhow!(
                    "connecting input-method-v2 source failed permanently: {error}"
                ));
            }
        }
    }
}

/// Connect to evdev source with exponential backoff retry.
pub fn connect_evdev_with_retry(
    control: &control::ControlServer,
    config_path: &Path,
    backend_name: &str,
    config_healthy: bool,
) -> Result<EvdevSource> {
    let backend = wayexpand_backend_selection::injection_status_label(backend_name);
    let mut retry_delay = Duration::from_millis(250);
    loop {
        match EvdevSource::connect_with_layout_provider(crate::evdev_layout::provider()) {
            Ok(source) => {
                status::set_daemon_status_direct(
                    control,
                    "evdev",
                    backend,
                    "connected",
                    config_path,
                    config_healthy,
                );
                return Ok(source);
            }
            Err(error) if error.is_retryable() => {
                crate::counters::note_input_connection_failure();
                warn!(%error, ?retry_delay, "evdev source unavailable at startup; retrying");
                status::set_daemon_status_direct(
                    control,
                    "evdev",
                    backend,
                    "reconnecting",
                    config_path,
                    config_healthy,
                );
                if !wait_for_retry(&control.stop_requested, retry_delay) {
                    anyhow::bail!("evdev startup cancelled while waiting to reconnect");
                }
                retry_delay = next_retry_delay(retry_delay);
            }
            Err(error) => {
                return Err(anyhow::anyhow!(
                    "connecting evdev source failed permanently: {error}"
                ));
            }
        }
    }
}

/// Wait for a retry with cancellation support.
/// Returns true if we should retry, false if stop was requested.
pub fn wait_for_retry(stop: &AtomicBool, delay: Duration) -> bool {
    let deadline = Instant::now() + delay;
    while !stop.load(std::sync::atomic::Ordering::Acquire) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return true;
        }
        thread::sleep(remaining.min(Duration::from_millis(250)));
    }
    false
}

/// Calculate next retry delay with exponential backoff (max 30s).
pub fn next_retry_delay(delay: Duration) -> Duration {
    delay.saturating_mul(2).min(Duration::from_secs(30))
}

#[cfg(test)]
mod tests {
    use super::{input_poll_interval, ACTIVE_COMPLETION_POLL_INTERVAL, IDLE_STDIN_POLL_INTERVAL};
    use std::time::Duration;
    use wayexpand_core::CommandMetrics;

    #[test]
    fn stdin_idle_poll_keeps_control_requests_responsive() {
        assert_eq!(
            input_poll_interval(CommandMetrics::default()),
            IDLE_STDIN_POLL_INTERVAL
        );
        assert_eq!(IDLE_STDIN_POLL_INTERVAL, Duration::from_millis(20));
    }

    #[test]
    fn stdin_poll_accelerates_for_queued_command_work() {
        let queued = CommandMetrics {
            command_queue_depth: 1,
            ..CommandMetrics::default()
        };
        assert_eq!(input_poll_interval(queued), ACTIVE_COMPLETION_POLL_INTERVAL);
    }
}
