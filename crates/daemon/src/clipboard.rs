//! `{{clipboard}}` support for the daemon.
//!
//! Reads the clipboard natively over `ext-data-control-v1` where the
//! compositor offers it (see [`data_control`]), and otherwise with `wl-paste`
//! (wl-clipboard) through the same
//! bounded, shell-free command runner used for command-backed snippets: fixed
//! arguments, a minimal environment that passes only the Wayland session
//! variables, a short timeout, and the usual output cap. The clipboard is read
//! only for a snippet that uses the variable, and only when the user enabled
//! it (`settings.allow_clipboard`) and policy allows it. Contents are never
//! logged or cached.
//!
//! To keep `wl-paste` off the keystroke path, the engine may ask for a read a
//! little early, once the typed text can only become a `{{clipboard}}`
//! trigger. That value is held for at most [`PREFETCH_MAX_AGE`], handed to
//! the very next render, and then dropped; nothing monitors the clipboard.

use std::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use zeroize::Zeroize;

use wayexpand_core::{
    run_command, ClipboardPrefetch, ClipboardReader, CommandConfig, CommandEnvironment,
};

mod data_control;

/// How long the clipboard may take to save the current selection and offer
/// the snippet before preparation is reported as uncertain.
const PASTE_PREPARE_TIMEOUT: Duration = Duration::from_secs(1);
/// How long we wait for a complete text transfer after pressing the paste key.
const PASTE_REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

/// Outcome of delivering text through the clipboard.
#[derive(Debug)]
pub(crate) enum PasteOutcome {
    /// A clipboard reader received the full payload after paste dispatch.
    /// Wayland does not identify that reader as the intended application.
    TransferObserved(data_control::TransferTiming),
    /// A complete read occurred during the output/ordering window, so the
    /// reader cannot be identified as the target application.
    TransferUnattributed,
    /// Paste mode could not start before the paste key. No clipboard
    /// mutation remains active, so the text may be typed instead.
    Unavailable(&'static str),
    /// The trigger was erased and successfully restored after clipboard
    /// ownership changed. The caller must stop rather than erase a second
    /// time or type into an uncertain destination.
    TriggerRestored(&'static str),
    /// No completed text transfer was observed after the paste key. The
    /// intended application may or may not have received the text.
    NotRequested,
    /// A reader started consuming the snippet but its pipe transfer did not
    /// complete. The trigger may already be erased, so this cannot fall back
    /// to typing or be retried automatically.
    TransferUncertain(data_control::ClipboardTransfer),
    /// Clipboard mutation was attempted, but ownership or restoration could
    /// not be confirmed. Do not fall back to a route that assumes the
    /// clipboard remained unchanged.
    ClipboardUncertain(&'static str),
}

pub(crate) fn mark_paste_dispatching(phase: &AtomicU8) {
    phase.store(
        data_control::PasteDispatchPhase::Dispatching as u8,
        Ordering::Release,
    );
}

static DISPATCH_WINDOW_TRANSFERS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn note_dispatch_window_transfer() {
    DISPATCH_WINDOW_TRANSFERS.fetch_add(1, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PasteAction {
    Prepare,
    RestoreTrigger,
    Dispatch,
}

pub(crate) fn dispatch_window_transfers_total() -> u64 {
    DISPATCH_WINDOW_TRANSFERS.load(Ordering::Relaxed)
}

#[cfg(test)]
thread_local! {
    /// While `Some`, [`paste_text`] on this thread counts the call and reports
    /// that paste is unavailable, without connecting to any compositor (a
    /// unit test must never touch the session clipboard).
    pub(crate) static UNAVAILABLE_PASTES_FOR_TEST: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

/// Put `text` on the clipboard, call `press_paste` to send the paste key
/// once it is offered, and wait for a complete text transfer to a clipboard
/// reader. This cannot prove that the intended application inserted it.
/// The previous clipboard text is restored on a best-effort basis by a
/// background thread, which keeps serving it until another client takes the
/// clipboard. Wayland provides no atomic ownership-conditional restoration.
/// Never logs or retains the text.
pub(crate) fn paste_text<E>(
    text: &str,
    html: Option<&str>,
    allow_clipboard_loss: bool,
    selection: wayexpand_core::PasteSelection,
    mut paste_action: impl FnMut(PasteAction, &AtomicU8) -> Result<(), E>,
) -> Result<PasteOutcome, E> {
    #[cfg(test)]
    if let Some(calls) = UNAVAILABLE_PASTES_FOR_TEST.with(std::cell::Cell::get) {
        UNAVAILABLE_PASTES_FOR_TEST.with(|cell| cell.set(Some(calls + 1)));
        return Ok(PasteOutcome::Unavailable("test: no data control"));
    }
    // A session that has not restored the clipboard yet still offers its
    // snippet. Starting another now would save that snippet as the
    // "previous" clipboard and put it back afterwards.
    let mut previous = PASTE_SESSION
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(pending) = previous.take() {
        match settle_previous_session(pending, &mut previous, Instant::now() + PASTE_RESTORE_WAIT) {
            RestoreOutcome::Restored | RestoreOutcome::OwnershipChanged => {}
            RestoreOutcome::StillPending => {
                return Ok(pending_restore_paste_outcome());
            }
            RestoreOutcome::PermanentlyFailed | RestoreOutcome::Disconnected => {
                // Do not retain an unrecoverable receiver and do not start a
                // new mutation in the same request. A later request will
                // perform a fresh clipboard read before replacing anything.
                return Ok(PasteOutcome::ClipboardUncertain(
                    "the previous paste session ended without confirming clipboard restoration; inspect the clipboard and try again",
                ));
            }
        }
    }
    let (events_sender, events) = mpsc::channel();
    let (commands, command_receiver) = mpsc::channel();
    let paste_dispatch_phase = Arc::new(AtomicU8::new(
        data_control::PasteDispatchPhase::BeforeDispatch as u8,
    ));
    let worker_paste_dispatch_phase = Arc::clone(&paste_dispatch_phase);
    let owned = zeroize::Zeroizing::new(text.to_owned());
    let owned_html = html.map(|html| zeroize::Zeroizing::new(html.to_owned()));
    let prepare_deadline = Instant::now() + PASTE_PREPARE_TIMEOUT;
    let prepare_event_deadline =
        Instant::now() + PASTE_PREPARE_TIMEOUT + Duration::from_millis(250);
    let spawned = std::thread::Builder::new()
        .name("wayexpand-paste".into())
        .spawn(move || {
            data_control::paste_session(
                data_control::PasteOffer {
                    text: owned,
                    html: owned_html,
                },
                events_sender,
                command_receiver,
                worker_paste_dispatch_phase,
                prepare_deadline,
                allow_clipboard_loss,
                selection,
            )
        });
    if spawned.is_err() {
        return Ok(PasteOutcome::Unavailable(
            "cannot start the clipboard thread",
        ));
    }
    let mut mutation_started = false;
    let mut restoration_terminal = false;
    loop {
        let received =
            events.recv_timeout(prepare_event_deadline.saturating_duration_since(Instant::now()));
        if let Ok(event) = &received {
            restoration_terminal |= restoration_event_is_terminal(event);
        }
        match received {
            Ok(data_control::PasteEvent::MutationStarted) => mutation_started = true,
            Ok(data_control::PasteEvent::Ready) => break,
            Ok(data_control::PasteEvent::Unavailable(reason)) if !mutation_started => {
                return Ok(PasteOutcome::Unavailable(reason));
            }
            Ok(data_control::PasteEvent::OwnershipChanged) => {
                return Ok(PasteOutcome::Unavailable(
                    "another client took the clipboard during preparation",
                ));
            }
            Ok(data_control::PasteEvent::ClipboardUncertain(reason)) => {
                if !restoration_terminal {
                    *previous = Some(events);
                }
                return Ok(PasteOutcome::ClipboardUncertain(reason));
            }
            Ok(data_control::PasteEvent::DeviceFinished) => {
                return Ok(PasteOutcome::ClipboardUncertain(
                    "the compositor finished the clipboard data device during preparation; inspect the clipboard before retrying",
                ));
            }
            Ok(data_control::PasteEvent::RestoreFailed) => {
                return Ok(PasteOutcome::ClipboardUncertain(
                    "the previous clipboard selection could not be restored",
                ));
            }
            Ok(data_control::PasteEvent::Restored) => {
                // Restoration can complete before the temporary offer ever
                // reaches Ready (for example after uncertain ownership).
                // This is terminal for this receiver; retaining it would make
                // the next paste wait for an acknowledgment already consumed.
                return Ok(PasteOutcome::Unavailable(
                    "the original clipboard was restored before the snippet was offered",
                ));
            }
            Ok(data_control::PasteEvent::Unavailable(_))
            | Ok(
                data_control::PasteEvent::Served(_)
                | data_control::PasteEvent::DispatchWindowTransfer
                | data_control::PasteEvent::TransferFailed(_)
                | data_control::PasteEvent::DispatchUncertain,
            )
            | Ok(data_control::PasteEvent::ReadyConfirmed)
            | Err(_) => {
                let _ = commands.send(data_control::PasteCommand::Abort);
                if !restoration_terminal {
                    *previous = Some(events);
                }
                return Ok(preparation_timeout_outcome(mutation_started));
            }
        }
    }
    if commands
        .send(data_control::PasteCommand::ConfirmReady)
        .is_err()
    {
        *previous = Some(events);
        return Ok(PasteOutcome::ClipboardUncertain(
            "the clipboard worker disconnected before ownership could be reconfirmed",
        ));
    }
    let ownership_check_deadline = Instant::now() + data_control::OWNERSHIP_CHECK_TIMEOUT;
    match events.recv_timeout(ownership_check_deadline.saturating_duration_since(Instant::now())) {
        Ok(data_control::PasteEvent::ReadyConfirmed) => {}
        Ok(data_control::PasteEvent::OwnershipChanged) => {
            return Ok(PasteOutcome::Unavailable(
                    "another clipboard owner replaced the temporary selection before the paste shortcut",
                ));
        }
        Ok(data_control::PasteEvent::ClipboardUncertain(reason)) => {
            if !restoration_terminal {
                *previous = Some(events);
            }
            return Ok(PasteOutcome::ClipboardUncertain(reason));
        }
        Ok(data_control::PasteEvent::DeviceFinished) => {
            return Ok(PasteOutcome::ClipboardUncertain(
                    "the compositor finished the clipboard data device before the paste shortcut; inspect the clipboard before retrying",
                ));
        }
        Ok(data_control::PasteEvent::RestoreFailed) => {
            return Ok(PasteOutcome::ClipboardUncertain(
                "the previous clipboard selection could not be restored before the paste shortcut",
            ));
        }
        Ok(data_control::PasteEvent::Restored) => {
            return Ok(PasteOutcome::Unavailable(
                "the original clipboard was restored before the paste shortcut",
            ));
        }
        Ok(data_control::PasteEvent::MutationStarted)
        | Ok(data_control::PasteEvent::Ready)
        | Ok(data_control::PasteEvent::Served(_))
        | Ok(data_control::PasteEvent::DispatchWindowTransfer)
        | Ok(data_control::PasteEvent::TransferFailed(_))
        | Ok(data_control::PasteEvent::DispatchUncertain)
        | Ok(data_control::PasteEvent::Unavailable(_)) => {
            let _ = commands.send(data_control::PasteCommand::Abort);
            if !restoration_terminal {
                *previous = Some(events);
            }
            return Ok(preparation_timeout_outcome(true));
        }
        Err(_) => {
            let _ = commands.send(data_control::PasteCommand::Abort);
            if !restoration_terminal {
                *previous = Some(events);
            }
            return Ok(preparation_timeout_outcome(true));
        }
    }

    // Keep the first ownership check before trigger erasure so a stale offer
    // cannot erase the trigger. Erasure itself can take long enough for a
    // clipboard manager or another client to replace the offer, so check a
    // second time immediately before dispatch as well.
    if let Err(error) = paste_action(PasteAction::Prepare, &paste_dispatch_phase) {
        let _ = commands.send(data_control::PasteCommand::Abort);
        *previous = Some(events);
        return Err(error);
    }
    if commands
        .send(data_control::PasteCommand::ConfirmReady)
        .is_err()
    {
        let _ = commands.send(data_control::PasteCommand::Abort);
        *previous = Some(events);
        paste_action(PasteAction::RestoreTrigger, &paste_dispatch_phase)?;
        return Ok(PasteOutcome::ClipboardUncertain(
            "clipboard ownership could not be checked after trigger erasure; the trigger was restored",
        ));
    }
    let final_check_deadline = Instant::now() + data_control::OWNERSHIP_CHECK_TIMEOUT;
    let final_check =
        events.recv_timeout(final_check_deadline.saturating_duration_since(Instant::now()));
    if let Ok(event) = &final_check {
        restoration_terminal |= restoration_event_is_terminal(event);
    }
    match final_check {
        Ok(data_control::PasteEvent::ReadyConfirmed) => {}
        Ok(data_control::PasteEvent::OwnershipChanged) => {
            paste_action(PasteAction::RestoreTrigger, &paste_dispatch_phase)?;
            // The trigger has been erased and then restored. Returning
            // Unavailable would invite the caller to run the direct-output
            // fallback, which could erase it a second time or overwrite an
            // uncertain destination. Treat this as a completed, non-retryable
            // transaction boundary instead.
            return Ok(PasteOutcome::TriggerRestored(
                "clipboard selection changed after trigger erasure; the trigger was restored and no replacement fallback was attempted",
            ));
        }
        Ok(data_control::PasteEvent::ClipboardUncertain(reason)) => {
            paste_action(PasteAction::RestoreTrigger, &paste_dispatch_phase)?;
            if !restoration_terminal {
                *previous = Some(events);
            }
            return Ok(PasteOutcome::ClipboardUncertain(reason));
        }
        Ok(data_control::PasteEvent::DeviceFinished)
        | Ok(data_control::PasteEvent::RestoreFailed)
        | Ok(data_control::PasteEvent::Restored) => {
            paste_action(PasteAction::RestoreTrigger, &paste_dispatch_phase)?;
            return Ok(PasteOutcome::ClipboardUncertain(
                "clipboard session ended after trigger erasure; the trigger was restored",
            ));
        }
        Ok(data_control::PasteEvent::MutationStarted)
        | Ok(data_control::PasteEvent::Ready)
        | Ok(data_control::PasteEvent::Served(_))
        | Ok(data_control::PasteEvent::DispatchWindowTransfer)
        | Ok(data_control::PasteEvent::TransferFailed(_))
        | Ok(data_control::PasteEvent::DispatchUncertain)
        | Ok(data_control::PasteEvent::Unavailable(_))
        | Err(_) => {
            let _ = commands.send(data_control::PasteCommand::Abort);
            paste_action(PasteAction::RestoreTrigger, &paste_dispatch_phase)?;
            if !restoration_terminal {
                *previous = Some(events);
            }
            return Ok(preparation_timeout_outcome(true));
        }
    }

    // This callback now does only the final safety checkpoint and paste key;
    // it is called immediately after the compositor ownership confirmation.
    if let Err(error) = paste_action(PasteAction::Dispatch, &paste_dispatch_phase) {
        let _ = commands.send(data_control::PasteCommand::Abort);
        *previous = Some(events);
        return Err(error);
    }
    // Requests occurring during injection, and requests delivered while the
    // compositor ordering barrier is in flight, cannot be attributed safely.
    paste_dispatch_phase.store(
        data_control::PasteDispatchPhase::Settling as u8,
        Ordering::Release,
    );
    if commands
        .send(data_control::PasteCommand::PasteDispatched)
        .is_err()
    {
        *previous = Some(events);
        return Ok(PasteOutcome::NotRequested);
    }
    let received = events.recv_timeout(PASTE_REQUEST_TIMEOUT);
    let restoration_terminal = received.as_ref().is_ok_and(restoration_event_is_terminal);
    let outcome = match received {
        Ok(data_control::PasteEvent::Served(timing)) => PasteOutcome::TransferObserved(timing),
        Ok(data_control::PasteEvent::DispatchWindowTransfer) => {
            PasteOutcome::TransferUnattributed
        }
        Ok(data_control::PasteEvent::TransferFailed(transfer)) => {
            PasteOutcome::TransferUncertain(transfer)
        }
        Ok(data_control::PasteEvent::DispatchUncertain) => PasteOutcome::ClipboardUncertain(
            "clipboard data was requested during the paste-dispatch ordering window; inspect the target before retrying",
        ),
        Ok(data_control::PasteEvent::DeviceFinished) => {
            PasteOutcome::ClipboardUncertain(
                "the compositor finished the clipboard data device during paste; inspect the clipboard and target before retrying",
            )
        }
        Ok(data_control::PasteEvent::ClipboardUncertain(reason)) => {
            PasteOutcome::ClipboardUncertain(reason)
        }
        Ok(data_control::PasteEvent::RestoreFailed) => PasteOutcome::ClipboardUncertain(
            "the previous clipboard selection could not be restored",
        ),
        Ok(data_control::PasteEvent::OwnershipChanged) => PasteOutcome::ClipboardUncertain(
            "another client took clipboard ownership during paste; inspect the clipboard and target before retrying",
        ),
        Ok(data_control::PasteEvent::Restored) => PasteOutcome::NotRequested,
        _ => {
            let _ = commands.send(data_control::PasteCommand::Abort);
            PasteOutcome::NotRequested
        }
    };
    if !restoration_terminal {
        *previous = Some(events);
    }
    Ok(outcome)
}

fn pending_restore_paste_outcome() -> PasteOutcome {
    PasteOutcome::ClipboardUncertain(
        "a previous clipboard transaction is still active; inspect the clipboard before retrying",
    )
}

fn preparation_timeout_outcome(mutation_started: bool) -> PasteOutcome {
    PasteOutcome::ClipboardUncertain(if mutation_started {
        "clipboard preparation timed out after selection mutation began; inspect the clipboard before retrying"
    } else {
        "clipboard preparation timed out before the worker confirmed whether the selection changed; inspect the clipboard before retrying"
    })
}

/// Whether a user-requested copy can work in this session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopySupport {
    Available,
    /// Not now (the compositor did not answer, the display could not be
    /// reached), but it may work later: asked again next time.
    TemporarilyUnavailable(&'static str),
    /// Never in this session: there is no Wayland display, or the
    /// compositor does not offer `ext-data-control-v1` (GNOME's Mutter).
    Unsupported(&'static str),
}

impl CopySupport {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::TemporarilyUnavailable(_) => "temporarily-unavailable",
            Self::Unsupported(_) => "unsupported",
        }
    }

    pub(crate) fn reason(self) -> Option<&'static str> {
        match self {
            Self::Available => None,
            Self::TemporarilyUnavailable(reason) | Self::Unsupported(reason) => Some(reason),
        }
    }

    fn from_probe(result: Result<(), &'static str>) -> Self {
        match result {
            Ok(()) => Self::Available,
            Err(reason @ (data_control::NO_DATA_CONTROL | data_control::NO_WAYLAND_DISPLAY)) => {
                Self::Unsupported(reason)
            }
            Err(reason) => Self::TemporarilyUnavailable(reason),
        }
    }
}

/// Probe whether a copy can work. A definite answer (available, or
/// unsupported) is kept for the life of the process, because the compositor
/// cannot gain or lose the protocol later; a temporary failure is asked
/// again next time. Blocks for up to half a second when it probes: never
/// call it on the output path.
pub(crate) fn copy_support() -> CopySupport {
    static KNOWN: std::sync::OnceLock<CopySupport> = std::sync::OnceLock::new();
    if cfg!(test) {
        // Unit tests must not depend on the developer's desktop.
        return CopySupport::Available;
    }
    if let Some(known) = KNOWN.get() {
        return *known;
    }
    let support = CopySupport::from_probe(data_control::probe_copy_support(
        Instant::now() + Duration::from_millis(500),
    ));
    match support {
        CopySupport::TemporarilyUnavailable(_) => support,
        _ => *KNOWN.get_or_init(|| support),
    }
}

/// The cancellation handle of one copy. It is made before the copy is
/// dispatched, so whoever holds it can stop the copy at any point: while it
/// is queued, before the session offers the text, or while the text is
/// offered. Cancelling never goes through the copy supervisor, so it
/// cannot wait behind it.
#[derive(Clone)]
pub(crate) struct CopyTicket(Arc<TicketInner>);

struct TicketInner {
    cancellation: CopyCancellation,
    /// Set when the request is gone: dropped from the queue, or its session
    /// exited. After that the text is no longer offered by WayExpand.
    done: Mutex<bool>,
    finished: std::sync::Condvar,
}

impl CopyTicket {
    pub(crate) fn new() -> std::io::Result<Self> {
        Ok(Self(Arc::new(TicketInner {
            cancellation: CopyCancellation::new()?,
            done: Mutex::new(false),
            finished: std::sync::Condvar::new(),
        })))
    }

    fn finish(&self) {
        *self.0.done.lock().unwrap_or_else(|p| p.into_inner()) = true;
        self.0.finished.notify_all();
    }

    /// Whether the request is gone: no session offers its text any more.
    pub(crate) fn is_done(&self) -> bool {
        *self.0.done.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Whether the session offered the text on the clipboard at some point.
    /// Withdrawing stops WayExpand offering it, but a clipboard manager may
    /// already have taken a copy of its own, which WayExpand cannot erase.
    pub(crate) fn was_offered(&self) -> bool {
        self.0.cancellation.was_offered()
    }
}

impl PartialEq for CopyTicket {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for CopyTicket {}

impl std::fmt::Debug for CopyTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CopyTicket")
            .field("cancelled", &self.0.cancellation.is_cancelled())
            .field("done", &self.is_done())
            .finish()
    }
}

/// Marks a ticket done when the request carrying it is dropped, however
/// that happens.
struct TicketDone(CopyTicket);

impl Drop for TicketDone {
    fn drop(&mut self) {
        self.0.finish();
    }
}

#[cfg(test)]
impl CopyTicket {
    /// A ticket whose request is already gone, as after a session exited.
    pub(crate) fn finished_for_test() -> Self {
        let ticket = Self::new().unwrap();
        ticket.finish();
        ticket
    }

    pub(crate) fn is_cancelled_for_test(&self) -> bool {
        self.0.cancellation.is_cancelled()
    }

    /// End the request, as its session exiting does.
    pub(crate) fn finish_for_test(&self) {
        self.finish();
    }

    /// Offer the text, as a session publishing its selection does.
    pub(crate) fn offer_for_test(&self) {
        assert!(self.0.cancellation.publish(|| true));
    }

    /// Start publishing on another thread and stall mid-submission until
    /// the returned sender is used (or dropped); joins to the publish
    /// result.
    pub(crate) fn stalled_offer_for_test(
        &self,
    ) -> (mpsc::Sender<()>, std::thread::JoinHandle<bool>) {
        let cancellation = self.0.cancellation.clone();
        let (entered, submitting) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            cancellation.publish(|| {
                entered.send(()).unwrap();
                let _ = held.recv();
                true
            })
        });
        submitting.recv().unwrap();
        (release, worker)
    }
}

#[cfg(test)]
impl TicketDone {
    fn for_test() -> Self {
        Self(CopyTicket::new().unwrap())
    }
}

/// What [`withdraw_copy`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Withdrawal {
    /// The copy was stopped: it is no longer queued or offered by WayExpand.
    Cancelled,
    /// The copy had already ended (failed, replaced, or another client took
    /// the clipboard).
    NotRunning,
    /// It is marked cancelled, and will not be offered after this, but its
    /// session did not confirm exiting within the wait.
    Unconfirmed,
}

/// Put `text` on the clipboard because the user asked to copy it, and keep
/// offering it on a background thread until another client takes the
/// clipboard. Never logs the text. `ticket` (see [`CopyTicket::new`])
/// stops it; one cancelled before this call stops it before it starts.
pub(crate) fn copy_text(
    text: zeroize::Zeroizing<String>,
    ticket: CopyTicket,
) -> CopyResultReceiver {
    let (result, receiver) = mpsc::sync_channel(1);
    let request = CopyRequest {
        ticket: TicketDone(ticket),
        text,
        result,
    };
    let mut service = COPY_SERVICE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Err((request, reason)) =
        enqueue_copy_at(&mut service, request, Instant::now(), spawn_copy_supervisor)
    {
        request.report(if reason == "clipboard copy service is busy" {
            CopyResult::Rejected(reason)
        } else {
            CopyResult::Failed(reason)
        });
        tracing::warn!(reason, "clipboard copy request was dropped");
    }
    receiver
}

/// Stop a copy and wait, at most `wait` in all, for confirmation that it is
/// gone. Cancelling takes effect at once and never blocks: it sets the
/// ticket's flag and wakes its session directly. A queued request is then
/// dropped when the supervisor reaches it, and a session checks the flag
/// immediately before offering the text.
pub(crate) fn withdraw_copy(ticket: &CopyTicket, wait: Duration) -> Withdrawal {
    let deadline = Instant::now() + wait;
    if ticket.is_done() {
        return Withdrawal::NotRunning;
    }
    ticket.0.cancellation.cancel();
    let mut done = ticket.0.done.lock().unwrap_or_else(|p| p.into_inner());
    while !*done {
        let now = Instant::now();
        if now >= deadline {
            return Withdrawal::Unconfirmed;
        }
        done = ticket
            .0
            .finished
            .wait_timeout(done, deadline - now)
            .unwrap_or_else(|p| p.into_inner())
            .0;
    }
    Withdrawal::Cancelled
}

/// Cancel a copy without waiting: one atomic operation on the ticket's
/// state and a non-blocking wake of its session, never a lock, so it is
/// safe under the recovery store's lock. [`withdraw_copy`] also waits,
/// bounded, for the session to confirm.
pub(crate) fn cancel_copy(ticket: &CopyTicket) {
    ticket.0.cancellation.cancel();
}

/// What withdrawing several copies found; see [`withdraw_all`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WithdrawalSummary {
    /// Copies stopped, confirmed.
    pub(crate) withdrawn: usize,
    /// Copies marked cancelled whose session did not confirm in time.
    pub(crate) unconfirmed: usize,
    /// Of the copies given, running or ended, how many may have offered
    /// the text on the clipboard: a clipboard manager may have kept it.
    pub(crate) offered: usize,
}

/// Withdraw every copy in `tickets`, all cancelled at once, waiting at most
/// `wait` in total for their confirmations.
pub(crate) fn withdraw_all(tickets: &[CopyTicket], wait: Duration) -> WithdrawalSummary {
    let deadline = Instant::now() + wait;
    let running: Vec<_> = tickets.iter().filter(|ticket| !ticket.is_done()).collect();
    for ticket in &running {
        ticket.0.cancellation.cancel();
    }
    let mut summary = WithdrawalSummary::default();
    for ticket in running {
        match withdraw_copy(ticket, deadline.saturating_duration_since(Instant::now())) {
            Withdrawal::Cancelled | Withdrawal::NotRunning => summary.withdrawn += 1,
            Withdrawal::Unconfirmed => summary.unconfirmed += 1,
        }
    }
    // Copies that already ended count too: what they offered may still be
    // in a clipboard manager.
    summary.offered = tickets.iter().filter(|ticket| ticket.was_offered()).count();
    summary
}

pub(crate) type CopyResultReceiver = mpsc::Receiver<CopyResult>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyResult {
    Copied,
    Superseded,
    Rejected(&'static str),
    Failed(&'static str),
}

struct CopyRequest {
    /// This request's ticket; marked done when the request is dropped.
    ticket: TicketDone,
    text: zeroize::Zeroizing<String>,
    result: SyncSender<CopyResult>,
}

impl CopyRequest {
    fn report(&self, result: CopyResult) {
        let _ = self.result.try_send(result);
    }
}
/// How far a copy got towards the clipboard. The stage and the
/// cancellation share one atomic word, so every transition is decided
/// against cancellation without a lock: cancelling never waits for the
/// clipboard session, whatever it is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum OfferStage {
    /// Nothing was sent to the compositor.
    NotOffered = 0,
    /// The selection request is being written.
    Submitting = 1,
    /// Writing it failed part-way: the compositor may have it.
    SubmissionUncertain = 2,
    /// The selection request was written to the compositor connection.
    Submitted = 3,
    /// The compositor confirmed the selection, and success was reported
    /// before any cancellation.
    Owned = 4,
}

impl OfferStage {
    fn from_bits(bits: u8) -> Self {
        match bits & STAGE_MASK {
            0 => Self::NotOffered,
            1 => Self::Submitting,
            2 => Self::SubmissionUncertain,
            3 => Self::Submitted,
            _ => Self::Owned,
        }
    }
}

const STAGE_MASK: u8 = 0x0f;
/// Set by [`CopyCancellation::cancel`]: the copy is withdrawn. Kept beside
/// the stage it was set at.
const CANCELLED: u8 = 0x80;

#[derive(Clone)]
pub(super) struct CopyCancellation {
    /// [`OfferStage`] bits, plus [`CANCELLED`].
    state: Arc<AtomicU8>,
    waker: crate::waker::Waker,
}

impl CopyCancellation {
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            state: Arc::new(AtomicU8::new(OfferStage::NotOffered as u8)),
            waker: crate::waker::Waker::new()?,
        })
    }

    /// Publish the text: `submit` sets the selection and writes it to the
    /// compositor, reporting whether the write succeeded. Returns `false`,
    /// without calling `submit`, when the copy was cancelled first. A
    /// cancellation that arrives while `submit` runs does not wait for it:
    /// it finds `Submitting` and reports the text as possibly offered.
    pub(super) fn publish(&self, submit: impl FnOnce() -> bool) -> bool {
        if self
            .state
            .compare_exchange(
                OfferStage::NotOffered as u8,
                OfferStage::Submitting as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return false;
        }
        let reached = if submit() {
            OfferStage::Submitted
        } else {
            OfferStage::SubmissionUncertain
        };
        // Keep a cancellation that arrived meanwhile.
        let _ = self
            .state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |bits| {
                Some((bits & CANCELLED) | reached as u8)
            });
        true
    }

    /// Claim confirmed ownership, the step before reporting success. Fails
    /// when the copy was cancelled (or never submitted cleanly): then no
    /// success may be reported, and a cancellation after a successful claim
    /// knows the text was on the clipboard.
    pub(super) fn claim_ownership(&self) -> bool {
        self.state
            .compare_exchange(
                OfferStage::Submitted as u8,
                OfferStage::Owned as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    pub(crate) fn stage(&self) -> OfferStage {
        OfferStage::from_bits(self.state.load(Ordering::Acquire))
    }

    /// Whether a selection request may have reached the compositor.
    fn was_offered(&self) -> bool {
        self.stage() >= OfferStage::Submitting
    }

    /// Withdraw the copy. Never blocks: it sets the flag and wakes the
    /// session. Returns the stage it was set at.
    fn cancel(&self) -> OfferStage {
        let before = self.state.fetch_or(CANCELLED, Ordering::AcqRel);
        self.waker.wake();
        OfferStage::from_bits(before)
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.state.load(Ordering::Acquire) & CANCELLED != 0
    }

    pub(super) fn fd(&self) -> Arc<std::os::fd::OwnedFd> {
        self.waker.fd()
    }
}

enum SupervisorMessage {
    Copy(CopyRequest),
    WorkerFinished(u64),
}
static COPY_SERVICE: Mutex<SupervisorState> = Mutex::new(SupervisorState::NotStarted);

enum SupervisorState {
    NotStarted,
    Running(SyncSender<SupervisorMessage>),
    RetryPending { failures: u8 },
    Failed,
}

fn spawn_copy_supervisor(
    receiver: mpsc::Receiver<SupervisorMessage>,
    events: SyncSender<SupervisorMessage>,
) -> std::io::Result<()> {
    std::thread::Builder::new()
        .name("wayexpand-copy-supervisor".into())
        .spawn(move || copy_supervisor(receiver, events))
        .map(drop)
}

fn enqueue_copy_at(
    state: &mut SupervisorState,
    request: CopyRequest,
    _now: Instant,
    spawn: impl FnOnce(
        mpsc::Receiver<SupervisorMessage>,
        SyncSender<SupervisorMessage>,
    ) -> std::io::Result<()>,
) -> Result<(), (CopyRequest, &'static str)> {
    let failures = match state {
        SupervisorState::NotStarted => 0,
        SupervisorState::Running(sender) => match sender.try_send(SupervisorMessage::Copy(request))
        {
            Ok(()) => return Ok(()),
            Err(mpsc::TrySendError::Full(SupervisorMessage::Copy(request))) => {
                return Err((request, "clipboard copy service is busy"));
            }
            Err(mpsc::TrySendError::Disconnected(SupervisorMessage::Copy(request))) => {
                // This is a new, explicit user request. Use it to start a
                // replacement supervisor immediately; never retain or replay
                // the request that belonged to the dead service.
                *state = SupervisorState::NotStarted;
                return enqueue_copy_at(state, request, _now, spawn);
            }
            Err(mpsc::TrySendError::Full(_)) | Err(mpsc::TrySendError::Disconnected(_)) => {
                unreachable!("only a copy request was sent")
            }
        },
        SupervisorState::RetryPending { failures, .. } => *failures,
        SupervisorState::Failed => {
            // A later deliberate Copy action is itself the recovery trigger.
            // Start now and enqueue only that fresh request.
            *state = SupervisorState::NotStarted;
            return enqueue_copy_at(state, request, _now, spawn);
        }
    };

    let (sender, receiver) = mpsc::sync_channel(1);
    match spawn(receiver, sender.clone()) {
        Ok(()) => {
            *state = SupervisorState::Running(sender.clone());
            match sender.try_send(SupervisorMessage::Copy(request)) {
                Ok(()) => Ok(()),
                Err(mpsc::TrySendError::Full(SupervisorMessage::Copy(request))) => {
                    Err((request, "clipboard copy service is busy"))
                }
                Err(mpsc::TrySendError::Disconnected(SupervisorMessage::Copy(request))) => {
                    *state = SupervisorState::Failed;
                    Err((request, "clipboard copy service stopped during startup"))
                }
                Err(mpsc::TrySendError::Full(_)) | Err(mpsc::TrySendError::Disconnected(_)) => {
                    unreachable!("only a copy request was sent")
                }
            }
        }
        Err(_) => {
            let failures = failures.saturating_add(1);
            *state = SupervisorState::RetryPending { failures };
            Err((
                request,
                "could not start clipboard copy service; select Copy again to retry",
            ))
        }
    }
}

struct CopySupervisorHealth;

impl Drop for CopySupervisorHealth {
    fn drop(&mut self) {
        COPY_SUPERVISOR_RUNNING.store(0, Ordering::Relaxed);
    }
}

struct CopySessionHealth;

impl Drop for CopySessionHealth {
    fn drop(&mut self) {
        COPY_SESSION_ACTIVE.store(0, Ordering::Relaxed);
    }
}

struct CopyWorkerCompletion {
    id: u64,
    events: SyncSender<SupervisorMessage>,
}

impl Drop for CopyWorkerCompletion {
    fn drop(&mut self) {
        let _ = self.events.send(SupervisorMessage::WorkerFinished(self.id));
    }
}

fn copy_supervisor(
    receiver: mpsc::Receiver<SupervisorMessage>,
    events: SyncSender<SupervisorMessage>,
) {
    COPY_SUPERVISOR_RUNNING.store(1, Ordering::Relaxed);
    let _health = CopySupervisorHealth;
    let mut active: Option<(u64, CopyCancellation, std::thread::JoinHandle<()>)> = None;
    let mut pending: Option<CopyRequest> = None;
    let mut next_session_id = 1_u64;
    loop {
        if active.is_none() {
            if let Some(request) = pending.take() {
                if request.ticket.0 .0.cancellation.is_cancelled() {
                    // Withdrawn while queued: never start it.
                    request.report(CopyResult::Failed("the copy was withdrawn"));
                } else {
                    let id = next_session_id;
                    next_session_id = next_session_id.wrapping_add(1);
                    active = spawn_copy_session(request, id, events.clone());
                }
            }
        }

        match receiver.recv() {
            Ok(SupervisorMessage::Copy(text)) => {
                if let Some((_, cancel, _)) = active.as_ref() {
                    cancel.cancel();
                }
                // Requests represent the clipboard's current desired value;
                // retain only the newest while a prior worker exits.
                retain_latest_copy_request(&mut pending, text);
            }
            Ok(SupervisorMessage::WorkerFinished(id)) => {
                if active
                    .as_ref()
                    .is_some_and(|(active_id, _, _)| *active_id == id)
                {
                    if let Some((_, _, worker)) = active.take() {
                        let _ = worker.join();
                    }
                }
            }
            Err(_) => {
                if let Some((_, cancel, worker)) = active.take() {
                    cancel.cancel();
                    let _ = worker.join();
                }
                return;
            }
        }
    }
}

fn retain_latest_copy_request(pending: &mut Option<CopyRequest>, request: CopyRequest) {
    if let Some(previous) = pending.replace(request) {
        previous.report(CopyResult::Superseded);
    }
}

fn spawn_copy_session(
    request: CopyRequest,
    id: u64,
    events: SyncSender<SupervisorMessage>,
) -> Option<(u64, CopyCancellation, std::thread::JoinHandle<()>)> {
    // The ticket's own cancellation: withdrawing reaches the session
    // directly, and a newer request cancels it the same way.
    let cancellation = request.ticket.0 .0.cancellation.clone();
    let worker_cancellation = cancellation.clone();
    let result = request.result.clone();
    match std::thread::Builder::new()
        .name("wayexpand-copy-session".into())
        .spawn(move || {
            let _completion = CopyWorkerCompletion { id, events };
            COPY_SESSION_ACTIVE.store(1, Ordering::Relaxed);
            let _health = CopySessionHealth;
            if let Err(reason) = data_control::copy_session(
                request.text,
                worker_cancellation,
                request.result.clone(),
            ) {
                let _ = request.result.try_send(CopyResult::Failed(reason));
                tracing::warn!(
                    reason,
                    "could not copy the refused snippet to the clipboard"
                );
            } else {
                // copy_session reports Copied immediately after compositor
                // ownership is confirmed. An early clean exit means that a
                // newer request cancelled it before it took effect.
                let _ = request.result.try_send(CopyResult::Superseded);
            }
        }) {
        Ok(worker) => Some((id, cancellation, worker)),
        Err(error) => {
            let _ = result.try_send(CopyResult::Failed("could not start clipboard worker"));
            tracing::warn!(%error, "could not start the clipboard copy session");
            None
        }
    }
}

/// How long a paste waits for the previous session to restore the clipboard.
const PASTE_RESTORE_WAIT: Duration = Duration::from_secs(1);

/// Events of the most recent paste session that may not have restored the
/// clipboard yet.
static PASTE_SESSION: Mutex<Option<mpsc::Receiver<data_control::PasteEvent>>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RestoreOutcome {
    Restored,
    OwnershipChanged,
    StillPending,
    PermanentlyFailed,
    Disconnected,
}

fn settle_previous_session(
    pending: mpsc::Receiver<data_control::PasteEvent>,
    slot: &mut Option<mpsc::Receiver<data_control::PasteEvent>>,
    deadline: Instant,
) -> RestoreOutcome {
    let outcome = wait_for_restore(&pending, deadline);
    if outcome == RestoreOutcome::StillPending {
        *slot = Some(pending);
    }
    outcome
}

fn wait_for_restore(
    events: &mpsc::Receiver<data_control::PasteEvent>,
    deadline: Instant,
) -> RestoreOutcome {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match events.recv_timeout(remaining) {
            Ok(event) if restoration_event_is_terminal(&event) => {
                return match event {
                    data_control::PasteEvent::Restored => RestoreOutcome::Restored,
                    data_control::PasteEvent::OwnershipChanged => RestoreOutcome::OwnershipChanged,
                    _ => RestoreOutcome::PermanentlyFailed,
                };
            }
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return RestoreOutcome::Disconnected,
            Err(mpsc::RecvTimeoutError::Timeout) => return RestoreOutcome::StillPending,
        }
    }
}

fn restoration_event_is_terminal(event: &data_control::PasteEvent) -> bool {
    matches!(
        event,
        data_control::PasteEvent::Restored
            | data_control::PasteEvent::OwnershipChanged
            | data_control::PasteEvent::RestoreFailed
            | data_control::PasteEvent::ClipboardUncertain(_)
            | data_control::PasteEvent::DeviceFinished
    )
}

/// How long a prefetched value may wait for its render before it is erased.
/// Typing the rest of a trigger takes well under this.
const PREFETCH_MAX_AGE: Duration = Duration::from_secs(2);

/// Upper bound on one `{{clipboard}}` read. A healthy clipboard owner returns
/// in a few milliseconds; this only limits how long a stuck owner can delay an
/// expansion. Reading on demand (never caching) is deliberate, see the module
/// docs.
const CLIPBOARD_TIMEOUT_MS: u64 = 150;

static WORKER_THREADS: AtomicUsize = AtomicUsize::new(0);
static COPY_SUPERVISOR_RUNNING: AtomicUsize = AtomicUsize::new(0);
static COPY_SESSION_ACTIVE: AtomicUsize = AtomicUsize::new(0);
static READS_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static READS_TOTAL: AtomicU64 = AtomicU64::new(0);
static READ_FAILURES_TOTAL: AtomicU64 = AtomicU64::new(0);
static DEADLINE_MISSES_TOTAL: AtomicU64 = AtomicU64::new(0);
static MAX_READ_DURATION_US: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MetricsSnapshot {
    pub worker_threads: usize,
    pub reads_in_flight: usize,
    pub reads_total: u64,
    pub read_failures_total: u64,
    pub deadline_misses_total: u64,
    pub max_read_duration_us: u64,
}

pub(crate) fn metrics_snapshot() -> MetricsSnapshot {
    MetricsSnapshot {
        worker_threads: WORKER_THREADS.load(Ordering::Relaxed)
            + COPY_SUPERVISOR_RUNNING.load(Ordering::Relaxed)
            + COPY_SESSION_ACTIVE.load(Ordering::Relaxed),
        reads_in_flight: READS_IN_FLIGHT.load(Ordering::Relaxed),
        reads_total: READS_TOTAL.load(Ordering::Relaxed),
        read_failures_total: READ_FAILURES_TOTAL.load(Ordering::Relaxed),
        deadline_misses_total: DEADLINE_MISSES_TOTAL.load(Ordering::Relaxed),
        max_read_duration_us: MAX_READ_DURATION_US.load(Ordering::Relaxed),
    }
}

struct WorkerRegistration;

impl WorkerRegistration {
    fn new() -> Self {
        WORKER_THREADS.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for WorkerRegistration {
    fn drop(&mut self) {
        WORKER_THREADS.fetch_sub(1, Ordering::Relaxed);
    }
}

struct ActiveRead;

impl ActiveRead {
    fn new() -> Self {
        READS_IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
        READS_TOTAL.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for ActiveRead {
    fn drop(&mut self) {
        READS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
    }
}

fn wl_paste_command() -> CommandConfig {
    CommandConfig {
        action: None,
        program: "wl-paste".into(),
        args: vec![
            "--no-newline".into(),
            "--type".into(),
            "text/plain;charset=utf-8".into(),
        ],
        timeout_ms: CLIPBOARD_TIMEOUT_MS,
        cache_ms: 0,
        environment: CommandEnvironment::Minimal,
        pass_env: vec!["WAYLAND_DISPLAY".into(), "XDG_RUNTIME_DIR".into()],
    }
}

type ReadClipboard = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// The single in-flight or completed early read.
#[derive(Default)]
enum Prefetched {
    #[default]
    Empty,
    Pending {
        generation: u64,
        deadline: Instant,
    },
    Ready {
        generation: u64,
        at: Instant,
        value: String,
    },
    Unavailable {
        generation: u64,
    },
}

#[derive(Default)]
struct Slot {
    /// Distinguishes reads, so a finished thread never overwrites or erases
    /// a newer read's value.
    generation: u64,
    value: Prefetched,
}

impl Drop for Slot {
    fn drop(&mut self) {
        clear_prefetched(&mut self.value);
    }
}

struct Shared {
    slot: Mutex<Slot>,
    ready: Condvar,
}

struct ReadJob {
    generation: u64,
    deadline: Instant,
}

/// The `{{clipboard}}` reader and its prefetch hook, sharing one slot.
pub fn wl_paste_clipboard() -> (ClipboardReader, ClipboardPrefetch) {
    let command = wl_paste_command();
    prefetching_clipboard(
        Arc::new(move || {
            let deadline = Instant::now() + Duration::from_millis(CLIPBOARD_TIMEOUT_MS);
            if wayexpand_backend_x11::is_x11_session() {
                // An X11 session has no Wayland clipboard; read the
                // CLIPBOARD selection. Any failure fails the snippet closed.
                return wayexpand_backend_x11::read_clipboard(
                    deadline,
                    wayexpand_core::limits::MAX_COMMAND_OUTPUT_BYTES,
                )
                .unwrap_or_else(|error| {
                    tracing::debug!(%error, "X11 clipboard could not be read");
                    None
                });
            }
            match data_control::read(deadline, wayexpand_core::limits::MAX_COMMAND_OUTPUT_BYTES) {
                data_control::NativeRead::Done(text) => text,
                data_control::NativeRead::Unsupported => run_command(&command).ok(),
            }
        }),
        PREFETCH_MAX_AGE,
    )
}

fn prefetching_clipboard(
    read: ReadClipboard,
    max_age: Duration,
) -> (ClipboardReader, ClipboardPrefetch) {
    let shared = Arc::new(Shared {
        slot: Mutex::new(Slot::default()),
        ready: Condvar::new(),
    });
    let (sender, receiver) = mpsc::sync_channel(1);
    let worker_shared = Arc::clone(&shared);
    let worker = std::thread::Builder::new()
        .name("wayexpand-clipboard".into())
        .spawn(move || clipboard_worker(receiver, worker_shared, read, max_age));
    if let Err(error) = worker {
        tracing::warn!(
            %error,
            "could not start clipboard reader worker; clipboard placeholders will be unavailable"
        );
    }
    let reader = {
        let shared = Arc::clone(&shared);
        let sender = sender.clone();
        ClipboardReader(Arc::new(move || take_or_read(&shared, &sender, max_age)))
    };
    let prefetch = ClipboardPrefetch(Arc::new(move || start_prefetch(&shared, &sender)));
    (reader, prefetch)
}

fn lock(shared: &Shared) -> std::sync::MutexGuard<'_, Slot> {
    shared
        .slot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn zeroize_prefetched_contents(value: &mut Prefetched) {
    if let Prefetched::Ready { value, .. } = value {
        value.zeroize();
    }
}

fn clear_prefetched(value: &mut Prefetched) {
    zeroize_prefetched_contents(value);
    *value = Prefetched::Empty;
}

fn queue_read(sender: &mpsc::SyncSender<ReadJob>, slot: &mut Slot) -> Option<u64> {
    let generation = slot.generation.wrapping_add(1);
    let deadline = Instant::now() + Duration::from_millis(CLIPBOARD_TIMEOUT_MS);
    if sender
        .try_send(ReadJob {
            generation,
            deadline,
        })
        .is_err()
    {
        READ_FAILURES_TOTAL.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    // Publish the generation only after queue admission succeeds. The worker
    // may receive the job immediately, but it must acquire this same slot
    // mutex before checking whether the generation is still pending.
    slot.generation = generation;
    clear_prefetched(&mut slot.value);
    slot.value = Prefetched::Pending {
        generation,
        deadline,
    };
    Some(generation)
}

fn start_prefetch(shared: &Shared, sender: &mpsc::SyncSender<ReadJob>) {
    let mut slot = lock(shared);
    // A trigger has one prefetch opportunity. Don't launch overlapping reads;
    // a later trigger can share a live in-flight operation, but a completed
    // unconsumed value is replaced so it cannot leak into a different trigger.
    if matches!(slot.value, Prefetched::Pending { .. }) {
        return;
    }
    let _ = queue_read(sender, &mut slot);
}

/// Wait for the current single-flight read. A timed-out prefetch remains
/// pending until its worker finishes, so a later render never starts a second
/// clipboard command while the first may still be running.
fn take_or_read(
    shared: &Shared,
    sender: &mpsc::SyncSender<ReadJob>,
    max_age: Duration,
) -> Option<String> {
    let mut slot = lock(shared);
    let generation = match &slot.value {
        Prefetched::Ready {
            generation: _,
            at,
            value: _,
        } if at.elapsed() < max_age => {
            if let Prefetched::Ready { value, .. } = std::mem::take(&mut slot.value) {
                shared.ready.notify_all();
                return Some(value);
            }
            return None;
        }
        Prefetched::Pending { generation, .. } => *generation,
        Prefetched::Unavailable { .. } => {
            clear_prefetched(&mut slot.value);
            return None;
        }
        Prefetched::Empty | Prefetched::Ready { .. } => {
            clear_prefetched(&mut slot.value);
            queue_read(sender, &mut slot)?
        }
    };

    loop {
        match &slot.value {
            Prefetched::Pending {
                generation: active_generation,
                deadline,
            } if *active_generation == generation => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return None;
                }
                slot = shared
                    .ready
                    .wait_timeout(slot, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .0;
            }
            Prefetched::Ready {
                generation: active_generation,
                at,
                ..
            } if *active_generation == generation => {
                if at.elapsed() >= max_age {
                    clear_prefetched(&mut slot.value);
                    return None;
                }
                let Prefetched::Ready { value, .. } = std::mem::take(&mut slot.value) else {
                    unreachable!()
                };
                shared.ready.notify_all();
                return Some(value);
            }
            Prefetched::Unavailable {
                generation: active_generation,
            } if *active_generation == generation => {
                slot.value = Prefetched::Empty;
                return None;
            }
            // Another concurrent render consumed this generation or a newer
            // trigger superseded it. Never enqueue a duplicate as a fallback.
            _ => return None,
        }
    }
}

fn clipboard_worker(
    receiver: mpsc::Receiver<ReadJob>,
    shared: Arc<Shared>,
    read: ReadClipboard,
    max_age: Duration,
) {
    let _worker = WorkerRegistration::new();
    while let Ok(mut job) = receiver.recv() {
        loop {
            let pending = matches!(
                lock(&shared).value,
                Prefetched::Pending { generation, .. } if generation == job.generation
            );
            if !pending {
                break;
            }
            // Each missed deadline is counted once, below, whether the job
            // expired in the queue or during its read.
            let mut value = if Instant::now() < job.deadline {
                let started = Instant::now();
                let active = ActiveRead::new();
                let value = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| read()))
                    .unwrap_or(None);
                drop(active);
                let duration_us = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
                MAX_READ_DURATION_US.fetch_max(duration_us, Ordering::Relaxed);
                if value.is_none() {
                    READ_FAILURES_TOTAL.fetch_add(1, Ordering::Relaxed);
                }
                value
            } else {
                None
            };
            let completed_at = Instant::now();
            if completed_at > job.deadline {
                DEADLINE_MISSES_TOTAL.fetch_add(1, Ordering::Relaxed);
            }
            let mut slot = lock(&shared);
            let still_pending = matches!(
                slot.value,
                Prefetched::Pending { generation, .. } if generation == job.generation
            );
            let ready_until = if still_pending && completed_at <= job.deadline {
                match value.take() {
                    Some(value) => {
                        clear_prefetched(&mut slot.value);
                        slot.value = Prefetched::Ready {
                            generation: job.generation,
                            at: completed_at,
                            value,
                        };
                        Some(completed_at + max_age)
                    }
                    None => {
                        slot.value = Prefetched::Unavailable {
                            generation: job.generation,
                        };
                        None
                    }
                }
            } else if still_pending {
                slot.value = Prefetched::Unavailable {
                    generation: job.generation,
                };
                None
            } else {
                None
            };
            if let Some(value) = value.as_mut() {
                value.zeroize();
            }
            drop(slot);
            shared.ready.notify_all();

            if let Some(expiry) = ready_until {
                let remaining = expiry.saturating_duration_since(Instant::now());
                match receiver.recv_timeout(remaining) {
                    Ok(next_job) => {
                        job = next_job;
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        let mut slot = lock(&shared);
                        if matches!(
                            slot.value,
                            Prefetched::Ready { generation, .. }
                                if generation == job.generation
                        ) {
                            clear_prefetched(&mut slot.value);
                        }
                        drop(slot);
                        shared.ready.notify_all();
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_is_decided_against_publication_without_blocking() {
        // WE-1211-09, -14: cancelled first, no selection request is sent.
        let ticket = CopyTicket::new().unwrap();
        assert_eq!(ticket.0.cancellation.cancel(), OfferStage::NotOffered);
        let mut sent = false;
        assert!(!ticket.0.cancellation.publish(|| {
            sent = true;
            true
        }));
        assert!(!sent && !ticket.was_offered());

        // WE-1211-19: a withdrawal while the request is being written
        // never waits for it: it returns within its budget, uncertain, and
        // counts the text as possibly offered.
        let ticket = CopyTicket::new().unwrap();
        let cancellation = ticket.0.cancellation.clone();
        let (entered, submitting) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            cancellation.publish(|| {
                entered.send(()).unwrap();
                // The selection request, stalled mid-submission.
                held.recv().unwrap();
                true
            })
        });
        submitting.recv().unwrap();
        let started = Instant::now();
        assert_eq!(
            withdraw_copy(&ticket, Duration::from_millis(50)),
            Withdrawal::Unconfirmed
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "bounded: {:?}",
            started.elapsed()
        );
        assert_eq!(ticket.0.cancellation.stage(), OfferStage::Submitting);
        assert!(ticket.was_offered());
        release.send(()).unwrap();
        assert!(worker.join().unwrap());
        // WE-1211-22: a copy withdrawn before ownership was claimed never
        // reports success.
        assert_eq!(ticket.0.cancellation.stage(), OfferStage::Submitted);
        assert!(ticket.0.cancellation.is_cancelled());
        assert!(!ticket.0.cancellation.claim_ownership());

        // WE-1211-20: a write that failed part-way is uncertain: possibly
        // offered, and never claimed as owned.
        let ticket = CopyTicket::new().unwrap();
        assert!(ticket.0.cancellation.publish(|| false));
        assert_eq!(
            ticket.0.cancellation.stage(),
            OfferStage::SubmissionUncertain
        );
        assert!(ticket.was_offered());
        assert!(!ticket.0.cancellation.claim_ownership());

        // Claimed first: a later withdrawal finds it owned.
        let ticket = CopyTicket::new().unwrap();
        assert!(ticket.0.cancellation.publish(|| true));
        assert!(ticket.0.cancellation.claim_ownership());
        assert_eq!(ticket.0.cancellation.cancel(), OfferStage::Owned);
        assert!(ticket.was_offered());

        // Racing: a request is sent exactly when the cancellation did not
        // find the copy untouched.
        for _ in 0..500 {
            let ticket = CopyTicket::new().unwrap();
            let cancellation = ticket.0.cancellation.clone();
            let requests = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&requests);
            let start = Arc::new(std::sync::Barrier::new(2));
            let worker_start = Arc::clone(&start);
            let worker = std::thread::spawn(move || {
                worker_start.wait();
                cancellation.publish(|| {
                    counted.fetch_add(1, Ordering::SeqCst);
                    true
                })
            });
            start.wait();
            let found = ticket.0.cancellation.cancel();
            let published = worker.join().unwrap();
            assert_eq!(requests.load(Ordering::SeqCst), usize::from(published));
            assert_eq!(published, found != OfferStage::NotOffered);
            assert_eq!(ticket.was_offered(), published);
        }
    }

    // WE-1211-03: a copy withdrawn before it was dispatched (a discard that
    // won the race against the export) is dropped by the supervisor and
    // never starts a session.
    #[test]
    fn a_copy_withdrawn_before_dispatch_never_starts() {
        let (sender, receiver) = mpsc::sync_channel(1);
        let events = sender.clone();
        std::thread::spawn(move || copy_supervisor(receiver, events));
        let ticket = CopyTicket::new().unwrap();
        assert_eq!(
            withdraw_copy(&ticket, Duration::ZERO),
            Withdrawal::Unconfirmed,
            "cancelled, but not dispatched yet"
        );
        let (result, outcome) = mpsc::sync_channel(1);
        sender
            .send(SupervisorMessage::Copy(CopyRequest {
                ticket: TicketDone(ticket.clone()),
                text: zeroize::Zeroizing::new("withdrawn early".to_owned()),
                result,
            }))
            .unwrap();
        assert_eq!(
            outcome.recv_timeout(Duration::from_secs(5)),
            Ok(CopyResult::Failed("the copy was withdrawn"))
        );
        assert!(!ticket.was_offered());
        // WE-1211-24: the result is sent before the request, and with it
        // the ticket's completion guard, is dropped. Wait for completion
        // itself: already done (NotRunning) or confirmed while waiting
        // (Cancelled) are both a confirmed end.
        let confirmed = withdraw_copy(&ticket, Duration::from_secs(5));
        assert!(
            matches!(confirmed, Withdrawal::Cancelled | Withdrawal::NotRunning),
            "{confirmed:?}"
        );
        assert!(ticket.is_done());
        assert!(!ticket.was_offered(), "it was never offered");
    }

    // WE-1211-01, -02: withdrawing never waits on the copy supervisor. With
    // the supervisor stalled and its channel saturated, a withdrawal still
    // returns within its deadline, and the request is confirmed gone once
    // it is dropped.
    #[test]
    fn withdrawal_is_bounded_with_a_stalled_supervisor_and_full_channel() {
        let (sender, stalled) = mpsc::sync_channel(1);
        let queued = CopyTicket::new().unwrap();
        let (result, _outcome) = mpsc::sync_channel(1);
        sender
            .send(SupervisorMessage::Copy(CopyRequest {
                ticket: TicketDone(queued.clone()),
                text: zeroize::Zeroizing::new("queued".to_owned()),
                result,
            }))
            .unwrap();
        assert!(matches!(
            sender.try_send(SupervisorMessage::WorkerFinished(1)),
            Err(mpsc::TrySendError::Full(_))
        ));

        let started = Instant::now();
        assert_eq!(
            withdraw_copy(&queued, Duration::from_millis(100)),
            Withdrawal::Unconfirmed
        );
        let summary = withdraw_all(
            &[queued.clone(), CopyTicket::new().unwrap()],
            Duration::from_millis(100),
        );
        assert_eq!(summary.unconfirmed, 2);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "bounded by the deadline: {:?}",
            started.elapsed()
        );

        // The supervisor would drop it unstarted; dropping it confirms.
        drop(stalled);
        assert_eq!(
            withdraw_copy(&queued, Duration::from_secs(5)),
            Withdrawal::NotRunning
        );
    }

    #[test]
    fn only_a_missing_protocol_or_display_makes_copying_unsupported() {
        assert_eq!(CopySupport::from_probe(Ok(())), CopySupport::Available);
        for reason in [
            data_control::NO_DATA_CONTROL,
            data_control::NO_WAYLAND_DISPLAY,
        ] {
            assert_eq!(
                CopySupport::from_probe(Err(reason)),
                CopySupport::Unsupported(reason)
            );
        }
        for reason in [
            "the compositor did not answer",
            "cannot connect to the Wayland display",
        ] {
            assert_eq!(
                CopySupport::from_probe(Err(reason)),
                CopySupport::TemporarilyUnavailable(reason)
            );
        }
    }

    fn copy_request(text: &str) -> CopyRequest {
        let (result, _receiver) = mpsc::sync_channel(1);
        CopyRequest {
            ticket: TicketDone::for_test(),
            text: zeroize::Zeroizing::new(text.to_owned()),
            result,
        }
    }

    #[test]
    fn disconnected_paste_session_is_retired_instead_of_poisoning_future_pastes() {
        let (sender, receiver) = mpsc::channel();
        drop(sender);
        let mut slot = None;
        assert_eq!(
            settle_previous_session(
                receiver,
                &mut slot,
                Instant::now() + Duration::from_millis(20)
            ),
            RestoreOutcome::Disconnected
        );
        assert!(slot.is_none());
    }

    #[test]
    fn preparation_timeout_is_uncertain_even_without_a_mutation_event() {
        for mutation_started in [false, true] {
            assert!(matches!(
                preparation_timeout_outcome(mutation_started),
                PasteOutcome::ClipboardUncertain(reason) if reason.contains("inspect the clipboard")
            ));
        }
    }

    #[test]
    fn copy_supervisor_retries_only_on_a_fresh_action_and_uses_that_request() {
        let now = Instant::now();
        let mut state = SupervisorState::NotStarted;
        let (request, reason) =
            enqueue_copy_at(&mut state, copy_request("first request"), now, |_, _| {
                Err(std::io::Error::other("simulated thread limit"))
            })
            .unwrap_err();
        drop(request);
        assert!(reason.contains("select Copy again"));
        assert!(matches!(
            state,
            SupervisorState::RetryPending { failures: 1 }
        ));

        let receiver = Arc::new(Mutex::new(None));
        let receiver_slot = Arc::clone(&receiver);
        assert!(enqueue_copy_at(
            &mut state,
            copy_request("second deliberate request"),
            now,
            move |new_receiver, _| {
                *receiver_slot.lock().unwrap() = Some(new_receiver);
                Ok(())
            },
        )
        .is_ok());
        let first_retry_receiver = receiver.lock().unwrap().take().unwrap();
        assert!(matches!(
            first_retry_receiver.try_recv().unwrap(),
            SupervisorMessage::Copy(value) if value.text.as_str() == "second deliberate request"
        ));

        drop(first_retry_receiver);
        let replacement_receiver = Arc::new(Mutex::new(None));
        let replacement_slot = Arc::clone(&replacement_receiver);
        assert!(enqueue_copy_at(
            &mut state,
            copy_request("after supervisor exit"),
            now,
            move |new_receiver, _| {
                *replacement_slot.lock().unwrap() = Some(new_receiver);
                Ok(())
            },
        )
        .is_ok());
        assert!(matches!(state, SupervisorState::Running(_)));
        let replacement_request = replacement_receiver
            .lock()
            .unwrap()
            .take()
            .unwrap()
            .try_recv()
            .unwrap();
        assert!(matches!(
            replacement_request,
            SupervisorMessage::Copy(value) if value.text.as_str() == "after supervisor exit"
        ));
    }

    #[test]
    fn copy_supervisor_coalesces_queued_requests_to_the_latest_value() {
        let mut pending = None;
        let (first_result, first_receiver) = mpsc::sync_channel(1);
        retain_latest_copy_request(
            &mut pending,
            CopyRequest {
                ticket: TicketDone::for_test(),
                text: zeroize::Zeroizing::new("first".to_owned()),
                result: first_result,
            },
        );
        let (latest_result, _latest_receiver) = mpsc::sync_channel(1);
        retain_latest_copy_request(
            &mut pending,
            CopyRequest {
                ticket: TicketDone::for_test(),
                text: zeroize::Zeroizing::new("latest".to_owned()),
                result: latest_result,
            },
        );
        assert_eq!(first_receiver.try_recv(), Ok(CopyResult::Superseded));
        assert_eq!(
            pending.as_ref().map(|request| request.text.as_str()),
            Some("latest")
        );
    }

    #[test]
    fn only_a_live_paste_session_that_has_not_finished_is_retained() {
        let (_sender, receiver) = mpsc::channel();
        let mut slot = None;
        assert_eq!(
            settle_previous_session(receiver, &mut slot, Instant::now()),
            RestoreOutcome::StillPending
        );
        assert!(slot.is_some());
    }

    #[test]
    fn pending_previous_mutation_is_uncertain_and_cannot_allow_typing_fallback() {
        assert!(matches!(
            pending_restore_paste_outcome(),
            PasteOutcome::ClipboardUncertain(reason)
                if reason.contains("previous clipboard transaction is still active")
        ));
    }

    #[test]
    fn failed_restore_is_retired_and_reported_as_permanent() {
        let (sender, receiver) = mpsc::channel();
        sender
            .send(data_control::PasteEvent::RestoreFailed)
            .unwrap();
        let mut slot = None;
        assert_eq!(
            settle_previous_session(
                receiver,
                &mut slot,
                Instant::now() + Duration::from_millis(20)
            ),
            RestoreOutcome::PermanentlyFailed
        );
        assert!(slot.is_none());
    }

    #[test]
    fn ownership_change_retires_the_consumed_session() {
        let (sender, receiver) = mpsc::channel();
        sender
            .send(data_control::PasteEvent::OwnershipChanged)
            .unwrap();
        let mut slot = None;
        assert_eq!(
            settle_previous_session(
                receiver,
                &mut slot,
                Instant::now() + Duration::from_millis(20)
            ),
            RestoreOutcome::OwnershipChanged
        );
        assert!(slot.is_none());
    }

    #[test]
    fn every_terminal_restoration_event_has_consistent_lifecycle_classification() {
        for event in [
            data_control::PasteEvent::Restored,
            data_control::PasteEvent::OwnershipChanged,
            data_control::PasteEvent::RestoreFailed,
            data_control::PasteEvent::ClipboardUncertain("uncertain"),
            data_control::PasteEvent::DeviceFinished,
        ] {
            assert!(restoration_event_is_terminal(&event));
        }
        for event in [
            data_control::PasteEvent::MutationStarted,
            data_control::PasteEvent::Ready,
            data_control::PasteEvent::ReadyConfirmed,
            data_control::PasteEvent::Unavailable("unavailable"),
            data_control::PasteEvent::Served(data_control::TransferTiming::AfterBarrier),
            data_control::PasteEvent::DispatchWindowTransfer,
            data_control::PasteEvent::DispatchUncertain,
        ] {
            assert!(!restoration_event_is_terminal(&event));
        }
    }

    #[test]
    fn restored_ack_is_terminal_and_never_reinserted_as_pending() {
        let (sender, receiver) = mpsc::channel();
        let event = data_control::PasteEvent::Restored;
        assert!(restoration_event_is_terminal(&event));
        sender.send(event).unwrap();
        let mut slot = None;
        assert_eq!(
            settle_previous_session(
                receiver,
                &mut slot,
                Instant::now() + Duration::from_millis(20)
            ),
            RestoreOutcome::Restored
        );
        assert!(slot.is_none());
    }

    #[test]
    fn finished_data_device_is_a_terminal_uncertain_session() {
        let event = data_control::PasteEvent::DeviceFinished;
        assert!(restoration_event_is_terminal(&event));
        let (sender, receiver) = mpsc::channel();
        sender.send(event).unwrap();
        let mut slot = None;
        assert_eq!(
            settle_previous_session(
                receiver,
                &mut slot,
                Instant::now() + Duration::from_millis(20)
            ),
            RestoreOutcome::PermanentlyFailed
        );
        assert!(slot.is_none());
    }

    #[test]
    fn clearing_prefetched_clipboard_overwrites_the_retained_value() {
        let mut value = Prefetched::Ready {
            generation: 7,
            at: Instant::now(),
            value: "clipboard secret".into(),
        };
        let (pointer, length) = match &value {
            Prefetched::Ready { value, .. } => (value.as_ptr(), value.len()),
            _ => unreachable!(),
        };
        zeroize_prefetched_contents(&mut value);
        assert!(matches!(&value, Prefetched::Ready { value, .. } if value.is_empty()));
        // The String allocation remains live until `clear_prefetched` below.
        // SAFETY: these bytes were initialized by the original String and its
        // allocation remains retained after zeroize clears the logical length.
        for index in 0..length {
            assert_eq!(unsafe { pointer.add(index).read_volatile() }, 0);
        }
        clear_prefetched(&mut value);
        assert!(matches!(value, Prefetched::Empty));
    }

    #[test]
    fn clipboard_command_is_bounded_and_passes_only_wayland_variables() {
        let command = wl_paste_command();
        wayexpand_core::validate_command_config(&command).unwrap();
        assert_eq!(command.environment, CommandEnvironment::Minimal);
        assert_eq!(command.pass_env, ["WAYLAND_DISPLAY", "XDG_RUNTIME_DIR"]);
        assert!(command.timeout_ms <= CLIPBOARD_TIMEOUT_MS);
        assert_eq!(command.cache_ms, 0);
    }

    use std::sync::atomic::{AtomicUsize, Ordering};

    fn counting_read(delay: Duration) -> (ReadClipboard, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let read: ReadClipboard = Arc::new(move || {
            let call = counter.fetch_add(1, Ordering::SeqCst) + 1;
            std::thread::sleep(delay);
            Some(format!("value-{call}"))
        });
        (read, calls)
    }

    #[test]
    fn render_uses_a_prefetched_value_once() {
        let (read, calls) = counting_read(Duration::from_millis(30));
        let (reader, prefetch) = prefetching_clipboard(read, Duration::from_secs(5));
        (prefetch.0)();
        (prefetch.0)(); // already in flight: no second read
        assert_eq!((reader.0)().as_deref(), Some("value-1"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // Consumed: the next render reads again.
        assert_eq!((reader.0)().as_deref(), Some("value-2"));
    }

    #[test]
    fn unused_prefetched_value_is_erased_after_max_age() {
        let (read, calls) = counting_read(Duration::ZERO);
        let max_age = Duration::from_millis(50);
        let (reader, prefetch) = prefetching_clipboard(read, max_age);
        (prefetch.0)();
        std::thread::sleep(Duration::from_millis(200));
        // The stale value is gone; the reader obtains a fresh generation.
        assert_eq!((reader.0)().as_deref(), Some("value-2"));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn render_without_prefetch_reads_synchronously() {
        let (read, calls) = counting_read(Duration::ZERO);
        let (reader, _prefetch) = prefetching_clipboard(read, Duration::from_secs(5));
        assert_eq!((reader.0)().as_deref(), Some("value-1"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn rapid_triggers_share_a_slow_read_then_recover_without_overlap() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (started_sender, started_receiver) = mpsc::channel();
        let (release_sender, release_receiver) = mpsc::channel();
        let release_receiver = Mutex::new(release_receiver);
        let counter = Arc::clone(&calls);
        let read: ReadClipboard = Arc::new(move || {
            let call = counter.fetch_add(1, Ordering::SeqCst) + 1;
            if call == 1 {
                started_sender.send(()).unwrap();
                release_receiver.lock().unwrap().recv().ok()?;
            }
            Some(format!("value-{call}"))
        });
        let (reader, prefetch) = prefetching_clipboard(read, Duration::from_secs(1));

        (prefetch.0)();
        started_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("prefetch worker started the first read");

        // Multiple later triggers share this pending operation. Once its
        // deadline passes, each reports unavailable instead of starting a
        // duplicate command or consuming a result intended for another
        // expansion.
        for _ in 0..3 {
            (prefetch.0)();
            assert_eq!((reader.0)(), None);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        release_sender.send(()).unwrap();
        let recovery_deadline = Instant::now() + Duration::from_secs(1);
        while calls.load(Ordering::SeqCst) == 1 && Instant::now() < recovery_deadline {
            (prefetch.0)();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!((reader.0)().as_deref(), Some("value-2"));
    }

    #[test]
    fn shutdown_during_a_blocked_read_does_not_start_another_read() {
        let calls = Arc::new(AtomicUsize::new(0));
        let (started_sender, started_receiver) = mpsc::channel();
        let (release_sender, release_receiver) = mpsc::channel();
        let release_receiver = Mutex::new(release_receiver);
        let counter = Arc::clone(&calls);
        let read: ReadClipboard = Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            started_sender.send(()).unwrap();
            release_receiver.lock().unwrap().recv().ok()?;
            Some("clipboard value".into())
        });
        let max_age = Duration::from_secs(5);
        let shared = Arc::new(Shared {
            slot: Mutex::new(Slot::default()),
            ready: Condvar::new(),
        });
        let (sender, receiver) = mpsc::sync_channel(1);
        let worker_shared = Arc::clone(&shared);
        let worker =
            std::thread::spawn(move || clipboard_worker(receiver, worker_shared, read, max_age));
        start_prefetch(&shared, &sender);
        started_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("the clipboard worker entered its blocked read");
        // Closing the request channel is the worker's shutdown signal. The
        // active read must finish before the worker can observe it.
        drop(sender);
        release_sender
            .send(())
            .expect("the test releases the bounded in-flight read");
        worker
            .join()
            .expect("worker exits after the blocked read returns");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_new_clipboard_owner_supersedes_an_unconsumed_prefetch() {
        let (read, calls) = counting_read(Duration::ZERO);
        let max_age = Duration::from_secs(5);
        let shared = Arc::new(Shared {
            slot: Mutex::new(Slot::default()),
            ready: Condvar::new(),
        });
        let (sender, receiver) = mpsc::sync_channel(1);
        let worker_shared = Arc::clone(&shared);
        let worker =
            std::thread::spawn(move || clipboard_worker(receiver, worker_shared, read, max_age));
        start_prefetch(&shared, &sender);
        let deadline = Instant::now() + Duration::from_secs(1);
        while !matches!(lock(&shared).value, Prefetched::Ready { generation: 1, .. })
            && Instant::now() < deadline
        {
            std::thread::yield_now();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // A later trigger can observe the new clipboard owner; the prior
        // completed value is replaced rather than leaking across triggers.
        start_prefetch(&shared, &sender);
        while !matches!(lock(&shared).value, Prefetched::Ready { generation: 2, .. })
            && Instant::now() < deadline
        {
            std::thread::yield_now();
        }
        assert_eq!(
            take_or_read(&shared, &sender, max_age).as_deref(),
            Some("value-2")
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        drop(sender);
        worker.join().unwrap();
    }

    #[test]
    fn disconnected_clipboard_worker_fails_closed_without_waiting_for_deadline() {
        let shared = Shared {
            slot: Mutex::new(Slot::default()),
            ready: Condvar::new(),
        };
        let (sender, receiver) = mpsc::sync_channel(1);
        drop(receiver);

        let started = Instant::now();
        let mut slot = lock(&shared);
        assert_eq!(queue_read(&sender, &mut slot), None);
        assert!(matches!(slot.value, Prefetched::Empty));
        assert_eq!(slot.generation, 0);
        assert!(started.elapsed() < Duration::from_millis(50));
    }

    #[test]
    fn a_full_queue_does_not_discard_an_unconsumed_completed_value() {
        let shared = Shared {
            slot: Mutex::new(Slot {
                generation: 7,
                value: Prefetched::Ready {
                    generation: 7,
                    at: Instant::now(),
                    value: "still available".into(),
                },
            }),
            ready: Condvar::new(),
        };
        let (sender, _receiver) = mpsc::sync_channel(1);
        sender
            .try_send(ReadJob {
                generation: 6,
                deadline: Instant::now() + Duration::from_secs(1),
            })
            .unwrap();

        let mut slot = lock(&shared);
        assert_eq!(queue_read(&sender, &mut slot), None);
        assert_eq!(slot.generation, 7);
        assert!(matches!(
            &slot.value,
            Prefetched::Ready { value, .. } if value == "still available"
        ));
    }
}
