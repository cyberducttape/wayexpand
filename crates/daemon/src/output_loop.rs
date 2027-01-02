//! Output backend connection and reconnection logic.
//!
//! Handles:
//! - Wlroots and libei output backend selection
//! - Portal token persistence for libei sandboxed access
//! - Exponential backoff retry logic
//! - Transient vs permanent error handling

use anyhow::Result;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TrySendError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use tracing::{info, warn};
use wayexpand_backend_libei::{LibeiInjector, LibeiOptions};
use wayexpand_backend_wlroots::WlrootsInjector;
use wayexpand_core::{
    ExpansionResult, InjectorCapabilities, InjectorError, InjectorErrorKind, KeyEventState,
    Modifiers, TextInjector, TransactionOutcome,
};

use crate::{
    control,
    input_loop::{next_retry_delay, wait_for_retry},
    status,
};

/// Error connecting to an output backend.
#[derive(Debug)]
pub struct OutputConnectError {
    pub message: String,
    pub retryable: bool,
}

const ASYNC_OUTPUT_QUEUE_CAPACITY: usize = 64;

/// Fixed allowance for one backend operation to be acknowledged, on top of
/// any paced typing time. Output waits for the acknowledgement before the
/// next input is processed, so a wedged portal or compositor must not hold
/// that up indefinitely.
const OUTPUT_COMPLETION_BASE: Duration = Duration::from_secs(5);

/// A replacement output route may be created only after every retired route
/// has acknowledged that its worker stopped. Keep this predicate shared with
/// the Loom model: a timed-out worker is still an owner of compositor-facing
/// resources, even after its injector handle has been dropped.
pub(crate) fn output_reconnect_allowed(
    retiring_worker_running: impl IntoIterator<Item = bool>,
) -> bool {
    !retiring_worker_running.into_iter().any(|running| running)
}

/// How long to wait for one operation that types `chars` characters. Paced
/// modes (libei keysym fallback) get twice their advertised typing time.
fn completion_deadline(capabilities: &InjectorCapabilities, chars: usize) -> Duration {
    let paced = capabilities
        .expected_throughput_chars_per_sec
        .filter(|rate| *rate > 0)
        .map_or(Duration::ZERO, |rate| {
            Duration::from_millis((chars as u64).saturating_mul(2_000) / u64::from(rate))
        });
    OUTPUT_COMPLETION_BASE.saturating_add(paced)
}

/// Longest wait for a backend whose checkpoints show progress, however
/// steady that progress is. Such a backend bounds its operations well below
/// this; the cap only keeps a faulty one from holding up input for good.
const PROGRESSING_OUTPUT_MAX: Duration = Duration::from_secs(120);

/// When a backend last ran its output checkpoint.
#[derive(Debug)]
struct ProgressClock {
    epoch: Instant,
    last_ms: AtomicU64,
}

impl ProgressClock {
    fn new() -> Self {
        Self {
            epoch: Instant::now(),
            last_ms: AtomicU64::new(0),
        }
    }

    fn note(&self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.epoch).as_millis();
        self.last_ms
            .fetch_max(elapsed.try_into().unwrap_or(u64::MAX), Ordering::AcqRel);
    }

    fn last(&self) -> Instant {
        self.epoch + Duration::from_millis(self.last_ms.load(Ordering::Acquire))
    }
}

/// When to give up on an operation that was not acknowledged.
#[derive(Debug, Clone)]
pub struct CompletionDeadline {
    at: Instant,
    /// For a backend whose checkpoints show progress: its clock. Each
    /// checkpoint then moves the deadline on, up to `at`.
    progress: Option<(Instant, Arc<ProgressClock>)>,
}

impl CompletionDeadline {
    fn new(
        capabilities: &InjectorCapabilities,
        chars: usize,
        clock: &Arc<ProgressClock>,
        now: Instant,
    ) -> Self {
        if capabilities.checkpoints_show_progress {
            Self {
                at: now + PROGRESSING_OUTPUT_MAX,
                progress: Some((now, Arc::clone(clock))),
            }
        } else {
            Self {
                at: now + completion_deadline(capabilities, chars),
                progress: None,
            }
        }
    }

    #[cfg(test)]
    pub fn expired() -> Self {
        Self {
            at: Instant::now(),
            progress: None,
        }
    }

    /// Time left as things stand at `now`; later progress may extend it.
    pub fn remaining(&self, now: Instant) -> Duration {
        let at = match &self.progress {
            Some((submitted, clock)) => self
                .at
                .min(clock.last().max(*submitted) + OUTPUT_COMPLETION_BASE),
            None => self.at,
        };
        at.saturating_duration_since(now)
    }
}

/// Keystrokes `ExpansionEngine::apply` sends for `result`: the erased text
/// (with a reinserted delimiter), the inserted text (with the delimiter
/// again), and the cursor moves back into the replacement.
fn transaction_keystrokes(result: &ExpansionResult) -> usize {
    let delimiter = usize::from(result.reinsert_after.is_some());
    let erase = result.matched_text.chars().count() + delimiter;
    let insert = result.insert.chars().count() + delimiter;
    let cursor = result.cursor_steps().unwrap_or(0);
    erase.saturating_add(insert).saturating_add(cursor)
}

/// A failure reported by the serialized output actor after an operation was
/// accepted into its queue. The daemon must reconnect rather than replay the
/// operation because a non-atomic injector may have applied part of it.
#[derive(Debug)]
pub struct OutputFailure {
    pub message: String,
    pub retryable: bool,
}

/// Observable lifetime state for a serialized output worker. A cancelled
/// worker can still be inside a backend call; callers must wait for this state
/// to become stopped before reconnecting the same output route.
pub struct OutputWorkerState {
    running: Arc<AtomicBool>,
    retired_at: Option<std::time::Instant>,
    /// Present only while the worker is the live output route.
    submitter: Option<TransactionSubmitter>,
}

impl OutputWorkerState {
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// Mark the worker as retired now, for stall reporting. This drops the
    /// transaction submitter: a remaining sender would keep the worker
    /// waiting for commands, so it would never report stopped.
    pub fn retire(mut self) -> Self {
        self.retired_at = Some(std::time::Instant::now());
        self.submitter = None;
        self
    }

    /// Submits whole transactions without waiting for them, for the live
    /// worker only.
    pub fn submitter(&self) -> Option<&TransactionSubmitter> {
        self.submitter.as_ref()
    }

    pub fn retired_at(&self) -> Option<std::time::Instant> {
        self.retired_at
    }
}

struct WorkerRunningGuard(Arc<AtomicBool>);

impl Drop for WorkerRunningGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Wait, at most `deadline`, until every given output worker has stopped.
///
/// [`AsyncInjector`]'s shutdown only asks its worker to stop, so that a
/// worker stuck inside a compositor or portal call never blocks the caller.
/// The worker then tears its backend down: XTEST restores the spare
/// keycodes it remapped, libei closes its portal session. A daemon that
/// exits as soon as shutdown returns ends the process before that teardown
/// runs, leaving the X server's key mapping changed. Returns whether all
/// workers stopped in time.
pub fn wait_for_output_workers(workers: &[&OutputWorkerState], deadline: Duration) -> bool {
    let give_up = std::time::Instant::now() + deadline;
    loop {
        if workers.iter().all(|worker| !worker.is_running()) {
            return true;
        }
        if std::time::Instant::now() >= give_up {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// Owns a started output backend until startup hands it to the daemon. If
/// startup fails first (a policy rejection, the stdin reader, ...), dropping
/// the guard tears the backend down within `budget`, as a normal shutdown
/// would: X11 spare keycodes restored, a portal session closed.
pub struct StartupOutput {
    pub injector: Option<Box<dyn TextInjector>>,
    pub worker: Option<OutputWorkerState>,
    budget: Duration,
}

impl StartupOutput {
    pub fn new(
        injector: Option<Box<dyn TextInjector>>,
        worker: Option<OutputWorkerState>,
        budget: Duration,
    ) -> Self {
        Self {
            injector,
            worker,
            budget,
        }
    }

    /// Hand the backend over; the guard no longer tears it down.
    pub fn release(mut self) -> (Option<Box<dyn TextInjector>>, Option<OutputWorkerState>) {
        (self.injector.take(), self.worker.take())
    }
}

impl Drop for StartupOutput {
    fn drop(&mut self) {
        let Some(injector) = self.injector.take() else {
            return;
        };
        warn!(
            event = "startup_output_teardown",
            "daemon startup failed after the output backend started; tearing it down"
        );
        let deadline = std::time::Instant::now() + self.budget;
        shutdown_injector_within(injector, self.budget);
        let workers: Vec<&OutputWorkerState> = self.worker.iter().collect();
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if !wait_for_output_workers(&workers, remaining) {
            warn!(
                event = "output_worker_teardown_deadline_exceeded",
                "an output worker was still tearing its backend down after failed startup"
            );
        }
    }
}

/// Shut down an injector without allowing a broken portal implementation to
/// hold up daemon termination indefinitely. Keeping this policy next to the
/// output actor makes all backend shutdown paths use the same deadline.
/// `limit` is the time left in the caller's shutdown deadline.
pub fn shutdown_injector_within(injector: Box<dyn TextInjector>, limit: Duration) {
    let backend = injector.name();
    shutdown_with_deadline(backend, limit, move || injector.shutdown());
}

fn shutdown_with_deadline(
    backend: &'static str,
    deadline: Duration,
    shutdown: impl FnOnce() + Send + 'static,
) {
    let (finished_sender, finished_receiver) = std::sync::mpsc::sync_channel(1);
    reap_finished_shutdown_workers();
    let worker_guard = crate::output_health::shutdown_worker_started();
    info!(
        backend,
        event = "injector_shutdown_started",
        "starting bounded backend shutdown"
    );
    let spawn = thread::Builder::new()
        .name("wayexpand-injector-shutdown".into())
        .spawn(move || {
            shutdown();
            worker_guard.acknowledge();
            let _ = finished_sender.send(());
        });
    match spawn {
        Ok(worker) => {
            shutdown_worker_handles()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(worker);
            match finished_receiver.recv_timeout(deadline) {
                Ok(()) => info!(
                    backend,
                    event = "injector_shutdown_finished",
                    "backend shutdown acknowledged"
                ),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    crate::output_health::note_shutdown_timeout();
                    warn!(
                    backend,
                    event = "injector_shutdown_deadline_exceeded",
                    "backend shutdown exceeded its deadline; worker remains tracked until it exits"
                )
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => warn!(
                    backend,
                    event = "injector_shutdown_worker_failed",
                    "backend shutdown worker exited without completion"
                ),
            }
            reap_finished_shutdown_workers();
        }
        Err(error) => warn!(
            backend,
            %error,
            event = "injector_shutdown_spawn_failed",
            "could not start backend shutdown worker; backend will be reclaimed at process exit"
        ),
    }
}

static SHUTDOWN_WORKERS: OnceLock<Mutex<Vec<thread::JoinHandle<()>>>> = OnceLock::new();

fn shutdown_worker_handles() -> &'static Mutex<Vec<thread::JoinHandle<()>>> {
    SHUTDOWN_WORKERS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Keep timed-out shutdown workers joinable and reap them after their explicit
/// completion acknowledgement. The backend call itself remains cooperative;
/// this prevents an unbounded accumulation of abandoned JoinHandles across
/// reconnect/shutdown cycles.
fn reap_finished_shutdown_workers() {
    let mut workers = shutdown_worker_handles()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut pending = Vec::with_capacity(workers.len());
    for worker in workers.drain(..) {
        if worker.is_finished() {
            if worker.join().is_err() {
                warn!(
                    event = "injector_shutdown_worker_panicked",
                    "backend shutdown worker panicked"
                );
            }
        } else {
            pending.push(worker);
        }
    }
    *workers = pending;
}

enum OutputCommand {
    Replace {
        trigger: wayexpand_core::SensitiveText,
        text: wayexpand_core::SensitiveText,
        completion: Completion,
    },
    ReplaceClassified {
        trigger: wayexpand_core::SensitiveText,
        text: wayexpand_core::SensitiveText,
        class: wayexpand_core::ClipboardContentClass,
        completion: Completion,
    },
    ReplaceRich {
        trigger: wayexpand_core::SensitiveText,
        text: wayexpand_core::SensitiveText,
        html: wayexpand_core::SensitiveText,
        class: wayexpand_core::ClipboardContentClass,
        completion: Completion,
    },
    Erase(wayexpand_core::SensitiveText, Completion),
    Insert(wayexpand_core::SensitiveText, Completion),
    MoveCursor(usize, Completion),
    Key(u32, Completion),
    KeyWithModifiers(u32, Modifiers, Completion),
    KeyEvent(u32, Modifiers, KeyEventState, Completion),
    /// A whole expansion transaction, applied on the worker and reported as
    /// one outcome, so the reactor need not wait for each step.
    Transaction(
        Box<ExpansionResult>,
        std::time::Instant,
        SyncSender<(ExpansionResult, TransactionOutcome, String)>,
    ),
    /// Start a new output transaction on the worker's backend, so its
    /// assurance guard takes a fresh focus/consent baseline before the
    /// per-operation commands that follow.
    ResetProgress,
    Shutdown,
}

/// Starts transactions on the serialized output worker without waiting for
/// them. The reactor keeps the returned [`SubmittedTransaction`] as pending
/// state and continues servicing stop and status while the backend types.
pub struct TransactionSubmitter {
    sender: SyncSender<OutputCommand>,
    worker_stop: Arc<AtomicBool>,
    transaction_cancel: Arc<AtomicBool>,
    failure_sender: SyncSender<OutputFailure>,
    capabilities: InjectorCapabilities,
    progress_clock: Arc<ProgressClock>,
    name: &'static str,
}

/// A transaction accepted by the worker, awaiting its outcome.
pub struct SubmittedTransaction {
    pub outcome: Receiver<(ExpansionResult, TransactionOutcome, String)>,
    pub deadline: CompletionDeadline,
}

impl TransactionSubmitter {
    pub fn submit(
        &self,
        result: ExpansionResult,
    ) -> Result<SubmittedTransaction, Box<(InjectorError, ExpansionResult)>> {
        self.transaction_cancel.store(false, Ordering::Release);
        let (completion, outcome) = sync_channel(1);
        let chars = transaction_keystrokes(&result);
        let submitted_at = std::time::Instant::now();
        let command = OutputCommand::Transaction(Box::new(result), submitted_at, completion);
        if let Err(error) = self.sender.try_send(command) {
            let (command, message) = match error {
                TrySendError::Full(command) => (command, "serialized output queue is full"),
                TrySendError::Disconnected(command) => {
                    (command, "serialized output worker stopped")
                }
            };
            let OutputCommand::Transaction(result, _, _) = command else {
                unreachable!("transaction admission returned a different command")
            };
            return Err(Box::new((
                InjectorError {
                    backend: self.name,
                    message: message.into(),
                    retryable: true,
                },
                *result,
            )));
        }
        Ok(SubmittedTransaction {
            outcome,
            deadline: CompletionDeadline::new(
                &self.capabilities,
                chars,
                &self.progress_clock,
                Instant::now(),
            ),
        })
    }

    /// The transaction was not acknowledged in time. Its outcome is
    /// unknown: stop the worker from taking further work and report the
    /// failure like a synchronous timeout. Returns the timeout error.
    pub fn abandon_after_timeout(&self) -> InjectorError {
        self.worker_stop.store(true, Ordering::Release);
        let message = "output backend did not acknowledge the transaction in time".to_owned();
        let _ = self.failure_sender.try_send(OutputFailure {
            message: message.clone(),
            retryable: true,
        });
        InjectorError {
            backend: self.name,
            message,
            retryable: true,
        }
    }

    /// Stop a non-atomic keystroke stream when new physical input arrives.
    /// The current replacement may already be partial, so its result remains
    /// uncertain and must never be replayed.
    pub fn cancel_for_physical_input(&self) {
        self.transaction_cancel.store(true, Ordering::Release);
    }
}

/// A serialized TextInjector actor. Each operation carries a completion
/// acknowledgement: queue admission is never reported as injection success.
/// This preserves the engine's transaction and undo invariants when a portal
/// or backend fails after the command has been submitted.
struct AsyncInjector {
    sender: SyncSender<OutputCommand>,
    failures: Option<thread::JoinHandle<()>>,
    worker_stop: Arc<AtomicBool>,
    transaction_cancel: Arc<AtomicBool>,
    failure_sender: SyncSender<OutputFailure>,
    capabilities: InjectorCapabilities,
    progress_clock: Arc<ProgressClock>,
    paced_synthetic_output: bool,
    output_checkpoint: wayexpand_core::OutputCheckpoint,
    replace_error_may_have_applied: bool,
    name: &'static str,
    status_detail: &'static str,
}

type Completion = SyncSender<Result<(), InjectorError>>;
type AsyncInjectorHandle = (
    Box<dyn TextInjector>,
    Receiver<OutputFailure>,
    OutputWorkerState,
);

impl AsyncInjector {
    /// Submit one operation and wait for the worker to acknowledge it.
    /// `chars` is the number of characters the backend has to type, used to
    /// size the deadline for paced modes.
    fn submit(
        &self,
        chars: usize,
        command: impl FnOnce(Completion) -> OutputCommand,
    ) -> Result<(), InjectorError> {
        self.transaction_cancel.store(false, Ordering::Release);
        let (completion_sender, completion) = sync_channel(1);
        enqueue_command(&self.sender, command(completion_sender), self.name)?;
        let submitted = Instant::now();
        let deadline =
            CompletionDeadline::new(&self.capabilities, chars, &self.progress_clock, submitted);
        let outcome = loop {
            match completion.recv_timeout(deadline.remaining(Instant::now())) {
                // Progress since this wait began moved the deadline on.
                Err(RecvTimeoutError::Timeout) if !deadline.remaining(Instant::now()).is_zero() => {
                }
                outcome => break outcome,
            }
        };
        match outcome {
            Ok(result) => result,
            Err(RecvTimeoutError::Disconnected) => Err(InjectorError {
                backend: self.name,
                message: "serialized output worker stopped before acknowledging operation".into(),
                retryable: true,
            }),
            Err(RecvTimeoutError::Timeout) => {
                // The operation may still complete later, so its outcome is
                // unknown. Stop the worker from taking further work and route
                // the daemon through normal reconnect recovery.
                self.worker_stop.store(true, Ordering::Release);
                let message = format!(
                    "output backend did not acknowledge the operation within {}ms",
                    submitted.elapsed().as_millis()
                );
                let _ = self.failure_sender.try_send(OutputFailure {
                    message: message.clone(),
                    retryable: true,
                });
                Err(InjectorError {
                    backend: self.name,
                    message,
                    retryable: true,
                })
            }
        }
    }
}

fn enqueue_command(
    sender: &SyncSender<OutputCommand>,
    command: OutputCommand,
    name: &'static str,
) -> Result<(), InjectorError> {
    sender.try_send(command).map_err(|error| InjectorError {
        backend: name,
        message: match error {
            TrySendError::Full(_) => "serialized output queue is full".into(),
            TrySendError::Disconnected(_) => "serialized output worker stopped".into(),
        },
        retryable: true,
    })
}

/// Move a connected output backend behind a bounded actor. The receiver is
/// drained by the daemon reactor so worker failures trigger normal recovery.
#[cfg(test)]
pub(crate) fn spawn_async_injector(
    backend: Box<dyn TextInjector>,
    waker: Option<crate::waker::Waker>,
) -> std::result::Result<AsyncInjectorHandle, OutputConnectError> {
    spawn_async_injector_with_stdin_monitor(backend, waker, None)
}

/// Like `spawn_async_injector`, with an optional stdin generation checkpoint.
/// This is used by the pipe-driven test/CLI source, whose reactor waits
/// synchronously for output acknowledgements and otherwise cannot observe a
/// second input line until a long non-atomic insertion has finished.
pub(crate) fn spawn_async_injector_with_stdin_monitor(
    backend: Box<dyn TextInjector>,
    waker: Option<crate::waker::Waker>,
    stdin_monitor: Option<crate::input_loop::StdinInputMonitor>,
) -> std::result::Result<AsyncInjectorHandle, OutputConnectError> {
    let mut backend = backend;
    let capabilities = backend.capabilities();
    let paced_synthetic_output = backend.uses_paced_synthetic_output();
    let replace_error_may_have_applied = backend.replace_error_may_have_applied();
    let name = backend.name();
    let status_detail = backend.status_detail();
    let (sender, receiver) = sync_channel(ASYNC_OUTPUT_QUEUE_CAPACITY);
    let (failure_sender, failure_receiver) = sync_channel(1);
    let worker_failure_sender = failure_sender.clone();
    let worker_stop = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&worker_stop);
    let transaction_cancel = Arc::new(AtomicBool::new(false));
    // Cancellation (an abandoned transaction deadline, or shutdown) must also
    // stop a paced keystroke stream that is already running, not only the
    // commands still queued behind it.
    let checkpoint_cancel = Arc::clone(&worker_stop);
    let checkpoint_transaction_cancel = Arc::clone(&transaction_cancel);
    let checkpoint_stdin_monitor = stdin_monitor;
    let progress_clock = Arc::new(ProgressClock::new());
    let checkpoint_clock = Arc::clone(&progress_clock);
    let output_checkpoint = wayexpand_core::OutputCheckpoint::new(move || {
        checkpoint_clock.note(Instant::now());
        if checkpoint_cancel.load(Ordering::Acquire)
            || checkpoint_transaction_cancel.load(Ordering::Acquire)
        {
            Err("output was cancelled while in progress; the application may contain a partial replacement".into())
        } else if checkpoint_stdin_monitor
            .as_ref()
            .is_some_and(crate::input_loop::StdinInputMonitor::interrupted)
        {
            Err(InjectorError::input_interrupted_message().into())
        } else {
            Ok(())
        }
    });
    backend.set_output_checkpoint(output_checkpoint.clone());
    let submitter = TransactionSubmitter {
        sender: sender.clone(),
        worker_stop: Arc::clone(&worker_stop),
        transaction_cancel: Arc::clone(&transaction_cancel),
        failure_sender: failure_sender.clone(),
        capabilities,
        progress_clock: Arc::clone(&progress_clock),
        name,
    };
    let worker_state = OutputWorkerState {
        running: Arc::new(AtomicBool::new(true)),
        retired_at: None,
        submitter: Some(submitter),
    };
    let worker_running = Arc::clone(&worker_state.running);
    let worker = thread::Builder::new()
        .name("wayexpand-output".into())
        .spawn(move || {
            let _worker_running = WorkerRunningGuard(worker_running);
            let mut backend = backend;
            while let Ok(command) = receiver.recv() {
                if worker_cancel.load(Ordering::Acquire) {
                    break;
                }
                let (result, completion) = match command {
                    OutputCommand::Replace {
                        trigger,
                        text,
                        completion,
                    } => (backend.replace(trigger.as_str(), text.as_str()), completion),
                    OutputCommand::ReplaceClassified {
                        trigger,
                        text,
                        class,
                        completion,
                    } => (
                        backend.replace_classified(trigger.as_str(), text.as_str(), class),
                        completion,
                    ),
                    OutputCommand::ReplaceRich {
                        trigger,
                        text,
                        html,
                        class,
                        completion,
                    } => (
                        backend.replace_rich(trigger.as_str(), text.as_str(), html.as_str(), class),
                        completion,
                    ),
                    OutputCommand::Erase(text, completion) => {
                        (backend.erase(text.as_str()), completion)
                    }
                    OutputCommand::Insert(text, completion) => {
                        (backend.insert(text.as_str()), completion)
                    }
                    OutputCommand::MoveCursor(count, completion) => {
                        (backend.move_cursor_left(count), completion)
                    }
                    OutputCommand::Key(keycode, completion) => {
                        (backend.inject_key(keycode), completion)
                    }
                    OutputCommand::KeyWithModifiers(keycode, modifiers, completion) => (
                        backend.inject_key_with_modifiers(keycode, modifiers),
                        completion,
                    ),
                    OutputCommand::KeyEvent(keycode, modifiers, state, completion) => (
                        backend.inject_key_event(keycode, modifiers, state),
                        completion,
                    ),
                    OutputCommand::Transaction(result, submitted_at, completion) => {
                        crate::latency::record_queue_latency(submitted_at.elapsed());
                        let (outcome, trace_id) =
                            crate::latency::apply_with_trace_id(backend.as_mut(), &result);
                        // As for single operations: a rejected expansion
                        // leaves the session healthy; any other failure
                        // stops the actor and triggers recovery.
                        let failed = outcome.source().filter(|error| {
                            !matches!(
                                error.kind(),
                                InjectorErrorKind::ExpansionRejected
                                    | InjectorErrorKind::InputInterrupted
                            )
                        });
                        if let Some(error) = failed {
                            let _ = worker_failure_sender.try_send(OutputFailure {
                                message: error.message.clone(),
                                retryable: error.retryable,
                            });
                        }
                        let stop = failed.is_some();
                        let _ = completion.send((*result, outcome, trace_id));
                        if let Some(waker) = &waker {
                            waker.wake();
                        }
                        if stop {
                            break;
                        }
                        continue;
                    }
                    OutputCommand::ResetProgress => {
                        backend.reset_output_progress();
                        continue;
                    }
                    OutputCommand::Shutdown => break,
                };
                // A rejected expansion (unrepresentable text, a sensitive or
                // mismatched target) leaves the session healthy: return it to
                // the caller, which drops that expansion. Only transport and
                // fatal backend failures stop the actor and trigger recovery.
                let failed = if let Some(error) = result.as_ref().err().filter(|error| {
                    !matches!(
                        error.kind(),
                        InjectorErrorKind::ExpansionRejected | InjectorErrorKind::InputInterrupted
                    )
                }) {
                    let _ = worker_failure_sender.try_send(OutputFailure {
                        message: error.message.clone(),
                        retryable: error.retryable,
                    });
                    true
                } else {
                    false
                };
                let _ = completion.send(result);
                if failed {
                    break;
                }
            }
            backend.shutdown();
        })
        .map_err(|error| OutputConnectError {
            message: format!("could not start serialized output worker: {error}"),
            retryable: true,
        })?;
    let injector = AsyncInjector {
        sender,
        failures: Some(worker),
        worker_stop,
        transaction_cancel,
        failure_sender,
        capabilities,
        progress_clock,
        paced_synthetic_output,
        output_checkpoint,
        replace_error_may_have_applied,
        name,
        status_detail,
    };
    Ok((Box::new(injector), failure_receiver, worker_state))
}

impl TextInjector for AsyncInjector {
    fn shutdown(mut self: Box<Self>) {
        // Cancellation is advisory while a backend call is in progress, so
        // shutdown must never wait for that call. Closing the sender also
        // wakes a worker that is waiting for its next command when the
        // bounded queue cannot accept the sentinel.
        self.worker_stop.store(true, Ordering::Release);
        let _ = self.sender.try_send(OutputCommand::Shutdown);
        let sender = std::mem::replace(&mut self.sender, sync_channel(0).0);
        drop(sender);
        // Dropping the join handle deliberately detaches a worker that is
        // still inside a compositor/portal operation. Its liveness remains
        // observable through worker_state, and recovery will not reconnect
        // until that state reports stopped.
        let _ = self.failures.take();
    }

    fn name(&self) -> &'static str {
        self.name
    }

    fn capabilities(&self) -> InjectorCapabilities {
        let mut capabilities = self.capabilities;
        // Only paced keystroke modes advertise a limit, and it is the live
        // setting, which a reload can change after this snapshot was taken.
        if capabilities.max_text_chars > 0 {
            capabilities.max_text_chars = wayexpand_core::keystroke_max_chars();
        }
        if self.name == "libei" {
            // The worker's backend pastes in terminals; see `paste`.
            capabilities = crate::paste::adjust_capabilities(capabilities);
        }
        capabilities
    }

    fn uses_paced_synthetic_output(&self) -> bool {
        self.paced_synthetic_output
    }

    fn status_detail(&self) -> &'static str {
        self.status_detail
    }

    fn reset_output_progress(&mut self) {
        self.output_checkpoint.reset_progress();
        // Per-operation output runs on the worker's backend; forward the
        // transaction start so its guard does not validate against another
        // transaction's baseline. FIFO order puts this before the operations
        // that follow. If the queue is full or the worker is gone, those
        // operations are refused the same way, so never block the reactor.
        let _ = self.sender.try_send(OutputCommand::ResetProgress);
    }

    fn output_progress(&self) -> wayexpand_core::OutputProgress {
        self.output_checkpoint.progress()
    }

    fn replace_error_may_have_applied(&self) -> bool {
        self.replace_error_may_have_applied
    }

    fn erase(&mut self, trigger: &str) -> Result<(), InjectorError> {
        self.submit(trigger.chars().count(), |completion| {
            OutputCommand::Erase(trigger.into(), completion)
        })
    }

    fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
        self.submit(text.chars().count(), |completion| {
            OutputCommand::Insert(text.into(), completion)
        })
    }

    fn replace(&mut self, trigger: &str, text: &str) -> Result<(), InjectorError> {
        let chars = trigger.chars().count() + text.chars().count();
        self.submit(chars, |completion| OutputCommand::Replace {
            trigger: trigger.into(),
            text: text.into(),
            completion,
        })
    }

    fn replace_classified(
        &mut self,
        trigger: &str,
        text: &str,
        class: wayexpand_core::ClipboardContentClass,
    ) -> Result<(), InjectorError> {
        let chars = trigger.chars().count() + text.chars().count();
        self.submit(chars, |completion| OutputCommand::ReplaceClassified {
            trigger: trigger.into(),
            text: text.into(),
            class,
            completion,
        })
    }

    fn preflight_rich(&mut self, text: &str, html: &str) -> Result<bool, InjectorError> {
        // The worker's backend for these routes is a PasteInjector, which
        // pastes formatted snippets; plan as it will.
        if crate::paste::route_pastes(self.name) {
            return crate::paste::rich_paste_planned(self.name, text);
        }
        let _ = html;
        self.preflight_text(text)?;
        Ok(false)
    }

    fn replace_rich(
        &mut self,
        trigger: &str,
        text: &str,
        html: &str,
        class: wayexpand_core::ClipboardContentClass,
    ) -> Result<(), InjectorError> {
        let chars = trigger.chars().count() + text.chars().count();
        self.submit(chars, |completion| OutputCommand::ReplaceRich {
            trigger: trigger.into(),
            text: text.into(),
            html: html.into(),
            class,
            completion,
        })
    }

    fn move_cursor_left(&mut self, count: usize) -> Result<(), InjectorError> {
        self.submit(count, |completion| {
            OutputCommand::MoveCursor(count, completion)
        })
    }

    fn inject_key(&mut self, keycode: u32) -> Result<(), InjectorError> {
        self.submit(1, |completion| OutputCommand::Key(keycode, completion))
    }

    fn inject_key_with_modifiers(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
    ) -> Result<(), InjectorError> {
        self.submit(1, |completion| {
            OutputCommand::KeyWithModifiers(keycode, modifiers, completion)
        })
    }

    fn inject_key_event(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
        state: KeyEventState,
    ) -> Result<(), InjectorError> {
        self.submit(1, |completion| {
            OutputCommand::KeyEvent(keycode, modifiers, state, completion)
        })
    }
}

impl Drop for AsyncInjector {
    fn drop(&mut self) {
        self.worker_stop.store(true, Ordering::Release);
    }
}

impl std::fmt::Display for OutputConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for OutputConnectError {}

/// Connect to the specified output backend.
///
/// Both backends type keystrokes without seeing the target's text, so every
/// connection is wrapped in the assurance gate here: atomic verified routes
/// may replace by default; other routes require compatibility-mode consent
/// and a focus check before they can erase. The daemon itself connects
/// through [`connect_cancelled_on_stop`] so a stop cancels a portal wait.
#[cfg(test)]
pub fn connect_output_backend(
    name: &str,
    persist_portal_token: bool,
    fcitx5_direct_commit: bool,
    portal_token_path_arg: Option<&Path>,
) -> std::result::Result<Box<dyn TextInjector>, OutputConnectError> {
    connect_output_backend_with_cancellation(
        name,
        persist_portal_token,
        fcitx5_direct_commit,
        portal_token_path_arg,
        wayexpand_backend_libei::ConnectCancellation::default(),
    )
}

/// Run a startup connection whose portal wait (up to 30 s for the user's
/// consent) is cancelled as soon as the daemon is asked to stop. Without
/// this a SIGTERM during the consent dialog went unnoticed until systemd's
/// stop timeout killed the daemon and marked the unit failed.
pub(crate) fn connect_cancelled_on_stop<T>(
    stop: &std::sync::atomic::AtomicBool,
    connect: impl FnOnce(wayexpand_backend_libei::ConnectCancellation) -> T,
) -> T {
    use std::sync::atomic::{AtomicBool, Ordering};
    let cancellation = wayexpand_backend_libei::ConnectCancellation::default();
    let finished = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let watcher_cancellation = cancellation.clone();
        let finished = &finished;
        scope.spawn(move || {
            while !finished.load(Ordering::Acquire) {
                if stop.load(Ordering::Acquire) {
                    watcher_cancellation.cancel();
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        // Marks the connection finished on return and while unwinding: if
        // `connect` panicked without it, the watcher would loop until an
        // external stop and `scope` would wait for it forever instead of
        // resuming the panic (WX-1228-05).
        struct Finished<'a>(&'a AtomicBool);
        impl Drop for Finished<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let _finished = Finished(finished);
        connect(cancellation)
    })
}

pub fn connect_output_backend_with_cancellation(
    name: &str,
    persist_portal_token: bool,
    fcitx5_direct_commit: bool,
    portal_token_path_arg: Option<&Path>,
    cancellation: wayexpand_backend_libei::ConnectCancellation,
) -> std::result::Result<Box<dyn TextInjector>, OutputConnectError> {
    connect_unguarded_output_backend(
        name,
        persist_portal_token,
        fcitx5_direct_commit,
        portal_token_path_arg,
        cancellation,
    )
    .map(|injector| {
        crate::assurance::AssuredInjector::wrap(injector, crate::assurance::GuardState::global())
    })
}

fn connect_unguarded_output_backend(
    name: &str,
    persist_portal_token: bool,
    fcitx5_direct_commit: bool,
    portal_token_path_arg: Option<&Path>,
    cancellation: wayexpand_backend_libei::ConnectCancellation,
) -> std::result::Result<Box<dyn TextInjector>, OutputConnectError> {
    match name {
        // Paste mode (terminal_paste) needs the paste chord, which uinput
        // can press; outside its scope the wrapper only types.
        "uinput" => {
            crate::uinput::UinputInjector::connect(
                crate::evdev_layout::provider(),
                crate::uinput::seat_global_lock_state(
                    wayexpand_backend_selection::Compositor::detect(),
                ),
            )
            .map(|injector| crate::paste::PasteInjector::wrap(Box::new(injector)))
            .map_err(|error| OutputConnectError {
                retryable: error.retryable,
                message: error.to_string(),
            })
        }
        "xtest" => {
            wayexpand_backend_x11::XTestInjector::connect(crate::evdev_layout::x11_layout_source())
                .map(|injector| Box::new(injector) as Box<dyn TextInjector>)
                .map_err(|error| OutputConnectError {
                    retryable: matches!(error, wayexpand_backend_x11::X11Error::Connect(_)),
                    message: format!("connecting XTEST output backend: {error}"),
                })
        }
        "wlroots" => WlrootsInjector::connect()
            .map(|injector| Box::new(injector) as Box<dyn TextInjector>)
            .map_err(|error| OutputConnectError {
                retryable: error.is_retryable(),
                message: format!("connecting wlroots output backend: {error}"),
            }),
        "libei" => LibeiInjector::connect_with_cancellation(
            LibeiOptions {
                persist_portal_token,
                fcitx5_direct_commit,
                portal_token_path: portal_token_path_arg.map(Path::to_path_buf),
                active_layout_provider: Some(crate::evdev_layout::libei_provider()),
            },
            cancellation,
        )
        // Terminal paste mode needs Ctrl+Shift+V, which libei can press.
        .map(|injector| crate::paste::PasteInjector::wrap(Box::new(injector)))
        .map_err(|error| OutputConnectError {
            retryable: error.is_retryable(),
            message: format!("connecting libei output backend: {error}"),
        }),
        other => Err(OutputConnectError {
            retryable: false,
            message: format!("unknown output backend {other:?}"),
        }),
    }
}

#[derive(Clone, Copy)]
pub struct OutputConnectOptions<'a> {
    pub persist_portal_token: bool,
    pub fcitx5_direct_commit: bool,
    pub portal_token_path: Option<&'a Path>,
}

/// Connect to an output backend with exponential backoff retry.
pub fn connect_output_with_retry(
    control: &control::ControlServer,
    source: &str,
    backend: &str,
    config_path: &Path,
    config_healthy: bool,
    options: OutputConnectOptions<'_>,
) -> Result<Option<Box<dyn TextInjector>>> {
    let status_backend = wayexpand_backend_selection::injection_status_label(backend);
    let mut retry_delay = Duration::from_millis(250);
    loop {
        match connect_cancelled_on_stop(&control.stop_requested, |cancellation| {
            connect_output_backend_with_cancellation(
                backend,
                options.persist_portal_token,
                options.fcitx5_direct_commit,
                options.portal_token_path,
                cancellation,
            )
        }) {
            Ok(injector) => {
                status::set_daemon_status_with_mode(
                    control,
                    source,
                    status_backend,
                    "connected",
                    config_path,
                    config_healthy,
                    if injector.status_detail().is_empty() {
                        "unknown"
                    } else {
                        injector.status_detail()
                    },
                    wayexpand_core::CommandMetrics::default(),
                );
                info!(backend, "output backend reconnected");
                return Ok(Some(injector));
            }
            Err(error) if error.retryable => {
                crate::counters::note_output_connection_failure();
                warn!(%error, backend, ?retry_delay, "output backend unavailable; retrying");
                status::set_daemon_status_direct(
                    control,
                    source,
                    status_backend,
                    "reconnecting",
                    config_path,
                    config_healthy,
                );
                if !wait_for_retry(&control.stop_requested, retry_delay) {
                    return Ok(None);
                }
                retry_delay = next_retry_delay(retry_delay);
            }
            Err(error) => return Err(anyhow::Error::new(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{atomic::AtomicBool, Arc, Mutex};

    /// WX-1228-05: a panic inside the connection must end the operation
    /// with the original payload, without an external stop request. Before
    /// the completion guard, the watcher kept looping and `scope` waited
    /// for it forever.
    #[test]
    fn a_panicking_startup_connection_ends_without_a_stop_request() {
        let (done, outcome) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let stop = AtomicBool::new(false);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                connect_cancelled_on_stop(&stop, |_| -> () {
                    std::panic::panic_any("connection exploded")
                })
            }));
            let _ = done.send(result);
        });
        let result = outcome
            .recv_timeout(Duration::from_secs(5))
            .expect("the panicking connection never returned: the watcher kept the scope open");
        let payload = result.expect_err("the panic was swallowed");
        assert_eq!(
            payload.downcast_ref::<&str>().copied(),
            Some("connection exploded")
        );
    }

    #[test]
    fn a_startup_connection_is_cancelled_when_the_daemon_is_asked_to_stop() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let stop = Arc::new(AtomicBool::new(false));
        let stopper = Arc::clone(&stop);
        let started = std::time::Instant::now();
        let setter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            stopper.store(true, Ordering::Release);
        });
        // Stands in for a portal wait that ends only when cancelled.
        let cancelled = connect_cancelled_on_stop(&stop, |cancellation| {
            while !cancellation.is_cancelled() {
                assert!(
                    started.elapsed() < Duration::from_secs(5),
                    "never cancelled"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            true
        });
        setter.join().unwrap();
        assert!(cancelled);

        // A connection that finishes on its own is not cancelled, and the
        // watcher ends with it.
        let stop = AtomicBool::new(false);
        let outcome = connect_cancelled_on_stop(&stop, |cancellation| cancellation.is_cancelled());
        assert!(!outcome);
    }

    #[test]
    fn output_reconnect_waits_for_every_retired_worker() {
        assert!(output_reconnect_allowed([]));
        assert!(output_reconnect_allowed([false, false, false]));
        assert!(!output_reconnect_allowed([false, true, false]));
        assert!(!output_reconnect_allowed([true, true]));
    }

    struct SlowInjector {
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl TextInjector for SlowInjector {
        fn name(&self) -> &'static str {
            "slow-test"
        }

        fn replace(&mut self, trigger: &str, text: &str) -> Result<(), InjectorError> {
            std::thread::sleep(Duration::from_millis(75));
            self.calls
                .lock()
                .unwrap()
                .push(format!("{trigger}->{text}"));
            Ok(())
        }

        fn erase(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }

        fn insert(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }
    }

    #[test]
    fn async_injector_preserves_replacement_classification() {
        struct ClassifiedInjector(Arc<Mutex<Option<wayexpand_core::ClipboardContentClass>>>);

        impl TextInjector for ClassifiedInjector {
            fn name(&self) -> &'static str {
                "classified-output-test"
            }

            fn erase(&mut self, _trigger: &str) -> Result<(), InjectorError> {
                Ok(())
            }

            fn insert(&mut self, _text: &str) -> Result<(), InjectorError> {
                Ok(())
            }

            fn replace_classified(
                &mut self,
                _trigger: &str,
                _text: &str,
                class: wayexpand_core::ClipboardContentClass,
            ) -> Result<(), InjectorError> {
                *self.0.lock().unwrap() = Some(class);
                Ok(())
            }
        }

        let observed = Arc::new(Mutex::new(None));
        let (mut injector, _failures, _state) =
            spawn_async_injector(Box::new(ClassifiedInjector(Arc::clone(&observed))), None)
                .unwrap();
        let class = wayexpand_core::ClipboardContentClass::public_text();

        injector
            .replace_classified("", "replacement", class)
            .expect("classified replacement should be acknowledged");

        assert_eq!(*observed.lock().unwrap(), Some(class));
        injector.shutdown();
    }

    struct FailingInjector;

    impl TextInjector for FailingInjector {
        fn name(&self) -> &'static str {
            "failing-test"
        }

        fn replace(&mut self, _: &str, _: &str) -> Result<(), InjectorError> {
            Err(InjectorError {
                backend: self.name(),
                message: "simulated backend failure".into(),
                retryable: true,
            })
        }

        fn erase(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }

        fn insert(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }
    }

    struct GateInjector {
        started: Arc<AtomicBool>,
        release: Arc<AtomicBool>,
    }

    struct StdinCheckpointInjector {
        monitor: crate::input_loop::StdinInputMonitor,
        entered: Arc<AtomicBool>,
        checkpoint: wayexpand_core::OutputCheckpoint,
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl TextInjector for StdinCheckpointInjector {
        fn name(&self) -> &'static str {
            "stdin-checkpoint-test"
        }

        fn replace(&mut self, trigger: &str, text: &str) -> Result<(), InjectorError> {
            self.entered.store(true, Ordering::Release);
            let deadline = std::time::Instant::now() + Duration::from_secs(1);
            while !self.monitor.interrupted() {
                assert!(std::time::Instant::now() < deadline, "input did not arrive");
                thread::yield_now();
            }
            self.checkpoint.check().map_err(|message| InjectorError {
                backend: self.name(),
                message,
                retryable: false,
            })?;
            self.calls
                .lock()
                .unwrap()
                .push(format!("{trigger}->{text}"));
            Ok(())
        }

        fn erase(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }

        fn insert(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }

        fn set_output_checkpoint(&mut self, checkpoint: wayexpand_core::OutputCheckpoint) {
            self.checkpoint = checkpoint;
        }
    }

    impl TextInjector for GateInjector {
        fn name(&self) -> &'static str {
            "gate-test"
        }

        fn replace(&mut self, _: &str, _: &str) -> Result<(), InjectorError> {
            self.started.store(true, Ordering::Release);
            while !self.release.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(1));
            }
            Ok(())
        }

        fn erase(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }

        fn insert(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }
    }

    fn test_transaction() -> ExpansionResult {
        ExpansionResult {
            snippet_id: String::new().into(),
            trigger: String::new().into(),
            matched_text: String::new().into(),
            insert: "replacement".into(),
            cursor_offset: None,
            reinsert_after: None,
            command_backed: false,
            undoable: false,
            folded_suffix_chars: 0,
            reservation: None,
        }
    }

    struct RichRecorder {
        name: &'static str,
        calls: Arc<Mutex<Vec<String>>>,
    }

    impl TextInjector for RichRecorder {
        fn name(&self) -> &'static str {
            self.name
        }

        fn capabilities(&self) -> InjectorCapabilities {
            InjectorCapabilities {
                insertion_mode: "test",
                full_unicode: true,
                max_text_chars: 8,
                ..InjectorCapabilities::default()
            }
        }

        fn uses_paced_synthetic_output(&self) -> bool {
            true
        }

        fn replace_rich(
            &mut self,
            trigger: &str,
            text: &str,
            html: &str,
            _class: wayexpand_core::ClipboardContentClass,
        ) -> Result<(), InjectorError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("rich:{trigger}|{text}|{html}"));
            Ok(())
        }

        fn erase(&mut self, trigger: &str) -> Result<(), InjectorError> {
            self.calls.lock().unwrap().push(format!("erase:{trigger}"));
            Ok(())
        }

        fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
            self.calls.lock().unwrap().push(format!("insert:{text}"));
            Ok(())
        }
    }

    #[test]
    fn the_output_proxy_plans_and_forwards_formatted_snippets_like_its_paste_worker() {
        let _guard = crate::paste::PASTE_MODE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let config = wayexpand_core::Config::parse(
            "[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Best regards, Sam\"\nhtml = \"<b>Best</b> regards, Sam\"\n",
        )
        .unwrap();
        let mut engine = wayexpand_core::ExpansionEngine::new(config).unwrap();
        let result = engine
            .process(wayexpand_core::InputEvent::Text(";sig".into()))
            .pop()
            .unwrap();

        // A known app that is not a listed terminal: the proxy lifts the
        // typing limit (8) and the worker receives both versions.
        crate::paste::publish_test_policy(false, true);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (mut proxy, _failures, _worker) = spawn_async_injector(
            Box::new(RichRecorder {
                name: "uinput",
                calls: Arc::clone(&calls),
            }),
            None,
        )
        .unwrap();
        let outcome = wayexpand_core::ExpansionEngine::apply(proxy.as_mut(), &result);
        assert!(outcome.is_output_acknowledged(), "{outcome:?}");
        assert_eq!(
            *calls.lock().unwrap(),
            ["rich:;sig|Best regards, Sam|<b>Best</b> regards, Sam"]
        );

        // An unknown app: planned as plain text, so the typing limit
        // refuses it before anything reaches the worker.
        crate::paste::publish_test_policy(false, false);
        calls.lock().unwrap().clear();
        let outcome = wayexpand_core::ExpansionEngine::apply(proxy.as_mut(), &result);
        assert!(!outcome.is_output_acknowledged());
        assert!(calls.lock().unwrap().is_empty());
        crate::paste::publish_test_policy(false, false);
    }

    #[test]
    fn full_transaction_queue_rejects_excess_work_and_recovers() {
        let started = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let (_injector, failures, worker) = spawn_async_injector(
            Box::new(GateInjector {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
            }),
            None,
        )
        .unwrap();
        let submitter = worker.submitter().unwrap();

        let first = submitter.submit(test_transaction()).unwrap();
        let startup_deadline = std::time::Instant::now() + Duration::from_secs(1);
        while !started.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < startup_deadline,
                "backend did not start"
            );
            thread::sleep(Duration::from_millis(1));
        }

        let queued = (0..ASYNC_OUTPUT_QUEUE_CAPACITY)
            .map(|_| submitter.submit(test_transaction()).unwrap())
            .collect::<Vec<_>>();
        let error = submitter
            .submit(test_transaction())
            .err()
            .expect("excess output must be rejected while the bounded queue is full");
        assert_eq!(error.0.message, "serialized output queue is full");

        release.store(true, Ordering::Release);
        assert!(first
            .outcome
            .recv_timeout(Duration::from_secs(2))
            .expect("the in-flight transaction completes")
            .1
            .is_output_acknowledged());
        for transaction in queued {
            assert!(transaction
                .outcome
                .recv_timeout(Duration::from_secs(2))
                .expect("each admitted transaction completes")
                .1
                .is_output_acknowledged());
        }
        assert!(
            failures.try_recv().is_err(),
            "queue saturation is not a backend failure"
        );

        let fresh = submitter
            .submit(test_transaction())
            .expect("the queue accepts fresh work after draining");
        assert!(fresh
            .outcome
            .recv_timeout(Duration::from_secs(2))
            .expect("fresh work completes")
            .1
            .is_output_acknowledged());
    }

    /// Rejects the first replacement as a sensitive target, then succeeds.
    struct RejectOnceInjector {
        rejected: bool,
    }

    impl TextInjector for RejectOnceInjector {
        fn name(&self) -> &'static str {
            "reject-once-test"
        }

        fn replace(&mut self, _: &str, _: &str) -> Result<(), InjectorError> {
            if std::mem::replace(&mut self.rejected, true) {
                return Ok(());
            }
            Err(InjectorError {
                backend: self.name(),
                message: "target is a password field".into(),
                retryable: false,
            })
        }

        fn erase(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }

        fn insert(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }
    }

    /// Types one character every 10 ms, running the checkpoint before each,
    /// like the libei keysym fallback.
    struct PacedInjector {
        typed: Arc<Mutex<String>>,
        checkpoint: wayexpand_core::OutputCheckpoint,
    }

    struct FocusSwitchingInjector {
        typed: Arc<Mutex<String>>,
        checkpoint: wayexpand_core::OutputCheckpoint,
        focus_sender: wayexpand_core::WindowUpdateSender,
        switch_on_third_character: bool,
    }

    impl TextInjector for FocusSwitchingInjector {
        fn name(&self) -> &'static str {
            "focus-switching-test"
        }

        fn capabilities(&self) -> InjectorCapabilities {
            InjectorCapabilities {
                insertion_mode: "checkpointed test keystrokes",
                replacement_guarantee: wayexpand_core::ReplacementGuarantee::BestEffort,
                ..InjectorCapabilities::default()
            }
        }

        fn set_output_checkpoint(&mut self, checkpoint: wayexpand_core::OutputCheckpoint) {
            self.checkpoint = checkpoint;
        }

        fn replace(&mut self, _trigger: &str, text: &str) -> Result<(), InjectorError> {
            for (index, character) in text.chars().enumerate() {
                self.checkpoint.check().map_err(|message| InjectorError {
                    backend: self.name(),
                    message,
                    retryable: false,
                })?;
                self.typed.lock().unwrap().push(character);
                // Model a compositor/client that processes synthesized
                // events slowly; the focus update must still stop the next
                // character before it reaches the new window.
                thread::sleep(Duration::from_millis(10));
                if index == 2 && self.switch_on_third_character {
                    self.focus_sender
                        .send(Some(wayexpand_core::WindowContext {
                            app_id: Some("editor".into()),
                            title: None,
                            instance_id: Some("w2".into()),
                        }))
                        .unwrap();
                    self.switch_on_third_character = false;
                }
            }
            Ok(())
        }

        fn erase(&mut self, _trigger: &str) -> Result<(), InjectorError> {
            Ok(())
        }

        fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
            self.replace("", text)
        }
    }

    impl TextInjector for PacedInjector {
        fn name(&self) -> &'static str {
            "paced"
        }

        fn set_output_checkpoint(&mut self, checkpoint: wayexpand_core::OutputCheckpoint) {
            self.checkpoint = checkpoint;
        }

        fn erase(&mut self, _trigger: &str) -> Result<(), InjectorError> {
            Ok(())
        }

        fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
            for character in text.chars() {
                self.checkpoint.check().map_err(|message| InjectorError {
                    backend: "paced",
                    message,
                    retryable: false,
                })?;
                self.typed.lock().unwrap().push(character);
                thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        }
    }

    struct KeystrokeLimitedInjector;

    impl TextInjector for KeystrokeLimitedInjector {
        fn name(&self) -> &'static str {
            "keystroke-limited"
        }

        fn capabilities(&self) -> InjectorCapabilities {
            InjectorCapabilities {
                max_text_chars: wayexpand_core::keystroke_max_chars(),
                ..InjectorCapabilities::default()
            }
        }

        fn erase(&mut self, _trigger: &str) -> Result<(), InjectorError> {
            Ok(())
        }

        fn insert(&mut self, _text: &str) -> Result<(), InjectorError> {
            Ok(())
        }
    }

    #[test]
    fn a_reloaded_keystroke_limit_applies_to_the_connected_route() {
        // The limit is read live instead of reconnecting: KDE's portal does
        // not grant a second session to a running process.
        let (injector, _failures, _worker) =
            spawn_async_injector(Box::new(KeystrokeLimitedInjector), None).unwrap();
        wayexpand_core::set_keystroke_max_chars(1000);
        assert_eq!(injector.capabilities().max_text_chars, 1000);
        wayexpand_core::set_keystroke_max_chars(wayexpand_core::DEFAULT_KEYSTROKE_MAX_CHARS);
        assert_eq!(
            injector.capabilities().max_text_chars,
            wayexpand_core::DEFAULT_KEYSTROKE_MAX_CHARS
        );

        // A route without a keystroke limit never gains one.
        let (unlimited, _failures, _worker) = spawn_async_injector(
            Box::new(PacedInjector {
                typed: Arc::default(),
                checkpoint: wayexpand_core::OutputCheckpoint::default(),
            }),
            None,
        )
        .unwrap();
        assert_eq!(unlimited.capabilities().max_text_chars, 0);
    }

    #[test]
    fn abandoning_a_transaction_stops_a_running_keystroke_stream() {
        let typed = Arc::new(Mutex::new(String::new()));
        let (_injector, _failures, worker) = spawn_async_injector(
            Box::new(PacedInjector {
                typed: Arc::clone(&typed),
                checkpoint: wayexpand_core::OutputCheckpoint::default(),
            }),
            None,
        )
        .unwrap();
        let submitter = worker.submitter().unwrap();
        let result = ExpansionResult {
            snippet_id: String::new().into(),
            trigger: String::new().into(),
            matched_text: String::new().into(),
            insert: "x".repeat(200).into(),
            cursor_offset: None,
            reinsert_after: None,
            command_backed: false,
            undoable: false,
            folded_suffix_chars: 0,
            reservation: None,
        };
        let transaction = submitter.submit(result).unwrap();
        thread::sleep(Duration::from_millis(100));
        submitter.abandon_after_timeout();
        let typed_at_cancel = typed.lock().unwrap().len();

        let outcome = transaction
            .outcome
            .recv_timeout(Duration::from_secs(2))
            .expect("the worker reports the interrupted transaction");
        assert!(!outcome.1.is_output_acknowledged(), "{}", outcome.1);
        // At most the character already being typed may follow cancellation.
        let typed_after = typed.lock().unwrap().len();
        assert!(
            typed_after <= typed_at_cancel + 1,
            "{typed_at_cancel} -> {typed_after}"
        );
        assert!(typed_after < 200);
    }

    #[test]
    fn physical_input_cancels_a_non_atomic_keystroke_transaction_without_replay() {
        use wayexpand_core::TransactionOutcome;

        let typed = Arc::new(Mutex::new(String::new()));
        let (_injector, _failures, worker) = spawn_async_injector(
            Box::new(PacedInjector {
                typed: Arc::clone(&typed),
                checkpoint: wayexpand_core::OutputCheckpoint::default(),
            }),
            None,
        )
        .unwrap();
        let submitter = worker.submitter().unwrap();
        let result = ExpansionResult {
            snippet_id: String::new().into(),
            trigger: ":t".into(),
            matched_text: ":t".into(),
            insert: "x".repeat(8).into(),
            cursor_offset: None,
            reinsert_after: None,
            command_backed: false,
            undoable: false,
            folded_suffix_chars: 0,
            reservation: None,
        };
        let transaction = submitter.submit(result).unwrap();
        thread::sleep(Duration::from_millis(25));
        submitter.cancel_for_physical_input();
        let typed_at_cancel = typed.lock().unwrap().len();

        let outcome = transaction
            .outcome
            .recv_timeout(Duration::from_secs(2))
            .expect("the interrupted transaction reports its uncertain result");
        assert!(matches!(
            outcome.1,
            TransactionOutcome::UnknownPartialFailure { .. }
        ));
        let typed_after = typed.lock().unwrap().len();
        assert!(
            typed_after <= typed_at_cancel + 1,
            "{typed_at_cancel} -> {typed_after}"
        );
        assert!(typed_after < 8);
    }

    #[test]
    fn focus_interruption_stops_partial_output_without_retiring_the_worker() {
        use wayexpand_core::{window_update_channel, CompatibilityMode, TransactionOutcome};

        let guard = Arc::new(crate::assurance::GuardState::default());
        guard.set_mode(CompatibilityMode::TrackedFocus);
        let (focus_sender, focus_receiver) = window_update_channel();
        guard.set_witness(Some(focus_receiver.focus_witness()));
        let window = |instance: &str| {
            Some(wayexpand_core::WindowContext {
                app_id: Some("editor".into()),
                title: None,
                instance_id: Some(instance.into()),
            })
        };
        focus_sender
            .send_with_identity(
                window("w1"),
                wayexpand_core::WindowIdentitySource::ResourceClass,
            )
            .unwrap();
        guard.set_stamp(focus_receiver.try_recv_stamped().unwrap().1);

        let typed = Arc::new(Mutex::new(String::new()));
        let guarded = crate::assurance::AssuredInjector::wrap(
            Box::new(FocusSwitchingInjector {
                typed: Arc::clone(&typed),
                checkpoint: wayexpand_core::OutputCheckpoint::default(),
                focus_sender: focus_sender.clone(),
                switch_on_third_character: true,
            }),
            Arc::clone(&guard),
        );
        let (_injector, failures, worker) = spawn_async_injector(Box::new(guarded), None).unwrap();
        let submitter = worker.submitter().unwrap();
        let first = ExpansionResult {
            snippet_id: String::new().into(),
            trigger: ":x".into(),
            matched_text: ":x".into(),
            insert: "replace".into(),
            cursor_offset: None,
            reinsert_after: None,
            command_backed: false,
            undoable: false,
            folded_suffix_chars: 0,
            reservation: None,
        };
        let second = ExpansionResult {
            insert: "done".into(),
            ..first.clone()
        };

        let outcome = submitter
            .submit(first)
            .unwrap()
            .outcome
            .recv_timeout(Duration::from_secs(2))
            .expect("focus interruption must complete the transaction");
        assert!(
            matches!(outcome.1, TransactionOutcome::UnknownPartialFailure { .. }),
            "{}",
            outcome.1
        );
        assert_eq!(*typed.lock().unwrap(), "rep");
        assert!(failures.try_recv().is_err());
        assert!(worker.is_running());

        // The reactor accepts the new focus snapshot before another user
        // transaction may start. That transaction should reuse the actor.
        let (_, stamp) = focus_receiver.try_recv_stamped().unwrap();
        guard.set_stamp(stamp);
        focus_sender
            .send_with_identity(
                window("w1"),
                wayexpand_core::WindowIdentitySource::ResourceClass,
            )
            .unwrap();
        guard.set_stamp(focus_receiver.try_recv_stamped().unwrap().1);
        let next = submitter
            .submit(second)
            .unwrap()
            .outcome
            .recv_timeout(Duration::from_secs(2))
            .expect("the worker should accept the next transaction");
        assert!(next.1.is_output_acknowledged(), "{}", next.1);
        assert_eq!(*typed.lock().unwrap(), "repdone");
        assert!(failures.try_recv().is_err());
    }

    #[test]
    fn rejected_expansion_keeps_the_output_worker_running() {
        let (mut injector, failures, worker_state) =
            spawn_async_injector(Box::new(RejectOnceInjector { rejected: false }), None).unwrap();

        let error = injector
            .replace(":a", "secret")
            .expect_err("the sensitive target refuses this expansion");
        assert_eq!(error.kind(), InjectorErrorKind::ExpansionRejected);
        // Not a worker failure: the daemon must not treat it as permanent.
        assert!(failures.try_recv().is_err());
        assert!(worker_state.is_running());
        injector
            .replace(":a", "next")
            .expect("the same worker accepts the next expansion");
    }

    struct BlockingShutdownInjector {
        started: Arc<AtomicBool>,
        release: Arc<AtomicBool>,
    }

    impl TextInjector for BlockingShutdownInjector {
        fn shutdown(self: Box<Self>) {
            self.started.store(true, Ordering::Release);
            while !self.release.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(1));
            }
        }

        fn name(&self) -> &'static str {
            "blocking-shutdown-test"
        }

        fn erase(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }

        fn insert(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }
    }

    /// A backend whose teardown takes a while, like XTEST restoring spare
    /// keycodes after its reuse delay.
    struct SlowTeardownInjector {
        torn_down: Arc<AtomicBool>,
    }

    impl TextInjector for SlowTeardownInjector {
        fn shutdown(self: Box<Self>) {
            thread::sleep(Duration::from_millis(50));
            self.torn_down.store(true, Ordering::Release);
        }

        fn name(&self) -> &'static str {
            "slow-teardown-test"
        }

        fn erase(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }

        fn insert(&mut self, _: &str) -> Result<(), InjectorError> {
            Ok(())
        }
    }

    /// A startup failure after the output backend started still tears it
    /// down; a successful startup hands it over untouched (WX-1226B-07).
    #[test]
    fn a_failed_startup_tears_down_the_started_output_backend() {
        let torn_down = Arc::new(AtomicBool::new(false));
        let (injector, _, worker) = spawn_async_injector(
            Box::new(SlowTeardownInjector {
                torn_down: Arc::clone(&torn_down),
            }),
            None,
        )
        .unwrap();
        let startup = StartupOutput::new(Some(injector), Some(worker), Duration::from_secs(5));
        let failed_startup = || -> Result<(), &'static str> {
            let _owned = startup;
            Err("organization policy blocks startup")
        };
        assert!(failed_startup().is_err());
        assert!(
            torn_down.load(Ordering::Acquire),
            "the backend finished its teardown before startup returned"
        );

        let torn_down = Arc::new(AtomicBool::new(false));
        let (injector, _, worker) = spawn_async_injector(
            Box::new(SlowTeardownInjector {
                torn_down: Arc::clone(&torn_down),
            }),
            None,
        )
        .unwrap();
        let (injector, worker) =
            StartupOutput::new(Some(injector), Some(worker), Duration::from_secs(5)).release();
        assert!(injector.is_some() && worker.is_some());
        assert!(
            !torn_down.load(Ordering::Acquire),
            "released, not torn down"
        );
        shutdown_injector_within(injector.unwrap(), Duration::from_secs(5));
        assert!(wait_for_output_workers(
            &[&worker.unwrap()],
            Duration::from_secs(5)
        ));
        assert!(torn_down.load(Ordering::Acquire));
    }

    #[test]
    fn exit_waits_for_the_output_worker_to_finish_backend_teardown() {
        let torn_down = Arc::new(AtomicBool::new(false));
        let (injector, _, worker_state) = spawn_async_injector(
            Box::new(SlowTeardownInjector {
                torn_down: Arc::clone(&torn_down),
            }),
            None,
        )
        .unwrap();
        // The daemon's exit path: a bounded shutdown, which for a serialized
        // actor only asks the worker to stop...
        shutdown_injector_within(injector, Duration::from_secs(5));
        assert!(
            !torn_down.load(Ordering::Acquire),
            "the actor's shutdown returns before backend teardown"
        );
        // ...then the wait that keeps the process alive until it finishes.
        assert!(wait_for_output_workers(
            &[&worker_state],
            Duration::from_secs(5)
        ));
        assert!(torn_down.load(Ordering::Acquire));
    }

    #[test]
    fn the_exit_wait_is_bounded_for_a_stuck_worker() {
        let started = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let (injector, _, worker_state) = spawn_async_injector(
            Box::new(BlockingShutdownInjector {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
            }),
            None,
        )
        .unwrap();
        injector.shutdown();
        let began = std::time::Instant::now();
        assert!(!wait_for_output_workers(
            &[&worker_state],
            Duration::from_millis(50)
        ));
        assert!(began.elapsed() < Duration::from_secs(1));
        release.store(true, Ordering::Release);
        assert!(wait_for_output_workers(
            &[&worker_state],
            Duration::from_secs(5)
        ));
    }

    #[test]
    fn completed_transaction_returns_the_moved_payload_without_copying_it() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (_injector, _failures, worker) =
            spawn_async_injector(Box::new(SlowInjector { calls }), None).unwrap();
        let submitter = worker.submitter().unwrap();
        let result = test_transaction();
        let insert_ptr = result.insert.as_ptr();
        let transaction = submitter.submit(result).unwrap();
        let (returned, outcome, trace_id) = transaction
            .outcome
            .recv_timeout(Duration::from_secs(2))
            .expect("the worker returns the transaction payload with its outcome");
        assert!(outcome.is_output_acknowledged());
        assert_eq!(returned.insert.as_ptr(), insert_ptr);
        assert!(!trace_id.is_empty());
    }

    #[test]
    fn serialized_output_waits_for_backend_completion() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let backend = SlowInjector {
            calls: Arc::clone(&calls),
        };
        let (mut injector, failures, _) = spawn_async_injector(Box::new(backend), None).unwrap();
        let started = std::time::Instant::now();
        injector.replace(":a", "replacement").unwrap();
        assert!(started.elapsed() >= Duration::from_millis(70));
        injector.replace(":b", "second").unwrap();
        injector.shutdown();

        assert!(failures.try_recv().is_err());
        assert_eq!(
            *calls.lock().unwrap(),
            vec![":a->replacement", ":b->second"]
        );
    }

    #[test]
    fn a_later_stdin_generation_interrupts_the_live_output_checkpoint() {
        let monitor = crate::input_loop::StdinInputMonitor::default();
        let first_generation = monitor.next_generation();
        monitor.begin_line(first_generation);
        let entered = Arc::new(AtomicBool::new(false));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let backend = StdinCheckpointInjector {
            monitor: monitor.clone(),
            entered: Arc::clone(&entered),
            checkpoint: wayexpand_core::OutputCheckpoint::default(),
            calls: Arc::clone(&calls),
        };
        let (mut injector, _failures, _worker) =
            spawn_async_injector_with_stdin_monitor(Box::new(backend), None, Some(monitor.clone()))
                .unwrap();
        let output = thread::spawn(move || injector.replace(";trigger", "replacement"));

        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while !entered.load(Ordering::Acquire) {
            assert!(std::time::Instant::now() < deadline, "output did not start");
            thread::yield_now();
        }
        monitor.next_generation();

        let error = output
            .join()
            .expect("output worker caller panicked")
            .expect_err("new stdin input must invalidate the checkpoint");
        assert_eq!(error.kind(), InjectorErrorKind::InputInterrupted);
        assert!(calls.lock().unwrap().is_empty());
    }

    #[test]
    fn deadline_counts_every_keystroke_the_transaction_sends() {
        let mut result = ExpansionResult {
            snippet_id: String::new().into(),
            trigger: ";sig".into(),
            matched_text: ";sig".into(),
            insert: "héllo".into(),
            cursor_offset: None,
            reinsert_after: None,
            command_backed: false,
            undoable: true,
            folded_suffix_chars: 0,
            reservation: None,
        };
        // Four Backspaces and five characters (counted as scalars, not bytes).
        assert_eq!(transaction_keystrokes(&result), 9);
        // A reinserted delimiter is erased, retyped, and stepped back over.
        result.reinsert_after = Some(' ');
        result.cursor_offset = Some(3);
        assert_eq!(transaction_keystrokes(&result), 5 + 6 + 4);
        // A zero offset with a delimiter still moves back over the delimiter.
        result.cursor_offset = Some(0);
        assert_eq!(transaction_keystrokes(&result), 5 + 6 + 1);
        // Unless the delimiter joins the character before the cursor.
        result.reinsert_after = Some('\u{301}');
        assert_eq!(transaction_keystrokes(&result), 5 + 6);
    }

    /// A backend that shows progress is waited for while it does, given up
    /// on soon after it stops, and never waited for past the cap; the length
    /// of the text plays no part.
    #[test]
    fn a_progressing_backend_is_waited_for_until_it_stalls() {
        let capabilities = InjectorCapabilities {
            checkpoints_show_progress: true,
            ..InjectorCapabilities::default()
        };
        let clock = Arc::new(ProgressClock::new());
        let start = clock.epoch + Duration::from_secs(1_000);
        let after = |seconds| start + Duration::from_secs(seconds);
        let deadline = CompletionDeadline::new(&capabilities, 100_000, &clock, start);
        // Progress from before this operation does not count for or against.
        assert_eq!(deadline.remaining(start), OUTPUT_COMPLETION_BASE);
        assert!(deadline.remaining(after(5)).is_zero());
        for second in 1..=100 {
            clock.note(after(second));
            assert_eq!(deadline.remaining(after(second)), OUTPUT_COMPLETION_BASE);
        }
        assert!(deadline.remaining(after(105)).is_zero());
        clock.note(after(119));
        assert_eq!(deadline.remaining(after(119)), Duration::from_secs(1));
        assert!(deadline.remaining(after(120)).is_zero());
        // Checkpoints of any other backend prove nothing.
        let fixed =
            CompletionDeadline::new(&InjectorCapabilities::default(), 10, &clock, after(119));
        clock.note(after(123));
        assert!(fixed.remaining(after(124)).is_zero());
    }

    #[test]
    fn completion_deadline_allows_paced_typing_time() {
        let unpaced = InjectorCapabilities::default();
        assert_eq!(
            completion_deadline(&unpaced, 10_000),
            OUTPUT_COMPLETION_BASE
        );

        let paced = InjectorCapabilities {
            expected_throughput_chars_per_sec: Some(83),
            ..InjectorCapabilities::default()
        };
        // Use a longer configured value to exercise the paced-output deadline path.
        let deadline = completion_deadline(&paced, 250);
        assert!(deadline >= OUTPUT_COMPLETION_BASE + Duration::from_secs(6));
        assert!(deadline <= OUTPUT_COMPLETION_BASE + Duration::from_secs(7));

        let zero_rate = InjectorCapabilities {
            expected_throughput_chars_per_sec: Some(0),
            ..InjectorCapabilities::default()
        };
        assert_eq!(completion_deadline(&zero_rate, 250), OUTPUT_COMPLETION_BASE);
    }

    #[test]
    fn backend_failure_is_returned_to_the_transaction_caller() {
        let (mut injector, failures, _) =
            spawn_async_injector(Box::new(FailingInjector), None).unwrap();
        let error = injector
            .replace(":a", "replacement")
            .expect_err("backend failure must not be reported as queue admission success");
        assert_eq!(error.message, "simulated backend failure");

        let failure = failures
            .recv_timeout(Duration::from_secs(1))
            .expect("worker failure should be reported");
        assert_eq!(failure.message, "simulated backend failure");
        assert!(failure.retryable);
    }

    #[test]
    fn shutdown_does_not_join_a_worker_stuck_in_backend_teardown() {
        let started = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let (injector, _, worker_state) = spawn_async_injector(
            Box::new(BlockingShutdownInjector {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
            }),
            None,
        )
        .unwrap();

        let started_at = std::time::Instant::now();
        injector.shutdown();
        assert!(
            started_at.elapsed() < Duration::from_secs(1),
            "shutdown must not wait for backend teardown"
        );

        for _ in 0..100 {
            if started.load(Ordering::Acquire) {
                break;
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert!(started.load(Ordering::Acquire));
        assert!(worker_state.is_running());

        release.store(true, Ordering::Release);
        for _ in 0..100 {
            if !worker_state.is_running() {
                return;
            }
            thread::sleep(Duration::from_millis(1));
        }
        panic!("worker did not report termination after backend teardown");
    }

    #[test]
    fn timed_out_backend_shutdown_remains_counted_and_is_reaped_after_ack() {
        reap_finished_shutdown_workers();
        for _ in 0..8 {
            let release = Arc::new(AtomicBool::new(false));
            let release_on_drop = Arc::clone(&release);
            let (started_sender, started_receiver) = std::sync::mpsc::sync_channel(1);
            let (returned_sender, returned_receiver) = std::sync::mpsc::sync_channel(1);
            let release_worker = Arc::clone(&release);
            let shutdown = thread::spawn(move || {
                shutdown_with_deadline(
                    "shutdown-tracker-test",
                    Duration::from_millis(5),
                    move || {
                        let _ = started_sender.send(thread::current().id());
                        while !release_worker.load(Ordering::Acquire) {
                            thread::sleep(Duration::from_millis(1));
                        }
                    },
                );
                let _ = returned_sender.send(());
            });
            // Release and join even if any assertion below fails. The shutdown
            // callback is deliberately blocked so this guard is also the only
            // path that can let its worker terminate.
            let mut cleanup = ShutdownTestCleanup {
                release: release_on_drop,
                shutdown: Some(shutdown),
            };
            returned_receiver
                .recv_timeout(Duration::from_secs(5))
                .expect("shutdown should return at its deadline while teardown is blocked");
            // The worker may be scheduled after the five-millisecond deadline.
            // Wait for an explicit startup signal instead of assuming it ran
            // before the deadline expired.
            let worker_id = started_receiver
                .recv_timeout(Duration::from_secs(5))
                .expect("shutdown worker should eventually begin teardown");
            assert!(
                shutdown_worker_handles()
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .iter()
                    .any(|worker| worker.thread().id() == worker_id),
                "timed-out worker must remain tracked until it exits"
            );
            cleanup.release_and_join();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                reap_finished_shutdown_workers();
                if !shutdown_worker_handles()
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .iter()
                    .any(|worker| worker.thread().id() == worker_id)
                {
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }
            assert!(
                !shutdown_worker_handles()
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .iter()
                    .any(|worker| worker.thread().id() == worker_id),
                "completed shutdown worker should be reaped"
            );
        }
    }

    struct ShutdownTestCleanup {
        release: Arc<AtomicBool>,
        shutdown: Option<thread::JoinHandle<()>>,
    }

    impl ShutdownTestCleanup {
        fn release_and_join(&mut self) {
            self.release.store(true, Ordering::Release);
            if let Some(shutdown) = self.shutdown.take() {
                shutdown.join().expect("shutdown call thread should exit");
            }
        }
    }

    impl Drop for ShutdownTestCleanup {
        fn drop(&mut self) {
            self.release.store(true, Ordering::Release);
            if let Some(shutdown) = self.shutdown.take() {
                // Destructors can run during assertion unwinding. A failed
                // worker join must not trigger a second panic and abort the
                // entire test process.
                let _ = shutdown.join();
            }
        }
    }
}

#[cfg(all(test, feature = "loom-tests"))]
mod loom_models {
    use loom::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use loom::sync::Arc;
    use loom::thread;

    use super::output_reconnect_allowed;
    use crate::pending_output::{output_continuation, OutputContinuation, OutputOrigin};

    /// Model cancellation racing with a paced injector's checkpoint/send
    /// boundary. One already-authorized event may finish after cancellation;
    /// the next checkpoint must stop the stream. The reactor's production
    /// integrity gate must then quarantine the transaction regardless of
    /// whether the worker had completed some or all output.
    #[test]
    fn physical_input_race_bounds_in_flight_output_and_forbids_continuation() {
        loom::model(|| {
            let cancelled = Arc::new(AtomicBool::new(false));
            let emitted = Arc::new(AtomicUsize::new(0));
            let emitted_after_cancel = Arc::new(AtomicUsize::new(0));
            let physical_input_seen = Arc::new(AtomicBool::new(false));
            let worker_cancelled = Arc::clone(&cancelled);
            let worker_emitted = Arc::clone(&emitted);
            let worker_emitted_after_cancel = Arc::clone(&emitted_after_cancel);
            let total_events = 3;

            let worker = thread::spawn(move || {
                for _ in 0..total_events {
                    if worker_cancelled.load(Ordering::Acquire) {
                        return;
                    }
                    // This yield models the backend work between its
                    // cancellation checkpoint and sending one key event.
                    thread::yield_now();
                    worker_emitted.fetch_add(1, Ordering::Release);
                    if worker_cancelled.load(Ordering::Acquire) {
                        worker_emitted_after_cancel.fetch_add(1, Ordering::Release);
                    }
                }
            });

            let input_cancelled = Arc::clone(&cancelled);
            let input_seen = Arc::clone(&physical_input_seen);
            let input = thread::spawn(move || {
                thread::yield_now();
                input_seen.store(true, Ordering::Release);
                input_cancelled.store(true, Ordering::Release);
            });

            worker.join().expect("modeled output worker panicked");
            input.join().expect("modeled input monitor panicked");

            let final_count = emitted.load(Ordering::Acquire);
            let late_count = emitted_after_cancel.load(Ordering::Acquire);
            assert!(
                late_count <= 1,
                "only one already-authorized output event may follow cancellation"
            );
            let input_seen = physical_input_seen.load(Ordering::Acquire);
            let mut integrity = crate::pending_output::OutputIntegrityGate::default();
            if input_seen {
                integrity.interrupt_for_physical_input();
            }
            let outcome_uncertain = final_count != total_events || late_count != 0;
            let quarantine = integrity.resolve(outcome_uncertain);
            assert_eq!(quarantine, input_seen || outcome_uncertain);
            let continuation = output_continuation(
                OutputOrigin::Typed,
                quarantine,
                final_count == total_events && late_count == 0,
            );
            assert!(
                !input_seen || continuation == OutputContinuation::Quarantine,
                "observed physical input must prevent continuation even if all output was emitted"
            );
            if input_seen || outcome_uncertain {
                assert_eq!(continuation, OutputContinuation::Quarantine);
            } else {
                assert_eq!(continuation, OutputContinuation::AdvanceBatch);
            }
        });
    }

    /// A timed-out backend teardown stays part of the retiring set until its
    /// worker acknowledges exit. Reconnect is permitted only after the old
    /// backend operation is no longer active, so old and new output routes
    /// cannot operate on the same compositor session concurrently.
    #[test]
    fn retired_backend_blocks_reconnect_until_shutdown_acknowledgement() {
        loom::model(|| {
            let running = Arc::new(AtomicBool::new(true));
            let operation_active = Arc::new(AtomicBool::new(true));
            let retired = Arc::new(AtomicBool::new(false));
            let release_shutdown = Arc::new(AtomicBool::new(false));
            let reconnect_started = Arc::new(AtomicBool::new(false));
            let overlap = Arc::new(AtomicBool::new(false));

            let worker_running = Arc::clone(&running);
            let worker_active = Arc::clone(&operation_active);
            let worker_retired = Arc::clone(&retired);
            let worker_release = Arc::clone(&release_shutdown);
            let worker = thread::spawn(move || {
                while !worker_retired.load(Ordering::Acquire) {
                    thread::yield_now();
                }
                while !worker_release.load(Ordering::Acquire) {
                    thread::yield_now();
                }
                worker_active.store(false, Ordering::Release);
                worker_running.store(false, Ordering::Release);
            });

            let reactor_running = Arc::clone(&running);
            let reactor_active = Arc::clone(&operation_active);
            let reactor_retired = Arc::clone(&retired);
            let reactor_release = Arc::clone(&release_shutdown);
            let reactor_reconnect = Arc::clone(&reconnect_started);
            let reactor_overlap = Arc::clone(&overlap);
            let reactor = thread::spawn(move || {
                reactor_retired.store(true, Ordering::Release);
                // This is the bounded wait expiring: retain the worker and
                // defer reconnection while it is still in backend teardown.
                if !output_reconnect_allowed([reactor_running.load(Ordering::Acquire)]) {
                    assert!(reactor_active.load(Ordering::Acquire));
                    assert!(!reactor_reconnect.load(Ordering::Acquire));
                }
                reactor_release.store(true, Ordering::Release);
                while reactor_running.load(Ordering::Acquire) {
                    thread::yield_now();
                }
                assert!(output_reconnect_allowed([
                    reactor_running.load(Ordering::Acquire)
                ]));
                reactor_reconnect.store(true, Ordering::Release);
                if reactor_active.load(Ordering::Acquire) {
                    reactor_overlap.store(true, Ordering::Release);
                }
            });

            worker.join().expect("shutdown worker panicked");
            reactor.join().expect("reactor panicked");
            assert!(reconnect_started.load(Ordering::Acquire));
            assert!(!operation_active.load(Ordering::Acquire));
            assert!(!overlap.load(Ordering::Acquire));
        });
    }
}
