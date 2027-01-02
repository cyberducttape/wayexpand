//! Input-method-v2 input source.
//!
//! This backend is intentionally separate from the core and from the
//! wlroots virtual-keyboard injector. It receives key events only while the
//! compositor has activated the input method and grants its keyboard grab.
//! Printable text, Backspace, Return, and Tab are forwarded through the
//! input-method commit contract. Unsupported non-text keys and shortcut-like
//! modified keys use a separate, mandatory key-event injector for pass-through via libei;
//! the source preserves virtual press/repeat/release state and releases any
//! held keys during focus loss or transport teardown. If that injector is
//! missing or fails, this source reports an error rather than silently
//! discarding keys.

mod composition;
mod key_actions;
mod pacing;
mod protocol;

use key_actions::{active_modifiers, key_is_modifier};
pub use key_actions::{is_modifier_keysym, key_action, key_action_and_update, key_chord};

use composition::{ComposeUpdate, LocalCompose};
use std::{
    collections::VecDeque,
    fs::File,
    io::Write,
    io::{Read, Seek, SeekFrom},
    os::fd::{AsFd, BorrowedFd},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use thiserror::Error;
use unicode_segmentation::UnicodeSegmentation;
use wayexpand_core::{
    select_wayland_seat, InjectorCapabilities, InjectorError, InputEvent, InputSource,
    InputSourceCapabilities, InputSourceError, KeyChord, KeyEventState, Modifiers, TextInjector,
    WaylandSeatCandidate, WaylandSeatSelectionError,
};
use wayland_client::{
    protocol::{wl_callback, wl_keyboard, wl_registry, wl_seat::WlSeat},
    Connection, EventQueue, WEnum,
};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2,
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2, zwp_input_method_v2::ZwpInputMethodV2,
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use xkbcommon_rs::xkb_state::{KeyDirection, StateComponent};
use xkbcommon_rs::{keysym::keysym_get_name, Context, Keymap, KeymapFormat, State};
use zeroize::{Zeroize, Zeroizing};

const SOURCE_NAME: &str = "input-method-v2";
const MAX_KEYMAP_BYTES: u32 = 4 * 1024 * 1024;
const MAX_COMMIT_TEXT_BYTES: usize = 4000;
const MAX_QUEUED_EVENTS: usize = 4096;
const MAX_PENDING_KEY_PASS_THROUGH: usize = 512;
// Stop matching a burst before it can hold a large amount of ordinary input
// behind one unfinished matcher event. At 64 raw events, suspend expansion
// and pass through the bounded backlog; the remaining capacity absorbs a
// compositor dispatch batch that was already in flight.
const EMERGENCY_PASSTHROUGH_HIGH_WATER: usize = 64;
const INITIAL_ROUNDTRIP_TIMEOUT: Duration = Duration::from_secs(5);

static BOUNDARY_DISCARDED_KEY_PRESSES_TOTAL: AtomicU64 = AtomicU64::new(0);

/// Number of grabbed key presses retired because focus, sensitivity, or the
/// keymap changed before the matcher could safely deliver them. Content-free
/// and process-wide so status snapshots retain the count across reconnects.
pub fn boundary_discarded_key_presses_total() -> u64 {
    BOUNDARY_DISCARDED_KEY_PRESSES_TOTAL.load(Ordering::Relaxed)
}

fn note_boundary_discarded_key_presses(count: u64) {
    let _ = BOUNDARY_DISCARDED_KEY_PRESSES_TOTAL.fetch_update(
        Ordering::Relaxed,
        Ordering::Relaxed,
        |total| Some(total.saturating_add(count)),
    );
}

fn connection_poll_failed(flags: rustix::event::PollFlags) -> bool {
    flags.intersects(
        rustix::event::PollFlags::ERR
            | rustix::event::PollFlags::HUP
            | rustix::event::PollFlags::NVAL,
    )
}

/// Wait for Wayland connection activity or a reactor wakeup. The wake
/// descriptor is drained here so its readiness behavior can be tested using
/// synthetic eventfds without a live compositor connection.
fn poll_connection_with_wake(
    connection: BorrowedFd<'_>,
    wake: Option<BorrowedFd<'_>>,
    timeout: Duration,
) -> Result<Option<(rustix::event::PollFlags, bool)>, rustix::io::Errno> {
    let timeout = rustix::event::Timespec {
        tv_sec: timeout.as_secs().try_into().unwrap_or(i64::MAX),
        tv_nsec: timeout.subsec_nanos().into(),
    };
    let mut fds = vec![rustix::event::PollFd::new(
        &connection,
        rustix::event::PollFlags::IN
            | rustix::event::PollFlags::ERR
            | rustix::event::PollFlags::HUP
            | rustix::event::PollFlags::NVAL,
    )];
    if let Some(wake_fd) = wake.as_ref() {
        fds.push(rustix::event::PollFd::new(
            wake_fd,
            rustix::event::PollFlags::IN,
        ));
    }
    match rustix::event::poll(&mut fds, Some(&timeout)) {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        // A handled signal interrupted the wait; nothing is known to be ready.
        Err(rustix::io::Errno::INTR) => return Ok(None),
        Err(error) => return Err(error),
    }
    let connection_flags = fds[0].revents();
    let woken = fds
        .get(1)
        .is_some_and(|fd| fd.revents().contains(rustix::event::PollFlags::IN));
    drop(fds);
    if woken {
        if let Some(wake) = wake {
            // Eventfd requires reads of exactly eight bytes. Drain pipes
            // through bounded reads so queued fallback wakes are coalesced
            // without letting a continuous producer starve Wayland polling.
            let mut buffer = [0_u8; 8];
            for _ in 0..64 {
                match rustix::io::read(wake, &mut buffer) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(rustix::io::Errno::AGAIN) => break,
                    Err(_) => break,
                }
            }
        }
    }
    Ok(Some((connection_flags, woken)))
}

/// Shared with `wayexpand-backend-evdev`, which drives the same xkb
/// `State` from raw evdev keycodes instead of Wayland `wl_keyboard` events.
/// Kept here rather than in `wayexpand-core` so the core engine stays
/// independent of xkbcommon.
pub fn classify_keysym(raw_keysym: u32) -> Option<InputEvent> {
    if raw_keysym == xkeysym::key::BackSpace {
        return Some(InputEvent::Backspace);
    }

    if raw_keysym == xkeysym::key::Return
        || raw_keysym == xkeysym::key::KP_Enter
        || raw_keysym == xkeysym::key::Tab
    {
        return Some(InputEvent::Delimiter(if raw_keysym == xkeysym::key::Tab {
            '\t'
        } else {
            '\n'
        }));
    }

    None
}

fn content_type_is_sensitive(
    hint: WEnum<wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentHint>,
    purpose: WEnum<
        wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentPurpose,
    >,
) -> bool {
    let sensitive_hint = match hint {
        WEnum::Value(value) => {
            value.contains(
                wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentHint::HiddenText,
            ) || value.contains(
                wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentHint::SensitiveData,
            )
        }
        WEnum::Unknown(_) => true,
    };
    sensitive_hint
        || match purpose {
        WEnum::Value(
            wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentPurpose::
                Password
                | wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentPurpose::Pin,
        )
        | WEnum::Unknown(_) => true,
        WEnum::Value(_) => false,
    }
}

/// Shared with `wayexpand-backend-evdev`; see `classify_keysym`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyAction {
    Delete,
    Commit(&'static str),
    Character(char),
    Text(String),
    Ignore,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingKeyPassThrough {
    keycode: u32,
    modifiers: Modifiers,
    state: KeyEventState,
    /// What the key means to the matcher once it has reached the client.
    matcher: PassThroughMatcher,
    /// What the key does to the retained surrounding-text model.
    surrounding: PassThroughSurrounding,
}

impl PendingKeyPassThrough {
    fn new(keycode: u32, modifiers: Modifiers, state: KeyEventState) -> Self {
        Self {
            keycode,
            modifiers,
            state,
            matcher: PassThroughMatcher::Reset,
            surrounding: PassThroughSurrounding::Keep,
        }
    }
}

/// One step that must reach the client in typing order.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingPassThrough {
    Key(PendingKeyPassThrough),
    /// Text composed from several keys. It has no key of its own to pass
    /// through, so it waits here and is committed in its place: committed
    /// at once, it would overtake the keys ahead of it.
    Commit {
        text: Zeroizing<String>,
        /// Shown to the matcher; a cancelled sequence's fallback is not.
        matched: bool,
    },
}

impl PendingPassThrough {
    fn key(&self) -> Option<&PendingKeyPassThrough> {
        match self {
            Self::Key(key) => Some(key),
            Self::Commit { .. } => None,
        }
    }
}

/// The matcher event delivered after a passed-through key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PassThroughMatcher {
    /// An unknown effect on the document: end the current trigger.
    Reset,
    /// No effect on typed text (modifiers, and key releases that only
    /// complete an earlier press).
    Quiet,
    /// Tab or Enter: a word boundary the client also acts on itself.
    Delimiter(char),
    /// A printable key passed through to keep it in order behind an
    /// earlier pass-through key.
    Text(char),
}

/// How a passed-through key changes the retained surrounding text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PassThroughSurrounding {
    Keep,
    /// The client decides the key's effect (a cursor move, a submitted
    /// form, auto-indentation): wait for its next report.
    Invalidate,
    /// The key inserts exactly this character at the cursor.
    Insert(char),
}

#[derive(Debug, Clone)]
struct SurroundingText {
    text: Zeroizing<String>,
    cursor: u32,
    anchor: u32,
}

#[derive(Debug, Error)]
pub enum InputMethodError {
    #[error("could not connect to Wayland: {0}")]
    Connect(#[from] wayland_client::ConnectError),
    #[error("Wayland dispatch failed: {0}")]
    Dispatch(#[from] wayland_client::DispatchError),
    #[error("compositor does not advertise {0}")]
    MissingGlobal(&'static str),
    #[error("Wayland seat selection failed: {0}")]
    SeatSelection(#[from] WaylandSeatSelectionError),
    #[error("the selected Wayland seat disappeared")]
    SeatRemoved,
    /// The compositor sent `unavailable`: usually another input method
    /// (such as Fcitx5) already holds the seat's input-method interface.
    #[error("input method became unavailable")]
    Unavailable,
    #[error("input method keymap could not be decoded: {0}")]
    Keymap(String),
    #[error("input method protocol error: {0}")]
    Protocol(String),
    #[error("input method transport failed: {0}")]
    Transport(String),
    #[error("Wayland startup timed out: {0}")]
    Timeout(String),
    #[error("input-method key pass-through failed: {message}")]
    PassThrough { message: String, retryable: bool },
}

impl InputMethodError {
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Connect(_)
                | Self::Dispatch(_)
                | Self::Unavailable
                | Self::SeatRemoved
                | Self::Transport(_)
                | Self::Timeout(_)
                | Self::PassThrough {
                    retryable: true,
                    ..
                }
        )
    }
}

/// The [`InputSourceError::message`] of an [`InputMethodError::Unavailable`],
/// so the daemon can tell that case from a lost transport.
pub const UNAVAILABLE_MESSAGE: &str = "input method became unavailable";

/// Whether a source error is the compositor's `unavailable` event.
pub fn is_unavailable_error(error: &InputSourceError) -> bool {
    error.source == SOURCE_NAME && error.message == UNAVAILABLE_MESSAGE
}

fn source_error(error: InputMethodError) -> InputSourceError {
    InputSourceError {
        source: SOURCE_NAME,
        retryable: error.is_retryable(),
        message: error.to_string(),
    }
}

struct StateData {
    manager: Option<ZwpInputMethodManagerV2>,
    seat: Option<WlSeat>,
    seat_global_name: Option<u32>,
    seats: Vec<protocol::SeatCandidate>,
    registry: Option<wl_registry::WlRegistry>,
    input_method: Option<ZwpInputMethodV2>,
    keyboard: Option<ZwpInputMethodKeyboardGrabV2>,
    virtual_keyboard_manager: Option<ZwpVirtualKeyboardManagerV1>,
    /// Same-client virtual keyboard for pass-through on compositors without
    /// libei (Sway, Hyprland). It mirrors the grab's keymap and modifiers.
    virtual_keyboard: Option<ZwpVirtualKeyboardV1>,
    virtual_keyboard_keymap_ready: Arc<AtomicBool>,
    events: VecDeque<InputEvent>,
    /// Keyboard-grab input that arrived while the matcher had not yet seen
    /// an earlier event, in arrival order. See
    /// [`protocol::receive_grab_input`].
    deferred_grab: VecDeque<protocol::GrabInput>,
    /// After deferred-input pressure, forward the bounded backlog through
    /// the virtual keyboard without matching it. A policy boundary retires
    /// this queue before it can reach another focus target.
    emergency_passthrough: bool,
    /// Content-free counters for diagnosing queue pressure in one source
    /// lifetime. Activation and hard exhaustion are intentionally distinct.
    emergency_passthrough_activations: u64,
    emergency_queue_exhaustions: u64,
    /// Incremented for every keymap the grab announces. Modifier masks and
    /// layout groups mean something only relative to one keymap, so held
    /// modifier updates carry the generation they arrived under.
    keymap_generation: u64,
    /// Counts input-context boundaries (activation, deactivation, a change
    /// of field sensitivity). A replacement refuses when one passed after
    /// the match it was asked to apply.
    context_generation: u64,
    keyboard_state: Option<State>,
    surrounding_text: Option<SurroundingText>,
    /// Surrounding text of the batch in progress. The protocol applies a
    /// batch on `done`, and compositors order its events differently
    /// (wlroots sends surrounding text before the content type), so whether
    /// the field is sensitive is known only at `done`.
    pending_surrounding_text: Option<SurroundingText>,
    sensitive_content: bool,
    pending_sensitive: Option<bool>,
    /// Local XKB dead-key/Compose state. This is separate from compositor
    /// IME preedit, which zwp_input_method_v2 does not expose.
    composition_active: bool,
    local_compose: Option<LocalCompose>,
    commit_serial: u32,
    initial_roundtrip_done: bool,
    error: Option<InputMethodError>,
    /// Key events (Linux evdev numbering plus effective modifiers) from
    /// unsupported keys that must be passed through to a separate injector.
    pending_key_pass_through: VecDeque<PendingPassThrough>,
    /// Safety ledger of physical keys whose virtual press may have been or
    /// may yet be sent. A key-up retires an entry only after its matching
    /// release is queued; teardown also inspects pending transitions because
    /// transport errors make delivery of the last event ambiguous.
    virtual_held_keys: Vec<u32>,
    /// Held pass-through keys whose release is not a matcher boundary.
    quiet_release_keys: Vec<u32>,
    /// The grab's `repeat_info`: characters a second (0 disables) and the
    /// delay before the first repeat, in milliseconds.
    repeat_rate: i32,
    repeat_delay: i32,
    /// A held key this input method commits or deletes itself. Keys passed
    /// through the virtual keyboard are repeated by the client instead.
    key_repeat: Option<KeyRepeat>,
    /// Holds output while a commit is unanswered so every commit carries a
    /// fresh serial; see `pacing`.
    pacer: pacing::CommitPacer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct KeyRepeat {
    key: u32,
    next_at: Instant,
}

impl StateData {
    fn new() -> Self {
        Self {
            manager: None,
            seat: None,
            seat_global_name: None,
            seats: Vec::new(),
            registry: None,
            input_method: None,
            keyboard: None,
            virtual_keyboard_manager: None,
            virtual_keyboard: None,
            virtual_keyboard_keymap_ready: Arc::new(AtomicBool::new(false)),
            events: VecDeque::new(),
            deferred_grab: VecDeque::new(),
            emergency_passthrough: false,
            emergency_passthrough_activations: 0,
            emergency_queue_exhaustions: 0,
            keymap_generation: 0,
            context_generation: 0,
            keyboard_state: None,
            surrounding_text: None,
            pending_surrounding_text: None,
            sensitive_content: true,
            pending_sensitive: None,
            composition_active: false,
            local_compose: LocalCompose::new(),
            commit_serial: 0,
            initial_roundtrip_done: false,
            error: None,
            pending_key_pass_through: VecDeque::new(),
            virtual_held_keys: Vec::new(),
            quiet_release_keys: Vec::new(),
            repeat_rate: 25,
            repeat_delay: 600,
            key_repeat: None,
            pacer: pacing::CommitPacer::default(),
        }
    }

    fn set_content_type(
        &mut self,
        hint: WEnum<wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentHint>,
        purpose: WEnum<
            wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::ContentPurpose,
        >,
    ) {
        self.pending_sensitive = Some(content_type_is_sensitive(hint, purpose));
    }

    fn finish_protocol_batch(&mut self) {
        self.commit_serial = self.commit_serial.wrapping_add(1);
        // Clients re-send their content type with every state update. Only
        // a change of sensitivity is a policy transition; repeating the
        // same classification must not end a trigger being typed.
        let focus_change = self
            .pending_sensitive
            .take()
            .filter(|sensitive| *sensitive != self.sensitive_content);
        if let Some(sensitive) = focus_change {
            self.sensitive_content = sensitive;
        }
        if self.sensitive_content {
            clear_surrounding_text(&mut self.pending_surrounding_text);
            clear_surrounding_text(&mut self.surrounding_text);
        } else if let Some(pending) = self.pending_surrounding_text.take() {
            clear_surrounding_text(&mut self.surrounding_text);
            self.surrounding_text = Some(pending);
        }
        // The compositor's text cannot include output still held back;
        // keep it in the model so deletion lengths stay right.
        self.pacer.note_done();
        for op in self.pacer.queued() {
            match op {
                pacing::PacedOp::Commit(text) => {
                    optimistic_commit(&mut self.surrounding_text, text)
                }
                pacing::PacedOp::Delete { before, after } => {
                    optimistic_delete(&mut self.surrounding_text, *before, *after)
                }
            }
        }
        if let Some(sensitive) = focus_change {
            self.queue_event(InputEvent::FocusChanged { sensitive });
        }
    }

    fn set_surrounding_text(&mut self, text: String, cursor: u32, anchor: u32) {
        if self.pending_sensitive == Some(true) {
            // The compositor text is wrapped immediately so even discarded
            // sensitive updates are wiped when this scope ends.
            drop(Zeroizing::new(text));
            clear_surrounding_text(&mut self.pending_surrounding_text);
            clear_surrounding_text(&mut self.surrounding_text);
            return;
        }
        // Held (wiped on drop) until `done` decides with the batch's final
        // content type; never used for matching before then.
        clear_surrounding_text(&mut self.pending_surrounding_text);
        self.pending_surrounding_text = Some(SurroundingText {
            text: Zeroizing::new(text),
            cursor,
            anchor,
        });
    }

    fn activate(&mut self) {
        self.discard_paced_output();
        self.key_repeat = None;
        self.keyboard_state = None;
        clear_surrounding_text(&mut self.surrounding_text);
        clear_surrounding_text(&mut self.pending_surrounding_text);
        self.sensitive_content = true;
        self.pending_sensitive = None;
        reset_local_composition(self);
        // Do not capture until the compositor reports the current content
        // purpose for this activation.
        self.queue_event(InputEvent::FocusChanged { sensitive: true });
    }

    fn deactivate(&mut self) {
        self.discard_paced_output();
        self.key_repeat = None;
        self.keyboard_state = None;
        clear_surrounding_text(&mut self.surrounding_text);
        clear_surrounding_text(&mut self.pending_surrounding_text);
        self.sensitive_content = true;
        self.pending_sensitive = None;
        reset_local_composition(self);
        // Deactivation can race with already-queued keyboard events. Keep the
        // engine disabled until a new activation reports a safe content type.
        self.queue_event(deactivation_event());
    }

    /// Output held for the previous field must never reach the next one.
    fn discard_paced_output(&mut self) {
        let discarded = self.pacer.discard();
        if discarded > 0 {
            note_boundary_discarded_key_presses(discarded as u64);
            tracing::warn!(
                code = "input_method_paced_output_discarded_at_boundary",
                discarded,
                "held input-method output was discarded at a focus boundary"
            );
        }
    }

    fn queue_event(&mut self, event: InputEvent) {
        // Focus policy changes supersede every queued keyboard event. This
        // prevents stale text from being processed across activation,
        // deactivation, or a sensitive-field transition.
        if matches!(event, InputEvent::FocusChanged { .. }) {
            self.context_generation = self.context_generation.wrapping_add(1);
            if self.emergency_passthrough && !self.deferred_grab.is_empty() {
                tracing::warn!(
                    code = "input_method_emergency_input_retired_at_boundary",
                    deferred_events = self.deferred_grab.len(),
                    "emergency keyboard input retired at a focus or sensitivity boundary"
                );
            }
            self.emergency_passthrough = false;
            // A matcher reset ends every earlier input transaction, including
            // keys deferred behind queued events (their modifier state is
            // kept).
            protocol::retire_deferred_grab_input(self);
            clear_input_events(&mut self.events);
            // A key press still waiting to be passed through was typed in
            // the old field. Sent now, it would land in whatever has focus
            // next: Enter could submit the new form, Ctrl+W close the new
            // tab. Drop such presses (and the queued release of the same
            // key), keep releases of keys the old field already received,
            // then release every key still held.
            let mut kept = VecDeque::with_capacity(self.pending_key_pass_through.len());
            let mut dropped_presses = Vec::new();
            for pending in self.pending_key_pass_through.drain(..) {
                // Text composed in the old field must not land in the new one.
                let PendingPassThrough::Key(pending) = pending else {
                    continue;
                };
                match pending.state {
                    KeyEventState::Pressed => dropped_presses.push(pending.keycode),
                    KeyEventState::Released => {
                        if let Some(index) = dropped_presses
                            .iter()
                            .rposition(|keycode| *keycode == pending.keycode)
                        {
                            dropped_presses.remove(index);
                        } else {
                            kept.push_back(PendingPassThrough::Key(pending));
                        }
                    }
                }
            }
            // A dropped press never reached the client, so it is not held
            // there and must not be released either. Its physical release
            // later finds no held virtual key and is not passed through.
            for keycode in dropped_presses {
                if let Some(index) = self
                    .virtual_held_keys
                    .iter()
                    .rposition(|held| *held == keycode)
                {
                    self.virtual_held_keys.remove(index);
                }
            }
            self.pending_key_pass_through = kept;
            let pending_count = self.pending_key_pass_through.len();
            for _ in 0..pending_count {
                self.events.push_back(InputEvent::Reset);
            }
            let held = self
                .virtual_held_keys
                .iter()
                .rev()
                .copied()
                .collect::<Vec<_>>();
            self.virtual_held_keys.clear();
            self.quiet_release_keys.clear();
            for keycode in held {
                self.pending_key_pass_through
                    .push_back(PendingPassThrough::Key(PendingKeyPassThrough::new(
                        keycode,
                        Modifiers::default(),
                        KeyEventState::Released,
                    )));
                self.events.push_back(InputEvent::Reset);
            }
            self.events.push_back(event);
            return;
        }
        if self.events.len() >= MAX_QUEUED_EVENTS {
            // Never let compositor traffic grow memory without bound. A
            // boundary discards the partial trigger while preserving the
            // engine's normal non-sensitive capture policy.
            clear_input_events(&mut self.events);
            self.error = Some(InputMethodError::PassThrough {
                message: format!(
                    "input-method event queue overflow (max {} events)",
                    MAX_QUEUED_EVENTS
                ),
                retryable: true,
            });
            self.events.push_back(InputEvent::Reset);
            return;
        }
        self.events.push_back(event);
    }

    #[cfg(test)]
    fn queue_virtual_key_event(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
        key_state: KeyEventState,
    ) {
        self.queue_virtual_key_event_as(
            keycode,
            modifiers,
            key_state,
            PassThroughMatcher::Reset,
            PassThroughSurrounding::Keep,
        );
    }

    /// Queue a physical key for the pass-through keyboard. `matcher` and
    /// `surrounding` take effect when the key is delivered, after every
    /// earlier event, so the client and the matcher see one order.
    fn queue_virtual_key_event_as(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
        key_state: KeyEventState,
        matcher: PassThroughMatcher,
        surrounding: PassThroughSurrounding,
    ) {
        let held_index = self
            .virtual_held_keys
            .iter()
            .position(|held| *held == keycode);
        let should_queue = match key_state {
            KeyEventState::Pressed if held_index.is_some() => false,
            KeyEventState::Pressed => {
                if self.virtual_held_keys.len() >= MAX_PENDING_KEY_PASS_THROUGH {
                    self.error = Some(InputMethodError::PassThrough {
                        message: format!(
                            "too many virtual keys held (max {})",
                            MAX_PENDING_KEY_PASS_THROUGH
                        ),
                        retryable: true,
                    });
                    self.queue_event(InputEvent::Reset);
                    return;
                }
                true
            }
            KeyEventState::Released => held_index.is_some(),
        };

        if should_queue && self.pending_key_pass_through.len() >= MAX_PENDING_KEY_PASS_THROUGH {
            self.error = Some(InputMethodError::PassThrough {
                message: format!(
                    "key pass-through queue overflow (max {} keys pending)",
                    MAX_PENDING_KEY_PASS_THROUGH
                ),
                retryable: true,
            });
            // Do not retire a physical key-up from our held set until its
            // virtual transition is queued. Error teardown will release it.
            self.queue_event(InputEvent::Reset);
            return;
        }

        if !should_queue {
            // Nothing reaches the client. Unsupported keys still end the
            // trigger, including repeat notifications that are represented
            // by the held virtual key; quiet keys change nothing.
            if matcher == PassThroughMatcher::Reset {
                self.queue_event(InputEvent::Reset);
            }
            return;
        }
        let (matcher, surrounding) = match key_state {
            KeyEventState::Pressed => {
                self.virtual_held_keys.push(keycode);
                if matcher != PassThroughMatcher::Reset {
                    self.quiet_release_keys.push(keycode);
                }
                (matcher, surrounding)
            }
            KeyEventState::Released => {
                if let Some(index) = held_index {
                    self.virtual_held_keys.remove(index);
                }
                // Releasing a key that typed text, a delimiter or a
                // modifier completes it; it does not end the trigger.
                match self
                    .quiet_release_keys
                    .iter()
                    .position(|held| *held == keycode)
                {
                    Some(index) => {
                        self.quiet_release_keys.remove(index);
                        (PassThroughMatcher::Quiet, PassThroughSurrounding::Keep)
                    }
                    None => (matcher, PassThroughSurrounding::Keep),
                }
            }
        };
        self.pending_key_pass_through
            .push_back(PendingPassThrough::Key(PendingKeyPassThrough {
                keycode,
                modifiers,
                state: key_state,
                matcher,
                surrounding,
            }));
        // The marker that delivers this key; `deliver_event` turns it into
        // the key's matcher event.
        self.queue_event(InputEvent::Reset);
    }
}

fn zeroize_input_events(events: &mut VecDeque<InputEvent>) {
    for event in events.iter_mut() {
        event.zeroize_sensitive_data();
    }
}

fn clear_input_events(events: &mut VecDeque<InputEvent>) {
    zeroize_input_events(events);
    events.clear();
}

fn zeroize_surrounding_text(surrounding: &mut Option<SurroundingText>) {
    if let Some(surrounding) = surrounding.as_mut() {
        surrounding.text.zeroize();
    }
}

fn clear_surrounding_text(surrounding: &mut Option<SurroundingText>) {
    zeroize_surrounding_text(surrounding);
    surrounding.take();
}

fn key_is_composition(keyboard_state: Option<&State>, key: u32) -> bool {
    let Some(keycode) = key.checked_add(8) else {
        return false;
    };
    let Some(keysym) = keyboard_state.and_then(|state| state.key_get_one_sym(keycode)) else {
        return false;
    };
    let Some(name) = keysym_get_name(&keysym) else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    name.starts_with("dead_") || name == "multi_key"
}

fn finish_local_composition(state: &mut StateData) {
    if state.composition_active {
        state.composition_active = false;
        state.queue_event(InputEvent::CompositionChanged { active: false });
    }
}

/// Drop an unfinished local dead-key/Compose sequence when its keyboard
/// focus is invalidated. Its buffered literal fallback belongs to the old
/// focus and must not be committed into whatever application focuses next.
fn reset_local_composition(state: &mut StateData) {
    state.local_compose = LocalCompose::new();
    finish_local_composition(state);
}

/// A dead or Compose key that WayExpand cannot follow went to the client. What
/// it composes is unknown, so matching stays suspended until the next text.
fn begin_local_composition(state: &mut StateData) {
    if !state.composition_active {
        state.composition_active = true;
        state.queue_event(InputEvent::CompositionChanged { active: true });
    }
}

fn apply_compose_update(state: &mut StateData, update: ComposeUpdate) -> ComposeUpdate {
    match update {
        // The sequence is followed here until it commits or is cancelled, and
        // the client has seen none of it, so the trigger typed so far stays
        // valid: only the resulting text reaches the matcher.
        ComposeUpdate::Pending => {}
        ComposeUpdate::Composed(_) | ComposeUpdate::Cancelled(_) => finish_local_composition(state),
        ComposeUpdate::Inactive => {}
    }
    update
}

/// Commit text composed from several keys and show it to the matcher.
fn commit_composed_text(state: &mut StateData, output: &impl protocol::GrabOutput, text: String) {
    commit_from_composition(state, output, text, true);
}

/// Commit what a cancelled sequence leaves, and end the trigger first. The
/// fallback is not what the user meant to type, so a trigger typed before
/// the sequence must not complete with it.
fn commit_cancelled_composition(
    state: &mut StateData,
    output: &impl protocol::GrabOutput,
    fallback: String,
) {
    if fallback.is_empty() {
        // Nothing reaches the field, so the matcher still equals it.
        return;
    }
    // Unlike `Reset`, this is not a pass-through marker, so it keeps its
    // place behind queued keys.
    state.queue_event(InputEvent::CompositionChanged { active: false });
    commit_from_composition(state, output, fallback, false);
}

/// Behind keys still waiting for pass-through, the text waits its turn in
/// the same queue; see [`PendingPassThrough::Commit`].
fn commit_from_composition(
    state: &mut StateData,
    output: &impl protocol::GrabOutput,
    text: String,
    matched: bool,
) {
    if text.is_empty() {
        return;
    }
    if state.pending_key_pass_through.is_empty() {
        output.commit(state, &text);
        if matched {
            state.queue_event(InputEvent::Text(text));
        } else {
            let mut text = text;
            text.zeroize();
        }
        return;
    }
    if state.pending_key_pass_through.len() >= MAX_PENDING_KEY_PASS_THROUGH {
        let mut text = text;
        text.zeroize();
        state.error = Some(InputMethodError::PassThrough {
            message: format!(
                "key pass-through queue overflow (max {} keys pending)",
                MAX_PENDING_KEY_PASS_THROUGH
            ),
            retryable: true,
        });
        state.queue_event(InputEvent::Reset);
        return;
    }
    state
        .pending_key_pass_through
        .push_back(PendingPassThrough::Commit {
            text: Zeroizing::new(text),
            matched,
        });
    // The marker that delivers it, like a pass-through key's.
    state.queue_event(InputEvent::Reset);
}

fn forward_commit(state: &mut StateData, connection: &Connection, text: &str) {
    forward_commit_via(
        state,
        || connection.flush().map_err(|error| error.to_string()),
        text,
    );
}

fn forward_commit_via(
    state: &mut StateData,
    flush: impl FnOnce() -> Result<(), String>,
    text: &str,
) {
    if state.input_method.is_none() {
        return;
    }
    if state.pacer.must_queue(Instant::now()) {
        state
            .pacer
            .push(pacing::PacedOp::Commit(Zeroizing::new(text.to_owned())));
        optimistic_commit(&mut state.surrounding_text, text);
        return;
    }
    if let Some(input_method) = state.input_method.as_ref() {
        input_method.commit_string(text.to_owned());
        input_method.commit(state.commit_serial);
        match flush() {
            Ok(()) => {
                state.pacer.note_sent(Instant::now());
                optimistic_commit(&mut state.surrounding_text, text);
            }
            Err(error) => {
                state.error = Some(InputMethodError::Transport(error));
            }
        }
    }
}

/// Send held output whose turn has come: at most one commit, carrying the
/// serial of the latest `done`.
fn flush_paced_output(state: &mut StateData, flush: impl FnOnce() -> Result<(), String>) {
    let Some(input_method) = state.input_method.as_ref() else {
        return;
    };
    let Some(group) = state.pacer.next_group(Instant::now()) else {
        return;
    };
    if let Some((before, after)) = group.delete {
        input_method.delete_surrounding_text(before, after);
    }
    if let Some(text) = group.text.as_ref() {
        input_method.commit_string(text.as_str().to_owned());
    }
    input_method.commit(state.commit_serial);
    match flush() {
        // The model already includes this output (applied when queued).
        Ok(()) => state.pacer.note_sent(Instant::now()),
        Err(error) => state.error = Some(InputMethodError::Transport(error)),
    }
}

fn forward_delete(state: &mut StateData, connection: &Connection, before: u32, after: u32) {
    forward_delete_via(
        state,
        || connection.flush().map_err(|error| error.to_string()),
        before,
        after,
    );
}

fn forward_delete_via(
    state: &mut StateData,
    flush: impl FnOnce() -> Result<(), String>,
    before: u32,
    after: u32,
) {
    if state.input_method.is_none() {
        return;
    }
    if state.pacer.must_queue(Instant::now()) {
        state.pacer.push(pacing::PacedOp::Delete { before, after });
        optimistic_delete(&mut state.surrounding_text, before, after);
        return;
    }
    if let Some(input_method) = state.input_method.as_ref() {
        input_method.delete_surrounding_text(before, after);
        input_method.commit(state.commit_serial);
        match flush() {
            Ok(()) => {
                state.pacer.note_sent(Instant::now());
                optimistic_delete(&mut state.surrounding_text, before, after)
            }
            Err(error) => {
                clear_surrounding_text(&mut state.surrounding_text);
                state.error = Some(InputMethodError::Transport(error));
            }
        }
    }
}

/// Grab output through the source's transport, for key repeats fired
/// outside a dispatch callback.
struct TransportOutput<'a>(&'a dyn WaylandEventTransport);

impl protocol::GrabOutput for TransportOutput<'_> {
    fn commit(&self, state: &mut StateData, text: &str) {
        forward_commit_via(
            state,
            || self.0.flush().map_err(|error| error.to_string()),
            text,
        );
    }

    fn delete(&self, state: &mut StateData, before: u32, after: u32) {
        forward_delete_via(
            state,
            || self.0.flush().map_err(|error| error.to_string()),
            before,
            after,
        );
    }
}

fn backspace_delete_lengths(surrounding: Option<&SurroundingText>) -> Option<(u32, u32)> {
    let surrounding = surrounding?;
    let cursor = usize::try_from(surrounding.cursor).ok()?;
    let anchor = usize::try_from(surrounding.anchor).ok()?;
    if cursor > surrounding.text.len()
        || anchor > surrounding.text.len()
        || !surrounding.text.is_char_boundary(cursor)
        || !surrounding.text.is_char_boundary(anchor)
    {
        return None;
    }
    if cursor != anchor {
        return if anchor < cursor {
            Some((u32::try_from(cursor - anchor).ok()?, 0))
        } else {
            Some((0, u32::try_from(anchor - cursor).ok()?))
        };
    }
    // Surrounding text may be a truncated window into a larger document.
    // At its left edge we cannot know whether Backspace is a no-op or should
    // delete text just outside the reported window, so let the client handle
    // the physical key instead of swallowing it with delete(0, 0).
    if cursor == 0 {
        return None;
    }
    let previous = surrounding.text[..cursor]
        .grapheme_indices(true)
        .next_back();
    let start = previous.map_or(cursor, |(index, _)| index);
    Some((u32::try_from(cursor - start).ok()?, 0))
}

fn surrounding_has_selection(surrounding: Option<&SurroundingText>) -> bool {
    surrounding.is_some_and(|text| text.cursor != text.anchor)
}

/// What the matcher sees for a Backspace sent as a deletion. Deleting a
/// selection ends the trigger being typed. That must not be `EndOfInput`,
/// which completes a trigger still waiting for its boundary, nor `Reset`,
/// which marks a pass-through key; so composition is reported unchanged.
fn matcher_event_for_deletion(
    before: u32,
    after: u32,
    selected: bool,
    composition_active: bool,
) -> InputEvent {
    if selected || (before == 0 && after == 0) {
        InputEvent::CompositionChanged {
            active: composition_active,
        }
    } else {
        InputEvent::Backspace
    }
}

fn matcher_event_for_unsupported_key() -> InputEvent {
    // Unsupported keys (Escape, arrows, F-keys, modifiers) are passed through
    // via the lifecycle-aware libei injector. A Reset boundary prevents a
    // partial trigger surviving a lost or dropped key event.
    InputEvent::Reset
}

/// Send every queued key at teardown. Queued composed text is dropped: the
/// input method it would go through is being torn down.
fn pass_through_pending_keys(
    pending_keys: &mut VecDeque<PendingPassThrough>,
    injector: Option<&mut dyn TextInjector>,
) -> Result<(), InputSourceError> {
    let Some(injector) = injector else {
        if let Some(pending) = pending_keys.iter().find_map(PendingPassThrough::key) {
            return Err(source_error(InputMethodError::PassThrough {
                message: format!(
                    "unsupported key {} was captured but no key pass-through injector is attached",
                    pending.keycode
                ),
                retryable: true,
            }));
        }
        pending_keys.clear();
        return Ok(());
    };
    while let Some(front) = pending_keys.front() {
        if let PendingPassThrough::Key(pending) = *front {
            injector
                .inject_key_event(pending.keycode, pending.modifiers, pending.state)
                .map_err(|error| {
                    source_error(InputMethodError::PassThrough {
                        message: error.to_string(),
                        retryable: error.retryable,
                    })
                })?;
        }
        pending_keys.pop_front();
    }
    Ok(())
}

/// Deliver the oldest queued step. A key goes through `injector`; composed
/// text is returned for the caller to commit.
fn pass_through_pending_key(
    pending_keys: &mut VecDeque<PendingPassThrough>,
    injector: Option<&mut dyn TextInjector>,
) -> Result<Option<PendingPassThrough>, InputSourceError> {
    let Some(PendingPassThrough::Key(pending)) = pending_keys.front().cloned() else {
        return Ok(pending_keys.pop_front());
    };
    let Some(injector) = injector else {
        return Err(source_error(InputMethodError::PassThrough {
            message: format!(
                "unsupported key {} was captured but no key pass-through injector is attached",
                pending.keycode
            ),
            retryable: true,
        }));
    };
    injector
        .inject_key_event(pending.keycode, pending.modifiers, pending.state)
        .map_err(|error| {
            source_error(InputMethodError::PassThrough {
                message: error.to_string(),
                retryable: error.retryable,
            })
        })?;
    pending_keys.pop_front();
    Ok(Some(PendingPassThrough::Key(pending)))
}

/// Deliver the oldest queued step for its marker and return what the matcher
/// sees. Composed text is committed through `commit` in its place in the queue.
fn deliver_pending_pass_through(
    state: &mut StateData,
    injector: Option<&mut dyn TextInjector>,
    commit: impl FnOnce(&mut StateData, &str),
) -> Result<Option<InputEvent>, InputSourceError> {
    match pass_through_pending_key(&mut state.pending_key_pass_through, injector)? {
        Some(PendingPassThrough::Commit { text, matched }) => {
            commit(state, &text);
            Ok(matched.then(|| InputEvent::Text(text.to_string())))
        }
        Some(PendingPassThrough::Key(key)) => {
            Ok(after_pass_through(&mut state.surrounding_text, Some(key)))
        }
        None => Ok(after_pass_through(&mut state.surrounding_text, None)),
    }
}

/// Apply a delivered pass-through key's effects and return the matcher
/// event it stands for, or `None` for a key the matcher ignores.
fn after_pass_through(
    surrounding: &mut Option<SurroundingText>,
    delivered: Option<PendingKeyPassThrough>,
) -> Option<InputEvent> {
    let Some(delivered) = delivered else {
        return Some(InputEvent::Reset);
    };
    match delivered.surrounding {
        PassThroughSurrounding::Keep => {}
        PassThroughSurrounding::Invalidate => {
            // The client decides the key's effect, so nothing before the
            // cursor is known any more. Text committed from here on lands
            // directly before the cursor, so track only that suffix until
            // the client reports again: a trigger typed right after a cursor
            // move still matches without waiting for that report. Only a
            // client that has reported surrounding text gets this; one that
            // never did has shown no support for deleting it.
            let reported = surrounding.is_some();
            clear_surrounding_text(surrounding);
            if reported {
                *surrounding = Some(SurroundingText {
                    text: Zeroizing::new(String::new()),
                    cursor: 0,
                    anchor: 0,
                });
            }
        }
        PassThroughSurrounding::Insert(character) => {
            let mut encoded = [0; 4];
            optimistic_commit(surrounding, character.encode_utf8(&mut encoded));
        }
    }
    match delivered.matcher {
        PassThroughMatcher::Reset => Some(InputEvent::Reset),
        PassThroughMatcher::Quiet => None,
        PassThroughMatcher::Delimiter(character) => Some(InputEvent::Delimiter(character)),
        PassThroughMatcher::Text(character) => Some(InputEvent::TextChar(character)),
    }
}

fn release_virtual_keys_from_state(state: &mut StateData, injector: Option<&mut dyn TextInjector>) {
    let held = std::mem::take(&mut state.virtual_held_keys);
    state.quiet_release_keys.clear();
    if let Some(injector) = injector {
        let pending_flush_failed =
            pass_through_pending_keys(&mut state.pending_key_pass_through, Some(&mut *injector))
                .is_err();
        let mut release_keys: Vec<u32> = held.into_iter().rev().collect();
        if pending_flush_failed {
            // A failed transition has an ambiguous delivery outcome: the
            // compositor may have observed a press even though flush failed.
            // Keep its keycode until we've attempted a compensating release.
            for pending in state
                .pending_key_pass_through
                .iter()
                .rev()
                .filter_map(PendingPassThrough::key)
            {
                if !release_keys.contains(&pending.keycode) {
                    release_keys.push(pending.keycode);
                }
            }
        }
        for keycode in release_keys {
            let _ =
                injector.inject_key_event(keycode, Modifiers::default(), KeyEventState::Released);
        }
    }
    state.pending_key_pass_through.clear();
}

fn deactivation_event() -> InputEvent {
    // A deactivated input method must remain fail-closed until the next
    // activation has reported a non-sensitive content type.
    InputEvent::FocusChanged { sensitive: true }
}

fn decode_keymap(
    fd: std::os::fd::OwnedFd,
    size: u32,
) -> Result<(Keymap, String), InputMethodError> {
    if size == 0 || size > MAX_KEYMAP_BYTES {
        return Err(InputMethodError::Keymap(format!(
            "invalid keymap size {size} bytes"
        )));
    }
    let mut file = File::from(fd);
    file.seek(SeekFrom::Start(0))
        .map_err(|error| InputMethodError::Keymap(error.to_string()))?;
    let mut bytes = vec![0; size as usize];
    file.read_exact(&mut bytes)
        .map_err(|error| InputMethodError::Keymap(error.to_string()))?;
    if bytes.last() == Some(&0) {
        bytes.pop();
    }
    let text =
        String::from_utf8(bytes).map_err(|error| InputMethodError::Keymap(error.to_string()))?;
    let keymap = Keymap::new_from_string(
        Context::new(0).map_err(|error| InputMethodError::Keymap(error.to_string()))?,
        &text,
        KeymapFormat::TextV1,
        0,
    )
    .map_err(|error| InputMethodError::Keymap(error.to_string()))?;
    Ok((keymap, text))
}

/// Give the pass-through virtual keyboard the grab's own keymap, so a
/// passed-through keycode means exactly what the physical key meant.
fn send_virtual_keyboard_keymap(
    keyboard: &ZwpVirtualKeyboardV1,
    text: &str,
) -> Result<(), InputMethodError> {
    let fd = rustix::fs::memfd_create(
        "wayexpand-pass-through-keymap",
        rustix::fs::MemfdFlags::CLOEXEC,
    )
    .map_err(|error| InputMethodError::Keymap(error.to_string()))?;
    let mut file = File::from(fd);
    file.write_all(text.as_bytes())
        .and_then(|()| file.write_all(&[0]))
        .and_then(|()| file.flush())
        .map_err(|error| InputMethodError::Keymap(error.to_string()))?;
    let size = u32::try_from(text.len() + 1)
        .map_err(|_| InputMethodError::Keymap("keymap too large".into()))?;
    keyboard.keymap(wl_keyboard::KeymapFormat::XkbV1.into(), file.as_fd(), size);
    Ok(())
}

/// Key pass-through through a `zwp_virtual_keyboard_v1` created on the
/// input method's own Wayland connection. Compositors exempt an input
/// method's own virtual keyboard from its keyboard grab (Sway, Hyprland), so
/// passed-through keys reach the application instead of looping back. Used
/// where no libei/EIS server exists.
struct VirtualKeyboardPassThrough {
    keyboard: ZwpVirtualKeyboardV1,
    connection: Connection,
    keymap_ready: Arc<AtomicBool>,
    epoch: Instant,
}

const VIRTUAL_KEYBOARD_PASS_THROUGH: &str = "input-method-virtual-keyboard";

impl VirtualKeyboardPassThrough {
    fn unsupported(&self) -> InjectorError {
        InjectorError {
            backend: VIRTUAL_KEYBOARD_PASS_THROUGH,
            message: "the pass-through keyboard only forwards key events".into(),
            retryable: false,
        }
    }
}

impl TextInjector for VirtualKeyboardPassThrough {
    fn name(&self) -> &'static str {
        VIRTUAL_KEYBOARD_PASS_THROUGH
    }

    fn capabilities(&self) -> InjectorCapabilities {
        InjectorCapabilities {
            insertion_mode: "same-client wlroots virtual-keyboard key pass-through",
            key_passthrough: true,
            ..InjectorCapabilities::default()
        }
    }

    fn status_detail(&self) -> &'static str {
        "virtual-keyboard pass-through"
    }

    fn erase(&mut self, _trigger: &str) -> Result<(), InjectorError> {
        Err(self.unsupported())
    }

    fn insert(&mut self, _text: &str) -> Result<(), InjectorError> {
        Err(self.unsupported())
    }

    fn inject_key(&mut self, keycode: u32) -> Result<(), InjectorError> {
        self.inject_key_event(keycode, Modifiers::default(), KeyEventState::Pressed)?;
        self.inject_key_event(keycode, Modifiers::default(), KeyEventState::Released)
    }

    fn inject_key_event(
        &mut self,
        keycode: u32,
        _modifiers: Modifiers,
        state: KeyEventState,
    ) -> Result<(), InjectorError> {
        // Modifier state travels with the mirrored keymap and the grab's
        // modifier events; the compositor also derives it from the keys.
        if !self.keymap_ready.load(Ordering::Acquire) {
            return Err(InjectorError {
                backend: VIRTUAL_KEYBOARD_PASS_THROUGH,
                message: "the keyboard grab has not provided a keymap yet".into(),
                retryable: true,
            });
        }
        let time = u32::try_from(self.epoch.elapsed().as_millis() % u128::from(u32::MAX))
            .unwrap_or_default();
        let wire_state = match state {
            KeyEventState::Pressed => wl_keyboard::KeyState::Pressed,
            KeyEventState::Released => wl_keyboard::KeyState::Released,
        };
        self.keyboard.key(time, keycode, wire_state.into());
        self.connection.flush().map_err(|error| InjectorError {
            backend: VIRTUAL_KEYBOARD_PASS_THROUGH,
            message: error.to_string(),
            retryable: true,
        })
    }
}

impl Drop for VirtualKeyboardPassThrough {
    fn drop(&mut self) {
        self.keyboard.destroy();
        let _ = self.connection.flush();
    }
}

trait WaylandEventTransport: Send {
    fn as_fd(&self) -> BorrowedFd<'_>;
    fn flush(&self) -> Result<(), InputMethodError>;
    fn dispatch(&mut self, state: &mut StateData) -> Result<(), InputMethodError>;
}

struct ConnectedWaylandTransport {
    connection: Connection,
    event_queue: EventQueue<StateData>,
}

impl WaylandEventTransport for ConnectedWaylandTransport {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.connection.as_fd()
    }

    fn flush(&self) -> Result<(), InputMethodError> {
        self.connection
            .flush()
            .map_err(|error| InputMethodError::Transport(error.to_string()))
    }

    fn dispatch(&mut self, state: &mut StateData) -> Result<(), InputMethodError> {
        self.event_queue
            .blocking_dispatch(state)
            .map(|_| ())
            .map_err(InputMethodError::Dispatch)
    }
}

pub struct InputMethodSource {
    transport: Box<dyn WaylandEventTransport>,
    state: StateData,
    key_pass_through: Option<Box<dyn TextInjector>>,
    /// Optional non-blocking eventfd that ends an idle wait early; see
    /// [`InputMethodSource::set_wake_fd`].
    wake: Option<std::sync::Arc<std::os::fd::OwnedFd>>,
}

impl InputMethodSource {
    /// Probe protocol availability without registering an input-method object
    /// or taking the compositor's keyboard grab.
    pub fn probe() -> Result<(), InputMethodError> {
        let connection = Connection::connect_to_env()?;
        let mut event_queue = connection.new_event_queue();
        let mut state = StateData::new();
        protocol::discover_registry(&connection, &mut event_queue, &mut state)?;
        state.manager.ok_or(InputMethodError::MissingGlobal(
            "zwp_input_method_manager_v2",
        ))?;
        state
            .seat
            .ok_or(InputMethodError::MissingGlobal("wl_seat"))?;
        Ok(())
    }

    /// Connect an input-method session with its mandatory keyboard
    /// pass-through injector.
    ///
    /// The compositor may give this object an exclusive keyboard grab after
    /// activation. Printable text and common editing keys are forwarded via
    /// the input-method commit contract, and unsupported keys are passed
    /// through via a separate lifecycle-aware injector (e.g. libei). Taking
    /// the injector here, rather than attaching it afterwards, means an
    /// active source always has a delivery path for unsupported keys.
    pub fn connect_with_key_pass_through(
        key_pass_through: Box<dyn TextInjector>,
    ) -> Result<Self, InputMethodError> {
        Self::connect(Some(key_pass_through))
    }

    /// Connect with key pass-through through a virtual keyboard on this
    /// same Wayland connection, for compositors that have no libei/EIS
    /// server but exempt an input method's own virtual keyboard from its
    /// grab (Sway, Hyprland). Fails before registering the input method if
    /// the compositor lacks `zwp_virtual_keyboard_manager_v1`, so an active
    /// source always has a delivery path for unsupported keys.
    pub fn connect_with_virtual_keyboard_pass_through() -> Result<Self, InputMethodError> {
        Self::connect(None)
    }

    /// Whether this session offers what
    /// [`Self::connect_with_virtual_keyboard_pass_through`] needs, without
    /// registering an input method.
    pub fn probe_virtual_keyboard_pass_through() -> Result<(), InputMethodError> {
        let connection = Connection::connect_to_env()?;
        let mut event_queue = connection.new_event_queue();
        let mut state = StateData::new();
        protocol::discover_registry(&connection, &mut event_queue, &mut state)?;
        state.manager.ok_or(InputMethodError::MissingGlobal(
            "zwp_input_method_manager_v2",
        ))?;
        state
            .virtual_keyboard_manager
            .ok_or(InputMethodError::MissingGlobal(
                "zwp_virtual_keyboard_manager_v1",
            ))?;
        state
            .seat
            .ok_or(InputMethodError::MissingGlobal("wl_seat"))?;
        Ok(())
    }

    fn connect(key_pass_through: Option<Box<dyn TextInjector>>) -> Result<Self, InputMethodError> {
        let connection = Connection::connect_to_env()?;
        let mut event_queue = connection.new_event_queue();
        let mut state = StateData::new();
        let qh = event_queue.handle();
        protocol::discover_registry(&connection, &mut event_queue, &mut state)?;
        let manager = state
            .manager
            .clone()
            .ok_or(InputMethodError::MissingGlobal(
                "zwp_input_method_manager_v2",
            ))?;
        let seat = state
            .seat
            .clone()
            .ok_or(InputMethodError::MissingGlobal("wl_seat"))?;
        // The pass-through keyboard must exist before the input method, so
        // no grab can be granted without a delivery path.
        let key_pass_through = match key_pass_through {
            Some(injector) => injector,
            None => {
                let virtual_keyboard_manager = state.virtual_keyboard_manager.clone().ok_or(
                    InputMethodError::MissingGlobal("zwp_virtual_keyboard_manager_v1"),
                )?;
                let keyboard = virtual_keyboard_manager.create_virtual_keyboard(&seat, &qh, ());
                state.virtual_keyboard = Some(keyboard.clone());
                Box::new(VirtualKeyboardPassThrough {
                    keyboard,
                    connection: connection.clone(),
                    keymap_ready: Arc::clone(&state.virtual_keyboard_keymap_ready),
                    epoch: Instant::now(),
                })
            }
        };
        state.input_method = Some(manager.get_input_method(&seat, &qh, ()));
        connection
            .flush()
            .map_err(|error| InputMethodError::Protocol(error.to_string()))?;
        Ok(Self {
            transport: Box::new(ConnectedWaylandTransport {
                connection,
                event_queue,
            }),
            state,
            key_pass_through: Some(key_pass_through),
            wake: None,
        })
    }

    /// Attach a separate injector for passing through unsupported keys
    /// (Escape, arrows, F-keys, modifiers, etc.) from the input-method-v2
    /// exclusive grab. The injector must preserve individual press and release
    /// events; the default trait implementation rejects releases safely.
    pub fn with_key_pass_through(mut self, injector: Box<dyn TextInjector>) -> Self {
        self.key_pass_through = Some(injector);
        self
    }

    /// Report the separately attached keyboard injector. The input-method
    /// text injector and the key pass-through injector are different protocol
    /// paths; status consumers must not infer keyboard capabilities from the
    /// former.
    pub fn key_pass_through_capabilities(&self) -> Option<InjectorCapabilities> {
        self.key_pass_through
            .as_ref()
            .map(|injector| injector.capabilities())
    }

    /// Return the negotiated mode of the separate keyboard injector for
    /// diagnostics. An input-method session otherwise has no text-injector
    /// mode to report because its text path is the Wayland protocol itself.
    pub fn key_pass_through_status_detail(&self) -> Option<&'static str> {
        self.key_pass_through
            .as_ref()
            .map(|injector| injector.status_detail())
            .filter(|detail| !detail.is_empty())
    }

    /// Best-effort cleanup for a lost input-method or pass-through transport.
    /// The input-method grab may disappear without delivering physical key-up
    /// events, so every key the virtual injector believes is held must be
    /// released before the injector is dropped or replaced.
    fn release_virtual_keys(&mut self) {
        let injector = self
            .key_pass_through
            .as_mut()
            .map(|injector| injector.as_mut() as &mut dyn TextInjector);
        release_virtual_keys_from_state(&mut self.state, injector);
    }

    /// Install a non-blocking eventfd that ends [`Self::next_event_timeout`]
    /// early when another thread has work for the caller. The source drains
    /// it when it fires.
    pub fn set_wake_fd(&mut self, wake: Option<std::sync::Arc<std::os::fd::OwnedFd>>) {
        self.wake = wake;
    }

    /// Poll for one event without indefinitely blocking lifecycle handling in
    /// a daemon. This is intentionally an additive API; `InputSource::next_event`
    /// remains the blocking interface for simple consumers.
    pub fn next_event_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<InputEvent>, InputSourceError> {
        if let Some(event) = self.next_ready_event()? {
            return Ok(Some(event));
        }
        if protocol::fire_key_repeat(
            &mut self.state,
            &TransportOutput(self.transport.as_ref()),
            Instant::now(),
        ) {
            if let Some(event) = self.next_ready_event()? {
                return Ok(Some(event));
            }
        }
        // Wake in time for the next repeat of a held key, and to release
        // held output when the client does not answer its commit.
        let timeout = self.state.key_repeat.map_or(timeout, |repeat| {
            timeout.min(repeat.next_at.saturating_duration_since(Instant::now()))
        });
        let timeout = self.state.pacer.deadline().map_or(timeout, |deadline| {
            timeout.min(deadline.saturating_duration_since(Instant::now()))
        });
        if let Err(error) = self.transport.flush() {
            self.release_virtual_keys();
            return Err(source_error(error));
        }
        let Some((revents, woken)) = poll_connection_with_wake(
            self.transport.as_fd(),
            self.wake.as_deref().map(AsFd::as_fd),
            timeout,
        )
        .map_err(|error| source_error(InputMethodError::Transport(error.to_string())))?
        else {
            return Ok(None);
        };
        if woken && revents.is_empty() {
            // Only the wake descriptor fired: let the caller run.
            return Ok(None);
        }
        if connection_poll_failed(revents) {
            self.release_virtual_keys();
            return Err(source_error(InputMethodError::Transport(format!(
                "Wayland connection became unavailable ({revents:?})"
            ))));
        }
        if let Err(error) = self.transport.dispatch(&mut self.state) {
            self.release_virtual_keys();
            return Err(source_error(error));
        }
        self.next_ready_event()
    }

    /// The next event for the matcher from what has already arrived: queued
    /// events first, then held-back keyboard input, handled one item at a
    /// time so that each key reaches the client only after the matcher has
    /// acted on the one before it.
    fn next_ready_event(&mut self) -> Result<Option<InputEvent>, InputSourceError> {
        loop {
            self.flush_paced();
            if let Some(error) = self.state.error.take() {
                self.release_virtual_keys();
                return Err(source_error(error));
            }
            if let Some(event) = self.state.events.pop_front() {
                if let Some(event) = self.deliver_event(event)? {
                    return Ok(Some(event));
                }
                continue;
            }
            if self.state.deferred_grab.is_empty() {
                self.state.emergency_passthrough = false;
                return Ok(None);
            }
            protocol::replay_deferred_grab_input(
                &mut self.state,
                &TransportOutput(self.transport.as_ref()),
            );
        }
    }

    fn flush_paced(&mut self) {
        let transport = self.transport.as_ref();
        flush_paced_output(&mut self.state, || {
            transport.flush().map_err(|error| error.to_string())
        });
    }

    /// Send all held output, in order, waiting for the compositor to answer
    /// each commit (at most `pacing::ACK_WAIT` per commit), so the next
    /// request carries a fresh serial.
    fn settle_paced_output(&mut self) -> Result<(), InputMethodError> {
        loop {
            self.flush_paced();
            if let Some(error) = self.state.error.take() {
                return Err(error);
            }
            let Some(remaining) = self.state.pacer.wait_remaining(Instant::now()) else {
                if self.state.pacer.has_queued() {
                    continue;
                }
                return Ok(());
            };
            let ready = poll_connection_with_wake(self.transport.as_fd(), None, remaining)
                .map_err(|error| InputMethodError::Transport(error.to_string()))?;
            if let Some((revents, _)) = ready {
                if connection_poll_failed(revents) {
                    return Err(InputMethodError::Transport(format!(
                        "Wayland connection became unavailable ({revents:?})"
                    )));
                }
                self.transport.dispatch(&mut self.state)?;
            }
        }
    }

    /// The client's latest report can lag behind text this input method
    /// committed itself: when a commit's answer is later than
    /// `pacing::ACK_WAIT`, an answer to an older commit is taken as its
    /// answer, and the stale text replaces the model. Before the trigger
    /// check refuses, read further reports until `pacing::REPORT_GRACE`
    /// after the last commit. Nothing is sent here. Waiting stops at an
    /// input-context boundary, which [`Self::prepare_replacement`] refuses
    /// even if the new field ends with the same text. Keys typed meanwhile
    /// stay deferred behind the replacement, as they would without the wait.
    /// The trigger check still decides, so a client that never reports the
    /// trigger still refuses.
    ///
    /// `generation` is the input-context generation the replacement belongs
    /// to; a boundary already passed (while settling) ends the wait at once.
    fn await_trigger_report(
        &mut self,
        trigger: &str,
        generation: u64,
    ) -> Result<(), InjectorError> {
        let transport_error = |message: String| InjectorError {
            backend: SOURCE_NAME,
            message,
            retryable: true,
        };
        while !surrounding_ends_with_trigger(self.state.surrounding_text.as_ref(), trigger) {
            // A report after a boundary describes another field, even if it
            // ends with the same trigger; the caller refuses.
            if self.state.context_generation != generation {
                break;
            }
            // Re-read each time: a focus boundary discards the deadline.
            let Some(deadline) = self.state.pacer.report_deadline() else {
                break;
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let ready = poll_connection_with_wake(self.transport.as_fd(), None, remaining)
                .map_err(|error| transport_error(error.to_string()))?;
            let Some((revents, _)) = ready else {
                continue;
            };
            if connection_poll_failed(revents) {
                return Err(transport_error(format!(
                    "Wayland connection became unavailable ({revents:?})"
                )));
            }
            self.transport
                .dispatch(&mut self.state)
                .map_err(|error| transport_error(error.to_string()))?;
        }
        Ok(())
    }

    /// Everything before a replacement's requests are sent: settle held
    /// output, wait for a lagging report, and return the trigger's byte
    /// length. Refuses if the input context changed after the match: a
    /// boundary still queued behind the matched key, or one that arrived
    /// while settling or waiting. Either way the field now described may not
    /// be the one the trigger was typed in, even if it ends with the same
    /// text.
    fn prepare_replacement(&mut self, trigger: &str) -> Result<u32, InjectorError> {
        let context_changed = || InjectorError {
            backend: SOURCE_NAME,
            message: InjectorError::REFUSAL_TARGET_TEXT_MISMATCH.into(),
            retryable: false,
        };
        if self
            .state
            .events
            .iter()
            .any(|event| matches!(event, InputEvent::FocusChanged { .. }))
        {
            return Err(context_changed());
        }
        let generation = self.state.context_generation;
        self.settle_paced_output().map_err(|error| InjectorError {
            backend: SOURCE_NAME,
            message: error.to_string(),
            retryable: true,
        })?;
        self.await_trigger_report(trigger, generation)?;
        if self.state.context_generation != generation {
            return Err(context_changed());
        }
        trigger_delete_length(self.state.surrounding_text.as_ref(), trigger)
    }

    /// Hand a queued event to the caller. A `Reset` marks a pass-through
    /// key, which reaches the client before the matcher sees what it means;
    /// `None` is a key the matcher ignores.
    fn deliver_event(&mut self, event: InputEvent) -> Result<Option<InputEvent>, InputSourceError> {
        if !matches!(event, InputEvent::Reset) {
            return Ok(Some(event));
        }
        // A key passed through the virtual keyboard must not overtake text
        // still held for the input method.
        if let Err(error) = self.settle_paced_output() {
            self.release_virtual_keys();
            return Err(source_error(error));
        }
        let injector = self
            .key_pass_through
            .as_mut()
            .map(|injector| injector.as_mut() as &mut dyn TextInjector);
        let transport = self.transport.as_ref();
        let result = deliver_pending_pass_through(&mut self.state, injector, |state, text| {
            protocol::GrabOutput::commit(&TransportOutput(transport), state, text);
        });
        if result.is_err() {
            self.release_virtual_keys();
        }
        result
    }
}

impl Drop for InputMethodSource {
    fn drop(&mut self) {
        self.release_virtual_keys();
        clear_input_events(&mut self.state.events);
        self.state.deferred_grab.clear();
        clear_surrounding_text(&mut self.state.surrounding_text);
        clear_surrounding_text(&mut self.state.pending_surrounding_text);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ReplacementRequest<'a> {
    DeleteSurroundingText { before: u32, after: u32 },
    CommitString(&'a str),
    Done(u32),
}

/// Queue a complete input-method replacement batch and flush it once. Keeping
/// this ordering in one helper makes it possible to test the ambiguous
/// acknowledgement boundary without a live compositor.
fn send_replacement_batch<'a>(
    delete_bytes: u32,
    text: &'a str,
    serial: u32,
    mut queue: impl FnMut(ReplacementRequest<'a>),
    flush: impl FnOnce() -> Result<(), InputMethodError>,
) -> Result<(), InputMethodError> {
    queue(ReplacementRequest::DeleteSurroundingText {
        before: delete_bytes,
        after: 0,
    });
    if !text.is_empty() {
        queue(ReplacementRequest::CommitString(text));
    }
    queue(ReplacementRequest::Done(serial));
    flush()
}

fn roundtrip_with_timeout(
    connection: &Connection,
    event_queue: &mut EventQueue<StateData>,
    state: &mut StateData,
    timeout: Duration,
) -> Result<(), InputMethodError> {
    let qh = event_queue.handle();
    state.initial_roundtrip_done = false;
    connection.display().sync(&qh, ());
    connection
        .flush()
        .map_err(|error| InputMethodError::Protocol(error.to_string()))?;
    let deadline = Instant::now() + timeout;

    while !state.initial_roundtrip_done {
        event_queue.dispatch_pending(state)?;
        if state.initial_roundtrip_done {
            break;
        }
        let Some(guard) = connection.prepare_read() else {
            continue;
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(InputMethodError::Timeout(
                "Wayland registry roundtrip timed out".into(),
            ));
        }
        let timeout = rustix::event::Timespec {
            tv_sec: remaining.as_secs().try_into().unwrap_or(i64::MAX),
            tv_nsec: remaining.subsec_nanos().into(),
        };
        let fd = guard.connection_fd();
        let mut fds = [rustix::event::PollFd::new(
            &fd,
            rustix::event::PollFlags::IN
                | rustix::event::PollFlags::ERR
                | rustix::event::PollFlags::HUP
                | rustix::event::PollFlags::NVAL,
        )];
        let ready = match rustix::event::poll(&mut fds, Some(&timeout)) {
            // Interrupted by a handled signal: cancel this read and wait again.
            Err(rustix::io::Errno::INTR) => continue,
            result => result.map_err(|error| InputMethodError::Protocol(error.to_string()))?,
        };
        if ready == 0 {
            return Err(InputMethodError::Timeout(
                "Wayland registry roundtrip timed out".into(),
            ));
        }
        let revents = fds[0].revents();
        if connection_poll_failed(revents) {
            return Err(InputMethodError::Protocol(format!(
                "Wayland connection became unavailable ({revents:?})"
            )));
        }
        guard
            .read()
            .map_err(|error| InputMethodError::Protocol(error.to_string()))?;
    }
    Ok(())
}

impl TextInjector for InputMethodSource {
    // `move_cursor_left` is not overridden (falls back to the trait's
    // no-op default): `zwp_input_method_v2` offers only `commit_string`
    // and `delete_surrounding_text`, and every `commit_string` leaves the
    // cursor immediately after the text it just inserted with no protocol
    // request to move it back within already-committed text. Re-deleting
    // and re-committing the trailing text would just land the cursor at
    // the end again, so there is no sequence of requests in this protocol
    // that achieves `{{cursor}}` placement -- unlike the keyboard-level
    // backends (libei, wlroots), which can synthesize an actual Left key.
    fn name(&self) -> &'static str {
        SOURCE_NAME
    }

    fn capabilities(&self) -> InjectorCapabilities {
        InjectorCapabilities {
            clipboard_assisted_replace: false,
            insertion_mode: "input-method-v2 text",
            max_text_chars: 0,
            expected_throughput_chars_per_sec: None,
            atomic_replace: true,
            // `trigger_delete_length` refuses unless surrounding text ends
            // with the trigger, and delete + commit share one `done`.
            replacement_guarantee: wayexpand_core::ReplacementGuarantee::Atomic,
            full_unicode: true,
            layout_checked_text: false,
            cursor_reposition: false,
            key_passthrough: false,
            checkpoints_show_progress: false,
        }
    }

    fn replace_error_may_have_applied(&self) -> bool {
        // `flush` can report an error after the compositor received the full
        // delete/commit batch, so every replace error must be handled as an
        // uncertain outcome by the caller.
        true
    }

    fn erase(&mut self, trigger: &str) -> Result<(), InjectorError> {
        let bytes = self.prepare_replacement(trigger)?;
        let Some(input_method) = self.state.input_method.as_ref() else {
            return Err(InjectorError {
                backend: SOURCE_NAME,
                message: "input method is not active".into(),
                retryable: true,
            });
        };
        input_method.delete_surrounding_text(bytes, 0);
        input_method.commit(self.state.commit_serial);
        self.transport.flush().map_err(|error| InjectorError {
            backend: SOURCE_NAME,
            message: error.to_string(),
            retryable: true,
        })?;
        self.state.pacer.note_sent(Instant::now());
        optimistic_replace(&mut self.state.surrounding_text, trigger, "")
    }

    fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
        validate_commit_text(text)?;
        if text.is_empty() {
            return Ok(());
        }
        self.settle_paced_output().map_err(|error| InjectorError {
            backend: SOURCE_NAME,
            message: error.to_string(),
            retryable: true,
        })?;
        let Some(input_method) = self.state.input_method.as_ref() else {
            return Err(InjectorError {
                backend: SOURCE_NAME,
                message: "input method is not active".into(),
                retryable: true,
            });
        };
        input_method.commit_string(text.to_owned());
        input_method.commit(self.state.commit_serial);
        self.transport.flush().map_err(|error| InjectorError {
            backend: SOURCE_NAME,
            message: error.to_string(),
            retryable: true,
        })?;
        self.state.pacer.note_sent(Instant::now());
        optimistic_commit(&mut self.state.surrounding_text, text);
        Ok(())
    }

    fn replace(&mut self, trigger: &str, text: &str) -> Result<(), InjectorError> {
        validate_commit_text(text)?;
        let bytes = self.prepare_replacement(trigger)?;
        let Some(input_method) = self.state.input_method.as_ref() else {
            return Err(InjectorError {
                backend: SOURCE_NAME,
                message: "input method is not active".into(),
                retryable: true,
            });
        };
        send_replacement_batch(
            bytes,
            text,
            self.state.commit_serial,
            |request| match request {
                ReplacementRequest::DeleteSurroundingText { before, after } => {
                    input_method.delete_surrounding_text(before, after)
                }
                ReplacementRequest::CommitString(text) => {
                    input_method.commit_string(text.to_owned())
                }
                ReplacementRequest::Done(serial) => input_method.commit(serial),
            },
            || self.transport.flush(),
        )
        .map_err(|error| InjectorError {
            backend: SOURCE_NAME,
            message: error.to_string(),
            retryable: true,
        })?;
        self.state.pacer.note_sent(Instant::now());
        optimistic_replace(&mut self.state.surrounding_text, trigger, text)
    }
}

/// Replace bytes in the retained compositor context and erase any bytes that
/// fell beyond the new logical length. `String::replace_range` shifts data but
/// does not promise to wipe the old tail when the result is shorter.
fn replace_surrounding_range(
    text: &mut Zeroizing<String>,
    range: std::ops::Range<usize>,
    replacement: &str,
) {
    let old_len = text.len();
    let new_len = old_len - (range.end - range.start) + replacement.len();
    if new_len > text.capacity() {
        // Growing beyond the current allocation would otherwise reallocate
        // and free an unwiped copy. Build the new value first, wipe the old
        // allocation while it is still owned, then replace it.
        let mut updated = String::with_capacity(new_len);
        updated.push_str(&text[..range.start]);
        updated.push_str(replacement);
        updated.push_str(&text[range.end..]);
        text.zeroize();
        *text = Zeroizing::new(updated);
        return;
    }

    // Keep edits in the existing allocation. The range is validated as a
    // UTF-8 boundary by callers, and the final bytes are valid UTF-8 because
    // the prefix, replacement, and suffix are each valid strings.
    // SAFETY: the bytes may be invalid UTF-8 only inside this block; every
    // path leaves prefix + replacement + suffix, each valid UTF-8 split at
    // boundaries the callers validated.
    unsafe {
        let bytes = text.as_mut_vec();
        let replacement_end = range.start + replacement.len();
        if new_len > old_len {
            // Extend within the existing capacity (no reallocation) so the
            // suffix can shift right inside the initialized length.
            bytes.resize(new_len, 0);
        }
        bytes.copy_within(range.end..old_len, replacement_end);
        bytes[range.start..replacement_end].copy_from_slice(replacement.as_bytes());
        if new_len < old_len {
            // Wipe the truncated old suffix before shrinking the length.
            bytes[new_len..old_len].zeroize();
            bytes.truncate(new_len);
        }
    }
}

fn optimistic_commit(surrounding: &mut Option<SurroundingText>, text: &str) {
    let Some(surrounding) = surrounding.as_mut() else {
        return;
    };
    let Ok(cursor) = usize::try_from(surrounding.cursor) else {
        return;
    };
    let Ok(anchor) = usize::try_from(surrounding.anchor) else {
        return;
    };
    if cursor > surrounding.text.len()
        || anchor > surrounding.text.len()
        || !surrounding.text.is_char_boundary(cursor)
        || !surrounding.text.is_char_boundary(anchor)
    {
        return;
    }
    let start = cursor.min(anchor);
    let end = cursor.max(anchor);
    replace_surrounding_range(&mut surrounding.text, start..end, text);
    let new_cursor = start + text.len();
    let Ok(new_cursor) = u32::try_from(new_cursor) else {
        return;
    };
    surrounding.cursor = new_cursor;
    surrounding.anchor = new_cursor;
}

/// Mirror a forwarded `delete_surrounding_text(before, after)` in the
/// retained model. A request that does not fit the model on UTF-8
/// boundaries makes the model unusable until the client reports again.
fn optimistic_delete(surrounding: &mut Option<SurroundingText>, before: u32, after: u32) {
    let Some(model) = surrounding.as_mut() else {
        return;
    };
    let range = (|| {
        // The protocol counts bytes before and after the cursor; a
        // selection is deleted by spanning it from the cursor.
        let cursor = usize::try_from(model.cursor).ok()?;
        let start = cursor.checked_sub(usize::try_from(before).ok()?)?;
        let end = cursor.checked_add(usize::try_from(after).ok()?)?;
        (end <= model.text.len()
            && model.text.is_char_boundary(start)
            && model.text.is_char_boundary(end))
        .then_some(start..end)
    })();
    let Some(range) = range else {
        clear_surrounding_text(surrounding);
        return;
    };
    let Ok(cursor) = u32::try_from(range.start) else {
        clear_surrounding_text(surrounding);
        return;
    };
    replace_surrounding_range(&mut model.text, range, "");
    model.cursor = cursor;
    model.anchor = cursor;
}

fn optimistic_replace(
    surrounding: &mut Option<SurroundingText>,
    trigger: &str,
    text: &str,
) -> Result<(), InjectorError> {
    let bytes = trigger_delete_length(surrounding.as_ref(), trigger)?;
    let Some(surrounding) = surrounding.as_mut() else {
        return Err(InjectorError {
            backend: SOURCE_NAME,
            message: "surrounding text is unavailable after replacement".into(),
            retryable: true,
        });
    };
    let cursor = usize::try_from(surrounding.cursor).map_err(|_| InjectorError {
        backend: SOURCE_NAME,
        message: "surrounding text cursor is invalid after replacement".into(),
        retryable: true,
    })?;
    let start = cursor
        .checked_sub(usize::try_from(bytes).unwrap_or(usize::MAX))
        .ok_or_else(|| InjectorError {
            backend: SOURCE_NAME,
            message: "replacement trigger exceeds surrounding text".into(),
            retryable: true,
        })?;
    replace_surrounding_range(&mut surrounding.text, start..cursor, text);
    let new_cursor = start + text.len();
    surrounding.cursor = u32::try_from(new_cursor).map_err(|_| InjectorError {
        backend: SOURCE_NAME,
        message: "replacement cursor exceeds protocol range".into(),
        retryable: false,
    })?;
    surrounding.anchor = surrounding.cursor;
    Ok(())
}

fn trigger_delete_length(
    surrounding: Option<&SurroundingText>,
    trigger: &str,
) -> Result<u32, InjectorError> {
    if !surrounding_ends_with_trigger(surrounding, trigger) {
        // The cursor moved, more text arrived, or the client's report is
        // missing or stale. Nothing has been sent, and the connection is
        // healthy: refuse this expansion without reconnecting.
        return Err(InjectorError {
            backend: SOURCE_NAME,
            message: InjectorError::REFUSAL_TARGET_TEXT_MISMATCH.into(),
            retryable: false,
        });
    }
    u32::try_from(trigger.len()).map_err(|_| InjectorError {
        backend: SOURCE_NAME,
        message: "trigger byte length exceeds protocol range".into(),
        retryable: false,
    })
}

fn surrounding_ends_with_trigger(surrounding: Option<&SurroundingText>, trigger: &str) -> bool {
    let Some(surrounding) = surrounding else {
        return false;
    };
    if surrounding.cursor != surrounding.anchor {
        return false;
    }
    let Ok(cursor) = usize::try_from(surrounding.cursor) else {
        return false;
    };
    if cursor > surrounding.text.len() || !surrounding.text.is_char_boundary(cursor) {
        return false;
    }
    let Some(start) = cursor.checked_sub(trigger.len()) else {
        return false;
    };
    surrounding.text.get(start..cursor) == Some(trigger)
}

fn validate_commit_text(text: &str) -> Result<(), InjectorError> {
    if text.len() > MAX_COMMIT_TEXT_BYTES {
        return Err(InjectorError {
            backend: SOURCE_NAME,
            message: format!(
                "replacement is {} bytes; input-method commit limit is {MAX_COMMIT_TEXT_BYTES}",
                text.len()
            ),
            retryable: false,
        });
    }
    if let Some(character) = text
        .chars()
        .find(|character| character.is_control() && !matches!(character, '\n' | '\r' | '\t'))
    {
        return Err(InjectorError {
            backend: SOURCE_NAME,
            message: format!(
                "replacement contains unsupported control character U+{:04X}",
                character as u32
            ),
            retryable: false,
        });
    }
    Ok(())
}

impl InputSource for InputMethodSource {
    fn name(&self) -> &'static str {
        SOURCE_NAME
    }

    fn capabilities(&self) -> InputSourceCapabilities {
        InputSourceCapabilities {
            key_passthrough: self.key_pass_through.is_some(),
            ..InputSourceCapabilities::INPUT_METHOD_V2
        }
    }

    fn next_event(&mut self) -> Result<InputEvent, InputSourceError> {
        loop {
            if let Some(event) = self.next_ready_event()? {
                return Ok(event);
            }
            if let Err(error) = self.transport.dispatch(&mut self.state) {
                self.release_virtual_keys();
                return Err(source_error(error));
            }
        }
    }
}

#[cfg(test)]
mod tests;
