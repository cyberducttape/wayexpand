mod args;
mod assurance;
mod backend_lifecycle;
mod build_info;
mod clipboard;
mod control;
mod counters;
mod evdev_layout;
mod events;
mod failure_trace;
mod focus;
mod input_loop;
mod latency;
mod output_connect;
mod output_health;
mod output_loop;
mod paste;
mod pending_output;
mod policy;
mod reactor;
mod recovery;
mod refusal_notice;
mod reload;
mod route_refresh;
mod session_context;
mod socket_security;
mod source_steps;
mod status;
mod status_publisher;
mod turn;
mod uinput;
mod usage;
mod waker;
mod watchdog;

use anyhow::Result;
use args::parse_args;
use control::{ControlServer, FocusSnapshot};
use events::{
    apply_deferred_evdev_event_with_pending_buffer, apply_evdev_gating, apply_results,
    process_event, process_event_with_pending_buffer, replay_evdev_follow_up,
    restore_abandoned_results, EvdevGatingOutcome,
};
use focus::{drain_pending_window_events, focus_token, publish_focus_snapshot, FocusState};
use input_loop::{
    connect_evdev_with_retry, connect_input_method_with_retry, input_poll_interval,
    next_retry_delay, spawn_stdin_reader,
};
use output_loop::{connect_output_with_retry, OutputConnectOptions, OutputWorkerState};
use reload::ReloadableConfig;
use signal_hook::{
    consts::{SIGINT, SIGTERM},
    iterator::Signals,
};
use source_steps::Step;
use status_publisher::{set_daemon_status, StatusPublisher};
use std::{
    env,
    io::{self, BufRead},
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};
use tracing::{error, info, warn};
use wayexpand_backend_evdev::EvdevSource;
use wayexpand_backend_libei::portal_token_path;
use wayexpand_backend_selection::auto_select;
use wayexpand_core::{
    default_config_path, CommandMetrics, ExpansionEngine, ExpansionResult, InjectorCapabilities,
    InputEvent, InputSource, InputSourceCapabilities, TextInjector, WindowContext,
    MAX_WINDOW_INSTANCE_ID_BYTES,
};

/// How long to wait for physically held keys to be released before injecting
/// an expansion in evdev mode. Generous enough to cover a deliberate
/// keypress, bounded so a genuinely held key cannot stall expansion.
const KEY_RELEASE_TIMEOUT: Duration = Duration::from_millis(400);
/// Extra settling time for non-exclusive evdev capture. If another physical
/// event arrives during this window, the pending expansion is abandoned to
/// avoid deleting text from a cursor that has already moved.
const EVDEV_QUIET_TIMEOUT: Duration = Duration::from_millis(40);
const MAX_STDIN_LINE_BYTES: usize = 1024 * 1024;
const MAX_PENDING_INPUT_LINES: usize = 64;

fn commands_disabled_for_startup(
    policy: &wayexpand_core::OrganizationPolicy,
    worker_start_failed: bool,
) -> bool {
    worker_start_failed || policy::commands_enforced(policy)
}

#[derive(Debug)]
struct EventError {
    result: ExpansionResult,
    source: wayexpand_core::TransactionOutcome,
}

impl std::fmt::Display for EventError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.source)
    }
}

impl std::error::Error for EventError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

impl EventError {
    fn applied_with_cursor_position_failure(&self) -> bool {
        matches!(
            self.source,
            wayexpand_core::TransactionOutcome::AppliedWithCursorPositionFailure { .. }
        )
    }

    /// Stable, content-free outcome label for logs and diagnostics. Backend
    /// error messages can contain the rejected character or payload, so they
    /// must never be formatted on an expansion path.
    fn diagnostic_category(&self) -> &'static str {
        match &self.source {
            wayexpand_core::TransactionOutcome::AppliedWithCursorPositionFailure { .. } => {
                "cursor_reposition_failed"
            }
            wayexpand_core::TransactionOutcome::ClipboardTransferObserved => {
                "clipboard_transfer_observed"
            }
            wayexpand_core::TransactionOutcome::ClipboardTransferObservedCursorUnplaced => {
                "clipboard_transfer_observed_cursor_unplaced"
            }
            wayexpand_core::TransactionOutcome::NotApplied { source }
            | wayexpand_core::TransactionOutcome::UnknownApplicationOutcome { source }
            | wayexpand_core::TransactionOutcome::UnknownPartialFailure { source } => {
                if source.kind() == wayexpand_core::InjectorErrorKind::InputInterrupted {
                    return "partial_write_input_interrupted";
                }
                if let Some(category) = backend_refusal_category(&source.message) {
                    return category;
                }
                match source.kind() {
                    wayexpand_core::InjectorErrorKind::TransportFailure => "transport_failure",
                    wayexpand_core::InjectorErrorKind::InputInterrupted => {
                        "partial_write_input_interrupted"
                    }
                    wayexpand_core::InjectorErrorKind::ExpansionRejected => "expansion_rejected",
                    wayexpand_core::InjectorErrorKind::FatalBackendFailure => "backend_failure",
                }
            }
            wayexpand_core::TransactionOutcome::Applied => "applied",
        }
    }

    /// Whether the output session failed in a way that a reconnect can fix.
    /// This is independent of whether the transaction may have partially
    /// applied: callers never replay the failed expansion either way, and a
    /// lost libei/wlroots connection (non-atomic backends) must reconnect
    /// rather than terminate the daemon.
    fn retryable(&self) -> bool {
        self.source.source().is_some_and(|source| {
            source.retryable && source.kind() != wayexpand_core::InjectorErrorKind::InputInterrupted
        })
    }

    /// The route limit that refused this expansion before typing, if that
    /// is what rejected it (rather than, say, a focus refusal).
    fn route_limit(
        &self,
        capabilities: &wayexpand_core::InjectorCapabilities,
    ) -> Option<wayexpand_core::RouteLimit> {
        let source = self.source.source()?;
        let limit = wayexpand_core::route_limit(
            capabilities,
            &self.result.insert,
            self.result.reinsert_after,
            self.result.cursor_offset,
        )?;
        (source.message == limit.message(capabilities.insertion_mode)).then_some(limit)
    }

    /// The transaction stopped after confirmed progress (erase or insert),
    /// so the target text may have changed and the trigger may be gone.
    fn may_have_erased_trigger(&self) -> bool {
        matches!(
            self.source,
            wayexpand_core::TransactionOutcome::UnknownPartialFailure { .. }
        )
    }

    fn expansion_rejected(&self) -> bool {
        matches!(
            &self.source,
            wayexpand_core::TransactionOutcome::NotApplied { source }
                | wayexpand_core::TransactionOutcome::UnknownApplicationOutcome { source }
                | wayexpand_core::TransactionOutcome::UnknownPartialFailure { source }
                if source.kind() == wayexpand_core::InjectorErrorKind::ExpansionRejected
        )
    }
}

/// Classify known libei preflight errors using static, content-free labels.
/// The backend's full error text may contain rejected characters and must
/// never be written to logs or status.
fn backend_refusal_category(message: &str) -> Option<&'static str> {
    if message.starts_with("character U+") {
        Some("unicode-keymap")
    } else if message.starts_with("keysym fallback for ") {
        Some("fallback-too-slow")
    } else if message.starts_with("the compositor's active keyboard layout") {
        Some("layout-mismatch")
    } else if message.starts_with("multiple keyboard layouts detected ") {
        Some("active-layout-unavailable")
    } else if message.starts_with("the EIS server is still sending device updates") {
        Some("keyboard-state-busy")
    } else if message == crate::uinput::REFUSAL_CONTROL_CHARACTERS
        || message.starts_with("[terminal-paste:terminal_control_keys_refused]")
    {
        Some("control-characters")
    } else if message == crate::uinput::REFUSAL_LAYOUT_CHARACTER {
        Some("unicode-keymap")
    } else {
        None
    }
}

/// State of the reactor loop: fixed deployment context followed by the
/// runtime state each turn reads and updates.
struct Daemon {
    control: ControlServer,
    policy: wayexpand_core::OrganizationPolicy,
    path: PathBuf,
    portal_token_path: Option<PathBuf>,
    window_tracker: Option<backend_lifecycle::WindowTrackerHandle>,
    active_source: &'static str,
    active_backend: &'static str,
    backend_name: &'static str,
    managed: bool,
    control_only_mode: bool,
    input_method_mode: bool,
    evdev_mode: bool,
    config: ReloadableConfig,
    explain_snapshot_cache: Option<control::ExplainSnapshot>,
    injector: Option<Box<dyn TextInjector>>,
    input_method: Option<wayexpand_backend_input_method::InputMethodSource>,
    evdev: Option<EvdevSource>,
    #[cfg(test)]
    evdev_output_test_events: Option<mpsc::Receiver<InputEvent>>,
    receiver: Option<mpsc::Receiver<input_loop::StdinLine>>,
    stdin_input_monitor: input_loop::StdinInputMonitor,
    stdin_quarantine_through: u64,
    status_publisher: StatusPublisher,
    focus_state: FocusState,
    profile_assignments: wayexpand_core::ProfileAssignments,
    /// No valid assignment file has been read since startup: every
    /// application pauses (WX-1229C-06).
    profile_assignments_unavailable: bool,
    profile_switch_pending: bool,
    connection_state: &'static str,
    paused: bool,
    reconnect_delay: Duration,
    output_retry_at: Option<Instant>,
    output_retry_delay: Duration,
    /// An output reconnect running off the reactor; see `output_connect`.
    output_connect: Option<output_connect::BackgroundConnect>,
    /// The input-method key pass-through reconnect running off the reactor.
    input_connect: Option<output_connect::BackgroundConnect>,
    /// When the next input-source reconnect is due, after a failed attempt.
    input_retry_at: Option<Instant>,
    output_failures: Option<mpsc::Receiver<output_loop::OutputFailure>>,
    output_worker: Option<OutputWorkerState>,
    retiring_output_workers: Vec<OutputWorkerState>,
    /// A transaction in flight on the serialized output worker; see
    /// `pending_output`.
    pending_output: Option<pending_output::PendingOutput>,
    /// The tracked insert being handled, resolved once its outcome is known
    /// (immediately, or when its serialized output job completes).
    insert_tracking: Option<u64>,
    /// Reused storage for match results; dispatch drains it before any later
    /// event can clear or overwrite the completed records.
    pending_results: Vec<wayexpand_core::PendingExpansionResult>,
    /// Reused storage for policy-approved results ready for output.
    ready_results: Vec<wayexpand_core::ExpansionResult>,
    /// Evdev is non-exclusive: keystrokes captured during a slow replacement
    /// must not be replayed into the matcher as fresh input afterward.
    evdev_quiet_since: Option<Instant>,
    stdin_closed: bool,
    logged_queue_rejections: u64,
    waker: waker::Waker,
    usage: usage::UsageRecorder,
}

/// Tokio runtime workers for D-Bus clients. zbus's blocking API drives its
/// connections on a lazily built multi-threaded Tokio runtime whenever its
/// `tokio` feature is enabled (here by the portal library), and Tokio
/// defaults to one worker per CPU. The KWin tracker would then add a thread
/// per core, which alone exceeds the units' `TasksMax=32` on large machines.
const DBUS_RUNTIME_WORKERS: &str = "2";

/// The log filter when RUST_LOG is unset.
const DEFAULT_LOG_FILTER: &str = "info,xkbcommon_rs=error";

fn main() -> Result<()> {
    // Set the process umask before any library can create a thread. The
    // control socket is then private from bind onward without temporarily
    // changing a process-wide setting while worker threads are active.
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    // Must run before any thread exists: the environment is process-global.
    // An operator-provided value still wins.
    if std::env::var_os("TOKIO_WORKER_THREADS").is_none() {
        std::env::set_var("TOKIO_WORKER_THREADS", DBUS_RUNTIME_WORKERS);
    }
    // `fmt::init()` falls back to ERROR-only when RUST_LOG is unset, which
    // silently dropped every warning (policy violations, rejected reloads,
    // reconnects) from the journal. Default to info; RUST_LOG still wins.
    // Colour codes only belong on a terminal, not in journald.
    // xkbcommon-rs warns about every numeric or unknown keysym while parsing
    // an ordinary desktop keymap: about 700 lines per keymap load, none of
    // them actionable, so its warnings are hidden by default.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(DEFAULT_LOG_FILTER)),
        )
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .init();
    let (
        path,
        explicit_source,
        explicit_backend,
        allow_evdev_sensitive_fields,
        use_fleet,
        terminal_apps_only,
        control_only_mode,
    ) = parse_args()?;
    let containment_self_test = wayexpand_process_supervisor::run_containment_self_test();
    if containment_self_test != "passed" {
        warn!(
            containment_self_test,
            policy = wayexpand_process_supervisor::containment_policy_mode(),
            "command containment self-test did not pass; inspect wayexpand doctor --security readiness"
        );
    }

    // Resolve automatic and partial explicit selections once. From this point
    // onward the daemon only consumes the canonical, compatible pair.
    let requested_source = if control_only_mode {
        Some("stdin")
    } else {
        explicit_source.as_deref()
    };
    let selection = auto_select(requested_source, explicit_backend.as_deref())
        .map_err(|error| anyhow::anyhow!("backend selection failed: {error}"))?;
    info!("{}", selection.reason);
    let resolved_pair = selection.pair;
    let source_name = resolved_pair.source();
    let backend_name = resolved_pair.backend();
    if control_only_mode {
        info!("control-only runtime selected; keyboard and stdin capture are disabled");
    }

    if source_name == "evdev" && !allow_evdev_sensitive_fields {
        anyhow::bail!(
            "evdev cannot detect password or sensitive fields; refusing to start. ".to_owned()
                + "Use --allow-evdev-sensitive-fields only when your deployment accepts "
                + "that risk, or use --source=input-method for field-aware capture."
        );
    }
    if source_name == "evdev" {
        warn!(
            "evdev sensitive-field protection is unavailable; the explicit \
             --allow-evdev-sensitive-fields acknowledgement is active"
        );
    }

    // An absent policy is permissive; an existing invalid or insecure policy
    // is fatal so a management update cannot silently disable restrictions.
    let policy = policy::load_policy()
        .map_err(|error| anyhow::anyhow!("organization policy is invalid: {error}"))?;
    let policy_backend = wayexpand_core::policy_backend_name(source_name, backend_name);
    if !policy.backend_allowed(policy_backend) {
        let violation = format!(
            "backend '{policy_backend}' is not in allowed list: {:?}",
            policy.allowed_backends
        );
        policy::log_violation(&policy, &violation);
        if policy.safe_mode {
            // In safe_mode (enforcement), disallowed backends refuse startup
            anyhow::bail!("organization policy blocks startup: {}", violation);
        }
        // In audit mode, log the violation but continue
        info!("audit mode permits startup with disallowed backend");
    }

    let mut config = if use_fleet {
        ReloadableConfig::load_with_fleet_and_policy(&path, policy.clone())
    } else {
        ReloadableConfig::load_with_policy(&path, policy.clone())
    }
    .map_err(|error| {
        anyhow::anyhow!(
            "could not load configuration {}; {}. Run `wayexpand doctor` for repair steps",
            path.display(),
            reload::safe_reload_error(&error)
        )
    })?;
    if !config.start_async_workers(commands_disabled_for_startup(&policy, false)) {
        warn!(
            "asynchronous command/hotkey workers could not start; command-backed actions are disabled until they start (retried every 30 s)"
        );
    }

    let enforcement_policy = policy.effective_enforcement_policy();
    config
        .engine
        .set_title_matching_disabled(enforcement_policy.disable_title_matching);
    if terminal_apps_only {
        // An app-scoped daemon with no configured applications would run and
        // never expand; refuse instead so the misconfiguration is visible.
        if config.engine.terminal_app_count() == 0 {
            anyhow::bail!(
                "--terminal-apps-only requires settings.terminal_apps or settings.raw_capture_apps in {}; add app IDs that own evdev matching",
                path.display()
            );
        }
        config.engine.set_terminal_apps_only(true);
        status::set_terminal_apps_only(true);
        info!(
            terminal_apps = config.engine.terminal_app_count(),
            "automatic expansion is limited to the configured app-scoped evdev allowlist"
        );
    }
    status::set_raw_capture_fallback(
        config.engine.raw_capture_fallback_enabled(),
        config.engine.raw_capture_app_count(),
    );

    // Reject impossible deployment guarantees before opening either the input
    // source or output backend. The input-method protocol is the only shipped
    // source that can provide both guarantees; the connected injector is
    // checked again below because output capabilities may be negotiated.
    let preflight_capabilities = if source_name == "input-method" {
        InjectorCapabilities {
            atomic_replace: true,
            replacement_guarantee: wayexpand_core::ReplacementGuarantee::Atomic,
            full_unicode: true,
            ..InjectorCapabilities::default()
        }
    } else {
        InjectorCapabilities::default()
    };
    let preflight_source_capabilities = if source_name == "input-method" {
        InputSourceCapabilities::INPUT_METHOD_V2
    } else {
        InputSourceCapabilities::default()
    };
    if let Some(violation) = config
        .engine
        .capability_violation_for_source(preflight_capabilities, preflight_source_capabilities)
    {
        policy::log_violation(&policy, &violation);
        anyhow::bail!("organization policy blocks startup: {violation}");
    }

    let control = control::ControlServer::start(
        policy
            .effective_enforcement_policy()
            .require_verified_insert_target,
        policy
            .effective_enforcement_policy()
            .disable_control_socket_mutations,
    )?;
    let managed = control.path().is_some();
    // Work arriving from other threads wakes the reactor instead of waiting
    // for its next poll timeout.
    let waker = waker::Waker::new()
        .map_err(|error| anyhow::anyhow!("could not create the reactor wakeup: {error}"))?;
    control.set_waker(waker.clone());
    config.set_waker(waker.clone());
    let (clipboard_reader, clipboard_prefetch) = clipboard::wl_paste_clipboard();
    config.engine.set_clipboard_reader(Some(clipboard_reader));
    config
        .engine
        .set_clipboard_prefetch(Some(clipboard_prefetch));
    let completion_waker = waker.clone();
    config
        .engine
        .set_completion_notifier(Some(Arc::new(move || completion_waker.wake())));
    let signal_stop = control.stop_requested.clone();
    let signal_waker = waker.clone();
    let mut signals = Signals::new([SIGINT, SIGTERM])
        .map_err(|error| anyhow::anyhow!("could not install signal handlers: {error}"))?;
    thread::Builder::new()
        .name("wayexpand-signal-handler".into())
        .spawn(move || {
            if signals.forever().next().is_some() {
                signal_stop.store(true, std::sync::atomic::Ordering::Release);
                signal_waker.wake();
            }
        })
        .map_err(|error| anyhow::anyhow!("could not start signal handler: {error}"))?;
    info!(path = %config.path().display(), fleet = use_fleet, "configuration loaded");
    wayexpand_core::set_keystroke_max_chars(config.engine.keystroke_max_chars());
    paste::update_focused_mode(&config.engine);
    if let Some(socket) = control.path() {
        info!(path = %socket.display(), "control socket ready");
    } else {
        warn!("XDG_RUNTIME_DIR unavailable; control socket disabled");
    }
    // Read before any capture or output backend starts. A file that cannot
    // be read no longer stops the daemon (WX-1229C-06): matching pauses in
    // every application (never another application's snippets) while the
    // control socket, status and reload keep working, so the user can see
    // the problem and recover with `wayexpand profile reset-assignments`
    // or a manual fix followed by `wayexpand reload`.
    let (profile_assignments, profile_assignments_unavailable) =
        match wayexpand_core::ProfileAssignments::load_for_primary(&path) {
            Ok(assignments) => (assignments, false),
            // Another library's profiles (WX-1231G-01): this library is
            // served alone, its own snippets everywhere.
            Err(error @ wayexpand_core::ProfileAssignmentsError::ForeignOwner { .. }) => {
                warn!(error = %error.safe_summary(), "this library's profiles directory belongs to another library; serving this library without profiles");
                (wayexpand_core::ProfileAssignments::default(), false)
            }
            Err(error) => {
                warn!(
                    error = %error.safe_summary(),
                    "application profile assignments cannot be read; matching pauses everywhere until they are repaired (`wayexpand profile reset-assignments`, then `wayexpand reload`)"
                );
                (wayexpand_core::ProfileAssignments::default(), true)
            }
        };
    status::set_profile_assignments_unavailable(profile_assignments_unavailable);
    let portal_token_path = portal_token_path();
    let input_method = match source_name {
        "input-method" => {
            let mut source = connect_input_method_with_retry(
                &control,
                &path,
                config.healthy(),
                config.engine.libei_token_persistence(),
                portal_token_path.as_deref(),
                &policy,
            )?;
            source.set_wake_fd(Some(waker.fd()));
            Some(source)
        }
        _ => None,
    };
    let evdev = match source_name {
        "evdev" => {
            let mut source =
                connect_evdev_with_retry(&control, &path, backend_name, config.healthy())?;
            source.set_wake_fd(Some(waker.fd()));
            Some(source)
        }
        _ => None,
    };
    match source_name {
        "stdin" | "input-method" | "evdev" => {}
        other => {
            anyhow::bail!("unknown source {other:?}; expected stdin, input-method, or evdev")
        }
    }
    let input_method_mode = source_name == "input-method";
    let evdev_mode = source_name == "evdev";
    if input_method_mode {
        info!(
            "input-method-v2 backend selected; key pass-through (libei, or the input \
            method's own virtual keyboard on Sway, Hyprland, COSMIC, niri, labwc and Wayfire) is mandatory for \
            unsupported \
            keys (Escape, arrows, F-keys, shortcuts, etc.) to be re-injected"
        );
    }
    let active_source = source_name;
    let stdin_input_monitor = input_loop::StdinInputMonitor::default();
    let reconnect_delay = Duration::from_millis(250);
    let output_retry_at: Option<Instant> = None;
    let output_retry_delay = Duration::from_millis(250);
    let mut output_failures = None;
    let mut output_worker = None;
    let injector: Option<Box<dyn TextInjector>> = if input_method.is_some() {
        None
    } else {
        match backend_name {
            "none" => None,
            backend @ ("wlroots" | "libei" | "uinput" | "xtest") => {
                let Some(injector) = connect_output_with_retry(
                    &control,
                    active_source,
                    backend,
                    &path,
                    config.healthy(),
                    OutputConnectOptions {
                        persist_portal_token: config.engine.libei_token_persistence(),
                        fcitx5_direct_commit: config.engine.fcitx5_direct_commit(),
                        portal_token_path: portal_token_path.as_deref(),
                    },
                )?
                else {
                    anyhow::bail!("output backend startup cancelled while stopping")
                };
                if evdev_mode || active_source == "stdin" {
                    let (injector, failures, worker_state) =
                        output_loop::spawn_async_injector_with_stdin_monitor(
                            injector,
                            Some(waker.clone()),
                            (active_source == "stdin").then(|| stdin_input_monitor.clone()),
                        )
                        .map_err(|error| anyhow::anyhow!("{error}"))?;
                    output_failures = Some(failures);
                    output_worker = Some(worker_state);
                    Some(injector)
                } else {
                    Some(injector)
                }
            }
            other => {
                anyhow::bail!(
                    "unknown backend {other:?}; expected none, wlroots, libei, uinput, or xtest"
                )
            }
        }
    };

    // From here until the daemon owns it, a failed startup step must not
    // leave the started backend without its teardown.
    let startup_output = output_loop::StartupOutput::new(injector, output_worker, SHUTDOWN_BUDGET);
    let injector_capabilities = input_method
        .as_ref()
        .map(TextInjector::capabilities)
        .or_else(|| {
            startup_output
                .injector
                .as_ref()
                .map(|backend| backend.capabilities())
        })
        .unwrap_or_else(InjectorCapabilities::default);
    let source_capabilities = input_method
        .as_ref()
        .map(InputSource::capabilities)
        .or_else(|| evdev.as_ref().map(InputSource::capabilities))
        .unwrap_or_default();
    if let Some(violation) = config
        .engine
        .capability_violation_for_source(injector_capabilities, source_capabilities)
    {
        policy::log_violation(&policy, &violation);
        anyhow::bail!("organization policy blocks startup: {violation}");
    }
    config.set_route_capabilities(injector_capabilities, source_capabilities);

    let active_backend = input_method
        .as_ref()
        .map(|_| "input-method-v2")
        .or_else(|| {
            startup_output
                .injector
                .as_ref()
                .map(|backend| backend.name())
        })
        .unwrap_or("none");
    let connection_state = if input_method_mode || evdev_mode {
        "connected"
    } else {
        "running"
    };
    let paused = false;
    counters::mark_initial_connections(
        input_method.is_some() || evdev.is_some(),
        startup_output.injector.is_some() || input_method.is_some(),
    );
    let mut status_publisher = StatusPublisher::default();
    set_daemon_status(
        &mut status_publisher,
        &control,
        active_source,
        active_backend,
        connection_state,
        &path,
        config.healthy(),
    );
    info!(
        source = active_source,
        backend = active_backend,
        "input source active"
    );

    let receiver = if !control_only_mode && input_method.is_none() && evdev.is_none() {
        Some(spawn_stdin_reader(stdin_input_monitor.clone())?)
    } else {
        None
    };

    let window_tracker = backend_lifecycle::spawn_window_tracker(
        config.engine.requires_window_titles(),
        config.engine.requires_process_executable_identity(),
    );
    let output_guard = assurance::GuardState::global();
    output_guard.set_mode(config.engine.compatibility_mode());
    output_guard.set_witness(
        window_tracker
            .as_ref()
            .map(|tracker| tracker.receiver.focus_witness()),
    );
    let focus_state = FocusState::new(config.engine.current_window().cloned());
    publish_focus_snapshot(&control, &focus_state);

    let stdin_closed = false;
    let logged_queue_rejections = 0;
    let usage = usage::UsageRecorder::new(wayexpand_core::usage_stats_path(&path));
    if let Some(handle) = usage.clear_handle() {
        control.set_usage_clear_handle(handle);
    }
    let (injector, output_worker) = startup_output.release();
    let mut daemon = Daemon {
        control,
        policy,
        path,
        portal_token_path,
        window_tracker,
        active_source,
        active_backend,
        backend_name,
        managed,
        control_only_mode,
        input_method_mode,
        evdev_mode,
        config,
        explain_snapshot_cache: None,
        injector,
        input_method,
        evdev,
        #[cfg(test)]
        evdev_output_test_events: None,
        receiver,
        stdin_input_monitor,
        stdin_quarantine_through: 0,
        status_publisher,
        focus_state,
        profile_assignments,
        profile_assignments_unavailable,
        profile_switch_pending: false,
        connection_state,
        paused,
        reconnect_delay,
        output_retry_at,
        output_retry_delay,
        output_connect: None,
        input_connect: None,
        input_retry_at: None,
        output_failures,
        output_worker,
        retiring_output_workers: Vec::new(),
        pending_output: None,
        insert_tracking: None,
        pending_results: Vec::new(),
        ready_results: Vec::new(),
        evdev_quiet_since: None,
        stdin_closed,
        logged_queue_rejections,
        waker,
        usage,
    };
    // Whatever ends the reactor, including a fatal error, the backends get
    // their teardown: X11 spare keycodes restored, portal sessions closed.
    daemon.run_then_shut_down(SHUTDOWN_BUDGET, run_reactor)
}

/// The whole daemon teardown shares this one deadline: usage drain,
/// injector shutdown and the output workers' backend teardown. systemd's
/// `TimeoutStopSec` (15 s in the shipped units) leaves headroom above it.
const SHUTDOWN_BUDGET: Duration = Duration::from_secs(8);

fn run_reactor(daemon: &mut Daemon) -> Result<()> {
    // Armed only now: startup may wait on the user (portal consent) or the
    // compositor, and every pass of the loop below is short.
    let mut watchdog = watchdog::Watchdog::from_env();
    watchdog.arm(std::time::Instant::now());
    loop {
        watchdog.beat(std::time::Instant::now());
        if daemon.pending_output.is_some() {
            match daemon.service_pending_output()? {
                Step::Next => continue,
                Step::Stop => break,
            }
        }
        let metrics = match daemon.maintain()? {
            std::ops::ControlFlow::Continue(metrics) => metrics,
            std::ops::ControlFlow::Break(()) => break,
        };
        // Capture sources are woken by the waker when commands finish; only
        // the stdin stream (a channel, not a descriptor) still polls for them.
        let poll_interval = if daemon.receiver.is_some() {
            input_poll_interval(metrics)
        } else {
            input_loop::IDLE_MAINTENANCE_INTERVAL
        };
        daemon.apply_completed_commands()?;
        // Output started on the serialized worker ends the turn: nothing
        // else may produce output until its outcome is known.
        if daemon.pending_output.is_some() {
            continue;
        }
        if daemon.handle_insert_request()? || daemon.pending_output.is_some() {
            continue;
        }
        daemon.publish_status_if_due(metrics);
        daemon.recover_output()?;
        daemon.declare_form_replacement_guarantee();
        daemon.publish_explain_snapshot();
        if daemon.input_method_mode {
            match daemon.input_method_step(poll_interval)? {
                Step::Next => continue,
                Step::Stop => break,
            }
        }
        if daemon.evdev_mode {
            match daemon.evdev_step(poll_interval)? {
                Step::Next => continue,
                Step::Stop => break,
            }
        }
        if daemon.control_only_mode {
            // Control-only is a first-class service mode with no capture
            // reader. Keep the reactor responsive for control requests and
            // backend maintenance without depending on a closed stdin pipe.
            thread::sleep(poll_interval);
            continue;
        } else {
            match daemon.stdin_step(poll_interval)? {
                Step::Next => continue,
                Step::Stop => break,
            }
        }
    }
    Ok(())
}

impl Daemon {
    /// Run `reactor`, then always shut down within `budget`, and return the
    /// reactor's result. An error must not skip teardown: the process would
    /// end with X11 keycodes remapped or a portal session open.
    fn run_then_shut_down(
        &mut self,
        budget: Duration,
        reactor: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        // A panic must not skip teardown either: unwinding out of main
        // would leave X11 spare keycodes remapped (the mapping is X server
        // state) and a portal session unclosed. Tear down, then resume the
        // panic so the process still fails as it would have.
        let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| reactor(self)))
        {
            Ok(result) => result,
            Err(panic) => {
                error!(
                    event = "daemon_panic",
                    "daemon reactor panicked; tearing backends down first"
                );
                self.shut_down(budget);
                std::panic::resume_unwind(panic);
            }
        };
        match &result {
            Ok(()) => warn!("input stream ended; daemon stopping"),
            Err(error) => warn!(
                event = "daemon_fatal_error",
                error = %format!("{error:#}"),
                "daemon stopping after a fatal error; tearing backends down first"
            ),
        }
        self.shut_down(budget);
        result
    }

    fn shut_down(&mut self, budget: Duration) {
        let deadline = std::time::Instant::now() + budget;
        let remaining = || deadline.saturating_duration_since(std::time::Instant::now());
        self.usage.collect(&mut self.config.engine);
        self.usage.request_shutdown();
        // Backends get an explicit teardown opportunity. The bounded wait
        // keeps systemd stop independent from a broken portal
        // implementation, while still allowing libei to close its portal
        // session and Tokio runtime cleanly in the normal case.
        if let Some(injector) = self.injector.take() {
            output_loop::shutdown_injector_within(injector, remaining());
        }
        // Shutting down a serialized output actor only asks its worker to
        // stop; let the worker finish tearing its backend down (restoring
        // X11 spare keycodes, closing a portal session) before the process
        // ends.
        let workers: Vec<&OutputWorkerState> = self
            .output_worker
            .iter()
            .chain(self.retiring_output_workers.iter())
            .collect();
        if !output_loop::wait_for_output_workers(&workers, remaining()) {
            warn!(
                event = "output_worker_teardown_deadline_exceeded",
                "an output worker was still tearing its backend down at exit"
            );
        }
        self.usage.wait_for_shutdown_within(remaining());
    }
}

fn read_bounded_line<R: BufRead>(reader: &mut R) -> io::Result<Option<String>> {
    let mut bytes = Vec::with_capacity(4096);
    let mut oversized = false;

    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            if bytes.is_empty() && !oversized {
                return Ok(None);
            }
            break;
        }
        let newline = chunk.iter().position(|byte| *byte == b'\n');
        let consumed = newline.map_or(chunk.len(), |index| index + 1);
        if !oversized {
            let remaining = MAX_STDIN_LINE_BYTES + 1 - bytes.len();
            let copied = consumed.min(remaining);
            bytes.extend_from_slice(&chunk[..copied]);
            if bytes.len() > MAX_STDIN_LINE_BYTES {
                oversized = true;
                bytes.clear();
            }
        }
        reader.consume(consumed);
        if newline.is_some() {
            break;
        }
    }

    if oversized {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("stdin line exceeds {MAX_STDIN_LINE_BYTES} bytes"),
        ));
    }
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod log_filter_tests {
    #[test]
    fn default_log_filter_parses() {
        super::DEFAULT_LOG_FILTER
            .parse::<tracing_subscriber::EnvFilter>()
            .expect("the default log filter must parse");
    }
}
