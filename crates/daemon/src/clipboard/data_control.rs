//! Native `{{clipboard}}` read over `ext-data-control-v1`.
//!
//! wl-clipboard 2.2.1 and older cannot bind this protocol. Where a compositor
//! offers only it (KWin 6), `wl-paste` falls back to mapping its own surface
//! to obtain keyboard focus, which moves focus away from the window the
//! expansion targets, and the output guard then refuses the expansion. Data
//! control needs no focus. Reads use short-lived connections; temporary paste
//! sessions keep a connection alive only while serving/restoring their
//! selection and release superseded offers as ownership changes.

use std::io::Read;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayexpand_core::PasteSelection;

use wayland_client::{
    event_created_child,
    protocol::{wl_callback, wl_registry, wl_seat},
    Connection, Dispatch, EventQueue, QueueHandle,
};
use wayland_protocols::ext::data_control::v1::client::{
    ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
    ext_data_control_manager_v1::ExtDataControlManagerV1,
    ext_data_control_offer_v1::{self, ExtDataControlOfferV1},
    ext_data_control_source_v1::{self, ExtDataControlSourceV1},
};

/// Text types in preference order, matching what `wl-paste --type
/// text/plain;charset=utf-8` accepts.
const TEXT_TYPES: [&str; 5] = [
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "STRING",
    "TEXT",
];
const MAX_OFFERS: usize = 16;
/// Seats bound while choosing one; a session has very few.
const MAX_SEATS: usize = 16;
const MAX_TYPES_PER_OFFER: usize = 64;

pub(super) enum NativeRead {
    /// No Wayland session or no data-control global: use another reader.
    Unsupported,
    /// Data control answered; `None` means there is no usable text.
    Done(Option<String>),
}

#[derive(Default)]
struct State {
    /// Every advertised seat, bound to learn its name and capabilities, so
    /// clipboard access uses the same seat as capture and output.
    seats: Vec<ClipboardSeat>,
    manager: Option<(u32, u32)>,
    next_sync_generation: u64,
    waiting_sync_generation: Option<u64>,
    completed_sync_generation: Option<u64>,
    offers: Vec<(ExtDataControlOfferV1, ClipboardOfferMetadata)>,
    /// `Some(None)` is an empty clipboard; `None` means not reported yet.
    selection: Option<Option<ExtDataControlOfferV1>>,
    /// Incremented whenever the compositor reports a new selection or a
    /// temporary source reports cancellation. Used to reject stale restores.
    selection_generation: u64,
    finished: bool,
    /// Phase marker distinguishes pre-dispatch, in-flight and settled source
    /// requests. Settling remains ambiguous until the sync barrier completes.
    paste_dispatch_phase: Option<Arc<AtomicU8>>,
    /// Requests for data this client offers, tagged by source.
    source_events: Vec<(SourceTag, SourceEvent)>,
    /// The selection this connection reads and replaces. `selection` and
    /// `selection_generation` follow only this one; the other's offers are
    /// destroyed as they are announced.
    target: PasteSelection,
}

struct ClipboardSeat {
    global: u32,
    proxy: wl_seat::WlSeat,
    name: Option<String>,
    has_keyboard: bool,
}

#[derive(Default)]
struct ClipboardOfferMetadata {
    mime_types: Vec<String>,
    truncated: bool,
}

fn record_mime_type(metadata: &mut ClipboardOfferMetadata, mime_type: String) {
    if metadata.mime_types.len() < MAX_TYPES_PER_OFFER {
        metadata.mime_types.push(mime_type);
    } else {
        metadata.truncated = true;
    }
}

/// Which of this client's selection sources an event belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceTag {
    Paste,
    Restore,
    Copy,
}

enum SourceEvent {
    Send {
        mime_type: String,
        fd: OwnedFd,
        dispatch_phase: PasteDispatchPhase,
    },
    Cancelled,
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_seat" if state.seats.len() < MAX_SEATS => {
                    // Version 2 reports the seat's name.
                    let proxy = registry.bind(name, version.min(2), handle, name);
                    state.seats.push(ClipboardSeat {
                        global: name,
                        proxy,
                        name: None,
                        has_keyboard: false,
                    });
                }
                "ext_data_control_manager_v1" => state.manager = Some((name, version)),
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_callback::WlCallback, u64> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        generation: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            acknowledge_sync(state, *generation);
        }
    }
}

impl Dispatch<wl_seat::WlSeat, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(seat) = state.seats.iter_mut().find(|seat| seat.global == *global) else {
            return;
        };
        match event {
            wl_seat::Event::Name { name } => seat.name = Some(name),
            wl_seat::Event::Capabilities { capabilities } => {
                seat.has_keyboard = capabilities
                    .into_result()
                    .is_ok_and(|capabilities| capabilities.contains(wl_seat::Capability::Keyboard));
            }
            _ => {}
        }
    }
}

/// The seat capture and output use (`WAYEXPAND_SEAT`, or the one shared
/// choice made by `select_wayland_seat`), once the seats' names and
/// capabilities have arrived. Never the first advertised seat by default.
fn select_seat(
    connection: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    deadline: Instant,
) -> Result<wl_seat::WlSeat, &'static str> {
    if state.seats.is_empty() {
        return Err(NO_DATA_CONTROL);
    }
    // The globals were bound during the first round trip; their name and
    // capability events follow in the next.
    if !sync_offer_events(connection, queue, state, deadline) {
        return Err("the compositor did not describe its seats");
    }
    let candidates: Vec<_> = state
        .seats
        .iter()
        .map(|seat| wayexpand_core::WaylandSeatCandidate {
            name: seat.name.as_deref(),
            has_keyboard: seat.has_keyboard,
        })
        .collect();
    let preferred = std::env::var("WAYEXPAND_SEAT").ok();
    let index = wayexpand_core::select_wayland_seat(&candidates, preferred.as_deref()).map_err(
        |error| match error {
            wayexpand_core::WaylandSeatSelectionError::NoSeats => NO_DATA_CONTROL,
            wayexpand_core::WaylandSeatSelectionError::PreferredSeatUnavailable => {
                "the configured Wayland seat (WAYEXPAND_SEAT) is unavailable for the clipboard"
            }
            _ => "several Wayland seats could own the clipboard; configure WAYEXPAND_SEAT",
        },
    )?;
    Ok(state.seats[index].proxy.clone())
}

impl Dispatch<ExtDataControlManagerV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ExtDataControlManagerV1,
        _: <ExtDataControlManagerV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlDeviceV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtDataControlDeviceV1,
        event: ext_data_control_device_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_data_control_device_v1::Event::DataOffer { id } => {
                if state.offers.len() >= MAX_OFFERS {
                    // Keep the offer for the current selection. If the
                    // compositor announces a burst before its Selection
                    // event, evict the oldest non-current pending offer to
                    // keep the live proxy count bounded.
                    let selected = state.selection.as_ref().and_then(Option::as_ref);
                    if let Some(index) = state
                        .offers
                        .iter()
                        .position(|(offer, _)| Some(offer) != selected)
                    {
                        let (superseded, _) = state.offers.remove(index);
                        superseded.destroy();
                    }
                }
                if state.offers.len() < MAX_OFFERS {
                    state.offers.push((id, ClipboardOfferMetadata::default()));
                } else {
                    id.destroy();
                }
            }
            ext_data_control_device_v1::Event::Selection { id } => {
                state.selection_event(PasteSelection::Clipboard, id);
            }
            ext_data_control_device_v1::Event::PrimarySelection { id } => {
                state.selection_event(PasteSelection::Primary, id);
            }
            ext_data_control_device_v1::Event::Finished => state.finished = true,
            _ => {}
        }
    }

    event_created_child!(State, ExtDataControlDeviceV1, [
        ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ExtDataControlOfferV1, ()),
    ]);
}

impl State {
    fn selection_event(&mut self, kind: PasteSelection, id: Option<ExtDataControlOfferV1>) {
        if kind != self.target {
            // Not the selection this connection works with: release its
            // offer now instead of letting it fill the offer list.
            if let Some(offer) = id {
                if let Some(index) = self.offers.iter().position(|(known, _)| *known == offer) {
                    self.offers.remove(index);
                }
                offer.destroy();
            }
            return;
        }
        self.selection = Some(id);
        self.selection_generation = self.selection_generation.saturating_add(1);
        let selected = self.selection.clone().flatten();
        prune_offers_to_selection(self, selected.as_ref());
    }
}

/// Set `source` as the target selection of `state`.
fn set_target_selection(
    device: &ExtDataControlDeviceV1,
    target: PasteSelection,
    source: Option<&ExtDataControlSourceV1>,
) {
    match target {
        PasteSelection::Clipboard => device.set_selection(source),
        PasteSelection::Primary => device.set_primary_selection(source),
    }
}

/// Retain only the offer referenced by the latest clipboard selection. A
/// long-lived restoration connection otherwise accumulates one proxy for
/// every selection it has observed until its fixed registry cap is reached.
fn prune_offers_to_selection(state: &mut State, selected: Option<&ExtDataControlOfferV1>) {
    let mut retained = Vec::with_capacity(usize::from(selected.is_some()));
    for (offer, metadata) in state.offers.drain(..) {
        if Some(&offer) == selected {
            retained.push((offer, metadata));
        } else {
            offer.destroy();
        }
    }
    state.offers = retained;
}

impl Dispatch<ExtDataControlOfferV1, ()> for State {
    fn event(
        state: &mut Self,
        offer: &ExtDataControlOfferV1,
        event: ext_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_data_control_offer_v1::Event::Offer { mime_type } = event {
            if let Some((_, metadata)) = state.offers.iter_mut().find(|(known, _)| known == offer) {
                record_mime_type(metadata, mime_type);
            }
        }
    }
}

impl Dispatch<ExtDataControlSourceV1, SourceTag> for State {
    fn event(
        state: &mut Self,
        _: &ExtDataControlSourceV1,
        event: ext_data_control_source_v1::Event,
        tag: &SourceTag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match event {
            ext_data_control_source_v1::Event::Send { mime_type, fd } => SourceEvent::Send {
                mime_type,
                fd,
                dispatch_phase: state
                    .paste_dispatch_phase
                    .as_ref()
                    .map(|phase| PasteDispatchPhase::load(phase))
                    .unwrap_or(PasteDispatchPhase::BeforeDispatch),
            },
            ext_data_control_source_v1::Event::Cancelled => {
                tracing::trace!(source = ?tag, "clipboard data source was cancelled");
                SourceEvent::Cancelled
            }
            _ => return,
        };
        if *tag == SourceTag::Paste && matches!(&event, SourceEvent::Cancelled) {
            state.selection_generation = state.selection_generation.saturating_add(1);
        }
        state.source_events.push((*tag, event));
    }
}

/// Dispatch until `done` holds. Returns false on timeout, a broken connection
/// or an explicitly finished data device; mutating callers must distinguish
/// the latter because clipboard state may already have changed.
fn dispatch_until(
    connection: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    deadline: Instant,
    done: impl Fn(&State) -> bool,
) -> bool {
    loop {
        if state.finished {
            return false;
        }
        if queue.dispatch_pending(state).is_err() {
            return false;
        }
        if state.finished {
            return false;
        }
        if done(state) {
            return true;
        }
        if connection.flush().is_err() {
            return false;
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let timeout = rustix::event::Timespec {
            tv_sec: remaining.as_secs().try_into().unwrap_or(i64::MAX),
            tv_nsec: remaining.subsec_nanos().into(),
        };
        let fd = guard.connection_fd();
        let mut fds = [rustix::event::PollFd::new(
            &fd,
            rustix::event::PollFlags::IN,
        )];
        match rustix::event::poll(&mut fds, Some(&timeout)) {
            Err(rustix::io::Errno::INTR) => continue,
            Ok(0) | Err(_) => return false,
            Ok(_) => {}
        }
        if guard.read().is_err() {
            return false;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyDispatch {
    Events,
    Cancelled,
    DeviceFinished,
    ConnectionFailure,
}

/// Wait indefinitely for either a clipboard event or explicit cancellation.
/// The cancellation eventfd is polled with the Wayland socket, so ownership
/// can be retired promptly without a periodic wakeup interval.
fn dispatch_copy_until(
    connection: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    cancellation: &super::CopyCancellation,
    done: impl Fn(&State) -> bool,
) -> CopyDispatch {
    let cancellation_fd = cancellation.fd();
    loop {
        if cancellation.is_cancelled() {
            return CopyDispatch::Cancelled;
        }
        if state.finished {
            return CopyDispatch::DeviceFinished;
        }
        if queue.dispatch_pending(state).is_err() {
            return CopyDispatch::ConnectionFailure;
        }
        if state.finished {
            return CopyDispatch::DeviceFinished;
        }
        if done(state) {
            return CopyDispatch::Events;
        }
        if connection.flush().is_err() {
            return CopyDispatch::ConnectionFailure;
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let fd = guard.connection_fd();
        let mut fds = [
            rustix::event::PollFd::new(&fd, rustix::event::PollFlags::IN),
            rustix::event::PollFd::new(&*cancellation_fd, rustix::event::PollFlags::IN),
        ];
        match rustix::event::poll(&mut fds, None) {
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return CopyDispatch::ConnectionFailure,
            Ok(_) if fds[1].revents().contains(rustix::event::PollFlags::IN) => {
                return CopyDispatch::Cancelled;
            }
            Ok(_) if fds[0].revents().is_empty() => continue,
            Ok(_) => {
                if guard.read().is_err() {
                    return CopyDispatch::ConnectionFailure;
                }
            }
        }
    }
}

/// Read the selection as text, or report that data control is unavailable.
pub(super) fn read(deadline: Instant, max_bytes: usize) -> NativeRead {
    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return NativeRead::Unsupported;
    }
    let Ok(connection) = Connection::connect_to_env() else {
        return NativeRead::Unsupported;
    };
    let mut queue = connection.new_event_queue();
    let handle = queue.handle();
    let registry = connection.display().get_registry(&handle, ());
    let mut state = State::default();
    if !sync_offer_events(&connection, &mut queue, &mut state, deadline) {
        return NativeRead::Unsupported;
    }
    let Some((manager_name, _)) = state.manager else {
        return NativeRead::Unsupported;
    };
    let Ok(seat) = select_seat(&connection, &mut queue, &mut state, deadline) else {
        return NativeRead::Unsupported;
    };
    let manager: ExtDataControlManagerV1 = registry.bind(manager_name, 1, &handle, ());
    let device = manager.get_data_device(&seat, &handle, ());
    // The compositor announces the current selection right after the device
    // is created. The selection event may be queued before the selected offer's
    // MIME-type events, so don't treat the selection alone as a complete offer.
    let announced = dispatch_until(&connection, &mut queue, &mut state, deadline, |state| {
        state.finished || selection_complete(state)
    });
    let text = if announced {
        receive_text(&connection, &state, deadline, max_bytes)
    } else {
        None
    };
    for (offer, _) in state.offers.drain(..) {
        offer.destroy();
    }
    device.destroy();
    manager.destroy();
    let _ = connection.flush();
    NativeRead::Done(text)
}

/// Asks KDE's Klipper (and compatible clipboard managers) not to record the
/// offered text in clipboard history: snippets can be private.
const SECRET_HINT_TYPE: &str = "x-kde-passwordManagerHint";
const HTML_TYPE: &str = "text/html";

/// Content-free clipboard representation category for trace diagnostics.
/// Never include arbitrary MIME names or payload data in logs.
fn clipboard_mime_class(mime_type: &str) -> &'static str {
    if mime_type == SECRET_HINT_TYPE {
        "secret-hint"
    } else if TEXT_TYPES.contains(&mime_type) {
        "text"
    } else {
        "other"
    }
}

/// Largest previous clipboard selection, all saved representations
/// together, that is saved and restored after a paste. Room for a large
/// screenshot.
const MAX_RESTORE_BYTES: usize = 16 * 1024 * 1024;
/// Copied files, as file managers offer them (Nautilus, Dolphin, Thunar).
const FILE_LIST_TYPES: [&str; 3] = [
    "text/uri-list",
    "x-special/gnome-copied-files",
    "application/x-kde-cutselection",
];
/// Keep serving after a complete clipboard read because clipboard managers
/// can prefetch the temporary offer before the focused application asks for
/// it. Wayland does not identify the requesting client, so the offer must
/// remain available long enough for the target's subsequent request.
const PASTE_GRACE: std::time::Duration = std::time::Duration::from_secs(1);
/// Absolute budget from `Ready` through the final paste request and grace
/// period. Individual MIME requests share this deadline rather than each
/// starting a fresh transaction timeout.
const PASTE_TRANSACTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
pub(super) const OWNERSHIP_CHECK_TIMEOUT: std::time::Duration =
    std::time::Duration::from_millis(250);
/// Read budget for the best-effort snapshot taken when clipboard loss is
/// allowed, so a slow owner cannot use up the whole preparation deadline.
const LOSSY_SNAPSHOT_BUDGET: std::time::Duration = std::time::Duration::from_millis(250);

/// Progress of a paste session, sent to the output worker.
pub(super) enum PasteEvent {
    /// The worker is about to call `set_selection` with the temporary offer.
    /// This event is sent before the request so the caller can distinguish a
    /// confirmed pre-mutation failure from a preparation timeout.
    MutationStarted,
    /// The snippet is now the clipboard selection; press the paste key.
    Ready,
    /// A fresh compositor round trip confirmed the temporary selection still
    /// belongs to this transaction.
    ReadyConfirmed,
    /// Paste mode cannot be used; nothing on the clipboard was changed.
    Unavailable(&'static str),
    /// A complete text payload was written to a reader. The timing is
    /// recorded, but Wayland does not identify the reader or prove that it
    /// was the target application.
    Served(TransferTiming),
    /// A complete read occurred before the post-dispatch barrier. Report it
    /// immediately as unattributed evidence while the worker keeps serving
    /// the temporary offer for a possible later target read.
    DispatchWindowTransfer,
    /// A clipboard reader requested the snippet, but transfer did not finish.
    /// The caller must report an uncertain output result and must not retry.
    TransferFailed(ClipboardTransfer),
    /// A complete transfer occurred while its relation to paste dispatch was
    /// ambiguous; it cannot confirm that the intended application read it.
    DispatchUncertain,
    /// The compositor ended this data-device session. The caller must treat
    /// delivery and restoration as uncertain and retire this session.
    DeviceFinished,
    /// Another clipboard owner replaced the temporary offer. WayExpand leaves
    /// that selection untouched; the original saved selection may not return.
    OwnershipChanged,
    /// A mutation was attempted, but ownership or restoration could not be
    /// confirmed. The caller must not treat this as an unchanged clipboard.
    ClipboardUncertain(&'static str),
    /// The saved clipboard selection could not be confirmed after restoration.
    RestoreFailed,
    /// The saved selection was restored on a best-effort basis (or cleared);
    /// another paste session may start.
    Restored,
}

/// Coordination from the output path. The clipboard worker can be asked for
/// text before the target receives its paste shortcut. The dispatch
/// acknowledgment starts a sync barrier. Requests captured before it
/// completes remain ambiguous; they may be reported only after the barrier
/// and must not start clipboard restoration timing early.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PasteCommand {
    /// Re-sync and confirm that WayExpand still owns the temporary offer
    /// after the caller observed `Ready` and immediately before it erases the
    /// trigger and sends the paste key.
    ConfirmReady,
    PasteDispatched,
    Abort,
}

/// Request timing relative to injection and the compositor ordering barrier.
/// `AfterDispatch` narrows attribution ambiguity; the protocol still cannot
/// prove which client caused a request or whether that client is the target.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PasteDispatchPhase {
    BeforeDispatch = 0,
    Dispatching = 1,
    Settling = 2,
    AfterDispatch = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransferTiming {
    DispatchWindow,
    AfterBarrier,
}

impl PasteDispatchPhase {
    fn load(phase: &AtomicU8) -> Self {
        match phase.load(Ordering::Acquire) {
            1 => Self::Dispatching,
            2 => Self::Settling,
            3 => Self::AfterDispatch,
            _ => Self::BeforeDispatch,
        }
    }
}

#[derive(Default)]
struct PasteDeliveryState {
    dispatched: bool,
    before_shortcut_transfer: bool,
    dispatch_window_transfer: bool,
    ambiguous_transfer: bool,
    /// A reader completed the secret-hint request before the paste key and
    /// no text was read before it: a clipboard manager looked at this offer
    /// and declined it, as KDE's password-manager hint asks.
    secret_hint_screened: bool,
    served_at: Option<Instant>,
}

struct PasteCommandContext<'a> {
    events: &'a std::sync::mpsc::Sender<PasteEvent>,
    delivery: &'a mut PasteDeliveryState,
    connection: &'a Connection,
    queue: &'a mut EventQueue<State>,
    state: &'a mut State,
    dispatch_phase: &'a AtomicU8,
    transaction_deadline: Instant,
    owned_generation: u64,
}

impl PasteDeliveryState {
    /// Mark that the output backend finished sending the paste shortcut and
    /// that the clipboard connection's post-dispatch sync barrier completed.
    /// A read during the dispatch window can be a clipboard manager prefetch;
    /// it cannot start restoration timing or count as delivery evidence.
    fn note_dispatch(&mut self) {
        self.dispatched = true;
    }

    /// Record a complete secret-hint read. Only one before the paste key
    /// counts: it is a clipboard manager deciding about the offer.
    fn note_secret_hint_read(&mut self, dispatch_phase: PasteDispatchPhase) {
        if dispatch_phase == PasteDispatchPhase::BeforeDispatch {
            self.secret_hint_screened = true;
        }
    }

    /// A text read during the dispatch window is attributable to the paste
    /// only when the clipboard manager already declined the offer (it read
    /// the secret hint, and no text, before the paste key) and nothing else
    /// has read or half-read the text since. Fast targets such as Konsole
    /// request the text before the post-dispatch barrier completes, so
    /// without this their genuine paste is reported as unattributable.
    fn screened_dispatch_window_read(&self) -> bool {
        self.secret_hint_screened
            && !self.before_shortcut_transfer
            && !self.dispatch_window_transfer
            && !self.ambiguous_transfer
            && self.served_at.is_none()
    }

    fn note_complete_text_transfer(
        &mut self,
        at: Instant,
        dispatch_phase: PasteDispatchPhase,
    ) -> TransferAttribution {
        match dispatch_phase {
            PasteDispatchPhase::BeforeDispatch => {
                self.before_shortcut_transfer = true;
                TransferAttribution::BeforeShortcut
            }
            PasteDispatchPhase::AfterDispatch if self.dispatched => {
                // Some clients request more than one representation. Keep
                // serving the temporary selection until the last complete
                // post-barrier read has had its grace period.
                self.served_at = Some(at);
                TransferAttribution::AfterBarrier
            }
            PasteDispatchPhase::Dispatching | PasteDispatchPhase::Settling
                if self.screened_dispatch_window_read() =>
            {
                self.served_at = Some(at);
                TransferAttribution::ScreenedDispatchWindow
            }
            PasteDispatchPhase::Dispatching | PasteDispatchPhase::Settling => {
                self.dispatch_window_transfer = true;
                TransferAttribution::DispatchWindow
            }
            PasteDispatchPhase::AfterDispatch => TransferAttribution::Unrelated,
        }
    }

    fn should_report_transfer_failure(&self, dispatch_phase: PasteDispatchPhase) -> bool {
        self.dispatched && dispatch_phase == PasteDispatchPhase::AfterDispatch
    }

    /// The grace period runs only once the post-dispatch barrier completed:
    /// a screened dispatch-window read must not end the session (and restore
    /// the previous clipboard) before the paste shortcut is acknowledged.
    fn grace_elapsed(&self, now: Instant) -> bool {
        self.dispatched
            && self
                .served_at
                .is_some_and(|at| now.saturating_duration_since(at) >= PASTE_GRACE)
    }

    fn dispatch_window_unconfirmed(&self) -> bool {
        self.dispatch_window_transfer && self.served_at.is_none()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransferAttribution {
    Unrelated,
    BeforeShortcut,
    DispatchWindow,
    /// A dispatch-window read after the clipboard manager declined the
    /// offer: the only remaining reader is the paste target.
    ScreenedDispatchWindow,
    AfterBarrier,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PasteTermination {
    InternalAbort,
    ExternalOwnershipChange,
    TransferFailure,
    DispatchUncertain,
    /// The compositor explicitly finished the data device while this paste
    /// transaction was active, so ownership and restoration are uncertain.
    DataDeviceFinished,
    DeadlineExpired,
    Completed,
    ConnectionFailure,
}

fn bypass_restore_for_termination(termination: PasteTermination) -> bool {
    termination == PasteTermination::ExternalOwnershipChange
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipboardSelectionState {
    Unchanged,
    MutationPending,
    Owned,
    OwnershipChanged,
    OwnershipUncertain,
    Restored,
    RestoreFailed,
}

/// Result of writing one clipboard offer to its requesting pipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClipboardTransfer {
    Complete { bytes_written: usize },
    Partial { bytes_written: usize },
    Failed,
    TimedOut,
    Cancelled,
}

/// A data-control device bound on its own Wayland connection.
struct DataDevice {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    manager: ExtDataControlManagerV1,
    device: ExtDataControlDeviceV1,
}

pub(super) const NO_DATA_CONTROL: &str = "the compositor does not offer ext-data-control-v1";
pub(super) const NO_WAYLAND_DISPLAY: &str = "no Wayland display";

/// Whether this session lets the daemon own the clipboard without focus:
/// it needs a Wayland display that offers `ext-data-control-v1` (GNOME's
/// Mutter does not).
pub(super) fn probe_copy_support(deadline: Instant) -> Result<(), &'static str> {
    DataDevice::open(deadline).map(|_| ())
}

impl DataDevice {
    fn open(deadline: Instant) -> Result<Self, &'static str> {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return Err(NO_WAYLAND_DISPLAY);
        }
        let Ok(connection) = Connection::connect_to_env() else {
            return Err("cannot connect to the Wayland display");
        };
        let mut queue = connection.new_event_queue();
        let handle = queue.handle();
        let registry = connection.display().get_registry(&handle, ());
        let mut state = State::default();
        if !sync_offer_events(&connection, &mut queue, &mut state, deadline) {
            return Err("the compositor did not answer");
        }
        let Some((manager_name, _)) = state.manager else {
            return Err(NO_DATA_CONTROL);
        };
        let seat = select_seat(&connection, &mut queue, &mut state, deadline)?;
        let manager: ExtDataControlManagerV1 = registry.bind(manager_name, 1, &handle, ());
        let device = manager.get_data_device(&seat, &handle, ());
        Ok(Self {
            connection,
            queue,
            state,
            manager,
            device,
        })
    }
}

/// Make `text` the clipboard selection at the user's explicit request and
/// keep serving it on this thread until another client takes the clipboard.
/// Unlike a paste, nothing is restored afterwards: the user asked to copy.
pub(super) fn copy_session(
    text: zeroize::Zeroizing<String>,
    abort: super::CopyCancellation,
    result: std::sync::mpsc::SyncSender<super::CopyResult>,
) -> Result<(), &'static str> {
    let DataDevice {
        connection,
        mut queue,
        mut state,
        manager,
        device,
    } = DataDevice::open(Instant::now() + std::time::Duration::from_secs(1))?;
    if abort.is_cancelled() {
        return Ok(());
    }
    let source = manager.create_data_source(&queue.handle(), SourceTag::Copy);
    for mime_type in TEXT_TYPES {
        source.offer(mime_type.to_owned());
    }
    // Publication is decided against withdrawal atomically: one that came
    // first keeps the request from ever being sent; one that comes while it
    // is being written does not wait, and is told the text may have been
    // offered. A write that fails part-way leaves the submission uncertain.
    if !abort.publish(|| {
        device.set_selection(Some(&source));
        match connection.flush() {
            Ok(()) => true,
            // Buffered whole; the next flush (the sync below) sends it.
            Err(wayland_client::backend::WaylandError::Io(error))
                if error.kind() == std::io::ErrorKind::WouldBlock =>
            {
                true
            }
            Err(_) => false,
        }
    }) {
        source.destroy();
        device.destroy();
        manager.destroy();
        let _ = connection.flush();
        return Ok(());
    }
    if !sync_offer_events(
        &connection,
        &mut queue,
        &mut state,
        Instant::now() + OWNERSHIP_CHECK_TIMEOUT,
    ) {
        return Err("the compositor did not accept the clipboard selection");
    }
    if abort.is_cancelled() {
        source.destroy();
        device.destroy();
        manager.destroy();
        let _ = connection.flush();
        return Ok(());
    }
    // A sync callback only proves that the compositor processed our earlier
    // requests. Drain events already queued at that barrier and reject a
    // selection that was cancelled or whose device has already finished
    // before reporting that the copy was established.
    if !dispatch_available(
        &mut queue,
        &mut state,
        Instant::now() + Duration::from_millis(100),
    ) || state.finished
        || state
            .source_events
            .iter()
            .any(|(tag, event)| *tag == SourceTag::Copy && matches!(event, SourceEvent::Cancelled))
    {
        source.destroy();
        device.destroy();
        manager.destroy();
        let _ = connection.flush();
        return Err("clipboard ownership was not retained");
    }
    // Success is reported only if ownership is claimed before any
    // withdrawal; a withdrawal after the claim knows the text was on the
    // clipboard.
    if !abort.claim_ownership() {
        source.destroy();
        device.destroy();
        manager.destroy();
        let _ = connection.flush();
        return if abort.is_cancelled() {
            Ok(())
        } else {
            Err("the clipboard selection could not be submitted cleanly")
        };
    }
    let _ = result.try_send(super::CopyResult::Copied);
    loop {
        if abort.is_cancelled() {
            break;
        }
        let dispatch = dispatch_copy_until(&connection, &mut queue, &mut state, &abort, |state| {
            !state.source_events.is_empty()
        });
        match dispatch {
            CopyDispatch::Events => {}
            CopyDispatch::Cancelled | CopyDispatch::DeviceFinished => break,
            CopyDispatch::ConnectionFailure => return Err("the clipboard connection closed"),
        }
        let mut cancelled = false;
        let batch_deadline = Instant::now() + COPY_EVENT_BATCH_TIMEOUT;
        for (tag, event) in std::mem::take(&mut state.source_events) {
            let abort_requested = abort.is_cancelled();
            if !copy_batch_live(Instant::now(), batch_deadline, abort_requested) {
                cancelled = abort_requested;
                break;
            }
            match (tag, event) {
                (SourceTag::Copy, SourceEvent::Send { fd, .. }) => {
                    let request_deadline =
                        bounded_copy_request_deadline(Instant::now(), batch_deadline);
                    let transfer = write_all_with_deadline_cancelled(
                        fd,
                        text.as_bytes(),
                        request_deadline,
                        || abort.is_cancelled(),
                        Some(&*abort.fd()),
                    );
                    if transfer == ClipboardTransfer::Cancelled {
                        cancelled = true;
                        break;
                    }
                }
                (SourceTag::Copy, SourceEvent::Cancelled) => {
                    cancelled = true;
                    break;
                }
                _ => {}
            }
        }
        if cancelled || state.finished {
            break;
        }
    }
    source.destroy();
    device.destroy();
    manager.destroy();
    let _ = connection.flush();
    Ok(())
}

fn copy_batch_live(now: Instant, deadline: Instant, cancelled: bool) -> bool {
    !cancelled && now < deadline
}

fn bounded_copy_request_deadline(now: Instant, batch_deadline: Instant) -> Instant {
    (now + PASTE_WRITE_TIMEOUT).min(batch_deadline)
}

/// What one paste session offers: the plain text, and optionally an HTML
/// version offered beside it.
pub(super) struct PasteOffer {
    pub(super) text: zeroize::Zeroizing<String>,
    pub(super) html: Option<zeroize::Zeroizing<String>>,
}

/// Run one paste session on this thread: save the current clipboard text,
/// offer `text`, serve the application's request, then restore the saved
/// text and keep serving it until another client takes the clipboard.
/// `abort` stops the session early; restoration is best effort because the
/// protocol has no atomic ownership-conditional selection request.
pub(super) fn paste_session(
    PasteOffer { text, html }: PasteOffer,
    events: std::sync::mpsc::Sender<PasteEvent>,
    commands: std::sync::mpsc::Receiver<PasteCommand>,
    paste_dispatch_phase: Arc<AtomicU8>,
    prepare_deadline: Instant,
    allow_clipboard_loss: bool,
    target: PasteSelection,
) {
    let unavailable = |reason| {
        let _ = events.send(PasteEvent::Unavailable(reason));
    };
    let DataDevice {
        connection,
        mut queue,
        mut state,
        manager,
        device,
    } = match DataDevice::open(prepare_deadline) {
        Ok(opened) => opened,
        Err(reason) => return unavailable(reason),
    };
    state.paste_dispatch_phase = Some(Arc::clone(&paste_dispatch_phase));
    // No device event has been dispatched yet, so every selection event is
    // sorted by this target.
    state.target = target;
    let handle = queue.handle();
    let announced = dispatch_until(
        &connection,
        &mut queue,
        &mut state,
        prepare_deadline,
        |state| state.finished || selection_complete(state),
    );
    if !announced || state.finished {
        return unavailable("the current clipboard selection was not announced");
    }
    // Wait for all offer metadata already queued by the compositor before
    // deciding whether this selection's privacy classification is restorable.
    if !sync_offer_events(&connection, &mut queue, &mut state, prepare_deadline) {
        return unavailable("the clipboard offer metadata could not be read safely");
    }
    if state.finished {
        return unavailable("the current clipboard selection changed while being inspected");
    }
    if selected_offer_metadata_is_incomplete(&state) {
        return unavailable(
            "the clipboard advertises too many MIME types to verify that it can be safely restored",
        );
    }
    // The pipe reads below do not dispatch Wayland events. Save the observed
    // generation so that ownership changes queued while the owner serves the
    // bytes are noticed before we publish our temporary selection.
    let snapshot_generation = state.selection_generation;
    // A selection a password manager marked sensitive is never read,
    // snapshotted or restored. Paste replaces it and then leaves the
    // clipboard empty, so a password left on the clipboard cannot block
    // expansion and is not kept around afterwards.
    let sensitive_selection = selected_offer_has_sensitive_metadata(&state);
    if sensitive_selection {
        tracing::info!(
            "the clipboard holds a selection marked sensitive; it will be cleared, not restored, after paste"
        );
    }
    // A sensitive selection is dropped rather than restored, so its
    // representations (including the hint itself) need not be preservable.
    let unsupported_representation =
        !sensitive_selection && selected_offer_has_unsupported_representation(&state);
    if unsupported_representation && !allow_clipboard_loss {
        return unavailable(
            "the clipboard contains rich or non-text data that temporary paste cannot preserve",
        );
    }
    // With clipboard loss allowed, preservation is best effort: a short read
    // budget leaves time to revalidate, and any failure (unreadable data, a
    // timeout, or a clipboard manager such as Klipper re-announcing the
    // selection) drops the snapshot instead of refusing the paste. Plain
    // text is still restored whenever it can be.
    let snapshot_deadline = if allow_clipboard_loss {
        prepare_deadline.min(Instant::now() + LOSSY_SNAPSHOT_BUDGET)
    } else {
        prepare_deadline
    };
    let mut previous = match state.selection.as_ref() {
        Some(None) => None,
        // A secret is never read; the clipboard is left empty instead.
        Some(Some(_)) if sensitive_selection => None,
        // Only reachable with loss allowed; rich data cannot be rebuilt.
        Some(Some(_)) if unsupported_representation => None,
        Some(Some(_)) => match snapshot_selection(&connection, &state, snapshot_deadline) {
            Some(snapshot) => Some(snapshot),
            None if allow_clipboard_loss => None,
            None => return unavailable("the clipboard holds data that cannot be restored"),
        },
        None => return unavailable("the current clipboard selection was not announced"),
    };
    // Drain events and wait for a compositor sync callback after snapshot
    // acquisition, then re-check privacy metadata of whatever is current.
    // The protocol has no compare-and-set operation, so a final race with a
    // later copy remains.
    if !sync_offer_events(&connection, &mut queue, &mut state, prepare_deadline) {
        return unavailable("the clipboard selection could not be revalidated before replacement");
    }
    if state.finished {
        return unavailable("the clipboard selection changed while it was being inspected");
    }
    if selected_offer_metadata_is_incomplete(&state) {
        return unavailable("the clipboard's current privacy metadata is incomplete");
    }
    // Only the sensitive selection accepted above may be dropped; a newer
    // one was copied after that decision.
    if selected_offer_has_sensitive_metadata(&state)
        && !(sensitive_selection && snapshot_is_current(&state, snapshot_generation))
    {
        return unavailable("the clipboard's current selection is marked sensitive");
    }
    if !snapshot_is_current(&state, snapshot_generation) {
        if !allow_clipboard_loss {
            return unavailable(
                "the clipboard selection changed or could not be revalidated after it was read",
            );
        }
        // Never restore a stale snapshot over a newer selection.
        previous = None;
    }
    for (offer, _) in state.offers.drain(..) {
        offer.destroy();
    }

    let paste_source = manager.create_data_source(&handle, SourceTag::Paste);
    // A formatted replacement is offered first, so applications that read
    // HTML choose it; plain text stays available to every other reader.
    if html.is_some() {
        paste_source.offer(HTML_TYPE.to_owned());
    }
    for mime_type in TEXT_TYPES {
        paste_source.offer(mime_type.to_owned());
    }
    paste_source.offer(SECRET_HINT_TYPE.to_owned());
    let initial_state = ClipboardSelectionState::Unchanged;
    let selection_state = match initial_state {
        ClipboardSelectionState::Unchanged => ClipboardSelectionState::MutationPending,
        state => state,
    };
    debug_assert_eq!(selection_state, ClipboardSelectionState::MutationPending);
    let generation_before_request = state.selection_generation;
    let owned_generation = generation_before_request.saturating_add(1);
    // Publish the transaction boundary before asking the compositor to mutate
    // the selection. If the caller has already gone away, don't mutate at all.
    if events.send(PasteEvent::MutationStarted).is_err() {
        return;
    }
    set_target_selection(&device, target, Some(&paste_source));
    let sync_acknowledged =
        sync_offer_events(&connection, &mut queue, &mut state, prepare_deadline);
    let selection_state = selection_state_after_sync(
        sync_acknowledged,
        paste_source_was_cancelled(&state),
        generation_before_request,
        state.selection_generation,
    );
    match selection_state {
        ClipboardSelectionState::OwnershipUncertain => {
            match confirm_paste_ownership(
                &connection,
                &mut queue,
                &mut state,
                Instant::now() + OWNERSHIP_CHECK_TIMEOUT,
                owned_generation,
            ) {
                ClipboardSelectionState::Owned => {
                    let restored = restore(
                        &connection,
                        &mut queue,
                        &mut state,
                        &manager,
                        &device,
                        previous,
                        &events,
                        Some((owned_generation, &paste_source)),
                    );
                    if restored == ClipboardSelectionState::RestoreFailed {
                        let _ = events.send(PasteEvent::ClipboardUncertain(
                            "clipboard selection changed, but the previous selection could not be restored",
                        ));
                    }
                }
                ClipboardSelectionState::OwnershipChanged => {
                    let _ = events.send(PasteEvent::OwnershipChanged);
                }
                ClipboardSelectionState::OwnershipUncertain => {
                    let _ = events.send(PasteEvent::ClipboardUncertain(
                        "clipboard ownership could not be confirmed after selection setup",
                    ));
                }
                _ => unreachable!("ownership confirmation returned a non-ownership state"),
            }
            return;
        }
        ClipboardSelectionState::OwnershipChanged => {
            let _ = events.send(PasteEvent::OwnershipChanged);
            return;
        }
        ClipboardSelectionState::Owned => {}
        _ => unreachable!("clipboard mutation did not reach an ownership state"),
    }
    let transaction_deadline = Instant::now() + PASTE_TRANSACTION_TIMEOUT;
    if events.send(PasteEvent::Ready).is_err() {
        let _ = restore(
            &connection,
            &mut queue,
            &mut state,
            &manager,
            &device,
            previous,
            &events,
            Some((owned_generation, &paste_source)),
        );
        return;
    }

    // Serve the paste until the worker gives up, another client takes the
    // clipboard, or the grace period after the first request ends.
    let mut delivery = PasteDeliveryState::default();
    let termination = loop {
        if state.finished {
            break PasteTermination::DataDeviceFinished;
        }
        if let Err(termination) = drain_paste_commands(
            &commands,
            &mut PasteCommandContext {
                events: &events,
                delivery: &mut delivery,
                connection: &connection,
                queue: &mut queue,
                state: &mut state,
                dispatch_phase: &paste_dispatch_phase,
                transaction_deadline,
                owned_generation,
            },
        ) {
            break termination;
        }
        if Instant::now() >= transaction_deadline {
            break PasteTermination::DeadlineExpired;
        }
        if delivery.grace_elapsed(Instant::now()) {
            break PasteTermination::Completed;
        }
        let tick =
            (Instant::now() + std::time::Duration::from_millis(20)).min(transaction_deadline);
        let alive = dispatch_until(&connection, &mut queue, &mut state, tick, |state| {
            !state.source_events.is_empty()
        });
        if state.finished {
            break PasteTermination::DataDeviceFinished;
        }
        let mut batch_termination = None;
        for (tag, event) in std::mem::take(&mut state.source_events) {
            match (tag, event) {
                (
                    SourceTag::Paste,
                    SourceEvent::Send {
                        mime_type,
                        fd,
                        dispatch_phase,
                    },
                ) => {
                    if let Err(termination) = drain_paste_commands(
                        &commands,
                        &mut PasteCommandContext {
                            events: &events,
                            delivery: &mut delivery,
                            connection: &connection,
                            queue: &mut queue,
                            state: &mut state,
                            dispatch_phase: &paste_dispatch_phase,
                            transaction_deadline,
                            owned_generation,
                        },
                    ) {
                        batch_termination = Some(termination);
                        break;
                    }
                    if Instant::now() >= transaction_deadline {
                        if delivery.should_report_transfer_failure(dispatch_phase) {
                            let _ = events
                                .send(PasteEvent::TransferFailed(ClipboardTransfer::TimedOut));
                            batch_termination = Some(PasteTermination::TransferFailure);
                        }
                        break;
                    }
                    let payload: &[u8] = match (&html, mime_type.as_str()) {
                        (_, SECRET_HINT_TYPE) => b"secret",
                        (Some(html), HTML_TYPE) => html.as_bytes(),
                        _ => text.as_bytes(),
                    };
                    let mime_class = clipboard_mime_class(&mime_type);
                    tracing::trace!(
                        source = ?tag,
                        mime_class,
                        dispatch_phase = ?dispatch_phase,
                        "clipboard offer request received"
                    );
                    let request_deadline =
                        (Instant::now() + PASTE_WRITE_TIMEOUT).min(transaction_deadline);
                    let transfer = write_all_with_deadline(fd, payload, request_deadline);
                    tracing::trace!(
                        source = ?tag,
                        mime_class,
                        dispatch_phase = ?dispatch_phase,
                        transfer = ?transfer,
                        "clipboard offer response completed"
                    );
                    if mime_type == SECRET_HINT_TYPE {
                        if matches!(transfer, ClipboardTransfer::Complete { .. }) {
                            delivery.note_secret_hint_read(dispatch_phase);
                        }
                    } else {
                        match transfer {
                            ClipboardTransfer::Complete { .. } => {
                                let attribution = delivery
                                    .note_complete_text_transfer(Instant::now(), dispatch_phase);
                                tracing::trace!(
                                    ?attribution,
                                    dispatch_phase = ?dispatch_phase,
                                    "complete clipboard text transfer classified"
                                );
                                if attribution == TransferAttribution::DispatchWindow {
                                    super::note_dispatch_window_transfer();
                                    let _ = events.send(PasteEvent::DispatchWindowTransfer);
                                }
                                let timing = match attribution {
                                    TransferAttribution::BeforeShortcut
                                    | TransferAttribution::Unrelated => None,
                                    TransferAttribution::DispatchWindow
                                    | TransferAttribution::ScreenedDispatchWindow => {
                                        Some(TransferTiming::DispatchWindow)
                                    }
                                    TransferAttribution::AfterBarrier => {
                                        Some(TransferTiming::AfterBarrier)
                                    }
                                };
                                let reportable = matches!(
                                    attribution,
                                    TransferAttribution::AfterBarrier
                                        | TransferAttribution::ScreenedDispatchWindow
                                );
                                if let Some(timing) = timing.filter(|_| reportable) {
                                    let _ = events.send(PasteEvent::Served(timing));
                                }
                            }
                            incomplete => {
                                if matches!(
                                    dispatch_phase,
                                    PasteDispatchPhase::Dispatching | PasteDispatchPhase::Settling
                                ) {
                                    delivery.ambiguous_transfer = true;
                                }
                                if delivery.should_report_transfer_failure(dispatch_phase) {
                                    let _ = events.send(PasteEvent::TransferFailed(incomplete));
                                    // The caller cannot safely replay after the
                                    // trigger may have been erased. Restore the
                                    // prior selection and finish this session.
                                    batch_termination = Some(PasteTermination::TransferFailure);
                                    break;
                                }
                            }
                        }
                    }
                }
                (SourceTag::Paste, SourceEvent::Cancelled) => {
                    batch_termination = Some(PasteTermination::ExternalOwnershipChange);
                    break;
                }
                _ => {}
            }
        }
        if let Some(termination) = batch_termination {
            break termination;
        }
        if !alive && connection.flush().is_err() {
            break PasteTermination::ConnectionFailure;
        }
    };
    if termination == PasteTermination::DataDeviceFinished {
        let _ = events.send(PasteEvent::DeviceFinished);
        paste_source.destroy();
        device.destroy();
        manager.destroy();
        let _ = connection.flush();
        return;
    }
    if termination == PasteTermination::DispatchUncertain
        || ((delivery.ambiguous_transfer || delivery.dispatch_window_unconfirmed())
            && delivery.served_at.is_none())
    {
        let _ = events.send(PasteEvent::DispatchUncertain);
    }
    if bypass_restore_for_termination(termination) {
        // Another client owns the clipboard now; leave it alone.
        paste_source.destroy();
        device.destroy();
        manager.destroy();
        let _ = connection.flush();
        let _ = events.send(PasteEvent::OwnershipChanged);
        return;
    }
    match confirm_paste_ownership(
        &connection,
        &mut queue,
        &mut state,
        Instant::now() + OWNERSHIP_CHECK_TIMEOUT,
        owned_generation,
    ) {
        ClipboardSelectionState::Owned => {
            let restored = restore(
                &connection,
                &mut queue,
                &mut state,
                &manager,
                &device,
                previous,
                &events,
                Some((owned_generation, &paste_source)),
            );
            if restored == ClipboardSelectionState::RestoreFailed {
                tracing::warn!("clipboard restoration could not be confirmed");
            }
        }
        ClipboardSelectionState::OwnershipChanged => {
            paste_source.destroy();
            let _ = events.send(PasteEvent::OwnershipChanged);
        }
        ClipboardSelectionState::OwnershipUncertain => {
            paste_source.destroy();
            let _ = events.send(PasteEvent::ClipboardUncertain(
                "clipboard ownership became uncertain before restoration",
            ));
        }
        _ => unreachable!("clipboard ownership check returned an invalid state"),
    }
}

fn drain_paste_commands(
    commands: &std::sync::mpsc::Receiver<PasteCommand>,
    context: &mut PasteCommandContext<'_>,
) -> Result<(), PasteTermination> {
    loop {
        match commands.try_recv() {
            Ok(PasteCommand::ConfirmReady) => {
                let ownership = confirm_paste_ownership(
                    context.connection,
                    context.queue,
                    context.state,
                    (Instant::now() + OWNERSHIP_CHECK_TIMEOUT).min(context.transaction_deadline),
                    context.owned_generation,
                );
                match ownership {
                    ClipboardSelectionState::Owned => {
                        if context.events.send(PasteEvent::ReadyConfirmed).is_err() {
                            return Err(PasteTermination::InternalAbort);
                        }
                    }
                    ClipboardSelectionState::OwnershipChanged => {
                        return Err(PasteTermination::ExternalOwnershipChange);
                    }
                    ClipboardSelectionState::OwnershipUncertain => {
                        let _ = context.events.send(PasteEvent::ClipboardUncertain(
                            "clipboard ownership could not be reconfirmed before the paste shortcut",
                        ));
                        return Err(PasteTermination::DispatchUncertain);
                    }
                    _ => unreachable!("ownership confirmation returned an invalid state"),
                }
            }
            Ok(PasteCommand::PasteDispatched) => {
                // The sync callback orders already-emitted Wayland events
                // before any later request can be attributed to the paste.
                let deadline =
                    (Instant::now() + OWNERSHIP_CHECK_TIMEOUT).min(context.transaction_deadline);
                if !sync_offer_events(context.connection, context.queue, context.state, deadline) {
                    context.delivery.ambiguous_transfer = true;
                    return Err(PasteTermination::DispatchUncertain);
                }
                context
                    .dispatch_phase
                    .store(PasteDispatchPhase::AfterDispatch as u8, Ordering::Release);
                context.delivery.note_dispatch();
            }
            Ok(PasteCommand::Abort) => return Err(PasteTermination::InternalAbort),
            Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(()),
            // A successful caller drops its sender after `paste_text`
            // returns. Lack of further commands must not cancel the
            // post-dispatch grace period.
            Err(std::sync::mpsc::TryRecvError::Disconnected) => return Ok(()),
        }
    }
}

/// How long one paste or restore request may take to write.
const PASTE_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
/// Bound one dispatched batch even when many clipboard clients are waiting.
const COPY_EVENT_BATCH_TIMEOUT: Duration = Duration::from_secs(2);

fn selection_complete(state: &State) -> bool {
    match state.selection.as_ref() {
        Some(None) => true,
        Some(Some(selected)) => state
            .offers
            .iter()
            .any(|(offer, metadata)| offer == selected && !metadata.mime_types.is_empty()),
        None => false,
    }
}

fn snapshot_is_current(state: &State, snapshot_generation: u64) -> bool {
    !state.finished && state.selection_generation == snapshot_generation
}

fn sync_offer_events(
    connection: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    deadline: Instant,
) -> bool {
    let generation = state.next_sync_generation.wrapping_add(1);
    state.next_sync_generation = generation;
    state.waiting_sync_generation = Some(generation);
    state.completed_sync_generation = None;
    connection.display().sync(&queue.handle(), generation);
    let completed = connection.flush().is_ok()
        && dispatch_until(connection, queue, state, deadline, |state| {
            state.completed_sync_generation == Some(generation)
        });
    if state.waiting_sync_generation == Some(generation) {
        state.waiting_sync_generation = None;
    }
    if state.completed_sync_generation == Some(generation) {
        state.completed_sync_generation = None;
    }
    completed
}

fn acknowledge_sync(state: &mut State, generation: u64) {
    if state.waiting_sync_generation == Some(generation) {
        state.completed_sync_generation = Some(generation);
    }
}

/// Drain every Wayland event currently available without blocking. This is
/// called immediately before a restoration request so queued selection and
/// cancellation events invalidate a stale generation before we act on it.
fn dispatch_available(queue: &mut EventQueue<State>, state: &mut State, deadline: Instant) -> bool {
    loop {
        if !dispatch_is_live(Instant::now(), deadline, state.finished) {
            return false;
        }
        if queue.dispatch_pending(state).is_err() {
            return false;
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let fd = guard.connection_fd();
        let timeout = rustix::event::Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let mut fds = [rustix::event::PollFd::new(
            &fd,
            rustix::event::PollFlags::IN,
        )];
        match rustix::event::poll(&mut fds, Some(&timeout)) {
            Err(rustix::io::Errno::INTR) => continue,
            Ok(0) => return true,
            Err(_) => return false,
            Ok(_) => {
                if guard.read().is_err() {
                    return false;
                }
            }
        }
    }
}

fn dispatch_is_live(now: Instant, deadline: Instant, finished: bool) -> bool {
    !finished && now < deadline
}

fn restore_wait_should_wake(state: &State) -> bool {
    state.finished || !state.source_events.is_empty()
}

/// Confirm the temporary source remains the current selection. A completed
/// Wayland sync orders the selection request before source cancellation
/// events we inspect here; a failed sync leaves ownership unknown.
fn confirm_paste_ownership(
    connection: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    deadline: Instant,
    expected_generation: u64,
) -> ClipboardSelectionState {
    if !sync_offer_events(connection, queue, state, deadline) {
        ClipboardSelectionState::OwnershipUncertain
    } else {
        paste_ownership_after_sync(state, expected_generation)
    }
}

fn paste_ownership_after_sync(state: &State, expected_generation: u64) -> ClipboardSelectionState {
    if state.finished {
        ClipboardSelectionState::OwnershipUncertain
    } else if paste_source_was_cancelled(state) || state.selection_generation > expected_generation
    {
        ClipboardSelectionState::OwnershipChanged
    } else if state.selection_generation == expected_generation {
        ClipboardSelectionState::Owned
    } else {
        ClipboardSelectionState::OwnershipUncertain
    }
}

fn paste_source_was_cancelled(state: &State) -> bool {
    state
        .source_events
        .iter()
        .any(|(tag, event)| *tag == SourceTag::Paste && matches!(event, SourceEvent::Cancelled))
}

fn selection_state_after_sync(
    sync_acknowledged: bool,
    source_cancelled: bool,
    generation_before_request: u64,
    generation_after_sync: u64,
) -> ClipboardSelectionState {
    if !sync_acknowledged {
        ClipboardSelectionState::OwnershipUncertain
    } else if source_cancelled {
        ClipboardSelectionState::OwnershipChanged
    } else if generation_before_request < u64::MAX
        && generation_after_sync == generation_before_request + 1
    {
        ClipboardSelectionState::Owned
    } else if generation_after_sync > generation_before_request.saturating_add(1) {
        ClipboardSelectionState::OwnershipChanged
    } else {
        ClipboardSelectionState::OwnershipUncertain
    }
}

fn selected_offer_has_sensitive_metadata(state: &State) -> bool {
    let Some(Some(selected)) = state.selection.as_ref() else {
        return false;
    };
    state
        .offers
        .iter()
        .find(|(offer, _)| offer == selected)
        .is_some_and(|(_, metadata)| has_sensitive_privacy_metadata(&metadata.mime_types))
}

fn selected_offer_metadata_is_incomplete(state: &State) -> bool {
    let Some(Some(selected)) = state.selection.as_ref() else {
        return false;
    };
    offer_metadata_is_incomplete(
        state
            .offers
            .iter()
            .find(|(offer, _)| offer == selected)
            .map(|(_, metadata)| metadata),
    )
}

fn offer_metadata_is_incomplete(metadata: Option<&ClipboardOfferMetadata>) -> bool {
    metadata.is_none_or(|metadata| metadata.truncated)
}

fn has_sensitive_privacy_metadata(mime_types: &[String]) -> bool {
    mime_types
        .iter()
        .any(|mime_type| mime_type == SECRET_HINT_TYPE)
}

fn selected_offer_has_unsupported_representation(state: &State) -> bool {
    let Some(Some(selected)) = state.selection.as_ref() else {
        return false;
    };
    state
        .offers
        .iter()
        .find(|(offer, _)| offer == selected)
        .is_some_and(|(_, metadata)| has_unsupported_representation(&metadata.mime_types))
}

/// Representations the snapshot saves and restoration re-offers. Auxiliary
/// browser and X11 targets accepted by `has_unsupported_representation`
/// (HTML context, private URLs, SAVE_TARGETS, COMPOUND_TEXT) are dropped:
/// they add no content beyond the text and HTML kept here.
fn is_restorable_mime_type(mime_type: &str) -> bool {
    mime_type == "text/html"
        || TEXT_TYPES.contains(&mime_type)
        || FILE_LIST_TYPES.contains(&mime_type)
}

fn is_image_type(mime_type: &str) -> bool {
    mime_type.starts_with("image/")
}

/// The representations a snapshot of an offer with `mime_types` saves, in
/// offer order: text, HTML, file lists and every image format. Image
/// formats are not interchangeable (an animated GIF or an SVG is more than
/// its PNG rendering), so all of them are saved, or the snapshot fails and
/// paste is refused unless clipboard loss is allowed.
fn representations_to_save(mime_types: &[String]) -> Vec<&str> {
    let mut saved: Vec<&str> = Vec::new();
    for mime in mime_types {
        let wanted = is_restorable_mime_type(mime) || is_image_type(mime);
        if wanted && !saved.contains(&mime.as_str()) {
            saved.push(mime);
        }
    }
    saved
}

fn has_unsupported_representation(mime_types: &[String]) -> bool {
    mime_types.iter().any(|mime_type| {
        !is_image_type(mime_type)
            && !FILE_LIST_TYPES.contains(&mime_type.as_str())
            && !matches!(
                mime_type.as_str(),
                "text/html"
                    | "text/_moz_htmlcontext"
                    | "text/_moz_htmlinfo"
                    | "COMPOUND_TEXT"
                    | "text/x-moz-url-priv"
                    | "SAVE_TARGETS"
            )
            && !TEXT_TYPES.contains(&mime_type.as_str())
    })
}

/// Best-effort restoration: Wayland data-control has no compare-and-set
/// selection operation. Process queued ownership events and compare the
/// selection generation immediately before requesting the saved selection,
/// then keep serving it until another client takes the clipboard. A new
/// selection can still race the request after that check.
#[allow(clippy::too_many_arguments)]
fn restore(
    connection: &Connection,
    queue: &mut EventQueue<State>,
    state: &mut State,
    manager: &ExtDataControlManagerV1,
    device: &ExtDataControlDeviceV1,
    previous: Option<ClipboardSnapshot>,
    events: &std::sync::mpsc::Sender<PasteEvent>,
    expected_owner: Option<(u64, &ExtDataControlSourceV1)>,
) -> ClipboardSelectionState {
    let handle = queue.handle();
    if let Some((expected_generation, _)) = expected_owner {
        if !dispatch_available(queue, state, Instant::now() + OWNERSHIP_CHECK_TIMEOUT)
            || state.finished
        {
            let _ = events.send(PasteEvent::ClipboardUncertain(
                "clipboard ownership could not be checked immediately before restoration",
            ));
            return ClipboardSelectionState::OwnershipUncertain;
        }
        if state.selection_generation != expected_generation || paste_source_was_cancelled(state) {
            let _ = events.send(PasteEvent::OwnershipChanged);
            return ClipboardSelectionState::OwnershipChanged;
        }
    }
    let Some(previous) = previous else {
        set_target_selection(device, state.target, None);
        let restored = sync_offer_events(
            connection,
            queue,
            state,
            Instant::now() + OWNERSHIP_CHECK_TIMEOUT,
        );
        if let Some((_, source)) = expected_owner {
            source.destroy();
        }
        if restored {
            let _ = events.send(PasteEvent::Restored);
            return ClipboardSelectionState::Restored;
        }
        let _ = events.send(PasteEvent::RestoreFailed);
        return ClipboardSelectionState::RestoreFailed;
    };
    let source = manager.create_data_source(&handle, SourceTag::Restore);
    for (mime_type, _) in &previous {
        source.offer(mime_type.to_owned());
    }
    set_target_selection(device, state.target, Some(&source));
    let confirmed = sync_offer_events(
        connection,
        queue,
        state,
        Instant::now() + OWNERSHIP_CHECK_TIMEOUT,
    );
    if let Some((_, expected_source)) = expected_owner {
        expected_source.destroy();
    }
    if !confirmed || state.finished || restore_source_was_cancelled(state) {
        source.destroy();
        let _ = events.send(PasteEvent::RestoreFailed);
        return ClipboardSelectionState::RestoreFailed;
    }
    let _ = events.send(PasteEvent::Restored);
    loop {
        // Wake up periodically only to notice a dead connection.
        let tick = Instant::now() + std::time::Duration::from_secs(60);
        let alive = dispatch_until(connection, queue, state, tick, restore_wait_should_wake);
        for (tag, event) in std::mem::take(&mut state.source_events) {
            match (tag, event) {
                (SourceTag::Restore, SourceEvent::Send { mime_type, fd, .. }) => {
                    let Some((_, data)) = previous.iter().find(|(name, _)| name == &mime_type)
                    else {
                        continue;
                    };
                    let transfer = write_all_with_deadline(
                        fd,
                        &data[..],
                        Instant::now() + PASTE_WRITE_TIMEOUT,
                    );
                    if !matches!(transfer, ClipboardTransfer::Complete { .. }) {
                        tracing::warn!(
                            ?transfer,
                            "restored clipboard content was not fully served"
                        );
                    }
                }
                (SourceTag::Restore, SourceEvent::Cancelled) => {
                    source.destroy();
                    let _ = connection.flush();
                    return ClipboardSelectionState::Restored;
                }
                _ => {}
            }
        }
        if state.finished {
            source.destroy();
            let _ = connection.flush();
            let _ = events.send(PasteEvent::RestoreFailed);
            return ClipboardSelectionState::RestoreFailed;
        }
        if !alive && connection.flush().is_err() {
            return ClipboardSelectionState::RestoreFailed;
        }
    }
}

fn restore_source_was_cancelled(state: &State) -> bool {
    state
        .source_events
        .iter()
        .any(|(tag, event)| *tag == SourceTag::Restore && matches!(event, SourceEvent::Cancelled))
}

/// Write `bytes` to a requesting client's pipe, giving up at `deadline` so
/// a client that never reads cannot stall the session.
fn write_all_with_deadline(fd: OwnedFd, bytes: &[u8], deadline: Instant) -> ClipboardTransfer {
    write_all_with_deadline_cancelled(fd, bytes, deadline, || false, None)
}

fn write_all_with_deadline_cancelled(
    fd: OwnedFd,
    mut bytes: &[u8],
    deadline: Instant,
    mut cancelled: impl FnMut() -> bool,
    cancellation_fd: Option<&OwnedFd>,
) -> ClipboardTransfer {
    use std::io::Write;
    if cancelled() {
        return ClipboardTransfer::Cancelled;
    }
    if rustix::fs::fcntl_setfl(&fd, rustix::fs::OFlags::NONBLOCK).is_err() {
        return ClipboardTransfer::Failed;
    }
    let mut file = std::fs::File::from(fd);
    let total_bytes = bytes.len();
    while !bytes.is_empty() {
        if cancelled() {
            return ClipboardTransfer::Cancelled;
        }
        if Instant::now() >= deadline {
            return ClipboardTransfer::TimedOut;
        }
        match file.write(bytes) {
            Ok(0) => {
                return if bytes.len() < total_bytes {
                    ClipboardTransfer::Partial {
                        bytes_written: total_bytes - bytes.len(),
                    }
                } else {
                    ClipboardTransfer::Failed
                };
            }
            Ok(count) => {
                bytes = &bytes[count..];
                if let Some(outcome) =
                    write_progress_outcome(bytes.len(), total_bytes, Instant::now() >= deadline)
                {
                    return outcome;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return ClipboardTransfer::TimedOut;
                }
                let timeout = rustix::event::Timespec {
                    tv_sec: remaining.as_secs().try_into().unwrap_or(i64::MAX),
                    tv_nsec: remaining.subsec_nanos().into(),
                };
                let mut fds = Vec::with_capacity(2);
                fds.push(rustix::event::PollFd::new(
                    &file,
                    rustix::event::PollFlags::OUT,
                ));
                if let Some(cancellation_fd) = cancellation_fd {
                    fds.push(rustix::event::PollFd::new(
                        cancellation_fd,
                        rustix::event::PollFlags::IN,
                    ));
                }
                match rustix::event::poll(&mut fds, Some(&timeout)) {
                    Err(rustix::io::Errno::INTR) => {}
                    Ok(0) if Instant::now() >= deadline => return ClipboardTransfer::TimedOut,
                    Ok(0) => {}
                    Err(_) => {
                        return if bytes.len() < total_bytes {
                            ClipboardTransfer::Partial {
                                bytes_written: total_bytes - bytes.len(),
                            }
                        } else {
                            ClipboardTransfer::Failed
                        };
                    }
                    Ok(_)
                        if fds.len() > 1
                            && fds[1].revents().contains(rustix::event::PollFlags::IN) =>
                    {
                        return ClipboardTransfer::Cancelled;
                    }
                    Ok(_) => {}
                }
            }
            Err(_) => {
                return if bytes.len() < total_bytes {
                    ClipboardTransfer::Partial {
                        bytes_written: total_bytes - bytes.len(),
                    }
                } else {
                    ClipboardTransfer::Failed
                };
            }
        }
    }
    ClipboardTransfer::Complete {
        bytes_written: total_bytes,
    }
}

fn write_progress_outcome(
    bytes_remaining: usize,
    total_bytes: usize,
    deadline_expired: bool,
) -> Option<ClipboardTransfer> {
    if bytes_remaining == 0 {
        Some(ClipboardTransfer::Complete {
            bytes_written: total_bytes,
        })
    } else if deadline_expired {
        Some(ClipboardTransfer::TimedOut)
    } else {
        None
    }
}

fn receive_text(
    connection: &Connection,
    state: &State,
    deadline: Instant,
    max_bytes: usize,
) -> Option<String> {
    let offer = state.selection.as_ref()?.as_ref()?;
    let types = &state
        .offers
        .iter()
        .find(|(known, _)| known == offer)?
        .1
        .mime_types;
    let mime_type = TEXT_TYPES
        .iter()
        .find(|wanted| types.iter().any(|offered| offered == *wanted))?;
    receive_representation(connection, offer, mime_type, deadline, max_bytes)
}

type ClipboardSnapshot = Vec<(String, zeroize::Zeroizing<Vec<u8>>)>;

fn snapshot_selection(
    connection: &Connection,
    state: &State,
    deadline: Instant,
) -> Option<ClipboardSnapshot> {
    let selected = state.selection.as_ref()?.as_ref()?;
    let (_, metadata) = state.offers.iter().find(|(offer, _)| offer == selected)?;
    let mut snapshot = Vec::new();
    let mut remaining = MAX_RESTORE_BYTES;
    for mime in representations_to_save(&metadata.mime_types) {
        let data = receive_bytes(connection, selected, mime, deadline, remaining)?;
        remaining -= data.len();
        snapshot.push((mime.to_owned(), data));
    }
    (!snapshot.is_empty()).then_some(snapshot)
}

fn receive_representation(
    connection: &Connection,
    offer: &ExtDataControlOfferV1,
    mime_type: &str,
    deadline: Instant,
    max_bytes: usize,
) -> Option<String> {
    let mut bytes = receive_bytes(connection, offer, mime_type, deadline, max_bytes)?;
    String::from_utf8(std::mem::take(&mut *bytes)).ok()
}

fn receive_bytes(
    connection: &Connection,
    offer: &ExtDataControlOfferV1,
    mime_type: &str,
    deadline: Instant,
    max_bytes: usize,
) -> Option<zeroize::Zeroizing<Vec<u8>>> {
    let (reader, writer) = std::io::pipe().ok()?;
    offer.receive(mime_type.to_owned(), std::os::fd::AsFd::as_fd(&writer));
    connection.flush().ok()?;
    // Only the clipboard owner may hold the write end, or EOF never comes.
    drop(writer);
    read_bytes_until_eof(OwnedFd::from(reader), deadline, max_bytes)
}

#[cfg(test)]
fn read_until_eof(fd: OwnedFd, deadline: Instant, max_bytes: usize) -> Option<String> {
    let mut bytes = read_bytes_until_eof(fd, deadline, max_bytes)?;
    String::from_utf8(std::mem::take(&mut *bytes)).ok()
}

/// Read a representation, never more than `max_bytes`. The bytes are
/// wiped when dropped, including after a read that fails part-way.
fn read_bytes_until_eof(
    fd: OwnedFd,
    deadline: Instant,
    max_bytes: usize,
) -> Option<zeroize::Zeroizing<Vec<u8>>> {
    rustix::fs::fcntl_setfl(&fd, rustix::fs::OFlags::NONBLOCK).ok()?;
    let mut file = std::fs::File::from(fd);
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    let mut buffer = [0_u8; 8192];
    loop {
        if Instant::now() >= deadline {
            return None;
        }
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                bytes.extend_from_slice(&buffer[..count]);
                if bytes.len() > max_bytes {
                    return None;
                }
                if Instant::now() >= deadline {
                    return None;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return None;
                }
                let timeout = rustix::event::Timespec {
                    tv_sec: remaining.as_secs().try_into().unwrap_or(i64::MAX),
                    tv_nsec: remaining.subsec_nanos().into(),
                };
                let mut fds = [rustix::event::PollFd::new(
                    &file,
                    rustix::event::PollFlags::IN,
                )];
                match rustix::event::poll(&mut fds, Some(&timeout)) {
                    Err(rustix::io::Errno::INTR) => {}
                    Ok(0) | Err(_) => return None,
                    Ok(_) => {}
                }
            }
            Err(_) => return None,
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::Duration;

    #[test]
    fn dispatch_window_transfers_remain_uncertain_until_after_barrier() {
        let start = Instant::now();
        let mut delivery = PasteDeliveryState::default();

        assert_eq!(
            delivery.note_complete_text_transfer(start, PasteDispatchPhase::BeforeDispatch),
            TransferAttribution::BeforeShortcut
        );
        assert!(delivery.served_at.is_none());
        assert!(!delivery.grace_elapsed(start + PASTE_GRACE * 2));

        // A clipboard manager can prefetch while the paste key is still
        // being sent. It is ambiguous, so it neither proves delivery nor
        // starts restoration timing.
        assert_eq!(
            delivery.note_complete_text_transfer(
                start + Duration::from_millis(100),
                PasteDispatchPhase::Dispatching
            ),
            TransferAttribution::DispatchWindow
        );
        assert!(delivery.dispatch_window_transfer);
        assert!(delivery.served_at.is_none());
        assert!(delivery.dispatch_window_unconfirmed());
        delivery.note_dispatch();
        assert!(delivery.served_at.is_none());
        assert!(delivery.dispatch_window_unconfirmed());

        // Settling reads are likewise complete dispatch-window transfers.
        let mut settling_delivery = PasteDeliveryState::default();
        let settling_at = start + Duration::from_millis(400);
        assert_eq!(
            settling_delivery
                .note_complete_text_transfer(settling_at, PasteDispatchPhase::Settling),
            TransferAttribution::DispatchWindow
        );
        assert!(settling_delivery.served_at.is_none());

        // A request queued before the barrier can be dispatched from the
        // Wayland event queue only after the barrier callback runs. It still
        // retains its pre-barrier classification and remains uncertain.
        let mut queued_delivery = PasteDeliveryState::default();
        queued_delivery.note_dispatch();
        let queued_transfer_at = start + Duration::from_millis(425);
        assert_eq!(
            queued_delivery
                .note_complete_text_transfer(queued_transfer_at, PasteDispatchPhase::Settling),
            TransferAttribution::DispatchWindow
        );
        assert!(queued_delivery.dispatch_window_unconfirmed());
        assert!(queued_delivery.served_at.is_none());

        // A request captured after the barrier starts (and subsequent
        // complete reads extend) its own grace timer.
        let mut after_barrier_delivery = PasteDeliveryState::default();
        after_barrier_delivery.note_dispatch();
        let dispatched_at = start + Duration::from_millis(450);
        let target_read_at = dispatched_at + Duration::from_millis(50);
        assert_eq!(
            after_barrier_delivery
                .note_complete_text_transfer(target_read_at, PasteDispatchPhase::AfterDispatch),
            TransferAttribution::AfterBarrier
        );
        assert_eq!(after_barrier_delivery.served_at, Some(target_read_at));
        assert!(!after_barrier_delivery.dispatch_window_unconfirmed());
        assert!(!after_barrier_delivery
            .grace_elapsed(target_read_at + PASTE_GRACE - Duration::from_millis(1)));
        assert!(after_barrier_delivery.grace_elapsed(target_read_at + PASTE_GRACE));

        let later_read_at = target_read_at + PASTE_GRACE - Duration::from_millis(20);
        assert_eq!(
            after_barrier_delivery
                .note_complete_text_transfer(later_read_at, PasteDispatchPhase::AfterDispatch),
            TransferAttribution::AfterBarrier
        );
        assert!(!after_barrier_delivery
            .grace_elapsed(later_read_at + PASTE_GRACE - Duration::from_millis(1)));
        assert!(after_barrier_delivery.grace_elapsed(later_read_at + PASTE_GRACE));
    }

    /// KDE's clipboard manager reads the secret hint, sees "secret" and
    /// skips the text, all before the paste key; Konsole then reads the
    /// text before the post-dispatch barrier completes (traced on Plasma
    /// 6.6). That single read is the paste, not an unattributable one.
    #[test]
    fn a_dispatch_window_read_after_the_manager_declined_the_offer_is_the_paste() {
        let start = Instant::now();
        for phase in [
            PasteDispatchPhase::Dispatching,
            PasteDispatchPhase::Settling,
        ] {
            let mut delivery = PasteDeliveryState::default();
            delivery.note_secret_hint_read(PasteDispatchPhase::BeforeDispatch);
            let read_at = start + Duration::from_millis(30);
            assert_eq!(
                delivery.note_complete_text_transfer(read_at, phase),
                TransferAttribution::ScreenedDispatchWindow
            );
            assert_eq!(delivery.served_at, Some(read_at));
            assert!(!delivery.dispatch_window_unconfirmed());
            // Grace starts only once the barrier has completed.
            assert!(!delivery.grace_elapsed(read_at + PASTE_GRACE * 2));
            delivery.note_dispatch();
            assert!(delivery.grace_elapsed(read_at + PASTE_GRACE));
            // A second representation read in the window is not attributed
            // again, and does not undo the first attribution.
            assert_eq!(
                delivery.note_complete_text_transfer(read_at, phase),
                TransferAttribution::DispatchWindow
            );
            assert!(!delivery.dispatch_window_unconfirmed());
        }
    }

    /// Without the manager's evidence, the window stays unattributable.
    #[test]
    fn a_dispatch_window_read_stays_unattributed_without_the_screening_evidence() {
        let at = Instant::now();
        // No hint read at all (no hint-aware manager, or none reacted).
        let mut delivery = PasteDeliveryState::default();
        assert_eq!(
            delivery.note_complete_text_transfer(at, PasteDispatchPhase::Settling),
            TransferAttribution::DispatchWindow
        );
        assert!(delivery.dispatch_window_unconfirmed());

        // The hint was read only after the paste key: not a manager's
        // decision before the paste.
        let mut delivery = PasteDeliveryState::default();
        delivery.note_secret_hint_read(PasteDispatchPhase::Dispatching);
        assert_eq!(
            delivery.note_complete_text_transfer(at, PasteDispatchPhase::Settling),
            TransferAttribution::DispatchWindow
        );

        // Someone also read the text before the paste key: a manager that
        // ignores the hint exists, so a window read may be it again.
        let mut delivery = PasteDeliveryState::default();
        delivery.note_secret_hint_read(PasteDispatchPhase::BeforeDispatch);
        delivery.note_complete_text_transfer(at, PasteDispatchPhase::BeforeDispatch);
        assert_eq!(
            delivery.note_complete_text_transfer(at, PasteDispatchPhase::Settling),
            TransferAttribution::DispatchWindow
        );
        assert!(delivery.dispatch_window_unconfirmed());

        // An incomplete read in the window came first: ambiguous.
        let mut delivery = PasteDeliveryState::default();
        delivery.note_secret_hint_read(PasteDispatchPhase::BeforeDispatch);
        delivery.ambiguous_transfer = true;
        assert_eq!(
            delivery.note_complete_text_transfer(at, PasteDispatchPhase::Dispatching),
            TransferAttribution::DispatchWindow
        );
    }

    #[test]
    fn paste_phase_stays_before_dispatch_until_the_shortcut_boundary() {
        let phase = AtomicU8::new(PasteDispatchPhase::BeforeDispatch as u8);
        let mut delivery = PasteDeliveryState::default();

        // Clipboard managers may read an offer while the trigger is being
        // erased and focus is rechecked. That is before Ctrl+V is sent and
        // must not create a false ambiguous-paste result.
        assert_eq!(
            delivery.note_complete_text_transfer(Instant::now(), PasteDispatchPhase::load(&phase)),
            TransferAttribution::BeforeShortcut
        );
        assert!(!delivery.dispatch_window_unconfirmed());

        super::super::mark_paste_dispatching(&phase);
        assert_eq!(
            PasteDispatchPhase::load(&phase),
            PasteDispatchPhase::Dispatching
        );
        assert_eq!(
            delivery.note_complete_text_transfer(Instant::now(), PasteDispatchPhase::load(&phase)),
            TransferAttribution::DispatchWindow
        );
        assert!(delivery.dispatch_window_unconfirmed());
    }

    #[test]
    fn pipe_reads_stop_at_the_size_limit_and_deadline() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(b"copied text").unwrap();
        drop(writer);
        let deadline = Instant::now() + Duration::from_millis(150);
        assert_eq!(
            read_until_eof(reader.into(), deadline, 64).as_deref(),
            Some("copied text")
        );

        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(&[b'x'; 65]).unwrap();
        drop(writer);
        assert_eq!(read_until_eof(reader.into(), deadline, 64), None);

        // An owner that never closes its end cannot hold the read past the
        // deadline.
        let (reader, _writer) = std::io::pipe().unwrap();
        let started = Instant::now();
        let deadline = started + Duration::from_millis(50);
        assert_eq!(read_until_eof(reader.into(), deadline, 64), None);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn non_utf8_clipboard_text_is_rejected() {
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(&[0xff, 0xfe]).unwrap();
        drop(writer);
        let deadline = Instant::now() + Duration::from_millis(150);
        assert_eq!(read_until_eof(reader.into(), deadline, 64), None);
    }

    #[test]
    fn clipboard_pipe_writer_reports_complete_failed_and_timed_out_transfers() {
        assert_eq!(
            write_progress_outcome(0, 12, true),
            Some(ClipboardTransfer::Complete { bytes_written: 12 })
        );
        assert_eq!(
            write_progress_outcome(1, 12, true),
            Some(ClipboardTransfer::TimedOut)
        );
        let (reader, writer) = std::io::pipe().unwrap();
        assert_eq!(
            write_all_with_deadline(
                writer.into(),
                b"replacement",
                Instant::now() + Duration::from_secs(1),
            ),
            ClipboardTransfer::Complete {
                bytes_written: b"replacement".len()
            }
        );
        assert_eq!(
            read_until_eof(reader.into(), Instant::now() + Duration::from_secs(1), 64).as_deref(),
            Some("replacement")
        );

        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        assert_eq!(
            write_all_with_deadline(
                writer.into(),
                b"replacement",
                Instant::now() + Duration::from_secs(1),
            ),
            ClipboardTransfer::Failed
        );

        let (_reader, writer) = std::io::pipe().unwrap();
        assert_eq!(
            write_all_with_deadline(
                writer.into(),
                &[b'x'; 1024 * 1024],
                Instant::now() + Duration::from_millis(10),
            ),
            ClipboardTransfer::TimedOut
        );
    }

    #[test]
    fn clipboard_copy_writer_observes_cancellation_while_pipe_is_blocked() {
        let (_reader, writer) = std::io::pipe().unwrap();
        let cancellation = super::super::CopyCancellation::new().unwrap();
        let worker_cancellation = cancellation.clone();
        let cancel_thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            worker_cancellation.cancel();
        });
        let started = Instant::now();
        let result = write_all_with_deadline_cancelled(
            writer.into(),
            &[b'x'; 1024 * 1024],
            Instant::now() + Duration::from_secs(2),
            || cancellation.is_cancelled(),
            Some(&*cancellation.fd()),
        );
        cancel_thread.join().unwrap();
        assert_eq!(result, ClipboardTransfer::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn clipboard_copy_requests_share_their_batch_deadline() {
        let now = Instant::now();
        let batch_deadline = now + Duration::from_millis(30);
        assert_eq!(
            bounded_copy_request_deadline(now, batch_deadline),
            batch_deadline
        );
        assert!(copy_batch_live(now, batch_deadline, false));
        assert!(!copy_batch_live(batch_deadline, batch_deadline, false));
        assert!(!copy_batch_live(now, batch_deadline, true));

        assert!(!copy_batch_live(now, batch_deadline, true));
    }

    #[test]
    fn bounded_dispatch_stops_at_deadline_or_finished_device() {
        let deadline = Instant::now() + Duration::from_secs(1);
        assert!(dispatch_is_live(Instant::now(), deadline, false));
        assert!(!dispatch_is_live(deadline, deadline, false));
        assert!(!dispatch_is_live(Instant::now(), deadline, true));
    }

    #[test]
    fn finished_data_device_wakes_the_restoration_service_loop() {
        let state = State {
            finished: true,
            ..State::default()
        };
        assert!(restore_wait_should_wake(&state));
    }

    #[test]
    fn only_the_target_selection_is_followed() {
        let mut state = State {
            target: PasteSelection::Primary,
            ..State::default()
        };
        // A clipboard change must not count as the primary selection, nor
        // make a primary snapshot look stale.
        state.selection_event(PasteSelection::Clipboard, None);
        assert!(state.selection.is_none());
        assert_eq!(state.selection_generation, 0);
        state.selection_event(PasteSelection::Primary, None);
        assert!(matches!(state.selection, Some(None)));
        assert_eq!(state.selection_generation, 1);
        state.selection_event(PasteSelection::Clipboard, None);
        assert_eq!(state.selection_generation, 1);
        // The default target is the clipboard.
        let mut state = State::default();
        state.selection_event(PasteSelection::Primary, None);
        assert!(state.selection.is_none());
        state.selection_event(PasteSelection::Clipboard, None);
        assert!(matches!(state.selection, Some(None)));
    }

    #[test]
    fn password_manager_hint_marks_a_selection_sensitive() {
        assert!(has_sensitive_privacy_metadata(&[
            "text/plain;charset=utf-8".to_owned(),
            SECRET_HINT_TYPE.to_owned(),
        ]));
        assert!(!has_sensitive_privacy_metadata(&[
            "text/plain;charset=utf-8".to_owned(),
            "image/png".to_owned(),
        ]));
    }

    #[test]
    fn clipboard_mime_diagnostics_use_only_fixed_content_free_classes() {
        assert_eq!(clipboard_mime_class("text/plain;charset=utf-8"), "text");
        assert_eq!(clipboard_mime_class(SECRET_HINT_TYPE), "secret-hint");
        assert_eq!(
            clipboard_mime_class("application/x-private-user-value"),
            "other"
        );
    }

    #[test]
    fn rich_and_non_text_clipboard_representations_block_temporary_replacement() {
        for types in [
            vec![
                "text/plain".to_owned(),
                "application/x-office-selection".to_owned(),
            ],
            vec!["application/x-qt-image".to_owned()],
            vec!["application/vnd.oasis.opendocument.text".to_owned()],
        ] {
            assert!(has_unsupported_representation(&types), "{types:?}");
        }
        assert!(!has_unsupported_representation(&[
            "text/html".to_owned(),
            "text/plain;charset=utf-8".to_owned(),
            "UTF8_STRING".to_owned(),
        ]));
    }

    #[test]
    fn images_and_copied_files_are_saved_and_restored() {
        let owned = |types: &[&str]| types.iter().map(|t| (*t).to_owned()).collect::<Vec<_>>();
        // Every image format is saved: a GIF's animation or an SVG's
        // vectors are not in its PNG rendering.
        let image = owned(&["image/png", "image/gif", "image/svg+xml", "text/plain"]);
        assert!(!has_unsupported_representation(&image));
        assert_eq!(
            representations_to_save(&image),
            ["image/png", "image/gif", "image/svg+xml", "text/plain"]
        );
        // Files copied in a file manager.
        let files = owned(&[
            "x-special/gnome-copied-files",
            "text/uri-list",
            "text/plain;charset=utf-8",
            "text/plain;charset=utf-8",
        ]);
        assert!(!has_unsupported_representation(&files));
        assert_eq!(
            representations_to_save(&files),
            [
                "x-special/gnome-copied-files",
                "text/uri-list",
                "text/plain;charset=utf-8"
            ]
        );
        // Unknown rich formats still block a restore-or-refuse paste.
        assert!(has_unsupported_representation(&owned(&[
            "image/png",
            "application/x-office-drawing"
        ])));
    }

    #[test]
    fn representations_are_read_as_bytes_within_the_limit() {
        let deadline = Instant::now() + Duration::from_secs(1);
        let png_header = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0xff, 0x00];
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(&png_header).unwrap();
        drop(writer);
        let read = read_bytes_until_eof(reader.into(), deadline, 64).unwrap();
        assert_eq!(&read[..], &png_header);
        // Not UTF-8: the text reader refuses what the byte reader keeps.
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(&png_header).unwrap();
        drop(writer);
        assert_eq!(read_until_eof(reader.into(), deadline, 64), None);
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(&png_header).unwrap();
        drop(writer);
        assert!(read_bytes_until_eof(reader.into(), deadline, 9).is_none());
    }

    #[test]
    fn browser_auxiliary_targets_are_accepted_but_not_snapshotted() {
        let firefox = [
            "text/html",
            "text/_moz_htmlcontext",
            "text/_moz_htmlinfo",
            "text/x-moz-url-priv",
            "text/plain;charset=utf-8",
            "UTF8_STRING",
            "COMPOUND_TEXT",
            "SAVE_TARGETS",
        ]
        .map(str::to_owned);
        assert!(!has_unsupported_representation(&firefox));
        let kept: Vec<_> = firefox
            .iter()
            .filter(|mime| is_restorable_mime_type(mime))
            .collect();
        assert_eq!(
            kept,
            ["text/html", "text/plain;charset=utf-8", "UTF8_STRING"]
        );
    }

    #[test]
    fn clipboard_selection_sync_transitions_fail_closed() {
        assert_eq!(
            selection_state_after_sync(false, false, 8, 8),
            ClipboardSelectionState::OwnershipUncertain
        );
        assert_eq!(
            selection_state_after_sync(true, true, 8, 9),
            ClipboardSelectionState::OwnershipChanged
        );
        assert_eq!(
            selection_state_after_sync(true, false, 8, 9),
            ClipboardSelectionState::Owned
        );
        assert_eq!(
            selection_state_after_sync(true, false, 8, 10),
            ClipboardSelectionState::OwnershipChanged
        );
        assert_eq!(
            selection_state_after_sync(true, false, 8, 8),
            ClipboardSelectionState::OwnershipUncertain
        );
    }

    #[test]
    fn pre_dispatch_ownership_confirmation_rejects_replaced_or_finished_clipboards() {
        let expected_generation = 8;
        let still_owned = State {
            selection_generation: expected_generation,
            ..State::default()
        };
        assert_eq!(
            paste_ownership_after_sync(&still_owned, expected_generation),
            ClipboardSelectionState::Owned
        );

        let replaced = State {
            selection_generation: expected_generation + 1,
            ..State::default()
        };
        assert_eq!(
            paste_ownership_after_sync(&replaced, expected_generation),
            ClipboardSelectionState::OwnershipChanged
        );

        let finished = State {
            selection_generation: expected_generation,
            finished: true,
            ..State::default()
        };
        assert_eq!(
            paste_ownership_after_sync(&finished, expected_generation),
            ClipboardSelectionState::OwnershipUncertain
        );

        let cancelled_source = State {
            selection_generation: expected_generation,
            source_events: vec![(SourceTag::Paste, SourceEvent::Cancelled)],
            ..State::default()
        };
        assert_eq!(
            paste_ownership_after_sync(&cancelled_source, expected_generation),
            ClipboardSelectionState::OwnershipChanged
        );
    }

    #[test]
    fn snapshot_is_rejected_when_selection_generation_changes_during_read() {
        let mut state = State {
            selection_generation: 12,
            ..State::default()
        };
        assert!(snapshot_is_current(&state, 12));
        state.selection_generation += 1;
        assert!(!snapshot_is_current(&state, 12));
        state.finished = true;
        assert!(!snapshot_is_current(&state, 13));
    }

    #[test]
    fn delayed_sync_callback_cannot_acknowledge_a_newer_request() {
        let mut state = State {
            next_sync_generation: 2,
            waiting_sync_generation: Some(2),
            ..State::default()
        };

        // Generation 1 timed out; its callback arrives after request 2 began.
        acknowledge_sync(&mut state, 1);
        assert_eq!(state.completed_sync_generation, None);

        acknowledge_sync(&mut state, 2);
        assert_eq!(state.completed_sync_generation, Some(2));
    }

    #[test]
    fn truncated_mime_type_lists_are_marked_incomplete() {
        let mut metadata = ClipboardOfferMetadata::default();
        for index in 0..MAX_TYPES_PER_OFFER {
            record_mime_type(&mut metadata, format!("text/type-{index}"));
        }
        assert!(!offer_metadata_is_incomplete(Some(&metadata)));

        record_mime_type(&mut metadata, SECRET_HINT_TYPE.to_owned());
        assert!(metadata.truncated);
        assert!(offer_metadata_is_incomplete(Some(&metadata)));
        assert!(offer_metadata_is_incomplete(None));
    }

    #[test]
    fn only_external_ownership_change_uses_the_no_restore_fast_path() {
        for termination in [
            PasteTermination::InternalAbort,
            PasteTermination::TransferFailure,
            PasteTermination::DispatchUncertain,
            PasteTermination::DataDeviceFinished,
            PasteTermination::DeadlineExpired,
            PasteTermination::Completed,
            PasteTermination::ConnectionFailure,
        ] {
            assert!(
                !bypass_restore_for_termination(termination),
                "{termination:?} must not be confused with external ownership change"
            );
        }
        assert!(bypass_restore_for_termination(
            PasteTermination::ExternalOwnershipChange
        ));
    }
}
