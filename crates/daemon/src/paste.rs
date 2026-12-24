//! Paste mode: deliver eligible replacements through the clipboard and the
//! focused application's paste key instead of typing them key by key.
//!
//! Typing a multi-line replacement into a shell runs each line as its Enter
//! arrives, and long replacements are slow and limited by
//! `keystroke_max_chars`. A paste arrives at once, and a shell with bracketed
//! paste holds it until the user presses Enter.
//!
//! The decision is made per transaction from a process-wide mode the reactor
//! publishes for the focused window, like `keystroke_max_chars`, because the
//! output backend runs on its own worker thread. The output assurance gate
//! still wraps this injector, so consent and focus checks apply unchanged.

use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use wayexpand_core::{
    InjectorCapabilities, InjectorError, KeyEventState, Modifiers, OutputCheckpoint,
    OutputProgress, PasteSelection, TerminalPaste, TextInjector,
};

use crate::clipboard::{paste_text, PasteOutcome};

/// Linux evdev code of the V key; terminals paste on Ctrl+Shift+V.
const KEY_V: u32 = 47;
/// Linux evdev code of the Insert key; Shift+Insert pastes the primary
/// selection in xterm-style terminals.
const KEY_INSERT: u32 = 110;
const PRIMARY_PASTE_MODIFIERS: Modifiers = Modifiers {
    ctrl: false,
    alt: false,
    shift: true,
    super_key: false,
};
const PASTE_MODIFIERS: Modifiers = Modifiers {
    ctrl: true,
    alt: false,
    shift: true,
    super_key: false,
};

#[cfg(test)]
fn paste_shortcut_modifiers(planned: PlannedDelivery) -> Modifiers {
    paste_shortcut(planned).2
}

/// The selection, key and modifiers of the paste, all from the
/// transaction's checked destination.
fn paste_shortcut(planned: PlannedDelivery) -> (PasteSelection, u32, Modifiers) {
    if planned.policy.primary && planned.policy.terminal {
        return (PasteSelection::Primary, KEY_INSERT, PRIMARY_PASTE_MODIFIERS);
    }
    let modifiers = Modifiers {
        shift: planned.policy.terminal,
        ..PASTE_MODIFIERS
    };
    (PasteSelection::Clipboard, KEY_V, modifiers)
}

/// All focus-dependent paste decisions are published together. Separate
/// atomics allowed the output worker to observe a mixture of two focus
/// policies while the reactor was updating them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FocusedPastePolicy {
    mode: TerminalPaste,
    terminal: bool,
    allow_clipboard_loss: bool,
    allow_multiline_typing: bool,
    /// Paste through the primary selection with Shift+Insert. Only ever set
    /// for a listed terminal.
    primary: bool,
    /// The focused window's application is known. Formatted snippets are
    /// pasted with Ctrl+V only then: in an unknown window, perhaps an
    /// unlisted terminal, Ctrl+V may not paste.
    known_app: bool,
}

static ACTIVE_POLICY: AtomicU8 = AtomicU8::new(0);

fn encode(mode: TerminalPaste) -> u8 {
    match mode {
        TerminalPaste::Off => 0,
        TerminalPaste::Multiline => 1,
        TerminalPaste::Always => 2,
    }
}

fn decode(code: u8) -> TerminalPaste {
    match code {
        1 => TerminalPaste::Multiline,
        2 => TerminalPaste::Always,
        _ => TerminalPaste::Off,
    }
}

fn encode_policy(policy: FocusedPastePolicy) -> u8 {
    encode(policy.mode)
        | (u8::from(policy.terminal) << 2)
        | (u8::from(policy.allow_clipboard_loss) << 3)
        | (u8::from(policy.allow_multiline_typing) << 4)
        | (u8::from(policy.primary) << 5)
        | (u8::from(policy.known_app) << 6)
}

fn decode_policy(code: u8) -> FocusedPastePolicy {
    FocusedPastePolicy {
        mode: decode(code & 0b11),
        terminal: code & (1 << 2) != 0,
        allow_clipboard_loss: code & (1 << 3) != 0,
        allow_multiline_typing: code & (1 << 4) != 0,
        primary: code & (1 << 5) != 0,
        known_app: code & (1 << 6) != 0,
    }
}

fn focused_policy() -> FocusedPastePolicy {
    decode_policy(ACTIVE_POLICY.load(Ordering::Acquire))
}

/// Publish the paste mode for the focused window. Called by the reactor
/// whenever focus or configuration may have changed.
pub(crate) fn update_focused_mode(engine: &wayexpand_core::ExpansionEngine) {
    let terminal = engine.focused_app_is_listed_terminal();
    let (mode, gui_paste) = focused_mode(
        engine.terminal_paste(),
        terminal,
        engine.focused_app_is_terminal(),
    );
    publish_mode(
        mode,
        terminal,
        (terminal || gui_paste) && engine.terminal_paste_allow_clipboard_loss(),
        terminal && engine.terminal_paste_allow_multiline_typing(),
        terminal && engine.terminal_paste_selection() == wayexpand_core::PasteSelection::Primary,
        engine
            .current_window()
            .and_then(|window| window.app_id.as_deref())
            .is_some_and(|app_id| !app_id.trim().is_empty()),
    );
}

/// Paste mode for the focused window, and whether it is a GUI paste.
///
/// Listed terminals use the configured mode and Ctrl+Shift+V. Apps in
/// `raw_capture_apps` (in `evdev_scope` but not a listed terminal) use the
/// configured paste policy with Ctrl+V. In particular, `multiline` keeps
/// ordinary short replacements on the direct typing route; this avoids
/// needlessly replacing the user's clipboard for the common browser case.
/// Every other window types.
fn focused_mode(
    configured: TerminalPaste,
    listed_terminal: bool,
    evdev_scope: bool,
) -> (TerminalPaste, bool) {
    if listed_terminal {
        (configured, false)
    } else if evdev_scope && configured != TerminalPaste::Off {
        (configured, true)
    } else {
        (TerminalPaste::Off, false)
    }
}

#[cfg(test)]
fn set_active_mode(
    configured: TerminalPaste,
    focused_terminal: bool,
    allow_clipboard_loss: bool,
    allow_multiline_typing: bool,
) {
    let mode = if focused_terminal {
        configured
    } else {
        TerminalPaste::Off
    };
    publish_mode(
        mode,
        focused_terminal,
        allow_clipboard_loss,
        allow_multiline_typing,
        false,
        true,
    );
}

fn publish_mode(
    mode: TerminalPaste,
    focused_terminal: bool,
    allow_clipboard_loss: bool,
    allow_multiline_typing: bool,
    primary: bool,
    known_app: bool,
) {
    ACTIVE_POLICY.store(
        encode_policy(FocusedPastePolicy {
            mode,
            terminal: focused_terminal,
            allow_clipboard_loss,
            allow_multiline_typing,
            primary: primary && focused_terminal,
            known_app,
        }),
        Ordering::Release,
    );
}

pub(crate) fn active_mode() -> TerminalPaste {
    focused_policy().mode
}

/// Content-free classification of the currently published paste destination.
/// This lets diagnostics distinguish an enabled mode from a focused window
/// that actually qualifies for the terminal shortcut.
pub(crate) fn active_destination() -> &'static str {
    let policy = focused_policy();
    if policy.mode == TerminalPaste::Off {
        "none"
    } else if policy.terminal {
        "listed_terminal"
    } else {
        "scoped_application"
    }
}

/// Content-free name of the paste shortcut for the focused window:
/// `ctrl_shift_v` (clipboard, listed terminal), `shift_insert` (primary
/// selection, listed terminal), `ctrl_v` (clipboard, other app) or `none`.
pub(crate) fn active_shortcut() -> &'static str {
    let policy = focused_policy();
    if policy.mode == TerminalPaste::Off {
        return "none";
    }
    match paste_shortcut(PlannedDelivery {
        route: DeliveryRoute::ClipboardPaste,
        policy,
    }) {
        (PasteSelection::Primary, _, _) => "shift_insert",
        (PasteSelection::Clipboard, _, modifiers) if modifiers.shift => "ctrl_shift_v",
        (PasteSelection::Clipboard, _, _) => "ctrl_v",
    }
}

static PASTED: AtomicU64 = AtomicU64::new(0);
static FALLBACKS: AtomicU64 = AtomicU64::new(0);
static UNREAD: AtomicU64 = AtomicU64::new(0);
/// Content-free lifecycle marker for the most recent clipboard paste. A
/// successful clipboard read does not prove that the destination inserted
/// the bytes, so keep publication, shortcut dispatch and transfer distinct.
static LAST_STAGE: AtomicU8 = AtomicU8::new(0);
/// Last failed stage of a clipboard paste transaction. This is a small,
/// content-free enum so a refusal can be diagnosed without logging the
/// trigger, replacement, clipboard data, or backend error text.
static LAST_FAILURE: AtomicU8 = AtomicU8::new(0);
/// How the most recent successfully delivered replacement was sent: the
/// method in the low two bits (`DELIVERY_*`), the paste shortcut above them (`SHORTCUT_*`).
/// Content-free, and set only by [`PasteInjector`].
static LAST_DELIVERY: AtomicU8 = AtomicU8::new(DELIVERY_NONE);
const DELIVERY_NONE: u8 = 0;
const DELIVERY_KEY_SEQUENCE: u8 = 1;
const DELIVERY_CLIPBOARD_TEXT: u8 = 2;
const DELIVERY_CLIPBOARD_HTML: u8 = 3;
const SHORTCUT_NONE: u8 = 0;
const SHORTCUT_CTRL_V: u8 = 1;
const SHORTCUT_CTRL_SHIFT_V: u8 = 2;
const SHORTCUT_SHIFT_INSERT: u8 = 3;

fn record_delivery(method: u8, shortcut: u8) {
    LAST_DELIVERY.store(method | shortcut << 2, Ordering::Relaxed);
}

/// Record a key-sequence delivery once the backend accepted it. A refusal
/// (focus change, layout change, disconnect, cancellation) records nothing,
/// so status keeps reporting the last replacement that was delivered.
fn typed(result: Result<(), InjectorError>) -> Result<(), InjectorError> {
    if result.is_ok() {
        record_delivery(DELIVERY_KEY_SEQUENCE, SHORTCUT_NONE);
    }
    result
}

/// Whether the output backend `backend` (its status name) runs a
/// [`PasteInjector`], so it can paste at all, formatted snippets included.
/// The wlroots virtual keyboard, the input method and IBus type or commit
/// text only, so a formatted snippet arrives there as its plain text.
pub(crate) fn route_pastes(backend: &str) -> bool {
    matches!(backend, "libei" | "uinput")
}

/// Content-free name of the shortcut a formatted snippet would be pasted
/// with in the focused window on `backend`: `ctrl_v`, or `none` when it
/// would be typed as plain text. Unlike `terminal_paste_shortcut`, this
/// does not depend on `terminal_paste`: formatted snippets are pasted into
/// any identified application that is not a listed terminal.
pub(crate) fn formatted_paste_shortcut(backend: &str) -> &'static str {
    let policy = focused_policy();
    if route_pastes(backend) && policy.known_app && !policy.terminal {
        "ctrl_v"
    } else {
        "none"
    }
}

/// How the most recent successfully delivered replacement was sent on
/// `backend`, ignoring later refusals and uncertain outcomes: method
/// (`none`, `key_sequence`, `clipboard_text`, `clipboard_html`, or
/// `not_tracked` on a route that cannot paste) and paste shortcut
/// (`none`, `ctrl_v`, `ctrl_shift_v`, `shift_insert`).
pub(crate) fn last_delivery(backend: &str) -> (&'static str, &'static str) {
    if !route_pastes(backend) {
        return ("not_tracked", "none");
    }
    let value = LAST_DELIVERY.load(Ordering::Relaxed);
    let method = match value & 0b11 {
        DELIVERY_KEY_SEQUENCE => "key_sequence",
        DELIVERY_CLIPBOARD_TEXT => "clipboard_text",
        DELIVERY_CLIPBOARD_HTML => "clipboard_html",
        _ => "none",
    };
    let shortcut = match value >> 2 {
        SHORTCUT_CTRL_V => "ctrl_v",
        SHORTCUT_CTRL_SHIFT_V => "ctrl_shift_v",
        SHORTCUT_SHIFT_INSERT => "shift_insert",
        _ => "none",
    };
    (method, shortcut)
}

/// Content-free paste counters for daemon status.
pub(crate) struct PasteTotals {
    /// Complete clipboard reads observed after the paste shortcut. Wayland
    /// does not establish that the reader was the focused application.
    pub(crate) pasted: u64,
    /// Complete reads captured before the post-dispatch ordering barrier; the
    /// requesting client cannot be distinguished from a clipboard manager.
    pub(crate) dispatch_window_transfers: u64,
    /// Pastes that could not start and were typed instead.
    pub(crate) fallbacks: u64,
    /// Paste keys pressed that no application answered by reading the
    /// clipboard.
    pub(crate) unread: u64,
    pub(crate) last_failure: &'static str,
    pub(crate) last_stage: &'static str,
}

pub(crate) fn totals() -> PasteTotals {
    PasteTotals {
        pasted: PASTED.load(Ordering::Relaxed),
        dispatch_window_transfers: crate::clipboard::dispatch_window_transfers_total(),
        fallbacks: FALLBACKS.load(Ordering::Relaxed),
        unread: UNREAD.load(Ordering::Relaxed),
        last_failure: failure_code(LAST_FAILURE.load(Ordering::Relaxed)).unwrap_or("none"),
        last_stage: paste_stage(LAST_STAGE.load(Ordering::Relaxed)),
    }
}

fn paste_stage(stage: u8) -> &'static str {
    match stage {
        8 => "key_sequence_selected",
        1 => "clipboard_published",
        2 => "paste_shortcut_dispatched",
        3 => "clipboard_transfer_observed",
        4 => "clipboard_transfer_unobserved",
        5 => "clipboard_transfer_incomplete",
        6 => "clipboard_ownership_uncertain",
        7 => "clipboard_transfer_unattributed",
        _ => "idle",
    }
}

/// Stable, content-free code for the failure produced by the current
/// transaction. The code is copied onto that transaction's InjectorError
/// before it leaves this injector; status-wide `last_failure` remains only a
/// compatibility summary and is not used to explain an older expansion.
fn failure_code(code: u8) -> Option<&'static str> {
    Some(match code {
        1 => "trigger_erase_focus_changed",
        2 => "trigger_erase_focus_unconfirmed",
        3 => "trigger_erase_input_interrupted",
        4 => "trigger_erase_output_cancelled",
        5 => "trigger_erase_event_backlog",
        6 => "trigger_erase_device_unavailable",
        7 => "trigger_erase_disconnected",
        8 => "trigger_erase_flush_failed",
        9 => "trigger_erase_other",
        10 => "focus_changed",
        11 => "focus_unconfirmed",
        12 => "input_interrupted",
        13 => "output_cancelled",
        14 => "safety_checkpoint_failed",
        15 => "paste_key_failed",
        16 => "clipboard_rich_content",
        17 => "clipboard_sensitive_metadata",
        18 => "clipboard_mime_limit",
        19 => "clipboard_not_restorable",
        20 => "clipboard_selection_changed",
        21 => "clipboard_preparation_unavailable",
        22 => "terminal_control_keys_refused",
        23 => "clipboard_transfer_unobserved",
        24 => "clipboard_transfer_incomplete",
        25 => "clipboard_ownership_uncertain",
        26 => "clipboard_transfer_unattributed",
        27 => "trigger_restoration_uncertain",
        _ => return None,
    })
}

fn annotate_failure(mut error: InjectorError, code: Option<&'static str>) -> InjectorError {
    if let Some(code) = code {
        error.message = format!("[terminal-paste:{code}] {}", error.message);
    }
    error
}

/// Route capabilities while paste mode is active for the focused window:
/// pasted text is neither limited by `keystroke_max_chars` nor by the
/// keyboard layout. Text this mode would type instead is still checked by
/// the typing backend's own preflight before anything is erased.
pub(crate) fn adjust_capabilities(mut capabilities: InjectorCapabilities) -> InjectorCapabilities {
    if active_mode() != TerminalPaste::Off {
        capabilities.max_text_chars = 0;
        capabilities.full_unicode = true;
        capabilities.clipboard_assisted_replace = true;
    }
    capabilities
}

/// Serializes tests that publish the process-wide paste policy.
#[cfg(test)]
pub(crate) static PASTE_MODE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Publish a focused-window policy for a test elsewhere in the daemon.
#[cfg(test)]
pub(crate) fn publish_test_policy(listed_terminal: bool, known_app: bool) {
    publish_mode(
        TerminalPaste::Off,
        listed_terminal,
        false,
        false,
        false,
        known_app,
    );
}

/// Whether a formatted snippet is pasted (with Ctrl+V) under `policy`:
/// only into a window whose application is known and is not a listed
/// terminal. Anywhere else its plain text goes through the normal planner.
fn rich_paste_policy(
    backend: &'static str,
    text: &str,
    policy: FocusedPastePolicy,
) -> Result<bool, InjectorError> {
    wayexpand_core::validate_output_text(text).map_err(|error| InjectorError {
        backend,
        message: error.to_string(),
        retryable: false,
    })?;
    Ok(policy.known_app && !policy.terminal)
}

/// The rich-paste decision for the focused window, for an output proxy
/// whose worker runs a [`PasteInjector`].
pub(crate) fn rich_paste_planned(backend: &'static str, text: &str) -> Result<bool, InjectorError> {
    rich_paste_policy(backend, text, focused_policy())
}

/// Wraps a keystroke injector and pastes replacements when paste mode is
/// active for the focused terminal.
pub(crate) struct PasteInjector {
    inner: Box<dyn TextInjector>,
    checkpoint: OutputCheckpoint,
    delivery: wayexpand_core::ReplacementDelivery,
    pending_plan: Option<PlannedDelivery>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeliveryRoute {
    ClipboardPaste,
    KeySequence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlannedDelivery {
    route: DeliveryRoute,
    policy: FocusedPastePolicy,
}

impl PasteInjector {
    pub(crate) fn wrap(inner: Box<dyn TextInjector>) -> Box<dyn TextInjector> {
        Box::new(Self {
            inner,
            checkpoint: OutputCheckpoint::default(),
            delivery: wayexpand_core::ReplacementDelivery::Acknowledged,
            pending_plan: None,
        })
    }

    /// Select the delivery route once during transaction preflight. Shared
    /// safety validation is delivery-independent; the wrapped backend's
    /// representability check is used only to choose between key delivery and
    /// clipboard paste, never repeated by this wrapper during the same plan.
    fn plan_delivery(&mut self, text: &str) -> Result<PlannedDelivery, InjectorError> {
        wayexpand_core::validate_output_text(text).map_err(|error| InjectorError {
            backend: self.inner.name(),
            message: error.to_string(),
            retryable: false,
        })?;
        let policy = focused_policy();
        self.refuse_terminal_control_typing(text, policy)?;
        let mode = policy.mode;
        let terminal = policy.terminal;
        let route = if mode != TerminalPaste::Off
            && (has_terminal_control_chars(text)
                || mode.pastes(text, wayexpand_core::keystroke_max_chars()))
        {
            DeliveryRoute::ClipboardPaste
        } else {
            // Only a refusal caused by the text itself (a character the
            // layout cannot type, its length, line breaks) is answered with
            // clipboard delivery. A held modifier, a focus change, an
            // unavailable layout or policy is refused; a lost connection
            // stays retryable so the daemon reconnects.
            match self.inner.preflight_route(text) {
                Ok(()) => DeliveryRoute::KeySequence,
                Err(failure) => route_after_refusal(mode, failure)?,
            }
        };
        if route == DeliveryRoute::KeySequence {
            // This status describes the most recent replacement plan. Without
            // resetting it here, a direct key sequence can inherit the last
            // transaction's clipboard-transfer result and make diagnostics
            // (and clipboard E2E assertions) attribute the wrong route.
            LAST_FAILURE.store(0, Ordering::Relaxed);
            LAST_STAGE.store(8, Ordering::Relaxed);
        }
        tracing::debug!(
            mode = mode.as_str(),
            text_chars = text.chars().count(),
            keystroke_limit = wayexpand_core::keystroke_max_chars(),
            terminal,
            ?route,
            "planned replacement delivery"
        );
        Ok(PlannedDelivery { route, policy })
    }

    fn take_or_plan_delivery(&mut self, text: &str) -> Result<PlannedDelivery, InjectorError> {
        let planned = match self.pending_plan.take() {
            Some(planned) => planned,
            None => self.plan_delivery(text)?,
        };
        if planned.policy != focused_policy() {
            return Err(InjectorError {
                backend: self.inner.name(),
                message: "terminal delivery mode changed after output preflight".into(),
                retryable: false,
            });
        }
        Ok(planned)
    }

    /// Paste `text`. `before_press` runs once the text is on the clipboard
    /// and before the paste key, so a trigger is erased only after the
    /// clipboard is known to be usable. Returns `Ok(false)` when paste mode
    /// was unavailable: then nothing was erased or pressed, and the caller
    /// may type the text instead.
    fn paste(
        &mut self,
        text: &str,
        html: Option<&str>,
        planned: PlannedDelivery,
        before_press: impl FnOnce(&mut dyn TextInjector) -> Result<(), InjectorError>,
        restore_trigger: impl FnOnce(&mut dyn TextInjector) -> Result<(), InjectorError>,
    ) -> Result<bool, InjectorError> {
        LAST_FAILURE.store(0, Ordering::Relaxed);
        let name = self.inner.name();
        // Both callers consume the PlannedDelivery produced by
        // plan_delivery(), which already applies this immutable payload
        // validation. Keep mutable focus, cancellation, ownership, and
        // backend checks at their transaction boundaries below; repeating
        // the same text scan here adds work without strengthening them.
        let checkpoint = self.checkpoint.clone();
        let inner = &mut self.inner;
        let mut before_press = Some(before_press);
        let mut restore_trigger = Some(restore_trigger);
        let policy = planned.policy;
        let terminal = policy.terminal;
        let (selection, paste_key, modifiers) = paste_shortcut(planned);
        let delivered = (
            if html.is_some() {
                DELIVERY_CLIPBOARD_HTML
            } else {
                DELIVERY_CLIPBOARD_TEXT
            },
            match selection {
                PasteSelection::Primary => SHORTCUT_SHIFT_INSERT,
                PasteSelection::Clipboard if modifiers.shift => SHORTCUT_CTRL_SHIFT_V,
                PasteSelection::Clipboard => SHORTCUT_CTRL_V,
            },
        );
        LAST_STAGE.store(0, Ordering::Relaxed);
        let outcome = paste_text(
            text,
            html,
            policy.allow_clipboard_loss,
            selection,
            |action, dispatch_phase| {
                match action {
                    crate::clipboard::PasteAction::Prepare => {
                        // The first ownership check succeeded. Erase the trigger,
                        // then clipboard.rs confirms ownership again immediately
                        // before dispatching the paste key.
                        LAST_STAGE.store(1, Ordering::Relaxed);
                        if let Err(error) =
                            before_press.take().expect("paste preparation runs once")(
                                inner.as_mut(),
                            )
                        {
                            let (failure, category) = match error.message.as_str() {
                    wayexpand_core::InjectorError::REFUSAL_FOCUS_CHANGED => (1, "focus_changed"),
                    wayexpand_core::InjectorError::REFUSAL_FOCUS_UNCONFIRMED => {
                        (2, "focus_unconfirmed")
                    }
                    message
                        if message
                            == wayexpand_core::InjectorError::input_interrupted_message() =>
                    {
                        (3, "input_interrupted")
                    }
                    message if message.starts_with("output was cancelled") => {
                        (4, "output_cancelled")
                    }
                    message
                        if message
                            .starts_with("the EIS server is still sending device updates") =>
                    {
                        (5, "event_backlog")
                    }
                    message if message.starts_with("the EIS keyboard device is unavailable") => {
                        (6, "device_unavailable")
                    }
                    message if message.starts_with("libei server disconnected:") => {
                        (7, "disconnected")
                    }
                    message if message.starts_with("libei connection flush failed:") => {
                        (8, "flush_failed")
                    }
                    _ => (9, "other"),
                };
                            LAST_FAILURE.store(failure, Ordering::Relaxed);
                            tracing::warn!(
                                stage = "trigger_erase",
                                category,
                                "paste stopped before paste key"
                            );
                            return Err(annotate_failure(error, failure_code(failure)));
                        }
                        Ok(())
                    }
                    crate::clipboard::PasteAction::RestoreTrigger => {
                        if let Err(message) = checkpoint.check() {
                            return Err(InjectorError {
                            backend: name,
                            message: format!(
                                "clipboard ownership changed after trigger erasure; trigger restoration was refused: {message}"
                            ),
                            retryable: false,
                        });
                        }
                        restore_trigger
                            .take()
                            .expect("trigger restoration runs at most once")(
                            inner.as_mut()
                        )
                        .map_err(|error| trigger_restoration_uncertain(name, error))
                    }
                    crate::clipboard::PasteAction::Dispatch => {
                        // This checkpoint and the paste key now follow the final
                        // compositor ownership round trip directly.
                        if let Err(message) = checkpoint.check() {
                            let (failure, reason) = if message
                                == wayexpand_core::InjectorError::REFUSAL_FOCUS_CHANGED
                            {
                                (10, "focus changed")
                            } else if message
                                == wayexpand_core::InjectorError::REFUSAL_FOCUS_UNCONFIRMED
                            {
                                (11, "focus could not be confirmed")
                            } else if message
                                == wayexpand_core::InjectorError::input_interrupted_message()
                            {
                                (12, "new input interrupted output")
                            } else if message.starts_with("output was cancelled") {
                                (13, "output was cancelled")
                            } else {
                                (14, "safety checkpoint failed")
                            };
                            LAST_FAILURE.store(failure, Ordering::Relaxed);
                            tracing::warn!(
                                stage = "focus_check",
                                reason,
                                "paste stopped after trigger erase and before paste key"
                            );
                            return Err(annotate_failure(
                                InjectorError {
                                    backend: name,
                                    message,
                                    retryable: false,
                                },
                                failure_code(failure),
                            ));
                        }
                        crate::clipboard::mark_paste_dispatching(dispatch_phase);
                        if let Err(error) = inner.inject_key_with_modifiers(paste_key, modifiers) {
                            LAST_FAILURE.store(15, Ordering::Relaxed);
                            tracing::warn!(stage = "paste_key", "paste key was not accepted");
                            return Err(annotate_failure(error, failure_code(15)));
                        }
                        LAST_STAGE.store(2, Ordering::Relaxed);
                        Ok(())
                    }
                }
            },
        );
        let outcome = outcome?;
        match outcome {
            PasteOutcome::TransferObserved(timing) => {
                LAST_STAGE.store(3, Ordering::Relaxed);
                PASTED.fetch_add(1, Ordering::Relaxed);
                // Only a complete transfer counts as a delivery; a refused
                // or uncertain paste leaves the previous one reported.
                record_delivery(delivered.0, delivered.1);
                self.delivery = wayexpand_core::ReplacementDelivery::ClipboardTransferObserved;
                tracing::debug!(
                    ?timing,
                    "complete clipboard transfer observed; reader identity is unavailable"
                );
                Ok(true)
            }
            PasteOutcome::Unavailable(reason) => {
                if !allows_typing_fallback(text, terminal, policy.allow_multiline_typing) {
                    let failure = clipboard_preparation_failure_code(reason);
                    LAST_FAILURE.store(failure, Ordering::Relaxed);
                    let fallback_reason = if terminal
                        && has_terminal_control_chars(text)
                        && !policy.allow_multiline_typing
                    {
                        "synthetic Enter or Tab keys could execute or alter terminal commands"
                            .to_owned()
                    } else {
                        format!(
                            "{} characters exceed the configured {}-character keystroke limit",
                            text.chars().count(),
                            wayexpand_core::keystroke_max_chars()
                        )
                    };
                    return Err(clipboard_preparation_refusal(
                        name,
                        failure,
                        reason,
                        &fallback_reason,
                    ));
                }
                FALLBACKS.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    reason,
                    "clipboard paste unavailable; typing the replacement instead"
                );
                Ok(false)
            }
            PasteOutcome::TriggerRestored(reason) => {
                LAST_STAGE.store(6, Ordering::Relaxed);
                LAST_FAILURE.store(20, Ordering::Relaxed);
                tracing::warn!(
                    terminal,
                    "trigger was restored after clipboard ownership changed; replacement stopped"
                );
                Err(trigger_restored_refusal(name, reason))
            }
            PasteOutcome::NotRequested => {
                LAST_STAGE.store(4, Ordering::Relaxed);
                UNREAD.fetch_add(1, Ordering::Relaxed);
                LAST_FAILURE.store(23, Ordering::Relaxed);
                tracing::warn!(
                    terminal,
                    "no complete clipboard text transfer was observed after the paste shortcut"
                );
                Err(annotate_failure(InjectorError {
                backend: name,
                    message: format!(
                        "no complete clipboard transfer was observed after {}; some or all replacement text may have reached the application, so inspect it before retrying",
                        if terminal { "Ctrl+Shift+V" } else { "Ctrl+V" }
                    ),
                    retryable: false,
                }, failure_code(23)))
            }
            PasteOutcome::TransferUncertain(transfer) => {
                LAST_STAGE.store(5, Ordering::Relaxed);
                UNREAD.fetch_add(1, Ordering::Relaxed);
                LAST_FAILURE.store(24, Ordering::Relaxed);
                tracing::warn!(
                    terminal,
                    transfer = ?transfer,
                    "clipboard text transfer ended before all bytes were delivered"
                );
                Err(annotate_failure(InjectorError {
                    backend: name,
                    message: format!(
                        "clipboard transfer was incomplete ({transfer:?}); some or all replacement text may have reached the application, so inspect it before retrying"
                    ),
                    retryable: false,
                }, failure_code(24)))
            }
            PasteOutcome::TransferUnattributed => {
                LAST_STAGE.store(7, Ordering::Relaxed);
                LAST_FAILURE.store(26, Ordering::Relaxed);
                tracing::debug!(
                    terminal,
                    "clipboard text was fully read during dispatch but could not be attributed to the target"
                );
                Err(annotate_failure(InjectorError {
                    backend: name,
                    message: "clipboard data was completely read during paste dispatch, but Wayland cannot identify whether the focused application or a clipboard manager requested it; inspect the target before retrying".into(),
                    retryable: false,
                }, failure_code(26)))
            }
            PasteOutcome::ClipboardUncertain(reason) => {
                LAST_STAGE.store(6, Ordering::Relaxed);
                LAST_FAILURE.store(25, Ordering::Relaxed);
                tracing::warn!(terminal, reason, "clipboard paste transaction is uncertain");
                Err(annotate_failure(InjectorError {
                    backend: name,
                    message: format!(
                        "clipboard paste may have changed the clipboard ({reason}); inspect the clipboard and target before retrying"
                    ),
                    retryable: false,
                }, failure_code(25)))
            }
        }
    }
}

fn trigger_restored_refusal(backend: &'static str, reason: &str) -> InjectorError {
    annotate_failure(
        InjectorError {
            backend,
            message: format!(
                "{reason}; replacement stopped after restoring the original trigger; inspect the field before retrying"
            ),
            retryable: false,
        },
        failure_code(20),
    )
}

fn trigger_restoration_uncertain(backend: &'static str, error: InjectorError) -> InjectorError {
    annotate_failure(
        InjectorError {
            backend,
            message: format!(
                "clipboard recovery could not confirm that the original trigger was restored ({}); inspect the field before retrying",
                error.message
            ),
            // A failed text insertion can have emitted a prefix. Never let
            // retry machinery erase or type over that uncertain result.
            retryable: false,
        },
        failure_code(27),
    )
}

/// Build the refusal for a clipboard that could not be prepared. Nothing was
/// erased or pressed, so the message must keep
/// `REFUSAL_TERMINAL_CLIPBOARD_PREPARATION` as its prefix: the core
/// classifies the transaction as not applied only from that prefix. The
/// diagnostic code therefore follows the prefix instead of preceding it, as
/// `annotate_failure` would.
fn clipboard_preparation_refusal(
    backend: &'static str,
    failure: u8,
    reason: &str,
    fallback_reason: &str,
) -> InjectorError {
    let tag = failure_code(failure)
        .map(|code| format!(" [terminal-paste:{code}]"))
        .unwrap_or_default();
    InjectorError {
        backend,
        message: format!(
            "{}{tag} {reason}; {fallback_reason}; no replacement output was sent",
            InjectorError::REFUSAL_TERMINAL_CLIPBOARD_PREPARATION
        ),
        retryable: false,
    }
}

fn clipboard_preparation_failure_code(reason: &str) -> u8 {
    if reason.contains("sensitive") {
        17
    } else if reason.contains("too many MIME types") {
        18
    } else if reason.contains("rich or non-text data") {
        16
    } else if reason.contains("cannot be restored") {
        19
    } else if reason.contains("selection changed") || reason.contains("revalidated") {
        20
    } else {
        21
    }
}

fn has_terminal_control_chars(text: &str) -> bool {
    text.contains(['\n', '\r', '\t'])
}

/// Whether text that could not be pasted may be typed instead. GUI apps
/// type exactly what they would without paste mode (bounded by
/// `keystroke_max_chars`); terminals additionally refuse Enter and Tab unless
/// multiline typing was explicitly allowed.
/// The delivery route after the typing backend refused `text`, or the
/// refusal itself when clipboard paste cannot help.
fn route_after_refusal(
    mode: TerminalPaste,
    failure: wayexpand_core::PreflightFailure,
) -> Result<DeliveryRoute, InjectorError> {
    match failure.refusal {
        wayexpand_core::PreflightRefusal::RouteSolvable if mode != TerminalPaste::Off => {
            Ok(DeliveryRoute::ClipboardPaste)
        }
        _ => Err(failure.error),
    }
}

fn allows_typing_fallback(text: &str, terminal: bool, allow_multiline_typing: bool) -> bool {
    let control_ok = !terminal || !has_terminal_control_chars(text) || allow_multiline_typing;
    control_ok && text.chars().count() <= wayexpand_core::keystroke_max_chars()
}

impl PasteInjector {
    /// Organization policy for putting a replacement of origin `class` on
    /// the clipboard for a moment.
    fn check_clipboard_policy(
        &self,
        class: wayexpand_core::ClipboardContentClass,
    ) -> Result<(), InjectorError> {
        let policy =
            wayexpand_core::load_organization_policy().map_err(|message| InjectorError {
                backend: self.inner.name(),
                message: format!("clipboard delivery refused: {message}"),
                retryable: false,
            })?;
        if !wayexpand_core::clipboard_action_allowed(
            &policy,
            class,
            wayexpand_core::ClipboardAction::TemporaryDelivery {
                // The output transaction's focus and cancellation
                // checkpoints run immediately before erasing the trigger
                // and again before the paste key.
                verified_focus: true,
            },
        ) {
            return Err(InjectorError {
                backend: self.inner.name(),
                message: "clipboard delivery is blocked by organization policy".into(),
                retryable: false,
            });
        }
        Ok(())
    }

    /// The paste plan for a formatted snippet: in a window that is not a
    /// listed terminal it is pasted with Ctrl+V, whatever `terminal_paste`
    /// says, because typing cannot carry formatting. `None` in a listed
    /// terminal, where the plain text is delivered as usual.
    fn rich_plan(&self, text: &str) -> Result<Option<PlannedDelivery>, InjectorError> {
        let policy = focused_policy();
        Ok(
            rich_paste_policy(self.inner.name(), text, policy)?.then_some(PlannedDelivery {
                route: DeliveryRoute::ClipboardPaste,
                policy,
            }),
        )
    }

    fn refuse_terminal_control_typing(
        &self,
        text: &str,
        policy: FocusedPastePolicy,
    ) -> Result<(), InjectorError> {
        if policy.terminal
            && policy.mode == TerminalPaste::Off
            && has_terminal_control_chars(text)
            && !policy.allow_multiline_typing
        {
            LAST_FAILURE.store(22, Ordering::Relaxed);
            return Err(InjectorError {
                backend: self.inner.name(),
                message: "[terminal-paste:terminal_control_keys_refused] terminal multiline or tab-containing replacement was refused before output; enable terminal paste or explicitly allow synthetic Enter and Tab keys".into(),
                retryable: false,
            });
        }
        Ok(())
    }
}

impl TextInjector for PasteInjector {
    fn shutdown(self: Box<Self>) {
        self.inner.shutdown();
    }

    fn name(&self) -> &'static str {
        self.inner.name()
    }

    fn capabilities(&self) -> InjectorCapabilities {
        adjust_capabilities(self.inner.capabilities())
    }

    fn uses_paced_synthetic_output(&self) -> bool {
        self.inner.uses_paced_synthetic_output()
    }

    fn replace_error_may_have_applied(&self) -> bool {
        // A clipboard reader can consume a partial payload after the trigger
        // has already been erased, even if the wrapped injector itself can
        // prove its own failures were not submitted.
        true
    }

    fn status_detail(&self) -> &'static str {
        self.inner.status_detail()
    }

    fn admit(&self, erases: bool) -> Result<(), InjectorError> {
        self.inner.admit(erases)
    }

    fn preflight_text(&mut self, text: &str) -> Result<(), InjectorError> {
        self.pending_plan = Some(self.plan_delivery(text)?);
        Ok(())
    }

    fn preflight_rich(&mut self, text: &str, _html: &str) -> Result<bool, InjectorError> {
        match self.rich_plan(text)? {
            Some(planned) => {
                self.pending_plan = Some(planned);
                Ok(true)
            }
            None => {
                self.preflight_text(text)?;
                Ok(false)
            }
        }
    }

    fn replace_rich(
        &mut self,
        trigger: &str,
        text: &str,
        html: &str,
        class: wayexpand_core::ClipboardContentClass,
    ) -> Result<(), InjectorError> {
        let planned = match self.pending_plan.take() {
            Some(planned) => Some(planned),
            None => self.rich_plan(text)?,
        };
        let Some(planned) = planned.filter(|planned| {
            planned.route == DeliveryRoute::ClipboardPaste && !planned.policy.terminal
        }) else {
            // A listed terminal: the plain text, exactly as for a plain
            // snippet.
            self.pending_plan = None;
            return self.replace_classified(trigger, text, class);
        };
        if planned.policy != focused_policy() {
            return Err(InjectorError {
                backend: self.inner.name(),
                message: "terminal delivery mode changed after output preflight".into(),
                retryable: false,
            });
        }
        LAST_FAILURE.store(0, Ordering::Relaxed);
        self.delivery = wayexpand_core::ReplacementDelivery::Acknowledged;
        self.check_clipboard_policy(class)?;
        self.inner.preflight_text(trigger)?;
        if self.paste(
            text,
            Some(html),
            planned,
            |inner| inner.erase(trigger),
            |inner| inner.insert(trigger),
        )? {
            return Ok(());
        }
        // Clipboard preparation failed before any mutation, and nothing was
        // erased. Its reasons (no data control, a selection that cannot be
        // saved, ownership moving) do not depend on the HTML offered, so
        // planning the plain text afresh could only prepare the clipboard a
        // second time and fail the same way. `paste` has already checked
        // the typing limits for this text; recheck the key route right
        // before typing, as `insert` does, so it may still be refused
        // before anything is erased.
        tracing::debug!("formatted snippet could not be pasted; typing its plain text");
        self.inner.preflight_text(text)?;
        LAST_STAGE.store(8, Ordering::Relaxed);
        typed(self.inner.replace(trigger, text))
    }

    fn set_output_checkpoint(&mut self, checkpoint: OutputCheckpoint) {
        self.checkpoint = checkpoint.clone();
        self.inner.set_output_checkpoint(checkpoint);
    }

    fn reset_output_progress(&mut self) {
        // A diagnostic stage belongs to one output transaction only. Clear
        // it before preflight so a later refusal cannot inherit an older
        // paste failure from the process-wide status field.
        LAST_FAILURE.store(0, Ordering::Relaxed);
        self.pending_plan = None;
        self.delivery = wayexpand_core::ReplacementDelivery::Acknowledged;
        self.inner.reset_output_progress();
    }

    fn replacement_delivery(&self) -> wayexpand_core::ReplacementDelivery {
        self.delivery
    }

    fn output_progress(&self) -> OutputProgress {
        self.inner.output_progress()
    }

    fn erase(&mut self, trigger: &str) -> Result<(), InjectorError> {
        self.inner.erase(trigger)
    }

    fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
        LAST_FAILURE.store(0, Ordering::Relaxed);
        let planned = self.take_or_plan_delivery(text)?;
        match planned.route {
            DeliveryRoute::ClipboardPaste => {
                if self.paste(text, None, planned, |_| Ok(()), |_| Ok(()))? {
                    return Ok(());
                }
                // Clipboard setup made no mutation; recheck the key route
                // immediately before falling back to it.
                self.inner.preflight_text(text)?;
            }
            DeliveryRoute::KeySequence => {}
        }
        // The backend refreshes mutable protocol and layout state before
        // emitting the direct key sequence.
        typed(self.inner.insert(text))
    }

    fn replace(&mut self, trigger: &str, text: &str) -> Result<(), InjectorError> {
        self.replace_classified(
            trigger,
            text,
            wayexpand_core::ClipboardContentClass::default(),
        )
    }

    fn replace_classified(
        &mut self,
        trigger: &str,
        text: &str,
        class: wayexpand_core::ClipboardContentClass,
    ) -> Result<(), InjectorError> {
        LAST_FAILURE.store(0, Ordering::Relaxed);
        self.delivery = wayexpand_core::ReplacementDelivery::Acknowledged;
        let planned = self.take_or_plan_delivery(text)?;
        if planned.route == DeliveryRoute::ClipboardPaste {
            self.check_clipboard_policy(class)?;
            // If clipboard ownership changes after trigger deletion, recovery
            // uses the same key sequence to restore the trigger. Validate
            // that sequence before making the destructive edit so a layout
            // or device limitation cannot strand the user's text.
            self.inner.preflight_text(trigger)?;
            if self.paste(
                text,
                None,
                planned,
                |inner| inner.erase(trigger),
                |inner| inner.insert(trigger),
            )? {
                return Ok(());
            }
        }
        // `replace` revalidates mutable protocol and layout state before it
        // erases the trigger or emits replacement text.
        typed(self.inner.replace(trigger, text))
    }

    fn move_cursor_left(&mut self, count: usize) -> Result<(), InjectorError> {
        self.inner.move_cursor_left(count)
    }

    fn inject_key(&mut self, keycode: u32) -> Result<(), InjectorError> {
        self.inner.inject_key(keycode)
    }

    fn inject_key_with_modifiers(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
    ) -> Result<(), InjectorError> {
        self.inner.inject_key_with_modifiers(keycode, modifiers)
    }

    fn inject_key_event(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
        state: KeyEventState,
    ) -> Result<(), InjectorError> {
        self.inner.inject_key_event(keycode, modifiers, state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::PASTE_MODE_TEST_LOCK;

    struct PreflightCounter {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl TextInjector for PreflightCounter {
        fn name(&self) -> &'static str {
            "preflight-counter"
        }

        fn preflight_text(&mut self, _text: &str) -> Result<(), InjectorError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        fn erase(&mut self, _trigger: &str) -> Result<(), InjectorError> {
            Ok(())
        }

        fn insert(&mut self, _text: &str) -> Result<(), InjectorError> {
            Ok(())
        }
    }

    #[test]
    fn only_route_solvable_refusals_switch_to_clipboard_delivery() {
        use wayexpand_core::{PreflightFailure, PreflightRefusal};
        let failure = |refusal, retryable| {
            PreflightFailure::new(
                refusal,
                InjectorError {
                    backend: "test",
                    message: format!("{refusal:?}"),
                    retryable,
                },
            )
        };
        assert_eq!(
            route_after_refusal(
                TerminalPaste::Multiline,
                failure(PreflightRefusal::RouteSolvable, false)
            )
            .unwrap(),
            DeliveryRoute::ClipboardPaste
        );
        // Outside paste mode nothing is rerouted.
        assert!(route_after_refusal(
            TerminalPaste::Off,
            failure(PreflightRefusal::RouteSolvable, false)
        )
        .is_err());
        for refusal in [PreflightRefusal::ModifierHeld, PreflightRefusal::Refuse] {
            let error =
                route_after_refusal(TerminalPaste::Multiline, failure(refusal, false)).unwrap_err();
            assert!(!error.retryable, "{refusal:?} must be refused");
        }
        // A lost connection stays retryable so the daemon reconnects.
        let error = route_after_refusal(
            TerminalPaste::Multiline,
            failure(PreflightRefusal::Disconnected, true),
        )
        .unwrap_err();
        assert!(error.retryable);
    }

    #[test]
    fn planned_delivery_consumes_cached_route_without_repeating_preflight() {
        let _guard = PASTE_MODE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let injector = PreflightCounter {
            calls: calls.clone(),
        };
        let mut paste = PasteInjector {
            inner: Box::new(injector),
            checkpoint: OutputCheckpoint::default(),
            delivery: wayexpand_core::ReplacementDelivery::Acknowledged,
            pending_plan: None,
        };
        set_active_mode(TerminalPaste::Off, false, false, false);

        paste.preflight_text("short text").unwrap();
        assert_eq!(
            paste.take_or_plan_delivery("short text").unwrap(),
            PlannedDelivery {
                route: DeliveryRoute::KeySequence,
                policy: FocusedPastePolicy {
                    mode: TerminalPaste::Off,
                    terminal: false,
                    allow_clipboard_loss: false,
                    allow_multiline_typing: false,
                    primary: false,
                    known_app: true,
                },
            }
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(paste.pending_plan.is_none());
    }

    #[test]
    fn an_unavailable_rich_paste_never_erases_what_it_cannot_type() {
        let _guard = PASTE_MODE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        /// Records erasures; refuses text containing '¤' in preflight, and
        /// fails `insert` with `insert_error` when set.
        struct Scripted {
            erased: std::sync::Arc<std::sync::atomic::AtomicUsize>,
            insert_error: Option<(&'static str, bool)>,
        }
        impl TextInjector for Scripted {
            fn name(&self) -> &'static str {
                "scripted"
            }
            fn preflight_text(&mut self, text: &str) -> Result<(), InjectorError> {
                if text.contains('¤') {
                    return Err(InjectorError {
                        backend: "scripted",
                        message: "the active layout cannot type this character".into(),
                        retryable: false,
                    });
                }
                Ok(())
            }
            fn erase(&mut self, _trigger: &str) -> Result<(), InjectorError> {
                self.erased.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            fn insert(&mut self, _text: &str) -> Result<(), InjectorError> {
                match self.insert_error {
                    Some((message, retryable)) => Err(InjectorError {
                        backend: "scripted",
                        message: message.into(),
                        retryable,
                    }),
                    None => Ok(()),
                }
            }
        }
        let run = |text: &str, insert_error| {
            let erased = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let mut paste = PasteInjector {
                inner: Box::new(Scripted {
                    erased: erased.clone(),
                    insert_error,
                }),
                checkpoint: OutputCheckpoint::default(),
                delivery: wayexpand_core::ReplacementDelivery::Acknowledged,
                pending_plan: None,
            };
            set_active_mode(TerminalPaste::Off, false, false, false);
            crate::clipboard::UNAVAILABLE_PASTES_FOR_TEST.with(|cell| cell.set(Some(0)));
            let result = paste.replace_rich(
                ";br",
                text,
                "<b>x</b>",
                wayexpand_core::ClipboardContentClass::default(),
            );
            crate::clipboard::UNAVAILABLE_PASTES_FOR_TEST.with(|cell| cell.set(None));
            (result, erased.load(Ordering::Relaxed))
        };
        // Short ASCII: typed.
        let (result, erased) = run("Thanks!", None);
        assert!(result.is_ok());
        assert_eq!(erased, 1);
        // Longer than the typing limit, or a character the layout cannot
        // type: refused, and the trigger is left in place.
        for text in ["Best regards, Sam", "Grüße ¤"] {
            let (result, erased) = run(text, None);
            assert!(result.is_err(), "{text}");
            assert_eq!(erased, 0, "{text}");
        }
        // A focus change or a disconnect while typing is reported as it
        // happened: not retryable for focus, retryable for the connection.
        let focus = wayexpand_core::InjectorError::REFUSAL_FOCUS_CHANGED;
        let (result, _) = run("Thanks!", Some((focus, false)));
        let error = result.unwrap_err();
        assert_eq!(error.message, focus);
        assert!(!error.retryable);
        let (result, _) = run("Thanks!", Some(("libei server disconnected: EOF", true)));
        assert!(result.unwrap_err().retryable);
    }

    #[test]
    fn status_reports_formatted_delivery_apart_from_terminal_paste() {
        let _guard = PASTE_MODE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // An identified ordinary app with terminal paste off: the terminal
        // shortcut is none, but a formatted snippet is pasted with Ctrl+V
        // on a route that can paste, and typed as plain text elsewhere.
        set_active_mode(TerminalPaste::Off, false, false, false);
        assert_eq!(active_shortcut(), "none");
        assert_eq!(formatted_paste_shortcut("libei"), "ctrl_v");
        assert_eq!(formatted_paste_shortcut("uinput"), "ctrl_v");
        assert_eq!(formatted_paste_shortcut("wlroots"), "none");
        assert_eq!(formatted_paste_shortcut("input-method-v2"), "none");
        // Listed terminals and unidentified windows get plain text.
        set_active_mode(TerminalPaste::Off, true, false, false);
        assert_eq!(formatted_paste_shortcut("libei"), "none");
        publish_mode(TerminalPaste::Off, false, false, false, false, false);
        assert_eq!(formatted_paste_shortcut("libei"), "none");

        // The last delivery is recorded by the paste wrapper only.
        record_delivery(DELIVERY_CLIPBOARD_HTML, SHORTCUT_CTRL_V);
        assert_eq!(last_delivery("libei"), ("clipboard_html", "ctrl_v"));
        assert_eq!(last_delivery("wlroots"), ("not_tracked", "none"));
        let mut paste = PasteInjector {
            inner: Box::new(PreflightCounter {
                calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            }),
            checkpoint: OutputCheckpoint::default(),
            delivery: wayexpand_core::ReplacementDelivery::Acknowledged,
            pending_plan: None,
        };
        set_active_mode(TerminalPaste::Off, false, false, false);
        paste.replace(";hi", "Hello").unwrap();
        assert_eq!(last_delivery("uinput"), ("key_sequence", "none"));

        // A replacement the backend refuses (here, focus changed) is not a
        // delivery: the previous one stays reported.
        struct Refusing;
        impl TextInjector for Refusing {
            fn name(&self) -> &'static str {
                "refusing"
            }
            fn erase(&mut self, _trigger: &str) -> Result<(), InjectorError> {
                Ok(())
            }
            fn insert(&mut self, _text: &str) -> Result<(), InjectorError> {
                Err(InjectorError {
                    backend: "refusing",
                    message: wayexpand_core::InjectorError::REFUSAL_FOCUS_CHANGED.into(),
                    retryable: false,
                })
            }
        }
        record_delivery(DELIVERY_CLIPBOARD_HTML, SHORTCUT_CTRL_V);
        paste.inner = Box::new(Refusing);
        assert!(paste.replace(";hi", "Hello").is_err());
        assert!(paste.insert("Hello").is_err());
        assert_eq!(last_delivery("uinput"), ("clipboard_html", "ctrl_v"));
    }

    #[test]
    fn an_unavailable_rich_paste_types_its_text_without_preparing_the_clipboard_again() {
        let _guard = PASTE_MODE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut paste = PasteInjector {
            inner: Box::new(PreflightCounter {
                calls: calls.clone(),
            }),
            checkpoint: OutputCheckpoint::default(),
            delivery: wayexpand_core::ReplacementDelivery::Acknowledged,
            pending_plan: None,
        };
        // An app in raw_capture_apps with terminal_paste = "always" (see
        // focused_mode): the plain planner would choose the clipboard too.
        publish_mode(TerminalPaste::Always, false, false, false, false, true);
        crate::clipboard::UNAVAILABLE_PASTES_FOR_TEST.with(|cell| cell.set(Some(0)));
        let result = paste.replace_rich(
            ";br",
            "Thanks!",
            "<b>Thanks!</b>",
            wayexpand_core::ClipboardContentClass::default(),
        );
        let attempts =
            crate::clipboard::UNAVAILABLE_PASTES_FOR_TEST.with(|cell| cell.replace(None));
        result.unwrap();
        assert_eq!(attempts, Some(1), "one failed preparation, not two");
        // A short text within the typing limit: the trigger, then the
        // text, were checked on the key route.
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(LAST_STAGE.load(Ordering::Relaxed), 8);
        set_active_mode(TerminalPaste::Off, false, false, false);
    }

    #[test]
    fn formatted_snippets_are_pasted_with_ctrl_v_outside_listed_terminals() {
        let _guard = PASTE_MODE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut paste = PasteInjector {
            inner: Box::new(PreflightCounter {
                calls: calls.clone(),
            }),
            checkpoint: OutputCheckpoint::default(),
            delivery: wayexpand_core::ReplacementDelivery::Acknowledged,
            pending_plan: None,
        };
        // An ordinary app with terminal paste off: still pasted, with
        // Ctrl+V, and the typing route is not consulted.
        set_active_mode(TerminalPaste::Off, false, false, false);
        assert!(paste
            .preflight_rich("Best regards", "<b>Best</b> regards")
            .unwrap());
        let planned = paste.pending_plan.unwrap();
        assert_eq!(planned.route, DeliveryRoute::ClipboardPaste);
        let modifiers = paste_shortcut_modifiers(planned);
        assert!(modifiers.ctrl && !modifiers.shift);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        // A listed terminal gets the plain text the usual way.
        paste.pending_plan = None;
        set_active_mode(TerminalPaste::Off, true, false, false);
        assert!(!paste
            .preflight_rich("Best regards", "<b>Best</b> regards")
            .unwrap());
        assert_eq!(
            paste.pending_plan.map(|planned| planned.route),
            Some(DeliveryRoute::KeySequence)
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        // A window whose application is unknown (perhaps an unlisted
        // terminal) is not assumed to paste on Ctrl+V: plain text.
        paste.pending_plan = None;
        publish_mode(TerminalPaste::Off, false, false, false, false, false);
        assert!(!paste
            .preflight_rich("Best regards", "<b>Best</b> regards")
            .unwrap());
        assert_eq!(
            paste.pending_plan.map(|planned| planned.route),
            Some(DeliveryRoute::KeySequence)
        );
        assert!(!rich_paste_planned("test", "Best regards").unwrap());
        // Control characters are refused before anything else.
        assert!(paste.preflight_rich("a\u{1b}[2J", "<b>a</b>").is_err());
        set_active_mode(TerminalPaste::Off, false, false, false);
    }

    #[test]
    fn focus_policy_change_after_preflight_refuses_cached_output() {
        let _guard = PASTE_MODE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let injector = PreflightCounter {
            calls: calls.clone(),
        };
        let mut paste = PasteInjector {
            inner: Box::new(injector),
            checkpoint: OutputCheckpoint::default(),
            delivery: wayexpand_core::ReplacementDelivery::Acknowledged,
            pending_plan: None,
        };
        set_active_mode(TerminalPaste::Multiline, true, false, false);
        paste.preflight_text("first line\nsecond line").unwrap();

        // A focus update changes terminal classification and fallback policy
        // together. The output worker must reject the stale plan rather than
        // combining the old paste route with the new destination's policy.
        set_active_mode(TerminalPaste::Off, false, false, false);
        let error = paste
            .take_or_plan_delivery("first line\nsecond line")
            .unwrap_err();
        assert!(error
            .message
            .contains("mode changed after output preflight"));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn primary_selection_paste_uses_shift_insert_only_in_listed_terminals() {
        let plan = |terminal, primary| PlannedDelivery {
            route: DeliveryRoute::ClipboardPaste,
            policy: FocusedPastePolicy {
                mode: TerminalPaste::Always,
                terminal,
                allow_clipboard_loss: false,
                allow_multiline_typing: false,
                primary,
                known_app: true,
            },
        };
        let (selection, key, modifiers) = paste_shortcut(plan(true, true));
        assert_eq!(selection, PasteSelection::Primary);
        assert_eq!(key, KEY_INSERT);
        assert!(modifiers.shift && !modifiers.ctrl && !modifiers.alt);
        // The default stays the clipboard and Ctrl+Shift+V.
        assert_eq!(
            paste_shortcut(plan(true, false)),
            (PasteSelection::Clipboard, KEY_V, PASTE_MODIFIERS)
        );
        // A GUI app never gets the primary selection, even if a stale
        // policy said so.
        let (selection, key, modifiers) = paste_shortcut(plan(false, true));
        assert_eq!((selection, key), (PasteSelection::Clipboard, KEY_V));
        assert!(modifiers.ctrl && !modifiers.shift);
        // Publishing never records primary for a window that is not a
        // listed terminal.
        let _guard = PASTE_MODE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        publish_mode(TerminalPaste::Always, false, false, false, true, true);
        assert!(!focused_policy().primary);
        assert_eq!(active_shortcut(), "ctrl_v");
        publish_mode(TerminalPaste::Always, true, false, false, true, true);
        assert!(focused_policy().primary);
        assert_eq!(active_shortcut(), "shift_insert");
        publish_mode(TerminalPaste::Always, true, false, false, false, true);
        assert_eq!(active_shortcut(), "ctrl_shift_v");
        publish_mode(TerminalPaste::Off, true, false, false, true, true);
        assert_eq!(active_shortcut(), "none");
        publish_mode(TerminalPaste::Off, false, false, false, false, true);
    }

    #[test]
    fn paste_shortcut_modifiers_come_from_the_planned_destination() {
        let _guard = PASTE_MODE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let terminal_plan = PlannedDelivery {
            route: DeliveryRoute::ClipboardPaste,
            policy: FocusedPastePolicy {
                mode: TerminalPaste::Multiline,
                terminal: true,
                allow_clipboard_loss: false,
                allow_multiline_typing: false,
                primary: false,
                known_app: true,
            },
        };
        let gui_plan = PlannedDelivery {
            route: DeliveryRoute::ClipboardPaste,
            policy: FocusedPastePolicy {
                mode: TerminalPaste::Multiline,
                terminal: false,
                allow_clipboard_loss: false,
                allow_multiline_typing: false,
                primary: false,
                known_app: true,
            },
        };
        // Simulate a status publication after route planning. The actual key
        // chord remains bound to the transaction's checked destination.
        set_active_mode(TerminalPaste::Off, false, false, false);
        let terminal = paste_shortcut_modifiers(terminal_plan);
        assert!(terminal.ctrl);
        assert!(terminal.shift);

        let gui = paste_shortcut_modifiers(gui_plan);
        assert!(gui.ctrl);
        assert!(!gui.shift);
    }

    #[test]
    fn modes_round_trip_and_unfocused_terminals_never_paste() {
        let _guard = PASTE_MODE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for mode in [
            TerminalPaste::Off,
            TerminalPaste::Multiline,
            TerminalPaste::Always,
        ] {
            assert_eq!(decode(encode(mode)), mode);
        }
        for mode in [
            TerminalPaste::Off,
            TerminalPaste::Multiline,
            TerminalPaste::Always,
        ] {
            for terminal in [false, true] {
                for allow_clipboard_loss in [false, true] {
                    for allow_multiline_typing in [false, true] {
                        let policy = FocusedPastePolicy {
                            mode,
                            terminal,
                            allow_clipboard_loss,
                            allow_multiline_typing,
                            primary: terminal,
                            known_app: !terminal,
                        };
                        assert_eq!(decode_policy(encode_policy(policy)), policy);
                    }
                }
            }
        }
        set_active_mode(TerminalPaste::Always, false, false, false);
        assert_eq!(active_mode(), TerminalPaste::Off);
        assert_eq!(active_destination(), "none");
        set_active_mode(TerminalPaste::Multiline, true, false, false);
        assert_eq!(active_mode(), TerminalPaste::Multiline);
        assert_eq!(active_destination(), "listed_terminal");
        publish_mode(TerminalPaste::Multiline, false, false, false, false, true);
        assert_eq!(active_destination(), "scoped_application");
        let adjusted = adjust_capabilities(InjectorCapabilities {
            max_text_chars: 8,
            full_unicode: false,
            ..InjectorCapabilities::default()
        });
        assert_eq!(adjusted.max_text_chars, 0);
        assert!(adjusted.full_unicode);
        set_active_mode(TerminalPaste::Off, true, false, false);
        let unchanged = adjust_capabilities(InjectorCapabilities {
            max_text_chars: 8,
            ..InjectorCapabilities::default()
        });
        assert_eq!(unchanged.max_text_chars, 8);
    }

    #[test]
    fn multiline_text_never_falls_back_to_individual_keystrokes() {
        let _guard = PASTE_MODE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set_active_mode(TerminalPaste::Off, true, false, false);
        assert!(!allows_typing_fallback("a\nb", true, false));
        assert!(!allows_typing_fallback("a\rb", true, false));
        assert!(!allows_typing_fallback("a\tb", true, false));
        assert!(allows_typing_fallback("a\nb", true, true));
        set_active_mode(TerminalPaste::Off, false, false, false);
        assert!(allows_typing_fallback("a\nb", false, false));
        assert!(allows_typing_fallback("short", false, false));
    }

    #[test]
    fn raw_capture_gui_apps_preserve_configured_paste_policy() {
        use TerminalPaste::{Always, Multiline, Off};
        // Listed terminals keep the configured mode and the terminal shortcut.
        assert_eq!(focused_mode(Multiline, true, true), (Multiline, false));
        assert_eq!(focused_mode(Off, true, true), (Off, false));
        // Browser/editor fallbacks use Ctrl+V for the configured cases, but
        // do not turn multiline-only mode into paste-everything.
        assert_eq!(focused_mode(Multiline, false, true), (Multiline, true));
        assert!(!Multiline.pastes("hello", wayexpand_core::keystroke_max_chars()));
        assert!(Multiline.pastes("first\nsecond", wayexpand_core::keystroke_max_chars()));
        assert!(Multiline.pastes(
            &"x".repeat(wayexpand_core::keystroke_max_chars() + 1),
            wayexpand_core::keystroke_max_chars()
        ));
        assert_eq!(focused_mode(Always, false, true), (Always, true));
        // Paste disabled, or an app outside the evdev scope, types.
        assert_eq!(focused_mode(Off, false, true), (Off, false));
        assert_eq!(focused_mode(Always, false, false), (Off, false));
    }

    #[test]
    fn gui_typing_fallback_respects_the_character_limit_but_not_terminal_key_rules() {
        let _guard = PASTE_MODE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        publish_mode(TerminalPaste::Always, false, false, false, false, true);
        let limit = wayexpand_core::keystroke_max_chars();
        assert!(allows_typing_fallback(&"x".repeat(limit), false, false));
        assert!(!allows_typing_fallback(
            &"x".repeat(limit + 1),
            false,
            false
        ));
        assert!(allows_typing_fallback("a\tb", false, false));
        publish_mode(TerminalPaste::Off, false, false, false, false, true);
    }

    #[test]
    fn terminal_keystroke_fallback_respects_the_configured_character_limit() {
        let _guard = PASTE_MODE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set_active_mode(TerminalPaste::Multiline, true, false, false);
        let limit = wayexpand_core::keystroke_max_chars();
        assert!(allows_typing_fallback(&"x".repeat(limit), true, false));
        assert!(!allows_typing_fallback(&"x".repeat(limit + 1), true, false));
        assert!(!allows_typing_fallback(&"x".repeat(limit + 1), true, true));
    }

    #[test]
    fn clipboard_preparation_refusal_is_classified_as_pre_output() {
        let error = InjectorError {
            backend: "test",
            message: format!(
                "{} the clipboard contains rich or non-text data",
                InjectorError::REFUSAL_TERMINAL_CLIPBOARD_PREPARATION
            ),
            retryable: false,
        };

        assert!(error.is_pre_output_refusal());
    }

    #[test]
    fn tagged_clipboard_preparation_refusal_is_not_applied_and_keeps_its_code() {
        for (reason, code) in [
            (
                "the clipboard contains sensitive data whose privacy metadata cannot be preserved",
                "clipboard_sensitive_metadata",
            ),
            (
                "the clipboard's current selection is marked sensitive",
                "clipboard_sensitive_metadata",
            ),
            (
                "the clipboard contains rich or non-text data that temporary paste cannot preserve",
                "clipboard_rich_content",
            ),
        ] {
            let error = clipboard_preparation_refusal(
                "test",
                clipboard_preparation_failure_code(reason),
                reason,
                "fallback",
            );
            assert!(error.is_pre_output_refusal(), "{}", error.message);
            assert_eq!(
                crate::failure_trace::terminal_paste_failure(&error),
                Some(code)
            );
        }
    }

    #[test]
    fn restored_trigger_stops_without_a_direct_output_retry() {
        let error =
            trigger_restored_refusal("test", "clipboard selection changed after trigger erasure");
        assert!(!error.retryable);
        assert!(!error.is_pre_output_refusal());
        assert!(error.message.contains("restoring the original trigger"));
        assert_eq!(
            crate::failure_trace::terminal_paste_failure(&error),
            Some("clipboard_selection_changed")
        );
    }

    #[test]
    fn failed_trigger_restoration_is_uncertain_and_never_retryable() {
        let error = trigger_restoration_uncertain(
            "test",
            InjectorError {
                backend: "test",
                message: "keymap changed after partial output".into(),
                retryable: true,
            },
        );
        assert!(!error.retryable);
        assert!(error.message.contains("could not confirm"));
        assert_eq!(
            crate::failure_trace::terminal_paste_failure(&error),
            Some("trigger_restoration_uncertain")
        );
    }

    #[test]
    fn leading_paste_tags_stay_uncertain_but_still_report_their_code() {
        let error = annotate_failure(
            InjectorError {
                backend: "test",
                message: InjectorError::REFUSAL_FOCUS_CHANGED.into(),
                retryable: false,
            },
            failure_code(10),
        );
        // A focus refusal after the trigger erase must not read as no-effect.
        assert!(!error.is_pre_output_refusal());
        assert_eq!(
            crate::failure_trace::terminal_paste_failure(&error),
            Some("focus_changed")
        );
    }

    #[test]
    fn every_reported_paste_failure_has_a_status_name() {
        for (code, expected) in [
            (23, "clipboard_transfer_unobserved"),
            (24, "clipboard_transfer_incomplete"),
            (25, "clipboard_ownership_uncertain"),
            (26, "clipboard_transfer_unattributed"),
        ] {
            assert_eq!(failure_code(code), Some(expected));
            let error = annotate_failure(
                InjectorError {
                    backend: "test",
                    message: "uncertain output".into(),
                    retryable: false,
                },
                failure_code(code),
            );
            assert_eq!(
                crate::failure_trace::terminal_paste_failure(&error),
                Some(expected)
            );
        }
        assert_eq!(failure_code(0), None);
    }

    #[test]
    fn paste_status_names_separate_delivery_from_destination_insertion() {
        assert_eq!(paste_stage(8), "key_sequence_selected");
        assert_eq!(paste_stage(1), "clipboard_published");
        assert_eq!(paste_stage(2), "paste_shortcut_dispatched");
        assert_eq!(paste_stage(3), "clipboard_transfer_observed");
        assert_eq!(paste_stage(4), "clipboard_transfer_unobserved");
        assert_eq!(paste_stage(5), "clipboard_transfer_incomplete");
        assert_eq!(paste_stage(6), "clipboard_ownership_uncertain");
        assert_eq!(paste_stage(7), "clipboard_transfer_unattributed");
        assert_eq!(paste_stage(0), "idle");
    }

    #[test]
    fn observed_clipboard_transfer_is_acknowledged_and_non_retryable() {
        let outcome = wayexpand_core::TransactionOutcome::ClipboardTransferObserved;
        assert!(outcome.is_output_acknowledged());
        assert!(!outcome.is_safe_to_retry());
        assert!(outcome
            .to_string()
            .contains("consuming application unverified"));
    }
}
