//! Manual recovery of refused or interrupted output.
//!
//! When the route refuses a snippet, or output stops after the trigger may
//! have been erased, the snippet (and, for an interruption, the trigger the
//! user typed) is kept here so the user can copy it and paste it themselves.
//! The desktop notification's copy buttons and `wayexpand recovery` both
//! read from this store, so recovery does not depend on the notification:
//! it still works when notifications are disabled, dismissed, replaced by a
//! newer one, or never shown.
//!
//! A copy never removes the text by itself. Only a clipboard copy that
//! reports success retires that part, so a failed or unconfirmed export can
//! be retried. Items are kept in memory only (never written to disk, lost
//! when the daemon restarts), at most [`MAX_ITEMS`] at a time, and are wiped
//! after [`RECOVERY_WINDOW`] or when discarded.
//!
//! Expiry does not wait for anyone to read the store: a sweeper thread wakes
//! at the earliest expiry and wipes what is due, whether or not
//! notifications are enabled or reachable, the GUI is open, or another
//! expansion happens. While anything is held it also re-reads organization
//! policy every [`POLICY_RECHECK`] and wipes texts the policy no longer lets
//! the user export (all of them when the policy cannot be read), and wipes
//! everything when this session can never export to the clipboard (no
//! `ext-data-control-v1`, as on GNOME): text that can never be copied is
//! not kept. A clipboard that is only temporarily unreachable keeps the
//! texts until they expire; a security restriction always wipes them.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use crate::clipboard::CopyTicket;
use wayexpand_core::{clipboard_action_allowed, ClipboardAction, ClipboardContentClass};
use zeroize::Zeroizing;

pub(crate) const RECOVERY_WINDOW: Duration = Duration::from_secs(600);

/// How many earlier copy sessions of one item may still be stopping before
/// a retry is refused (WE-1211-53). Their tickets are never dropped, since
/// exposure tracking needs them; a stalled clipboard instead applies
/// backpressure to new retries until some of them end.
pub(crate) const MAX_RETIRED_PER_ITEM: usize = 4;

/// How many unconfirmed withdrawals the store keeps watching.
const MAX_UNCONFIRMED: usize = 32;

/// How many copy sessions, store-wide, may still be running before any new
/// copy is refused with backpressure (WX-1227-09). The per-item limit alone
/// does not bound the store: evicting or expiring an item moves its stalled
/// sessions to the sweeper, and each new item could stall more, until the
/// watch list overflowed and stopped tracking the oldest. A new session
/// starts only below this limit, so at most this many are ever alive and
/// every one of them fits in the watch list.
pub(crate) const MAX_LIVE_SESSIONS: usize = 24;
const _: () = assert!(MAX_LIVE_SESSIONS <= MAX_UNCONFIRMED);

/// This daemon run's recovery instance: random, never reused by a later
/// run. Item IDs start again at 1 after a restart, so a client that shows
/// items sends this back with its copy or discard and is refused, instead
/// of acting on a different item that happens to have the same ID.
pub(crate) fn instance() -> &'static str {
    static INSTANCE: OnceLock<String> = OnceLock::new();
    INSTANCE.get_or_init(|| {
        let mut bytes = [0u8; 16];
        let random = std::fs::File::open("/dev/urandom")
            .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut bytes));
        if random.is_err() {
            // Unique per run even then: this process at this instant.
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            bytes[..8].copy_from_slice(&(now as u64).to_le_bytes());
            bytes[8..12].copy_from_slice(&std::process::id().to_le_bytes());
        }
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    })
}

/// Whether a client's `instance=` token (if it sent one) names this run.
pub(crate) fn instance_matches(token: Option<&str>) -> bool {
    token.is_none_or(|token| token == instance())
}
pub(crate) const MAX_ITEMS: usize = 3;
/// How often the sweeper re-reads organization policy while texts are held.
pub(crate) const POLICY_RECHECK: Duration = Duration::from_secs(30);
/// How long a withdrawal waits for the clipboard service to confirm.
pub(crate) const WITHDRAW_WAIT: Duration = Duration::from_secs(1);

/// The state of the latest clipboard copy of one text. Each copy has an
/// operation ID; only the outcome of the latest operation is recorded, so a
/// slow earlier copy cannot overwrite the state of a newer one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum CopyState {
    #[default]
    Idle,
    /// Operation `op` started and has not confirmed yet. A later
    /// confirmation retires the text even when nobody waits for it.
    /// `ticket` withdraws the export if the text is dropped meanwhile; it
    /// is recorded before the export is dispatched.
    Pending { op: u64, ticket: Option<CopyTicket> },
    /// Operation `op` reported no success (`reason`), but its clipboard
    /// session has not been seen to stop: not knowing the result is not
    /// knowing it stopped. The text is kept and `ticket` is kept with it,
    /// so a discard, expiry or retry still withdraws that session. Once the
    /// session is known to have ended, this reads as [`Self::Failed`].
    Unconfirmed {
        op: u64,
        reason: &'static str,
        ticket: CopyTicket,
    },
    /// Operation `op` failed and its session has ended; the text is kept.
    Failed { op: u64, reason: &'static str },
}

impl CopyState {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Pending { .. } => "pending",
            Self::Unconfirmed { .. } => "unconfirmed",
            Self::Failed { .. } => "failed",
        }
    }

    /// The cancellation handle of a session that may still be running.
    fn ticket(&self) -> Option<&CopyTicket> {
        match self {
            Self::Pending { ticket, .. } => ticket.as_ref(),
            Self::Unconfirmed { ticket, .. } => Some(ticket),
            _ => None,
        }
    }

    fn failure(&self) -> Option<&'static str> {
        match self {
            Self::Unconfirmed { reason, .. } | Self::Failed { reason, .. } => Some(reason),
            _ => None,
        }
    }

    /// An unconfirmed copy whose session has since ended is a failed one.
    /// Returns whether the ended session may have offered the text, read
    /// after it was seen to end (so it is final) and before its ticket is
    /// forgotten.
    #[must_use]
    fn settle(&mut self) -> bool {
        if let Self::Unconfirmed { op, reason, ticket } = self {
            if ticket.is_done() {
                let offered = ticket.was_offered();
                *self = Self::Failed { op: *op, reason };
                return offered;
            }
        }
        false
    }
}

/// Which text of an item to copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Snippet,
    Trigger,
}

impl Part {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Snippet => "snippet",
            Self::Trigger => "trigger",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "snippet" => Some(Self::Snippet),
            "trigger" => Some(Self::Trigger),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct ExportableText {
    pub(crate) text: Zeroizing<String>,
    pub(crate) class: ClipboardContentClass,
}

// Never print the text: debug output can reach logs.
impl std::fmt::Debug for ExportableText {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ExportableText")
            .field("chars", &self.text.chars().count())
            .field("class", &self.class)
            .finish()
    }
}

struct Item {
    id: u64,
    reason: &'static str,
    snippet: Option<ExportableText>,
    trigger: Option<ExportableText>,
    created: Instant,
    until: Instant,
    snippet_copy: CopyState,
    trigger_copy: CopyState,
    /// Sessions of earlier copies replaced by a retry while unconfirmed:
    /// cancelled, but kept until they are known to have stopped, so a
    /// discard still waits for them and reports them.
    retired: Vec<CopyTicket>,
    /// Some copy of this item's texts may have offered it on the
    /// clipboard, whether or not that copy is still running. Content-free,
    /// and kept after the copy's ticket is gone, so a discard can still
    /// warn that a clipboard manager may hold it.
    offered_earlier: bool,
}

impl Item {
    /// Record whether any copy still tracked has offered the text, before
    /// its ticket is forgotten.
    fn note_exposure(&mut self) {
        if self.pending_tickets().any(|ticket| ticket.was_offered()) {
            self.offered_earlier = true;
        }
    }

    fn part(&self, part: Part) -> Option<&ExportableText> {
        match part {
            Part::Snippet => self.snippet.as_ref(),
            Part::Trigger => self.trigger.as_ref(),
        }
    }

    /// The tickets of exports that may still be running for this item's
    /// texts: pending, or unconfirmed.
    fn pending_tickets(&self) -> impl Iterator<Item = CopyTicket> + '_ {
        [&self.snippet_copy, &self.trigger_copy]
            .into_iter()
            .filter_map(|state| state.ticket().cloned())
            .chain(self.retired.iter().cloned())
    }

    /// Settle both copy states and forget retired sessions that ended.
    /// Exposure of a ticket being forgotten is read only after it is seen
    /// to be done, when its stage can no longer change.
    fn settle(&mut self) {
        let mut offered = self.snippet_copy.settle();
        offered |= self.trigger_copy.settle();
        self.retired.retain(|ticket| {
            if !ticket.is_done() {
                return true;
            }
            offered |= ticket.was_offered();
            false
        });
        self.offered_earlier |= offered;
    }

    /// Drop one text, returning its pending export's ticket, if any.
    /// Drop one text. Its copy, if any, is cancelled at once and kept as
    /// retired on this item until it is seen to end, so the item still
    /// records whether it offered the text (read only once it is final).
    fn drop_part(&mut self, part: Part) {
        match part {
            Part::Snippet => self.snippet = None,
            Part::Trigger => self.trigger = None,
        }
        if let Some(ticket) = std::mem::take(self.copy_state_mut(part)).ticket().cloned() {
            crate::clipboard::cancel_copy(&ticket);
            self.retired.push(ticket);
        }
    }

    fn copy_state_mut(&mut self, part: Part) -> &mut CopyState {
        match part {
            Part::Snippet => &mut self.snippet_copy,
            Part::Trigger => &mut self.trigger_copy,
        }
    }

    fn is_empty(&self) -> bool {
        self.snippet.is_none() && self.trigger.is_none()
    }
}

#[derive(Default)]
struct Store {
    next_id: u64,
    next_op: u64,
    items: VecDeque<Item>,
    /// Exports of texts that were dropped while their copy was pending;
    /// the sweeper withdraws them outside the lock.
    to_withdraw: Vec<CopyTicket>,
    /// The batch the sweeper is waiting on right now, outside the lock:
    /// still listed here so `status` never loses sight of it meanwhile.
    in_flight: Vec<CopyTicket>,
    /// Withdrawals whose session had not confirmed ending: those a discard
    /// made (registered before it waits) and those the sweeper's wait did
    /// not see end. Still cancelled, and watched here (never waited on
    /// again) until they end. Bounded; see [`MAX_UNCONFIRMED`].
    unconfirmed: VecDeque<CopyTicket>,
    /// Unconfirmed withdrawals no longer watched because the bound was hit.
    unconfirmed_untracked_total: u64,
}

impl Store {
    /// Watch withdrawals that did not confirm in time, and forget those
    /// that have ended since. Never waits.
    fn track_unconfirmed(&mut self, tickets: impl IntoIterator<Item = CopyTicket>) {
        self.unconfirmed.retain(|ticket| !ticket.is_done());
        for ticket in tickets {
            if ticket.is_done() || self.unconfirmed.contains(&ticket) {
                continue;
            }
            if self.unconfirmed.len() == MAX_UNCONFIRMED {
                self.unconfirmed.pop_front();
                self.unconfirmed_untracked_total += 1;
            }
            self.unconfirmed.push_back(ticket);
        }
    }

    /// Copy sessions that have not been seen to end, wherever the store
    /// keeps them: on items (pending, unconfirmed or retired), queued for
    /// withdrawal, being withdrawn, or watched after an unconfirmed one.
    fn live_sessions(&self) -> usize {
        self.items
            .iter()
            .flat_map(Item::pending_tickets)
            .chain(self.to_withdraw.iter().cloned())
            .chain(self.in_flight.iter().cloned())
            .chain(self.unconfirmed.iter().cloned())
            .filter(|ticket| !ticket.is_done())
            .count()
    }

    /// Copies of texts that are no longer held: cancelled now, while the
    /// text is dropped (cancelling never blocks), and handed to the sweeper
    /// only to wait for them to confirm stopping.
    fn retire(&mut self, tickets: impl IntoIterator<Item = CopyTicket>) {
        for ticket in tickets {
            crate::clipboard::cancel_copy(&ticket);
            self.to_withdraw.push(ticket);
        }
    }

    fn expire(&mut self, now: Instant) {
        let mut withdraw = Vec::new();
        self.items.retain(|item| {
            let keep = now < item.until && !item.is_empty();
            if !keep {
                withdraw.extend(item.pending_tickets());
            }
            keep
        });
        self.retire(withdraw);
    }

    /// Wipe every text whose class `allowed` no longer permits to export.
    fn retain_allowed(&mut self, allowed: &dyn Fn(ClipboardContentClass) -> bool) {
        for item in &mut self.items {
            if item
                .snippet
                .as_ref()
                .is_some_and(|text| !allowed(text.class))
            {
                item.drop_part(Part::Snippet);
            }
            if item
                .trigger
                .as_ref()
                .is_some_and(|text| !allowed(text.class))
            {
                item.drop_part(Part::Trigger);
            }
        }
        self.remove_empty();
    }

    /// Remove items that hold no text; their retired sessions, still
    /// unconfirmed, go to the sweeper.
    fn remove_empty(&mut self) {
        let mut retired = Vec::new();
        self.items.retain_mut(|item| {
            if item.is_empty() {
                retired.append(&mut item.retired);
            }
            !item.is_empty()
        });
        self.retire(retired);
    }

    fn next_expiry(&self) -> Option<Instant> {
        self.items.iter().map(|item| item.until).min()
    }

    fn record(
        &mut self,
        reason: &'static str,
        snippet: Option<ExportableText>,
        trigger: Option<ExportableText>,
        now: Instant,
        window: Duration,
    ) -> Option<u64> {
        if snippet.is_none() && trigger.is_none() {
            return None;
        }
        self.expire(now);
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        while self.items.len() >= MAX_ITEMS {
            if let Some(oldest) = self.items.pop_front() {
                let tickets: Vec<_> = oldest.pending_tickets().collect();
                self.retire(tickets);
            }
        }
        self.items.push_back(Item {
            id,
            reason,
            snippet,
            trigger,
            created: now,
            until: now + window,
            snippet_copy: CopyState::Idle,
            trigger_copy: CopyState::Idle,
            retired: Vec::new(),
            offered_earlier: false,
        });
        Some(id)
    }
}

/// The store and the condition variable its sweeper sleeps on.
struct Shared {
    store: Mutex<Store>,
    changed: Condvar,
}

impl Shared {
    const fn new() -> Self {
        Self {
            store: Mutex::new(Store {
                next_id: 0,
                next_op: 0,
                items: VecDeque::new(),
                to_withdraw: Vec::new(),
                in_flight: Vec::new(),
                unconfirmed: VecDeque::new(),
                unconfirmed_untracked_total: 0,
            }),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Store> {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

static SHARED: Shared = Shared::new();

fn store() -> MutexGuard<'static, Store> {
    SHARED.lock()
}

/// Wipe expired texts without waiting for a reader, and texts organization
/// policy no longer lets the user export. Runs for the life of the process;
/// it sleeps without a timeout while nothing is held. `export_check` loads
/// the policy and returns whether it permits exporting a class.
fn sweep<P, W>(shared: &Shared, recheck: Duration, export_check: P, withdraw: W) -> !
where
    P: Fn() -> Box<dyn Fn(ClipboardContentClass) -> bool>,
    W: Fn(&[CopyTicket]),
{
    loop {
        let held = {
            let mut store = shared.lock();
            store.expire(Instant::now());
            !store.items.is_empty()
        };
        if held {
            // Policy is read without holding the store: it is file I/O.
            let allowed = export_check();
            shared.lock().retain_allowed(&*allowed);
        }
        // A text dropped while its copy was pending (expired, no longer
        // allowed, evicted) must not reach the clipboard late: withdraw
        // its export, outside the lock. All are cancelled at once, before
        // any wait, so a slow one cannot delay the others.
        // The batch stays visible as in flight while it is waited on.
        let tickets = {
            let mut store = shared.lock();
            let tickets = std::mem::take(&mut store.to_withdraw);
            store.in_flight.clone_from(&tickets);
            tickets
        };
        if !tickets.is_empty() {
            withdraw(&tickets);
        }
        let mut store = shared.lock();
        // Those that did not confirm stay watched, without waiting again;
        // in the same critical section, so none is ever out of sight.
        store.in_flight.clear();
        store.track_unconfirmed(tickets);
        let now = Instant::now();
        store.expire(now);
        if !store.to_withdraw.is_empty() {
            continue;
        }
        // Checking and sleeping under one guard: a record() in between
        // cannot be missed, because it notifies while holding the store.
        let next = store
            .next_expiry()
            .or_else(|| (!store.unconfirmed.is_empty()).then(|| now + recheck));
        match next {
            None => drop(
                shared
                    .changed
                    .wait(store)
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            ),
            Some(until) => drop(
                shared
                    .changed
                    .wait_timeout(store, until.saturating_duration_since(now).min(recheck))
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            ),
        }
    }
}

fn organization_export_check() -> Box<dyn Fn(ClipboardContentClass) -> bool> {
    if let crate::clipboard::CopySupport::Unsupported(_) = crate::clipboard::copy_support() {
        return Box::new(|_| false);
    }
    match wayexpand_core::load_organization_policy() {
        Ok(policy) => Box::new(move |class| {
            clipboard_action_allowed(
                &policy,
                class,
                ClipboardAction::ManualSnippetExport {
                    verified_focus: false,
                },
            )
        }),
        // Fail closed: a policy that cannot be read permits nothing.
        Err(_) => Box::new(|_| false),
    }
}

/// Start the process-wide sweeper once. Not in unit tests: they use their
/// own stores, and the real policy file must not decide their outcome.
fn ensure_sweeper() {
    static STARTED: OnceLock<bool> = OnceLock::new();
    if cfg!(test) {
        return;
    }
    let started = *STARTED.get_or_init(|| {
        std::thread::Builder::new()
            .name("wayexpand-recovery-sweep".into())
            .spawn(|| {
                sweep(&SHARED, POLICY_RECHECK, organization_export_check, |tickets| {
                    let _ = crate::clipboard::withdraw_all(tickets, WITHDRAW_WAIT);
                })
            })
            .map_err(|error| {
                tracing::warn!(%error, "could not start the recovery sweeper; recovery is off")
            })
            .is_ok()
    });
    if !started {
        // Without a sweeper nothing would bound how long text is held, so
        // keep none.
        store().items.clear();
    }
}

/// Why an item cannot be copied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LookupError {
    /// No item with that ID (or none at all) is held.
    NotFound,
    /// The item holds no such text: a trigger is kept only for interrupted
    /// output, and a part that was copied successfully is retired.
    PartUnavailable,
}

impl LookupError {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not-found",
            Self::PartUnavailable => "part-unavailable",
        }
    }
}

/// Keep texts for manual recovery and return the item's ID, or `None` when
/// there is nothing to keep (policy forbids export).
pub(crate) fn record(
    reason: &'static str,
    snippet: Option<ExportableText>,
    trigger: Option<ExportableText>,
    now: Instant,
) -> Option<u64> {
    let id = SHARED
        .lock()
        .record(reason, snippet, trigger, now, RECOVERY_WINDOW)?;
    SHARED.changed.notify_all();
    ensure_sweeper();
    // A sweeper that could not start has wiped the store.
    store().items.iter().any(|item| item.id == id).then_some(id)
}

/// A copy of the text for `part` of item `id`, or of the newest item that
/// has it when `id` is `None`. The item keeps its text.
pub(crate) fn get(
    id: Option<u64>,
    part: Part,
    now: Instant,
) -> Result<(u64, ExportableText), LookupError> {
    let mut store = store();
    store.expire(now);
    let item = match id {
        Some(id) => store
            .items
            .iter()
            .find(|item| item.id == id)
            .ok_or(LookupError::NotFound)?,
        None => {
            if store.items.is_empty() {
                return Err(LookupError::NotFound);
            }
            store
                .items
                .iter()
                .rev()
                .find(|item| item.part(part).is_some())
                .ok_or(LookupError::PartUnavailable)?
        }
    };
    let text = item.part(part).ok_or(LookupError::PartUnavailable)?;
    Ok((item.id, text.clone()))
}

/// What [`begin_copy`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyStart {
    /// A new copy operation `op` started; the caller must run it.
    Started(u64),
    /// Operation `op` on this text is still waiting for confirmation. Only
    /// one copy of a text runs at a time, whoever asks (CLI, GUI or a
    /// notification), so the caller starts nothing and reports `op`.
    AlreadyPending(u64),
    /// The item no longer holds that text.
    Gone,
    /// Too many earlier copies of this item, or of all items, are still
    /// stopping (see [`MAX_RETIRED_PER_ITEM`] and [`MAX_LIVE_SESSIONS`]);
    /// nothing was started or cancelled.
    Backpressure,
}

/// Start a copy of `part` of item `id`, unless one is already pending.
/// `ticket` is the copy's cancellation handle, recorded here, before the
/// caller dispatches the copy, so a discard at any later point finds it.
pub(crate) fn begin_copy(id: u64, part: Part, ticket: CopyTicket) -> CopyStart {
    let mut store = store();
    let next = store.next_op.wrapping_add(1).max(1);
    let saturated = store.live_sessions() >= MAX_LIVE_SESSIONS;
    let Some(item) = store.items.iter_mut().find(|item| item.id == id) else {
        return CopyStart::Gone;
    };
    if item.part(part).is_none() {
        return CopyStart::Gone;
    }
    item.settle();
    // settle() above dropped retired sessions that have ended.
    let stopping = item.retired.len();
    match item.copy_state_mut(part) {
        CopyState::Pending { op, .. } => return CopyStart::AlreadyPending(*op),
        // Retrying while an earlier session may still be running: stop
        // that one first (cancelling never blocks), and keep its ticket
        // until it is known to have stopped, so it is never lost track of.
        CopyState::Unconfirmed { ticket, .. } => {
            if saturated || stopping >= MAX_RETIRED_PER_ITEM {
                return CopyStart::Backpressure;
            }
            let ticket = ticket.clone();
            crate::clipboard::cancel_copy(&ticket);
            item.retired.push(ticket);
        }
        CopyState::Idle | CopyState::Failed { .. } => {
            if saturated {
                return CopyStart::Backpressure;
            }
        }
    }
    *item.copy_state_mut(part) = CopyState::Pending {
        op: next,
        ticket: Some(ticket),
    };
    store.next_op = next;
    CopyStart::Started(next)
}

/// Record how copy operation `op` ended: success wipes the text, failure
/// keeps it and marks it failed, or unconfirmed while its session has not
/// been seen to stop. Ignored unless `op` is still the latest
/// operation on that text (a newer copy started since, or the text is
/// gone). Returns whether it was recorded.
pub(crate) fn finish_copy(id: u64, part: Part, op: u64, outcome: Result<(), &'static str>) -> bool {
    let mut store = store();
    let Some(item) = store.items.iter_mut().find(|item| item.id == id) else {
        return false;
    };
    if !matches!(*item.copy_state_mut(part), CopyState::Pending { op: pending, .. } if pending == op)
    {
        return false;
    }
    item.note_exposure();
    match outcome {
        Ok(()) => {
            match part {
                Part::Snippet => item.snippet = None,
                Part::Trigger => item.trigger = None,
            }
            *item.copy_state_mut(part) = CopyState::Idle;
            store.remove_empty();
        }
        Err(reason) => {
            let (next, offered) = match std::mem::take(item.copy_state_mut(part)) {
                // No result is not proof the session stopped: keep its
                // ticket until it is known to have ended.
                CopyState::Pending {
                    ticket: Some(ticket),
                    ..
                } if !ticket.is_done() => (CopyState::Unconfirmed { op, reason, ticket }, false),
                // Ended: its exposure is final now, read before the ticket
                // is forgotten.
                CopyState::Pending {
                    ticket: Some(ticket),
                    ..
                } => (CopyState::Failed { op, reason }, ticket.was_offered()),
                _ => (CopyState::Failed { op, reason }, false),
            };
            *item.copy_state_mut(part) = next;
            item.offered_earlier |= offered;
        }
    }
    true
}

/// Wipe item `id`, or every item when `id` is `None`. Discarding means
/// cancel and erase: returns how many items were removed and the tickets of
/// their pending exports, which the caller must withdraw.
pub(crate) fn discard(id: Option<u64>) -> Discarded {
    let discarded = discard_locked(&mut store(), id);
    // The sweeper rechecks the newly watched withdrawals even if it was
    // sleeping with nothing held.
    if !discarded.tickets.is_empty() {
        SHARED.changed.notify_all();
    }
    discarded
}

fn discard_locked(store: &mut Store, id: Option<u64>) -> Discarded {
    let before = store.items.len();
    let mut tickets = Vec::new();
    let mut offered_earlier = 0;
    store.items.retain_mut(|item| {
        let remove = id.is_none_or(|id| item.id == id);
        if remove {
            item.note_exposure();
            offered_earlier += usize::from(item.offered_earlier);
            tickets.extend(item.pending_tickets());
        }
        !remove
    });
    // Cancelled and watched before the caller waits on them, in the same
    // critical section that dropped their texts, so `status` sees them as
    // unconfirmed from the start until they confirm ending.
    for ticket in &tickets {
        crate::clipboard::cancel_copy(ticket);
    }
    store.track_unconfirmed(tickets.iter().cloned());
    Discarded {
        items: before - store.items.len(),
        tickets,
        offered_earlier,
    }
}

/// What [`discard`] removed.
#[derive(Debug)]
pub(crate) struct Discarded {
    pub(crate) items: usize,
    /// Copies that may still be running; the caller must withdraw them.
    pub(crate) tickets: Vec<CopyTicket>,
    /// Discarded items whose text some copy may have offered on the
    /// clipboard at any time, including copies that have since ended.
    pub(crate) offered_earlier: usize,
}

/// What is held, without any text: IDs, reasons, which parts, and ages.
pub(crate) fn status_json(now: Instant) -> serde_json::Value {
    let mut store = store();
    store.expire(now);
    for item in &mut store.items {
        item.settle();
    }
    let items = store
        .items
        .iter()
        .rev()
        .map(|item| {
            let failure = [&item.snippet_copy, &item.trigger_copy]
                .into_iter()
                .find_map(CopyState::failure);
            serde_json::json!({
                "id": item.id,
                "reason": item.reason,
                "snippet": item.snippet.is_some(),
                "trigger": item.trigger.is_some(),
                "snippet_copy": item.snippet.as_ref().map(|_| item.snippet_copy.as_str()),
                "trigger_copy": item.trigger.as_ref().map(|_| item.trigger_copy.as_str()),
                "copy_failure": failure,
                "age_seconds": now.saturating_duration_since(item.created).as_secs(),
                "expires_in_seconds": item.until.saturating_duration_since(now).as_secs(),
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({
        "items": items,
        "window_seconds": RECOVERY_WINDOW.as_secs(),
        "max_items": MAX_ITEMS,
        "persisted": false,
        "timed_eviction": true,
        "instance": instance(),
    })
}

/// Content-free withdrawal health for `status`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WithdrawalHealth {
    /// Cancelled copies whose session has not confirmed ending, each counted
    /// once: queued for the sweeper, being waited on by it, watched after a
    /// withdrawal (automatic or a discard, registered before any wait), and
    /// kept on items whose text was dropped.
    pub(crate) unconfirmed: usize,
    /// Unconfirmed withdrawals no longer watched because the bound was hit.
    pub(crate) untracked_total: u64,
}

impl WithdrawalHealth {
    /// `degraded` once any withdrawal went unwatched: then zero unconfirmed
    /// does not prove every cancelled session has ended.
    pub(crate) fn tracking(self) -> &'static str {
        if self.untracked_total > 0 {
            "degraded"
        } else {
            "complete"
        }
    }
}

/// See [`WithdrawalHealth`].
pub(crate) fn withdrawal_health() -> WithdrawalHealth {
    let mut store = store();
    store.track_unconfirmed(std::iter::empty());
    let mut seen: Vec<&CopyTicket> = store.unconfirmed.iter().collect();
    let queued = store.to_withdraw.iter().chain(&store.in_flight);
    let retired = store.items.iter().flat_map(|item| item.retired.iter());
    for ticket in queued.chain(retired) {
        if !ticket.is_done() && !seen.contains(&ticket) {
            seen.push(ticket);
        }
    }
    WithdrawalHealth {
        unconfirmed: seen.len(),
        untracked_total: store.unconfirmed_untracked_total,
    }
}

/// Serializes the tests that use the process-wide store.
#[cfg(test)]
pub(crate) fn global_store_test_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
pub(crate) fn clear_for_test() {
    *store() = Store::default();
}

#[cfg(test)]
mod tests {
    fn ticket() -> CopyTicket {
        CopyTicket::new().unwrap()
    }

    use super::*;

    fn text(value: &str) -> Option<ExportableText> {
        Some(ExportableText {
            text: Zeroizing::new(value.into()),
            class: ClipboardContentClass::public_text(),
        })
    }

    /// A private store with its own sweeper, as the daemon runs it.
    fn swept_store(
        recheck: Duration,
        allowed: &'static std::sync::atomic::AtomicBool,
    ) -> &'static Shared {
        let shared: &'static Shared = Box::leak(Box::new(Shared::new()));
        std::thread::spawn(move || {
            sweep(
                shared,
                recheck,
                move || {
                    let allowed = allowed.load(std::sync::atomic::Ordering::SeqCst);
                    Box::new(move |_| allowed)
                },
                |_| {},
            )
        });
        shared
    }

    fn keep(shared: &Shared, value: &str, window: Duration) -> u64 {
        let id = shared
            .lock()
            .record("character", text(value), text(";t"), Instant::now(), window)
            .unwrap();
        shared.changed.notify_all();
        id
    }

    /// Wait for the sweeper, reading the store without expiring anything
    /// ourselves: nothing but the sweeper may wipe here.
    fn held_after_sweep(shared: &Shared, expected: usize) -> Vec<u64> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let ids: Vec<u64> = shared.lock().items.iter().map(|item| item.id).collect();
            if ids.len() == expected || Instant::now() >= deadline {
                return ids;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    // WE-1210-33: discarding a text whose copy is still pending hands back
    // that copy's ticket for withdrawal, and the copy's late outcome is
    // ignored, so it cannot retire or mark anything.
    #[test]
    fn discarding_during_a_pending_copy_withdraws_it() {
        let mut store = Store::default();
        let now = Instant::now();
        let id = store
            .record(
                "interrupted",
                text("secret"),
                text(";t"),
                now,
                RECOVERY_WINDOW,
            )
            .unwrap();
        let ticket = ticket();
        let item = store.items.iter_mut().find(|item| item.id == id).unwrap();
        *item.copy_state_mut(Part::Snippet) = CopyState::Pending {
            op: 5,
            ticket: Some(ticket.clone()),
        };
        assert_eq!(
            item.pending_tickets().collect::<Vec<_>>(),
            vec![ticket.clone()]
        );

        // The same ticket is queued when the text expires or policy wipes it.
        let mut expiring = Store::default();
        let gone = expiring
            .record("character", text("x"), None, now, Duration::from_millis(1))
            .unwrap();
        expiring.items[0].snippet_copy = CopyState::Pending {
            op: 1,
            ticket: Some(ticket.clone()),
        };
        expiring.expire(now + Duration::from_secs(1));
        assert!(expiring.items.iter().all(|item| item.id != gone));
        assert_eq!(expiring.to_withdraw, vec![ticket.clone()]);
        let mut wiped = Store::default();
        wiped.record("character", text("x"), None, now, RECOVERY_WINDOW);
        wiped.items[0].snippet_copy = CopyState::Pending {
            op: 1,
            ticket: Some(ticket.clone()),
        };
        wiped.retain_allowed(&|_| false);
        assert!(wiped.items.is_empty());
        assert_eq!(wiped.to_withdraw, vec![ticket]);
    }

    #[test]
    fn the_sweeper_withdraws_exports_of_texts_it_drops() {
        static ALLOWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        static WITHDRAWN: Mutex<Vec<CopyTicket>> = Mutex::new(Vec::new());
        let shared: &'static Shared = Box::leak(Box::new(Shared::new()));
        std::thread::spawn(move || {
            sweep(
                shared,
                Duration::from_secs(3600),
                || {
                    let allowed = ALLOWED.load(std::sync::atomic::Ordering::SeqCst);
                    Box::new(move |_| allowed)
                },
                |tickets| WITHDRAWN.lock().unwrap().extend_from_slice(tickets),
            )
        });
        let id = keep(shared, "pending at expiry", Duration::from_millis(150));
        let pending = ticket();
        {
            let mut store = shared.lock();
            store.items[0].snippet_copy = CopyState::Pending {
                op: 1,
                ticket: Some(pending.clone()),
            };
        }
        assert_eq!(held_after_sweep(shared, 0), Vec::<u64>::new(), "{id}");
        let deadline = Instant::now() + Duration::from_secs(10);
        while WITHDRAWN.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(*WITHDRAWN.lock().unwrap(), vec![pending]);
    }

    // No notification, GUI, control request or later expansion reads the
    // store here, so only the sweeper can wipe the text.
    #[test]
    fn expired_text_is_wiped_with_no_reader() {
        static ALLOWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        let shared = swept_store(Duration::from_secs(3600), &ALLOWED);
        let short = keep(shared, "short-lived", Duration::from_millis(150));
        let long = keep(shared, "long-lived", Duration::from_secs(3600));
        assert_eq!(held_after_sweep(shared, 1), vec![long]);
        assert_ne!(short, long);
        // The sweeper sleeps without a timeout once the store is empty and
        // still wakes for the next item.
        shared.lock().items.clear();
        let next = keep(shared, "after idle", Duration::from_millis(100));
        assert_eq!(held_after_sweep(shared, 1), vec![next]);
        assert_eq!(held_after_sweep(shared, 0), Vec::<u64>::new());
    }

    #[test]
    fn a_policy_that_stops_permitting_export_wipes_held_text() {
        static ALLOWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
        let shared = swept_store(Duration::from_millis(50), &ALLOWED);
        keep(shared, "held", Duration::from_secs(3600));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            held_after_sweep(shared, 1).len(),
            1,
            "a permitting policy keeps it"
        );
        // Covers both a policy change and a policy file that cannot be read:
        // either way the check permits nothing.
        ALLOWED.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(held_after_sweep(shared, 0), Vec::<u64>::new());
    }

    // WE-1211-10: a copy whose result never came is unconfirmed, not
    // failed: its ticket is kept, so discarding or retrying still withdraws
    // the session, which may yet publish. It reads as failed only once the
    // session is known to have ended.
    #[test]
    fn an_unconfirmed_copy_keeps_its_ticket_until_its_session_ends() {
        let mut store = Store::default();
        let now = Instant::now();
        let id = store
            .record("character", text("secret"), None, now, RECOVERY_WINDOW)
            .unwrap();
        let running = ticket();
        store.items[0].snippet_copy = CopyState::Pending {
            op: 1,
            ticket: Some(running.clone()),
        };
        // finish_copy's rule, applied to this private store.
        let item = &mut store.items[0];
        let state = std::mem::take(&mut item.snippet_copy);
        item.snippet_copy = match state {
            CopyState::Pending {
                ticket: Some(ticket),
                ..
            } if !ticket.is_done() => CopyState::Unconfirmed {
                op: 1,
                reason: "not confirmed",
                ticket,
            },
            other => panic!("{other:?}"),
        };
        assert_eq!(item.snippet_copy.as_str(), "unconfirmed");
        assert_eq!(
            item.pending_tickets().collect::<Vec<_>>(),
            vec![running.clone()]
        );
        // Expiry hands the ticket to the sweeper for withdrawal.
        store.expire(now + RECOVERY_WINDOW);
        assert_eq!(store.to_withdraw, vec![running.clone()], "{id}");
        // Once the session ends, the state settles to failed.
        let mut state = CopyState::Unconfirmed {
            op: 1,
            reason: "not confirmed",
            ticket: running.clone(),
        };
        assert!(!state.settle());
        assert_eq!(state.as_str(), "unconfirmed");
        running.finish_for_test();
        assert!(!state.settle(), "it never offered the text");
        assert_eq!(
            state,
            CopyState::Failed {
                op: 1,
                reason: "not confirmed"
            }
        );
    }

    // WE-1211-18: a copy of a text that expires, is evicted or is no longer
    // allowed is cancelled right then, not when the sweeper gets to it;
    // the sweeper only waits for confirmation.
    #[test]
    fn dropping_a_text_cancels_its_copy_at_once() {
        let now = Instant::now();
        for drop_it in [
            &(|store: &mut Store| store.expire(now + RECOVERY_WINDOW)) as &dyn Fn(&mut Store),
            &|store: &mut Store| store.retain_allowed(&|_| false),
            &|store: &mut Store| {
                for _ in 0..MAX_ITEMS {
                    store.record("character", text("newer"), None, now, RECOVERY_WINDOW);
                }
            },
        ] {
            let mut store = Store::default();
            store
                .record("character", text("secret"), None, now, RECOVERY_WINDOW)
                .unwrap();
            let running = ticket();
            store.items[0].snippet_copy = CopyState::Pending {
                op: 1,
                ticket: Some(running.clone()),
            };
            drop_it(&mut store);
            assert!(running.is_cancelled_for_test(), "cancelled with the text");
            assert_eq!(
                store.to_withdraw,
                vec![running],
                "confirmation is left to the sweeper"
            );
        }
    }

    // WE-1211-15: retrying an unconfirmed copy cancels the earlier session
    // and keeps its ticket; a discard right after, with that session still
    // stalled, withdraws and reports both.
    #[test]
    fn a_retry_keeps_the_unconfirmed_session_for_discard() {
        let _guard = global_store_test_lock();
        clear_for_test();
        let now = Instant::now();
        let id = record("character", text("secret"), None, now).unwrap();
        let stalled = ticket();
        let CopyStart::Started(first) = begin_copy(id, Part::Snippet, stalled.clone()) else {
            panic!("a copy should start");
        };
        assert!(finish_copy(id, Part::Snippet, first, Err("not confirmed")));
        let retry = ticket();
        assert!(matches!(
            begin_copy(id, Part::Snippet, retry.clone()),
            CopyStart::Started(_)
        ));
        assert!(stalled.is_cancelled_for_test());
        let Discarded {
            items: discarded,
            tickets,
            ..
        } = discard(Some(id));
        assert_eq!(discarded, 1);
        assert_eq!(tickets.len(), 2, "the retired session is not lost");
        assert!(tickets.contains(&stalled) && tickets.contains(&retry));
        let summary = crate::clipboard::withdraw_all(&tickets, Duration::ZERO);
        assert_eq!(summary.unconfirmed, 2);

        // A retired session that ended is forgotten.
        let id = record("character", text("again"), None, now).unwrap();
        let ended = ticket();
        let CopyStart::Started(op) = begin_copy(id, Part::Snippet, ended.clone()) else {
            panic!("a copy should start");
        };
        assert!(finish_copy(id, Part::Snippet, op, Err("not confirmed")));
        assert!(matches!(
            begin_copy(id, Part::Snippet, CopyTicket::finished_for_test()),
            CopyStart::Started(_)
        ));
        ended.finish_for_test();
        let _ = status_json(now);
        let tickets = discard(Some(id)).tickets;
        assert!(!tickets.contains(&ended), "{tickets:?}");
        clear_for_test();
    }

    // WE-1211-21: a copy that offered the text and then ended is still
    // reported by a later discard, though its ticket is gone.
    #[test]
    fn a_discard_reports_texts_offered_by_copies_that_ended() {
        let _guard = global_store_test_lock();
        clear_for_test();
        let now = Instant::now();
        let id = record("character", text("secret"), None, now).unwrap();
        let exposed = ticket();
        let CopyStart::Started(op) = begin_copy(id, Part::Snippet, exposed.clone()) else {
            panic!("a copy should start");
        };
        exposed.offer_for_test();
        assert!(finish_copy(id, Part::Snippet, op, Err("not confirmed")));
        assert!(matches!(
            begin_copy(id, Part::Snippet, CopyTicket::finished_for_test()),
            CopyStart::Started(_)
        ));
        exposed.finish_for_test();
        let _ = status_json(now);
        let discarded = discard(Some(id));
        assert!(
            !discarded.tickets.contains(&exposed),
            "its ticket was pruned"
        );
        assert_eq!(discarded.offered_earlier, 1, "but not its exposure");

        let id = record("character", text("never offered"), None, now).unwrap();
        assert_eq!(discard(Some(id)).offered_earlier, 0);
        clear_for_test();
    }

    // WE-1211-26: a session that offers the text and ends just before its
    // ticket is settled is still recorded: exposure is read after it is
    // seen to be done, for active, retired and failed-on-completion copies.
    #[test]
    fn exposure_is_read_after_completion_before_the_ticket_is_forgotten() {
        let late = ticket();
        let mut state = CopyState::Unconfirmed {
            op: 1,
            reason: "not confirmed",
            ticket: late.clone(),
        };
        late.offer_for_test();
        late.finish_for_test();
        assert!(state.settle(), "offered, then ended: counted");

        let mut store = Store::default();
        let now = Instant::now();
        store
            .record("character", text("secret"), None, now, RECOVERY_WINDOW)
            .unwrap();
        let retired = ticket();
        store.items[0].retired.push(retired.clone());
        store.items[0].settle();
        assert!(!store.items[0].offered_earlier);
        retired.offer_for_test();
        retired.finish_for_test();
        store.items[0].settle();
        assert!(store.items[0].retired.is_empty());
        assert!(store.items[0].offered_earlier, "retired, offered, ended");
    }

    // WE-1211-29: when policy drops one part while the other stays, that
    // part's copy is cancelled at once but stays on the item until it ends,
    // so an offer it makes meanwhile is still reported by a later discard.
    #[test]
    fn a_partial_policy_drop_keeps_the_copy_until_its_exposure_is_final() {
        let mut store = Store::default();
        let now = Instant::now();
        let unclassified = Some(ExportableText {
            text: Zeroizing::new("secret".into()),
            class: ClipboardContentClass::default(),
        });
        store
            .record(
                "interrupted",
                unclassified,
                text(";t"),
                now,
                RECOVERY_WINDOW,
            )
            .unwrap();
        let running = ticket();
        store.items[0].snippet_copy = CopyState::Pending {
            op: 1,
            ticket: Some(running.clone()),
        };
        // Its session is already writing the selection when policy now
        // forbids the snippet's class (not the trigger's).
        let (release, publishing) = running.stalled_offer_for_test();
        store.retain_allowed(&|class| class.is_classified());
        assert!(running.is_cancelled_for_test(), "cancelled at once");
        assert_eq!(store.items.len(), 1, "the trigger is still held");
        assert_eq!(store.items[0].retired, vec![running.clone()]);
        // The write completes, then the session sees the cancellation and
        // ends.
        release.send(()).unwrap();
        assert!(publishing.join().unwrap());
        running.finish_for_test();
        store.items[0].settle();
        assert!(store.items[0].retired.is_empty());
        assert!(store.items[0].offered_earlier, "the late offer is recorded");
    }

    // WE-1211-31: withdrawals that did not confirm in time stay watched,
    // bounded, without being waited on again, and are forgotten once they
    // end.
    #[test]
    fn unconfirmed_withdrawals_are_watched_and_bounded() {
        let mut store = Store::default();
        let lingering = ticket();
        store.track_unconfirmed([lingering.clone(), CopyTicket::finished_for_test()]);
        assert_eq!(store.unconfirmed.len(), 1, "an ended one is not watched");
        lingering.finish_for_test();
        store.track_unconfirmed(std::iter::empty());
        assert!(store.unconfirmed.is_empty(), "forgotten once it ended");

        store.track_unconfirmed((0..MAX_UNCONFIRMED + 3).map(|_| ticket()));
        assert_eq!(store.unconfirmed.len(), MAX_UNCONFIRMED);
        assert_eq!(store.unconfirmed_untracked_total, 3);
    }

    // WE-1211-36, -37, -38: every cancelled session that has not confirmed
    // ending is counted once, whether the store watches it after a
    // withdrawal or a discard, or it is kept on an item whose text was
    // dropped; overflow makes tracking degraded.
    #[test]
    fn withdrawal_health_counts_every_cancelled_session_once() {
        let _guard = global_store_test_lock();
        clear_for_test();
        let now = Instant::now();
        let id = record("interrupted", text("secret"), text(";t"), now).unwrap();
        let dropped = ticket();
        {
            let mut store = store();
            let item = store.items.iter_mut().find(|item| item.id == id).unwrap();
            item.snippet_copy = CopyState::Pending {
                op: 1,
                ticket: Some(dropped.clone()),
            };
            item.drop_part(Part::Snippet);
        }
        let discarded = ticket();
        store().track_unconfirmed([discarded.clone(), discarded.clone(), dropped.clone()]);
        let health = withdrawal_health();
        assert_eq!(health.unconfirmed, 2, "each session once");
        assert_eq!(health.tracking(), "complete");
        dropped.finish_for_test();
        discarded.finish_for_test();
        assert_eq!(withdrawal_health().unconfirmed, 0);

        store().unconfirmed_untracked_total = 1;
        assert_eq!(withdrawal_health().tracking(), "degraded");
        clear_for_test();
    }

    // The store is process-global; one test exercises it end to end so
    // parallel tests cannot interleave.
    #[test]
    fn recovery_survives_until_a_successful_copy_or_expiry() {
        let _guard = global_store_test_lock();
        clear_for_test();
        let now = Instant::now();
        assert_eq!(record("character", None, None, now), None);
        let refused = record("character", text("snippet one"), None, now).unwrap();
        let interrupted = record("interrupted", text("snippet two"), text(";trig"), now).unwrap();

        // Reading does not consume: a failed export can be retried.
        for _ in 0..2 {
            let (id, copy) = get(None, Part::Snippet, now).unwrap();
            assert_eq!((id, copy.text.as_str()), (interrupted, "snippet two"));
        }
        let (id, copy) = get(None, Part::Trigger, now).unwrap();
        assert_eq!((id, copy.text.as_str()), (interrupted, ";trig"));
        assert_eq!(
            get(Some(refused), Part::Trigger, now).unwrap_err(),
            LookupError::PartUnavailable
        );

        // Only a successful copy retires a part; the item goes when empty.
        let CopyStart::Started(op) = begin_copy(interrupted, Part::Snippet, ticket()) else {
            panic!("a copy should start");
        };
        assert!(finish_copy(interrupted, Part::Snippet, op, Ok(())));
        assert_eq!(
            get(Some(interrupted), Part::Snippet, now).unwrap_err(),
            LookupError::PartUnavailable
        );
        let CopyStart::Started(op) = begin_copy(interrupted, Part::Trigger, ticket()) else {
            panic!("a copy should start");
        };
        assert!(finish_copy(interrupted, Part::Trigger, op, Ok(())));
        assert_eq!(
            get(Some(interrupted), Part::Snippet, now).unwrap_err(),
            LookupError::NotFound
        );

        // Status never carries text.
        let status = status_json(now).to_string();
        assert!(status.contains("\"reason\":\"character\""));
        assert!(!status.contains("snippet one"));

        // Copy states are reported, and only for texts the item holds.
        let first_ticket = ticket();
        let CopyStart::Started(first) = begin_copy(refused, Part::Snippet, first_ticket.clone())
        else {
            panic!("a copy should start");
        };
        assert_eq!(
            begin_copy(refused, Part::Trigger, ticket()),
            CopyStart::Gone
        );
        // Single flight: a second request while the first is pending, from
        // any client, starts nothing and gets the pending operation.
        assert_eq!(
            begin_copy(refused, Part::Snippet, ticket()),
            CopyStart::AlreadyPending(first)
        );
        let status = status_json(now);
        let item = &status["items"][0];
        assert_eq!(item["id"], refused);
        assert_eq!(item["snippet_copy"], "pending");
        assert!(item["trigger_copy"].is_null());
        // Once it failed, a retry is a new operation, and the first one's
        // late outcome, success or failure, is ignored.
        assert!(finish_copy(refused, Part::Snippet, first, Err("timed out")));
        assert_eq!(
            status_json(now)["items"][0]["snippet_copy"],
            "unconfirmed",
            "its session was never seen to stop"
        );
        // (Its session is known to have exited, so a failure is final.)
        let CopyStart::Started(second) =
            begin_copy(refused, Part::Snippet, CopyTicket::finished_for_test())
        else {
            panic!("a retry should start");
        };
        assert!(
            first_ticket.is_cancelled_for_test(),
            "the retry stopped the unconfirmed session first"
        );
        assert_ne!(first, second);
        assert!(!finish_copy(
            refused,
            Part::Snippet,
            first,
            Err("late failure")
        ));
        assert!(!finish_copy(refused, Part::Snippet, first, Ok(())));
        assert_eq!(status_json(now)["items"][0]["snippet_copy"], "pending");
        assert!(finish_copy(
            refused,
            Part::Snippet,
            second,
            Err("not confirmed")
        ));
        let status = status_json(now);
        assert_eq!(status["items"][0]["snippet_copy"], "failed");
        assert_eq!(status["items"][0]["copy_failure"], "not confirmed");
        // A failed operation is final; only a new copy changes the state.
        assert!(!finish_copy(refused, Part::Snippet, second, Ok(())));
        assert!(get(Some(refused), Part::Snippet, now).is_ok());

        // Bounded, oldest first out.
        for index in 0..MAX_ITEMS {
            record("too-long", text(&format!("filler {index}")), None, now);
        }
        assert_eq!(
            get(Some(refused), Part::Snippet, now).unwrap_err(),
            LookupError::NotFound
        );

        // Expiry and discard wipe.
        assert_eq!(
            get(None, Part::Snippet, now + RECOVERY_WINDOW).unwrap_err(),
            LookupError::NotFound
        );
        let kept = record("too-long", text("kept"), None, now).unwrap();
        record("too-long", text("other"), None, now).unwrap();
        assert_eq!(discard(Some(kept)).items, 1);
        assert_eq!(discard(None).items, 1);
        assert_eq!(
            get(None, Part::Snippet, now).unwrap_err(),
            LookupError::NotFound
        );
        clear_for_test();
    }

    // WE-1211-42: a discard's copies are watched from the moment their text
    // is dropped, before anyone waits on them; queued and in-flight sweeper
    // batches count too, so a status read mid-wait never reports zero.
    #[test]
    fn withdrawals_are_visible_before_and_while_they_are_waited_on() {
        let _guard = global_store_test_lock();
        clear_for_test();
        let now = Instant::now();
        let id = record("interrupted", text("secret"), text(";t"), now).unwrap();
        let pending = ticket();
        {
            let mut store = store();
            let item = store.items.iter_mut().find(|item| item.id == id).unwrap();
            item.snippet_copy = CopyState::Pending {
                op: 1,
                ticket: Some(pending.clone()),
            };
        }
        let discarded = discard(Some(id));
        assert_eq!(discarded.tickets, vec![pending.clone()]);
        assert_eq!(
            withdrawal_health().unconfirmed,
            1,
            "watched before any wait"
        );
        pending.finish_for_test();
        assert_eq!(withdrawal_health().unconfirmed, 0);

        let queued = ticket();
        let in_flight = ticket();
        {
            let mut store = store();
            store.to_withdraw.push(queued.clone());
            store.in_flight.push(in_flight.clone());
        }
        assert_eq!(withdrawal_health().unconfirmed, 2);
        queued.finish_for_test();
        in_flight.finish_for_test();
        clear_for_test();
    }

    // WE-1211-53: retrying while earlier sessions are stalled keeps every
    // ticket, but stops adding new sessions once MAX_RETIRED_PER_ITEM are
    // still stopping, and resumes as soon as one of them ends.
    #[test]
    fn retries_back_off_while_too_many_earlier_copies_are_stopping() {
        let _guard = global_store_test_lock();
        clear_for_test();
        let id = record("interrupted", text("secret"), text(";t"), Instant::now()).unwrap();
        let mut sessions = Vec::new();
        let unconfirm = |ticket: &CopyTicket| {
            let mut store = store();
            let item = store.items.iter_mut().find(|item| item.id == id).unwrap();
            let CopyState::Pending { op, .. } = item.snippet_copy else {
                panic!("expected a pending copy");
            };
            item.snippet_copy = CopyState::Unconfirmed {
                op,
                reason: "no confirmation",
                ticket: ticket.clone(),
            };
        };
        for _ in 0..=MAX_RETIRED_PER_ITEM {
            let ticket = ticket();
            assert!(matches!(
                begin_copy(id, Part::Snippet, ticket.clone()),
                CopyStart::Started(_)
            ));
            unconfirm(&ticket);
            sessions.push(ticket);
        }
        let retired = |id| {
            store()
                .items
                .iter()
                .find(|item| item.id == id)
                .map(|item| item.retired.len())
                .unwrap()
        };
        assert_eq!(retired(id), MAX_RETIRED_PER_ITEM);
        assert_eq!(
            begin_copy(id, Part::Snippet, ticket()),
            CopyStart::Backpressure
        );
        assert_eq!(
            retired(id),
            MAX_RETIRED_PER_ITEM,
            "no ticket dropped or added"
        );

        sessions[0].finish_for_test();
        assert!(matches!(
            begin_copy(id, Part::Snippet, ticket()),
            CopyStart::Started(_)
        ));
        for session in &sessions {
            session.finish_for_test();
        }
        clear_for_test();
    }
    // WX-1227-09: stalled sessions moved off evicted items still count, so
    // repeated eviction cannot grow the store past MAX_LIVE_SESSIONS, and
    // the watch list never has to stop tracking one.
    #[test]
    fn stalled_sessions_of_evicted_items_bound_new_copies_store_wide() {
        let _guard = global_store_test_lock();
        clear_for_test();
        let mut sessions = Vec::new();
        let mut refused = false;
        for _ in 0..(MAX_LIVE_SESSIONS * 2) {
            let id = record("interrupted", text("secret"), text(";t"), Instant::now()).unwrap();
            let mut started = false;
            for part in [Part::Snippet, Part::Trigger] {
                let ticket = ticket();
                match begin_copy(id, part, ticket.clone()) {
                    CopyStart::Started(_) => {
                        started = true;
                        sessions.push(ticket);
                    }
                    CopyStart::Backpressure => refused = true,
                    other => panic!("unexpected {other:?}"),
                }
            }
            if !started {
                break;
            }
        }
        assert!(refused, "new copies must be refused once the store is full");
        let store_view = store();
        assert!(store_view.live_sessions() <= MAX_LIVE_SESSIONS);
        assert_eq!(store_view.unconfirmed_untracked_total, 0);
        drop(store_view);
        assert!(sessions.len() <= MAX_LIVE_SESSIONS);

        // As soon as stalled sessions end, copies start again.
        for session in &sessions {
            session.finish_for_test();
        }
        let id = record("interrupted", text("secret"), None, Instant::now()).unwrap();
        assert!(matches!(
            begin_copy(id, Part::Snippet, ticket()),
            CopyStart::Started(_)
        ));
        clear_for_test();
    }
}
