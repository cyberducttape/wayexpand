//! Protocol-neutral IBus engine adapter.
//!
//! IBus owns the key event loop and asks an engine whether each key was
//! handled.  This adapter deliberately contains no D-Bus code: a small host
//! (the native IBus service or a test harness) translates [`IbusAction`]s to
//! IBus signals. Keeping that boundary explicit makes the expansion behavior
//! testable and prevents D-Bus threading details from entering the matcher.

#[cfg(test)]
use std::{thread, time::Duration};

use std::{
    sync::{Arc, OnceLock},
    time::Instant,
};
use tracing::warn;
use wayexpand_core::limits::{
    MAX_IBUS_CONTEXT_COMMAND_CACHE_BYTES, MAX_IBUS_PROCESS_COMMAND_CACHE_BYTES,
};
use wayexpand_core::{
    CommandCacheBudget, CompletionNotifier, Config, ExpansionEngine, ExpansionResult,
    InjectorCapabilities, InputEvent, InputSourceCapabilities, OrganizationPolicy,
    PendingExpansionDispatch, ReplacementAdmission, ReplacementGuarantee, ValidatedConfig,
    WindowContext, MAX_WINDOW_INSTANCE_ID_BYTES,
};

// IBus' public C API defines IBUS_RELEASE_MASK as (1 << 30). The ibus-rs
// crate is not used because it adds a mandatory libdbus system dependency.
const IBUS_RELEASE_MASK: u32 = 1 << 30;

/// Organization-policy identity of this backend. IBus is governed separately
/// from the native input-method-v2 route: their surrounding-text, sensitive-
/// field, and replacement guarantees differ, so `allowed_backends` must name
/// `ibus` explicitly to permit it.
pub const IBUS_BACKEND_NAME: &str = "ibus";
const IBUS_CONTEXT_ID_PREFIX: &str = "ibus-context:";
static IBUS_COMMAND_CACHE_BUDGET: OnceLock<Arc<CommandCacheBudget>> = OnceLock::new();
static EVDEV_HEALTH_EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
// Periodic status sampling is not an atomic ownership handoff. Keep IBus as
// the sole matcher until both processes acknowledge one session/focus/config
// generation; setup likewise refuses to enable the complementary route.
const EVDEV_FALLBACK_HANDOFF_ENABLED: bool = false;

pub(crate) struct EvdevFallbackReadiness {
    last_healthy_millis: std::sync::atomic::AtomicU64,
    last_config_generation: std::sync::atomic::AtomicU64,
    config_generation: Arc<std::sync::atomic::AtomicU64>,
}

impl EvdevFallbackReadiness {
    pub(crate) fn new(config_generation: Arc<std::sync::atomic::AtomicU64>) -> Self {
        Self {
            last_healthy_millis: std::sync::atomic::AtomicU64::new(0),
            last_config_generation: std::sync::atomic::AtomicU64::new(0),
            config_generation,
        }
    }

    pub(crate) fn update(&self, healthy: bool, generation: u64) {
        use std::sync::atomic::Ordering;
        let timestamp = if healthy {
            EVDEV_HEALTH_EPOCH
                .get_or_init(std::time::Instant::now)
                .elapsed()
                .as_millis()
                .min((u64::MAX - 1) as u128) as u64
                + 1
        } else {
            0
        };
        self.last_config_generation
            .store(generation, Ordering::Relaxed);
        self.last_healthy_millis.store(timestamp, Ordering::Release);
    }

    fn is_fresh(&self) -> bool {
        use std::sync::atomic::Ordering;
        let timestamp = self.last_healthy_millis.load(Ordering::Acquire);
        let generation = self
            .last_config_generation
            .load(std::sync::atomic::Ordering::Relaxed);
        let now = EVDEV_HEALTH_EPOCH
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis()
            .min(u64::MAX as u128) as u64;
        timestamp != 0
            && generation == self.config_generation.load(Ordering::Acquire)
            && now.saturating_sub(timestamp) <= 1_500
    }

    #[cfg(test)]
    fn is_fresh_at(&self, now_millis: u64) -> bool {
        let timestamp = self
            .last_healthy_millis
            .load(std::sync::atomic::Ordering::Acquire);
        timestamp != 0
            && self
                .last_config_generation
                .load(std::sync::atomic::Ordering::Relaxed)
                == self
                    .config_generation
                    .load(std::sync::atomic::Ordering::Acquire)
            && now_millis.saturating_sub(timestamp) <= 1_500
    }
}

fn ibus_command_cache_budget() -> Arc<CommandCacheBudget> {
    Arc::clone(IBUS_COMMAND_CACHE_BUDGET.get_or_init(|| {
        Arc::new(CommandCacheBudget::new(
            MAX_IBUS_PROCESS_COMMAND_CACHE_BYTES,
        ))
    }))
}

fn configure_ibus_command_cache(engine: &mut ExpansionEngine) {
    engine.set_command_cache_budget(
        ibus_command_cache_budget(),
        MAX_IBUS_CONTEXT_COMMAND_CACHE_BYTES,
    );
}

#[cfg(test)]
pub(crate) static FORM_HELPER_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// `IBUS_CAP_SURROUNDING_TEXT`: the client can report surrounding text and
/// honour `DeleteSurroundingText`.
pub const IBUS_CAP_SURROUNDING_TEXT: u32 = 1 << 5;

// IBusInputPurpose / IBusInputHints values from ibustypes.h.
const IBUS_INPUT_PURPOSE_PASSWORD: u32 = 8;
const IBUS_INPUT_PURPOSE_PIN: u32 = 9;
const IBUS_INPUT_HINT_PRIVATE: u32 = 1 << 11;
const IBUS_INPUT_HINT_HIDDEN_TEXT: u32 = 1 << 12;

mod availability;
#[cfg(test)]
use availability::component_file_present_in;
pub use availability::{
    engine_available, engine_installed, global_engine_selected, readiness, IbusReadiness,
};
pub mod chain;
pub mod gnome_input_sources;
pub mod pause;
mod profiles;
pub mod restart;
pub mod telemetry;
pub use telemetry::{
    FieldDiagnosis, IbusFieldVerdict, IbusRefusal, IbusTelemetry, TerminalFieldState,
};
mod text;
use text::{keysym_to_char, replacement_actions, SurroundingText};
use zeroize::Zeroize;
mod policy;

/// Whether an IBus content type must disable capture. Password and PIN
/// purposes and the private and hidden-text hints disable capture. IBus
/// specifies that unknown purpose values are free-form, so future values are
/// not treated as sensitive by default.
pub fn content_type_is_sensitive(purpose: u32, hints: u32) -> bool {
    matches!(
        purpose,
        IBUS_INPUT_PURPOSE_PASSWORD | IBUS_INPUT_PURPOSE_PIN
    ) || hints & (IBUS_INPUT_HINT_PRIVATE | IBUS_INPUT_HINT_HIDDEN_TEXT) != 0
}

/// Output guarantees of the IBus route. Delete and commit are two separate
/// D-Bus signals with an observable failure boundary between them, so the
/// replacement is not atomic.
pub fn injector_capabilities() -> InjectorCapabilities {
    InjectorCapabilities {
        clipboard_assisted_replace: false,
        insertion_mode: "ibus commit-text",
        max_text_chars: 0,
        expected_throughput_chars_per_sec: None,
        atomic_replace: false,
        // The engine refuses unless IBus surrounding text confirms the
        // trigger before the cursor.
        replacement_guarantee: wayexpand_core::ReplacementGuarantee::VerifiedSurroundingText,
        full_unicode: true,
        layout_checked_text: false,
        cursor_reposition: false,
        key_passthrough: true,
        checkpoints_show_progress: false,
    }
}

/// Capture guarantees of the IBus route. Sensitive-field focus is reported
/// through IBus content types and fails closed until one is received.
pub fn source_capabilities() -> InputSourceCapabilities {
    InputSourceCapabilities {
        sensitive_focus: true,
        exclusive_capture: true,
        reliable_key_state: false,
        key_passthrough: true,
        composition_aware: false,
        local_compose_aware: false,
        layout_aware: true,
    }
}

mod service;

pub use service::{run_service, IbusServiceError};

/// Output operations an IBus host must emit on the engine's behalf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IbusAction {
    /// Delete `nchars` Unicode scalar values before the insertion cursor.
    DeleteSurroundingText { nchars: u32 },
    /// Commit text at the application cursor.
    CommitText(wayexpand_core::SensitiveText),
    /// Show `text` as preedit at the cursor, in commit mode (a client that
    /// resets or loses focus commits it). Empty text hides the preedit.
    /// Used only by terminal preedit, which holds a possible trigger here
    /// instead of sending it to a terminal it cannot delete from.
    UpdatePreedit(wayexpand_core::SensitiveText),
}

/// IBus `IBUS_INPUT_PURPOSE_TERMINAL`.
pub const IBUS_INPUT_PURPOSE_TERMINAL: u32 = 10;

/// Result of processing one IBus key press.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IbusKeyResult {
    /// Whether the engine consumed the key. If false, the IBus host must let
    /// the client process the original key event.
    pub handled: bool,
    pub actions: Vec<IbusAction>,
}

/// Core-backed IBus engine state.
pub struct IbusEngineAdapter {
    engine: ExpansionEngine,
    enabled: bool,
    output_retired: bool,
    policy: OrganizationPolicy,
    client_capabilities: u32,
    surrounding: Option<SurroundingText>,
    /// The `(purpose, hints)` IBus last set on this engine object, if any.
    /// ibus-daemon caches the same value per engine proxy and only sets the
    /// property again when a focused context's type differs, so this is the
    /// content type of a refocused field until a new one arrives.
    content_type: Option<(u32, u32)>,
    /// Content-free activity recorder shared by the engine process.
    telemetry: Option<Arc<IbusTelemetry>>,
    /// The telemetry record of the field this engine currently serves.
    field: Option<u64>,
    /// The client reported non-empty text at least once for this field.
    field_text_seen: bool,
    /// Set when safe-mode policy requires guarantees this route lacks
    /// (for example `require_atomic_replace`). Expansion is then disabled.
    capability_block: Option<String>,
    pending_output: Option<ExpansionResult>,
    /// A key's output signals are being emitted outside the adapter lock.
    /// Completed commands wait until they finish so two edits never
    /// interleave on the bus.
    key_output_in_flight: bool,
    last_expansion_outcome: Option<IbusExpansionOutcome>,
    last_replacement_state: Option<IbusReplacementState>,
    /// GNOME window identity observed when this IBus input context received
    /// focus. App filters are enabled only while the authenticated Shell
    /// tracker continues to report that same focused window.
    gnome_focus_binding: Option<String>,
    ibus_context_identity: Option<String>,
    evdev_fallback_ready: Option<Arc<EvdevFallbackReadiness>>,
    /// Terminal preedit: typed text that could still become a trigger,
    /// shown as preedit and not yet sent to the terminal.
    held: String,
    /// Set while processing a key when terminal preedit already decided
    /// what happens to `held`.
    held_settled: bool,
    /// The client reported a noncollapsed selection when the text now held
    /// started (or while it is held): an ordinary field then never gets a
    /// replacement for it (WX-1230E-05). The surrounding model itself does
    /// not survive the preedit updates, so this is remembered here.
    held_over_selection: bool,
    /// The client reported its text since the last key press other than a
    /// modifier: only then is its selection current. Typing replaces or
    /// collapses a selection, and the clients the contextless preedit mode
    /// serves often stop reporting, so a selection reported once must not
    /// keep blocking every later trigger.
    selection_current: bool,
    /// The client's last report showed a noncollapsed selection. Kept apart
    /// from the surrounding model, which preedit updates do not preserve.
    reported_selection: bool,
    /// The validated library this context's matcher was built from, when
    /// the service supplied one; identity decides whether a profile choice
    /// needs a rebuild.
    served: Option<Arc<ValidatedConfig>>,
    /// The application profile this context serves; `None` is the primary
    /// library.
    active_profile: Option<String>,
    /// Generation of the profile libraries this adapter last applied.
    pub(crate) profile_generation: u64,
    /// The primary library (with the installation's safety settings) in
    /// effect when this adapter last applied its profile; a newer one makes
    /// the adapter stale at output admission (WX-1230B-01).
    pub(crate) profile_primary: Option<Arc<ValidatedConfig>>,
    /// The user's expansion pause (WX-1229D-01), separate from
    /// `profile_pause`.
    user_paused: bool,
    /// The shared pause change count this context last applied.
    user_pause_epoch: u64,
    /// A pause change happened: commit held preedit before the next key.
    release_held_before_next_key: bool,
    /// Matching is paused because the focused application's library cannot
    /// be chosen or loaded (WX-1229-02).
    profile_pause: Option<ProfilePause>,
}

/// The library an input context must serve for its focused application,
/// as decided by the service.
#[derive(Clone)]
pub(crate) enum ProfileChoice {
    /// Serve this library; `profile` is `None` for the primary library.
    Library {
        profile: Option<String>,
        validated: Arc<ValidatedConfig>,
    },
    /// Pause matching: no library may be served.
    Pause(ProfilePause),
}

/// Why application-profile selection paused an input context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfilePause {
    /// Assignments exist but the focused application is not known.
    UnknownApplication,
    /// The assigned profile, or the assignment file, could not be loaded.
    ProfileUnavailable,
}

impl ProfilePause {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnknownApplication => "paused-unknown-application",
            Self::ProfileUnavailable => "paused-profile-unavailable",
        }
    }
}

/// An emitted IBus signal sequence is not confirmation that the target
/// application applied the edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IbusExpansionOutcome {
    EmittedUnverified,
    /// Output failed after one or more actions may have reached the client.
    UnknownPartialEmission,
}

/// Latest replacement transaction stage for diagnostics and host reporting.
/// IBus has no client-document receipt, so `AppliedVerified` is intentionally
/// unreachable for this backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IbusReplacementState {
    Prepared,
    Emitted,
    AppliedVerified,
    PartialUnknown,
    Refused,
}

impl IbusEngineAdapter {
    pub fn new(engine: ExpansionEngine) -> Self {
        Self::build(engine, OrganizationPolicy::default())
    }

    pub fn with_policy(
        mut engine: ExpansionEngine,
        policy: OrganizationPolicy,
    ) -> Result<Self, wayexpand_core::ConfigError> {
        engine.apply_administrator_policy(&policy)?;
        Ok(Self::build(engine, policy))
    }

    /// Build an independent input-context adapter over the same immutable
    /// validated generation. The matcher's trie and compiled configuration
    /// metadata are shared; only the engine's mutable typing state is new.
    pub fn with_validated_config(
        validated: Arc<ValidatedConfig>,
        policy: OrganizationPolicy,
    ) -> Self {
        let mut adapter = Self::build(
            ExpansionEngine::from_validated(Arc::clone(&validated)),
            policy,
        );
        adapter.served = Some(validated);
        adapter
    }

    /// The authenticated application ID this context's matcher currently
    /// sees, or `None` when focus identity is unknown.
    pub(crate) fn focused_app_id(&self) -> Option<&str> {
        self.engine
            .current_window()
            .and_then(|window| window.app_id.as_deref())
    }

    /// The application profile this context serves (`None`: primary).
    pub fn active_profile(&self) -> Option<&str> {
        self.active_profile.as_deref()
    }

    /// Why matching is paused for application-profile selection, if it is.
    pub fn profile_pause(&self) -> Option<ProfilePause> {
        self.profile_pause
    }

    /// Serve the library chosen for the focused application, or pause.
    /// A new library builds a fresh matcher, so typed text and any pending
    /// asynchronous result of the previous library are dropped and cannot
    /// complete under the new application's profile.
    pub(crate) fn apply_profile_choice(&mut self, choice: ProfileChoice) {
        match choice {
            ProfileChoice::Pause(reason) => {
                self.profile_pause = Some(reason);
                self.sync_pause();
            }
            ProfileChoice::Library { profile, validated } => {
                let same = self
                    .served
                    .as_ref()
                    .is_some_and(|served| Arc::ptr_eq(served, &validated));
                if !same {
                    self.replace_validated_config(validated);
                }
                self.active_profile = profile;
                self.profile_pause = None;
                self.sync_pause();
            }
        }
        if let Some(telemetry) = &self.telemetry {
            telemetry.field_profile(
                self.field,
                self.active_profile.as_deref(),
                self.profile_pause.map(ProfilePause::as_str),
            );
        }
    }

    /// The user's expansion pause (WX-1229D-01). Pausing drops any partial
    /// trigger and makes the engine refuse pending asynchronous results;
    /// held terminal preedit is committed unchanged before the next key, as
    /// for any key the engine does not handle. A library choice never
    /// clears it.
    pub(crate) fn set_user_paused(&mut self, paused: bool) {
        if paused && !self.user_paused {
            // The user's pause retires open snippet forms (WX-1230E-01);
            // a profile pause does not.
            self.engine.revoke_open_forms();
        }
        self.user_paused = paused;
        self.sync_pause();
    }

    /// Apply the shared pause with its change count. A change this context
    /// has not seen yet (even a pause already followed by a resume) first
    /// passes the engine through a pause, which drops partial triggers and
    /// retires asynchronous work started before it, and has held terminal
    /// preedit committed unchanged before the next key.
    pub(crate) fn set_user_pause(&mut self, epoch: u64, paused: bool) {
        if epoch != self.user_pause_epoch {
            self.user_pause_epoch = epoch;
            self.engine.revoke_open_forms();
            if !self.engine.is_user_paused() {
                self.engine.process(InputEvent::PauseChanged(true));
            }
            self.release_held_before_next_key = true;
        }
        self.set_user_paused(paused);
    }

    /// Whether the user paused expansion in this context.
    pub fn user_paused(&self) -> bool {
        self.user_paused
    }

    /// The engine is paused while the user paused or profile selection did.
    fn sync_pause(&mut self) {
        let wanted = self.user_paused || self.profile_pause.is_some();
        if wanted != self.engine.is_user_paused() {
            self.engine.process(InputEvent::PauseChanged(wanted));
        }
    }

    pub(crate) fn set_evdev_fallback_readiness(&mut self, readiness: Arc<EvdevFallbackReadiness>) {
        self.evdev_fallback_ready = Some(readiness);
    }

    fn evdev_fallback_owns_focus(&self) -> bool {
        EVDEV_FALLBACK_HANDOFF_ENABLED
            && self
                .evdev_fallback_ready
                .as_ref()
                .is_some_and(|ready| ready.is_fresh())
            && self.engine.evdev_fallback_owns_focus()
    }

    fn build(mut engine: ExpansionEngine, policy: OrganizationPolicy) -> Self {
        // Each IBus context retains at most 1 MiB, and all contexts share a
        // process-wide 16 MiB accounting budget. Cached output values remain
        // private to their owning engine.
        configure_ibus_command_cache(&mut engine);
        policy::apply_to_engine(&mut engine, &policy);
        // IBus checks the surrounding text before deleting a trigger. This
        // is verified (though not atomic) replacement, which is sufficient
        // for opening a form only when the IBus input-context identity is
        // also available.
        engine.set_form_replacement_guarantee(ReplacementGuarantee::VerifiedSurroundingText);
        // Text-only input contexts need no command workers. Keep IBus key
        // handling non-blocking only for configurations that actually enable
        // command expansions or hotkeys; direct programs are still rejected
        // by the backend-specific gate below.
        if engine.requires_async_workers() && !engine.enable_async_commands() {
            warn!(
                "IBus asynchronous workers could not start; command-backed actions are unavailable"
            );
        }
        // A new engine has no content type yet: capture stays off until the
        // client reports a known non-sensitive field.
        engine.process(InputEvent::FocusChanged { sensitive: true });
        let capability_block = Self::check_capabilities(&policy);
        Self {
            engine,
            enabled: true,
            output_retired: false,
            policy,
            client_capabilities: 0,
            surrounding: None,
            content_type: None,
            telemetry: None,
            field: None,
            field_text_seen: false,
            capability_block,
            pending_output: None,
            key_output_in_flight: false,
            last_expansion_outcome: None,
            last_replacement_state: None,
            gnome_focus_binding: None,
            ibus_context_identity: None,
            evdev_fallback_ready: None,
            held: String::new(),
            held_settled: false,
            held_over_selection: false,
            selection_current: false,
            reported_selection: false,
            served: None,
            active_profile: None,
            profile_generation: 0,
            profile_primary: None,
            user_paused: false,
            user_pause_epoch: 0,
            release_held_before_next_key: false,
            profile_pause: None,
        }
    }

    /// Verify policy requirements against the real IBus capability profile,
    /// as the daemon does for its negotiated source and injector.
    fn check_capabilities(policy: &OrganizationPolicy) -> Option<String> {
        policy::capability_block(policy, injector_capabilities(), source_capabilities())
    }

    /// Why safe-mode policy has disabled expansion for this route, if it has.
    pub fn capability_block(&self) -> Option<&str> {
        self.capability_block.as_deref()
    }

    /// Register a wakeup for asynchronous command completions; see
    /// [`ExpansionEngine::set_completion_notifier`].
    pub fn set_completion_notifier(&mut self, notifier: Option<CompletionNotifier>) {
        self.engine.set_completion_notifier(notifier);
    }

    /// Record this engine's activity (content-free) in `telemetry`.
    pub fn set_telemetry(&mut self, telemetry: Arc<IbusTelemetry>) {
        self.telemetry = Some(telemetry);
    }

    fn note(&self, record: impl FnOnce(&IbusTelemetry, Option<u64>)) {
        if let Some(telemetry) = &self.telemetry {
            record(telemetry, self.field);
        }
    }

    /// Record why surrounding text did not confirm a matched trigger.
    fn note_surrounding_refusal(&self) {
        let refusal = telemetry::classify_surrounding_refusal(
            self.client_capabilities & IBUS_CAP_SURROUNDING_TEXT != 0,
            self.field_text_seen,
            self.surrounding.is_some(),
        );
        // The setting can change on reload while the field stays focused:
        // record the state that applied to this refusal.
        self.note_terminal_state();
        self.note(|telemetry, field| telemetry.refusal(field, refusal));
    }

    /// Record terminal identity and whether terminal preedit is enabled.
    fn note_terminal_state(&self) {
        if self.content_type.is_none() {
            return;
        }
        let terminal = self.is_terminal_field();
        let preedit = self.engine.ibus_terminal_preedit();
        self.note(|telemetry, field| telemetry.terminal_purpose(field, terminal, preedit));
        let contextless_preedit = self.missing_surrounding_preedit_active();
        self.note(|telemetry, field| {
            telemetry.preedit_without_surrounding(field, contextless_preedit)
        });
    }

    fn advertises_surrounding_text(&self) -> bool {
        self.client_capabilities & IBUS_CAP_SURROUNDING_TEXT != 0
    }

    /// Apply the IBus `ContentType` property. A content type IBus set is the
    /// only way capture is enabled for a field.
    pub fn set_content_type(&mut self, purpose: u32, hints: u32) {
        self.content_type = Some((purpose, hints));
        self.apply_content_type(false);
    }

    /// Re-derive field sensitivity from the last content type IBus set.
    /// Without one, capture stays off. Clients repeat their content type;
    /// unless `focus_changed`, only a change of sensitivity resets matching.
    fn apply_content_type(&mut self, focus_changed: bool) {
        let sensitive = self
            .content_type
            .is_none_or(|(purpose, hints)| content_type_is_sensitive(purpose, hints));
        if self.content_type.is_some() {
            self.note(|telemetry, field| telemetry.content_type(field, sensitive));
            self.note_terminal_state();
        }
        if sensitive {
            // Never keep a sensitive field's text.
            self.forget_surrounding();
        }
        if focus_changed || sensitive != self.engine.is_sensitive_focus() {
            self.engine.process(InputEvent::FocusChanged { sensitive });
        }
    }

    /// Apply an IBus `SetCapabilities`.
    pub fn set_capabilities(&mut self, capabilities: u32) {
        self.client_capabilities = capabilities;
        if capabilities & IBUS_CAP_SURROUNDING_TEXT == 0 {
            self.forget_surrounding();
        }
        self.note(|telemetry, field| {
            telemetry.capabilities(field, capabilities & IBUS_CAP_SURROUNDING_TEXT != 0)
        });
    }

    /// Apply an IBus `SetSurroundingText`. `cursor` and `anchor` are in
    /// Unicode scalar values.
    pub fn set_surrounding_text(&mut self, text: &str, cursor: u32, anchor: u32) {
        self.field_text_seen |= !text.is_empty();
        self.note(|telemetry, field| telemetry.surrounding_text(field, !text.is_empty()));
        let (cursor, anchor) = (cursor as usize, anchor as usize);
        self.surrounding = if self.client_capabilities & IBUS_CAP_SURROUNDING_TEXT != 0
            && !self.engine.is_sensitive_focus()
        {
            SurroundingText::new(text, cursor, anchor, self.surrounding_window())
        } else {
            None
        };
        self.selection_current = true;
        self.reported_selection = self
            .surrounding
            .as_ref()
            .is_some_and(text::SurroundingText::is_selection);
        // A selection reported while text is held still counts for it.
        self.held_over_selection |= self.known_selection();
    }

    /// Text kept before the cursor: enough to confirm any match the engine
    /// can make with the configured `max_buffer_chars`.
    fn surrounding_window(&self) -> usize {
        text::surrounding_window_chars(self.engine.max_buffer_chars())
    }

    /// Forget the surrounding-text model; replacements are refused until the
    /// client reports its text again.
    pub fn clear_surrounding_text(&mut self) {
        self.forget_surrounding();
    }

    /// Whether the client's reported text agrees that `delivered` sits
    /// immediately before a collapsed cursor. Nothing destructive may be
    /// emitted unless it does.
    fn surrounding_confirms(&self, delivered: &str) -> bool {
        self.client_capabilities & IBUS_CAP_SURROUNDING_TEXT != 0
            && self
                .surrounding
                .as_ref()
                .is_some_and(|surrounding| surrounding.ends_with_at_cursor(delivered))
    }

    /// Advance the local surrounding-text model over emitted actions.
    fn record_emitted(&mut self, actions: &[IbusAction]) {
        if let Some(surrounding) = self.surrounding.as_mut() {
            if !actions.iter().all(|action| surrounding.apply(action)) {
                // A preedit update the model cannot follow: the model goes,
                // but the selection the client reported stays known (a key
                // held as preedit does not reach the client).
                self.surrounding = None;
            }
        }
    }

    pub fn engine(&self) -> &ExpansionEngine {
        &self.engine
    }

    pub fn engine_mut(&mut self) -> &mut ExpansionEngine {
        &mut self.engine
    }

    /// Test-only sink that treats collecting actions as successful emission.
    /// Production hosts must use [`Self::drain_completed_commands_with`] so
    /// accounting is committed only after the output layer acknowledges them.
    #[cfg(test)]
    fn drain_completed_commands_for_test(&mut self) -> Vec<IbusAction> {
        let mut actions = Vec::new();
        let _ = self.drain_completed_commands_with(|batch| {
            actions.extend_from_slice(batch);
            Ok::<(), std::convert::Infallible>(())
        });
        actions
    }

    /// Output admission shared by synchronous and completed replacements, so
    /// a snippet is treated the same whether its text was static, cached or
    /// produced by a command.
    fn output_admitted(&mut self, result: &wayexpand_core::ExpansionResult) -> bool {
        let replacement_chars =
            result.insert.chars().count() + usize::from(result.reinsert_after.is_some());
        // The control-character contract every other output route enforces:
        // only line breaks and tabs are text. An escape or other control
        // character would reach the client as committed text.
        let checked = match result.reinsert_after {
            Some(character) => {
                let mut text = result.insert.to_string();
                text.push(character);
                wayexpand_core::validate_output_text(&text)
            }
            None => wayexpand_core::validate_output_text(&result.insert),
        };
        if let Err(error) = checked {
            self.note(|telemetry, field| telemetry.refusal(field, IbusRefusal::Policy));
            warn!(%error, "IBus replacement refused by the output text contract");
            return false;
        }
        let limit = self.engine.ibus_commit_max_chars();
        if replacement_chars > limit {
            self.note(|telemetry, field| telemetry.refusal(field, IbusRefusal::Policy));
            warn!(
                replacement_chars,
                limit, "IBus replacement refused by ibus_commit_max_chars"
            );
            return false;
        }
        if injector_capabilities().replacement_admission(self.engine.compatibility_mode())
            == ReplacementAdmission::Refused
        {
            self.note(|telemetry, field| telemetry.refusal(field, IbusRefusal::Policy));
            return false;
        }
        // IBus can delete before the cursor and commit text, but cannot move
        // the cursor back into committed text. Refuse a `{{cursor}}` snippet
        // the same way the other routes do, instead of inserting it with the
        // cursor in the wrong place.
        if matches!(
            wayexpand_core::route_limit(
                &injector_capabilities(),
                &result.insert,
                result.reinsert_after,
                result.cursor_offset,
            ),
            Some(wayexpand_core::RouteLimit::CursorMove)
        ) {
            self.note(|telemetry, field| telemetry.refusal(field, IbusRefusal::Policy));
            warn!("IBus cannot place the cursor inside a replacement; {{cursor}} snippet refused");
            return false;
        }
        true
    }

    /// Drain completed asynchronous commands, emitting each replacement
    /// through `emit` and recording it as applied only after `emit`
    /// succeeds. On an emit failure the engine is reset (the client may hold
    /// a partial edit) and the error is returned.
    pub fn drain_completed_commands_with<E>(
        &mut self,
        mut emit: impl FnMut(&[IbusAction]) -> Result<(), E>,
    ) -> Result<usize, E> {
        let mut emitted = 0;
        for result in self.engine.drain_completed_commands() {
            if !self.enabled || self.capability_block.is_some() || !self.output_admitted(&result) {
                self.engine.restore_deferred_result(&result);
                continue;
            }
            let violation = self.policy.expansion_policy_violation(
                result.insert.len(),
                result.command_backed,
                IBUS_BACKEND_NAME,
            );
            if policy::blocks(&self.policy, violation, "completed expansion") {
                self.engine.restore_deferred_result(&result);
                continue;
            }
            // The key that queued the command was committed at queue time,
            // so the whole trigger (and any delimiter) is in the document.
            let (delivered, actions) = replacement_actions(&result, true);
            if !self.surrounding_confirms(delivered.as_str()) {
                self.last_replacement_state = Some(IbusReplacementState::Refused);
                self.note_surrounding_refusal();
                warn!("IBus surrounding text no longer matches the trigger; replacement discarded");
                self.engine.restore_deferred_result(&result);
                // As `reset`, but text the matcher does not know is before
                // the cursor: it must not count as a start of input.
                self.forget_held();
                self.forget_surrounding();
                self.engine.reset_with_unknown_preceding_text();
                continue;
            }
            self.last_replacement_state = Some(IbusReplacementState::Prepared);
            let output_started = Instant::now();
            if let Err(error) = emit(&actions) {
                self.last_replacement_state = Some(IbusReplacementState::PartialUnknown);
                self.last_expansion_outcome = Some(IbusExpansionOutcome::UnknownPartialEmission);
                let target_identity_state = self.target_identity_state();
                let duration_us = output_started.elapsed().as_micros().min(u64::MAX as u128) as u64;
                self.note(|telemetry, field| {
                    telemetry.output_record(
                        field,
                        target_identity_state,
                        result.insert.chars().count(),
                        Some(duration_us),
                        "partial-uncertain",
                    );
                });
                self.output_failed();
                return Err(error);
            }
            let duration_us = output_started.elapsed().as_micros().min(u64::MAX as u128) as u64;
            self.engine.commit_emitted_unverified_expansion(&result);
            self.last_replacement_state = Some(IbusReplacementState::Emitted);
            self.last_expansion_outcome = Some(IbusExpansionOutcome::EmittedUnverified);
            self.record_emitted(&actions);
            let target_identity_state = self.target_identity_state();
            self.note(|telemetry, field| {
                telemetry.expansion(field);
                telemetry.output_record(
                    field,
                    target_identity_state,
                    result.insert.chars().count(),
                    Some(duration_us),
                    "emitted-unverified",
                );
            });
            emitted += 1;
        }
        Ok(emitted)
    }

    pub fn replace_config(&mut self, config: Config) -> Result<(), wayexpand_core::ConfigError> {
        let mut engine = ExpansionEngine::new(config)?;
        configure_ibus_command_cache(&mut engine);
        engine.apply_administrator_policy(&self.policy)?;
        engine.inherit_runtime_state(&self.engine);
        if engine.requires_async_workers() && !engine.enable_async_commands() {
            warn!(
                "IBus asynchronous workers could not restart after configuration reload; command-backed actions are unavailable"
            );
        }
        policy::apply_to_engine(&mut engine, &self.policy);
        self.engine = engine;
        self.served = None;
        self.refresh_surrounding_window();
        // The field may stay focused across the reload and type no key that
        // refreshes it: record the reloaded terminal setting now.
        self.note_terminal_state();
        Ok(())
    }

    /// Apply a generation already validated and compiled by the IBus service.
    /// This avoids revalidating policy and rebuilding the trigger trie once
    /// for every input context during a reload.
    pub fn replace_validated_config(&mut self, validated: Arc<ValidatedConfig>) {
        self.served = Some(Arc::clone(&validated));
        let mut engine = ExpansionEngine::from_validated(validated);
        configure_ibus_command_cache(&mut engine);
        policy::apply_to_engine(&mut engine, &self.policy);
        engine.inherit_runtime_state(&self.engine);
        engine.set_form_replacement_guarantee(ReplacementGuarantee::VerifiedSurroundingText);
        if engine.requires_async_workers() && !engine.enable_async_commands() {
            warn!(
                "IBus asynchronous workers could not restart after configuration reload; command-backed actions are unavailable"
            );
        }
        self.engine = engine;
        self.refresh_surrounding_window();
        self.note_terminal_state();
    }

    /// A reload can change `max_buffer_chars`; the surrounding-text model
    /// adopts the new window at once, since a client may not report its
    /// text again before the next key.
    fn refresh_surrounding_window(&mut self) {
        let window = self.surrounding_window();
        if let Some(surrounding) = self.surrounding.as_mut() {
            surrounding.resize_window(window);
        }
    }

    /// A context gained focus. This is the only lifecycle event that clears
    /// output retirement after an uncertain partial emission. ibus-daemon
    /// follows FocusIn with SetCapabilities and sets the `ContentType`
    /// property only when the field's type differs from the one it last set
    /// on this engine. Focus therefore clears matcher state and then restores
    /// the remembered content type; with none, capture stays off.
    pub fn focus_in(&mut self) {
        self.focus_in_for_context(None);
    }

    /// A focused IBus engine object belongs to one input context. Retaining
    /// that object's path lets a form result return only to the same text
    /// context after the helper window closes. IBus documents the focus ID as
    /// unique per input context; object paths are generated once per engine
    /// instance by the service factory.
    pub fn focus_in_for_context(&mut self, input_context_path: Option<&str>) {
        self.forget_held();
        self.output_retired = false;
        self.enabled = true;
        self.forget_surrounding();
        self.field_text_seen = false;
        if let Some(telemetry) = &self.telemetry {
            self.field = Some(telemetry.focus_in(self.field));
        }
        let identity = input_context_path
            .filter(|identity| {
                !identity.is_empty()
                    && identity.len() + IBUS_CONTEXT_ID_PREFIX.len() <= MAX_WINDOW_INSTANCE_ID_BYTES
            })
            .map(|identity| WindowContext {
                app_id: None,
                title: None,
                instance_id: Some(format!("{IBUS_CONTEXT_ID_PREFIX}{identity}")),
            });
        self.ibus_context_identity = identity
            .as_ref()
            .and_then(|window| window.instance_id.clone());
        self.gnome_focus_binding = None;
        self.engine.process(InputEvent::WindowChanged(identity));
        self.engine
            .process(InputEvent::FocusChanged { sensitive: true });
        self.apply_content_type(true);
    }

    pub fn focus_out(&mut self) {
        // Held preedit was sent in commit mode: the client commits it itself
        // when focus leaves.
        self.forget_held();
        self.note(|telemetry, field| telemetry.focus_out(field));
        self.enabled = false;
        self.forget_surrounding();
        self.gnome_focus_binding = None;
        self.ibus_context_identity = None;
        self.engine.process(InputEvent::WindowChanged(None));
        self.engine
            .process(InputEvent::FocusChanged { sensitive: true });
    }

    /// Bind this active IBus context to the authenticated GNOME window that
    /// was focused at FocusIn. `None` deliberately leaves app filtering
    /// unavailable. The Shell identity is revalidated before each key event.
    pub(crate) fn bind_gnome_focus(&mut self, window: Option<&WindowContext>) {
        self.gnome_focus_binding = window
            .and_then(|window| window.instance_id.clone())
            .filter(|identity| !identity.is_empty());
        self.update_gnome_focus(window);
    }

    /// Refresh GNOME app identity against the window bound at FocusIn. A
    /// changed window, missing snapshot, or disconnected tracker clears the
    /// app ID so app-filtered snippets fail closed.
    pub(crate) fn update_gnome_focus(&mut self, window: Option<&WindowContext>) {
        let app_id = match (self.gnome_focus_binding.as_deref(), window) {
            (Some(bound), Some(current)) if current.instance_id.as_deref() == Some(bound) => {
                current.app_id.clone()
            }
            _ => {
                // Once focus diverges or becomes unobservable, this input
                // context must receive a new FocusIn before identity can be
                // trusted again, even if the previous window later returns.
                self.gnome_focus_binding = None;
                None
            }
        };
        let context = self
            .ibus_context_identity
            .as_ref()
            .map(|identity| WindowContext {
                app_id,
                title: None,
                instance_id: Some(identity.clone()),
            });
        self.engine.process(InputEvent::WindowChanged(context));
        // A `terminal_apps` window counts as a terminal; the app ID usually
        // arrives after the content type, so record it again here.
        self.note_terminal_state();
    }

    /// Apply IBus `Enable` without treating it as proof that focus changed.
    /// In particular, it cannot reactivate an engine retired after uncertain
    /// output; only [`Self::focus_in`] clears that latch.
    pub fn enable(&mut self) {
        if !self.output_retired {
            self.enabled = true;
        }
    }

    /// IBus `Reset`: the cursor may have moved, so the trigger buffer and the
    /// surrounding-text model are dropped. The field's content type is
    /// unchanged by a reset and is kept.
    pub fn reset(&mut self) {
        // As at focus-out, the client commits held commit-mode preedit.
        self.forget_held();
        self.forget_surrounding();
        self.engine.process(InputEvent::Reset);
    }

    /// Whether this field uses terminal preedit: the user enabled
    /// `ibus_terminal_preedit` and the field is a terminal.
    fn terminal_preedit_active(&self) -> bool {
        self.engine.ibus_terminal_preedit() && self.is_terminal_field()
    }

    /// Use preedit-owned literal triggers in normal fields. A client can
    /// report a nonempty but stale surrounding snapshot, including a stale
    /// selection, so there is no reliable way to choose this mode only after
    /// discovering a mismatch: the trigger would already have reached the
    /// client. The preedit is committed through the active input context and
    /// does not issue a surrounding-text deletion.
    fn missing_surrounding_preedit_active(&self) -> bool {
        self.engine.ibus_preedit_without_surrounding()
            && self
                .content_type
                .is_some_and(|(purpose, hints)| !content_type_is_sensitive(purpose, hints))
            && !self.is_terminal_field()
    }

    fn preedit_active(&self) -> bool {
        self.terminal_preedit_active() || self.missing_surrounding_preedit_active()
    }

    /// Whether the field is a terminal: it reported the terminal input
    /// purpose, or the window tracker identifies its app as one of
    /// `terminal_apps` (Konsole and other terminals report a normal purpose).
    /// Holding text as preedit is safe in any field, so a lagging tracker
    /// costs at most a missed expansion, never a second one.
    fn is_terminal_field(&self) -> bool {
        self.content_type
            .is_some_and(|(purpose, _)| purpose == IBUS_INPUT_PURPOSE_TERMINAL)
            || self.engine.terminal_app_owns_focus()
    }

    fn forget_held(&mut self) {
        self.held.zeroize();
        self.held.clear();
    }

    /// Hide the held preedit and commit it unchanged.
    fn release_held(&mut self) -> Vec<IbusAction> {
        if self.held.is_empty() {
            return Vec::new();
        }
        let held = std::mem::take(&mut self.held);
        vec![
            IbusAction::UpdatePreedit(String::new().into()),
            IbusAction::CommitText(held.into()),
        ]
    }

    /// Forget the surrounding model and the selection last reported with
    /// it (a focus change, reset, lost capability or sensitive field): a
    /// selection from another field or an older state never counts.
    fn forget_surrounding(&mut self) {
        self.surrounding = None;
        self.selection_current = false;
        self.reported_selection = false;
    }

    fn known_selection(&self) -> bool {
        self.selection_current && self.reported_selection
    }

    /// Whether a terminal-preedit replacement may be emitted: the part of
    /// the trigger already typed must be exactly the end of what is held
    /// (nothing reached the terminal), and the text must be plain.
    fn held_confirms(&self, delivered: &str, result: &ExpansionResult) -> bool {
        self.held_confirms_as(
            delivered,
            result,
            self.engine.terminal_paste_allow_multiline_typing(),
        )
    }

    /// Whether the held trigger would confirm if multiline typing were
    /// allowed: tells a refusal for want of that consent from others.
    fn held_confirms_with_consent(&self, delivered: &str, result: &ExpansionResult) -> bool {
        self.held_confirms_as(delivered, result, true)
    }

    fn held_confirms_as(
        &self,
        delivered: &str,
        result: &ExpansionResult,
        multiline_allowed: bool,
    ) -> bool {
        if !self.held.ends_with(delivered) {
            return false;
        }
        // A known noncollapsed selection is excluded in ordinary fields
        // (docs/BACKENDS.md, WX-1230E-05): committing the replacement would
        // replace the selected text too, which the user did not ask for.
        // The held trigger is committed unchanged instead.
        if !self.is_terminal_field() && (self.held_over_selection || self.known_selection()) {
            return false;
        }
        // A newline committed to a shell can execute text, so line breaks
        // and tabs need the explicit multiline-typing consent. That holds in
        // the opt-in contextless mode too: a terminal that reports a normal
        // purpose and is not in `terminal_apps` cannot be told from an
        // ordinary field there (WX-1230F-10 review).
        let mut line_breaks_or_tabs = false;
        for character in result.insert.chars().chain(result.reinsert_after) {
            match character {
                '\n' | '\r' | '\t' => line_breaks_or_tabs = true,
                character if character.is_control() => return false,
                _ => {}
            }
        }
        !line_breaks_or_tabs || multiline_allowed
    }

    /// The terminal-preedit form of a replacement: hide the preedit and
    /// commit whatever was held before the trigger, then the replacement.
    fn held_replacement(
        &mut self,
        delivered: &str,
        replacement: Vec<IbusAction>,
    ) -> Vec<IbusAction> {
        let mut text = std::mem::take(&mut self.held);
        text.truncate(text.len() - delivered.len());
        for action in replacement {
            if let IbusAction::CommitText(inserted) = action {
                text.push_str(inserted.as_str());
            }
        }
        vec![
            IbusAction::UpdatePreedit(String::new().into()),
            IbusAction::CommitText(text.into()),
        ]
    }

    /// Preedit for a key that produced no replacement: hold the longest end
    /// of typed text that could still become a trigger and commit the rest.
    fn hold_typed(&mut self, character: char, keep_nothing: bool) -> IbusKeyResult {
        self.held_settled = true;
        let was_held = !self.held.is_empty();
        let mut candidate = std::mem::take(&mut self.held);
        candidate.push(character);
        let keep = if keep_nothing {
            0
        } else {
            self.engine
                .held_trigger_prefix_chars()
                .min(candidate.chars().count())
        };
        let commit_chars = candidate.chars().count() - keep;
        let split = candidate
            .char_indices()
            .nth(commit_chars)
            .map_or(candidate.len(), |(index, _)| index);
        self.held = candidate.split_off(split);
        let mut actions = Vec::new();
        if !candidate.is_empty() {
            if was_held {
                actions.push(IbusAction::UpdatePreedit(String::new().into()));
            }
            actions.push(IbusAction::CommitText(candidate.into()));
        }
        if !self.held.is_empty() {
            actions.push(IbusAction::UpdatePreedit(self.held.clone().into()));
        }
        IbusKeyResult {
            handled: true,
            actions,
        }
    }

    /// Retire this engine instance after output could have been partially
    /// applied. IBus emits deletion and committed text as separate signals,
    /// so an emission error cannot prove the client document is unchanged.
    /// A fresh focus lifecycle is required before matching resumes.
    pub fn output_failed(&mut self) {
        self.output_failed_after(None);
    }

    /// Mark that the host is about to emit a key's output actions. Cleared
    /// by [`Self::output_succeeded_after`] or [`Self::output_failed_after`].
    pub fn begin_key_output(&mut self) {
        self.key_output_in_flight = true;
    }

    /// Whether a key's output is still being emitted; completed commands
    /// must wait.
    pub fn key_output_in_flight(&self) -> bool {
        self.key_output_in_flight
    }

    /// A form completion can arrive as its dialog closes: before this
    /// context has regained focus (WX-1230E-06), or before the client has
    /// answered `RequireSurroundingText` for the restored context. Let the
    /// service completion pump retry briefly instead of consuming the
    /// result and rejecting it against an unfocused context or an empty
    /// surrounding-text model. The engine's own checks (origin window,
    /// pause, policy) still decide once the context is back.
    /// Whether the open form's result has arrived (see
    /// [`ExpansionEngine::form_result_ready`]).
    pub(crate) fn form_result_ready(&self) -> bool {
        self.engine.form_result_ready()
    }

    pub(crate) fn form_waiting_for_surrounding_text(&self) -> bool {
        self.engine.is_form_open()
            && self.capability_block.is_none()
            && (!self.enabled || self.surrounding.is_none())
    }

    pub fn output_failed_after(&mut self, duration_us: Option<u64>) {
        self.key_output_in_flight = false;
        self.note(|telemetry, field| telemetry.output_failure(field));
        if let Some(result) = self.pending_output.take() {
            self.last_replacement_state = Some(IbusReplacementState::PartialUnknown);
            self.last_expansion_outcome = Some(IbusExpansionOutcome::UnknownPartialEmission);
            let target_identity_state = self.target_identity_state();
            self.note(|telemetry, field| {
                telemetry.output_record(
                    field,
                    target_identity_state,
                    result.insert.chars().count(),
                    duration_us,
                    "partial-uncertain",
                )
            });
        }
        self.output_retired = true;
        self.enabled = false;
        self.reset();
    }

    /// Complete a synchronous result after the host has emitted every output
    /// action successfully. This acknowledges signal emission only; IBus
    /// provides no receipt that the client document applied those signals.
    pub fn output_succeeded(&mut self) {
        self.output_succeeded_after(None);
    }

    pub fn output_succeeded_after(&mut self, duration_us: Option<u64>) {
        self.key_output_in_flight = false;
        if let Some(result) = self.pending_output.take() {
            self.last_replacement_state = Some(IbusReplacementState::Emitted);
            let target_identity_state = self.target_identity_state();
            self.note(|telemetry, field| {
                telemetry.expansion(field);
                telemetry.output_record(
                    field,
                    target_identity_state,
                    result.insert.chars().count(),
                    duration_us,
                    "emitted-unverified",
                );
            });
            self.engine.commit_emitted_unverified_expansion(&result);
            self.last_expansion_outcome = Some(IbusExpansionOutcome::EmittedUnverified);
        }
    }

    fn target_identity_state(&self) -> &'static str {
        if self.gnome_focus_binding.is_some() {
            "application-focus-bound"
        } else if self.ibus_context_identity.is_some() {
            "ibus-context-only"
        } else {
            "unavailable"
        }
    }

    pub fn last_expansion_outcome(&self) -> Option<IbusExpansionOutcome> {
        self.last_expansion_outcome
    }

    pub fn last_replacement_state(&self) -> Option<IbusReplacementState> {
        self.last_replacement_state
    }

    /// Process an IBus key press. `keyval` is an XKB keysym, as specified by
    /// `org.freedesktop.IBus.Engine.ProcessKeyEvent`.
    pub fn process_key_event(&mut self, keyval: u32, keycode: u32, state: u32) -> IbusKeyResult {
        self.expire_cached_command_output();
        if state & IBUS_RELEASE_MASK == 0 && self.evdev_fallback_owns_focus() {
            self.note(|telemetry, field| telemetry.key_owned_by_evdev(field));
        } else if state & IBUS_RELEASE_MASK == 0 {
            let captured = self.enabled
                && self.capability_block.is_none()
                && (self.advertises_surrounding_text() || self.preedit_active())
                && !self.evdev_fallback_owns_focus()
                && !self.engine.is_sensitive_focus()
                && !self.engine.is_user_paused();
            self.note(|telemetry, field| telemetry.key(field, captured));
        }
        if self.held.is_empty() {
            self.held_over_selection = self.known_selection();
        }
        let result = self.process_key_event_inner(keyval, keycode, state);
        let committed = result
            .actions
            .iter()
            .any(|action| matches!(action, IbusAction::CommitText(_)));
        // Any committed text counts, even on a modifier press that released
        // held text (`release_held_before_next_key`).
        if committed
            || (state & IBUS_RELEASE_MASK == 0 && !is_modifier_only_key(keyval) && !result.handled)
        {
            // The selection the client last reported is replaced or
            // collapsed by a key that reached it or by committed text; a
            // key held as preedit reaches nothing, so the selection the
            // client shows still counts. A new report makes it current.
            self.selection_current = false;
            if committed {
                // Text committed now replaced the selection, so what stays
                // held is no longer typed over one.
                self.held_over_selection = false;
            }
        }
        if state & IBUS_RELEASE_MASK == 0 {
            if result.handled {
                self.record_emitted(&result.actions);
            } else if !is_modifier_only_key(keyval) {
                if self.field_text_seen && self.surrounding.is_some() {
                    self.follow_unhandled_key(keyval, state);
                } else {
                    // A client that has only ever reported empty text (a
                    // terminal-like client) has not shown that it applies
                    // deletions, so nothing is assumed until it reports.
                    self.forget_surrounding();
                }
            }
        }
        result
    }

    /// Advance the surrounding-text model over a key the client applies
    /// itself, for a client that has reported non-empty text in this field.
    /// A plain printable key (a space or punctuation delimiter) is
    /// inserted at the cursor, so the model inserts it too: triggers that
    /// start with punctuation keep a verifiable model even when the client
    /// does not report its text after every key. Any other key (navigation,
    /// editing, Enter, Tab, shortcuts) has an effect only the client knows,
    /// so the model restarts empty: text this engine commits from then on
    /// lands directly before the cursor and is all that is known.
    fn follow_unhandled_key(&mut self, keyval: u32, state: u32) {
        const SHORTCUT_MASKS: u32 = (1 << 2) | (1 << 3) | (1 << 5) | (1 << 6) | (1 << 26);
        let inserted = (state & SHORTCUT_MASKS == 0)
            .then(|| keysym_to_char(keyval))
            .flatten()
            .filter(|character| !character.is_control());
        if let (Some(character), Some(surrounding)) = (inserted, self.surrounding.as_mut()) {
            let action = IbusAction::CommitText(character.to_string().into());
            if surrounding.apply(&action) {
                return;
            }
        }
        self.surrounding = SurroundingText::new("", 0, 0, self.surrounding_window());
    }

    pub(crate) fn expire_cached_command_output(&mut self) {
        self.engine.expire_command_cache();
    }

    /// Terminal preedit releases held text before any key it did not
    /// handle itself, so held characters always precede that key. Keys that
    /// only change modifiers keep it held.
    fn process_key_event_inner(&mut self, keyval: u32, keycode: u32, state: u32) -> IbusKeyResult {
        self.held_settled = false;
        let mut released = Vec::new();
        if state & IBUS_RELEASE_MASK == 0
            && std::mem::take(&mut self.release_held_before_next_key)
            && !self.held.is_empty()
        {
            // The trigger the held text began was dropped by a pause.
            released = self.release_held();
        }
        let mut result = self.process_key_event_core(keyval, keycode, state);
        if !released.is_empty() {
            released.append(&mut result.actions);
            result.actions = released;
        }
        if state & IBUS_RELEASE_MASK == 0
            && !self.held_settled
            && !self.held.is_empty()
            && !is_modifier_only_key(keyval)
        {
            let mut actions = self.release_held();
            actions.append(&mut result.actions);
            result.actions = actions;
        }
        result
    }

    fn process_key_event_core(&mut self, keyval: u32, _keycode: u32, state: u32) -> IbusKeyResult {
        // IBus delivers both press and release events through this method.
        // Releases carry IBUS_RELEASE_MASK and must not be interpreted as a
        // second printable character or delimiter.
        if state & IBUS_RELEASE_MASK != 0 {
            return IbusKeyResult::default();
        }

        if !self.enabled || self.capability_block.is_some() {
            return IbusKeyResult::default();
        }

        // Applications explicitly assigned to the raw evdev fallback must
        // have one expansion owner. If the authenticated compositor tracker
        // cannot identify the current app, this returns false and IBus keeps
        // its normal behavior; evdev also fails closed on an unknown app.
        if self.evdev_fallback_owns_focus() {
            self.engine.process(InputEvent::Reset);
            return IbusKeyResult::default();
        }

        // Without the advertised surrounding-text capability, this engine
        // cannot safely replace a trigger in the target. Pass every event
        // through untouched instead of consuming characters and only
        // discovering the missing contract when a trigger matches.
        let hold = self.preedit_active();
        // Held text confirms only literal triggers; regex triggers do not
        // match in preedit mode.
        self.engine.set_literal_triggers_only(hold);
        if !hold && !self.advertises_surrounding_text() {
            self.engine.process(InputEvent::Reset);
            return IbusKeyResult::default();
        }

        // Pre-flight policy check: prevents side effects (e.g., command execution)
        // before policy approval. Post-execution checks happen after engine.process().
        if policy::blocks(
            &self.policy,
            wayexpand_core::pre_flight_check(&self.policy),
            "pre-flight check",
        ) {
            return IbusKeyResult::default();
        }
        // When the core has disabled capture (password fields or an explicit
        // pause), do not consume or commit anything on the client's behalf.
        // The toolkit must receive the original key unchanged.
        if self.engine.is_sensitive_focus() || self.engine.is_user_paused() {
            return IbusKeyResult::default();
        }

        // IBus modifier flags use the same low bits as X11. Do not consume
        // shortcuts or navigation keys: clearing the matcher state is safer
        // than allowing a trigger to span an unrelated command. Mod4 is the
        // normal X11 representation of Super, while IBUS_SUPER_MASK is a
        // separate virtual modifier used by some clients. Mod5 is commonly
        // AltGr, so it is intentionally not treated as a shortcut mask: IBus
        // has already resolved the keyval and the resulting text must remain
        // usable on AltGr layouts.
        const CONTROL_MASK: u32 = 1 << 2;
        const ALT_MASK: u32 = 1 << 3;
        const MOD3_MASK: u32 = 1 << 5;
        const MOD4_MASK: u32 = 1 << 6;
        const IBUS_SUPER_MASK: u32 = 1 << 26;
        if state & (CONTROL_MASK | ALT_MASK | MOD3_MASK | MOD4_MASK | IBUS_SUPER_MASK) != 0 {
            self.engine.process(InputEvent::Reset);
            return IbusKeyResult::default();
        }

        if keyval == xkeysym::key::BackSpace {
            self.engine.process(InputEvent::Backspace);
            if hold && !self.held.is_empty() {
                // The deleted character was still held: shrink the preedit
                // instead of sending BackSpace to the terminal, by the same
                // whole grapheme cluster the engine just dropped.
                self.held_settled = true;
                wayexpand_core::remove_last_grapheme(&mut self.held);
                return IbusKeyResult {
                    handled: true,
                    actions: vec![IbusAction::UpdatePreedit(self.held.clone().into())],
                };
            }
            return IbusKeyResult::default();
        }

        // Shift and alternate-level selectors can occur in the middle of a
        // printable trigger on layouts such as French AZERTY (`2` is
        // Shift+2). They do not insert text themselves, so preserve the
        // partial trigger while the following key carries the resolved
        // keysym. Shortcut modifiers remain handled by the state-mask check
        // above and still reset matching.
        if is_character_level_modifier(keyval) {
            return IbusKeyResult::default();
        }

        let Some(character) = keysym_to_char(keyval) else {
            self.engine.process(InputEvent::Reset);
            return IbusKeyResult::default();
        };
        if hold && character.is_control() {
            // Enter and Tab act in a terminal (run a line, complete a word):
            // release what is held and let the key through. Elsewhere they
            // usually insert, and Backspace can return to the text before
            // them, so the engine is told which key it was; it never
            // completes a trigger with one.
            if self.is_terminal_field() {
                self.engine.process(InputEvent::Reset);
            } else {
                let completed = self
                    .engine
                    .process_deferred(InputEvent::Delimiter(character));
                debug_assert!(completed.is_empty());
            }
            return IbusKeyResult::default();
        }

        let delimiter =
            character.is_whitespace() || !character.is_alphanumeric() && character != '_';
        let event = if delimiter {
            Some(InputEvent::Delimiter(character))
        } else {
            None
        };
        // Deferred execution: policy check BEFORE command execution
        // This prevents side effects from occurring before approval.
        let pending = match event {
            Some(event) => self.engine.process_deferred(event),
            None => self.engine.process_deferred_char(character),
        };
        let mut actions = Vec::new();
        let mut policy_blocked = false;
        for pending_result in pending {
            let has_command = pending_result.command.is_some();
            if hold && (has_command || pending_result.opens_form()) {
                // Command output and form values complete later, after this
                // key; terminal preedit has nothing to delete them with.
                self.note(|telemetry, field| {
                    telemetry.refusal(field, IbusRefusal::PreeditUnsupported)
                });
                self.engine
                    .restore_deferred_match(pending_result.reservation());
                policy_blocked = true;
                continue;
            }

            if hold && self.engine.pending_is_regex(&pending_result) {
                // Terminal preedit holds back only literal trigger
                // prefixes, so it cannot confirm what a regex matched.
                // Regex triggers never expand there, even when what the
                // regex matched happens to be held (or, for a single
                // character, there is nothing to confirm at all).
                self.note(|telemetry, field| {
                    telemetry.refusal(field, IbusRefusal::PreeditUnsupported)
                });
                self.engine
                    .restore_deferred_match(pending_result.reservation());
                policy_blocked = true;
                continue;
            }

            if let Some(command) = &pending_result.command {
                if command.action.is_none()
                    && policy::blocks(
                        &self.policy,
                        self.policy.command_path_violation(&command.program),
                        "command path",
                    )
                {
                    self.engine
                        .restore_deferred_match(pending_result.reservation());
                    policy_blocked = true;
                    continue;
                }
            }

            // Check policy BEFORE executing commands
            let violation = self.policy.expansion_policy_violation(
                pending_result.template_text.len(),
                has_command,
                IBUS_BACKEND_NAME,
            );
            if policy::blocks(&self.policy, violation, "expansion (pre-execution)") {
                self.note(|telemetry, field| telemetry.refusal(field, IbusRefusal::Policy));
                self.engine
                    .restore_deferred_match(pending_result.reservation());
                policy_blocked = true;
                continue;
            }

            // Policy-approved commands are queued so ProcessKeyEvent never
            // waits for command timeout. Static matches and cache hits commit
            // synchronously because they require no child process.
            let enforcement_policy = self.policy.effective_enforcement_policy();
            let dispatch = match self.engine.dispatch_pending_with_policy(
                pending_result,
                enforcement_policy.max_replacement_size,
            ) {
                Ok(dispatch) => dispatch,
                Err(e) => {
                    warn!("IBus expansion could not be queued or completed: {}", e);
                    continue;
                }
            };

            match dispatch {
                PendingExpansionDispatch::Ready(result) => {
                    // The current key has not reached the client. Refuse the
                    // replacement unless the client's own text confirms the
                    // rest of the trigger sits right before the cursor.
                    let (delivered, replacement) = replacement_actions(&result, false);
                    let confirmed = if hold {
                        self.held_confirms(delivered.as_str(), &result)
                    } else {
                        self.surrounding_confirms(delivered.as_str())
                    };
                    // A multiline replacement refused only for want of the
                    // consent is reported as that, not as surrounding text.
                    if !confirmed
                        && hold
                        && self.held_confirms_with_consent(delivered.as_str(), &result)
                    {
                        self.last_replacement_state = Some(IbusReplacementState::Refused);
                        // Only when nothing else would refuse it: a limit,
                        // a {{cursor}} or the compatibility mode records its
                        // own Policy refusal here, so the user is never told
                        // to weaken a safeguard that would not help.
                        if !self.output_admitted(&result) {
                            self.engine.restore_deferred_result(&result);
                            policy_blocked = true;
                            continue;
                        }
                        self.note_terminal_state();
                        self.note(|telemetry, field| {
                            telemetry.refusal(field, IbusRefusal::MultilineConsent)
                        });
                        warn!(
                            "IBus replacement has line breaks or tabs and terminal_paste_allow_multiline_typing is off; replacement refused"
                        );
                        self.engine.restore_deferred_result(&result);
                        policy_blocked = true;
                        continue;
                    }
                    if !confirmed {
                        self.last_replacement_state = Some(IbusReplacementState::Refused);
                        self.note_surrounding_refusal();
                        warn!(
                            "IBus surrounding text does not confirm the trigger; replacement refused"
                        );
                        self.engine.restore_deferred_result(&result);
                        policy_blocked = true;
                        continue;
                    }
                    if !self.output_admitted(&result) {
                        self.engine.restore_deferred_result(&result);
                        policy_blocked = true;
                        continue;
                    }
                    if hold {
                        self.held_settled = true;
                        let replacement = self.held_replacement(delivered.as_str(), replacement);
                        actions.extend(replacement);
                    } else {
                        actions.extend(replacement);
                    }
                    self.pending_output = Some(result);
                    self.last_replacement_state = Some(IbusReplacementState::Prepared);
                }
                PendingExpansionDispatch::Queued => {
                    // The current key has not reached the client yet. Commit
                    // it now so the eventual surrounding-text deletion covers
                    // the complete trigger and preserves key order.
                    actions.push(IbusAction::CommitText(character.to_string().into()));
                }
            }
        }

        if policy_blocked {
            // The trigger characters have already been committed as ordinary
            // IBus text. Do not leave a partial matcher after a blocked
            // replacement; the current key is handled by the normal fallback
            // below. The refused trigger stays before the cursor, so only a
            // delimiter typed after it is a boundary for the next one.
            if delimiter {
                self.engine.process(InputEvent::Reset);
            } else {
                self.engine.reset_with_unknown_preceding_text();
            }
            actions.clear();
        }

        if actions.is_empty() && hold {
            return self.hold_typed(character, policy_blocked);
        }

        if actions.is_empty() {
            // IBus engines must commit ordinary text themselves once they
            // claim the key; this avoids duplicate delivery to the client.
            if !delimiter {
                actions.push(IbusAction::CommitText(character.to_string().into()));
                return IbusKeyResult {
                    handled: true,
                    actions,
                };
            }
            return IbusKeyResult {
                handled: false,
                actions,
            };
        }
        IbusKeyResult {
            handled: true,
            actions,
        }
    }
}

/// Keys that only change modifier or level state. The client receives them
/// unchanged, and they cannot edit the document or move the cursor.
fn is_modifier_only_key(keysym: u32) -> bool {
    is_character_level_modifier(keysym)
        || matches!(
            keysym,
            xkeysym::key::Control_L
                | xkeysym::key::Control_R
                | xkeysym::key::Alt_L
                | xkeysym::key::Alt_R
                | xkeysym::key::Meta_L
                | xkeysym::key::Meta_R
                | xkeysym::key::Super_L
                | xkeysym::key::Super_R
                | xkeysym::key::Hyper_L
                | xkeysym::key::Hyper_R
                | xkeysym::key::Caps_Lock
                | xkeysym::key::Num_Lock
        )
}

fn is_character_level_modifier(keysym: u32) -> bool {
    matches!(
        keysym,
        xkeysym::key::Shift_L
            | xkeysym::key::Shift_R
            | xkeysym::key::Shift_Lock
            | xkeysym::key::ISO_Level2_Latch
            | xkeysym::key::ISO_Level3_Shift
            | xkeysym::key::ISO_Level3_Latch
            | xkeysym::key::ISO_Level3_Lock
            | xkeysym::key::ISO_Level5_Shift
            | xkeysym::key::ISO_Level5_Latch
            | xkeysym::key::ISO_Level5_Lock
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use wayexpand_core::{Config, ExpansionEngine, OrganizationPolicy};

    #[test]
    fn evdev_handoff_health_expires_without_refresh() {
        let generation = Arc::new(std::sync::atomic::AtomicU64::new(7));
        let readiness = EvdevFallbackReadiness::new(Arc::clone(&generation));
        readiness
            .last_healthy_millis
            .store(10, std::sync::atomic::Ordering::Release);
        readiness
            .last_config_generation
            .store(7, std::sync::atomic::Ordering::Relaxed);
        assert!(readiness.is_fresh_at(1_510));
        assert!(!readiness.is_fresh_at(1_511));
        readiness.update(false, 7);
        assert!(!readiness.is_fresh_at(10));
        readiness.update(true, 7);
        assert!(readiness.is_fresh_at(10));
        generation.store(8, std::sync::atomic::Ordering::Release);
        assert!(!readiness.is_fresh_at(10));
    }

    #[test]
    fn command_cache_budget_is_one_process_wide_instance() {
        let first = ibus_command_cache_budget();
        let second = ibus_command_cache_budget();
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[cfg(unix)]
    #[test]
    fn command_cache_budget_survives_both_config_replacement_paths() {
        let budget = ibus_command_cache_budget();
        let baseline = budget.used_bytes();
        let policy = OrganizationPolicy {
            safe_mode: false,
            ..OrganizationPolicy::default()
        };
        let config = || {
            Config::parse(
                r#"[[expansion]]
trigger = ":cache"
replacement = ""
[expansion.command]
program = "/usr/bin/printf"
args = ["cached"]
timeout_ms = 1000
cache_ms = 60000
"#,
            )
            .unwrap()
        };
        fn populate_cache(
            adapter: &mut IbusEngineAdapter,
            budget: &CommandCacheBudget,
            baseline: usize,
        ) {
            adapter.engine_mut().set_commands_disabled(false);
            adapter.engine_mut().set_direct_commands_disabled(false);
            adapter
                .engine_mut()
                .set_compatibility_mode(wayexpand_core::CompatibilityMode::TrackedFocus);
            adapter.focus_in();
            adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
            adapter.set_content_type(0, 0);
            let mut client = Client::default();
            client.type_text(adapter, ":cache");

            let deadline = Instant::now() + Duration::from_secs(2);
            while budget.used_bytes() == baseline && Instant::now() < deadline {
                let _ = adapter.drain_completed_commands_for_test();
                thread::sleep(Duration::from_millis(10));
            }
            assert!(
                budget.used_bytes() > baseline,
                "command output was not cached"
            );
        }

        let mut adapter =
            IbusEngineAdapter::with_policy(ExpansionEngine::new(config()).unwrap(), policy.clone())
                .unwrap();
        assert!(Arc::ptr_eq(&budget, &ibus_command_cache_budget()));
        assert_eq!(
            adapter.engine.command_cache_limit_bytes(),
            MAX_IBUS_CONTEXT_COMMAND_CACHE_BYTES
        );
        populate_cache(&mut adapter, &budget, baseline);

        adapter
            .replace_config(
                Config::parse("[[expansion]]\ntrigger=':one'\nreplacement='one'\n").unwrap(),
            )
            .unwrap();
        assert_eq!(budget.used_bytes(), baseline);
        assert!(Arc::ptr_eq(&budget, &ibus_command_cache_budget()));
        assert_eq!(
            adapter.engine.command_cache_limit_bytes(),
            MAX_IBUS_CONTEXT_COMMAND_CACHE_BYTES
        );
        assert!(Arc::ptr_eq(&budget, adapter.engine.command_cache_budget()));

        drop(adapter);

        let mut adapter = IbusEngineAdapter::with_validated_config(
            Arc::new(config().validate_snapshot().unwrap()),
            policy,
        );
        assert!(Arc::ptr_eq(&budget, &ibus_command_cache_budget()));
        assert_eq!(
            adapter.engine.command_cache_limit_bytes(),
            MAX_IBUS_CONTEXT_COMMAND_CACHE_BYTES
        );
        assert!(Arc::ptr_eq(&budget, adapter.engine.command_cache_budget()));

        populate_cache(&mut adapter, &budget, baseline);
        adapter.replace_validated_config(Arc::new(
            Config::parse("[[expansion]]\ntrigger=':two'\nreplacement='two'\n")
                .unwrap()
                .validate_snapshot()
                .unwrap(),
        ));
        assert_eq!(budget.used_bytes(), baseline);
        assert!(Arc::ptr_eq(&budget, adapter.engine.command_cache_budget()));

        for _ in 0..3 {
            adapter
                .replace_config(
                    Config::parse("[[expansion]]\ntrigger=':ok'\nreplacement='ok'\n").unwrap(),
                )
                .unwrap();
            assert!(Arc::ptr_eq(&budget, adapter.engine.command_cache_budget()));
            assert_eq!(
                adapter.engine.command_cache_limit_bytes(),
                MAX_IBUS_CONTEXT_COMMAND_CACHE_BYTES
            );
        }
    }

    /// Put an adapter in the state ibus-daemon leaves it in for an ordinary
    /// text field: focused, surrounding text supported, free-form content.
    fn focused(mut adapter: IbusEngineAdapter) -> IbusEngineAdapter {
        adapter
            .engine
            .set_compatibility_mode(wayexpand_core::CompatibilityMode::TrackedFocus);
        adapter.focus_in();
        adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
        adapter.set_content_type(0, 0);
        adapter.set_surrounding_text("", 0, 0);
        adapter
    }

    #[test]
    fn form_target_is_bound_to_the_focused_ibus_input_context() {
        let config = Config::parse(
            r#"[[expansion]]
trigger = ":incident"
replacement = "Incident {{field:hostname}}"
"#,
        )
        .unwrap();
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap());

        adapter.focus_in();
        adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
        adapter.set_content_type(0, 0);
        let without_context = adapter.engine().explain(":incident", IBUS_BACKEND_NAME);
        assert_eq!(
            without_context.suppressed_by().map(|check| check.name),
            Some("target identity"),
            "{}",
            without_context.render_text()
        );

        let context_path = "/org/freedesktop/IBus/Engine/WayExpand_42";
        adapter.focus_in_for_context(Some(context_path));
        adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
        adapter.set_content_type(0, 0);
        let focused = adapter.engine().explain(":incident", IBUS_BACKEND_NAME);
        assert!(focused.would_expand(), "{}", focused.render_text());
        assert!(focused.checks.iter().any(|check| {
            check.name == "replacement assurance"
                && check.status == wayexpand_core::CheckStatus::Pass
        }));
        assert!(focused.checks.iter().any(|check| {
            check.name == "target identity"
                && check.status == wayexpand_core::CheckStatus::Pass
                && check.detail.contains("exact original input target")
        }));

        adapter.focus_out();
        let blurred = adapter.engine().explain(":incident", IBUS_BACKEND_NAME);
        assert!(!blurred.would_expand(), "{}", blurred.render_text());
        assert!(blurred.checks.iter().any(|check| {
            check.name == "target identity" && check.status == wayexpand_core::CheckStatus::Fail
        }));
    }

    #[test]
    fn app_filter_requires_focus_bound_to_the_same_authenticated_gnome_window() {
        let config = Config::parse(
            r#"[[expansion]]
trigger = ";;ticket"
replacement = "Investigating this now."
app_filter = ["app_id_exact:org.gnome.TextEditor"]
"#,
        )
        .unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        adapter.focus_in_for_context(Some("/org/freedesktop/IBus/Engine/WayExpand/7"));

        let editor = WindowContext {
            app_id: Some("org.gnome.TextEditor".into()),
            title: None,
            instance_id: Some("mutter:42".into()),
        };
        adapter.bind_gnome_focus(Some(&editor));
        let allowed = adapter.engine().explain(";;ticket", IBUS_BACKEND_NAME);
        assert!(allowed.would_expand(), "{}", allowed.render_text());

        let elsewhere = WindowContext {
            app_id: Some("org.gnome.Terminal".into()),
            title: None,
            instance_id: Some("mutter:43".into()),
        };
        adapter.update_gnome_focus(Some(&elsewhere));
        let denied = adapter.engine().explain(";;ticket", IBUS_BACKEND_NAME);
        assert!(!denied.would_expand(), "{}", denied.render_text());

        adapter.update_gnome_focus(None);
        let unavailable = adapter.engine().explain(";;ticket", IBUS_BACKEND_NAME);
        assert!(!unavailable.would_expand(), "{}", unavailable.render_text());

        // Even the right app ID is insufficient if the Shell window identity
        // changed after IBus FocusIn; a fresh focus lifecycle is required.
        adapter.update_gnome_focus(Some(&editor));
        let stale_binding = adapter.engine().explain(";;ticket", IBUS_BACKEND_NAME);
        assert!(
            !stale_binding.would_expand(),
            "{}",
            stale_binding.render_text()
        );
    }

    #[test]
    fn ibus_does_not_yield_to_uncoordinated_raw_capture() {
        let config = Config::parse(
            r#"[settings]
raw_capture_apps = ["app_id_exact:org.mozilla.firefox"]
raw_capture_fallback_enabled = true

[[expansion]]
trigger = ";;browser"
replacement = "browser fallback"
"#,
        )
        .unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        adapter.focus_in_for_context(Some("/org/freedesktop/IBus/Engine/WayExpand/9"));

        let browser = WindowContext {
            app_id: Some("org.mozilla.firefox".into()),
            title: None,
            instance_id: Some("kwin:browser-window".into()),
        };
        adapter.bind_gnome_focus(Some(&browser));
        assert!(adapter.engine().raw_capture_app_owns_focus());
        let fallback_ready = Arc::new(EvdevFallbackReadiness::new(Arc::new(
            std::sync::atomic::AtomicU64::new(1),
        )));
        fallback_ready.update(true, 1);
        adapter.set_evdev_fallback_readiness(Arc::clone(&fallback_ready));
        assert!(!adapter.evdev_fallback_owns_focus());
        for character in ";;browser ".chars() {
            adapter.process_key_event(character as u32, 0, 0);
        }

        // A different verified client stays with IBus.
        let editor = WindowContext {
            app_id: Some("org.gnome.TextEditor".into()),
            title: None,
            instance_id: Some("kwin:editor-window".into()),
        };
        adapter.focus_in_for_context(Some("/org/freedesktop/IBus/Engine/WayExpand/9"));
        adapter.bind_gnome_focus(Some(&editor));
        assert!(!adapter.engine().raw_capture_app_owns_focus());

        // If focus identity is lost, IBus does not yield ownership based on a
        // stale app ID; the evdev route independently fails closed as well.
        adapter.update_gnome_focus(None);
        assert!(!adapter.engine().raw_capture_app_owns_focus());
    }

    #[test]
    fn listing_evdev_apps_alone_does_not_disable_ibus_matching() {
        let config = Config::parse(
            "[settings]\nraw_capture_apps = [\"app_id_exact:org.mozilla.firefox\"]\n",
        )
        .unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        adapter.focus_in_for_context(Some("/org/freedesktop/IBus/Engine/WayExpand/10"));
        let browser = WindowContext {
            app_id: Some("org.mozilla.firefox".into()),
            title: None,
            instance_id: Some("kwin:browser-window".into()),
        };
        adapter.bind_gnome_focus(Some(&browser));
        assert!(!adapter.engine().raw_capture_app_owns_focus());
    }

    #[test]
    fn browser_input_is_passed_through_to_the_scoped_evdev_matcher_once() {
        let config = Config::parse(
            r#"[settings]
raw_capture_apps = ["app_id_exact:org.mozilla.firefox"]
raw_capture_fallback_enabled = true

[[expansion]]
trigger = ";;browser"
replacement = "browser fallback"
"#,
        )
        .unwrap();
        let mut ibus = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config.clone()).unwrap(),
        ));
        ibus.focus_in_for_context(Some("/org/freedesktop/IBus/Engine/WayExpand/11"));
        ibus.set_capabilities(0);
        let browser = WindowContext {
            app_id: Some("org.mozilla.firefox".into()),
            title: None,
            instance_id: Some("kwin:browser-window".into()),
        };
        ibus.bind_gnome_focus(Some(&browser));

        let mut evdev = ExpansionEngine::new(config).unwrap();
        evdev.set_terminal_apps_only(true);
        evdev.process(InputEvent::WindowChanged(Some(browser)));
        let mut matched = Vec::new();
        for character in ";;browser ".chars() {
            let ibus_result = ibus.process_key_event(character as u32, 0, 0);
            assert!(!ibus_result.handled);
            assert!(ibus_result.actions.is_empty());
            let event = if character == ' ' {
                InputEvent::Delimiter(character)
            } else {
                InputEvent::Text(character.to_string())
            };
            matched.extend(evdev.process(event));
        }
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].trigger.as_ref(), ";;browser");
        assert_eq!(matched[0].insert.as_str(), "browser fallback");

        // If compositor focus identity disappears, neither route may keep
        // assigning input to the previous browser window.
        ibus.update_gnome_focus(None);
        evdev.process(InputEvent::WindowChanged(None));
        let mut unknown_matches = Vec::new();
        for character in ";;browser ".chars() {
            let ibus_result = ibus.process_key_event(character as u32, 0, 0);
            assert!(!ibus_result.handled);
            let event = if character == ' ' {
                InputEvent::Delimiter(character)
            } else {
                InputEvent::Text(character.to_string())
            };
            unknown_matches.extend(evdev.process(event));
        }
        assert!(unknown_matches.is_empty());
    }

    #[test]
    fn healthy_status_does_not_authorize_terminal_handoff() {
        let config = Config::parse(
            r#"[settings]
terminal_apps = ["app_id_exact:org.kde.konsole"]
raw_capture_fallback_enabled = true

[[expansion]]
trigger = ";;term"
replacement = "terminal fallback"
"#,
        )
        .unwrap();
        let mut ibus = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        ibus.focus_in_for_context(Some("/org/freedesktop/IBus/Engine/WayExpand/12"));
        let terminal = WindowContext {
            app_id: Some("org.kde.konsole".into()),
            title: None,
            instance_id: Some("kwin:terminal-window".into()),
        };
        ibus.bind_gnome_focus(Some(&terminal));
        let fallback_ready = Arc::new(EvdevFallbackReadiness::new(Arc::new(
            std::sync::atomic::AtomicU64::new(1),
        )));
        ibus.set_evdev_fallback_readiness(Arc::clone(&fallback_ready));
        assert!(ibus.engine().evdev_fallback_owns_focus());
        assert!(!ibus.evdev_fallback_owns_focus());
        fallback_ready.update(true, 1);
        assert!(fallback_ready.is_fresh());
        assert!(!ibus.evdev_fallback_owns_focus());
        // A successful health poll is monitoring evidence, not an ownership
        // acknowledgement. Setup keeps the complementary unit disabled.
    }

    /// Types `:incident`, which opens a form, lets a stand-in helper fill it
    /// in, and returns focus to the same context. `check` then runs with the
    /// result about to arrive.
    #[cfg(unix)]
    fn with_completed_form(check: impl FnOnce(&mut IbusEngineAdapter, &mut Client)) {
        use std::os::unix::fs::PermissionsExt;

        struct RestoreFormHelperEnv(Option<std::ffi::OsString>);
        impl Drop for RestoreFormHelperEnv {
            fn drop(&mut self) {
                if let Some(value) = self.0.take() {
                    std::env::set_var("WAYEXPAND_FORM_HELPER", value);
                } else {
                    std::env::remove_var("WAYEXPAND_FORM_HELPER");
                }
            }
        }

        let _env_lock = FORM_HELPER_ENV_LOCK.lock().unwrap();
        let helper = std::env::temp_dir().join(format!(
            "wayexpand-ibus-form-helper-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(
            &helper,
            "#!/bin/sh\nprintf '%s' '{\"field:hostname\":\"node-a\"}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _restore_env = RestoreFormHelperEnv(std::env::var_os("WAYEXPAND_FORM_HELPER"));
        std::env::set_var("WAYEXPAND_FORM_HELPER", &helper);

        let config = Config::parse(
            r#"[[expansion]]
trigger = ":incident"
replacement = "Incident {{field:hostname}}"

[[expansion]]
trigger = "sig"
replacement = "Regards"
match_mode = "word-boundary"
"#,
        )
        .unwrap();
        let context_path = "/org/freedesktop/IBus/Engine/WayExpand_form_test";
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap());
        adapter
            .engine_mut()
            .set_compatibility_mode(wayexpand_core::CompatibilityMode::TrackedFocus);
        assert_eq!(
            adapter.engine().compatibility_mode(),
            wayexpand_core::CompatibilityMode::TrackedFocus
        );
        adapter.focus_in_for_context(Some(context_path));
        adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
        adapter.set_content_type(0, 0);
        let mut client = Client::default();
        client.type_text(&mut adapter, ":incident");

        // Opening the helper temporarily moves focus away from the original
        // IBus context. The same context must be able to resume and receive
        // the result, while surrounding-text verification still guards the
        // actual replacement.
        adapter.focus_out();
        adapter.focus_in_for_context(Some(context_path));
        adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
        adapter.set_content_type(0, 0);

        check(&mut adapter, &mut client);
        drop(adapter);
        let _ = std::fs::remove_file(&helper);
    }

    #[cfg(unix)]
    #[test]
    fn form_completes_after_the_original_ibus_context_regains_focus() {
        with_completed_form(|adapter, client| {
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut replacement = Vec::new();
            while Instant::now() < deadline {
                adapter.set_surrounding_text(
                    &client.text(),
                    client.cursor as u32,
                    client.cursor as u32,
                );
                replacement = adapter.drain_completed_commands_for_test();
                if !replacement.is_empty() {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            assert!(
                replacement.iter().any(|action| matches!(
                    action,
                    IbusAction::CommitText(text) if text == "Incident node-a"
                )),
                "form completion was not delivered: {replacement:?}"
            );
            client.apply(&replacement);
            assert_eq!(client.text(), "Incident node-a");
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_form_result_leaves_unknown_text_before_the_cursor() {
        with_completed_form(|adapter, client| {
            // The application replaced its text while the form was open.
            client.text = "con".chars().collect();
            client.cursor = 3;
            let deadline = Instant::now() + Duration::from_secs(2);
            while adapter.last_replacement_state() != Some(IbusReplacementState::Refused) {
                assert!(Instant::now() < deadline, "the form result never arrived");
                adapter.set_surrounding_text("con", 3, 3);
                assert!(adapter.drain_completed_commands_for_test().is_empty());
                thread::sleep(Duration::from_millis(10));
            }
            client.type_text(adapter, "sig ");
            assert_eq!(client.text(), "consig ");
        });
    }

    /// A minimal IBus client. Like ibus-gtk it reports surrounding text before
    /// every key press, inserts keys the engine does not handle, and applies
    /// the engine's delete/commit actions to its own document.
    #[derive(Default)]
    pub(crate) struct Client {
        text: Vec<char>,
        cursor: usize,
    }

    impl Client {
        fn key(
            &mut self,
            adapter: &mut IbusEngineAdapter,
            keyval: u32,
            state: u32,
        ) -> IbusKeyResult {
            let text: String = self.text.iter().collect();
            adapter.set_surrounding_text(&text, self.cursor as u32, self.cursor as u32);
            let result = adapter.process_key_event(keyval, 0, state);
            if state & IBUS_RELEASE_MASK == 0 && !result.handled {
                if keyval == xkeysym::key::BackSpace {
                    if self.cursor > 0 {
                        self.cursor -= 1;
                        self.text.remove(self.cursor);
                    }
                } else if let Some(character) = keysym_to_char(keyval) {
                    self.text.insert(self.cursor, character);
                    self.cursor += 1;
                }
            }
            self.apply(&result.actions);
            if result.handled {
                adapter.output_succeeded();
            }
            result
        }

        pub(crate) fn type_text(
            &mut self,
            adapter: &mut IbusEngineAdapter,
            text: &str,
        ) -> Vec<IbusAction> {
            text.chars()
                .flat_map(|character| self.key(adapter, character as u32, 0).actions)
                .collect()
        }

        fn apply(&mut self, actions: &[IbusAction]) {
            for action in actions {
                match action {
                    IbusAction::DeleteSurroundingText { nchars } => {
                        let start = self.cursor - *nchars as usize;
                        self.text.drain(start..self.cursor);
                        self.cursor = start;
                    }
                    IbusAction::CommitText(text) => {
                        for character in text.chars() {
                            self.text.insert(self.cursor, character);
                            self.cursor += 1;
                        }
                    }
                    IbusAction::UpdatePreedit(_) => {}
                }
            }
        }

        pub(crate) fn text(&self) -> String {
            self.text.iter().collect()
        }
    }

    fn adapter() -> IbusEngineAdapter {
        let config: Config = toml::from_str(
            r#"[settings]
compatibility_mode = "tracked-focus"

[[expansion]]
trigger = ":sig"
replacement = "sigtext"
"#,
        )
        .unwrap();
        focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ))
    }

    #[test]
    fn matches_longer_than_a_literal_trigger_are_confirmed_with_a_larger_buffer() {
        // The engine can match 151 characters with a 512-character buffer;
        // the surrounding-text window must keep that much to confirm it.
        let config: Config = toml::from_str(
            r#"[settings]
compatibility_mode = "tracked-focus"
max_buffer_chars = 512

[[expansion]]
trigger = 'a{150}x'
match_mode = "regex"
replacement = "Expanded"
"#,
        )
        .unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        let mut client = Client::default();
        let typed = format!("{}x", "a".repeat(150));
        client.type_text(&mut adapter, &format!("start {typed}"));
        assert_eq!(client.text(), "start Expanded");
    }

    #[test]
    fn regex_triggers_expand_in_fields_with_surrounding_text() {
        let config: Config = toml::from_str(
            r#"[settings]
compatibility_mode = "tracked-focus"
ibus_terminal_preedit = true

[[expansion]]
trigger = '[0-9]'
match_mode = "regex"
replacement = "NUMBER"
"#,
        )
        .unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
        let mut client = Client::default();
        client.type_text(&mut adapter, "a5");
        assert_eq!(client.text(), "aNUMBER");
    }

    #[test]
    fn a_reload_resizes_the_surrounding_text_window_without_a_new_report() {
        let toml = |buffer: usize| {
            format!(
                "[settings]\ncompatibility_mode = \"tracked-focus\"\nmax_buffer_chars = {buffer}\n\n[[expansion]]\ntrigger = 'a{{150}}x'\nmatch_mode = \"regex\"\nreplacement = \"Expanded\"\n"
            )
        };
        for path in ["replace_config", "replace_validated_config"] {
            let reload = |adapter: &mut IbusEngineAdapter, buffer: usize| {
                let config = Config::parse(&toml(buffer)).unwrap();
                if path == "replace_config" {
                    adapter.replace_config(config).unwrap();
                } else {
                    adapter.replace_validated_config(Arc::new(config.validate_snapshot().unwrap()));
                }
            };
            // 128 -> 512: the client reports its text once, before the
            // reload, and never again; the adapter tracks its own commits.
            let mut adapter = focused(IbusEngineAdapter::new(
                ExpansionEngine::new(Config::parse(&toml(128)).unwrap()).unwrap(),
            ));
            adapter.set_surrounding_text("start ", 6, 6);
            reload(&mut adapter, 512);
            let mut document = String::from("start ");
            for character in format!("{}x", "a".repeat(150)).chars() {
                let result = adapter.process_key_event(character as u32, 0, 0);
                assert!(result.handled, "{path}");
                for action in &result.actions {
                    match action {
                        IbusAction::DeleteSurroundingText { nchars } => {
                            for _ in 0..*nchars {
                                document.pop();
                            }
                        }
                        IbusAction::CommitText(text) => document.push_str(text.as_str()),
                        IbusAction::UpdatePreedit(_) => {}
                    }
                }
                adapter.output_succeeded();
            }
            assert_eq!(document, "start Expanded", "{path}: 128 -> 512");

            // 512 -> 128: retention shrinks at once.
            let mut adapter = focused(IbusEngineAdapter::new(
                ExpansionEngine::new(Config::parse(&toml(512)).unwrap()).unwrap(),
            ));
            let text = "b".repeat(600);
            adapter.set_surrounding_text(&text, 600, 600);
            let surrounding = adapter.surrounding.as_ref().unwrap();
            assert!(surrounding.ends_with_at_cursor(&"b".repeat(513)), "{path}");
            reload(&mut adapter, 128);
            let surrounding = adapter.surrounding.as_ref().unwrap();
            assert!(surrounding.ends_with_at_cursor(&"b".repeat(129)), "{path}");
            assert!(
                !surrounding.ends_with_at_cursor(&"b".repeat(130)),
                "{path}: 512 -> 128 kept the larger window"
            );
        }
    }

    #[test]
    fn default_policy_refuses_non_atomic_replacement() {
        let config: Config =
            toml::from_str("[[expansion]]\ntrigger = \":sig\"\nreplacement = \"sigtext\"\n")
                .unwrap();
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap());
        adapter.focus_in();
        adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
        adapter.set_content_type(0, 0);
        let mut client = Client::default();
        client.type_text(&mut adapter, ":sig");
        assert_eq!(client.text(), ":sig");
        assert_eq!(adapter.last_expansion_outcome(), None);
    }

    #[test]
    fn control_characters_other_than_line_breaks_and_tabs_are_never_committed() {
        // C0 (ESC, BEL), DEL and C1 (NEL, CSI): none may reach a field,
        // and a refusal leaves the trigger untouched.
        for escaped in ["\\u001b", "\\u0007", "\\u007f", "\\u0085", "\\u009b"] {
            let config = Config::parse(&format!(
                "[settings]\ncompatibility_mode = \"tracked-focus\"\n[[expansion]]\ntrigger = \":esc\"\nreplacement = \"a{escaped}b\"\n",
            ))
            .unwrap();
            let mut adapter = focused(IbusEngineAdapter::new(
                ExpansionEngine::new(config).unwrap(),
            ));
            adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
            adapter.set_content_type(0, 0);
            let mut client = Client::default();
            let actions = client.type_text(&mut adapter, ":esc");
            assert_eq!(client.text(), ":esc", "{escaped}");
            assert!(
                !actions
                    .iter()
                    .any(|action| matches!(action, IbusAction::DeleteSurroundingText { .. })),
                "{escaped} deleted the trigger"
            );
        }
    }

    #[test]
    fn long_nonatomic_replacement_is_refused_before_deleting_the_trigger() {
        let config = Config::parse(
            "[settings]\nibus_commit_max_chars = 8\n\n\
                 [[expansion]]\ntrigger = \":sig\"\nreplacement = \"123456789\"\n",
        )
        .unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        let mut client = Client::default();
        let actions = client.type_text(&mut adapter, ":sig");

        assert_eq!(client.text(), ":sig");
        assert!(!actions
            .iter()
            .any(|action| matches!(action, IbusAction::DeleteSurroundingText { .. })));
        assert_eq!(adapter.last_expansion_outcome(), None);
    }

    #[test]
    fn failed_signal_sequence_does_not_commit_expansion_accounting() {
        let mut adapter = adapter();
        let mut client = Client::default();
        client.type_text(&mut adapter, ":si");
        let text = client.text();
        adapter.set_surrounding_text(&text, 3, 3);
        let result = adapter.process_key_event('g' as u32, 0, 0);
        assert!(matches!(
            result.actions.first(),
            Some(IbusAction::DeleteSurroundingText { .. })
        ));
        // Model the D-Bus failure after DeleteSurroundingText but before
        // CommitText: the host cannot claim the expansion was applied.
        let failed_after_delete = result.actions.len() > 1;
        assert!(failed_after_delete);
        assert_eq!(
            adapter.last_replacement_state(),
            Some(IbusReplacementState::Prepared)
        );
        adapter.output_failed();
        assert_eq!(
            adapter.last_replacement_state(),
            Some(IbusReplacementState::PartialUnknown)
        );
        assert_eq!(
            adapter.last_expansion_outcome(),
            Some(IbusExpansionOutcome::UnknownPartialEmission)
        );
        let undo = wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap();
        assert!(adapter.engine().prepare_undo(&undo).is_none());

        // Ordinary IBus Enable must not resume matching on the document that
        // may have observed only the deletion half of the signal sequence.
        // Recovery requires a fresh focus lifecycle, never an automatic
        // retry of this uncertain replacement.
        adapter.enable();
        assert!(!adapter.process_key_event(':' as u32, 0, 0).handled);
        assert_eq!(
            adapter.last_expansion_outcome(),
            Some(IbusExpansionOutcome::UnknownPartialEmission)
        );
    }

    #[test]
    fn component_file_detection_is_independent_of_ibus_registry_refresh() {
        let root =
            std::env::temp_dir().join(format!("wayexpand-ibus-component-{}", std::process::id()));
        let component_dir = root.join("ibus/component");
        std::fs::create_dir_all(&component_dir).unwrap();
        assert!(!component_file_present_in(std::slice::from_ref(
            &component_dir
        )));
        std::fs::write(component_dir.join("wayexpand-ibus.xml"), "<component/>").unwrap();
        assert!(
            component_file_present_in(std::slice::from_ref(&component_dir)),
            "packaged manifest name must be recognized"
        );
        std::fs::remove_file(component_dir.join("wayexpand-ibus.xml")).unwrap();
        std::fs::write(component_dir.join("wayexpand.xml"), "<component/>").unwrap();
        assert!(component_file_present_in(std::slice::from_ref(
            &component_dir
        )));
        std::fs::remove_dir_all(root).unwrap();
    }

    fn boundary_adapter() -> IbusEngineAdapter {
        let config: Config = toml::from_str(
            r#"[settings]
undo_chord = "Ctrl+Z"

[[expansion]]
trigger = ":sig"
replacement = "sigtext"
match_mode = "word-boundary"
"#,
        )
        .unwrap();
        focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ))
    }

    fn policy_adapter(policy: OrganizationPolicy) -> IbusEngineAdapter {
        let config: Config = toml::from_str(
            r#"[[expansion]]
trigger = ":sig"
replacement = "sigtext"
"#,
        )
        .unwrap();
        focused(
            IbusEngineAdapter::with_policy(ExpansionEngine::new(config).unwrap(), policy).unwrap(),
        )
    }

    /// The character that completes a word-boundary trigger can be a trigger
    /// itself; each key still types one replacement.
    #[test]
    fn a_boundary_character_that_is_a_trigger_does_not_type_past_itself() {
        let config = Config::parse(
            "[[expansion]]\ntrigger = 'brb'\nreplacement = 'back'\n\
             match_mode = 'word-boundary'\n\
             [[expansion]]\ntrigger = '~'\nreplacement = 'approx'\n",
        )
        .unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        let mut document = String::new();
        for character in "brb~ ".chars() {
            let result = adapter.process_key_event(character as u32, 0, 0);
            adapter.output_succeeded();
            for action in &result.actions {
                match action {
                    IbusAction::DeleteSurroundingText { nchars } => {
                        for _ in 0..*nchars {
                            document.pop();
                        }
                    }
                    IbusAction::CommitText(text) => document.push_str(text),
                    IbusAction::UpdatePreedit(_) => unreachable!(),
                }
            }
            if !result.handled {
                document.push(character);
            }
        }
        assert_eq!(document, "backapprox ");
    }

    #[test]
    fn administrator_absolute_command_policy_rejects_relative_programs() {
        let config = Config::parse(
            r#"
            [[expansion]]
            trigger = ":cmd"
            replacement = ""
            [expansion.command]
            program = "printf"
            args = ["ok"]
            "#,
        )
        .unwrap();
        let engine = ExpansionEngine::new(config).unwrap();
        let policy = OrganizationPolicy {
            safe_mode: true,
            require_absolute_commands: true,
            ..OrganizationPolicy::default()
        };

        assert!(matches!(
            IbusEngineAdapter::with_policy(engine, policy),
            Err(wayexpand_core::ConfigError::InvalidCommand { .. })
        ));
    }

    #[test]
    fn ibus_disables_commands_even_in_audit_mode() {
        let config = Config::parse(
            r#"
            [[expansion]]
            trigger = ":cmd"
            replacement = ""
            [expansion.command]
            program = "printf"
            args = ["audit-ok"]
            "#,
        )
        .unwrap();
        let policy = OrganizationPolicy {
            safe_mode: false,
            require_absolute_commands: true,
            ..OrganizationPolicy::default()
        };
        let mut adapter =
            IbusEngineAdapter::with_policy(ExpansionEngine::new(config).unwrap(), policy).unwrap();
        assert!(adapter.engine().direct_commands_disabled());

        let mut key_actions = Vec::new();
        for character in ":cmd".chars() {
            key_actions.extend(adapter.process_key_event(character as u32, 0, 0).actions);
        }
        assert!(key_actions.iter().all(|action| matches!(
            action,
            IbusAction::CommitText(text) if text.chars().count() == 1
        )));
        assert!(adapter.drain_completed_commands_for_test().is_empty());
    }

    #[test]
    fn ibus_keeps_managed_actions_enabled_behind_the_broker_boundary() {
        let config = Config::parse(
            r#"
            [[expansion]]
            trigger = ":action"
            replacement = ""
            [expansion.command]
            action = "cluster-status"
            timeout_ms = 3000
            "#,
        )
        .unwrap();
        let adapter = IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap());
        assert!(adapter.engine().direct_commands_disabled());
        assert!(!adapter.engine().commands_disabled());
    }

    #[cfg(unix)]
    #[test]
    fn command_backed_expansions_are_not_started_by_ibus() {
        let config = Config::parse(
            r#"
            [[expansion]]
            trigger = ":slow"
            replacement = ""
            [expansion.command]
            program = "/bin/sh"
            args = ["-c", "sleep 0.4; printf done"]
            timeout_ms = 1000
            "#,
        )
        .unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        let started = Instant::now();
        let mut key_actions = Vec::new();
        for character in ":slow".chars() {
            key_actions.extend(adapter.process_key_event(character as u32, 0, 0).actions);
        }
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "IBus key processing waited for the child process"
        );
        assert!(key_actions.contains(&IbusAction::CommitText("w".into())));

        assert!(adapter.drain_completed_commands_for_test().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn deferred_command_output_over_organization_limit_is_not_committed() {
        let marker = std::env::temp_dir().join(format!(
            "wayexpand-ibus-policy-output-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&marker);
        let command = format!(
            "printf completed > '{}'; yes x | head -c 257",
            marker.display()
        );
        let config = Config::parse(&format!(
            r#"
            [[expansion]]
            trigger = ":large"
            replacement = ""
            [expansion.command]
            program = "/bin/sh"
            args = ["-c", "{command}"]
            timeout_ms = 1000
            "#
        ))
        .unwrap();
        let policy = OrganizationPolicy {
            safe_mode: true,
            max_replacement_size: 256,
            ..OrganizationPolicy::default()
        };
        let mut adapter =
            IbusEngineAdapter::with_policy(ExpansionEngine::new(config).unwrap(), policy).unwrap();
        assert!(adapter.engine_mut().enable_async_commands());

        let mut actions = Vec::new();
        for character in ":large".chars() {
            actions.extend(adapter.process_key_event(character as u32, 0, 0).actions);
        }

        actions.extend(adapter.drain_completed_commands_for_test());
        thread::sleep(Duration::from_millis(20));
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, IbusAction::CommitText(text) if text.len() > 1)),
            "command output must not be committed by IBus"
        );
        assert!(
            !marker.exists(),
            "IBus must not spawn command-backed expansions"
        );
        let _ = std::fs::remove_file(marker);
    }

    #[test]
    fn async_workers_are_lazy_and_follow_the_active_config_generation() {
        let text_config =
            Config::parse("[[expansion]]\ntrigger = ':hello'\nreplacement = 'hello'\n").unwrap();
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(text_config).unwrap());
        assert!(!adapter.engine().async_commands_enabled());
        assert_eq!(adapter.engine().command_metrics().command_worker_threads, 0);
        assert_eq!(adapter.engine().command_metrics().hotkey_worker_threads, 0);

        let command_config = Config::parse(
            "[[expansion]]\ntrigger = ':cmd'\nreplacement = ''\n\
             [expansion.command]\nprogram = '/usr/bin/true'\nargs = []\n",
        )
        .unwrap();
        adapter.replace_config(command_config).unwrap();
        assert!(adapter.engine().async_commands_enabled());
        let metrics = adapter.engine().command_metrics();
        assert_eq!(metrics.command_worker_threads, 4);
        assert_eq!(metrics.hotkey_worker_threads, 1);

        adapter
            .replace_config(
                Config::parse("[[expansion]]\ntrigger = ':hello'\nreplacement = 'hello'\n")
                    .unwrap(),
            )
            .unwrap();
        assert!(!adapter.engine().async_commands_enabled());
        let metrics = adapter.engine().command_metrics();
        assert_eq!(metrics.command_worker_threads, 0);
        assert_eq!(metrics.hotkey_worker_threads, 0);
    }

    #[cfg(unix)]
    #[test]
    fn audit_mode_logs_but_commits_async_output_over_organization_limit() {
        let config = Config::parse(
            r#"
            [[expansion]]
            trigger = ":large"
            replacement = ""
            match_mode = "word-boundary"
            [expansion.command]
            program = "/bin/sh"
            args = ["-c", "yes x | head -c 257"]
            timeout_ms = 1000
            "#,
        )
        .unwrap();
        let policy = OrganizationPolicy {
            safe_mode: false,
            max_replacement_size: 256,
            ..OrganizationPolicy::default()
        };
        let mut adapter =
            IbusEngineAdapter::with_policy(ExpansionEngine::new(config).unwrap(), policy).unwrap();

        for character in ":large".chars() {
            adapter.process_key_event(character as u32, 0, 0);
        }
        let actions = adapter.process_key_event(' ' as u32, 0, 0).actions;
        assert!(actions.iter().all(|action| !matches!(
            action,
            IbusAction::CommitText(text) if text.len() > 1
        )));
        assert!(adapter.drain_completed_commands_for_test().is_empty());
    }

    #[test]
    fn ordinary_text_is_committed_immediately() {
        let mut adapter = adapter();
        let result = adapter.process_key_event('a' as u32, 0, 0);
        assert!(result.handled);
        assert_eq!(result.actions, vec![IbusAction::CommitText("a".into())]);
    }

    #[test]
    fn trigger_is_deleted_and_replacement_committed() {
        let mut adapter = adapter();
        let mut client = Client::default();
        client.type_text(&mut adapter, "x");
        let actions = client.type_text(&mut adapter, ":sig");
        // The final `g` is consumed and never reaches the client, so only
        // `:si` is deleted. Deleting four would also remove the user's `x`.
        assert_eq!(
            &actions[actions.len() - 2..],
            &[
                IbusAction::DeleteSurroundingText { nchars: 3 },
                IbusAction::CommitText("sigtext".into())
            ]
        );
        assert_eq!(client.text(), "xsigtext");
    }

    #[test]
    fn unicode_keysym_forms_are_committed_without_loss() {
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(
                Config::parse(
                    r#"[[expansion]]
trigger = ":東京😀"
replacement = "世界 🌍"
"#,
                )
                .unwrap(),
            )
            .unwrap(),
        ));

        // IBus uses the X11 Unicode keysym form for code points outside the
        // legacy Latin-1 range: 0x01000000 + the scalar value.
        let unicode_keysym = |character: char| 0x0100_0000 + character as u32;
        let mut client = Client::default();
        let mut actions = Vec::new();
        for character in ":東京😀".chars() {
            let keyval = if character.is_ascii() {
                character as u32
            } else {
                unicode_keysym(character)
            };
            actions.extend(client.key(&mut adapter, keyval, 0).actions);
        }

        assert_eq!(
            actions,
            vec![
                IbusAction::CommitText("東".into()),
                IbusAction::CommitText("京".into()),
                IbusAction::DeleteSurroundingText { nchars: 3 },
                IbusAction::CommitText("世界 🌍".into()),
            ]
        );
        assert_eq!(client.text(), "世界 🌍");
    }

    #[test]
    fn invalid_unicode_keysym_is_not_committed() {
        let mut adapter = adapter();
        let result = adapter.process_key_event(0x0100_0000 + 0x11_0000, 0, 0);
        assert_eq!(result, IbusKeyResult::default());
    }

    #[test]
    fn synchronous_ibus_emission_is_unverified_and_does_not_create_undo() {
        let config: Config = toml::from_str(
            r#"
            [settings]
            undo_chord = "Ctrl+Z"

            [[expansion]]
            trigger = ":sig"
            replacement = "sigtext"
            "#,
        )
        .unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        Client::default().type_text(&mut adapter, ":sig");

        assert_eq!(
            adapter.last_expansion_outcome(),
            Some(IbusExpansionOutcome::EmittedUnverified)
        );
        assert_eq!(
            adapter.last_replacement_state(),
            Some(IbusReplacementState::Emitted)
        );
        assert!(adapter
            .engine()
            .prepare_undo(&wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap())
            .is_none());
    }

    #[test]
    fn bundled_sample_snippets_expand_with_default_ibus_limits() {
        // A fresh install with compatibility consent: the shipped examples
        // are longer than the keystroke limit but must still expand here.
        let config = Config::parse(include_str!("../../../expansions.toml")).unwrap();
        assert_eq!(
            config.settings.keystroke_max_chars,
            wayexpand_core::DEFAULT_KEYSTROKE_MAX_CHARS
        );
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        let mut client = Client::default();
        client.type_text(&mut adapter, ";;hello");
        assert_eq!(client.text(), "Hello from Wayland!");
    }

    #[test]
    fn replacements_over_the_ibus_commit_limit_are_refused() {
        let config = Config::parse(
            "[settings]\nibus_commit_max_chars = 5\n\n\
             [[expansion]]\ntrigger = ':long'\nreplacement = 'too long'\n\n\
             [[expansion]]\ntrigger = ':ok'\nreplacement = 'fine'\n",
        )
        .unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        let mut client = Client::default();

        client.type_text(&mut adapter, ":long");
        assert_eq!(client.text(), ":long");
        client.type_text(&mut adapter, " :ok");
        assert_eq!(client.text(), ":long fine");
    }

    /// A refused trigger stays in the document, so the next word-boundary
    /// trigger typed straight after it is the end of a longer word.
    #[test]
    fn a_refused_replacement_is_not_a_word_boundary() {
        const CONFIG: &str = "[settings]\nibus_commit_max_chars = 8\n\n\
             [[expansion]]\ntrigger = 'zz'\nreplacement = 'much too long'\n\n\
             [[expansion]]\ntrigger = 'long'\nreplacement = 'much too long'\n\
             match_mode = 'word-boundary'\n\n\
             [[expansion]]\ntrigger = 'sig'\nreplacement = 'Regards'\n\
             match_mode = 'word-boundary'\n";
        for (typed, expected) in [
            ("zzsig ", "zzsig "),
            ("zz sig ", "zz Regards "),
            // The delimiter that completed the refused trigger is a boundary.
            ("long sig ", "long Regards "),
        ] {
            let mut adapter = focused(IbusEngineAdapter::new(
                ExpansionEngine::new(Config::parse(CONFIG).unwrap()).unwrap(),
            ));
            let mut client = Client::default();
            client.type_text(&mut adapter, typed);
            assert_eq!(client.text(), expected);
        }
    }

    #[test]
    fn cursor_placeholder_snippets_are_refused_not_misplaced() {
        let config = Config::parse(
            "[[expansion]]\ntrigger = ':ssh'\nreplacement = 'ssh {{cursor}} -p 2222'\n\n\
             [[expansion]]\ntrigger = ':end'\nreplacement = 'done{{cursor}}'\n",
        )
        .unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        let mut client = Client::default();
        client.type_text(&mut adapter, ":ssh");
        assert_eq!(client.text(), ":ssh");
        // A cursor at the end needs no movement and still expands.
        client.type_text(&mut adapter, " :end");
        assert_eq!(client.text(), ":ssh done");
    }

    #[test]
    fn shift_inside_a_trigger_keeps_the_surrounding_text_model() {
        let config =
            Config::parse("[[expansion]]\ntrigger = ';H'\nreplacement = 'Hello'\n").unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        // The client reports its text once, before Shift; it sends nothing
        // more until the replacement.
        if adapter.process_key_event(';' as u32, 0, 0).handled {
            adapter.output_succeeded();
        }
        adapter.set_surrounding_text(";", 1, 1);
        assert!(
            !adapter
                .process_key_event(xkeysym::key::Shift_L, 0, 0)
                .handled
        );
        let result = adapter.process_key_event('H' as u32, 0, 1);

        assert!(result
            .actions
            .contains(&IbusAction::CommitText("Hello".into())));
    }

    #[test]
    fn repeated_content_type_keeps_a_partial_trigger() {
        let config =
            Config::parse("[[expansion]]\ntrigger = ':sig'\nreplacement = 'Regards'\n").unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        let mut client = Client::default();
        client.type_text(&mut adapter, ":si");
        adapter.set_content_type(0, 0);
        client.type_text(&mut adapter, "g");
        assert_eq!(client.text(), "Regards");
    }

    #[test]
    fn sensitive_fields_do_not_retain_surrounding_text() {
        let config =
            Config::parse("[[expansion]]\ntrigger = ':sig'\nreplacement = 'Regards'\n").unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        adapter.set_surrounding_text("hunter2", 7, 7);
        assert!(adapter.surrounding.is_some());
        // Password purpose.
        adapter.set_content_type(8, 0);
        assert!(adapter.surrounding.is_none());
        adapter.set_surrounding_text("hunter2", 7, 7);
        assert!(adapter.surrounding.is_none());
        assert!(!format!("{:?}", SurroundingText::new("hunter2", 7, 7, 129)).contains("hunter"));
    }

    #[test]
    fn delimiter_is_reinserted_with_the_replacement() {
        let mut adapter = boundary_adapter();
        let mut client = Client::default();
        let actions = client.type_text(&mut adapter, ":sig ");
        assert_eq!(
            &actions[actions.len() - 2..],
            &[
                IbusAction::DeleteSurroundingText { nchars: 4 },
                IbusAction::CommitText("sigtext ".into())
            ]
        );
        assert_eq!(client.text(), "sigtext ");
        assert!(adapter
            .engine()
            .prepare_undo(&wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap())
            .is_none());
    }

    #[cfg(unix)]
    #[test]
    fn command_backed_word_boundary_is_forwarded_without_execution() {
        let config: Config = toml::from_str(
            r#"[settings]
undo_chord = "Ctrl+Z"

[[expansion]]
trigger = ":sig"
replacement = ""
match_mode = "word-boundary"
[expansion.command]
program = "/bin/sh"
args = ["-c", "printf sigtext"]
timeout_ms = 1000
"#,
        )
        .unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));

        let typed_actions = Client::default().type_text(&mut adapter, ":sig ");
        assert!(!typed_actions
            .iter()
            .any(|action| matches!(action, IbusAction::DeleteSurroundingText { .. })));
        assert!(!typed_actions.iter().any(|action| matches!(
            action,
            IbusAction::CommitText(text) if text.contains("sigtext")
        )));
        assert!(adapter.drain_completed_commands_for_test().is_empty());
    }

    #[test]
    fn printable_key_release_is_not_committed() {
        let mut adapter = adapter();

        assert_eq!(
            adapter.process_key_event('a' as u32, 0, IBUS_RELEASE_MASK),
            IbusKeyResult::default()
        );
    }

    #[test]
    fn trigger_key_release_does_not_advance_matcher() {
        let mut adapter = adapter();
        let mut client = Client::default();

        client.type_text(&mut adapter, ":si");
        assert_eq!(
            client.key(&mut adapter, 'i' as u32, IBUS_RELEASE_MASK),
            IbusKeyResult::default()
        );

        let result = client.key(&mut adapter, 'g' as u32, 0);
        assert_eq!(
            result.actions,
            vec![
                IbusAction::DeleteSurroundingText { nchars: 3 },
                IbusAction::CommitText("sigtext".into())
            ]
        );
        assert_eq!(client.text(), "sigtext");
    }

    #[test]
    fn modifier_key_release_does_not_reset_valid_buffer() {
        const CONTROL_MASK: u32 = 1 << 2;
        let mut adapter = adapter();
        let mut client = Client::default();

        client.type_text(&mut adapter, ":si");
        assert_eq!(
            client.key(
                &mut adapter,
                xkeysym::key::Control_L,
                CONTROL_MASK | IBUS_RELEASE_MASK
            ),
            IbusKeyResult::default()
        );

        let result = client.key(&mut adapter, 'g' as u32, 0);
        assert!(result
            .actions
            .contains(&IbusAction::CommitText("sigtext".into())));
    }

    #[test]
    fn super_modifiers_do_not_consume_printable_shortcuts() {
        const MOD4_MASK: u32 = 1 << 6;
        const IBUS_SUPER_MASK: u32 = 1 << 26;

        for state in [MOD4_MASK, IBUS_SUPER_MASK] {
            let mut adapter = adapter();
            let result = adapter.process_key_event('a' as u32, 0, state);
            assert_eq!(result, IbusKeyResult::default());
        }
    }

    #[test]
    fn modifier_levels_do_not_consume_boundary_shortcuts() {
        const MOD3_MASK: u32 = 1 << 5;
        const MOD4_MASK: u32 = 1 << 6;
        const MOD5_MASK: u32 = 1 << 7;

        for state in [MOD3_MASK, MOD4_MASK] {
            let mut adapter = boundary_adapter();
            for character in ":sig".chars() {
                adapter.process_key_event(character as u32, 0, 0);
            }
            assert_eq!(
                adapter.process_key_event(' ' as u32, 0, state),
                IbusKeyResult::default()
            );
            assert_eq!(
                adapter.process_key_event('g' as u32, 0, 0).actions,
                vec![IbusAction::CommitText("g".into())]
            );
        }

        let mut altgr_adapter = boundary_adapter();
        let mut client = Client::default();
        client.type_text(&mut altgr_adapter, ":sig");
        assert_eq!(
            client
                .key(&mut altgr_adapter, ' ' as u32, MOD5_MASK)
                .actions,
            vec![
                IbusAction::DeleteSurroundingText { nchars: 4 },
                IbusAction::CommitText("sigtext ".into())
            ]
        );
    }

    #[test]
    fn engine_instances_do_not_share_matcher_state() {
        let mut first = adapter();
        let mut second = adapter();
        let mut first_client = Client::default();

        first_client.type_text(&mut first, ":si");

        // A second input context must not inherit the first context's partial
        // trigger. Its ordinary key is committed unchanged.
        let isolated = Client::default().key(&mut second, 'g' as u32, 0);
        assert_eq!(isolated.actions, vec![IbusAction::CommitText("g".into())]);

        let completed = first_client.key(&mut first, 'g' as u32, 0);
        assert!(completed
            .actions
            .contains(&IbusAction::CommitText("sigtext".into())));
    }

    #[test]
    fn safe_organization_policy_blocks_disallowed_ibus_expansion() {
        let mut adapter = policy_adapter(OrganizationPolicy {
            safe_mode: true,
            allowed_backends: vec!["libei".into()],
            ..Default::default()
        });
        let mut client = Client::default();
        let actions = client.type_text(&mut adapter, ":sig");
        assert_eq!(actions.last(), Some(&IbusAction::CommitText("g".into())));
        assert_eq!(client.text(), ":sig");
    }

    #[test]
    fn audit_organization_policy_allows_but_reports_disallowed_ibus_expansion() {
        let mut adapter = policy_adapter(OrganizationPolicy {
            safe_mode: false,
            allowed_backends: vec!["libei".into()],
            ..Default::default()
        });
        let mut client = Client::default();
        client.type_text(&mut adapter, ":sig");
        assert_eq!(client.text(), "sigtext");
    }

    #[test]
    fn input_method_v2_allowance_does_not_permit_ibus() {
        let mut adapter = policy_adapter(OrganizationPolicy {
            safe_mode: true,
            allowed_backends: vec!["input-method-v2".into()],
            ..Default::default()
        });
        let mut client = Client::default();
        client.type_text(&mut adapter, ":sig");
        assert_eq!(client.text(), ":sig");

        let mut adapter = policy_adapter(OrganizationPolicy {
            safe_mode: true,
            allowed_backends: vec!["input-method-v2".into(), "ibus".into()],
            ..Default::default()
        });
        let mut client = Client::default();
        client.type_text(&mut adapter, ":sig");
        assert_eq!(client.text(), "sigtext");
    }

    #[test]
    fn safe_mode_atomic_replace_requirement_disables_ibus() {
        let mut adapter = policy_adapter(OrganizationPolicy {
            safe_mode: true,
            require_atomic_replace: true,
            ..Default::default()
        });
        assert!(adapter.capability_block().is_some());
        let result = adapter.process_key_event('a' as u32, 0, 0);
        assert_eq!(result, IbusKeyResult::default());

        // Audit mode reports the gap but keeps the route usable.
        let mut adapter = policy_adapter(OrganizationPolicy {
            safe_mode: false,
            require_atomic_replace: true,
            ..Default::default()
        });
        assert!(adapter.capability_block().is_none());
        let mut client = Client::default();
        client.type_text(&mut adapter, ":sig");
        assert_eq!(client.text(), "sigtext");
    }

    #[test]
    fn sensitive_focus_requirement_is_met_by_content_types() {
        let adapter = policy_adapter(OrganizationPolicy {
            safe_mode: true,
            require_sensitive_focus: true,
            ..Default::default()
        });
        assert!(adapter.capability_block().is_none());
    }

    #[test]
    fn exclusive_capture_requirement_accepts_ibus_capture() {
        let adapter = policy_adapter(OrganizationPolicy {
            safe_mode: true,
            require_exclusive_capture: true,
            ..Default::default()
        });
        assert!(adapter.capability_block().is_none());
    }

    #[test]
    fn ibus_route_does_not_claim_atomic_replacement() {
        assert!(!injector_capabilities().atomic_replace);
        assert_eq!(
            injector_capabilities().replacement_guarantee,
            wayexpand_core::ReplacementGuarantee::VerifiedSurroundingText
        );
    }

    fn unfocused_adapter() -> IbusEngineAdapter {
        let config: Config =
            toml::from_str("[[expansion]]\ntrigger = \":sig\"\nreplacement = \"sigtext\"\n")
                .unwrap();
        IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap())
    }

    #[test]
    fn capture_is_off_until_a_content_type_arrives() {
        let mut adapter = unfocused_adapter();
        assert!(adapter.engine().is_sensitive_focus());
        adapter.focus_in();
        adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
        // A key that arrives before SetContentType passes through untouched.
        assert_eq!(
            adapter.process_key_event('a' as u32, 0, 0),
            IbusKeyResult::default()
        );
        adapter.set_content_type(0, 0);
        assert!(!adapter.engine().is_sensitive_focus());
        assert!(adapter.process_key_event('a' as u32, 0, 0).handled);
    }

    #[test]
    fn sensitive_content_types_and_hints_disable_capture() {
        const PASSWORD: u32 = 8;
        const PIN: u32 = 9;
        const TERMINAL: u32 = 10;
        const DATETIME: u32 = 13;
        const UNKNOWN: u32 = 14;
        const PRIVATE: u32 = 1 << 11;
        const HIDDEN_TEXT: u32 = 1 << 12;
        for (purpose, hints, sensitive) in [
            (0, 0, false),
            (TERMINAL, 0, false),
            (DATETIME, 0, false),
            (PASSWORD, 0, true),
            (PIN, 0, true),
            (UNKNOWN, 0, false),
            (u32::MAX, 0, false),
            (0, PRIVATE, true),
            (0, HIDDEN_TEXT, true),
            (0, 1 << 0, false),
        ] {
            assert_eq!(
                content_type_is_sensitive(purpose, hints),
                sensitive,
                "purpose {purpose} hints {hints:#x}"
            );
            let mut adapter = adapter();
            adapter.set_content_type(purpose, hints);
            assert_eq!(adapter.engine().is_sensitive_focus(), sensitive);
            if sensitive {
                assert_eq!(
                    adapter.process_key_event('a' as u32, 0, 0),
                    IbusKeyResult::default()
                );
            }
        }
    }

    #[test]
    fn refocus_without_a_new_content_type_keeps_the_last_one() {
        // ibus-daemon does not set ContentType again when the newly focused
        // field has the same type as the last one it set on this engine.
        let mut adapter = adapter();
        assert!(!adapter.engine().is_sensitive_focus());
        adapter.focus_out();
        assert!(adapter.engine().is_sensitive_focus());
        adapter.focus_in();
        assert!(!adapter.engine().is_sensitive_focus());
        assert!(adapter.process_key_event('a' as u32, 0, 0).handled);
    }

    #[test]
    fn refocus_keeps_a_sensitive_content_type_sensitive() {
        let mut adapter = adapter();
        adapter.set_content_type(8, 0);
        adapter.focus_out();
        adapter.focus_in();
        assert!(adapter.engine().is_sensitive_focus());
        assert_eq!(
            adapter.process_key_event('a' as u32, 0, 0),
            IbusKeyResult::default()
        );
    }

    #[test]
    fn refocus_before_any_content_type_stays_sensitive() {
        let mut adapter = unfocused_adapter();
        adapter.focus_in();
        adapter.focus_out();
        adapter.focus_in();
        assert!(adapter.engine().is_sensitive_focus());
    }

    #[test]
    fn reset_keeps_the_field_content_type() {
        let mut adapter = adapter();
        adapter.set_content_type(8, 0);
        adapter.reset();
        assert!(adapter.engine().is_sensitive_focus());
        adapter.set_content_type(0, 0);
        adapter.reset();
        assert!(!adapter.engine().is_sensitive_focus());
    }

    #[test]
    fn moved_cursor_without_reset_refuses_replacement() {
        let mut adapter = adapter();
        let mut client = Client::default();
        client.type_text(&mut adapter, ":s");
        // The user clicks elsewhere; this client sends no Reset.
        client.cursor = 0;
        let actions = client.type_text(&mut adapter, "ig");
        assert!(
            !actions
                .iter()
                .any(|action| matches!(action, IbusAction::DeleteSurroundingText { .. })),
            "{actions:?}"
        );
        assert_eq!(client.text(), "ig:s");
    }

    #[test]
    fn active_selection_refuses_replacement() {
        let mut adapter = adapter();
        let mut client = Client::default();
        client.type_text(&mut adapter, ":si");
        let text = client.text();
        adapter.set_surrounding_text(&text, 3, 1);
        let result = adapter.process_key_event('g' as u32, 0, 0);
        assert_eq!(result.actions, vec![IbusAction::CommitText("g".into())]);
        assert_eq!(
            adapter.last_replacement_state(),
            Some(IbusReplacementState::Refused)
        );
    }

    #[test]
    fn client_without_surrounding_text_gets_no_replacement() {
        let mut adapter = adapter();
        adapter.set_capabilities(0);
        let mut client = Client::default();
        let actions = client.type_text(&mut adapter, ":sig");
        assert!(actions.is_empty(), "unverified input should pass through");
        assert_eq!(client.text(), ":sig");
    }

    #[test]
    fn ordinary_text_is_committed_when_surrounding_text_is_supported() {
        let mut adapter = adapter();
        adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);

        let result = adapter.process_key_event('x' as u32, 0, 0);

        assert!(result.handled);
        assert_eq!(result.actions, vec![IbusAction::CommitText("x".into())]);
    }

    #[test]
    fn a_trigger_typed_right_after_an_unhandled_key_still_expands() {
        let config =
            Config::parse("[[expansion]]\ntrigger = ':sig'\nreplacement = 'Regards'\n").unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        // The client reports its text once, then sends nothing more after
        // Left moves the cursor.
        adapter.set_surrounding_text("abc", 3, 3);
        assert!(!adapter.process_key_event(xkeysym::key::Left, 0, 0).handled);
        let mut actions = Vec::new();
        for character in ":sig".chars() {
            // ':' is a delimiter the client inserts itself; the letters are
            // committed by the engine.
            let result = adapter.process_key_event(character as u32, 0, 0);
            if result.handled {
                adapter.output_succeeded();
            }
            actions.extend(result.actions);
        }
        assert!(actions.contains(&IbusAction::DeleteSurroundingText { nchars: 3 }));
        assert!(actions.contains(&IbusAction::CommitText("Regards".into())));
    }

    #[test]
    fn punctuation_triggers_expand_without_a_report_after_each_key() {
        let config =
            Config::parse("[[expansion]]\ntrigger = ';;hi'\nreplacement = 'Hello'\n").unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        // One report before typing; the client stays silent afterwards.
        adapter.set_surrounding_text("x ", 2, 2);
        let mut actions = Vec::new();
        for character in ";;hi".chars() {
            let result = adapter.process_key_event(character as u32, 0, 0);
            if result.handled {
                adapter.output_succeeded();
            }
            actions.extend(result.actions);
        }
        assert!(actions
            .iter()
            .any(|action| matches!(action, IbusAction::DeleteSurroundingText { .. })));
        assert!(actions.contains(&IbusAction::CommitText("Hello".into())));
    }

    #[test]
    fn a_client_that_never_reported_text_gets_no_model_after_a_key() {
        let config =
            Config::parse("[[expansion]]\ntrigger = ':sig'\nreplacement = 'Regards'\n").unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        adapter.clear_surrounding_text();
        assert!(!adapter.process_key_event(xkeysym::key::Left, 0, 0).handled);
        assert!(adapter.surrounding.is_none());
    }

    #[test]
    fn stale_surrounding_text_refuses_replacement() {
        let mut adapter = adapter();
        let mut client = Client::default();
        client.type_text(&mut adapter, ":si");
        // The client reports text that no longer ends with the trigger.
        adapter.set_surrounding_text("hello", 5, 5);
        let result = adapter.process_key_event('g' as u32, 0, 0);
        assert_eq!(result.actions, vec![IbusAction::CommitText("g".into())]);
    }

    #[test]
    fn legacy_and_keypad_keysyms_convert_to_text() {
        for (keysym, expected) in [
            (0x07e1, Some('α')), // Greek_alpha
            (0x06c1, Some('а')), // Cyrillic_a
            (0x05c7, Some('ا')), // Arabic_alef
            (0x0ce0, Some('א')), // hebrew_aleph
            (xkeysym::key::KP_1, Some('1')),
            (xkeysym::key::KP_Space, Some(' ')),
            (xkeysym::key::Return, Some('\n')),
            (xkeysym::key::Tab, Some('\t')),
            (xkeysym::key::dead_acute, None),
            (xkeysym::key::Multi_key, None),
            (xkeysym::key::Escape, None),
            (xkeysym::key::Delete, None),
            (xkeysym::key::BackSpace, None),
        ] {
            assert_eq!(keysym_to_char(keysym), expected, "keysym {keysym:#x}");
        }
    }

    #[test]
    fn greek_trigger_typed_with_legacy_keysyms_expands() {
        let config: Config =
            toml::from_str("[[expansion]]\ntrigger = \";αβ\"\nreplacement = \"Greek\"\n").unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        let mut client = Client::default();
        client.key(&mut adapter, ';' as u32, 0);
        client.key(&mut adapter, 0x07e1, 0); // Greek_alpha
        client.key(&mut adapter, 0x07e2, 0); // Greek_beta
        assert_eq!(client.text(), "Greek");
    }

    #[test]
    fn shifted_character_inside_trigger_does_not_reset_matching() {
        const SHIFT_MASK: u32 = 1;
        let config = Config::parse(
            "[settings]\ncompatibility_mode = 'tracked-focus'\n\
             [[expansion]]\ntrigger = ';e2e'\nreplacement = 'expanded'\n",
        )
        .unwrap();
        let mut adapter = focused(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        ));
        let mut client = Client::default();

        client.key(&mut adapter, ';' as u32, 0);
        client.key(&mut adapter, 'e' as u32, 0);
        client.key(&mut adapter, xkeysym::key::Shift_L, 0);
        client.key(&mut adapter, '2' as u32, SHIFT_MASK);
        client.key(
            &mut adapter,
            xkeysym::key::Shift_L,
            SHIFT_MASK | IBUS_RELEASE_MASK,
        );
        client.key(&mut adapter, 'e' as u32, 0);

        assert_eq!(client.text(), "expanded");
    }

    #[test]
    fn output_failure_disables_matching_until_a_new_focus_lifecycle() {
        let mut adapter = adapter();
        adapter.output_failed();
        adapter.enable();
        assert!(!adapter.process_key_event(':' as u32, 0, 0).handled);

        // IBus calls FocusIn, Enable, capabilities, and content type for a
        // newly focused context. Matching may resume only after that sequence.
        let mut adapter = focused(adapter);
        let mut client = Client::default();
        let actions = client.type_text(&mut adapter, ":sig");
        assert_eq!(client.text(), "sigtext");
        assert!(actions.iter().any(|action| matches!(
            action,
            IbusAction::CommitText(text) if text == "sigtext"
        )));
    }

    #[test]
    fn adapters_share_validated_generation_and_matcher_but_isolate_input_state() {
        let config =
            Config::parse("[[expansion]]\ntrigger = ':hello'\nreplacement = 'hello'\n").unwrap();
        let validated = Arc::new(config.validate_snapshot().unwrap());
        let first = IbusEngineAdapter::with_validated_config(
            Arc::clone(&validated),
            OrganizationPolicy::default(),
        );
        let second = IbusEngineAdapter::with_validated_config(
            Arc::clone(&validated),
            OrganizationPolicy::default(),
        );

        assert!(Arc::ptr_eq(first.engine.validated_config(), &validated));
        assert!(Arc::ptr_eq(second.engine.validated_config(), &validated));
    }
}

#[cfg(test)]
mod terminal_preedit_tests {
    use super::*;
    use wayexpand_core::{Config, ExpansionEngine};

    const SHIFT_MASK: u32 = 1;
    const CONTROL_MASK: u32 = 1 << 2;
    /// What GNOME's input method reports for a VTE terminal.
    const GNOME_TERMINAL_CAPS: u32 = 9;
    /// What GTK's IBus module reports for a VTE terminal.
    const GTK_TERMINAL_CAPS: u32 = 41;

    /// A terminal as IBus sees it: no surrounding text, keys the engine does
    /// not handle go to the child as bytes, and preedit is drawn but not sent
    /// until committed. A reset commits commit-mode preedit, as GTK and
    /// GNOME Shell do.
    #[derive(Default)]
    struct Terminal {
        sent: String,
        preedit: String,
    }

    impl Terminal {
        fn key(&mut self, adapter: &mut IbusEngineAdapter, keyval: u32, state: u32) {
            let result = adapter.process_key_event(keyval, 0, state);
            // Signals arrive before the method reply that lets a key through.
            for action in &result.actions {
                match action {
                    IbusAction::CommitText(text) => self.sent.push_str(text.as_str()),
                    IbusAction::UpdatePreedit(text) => self.preedit = text.as_str().to_owned(),
                    IbusAction::DeleteSurroundingText { .. } => {
                        panic!("a terminal cannot delete surrounding text")
                    }
                }
            }
            if result.handled {
                adapter.output_succeeded();
            } else if state & IBUS_RELEASE_MASK == 0 && !is_modifier_only_key(keyval) {
                match keyval {
                    xkeysym::key::BackSpace => self.sent.push('\x7f'),
                    xkeysym::key::Return => self.sent.push('\r'),
                    _ => {
                        if state & CONTROL_MASK != 0 {
                            self.sent.push('^');
                        } else if let Some(character) = keysym_to_char(keyval) {
                            self.sent.push(character);
                        }
                    }
                }
            }
        }

        fn type_text(&mut self, adapter: &mut IbusEngineAdapter, text: &str) {
            for character in text.chars() {
                self.key(adapter, character as u32, 0);
            }
        }

        fn reset(&mut self, adapter: &mut IbusEngineAdapter) {
            self.sent.push_str(&std::mem::take(&mut self.preedit));
            adapter.reset();
        }
    }

    /// A reload that turns terminal preedit on or off is recorded for the
    /// focused terminal at once, without a focus change, a key or an IBus
    /// restart, through both reload paths (WX-1226B-03).
    #[test]
    fn a_reload_updates_the_focused_terminal_preedit_state() {
        const OFF: &str = "[[expansion]]\ntrigger = \";a\"\nreplacement = \"b\"\n";
        const ON: &str =
            "[settings]\nibus_terminal_preedit = true\n[[expansion]]\ntrigger = \";a\"\nreplacement = \"b\"\n";
        let mut adapter =
            IbusEngineAdapter::new(ExpansionEngine::new(Config::parse(OFF).unwrap()).unwrap());
        let telemetry = Arc::new(IbusTelemetry::new());
        adapter.set_telemetry(Arc::clone(&telemetry));
        adapter.focus_in();
        adapter.set_content_type(IBUS_INPUT_PURPOSE_TERMINAL, 0);
        let preedit = || {
            telemetry
                .snapshot()
                .recent_fields
                .last()
                .unwrap()
                .terminal_preedit_active
        };
        assert_eq!(preedit(), Some(false));
        adapter.replace_config(Config::parse(ON).unwrap()).unwrap();
        assert_eq!(preedit(), Some(true), "disabled to enabled");
        adapter.replace_config(Config::parse(OFF).unwrap()).unwrap();
        assert_eq!(preedit(), Some(false), "enabled to disabled");
        adapter.replace_validated_config(Arc::new(
            Config::parse(ON).unwrap().validate_snapshot().unwrap(),
        ));
        assert_eq!(preedit(), Some(true), "validated reload, enabled");
        adapter.replace_validated_config(Arc::new(
            Config::parse(OFF).unwrap().validate_snapshot().unwrap(),
        ));
        assert_eq!(preedit(), Some(false), "validated reload, disabled");
        assert_eq!(
            telemetry.snapshot().recent_fields.len(),
            1,
            "one focus interval"
        );
    }

    /// Diagnostics tell a terminal apart from a broken route only if the
    /// engine records the terminal input purpose (WX-1226-05).
    #[test]
    fn telemetry_records_whether_the_field_is_a_terminal() {
        let config =
            Config::parse("[[expansion]]\ntrigger = \";a\"\nreplacement = \"b\"\n").unwrap();
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap());
        let telemetry = Arc::new(IbusTelemetry::new());
        adapter.set_telemetry(Arc::clone(&telemetry));
        adapter.focus_in();
        adapter.set_content_type(IBUS_INPUT_PURPOSE_TERMINAL, 0);
        let field = telemetry.snapshot().recent_fields.last().unwrap().clone();
        assert!(field.terminal_purpose);
        assert_eq!(field.terminal_preedit_active, Some(false));
        assert_eq!(field.content_type, telemetry::IbusContentTypeState::Normal);

        adapter.set_content_type(0, 0);
        let field = telemetry.snapshot().recent_fields.last().unwrap().clone();
        assert!(!field.terminal_purpose);
        assert_eq!(field.terminal_preedit_active, None);

        // With terminal preedit on, the field says so.
        let config = Config::parse(
            "[settings]\nibus_terminal_preedit = true\n[[expansion]]\ntrigger = \";a\"\nreplacement = \"b\"\n",
        )
        .unwrap();
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap());
        let telemetry = Arc::new(IbusTelemetry::new());
        adapter.set_telemetry(Arc::clone(&telemetry));
        adapter.focus_in();
        adapter.set_content_type(IBUS_INPUT_PURPOSE_TERMINAL, 0);
        let field = telemetry.snapshot().recent_fields.last().unwrap().clone();
        assert_eq!(field.terminal_preedit_active, Some(true));

        let config = Config::parse(
            "[settings]\nibus_preedit_without_surrounding = true\n[[expansion]]\ntrigger = \";a\"\nreplacement = \"b\"\n",
        )
        .unwrap();
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap());
        let telemetry = Arc::new(IbusTelemetry::new());
        adapter.set_telemetry(Arc::clone(&telemetry));
        adapter.focus_in();
        adapter.set_content_type(0, 0);
        let field = telemetry.snapshot().recent_fields.last().unwrap().clone();
        assert!(!field.terminal_purpose);
        assert_eq!(field.preedit_without_surrounding_active, Some(true));

        adapter.set_content_type(IBUS_INPUT_PURPOSE_PASSWORD, 0);
        let field = telemetry.snapshot().recent_fields.last().unwrap().clone();
        assert_eq!(field.preedit_without_surrounding_active, Some(false));
    }

    fn terminal_adapter(toml: &str, capabilities: u32) -> IbusEngineAdapter {
        let config = Config::parse(toml).unwrap();
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap());
        adapter
            .engine
            .set_compatibility_mode(wayexpand_core::CompatibilityMode::TrackedFocus);
        adapter.focus_in();
        adapter.set_capabilities(capabilities);
        adapter.set_content_type(IBUS_INPUT_PURPOSE_TERMINAL, 0);
        adapter
    }

    fn contextless_adapter(toml: &str) -> IbusEngineAdapter {
        let config = Config::parse(toml).unwrap();
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap());
        adapter
            .engine
            .set_compatibility_mode(wayexpand_core::CompatibilityMode::TrackedFocus);
        adapter.focus_in();
        adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
        adapter.set_content_type(0, 0);
        adapter.set_surrounding_text("", 0, 0);
        adapter
    }

    const ENABLED: &str = r#"[settings]
ibus_terminal_preedit = true

[[expansion]]
trigger = ":sig"
replacement = "Best, Sam!"

[[expansion]]
trigger = ";;hello"
replacement = "Hello there"
"#;

    const CONTEXTLESS_ENABLED: &str = r#"[settings]
ibus_preedit_without_surrounding = true

[[expansion]]
trigger = ";chat"
replacement = "Thanks for reaching out."
"#;

    #[test]
    fn contextless_preedit_replaces_a_literal_trigger_without_deleting_client_text() {
        let mut adapter = contextless_adapter(CONTEXTLESS_ENABLED);
        let mut client = Terminal::default();
        client.type_text(&mut adapter, ";chat");
        assert_eq!(client.sent, "Thanks for reaching out.");
        assert!(client.preedit.is_empty());
    }

    #[test]
    fn enabled_preedit_also_handles_a_nonempty_but_unreliable_snapshot() {
        let mut adapter = contextless_adapter(CONTEXTLESS_ENABLED);
        adapter.set_surrounding_text("draft ", 6, 6);
        let mut client = Terminal {
            sent: "draft ".to_owned(),
            ..Terminal::default()
        };
        client.type_text(&mut adapter, ";chat");
        assert_eq!(client.sent, "draft Thanks for reaching out.");
        assert!(client.preedit.is_empty());
    }

    #[test]
    fn contextless_preedit_follows_backspace_over_enter() {
        const CONFIG: &str = "[settings]\nibus_preedit_without_surrounding = true\n\
             ibus_terminal_preedit = true\n\n\
             [[expansion]]\ntrigger = \"sig\"\nreplacement = \"Regards\"\n\
             match_mode = \"word-boundary\"\n";
        let run = |adapter: &mut IbusEngineAdapter, backspace: bool| {
            let mut client = Terminal::default();
            client.type_text(adapter, "con");
            client.key(adapter, xkeysym::key::Return, 0);
            if backspace {
                client.key(adapter, xkeysym::key::BackSpace, 0);
            }
            client.type_text(adapter, "sig ");
            client.sent
        };
        // Backspace joins the lines again: the cursor is after "con".
        let sent = run(&mut contextless_adapter(CONFIG), true);
        assert_eq!(sent, "con\r\u{7f}sig ");
        let sent = run(&mut contextless_adapter(CONFIG), false);
        assert_eq!(sent, "con\rRegards ");
        // A terminal ran the line, so Backspace cannot return to it.
        let sent = run(&mut terminal_adapter(CONFIG, 0), true);
        assert_eq!(sent, "con\r\u{7f}Regards ");
    }

    #[test]
    fn contextless_preedit_is_off_by_default() {
        let mut adapter = contextless_adapter(
            r#"[[expansion]]
trigger = ";chat"
replacement = "Thanks for reaching out."
"#,
        );
        let mut client = Terminal::default();
        client.type_text(&mut adapter, ";chat");
        assert_eq!(client.sent, ";chat");
        assert!(client.preedit.is_empty());
    }

    #[test]
    fn contextless_preedit_refuses_a_known_selection() {
        // WX-1230E-05: a known noncollapsed selection is excluded; the
        // trigger is committed exactly as typed, never the replacement.
        for (cursor, anchor) in [(13, 0), (0, 13)] {
            let mut adapter = contextless_adapter(CONTEXTLESS_ENABLED);
            adapter.set_surrounding_text("selected text", cursor, anchor);
            let mut client = Terminal::default();
            client.type_text(&mut adapter, ";chat");
            assert_eq!(client.sent, ";chat");
            assert!(client.preedit.is_empty());
            // Typing replaced the selection: a client that stops reporting
            // does not keep every later trigger blocked by it.
            client.type_text(&mut adapter, " ;chat");
            assert_eq!(client.sent, ";chat Thanks for reaching out.");
        }
        // A selection reported while text is held still counts for it.
        let mut adapter = contextless_adapter(CONTEXTLESS_ENABLED);
        let mut client = Terminal::default();
        client.type_text(&mut adapter, ";ch");
        adapter.set_surrounding_text("selected", 0, 8);
        client.type_text(&mut adapter, "at");
        assert_eq!(client.sent, ";chat");
        // Keys held as preedit never reach the client, so its selection is
        // still there: a held key and its BackSpace do not make it stale.
        let mut adapter = contextless_adapter(CONTEXTLESS_ENABLED);
        adapter.set_surrounding_text("selected", 0, 8);
        let mut client = Terminal::default();
        client.type_text(&mut adapter, ";");
        client.key(&mut adapter, xkeysym::key::BackSpace, 0);
        client.type_text(&mut adapter, ";chat");
        assert_eq!(client.sent, ";chat");
        // Text committed while the rest stays held replaced the selection:
        // the trigger completed after it expands.
        let mut adapter = contextless_adapter(
            "[settings]\nibus_preedit_without_surrounding = true\n[[expansion]]\ntrigger = \"ab\"\nreplacement = \"X\"\n",
        );
        adapter.set_surrounding_text("selected", 0, 8);
        let mut client = Terminal::default();
        client.type_text(&mut adapter, "aab");
        assert_eq!(client.sent, "aX");
        // Held text released by a modifier press (after a pause) is
        // committed over the selection, which is then gone too.
        let mut adapter = contextless_adapter(CONTEXTLESS_ENABLED);
        adapter.set_surrounding_text("selected", 0, 8);
        let mut client = Terminal::default();
        client.type_text(&mut adapter, ";");
        adapter.set_user_pause(1, false);
        client.key(&mut adapter, xkeysym::key::Shift_L, 0);
        assert_eq!(client.sent, ";");
        client.type_text(&mut adapter, ";chat");
        assert_eq!(client.sent, ";Thanks for reaching out.");
        // A selection reported in the previous field never counts in the
        // next one, nor after a reset.
        for leave in [IbusEngineAdapter::focus_out, IbusEngineAdapter::reset] {
            let mut adapter = contextless_adapter(CONTEXTLESS_ENABLED);
            adapter.set_surrounding_text("selected", 0, 8);
            leave(&mut adapter);
            adapter.focus_in();
            let mut client = Terminal::default();
            client.type_text(&mut adapter, ";chat");
            assert_eq!(client.sent, "Thanks for reaching out.");
        }
        // A collapsed cursor still expands.
        let mut adapter = contextless_adapter(CONTEXTLESS_ENABLED);
        adapter.set_surrounding_text("text", 4, 4);
        let mut client = Terminal::default();
        client.type_text(&mut adapter, ";chat");
        assert_eq!(client.sent, "Thanks for reaching out.");
    }

    #[test]
    fn contextless_preedit_reports_a_command_snippet_as_unsupported_not_policy() {
        // A command-backed snippet cannot be applied through preedit; the
        // refusal is its own reason, never "refused by policy" (which sends
        // the user to the policy administrator).
        let config = Config::parse(
            r#"
            [settings]
            ibus_preedit_without_surrounding = true
            [[expansion]]
            trigger = ";dt"
            replacement = ""
            [expansion.command]
            program = "/bin/echo"
            args = ["x"]
            "#,
        )
        .unwrap();
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap());
        adapter
            .engine
            .set_compatibility_mode(wayexpand_core::CompatibilityMode::TrackedFocus);
        let telemetry = Arc::new(IbusTelemetry::new());
        adapter.set_telemetry(Arc::clone(&telemetry));
        adapter.focus_in();
        adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
        adapter.set_content_type(0, 0);
        adapter.set_surrounding_text("", 0, 0);
        let mut client = Terminal::default();
        client.type_text(&mut adapter, ";dt");
        assert_eq!(client.sent, ";dt");
        let field = telemetry.snapshot().recent_fields.last().cloned().unwrap();
        assert_eq!(field.last_refusal, Some(IbusRefusal::PreeditUnsupported));
        assert_eq!(
            telemetry::IbusFieldVerdict::of(&field),
            telemetry::IbusFieldVerdict::PreeditUnsupported
        );
    }

    #[test]
    fn contextless_preedit_refuses_a_form_snippet_as_unsupported() {
        // A form's values arrive after the key, like command output, so a
        // form snippet is refused in preedit with its own reason.
        let config = Config::parse(
            r#"
            [settings]
            ibus_preedit_without_surrounding = true
            [[expansion]]
            trigger = ";tk"
            replacement = "Hi {{field:name}}"
            "#,
        )
        .unwrap();
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap());
        adapter
            .engine
            .set_compatibility_mode(wayexpand_core::CompatibilityMode::TrackedFocus);
        let telemetry = Arc::new(IbusTelemetry::new());
        adapter.set_telemetry(Arc::clone(&telemetry));
        adapter.focus_in();
        adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
        adapter.set_content_type(0, 0);
        adapter.set_surrounding_text("", 0, 0);
        let mut client = Terminal::default();
        client.type_text(&mut adapter, ";tk");
        assert_eq!(client.sent, ";tk");
        assert!(client.preedit.is_empty());
        let field = telemetry.snapshot().recent_fields.last().cloned().unwrap();
        assert_eq!(field.last_refusal, Some(IbusRefusal::PreeditUnsupported));
    }

    #[test]
    fn contextless_preedit_needs_consent_for_line_breaks() {
        // WX-1230F-10 review: a terminal that reports a normal purpose and
        // is not in `terminal_apps` looks like an ordinary field here, so a
        // replacement with a line break is committed only with the
        // multiline-typing consent; without it the trigger is committed
        // unchanged.
        let snippet = "[[expansion]]\ntrigger = \";two\"\nreplacement = \"line1\\nrm -rf x\"\n";
        let config = Config::parse(&format!(
            "[settings]\nibus_preedit_without_surrounding = true\n{snippet}"
        ))
        .unwrap();
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap());
        adapter
            .engine
            .set_compatibility_mode(wayexpand_core::CompatibilityMode::TrackedFocus);
        let telemetry = Arc::new(IbusTelemetry::new());
        adapter.set_telemetry(Arc::clone(&telemetry));
        adapter.focus_in();
        adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
        adapter.set_content_type(0, 0);
        adapter.set_surrounding_text("", 0, 0);
        let mut client = Terminal::default();
        client.type_text(&mut adapter, ";two");
        assert_eq!(client.sent, ";two");
        assert!(client.preedit.is_empty());
        // Reported as waiting for the consent, not as surrounding text.
        let field = telemetry.snapshot().recent_fields.last().cloned().unwrap();
        assert_eq!(field.last_refusal, Some(IbusRefusal::MultilineConsent));
        assert_eq!(
            telemetry::IbusFieldVerdict::of(&field),
            telemetry::IbusFieldVerdict::MultilineConsent
        );
        let mut adapter = contextless_adapter(&format!(
            "[settings]\nibus_preedit_without_surrounding = true\nterminal_paste_allow_multiline_typing = true\n{snippet}"
        ));
        let mut client = Terminal::default();
        client.type_text(&mut adapter, ";two");
        assert_eq!(client.sent, "line1\nrm -rf x");
        // Over ibus_commit_max_chars as well: the limit is what refuses it,
        // so the verdict never asks for the multiline consent.
        let config = Config::parse(&format!(
            "[settings]\nibus_preedit_without_surrounding = true\nibus_commit_max_chars = 5\n{snippet}"
        ))
        .unwrap();
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap());
        adapter
            .engine
            .set_compatibility_mode(wayexpand_core::CompatibilityMode::TrackedFocus);
        let telemetry = Arc::new(IbusTelemetry::new());
        adapter.set_telemetry(Arc::clone(&telemetry));
        adapter.focus_in();
        adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
        adapter.set_content_type(0, 0);
        adapter.set_surrounding_text("", 0, 0);
        let mut client = Terminal::default();
        client.type_text(&mut adapter, ";two");
        assert_eq!(client.sent, ";two");
        let field = telemetry.snapshot().recent_fields.last().cloned().unwrap();
        assert_eq!(field.last_refusal, Some(IbusRefusal::Policy));
    }

    #[test]
    fn contextless_preedit_commits_nonmatching_text_unchanged() {
        let mut adapter = contextless_adapter(CONTEXTLESS_ENABLED);
        let mut client = Terminal::default();
        client.type_text(&mut adapter, "ordinary text");
        assert_eq!(client.sent, "ordinary text");
        assert!(client.preedit.is_empty());
    }

    #[test]
    fn contextless_preedit_stays_off_for_sensitive_fields() {
        let mut adapter = contextless_adapter(CONTEXTLESS_ENABLED);
        adapter.set_content_type(IBUS_INPUT_PURPOSE_PASSWORD, 0);
        let mut client = Terminal::default();
        client.type_text(&mut adapter, ";chat");
        assert_eq!(client.sent, ";chat");
        assert!(client.preedit.is_empty());
    }

    #[test]
    fn off_by_default_a_terminal_gets_the_trigger_unchanged() {
        let mut adapter = terminal_adapter(
            "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"text\"\n",
            GNOME_TERMINAL_CAPS,
        );
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, "ls :sig");
        assert_eq!(terminal.sent, "ls :sig");
        assert!(terminal.preedit.is_empty());
    }

    #[test]
    fn a_trigger_is_held_then_replaced_without_reaching_the_terminal() {
        for capabilities in [GNOME_TERMINAL_CAPS, GTK_TERMINAL_CAPS] {
            let mut adapter = terminal_adapter(ENABLED, capabilities);
            let mut terminal = Terminal::default();
            terminal.type_text(&mut adapter, "ls :si");
            assert_eq!(terminal.sent, "ls ");
            assert_eq!(terminal.preedit, ":si");
            terminal.type_text(&mut adapter, "g");
            assert_eq!(terminal.sent, "ls Best, Sam!");
            assert!(terminal.preedit.is_empty());
        }
    }

    /// WX-1229D-01: pausing while a trigger prefix is held as terminal
    /// preedit loses nothing: the held text is committed unchanged before
    /// the next key, which reaches the terminal, and nothing expands.
    #[test]
    fn a_pause_releases_held_preedit_unchanged_and_stops_expansion() {
        let mut adapter = terminal_adapter(ENABLED, GNOME_TERMINAL_CAPS);
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, "ls :si");
        assert_eq!(terminal.preedit, ":si");
        adapter.set_user_paused(true);
        terminal.type_text(&mut adapter, "g");
        assert_eq!(terminal.sent, "ls :sig");
        assert!(terminal.preedit.is_empty());
        terminal.type_text(&mut adapter, " :sig");
        assert_eq!(terminal.sent, "ls :sig :sig");

        adapter.set_user_paused(false);
        terminal.type_text(&mut adapter, " :sig");
        assert_eq!(terminal.sent, "ls :sig :sig Best, Sam!");
    }

    /// WX-1229D-01: a pause and resume that both happened while this
    /// context saw no event still drop the partial trigger, so work begun
    /// before the pause cannot complete after it; held preedit is
    /// committed unchanged before the next key.
    #[test]
    fn a_pause_missed_between_events_still_drops_the_partial_trigger() {
        let mut adapter = terminal_adapter(ENABLED, GNOME_TERMINAL_CAPS);
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, "ls :si");
        assert_eq!(terminal.preedit, ":si");
        // Epoch 2: paused (1) and resumed (2) before this context ran.
        adapter.set_user_pause(2, false);
        assert!(!adapter.user_paused());
        // The partial `:si` was dropped (the pause that bumps the engine
        // generation ran), so `g` does not complete `:sig`.
        terminal.type_text(&mut adapter, "g");
        assert_eq!(terminal.sent, "ls :sig");
        assert!(terminal.preedit.is_empty());
        // Applying the same epoch again changes nothing; expansion works.
        adapter.set_user_pause(2, false);
        terminal.type_text(&mut adapter, " :sig");
        assert_eq!(terminal.sent, "ls :sig Best, Sam!");
    }

    #[test]
    fn a_prefix_that_does_not_become_a_trigger_is_sent_unchanged() {
        let mut adapter = terminal_adapter(ENABLED, GNOME_TERMINAL_CAPS);
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, ":six :");
        assert_eq!(terminal.sent, ":six ");
        assert_eq!(terminal.preedit, ":");
    }

    #[test]
    fn overlapping_prefixes_hold_only_the_part_that_can_still_match() {
        let mut adapter = terminal_adapter(ENABLED, GNOME_TERMINAL_CAPS);
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, ";;;hel");
        assert_eq!(terminal.sent, ";");
        assert_eq!(terminal.preedit, ";;hel");
        terminal.type_text(&mut adapter, "lo");
        assert_eq!(terminal.sent, ";Hello there");
    }

    #[test]
    fn backspace_edits_the_held_text_and_otherwise_reaches_the_terminal() {
        let mut adapter = terminal_adapter(ENABLED, GNOME_TERMINAL_CAPS);
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, "a:sx");
        assert_eq!(terminal.sent, "a:sx");
        terminal.type_text(&mut adapter, ":s");
        terminal.key(&mut adapter, xkeysym::key::BackSpace, 0);
        assert_eq!(terminal.preedit, ":");
        terminal.key(&mut adapter, xkeysym::key::BackSpace, 0);
        assert!(terminal.preedit.is_empty());
        terminal.key(&mut adapter, xkeysym::key::BackSpace, 0);
        assert_eq!(terminal.sent, "a:sx\x7f");
        // Text that already reached the terminal is never deleted, so a
        // trigger completed over it is refused.
        terminal.type_text(&mut adapter, ":sx");
        terminal.key(&mut adapter, xkeysym::key::BackSpace, 0);
        terminal.type_text(&mut adapter, "ig");
        assert_eq!(terminal.sent, "a:sx\x7f:sx\x7fig");
        // A correction made while the text is held still matches.
        terminal.type_text(&mut adapter, " :sx");
        terminal.key(&mut adapter, xkeysym::key::BackSpace, 0);
        assert_eq!(terminal.preedit, "");
        terminal.type_text(&mut adapter, " :si");
        terminal.key(&mut adapter, xkeysym::key::BackSpace, 0);
        assert_eq!(terminal.preedit, ":s");
        terminal.type_text(&mut adapter, "ig");
        assert!(
            terminal.sent.ends_with(" :sx\x7f Best, Sam!"),
            "{:?}",
            terminal.sent
        );
    }

    /// WE-AUDIT-003: Backspace shrinks held preedit by the same whole
    /// grapheme cluster the engine drops, so the two never disagree.
    #[test]
    fn backspace_removes_a_whole_held_grapheme_like_the_engine() {
        fn type_unicode(terminal: &mut Terminal, adapter: &mut IbusEngineAdapter, text: &str) {
            for character in text.chars() {
                let keysym = if (character as u32) < 0x100 {
                    character as u32
                } else {
                    0x0100_0000 | character as u32
                };
                terminal.key(adapter, keysym, 0);
            }
        }
        let mut adapter = terminal_adapter(
            "[settings]\nibus_terminal_preedit = true\n\n\
             [[expansion]]\ntrigger = \":\u{e9}crit\"\nreplacement = \"written\"\n\n\
             [[expansion]]\ntrigger = \":\u{1f44d}\u{1f3fd}ok\"\nreplacement = \"fine\"\n",
            GNOME_TERMINAL_CAPS,
        );
        let mut terminal = Terminal::default();
        type_unicode(&mut terminal, &mut adapter, ":e\u{301}");
        assert_eq!(terminal.preedit, ":e\u{301}");
        terminal.key(&mut adapter, xkeysym::key::BackSpace, 0);
        assert_eq!(terminal.preedit, ":");
        type_unicode(&mut terminal, &mut adapter, "\u{e9}crit");
        assert_eq!(terminal.sent, "written");

        // Repeated Backspace through an emoji with a skin-tone modifier.
        type_unicode(&mut terminal, &mut adapter, " :\u{1f44d}\u{1f3fd}");
        assert_eq!(terminal.preedit, ":\u{1f44d}\u{1f3fd}");
        terminal.key(&mut adapter, xkeysym::key::BackSpace, 0);
        assert_eq!(terminal.preedit, ":");
        terminal.key(&mut adapter, xkeysym::key::BackSpace, 0);
        assert!(terminal.preedit.is_empty());
        type_unicode(&mut terminal, &mut adapter, ":\u{1f44d}\u{1f3fd}ok");
        assert_eq!(terminal.sent, "written fine");
    }

    #[test]
    fn enter_and_shortcuts_release_held_text_before_the_key() {
        let mut adapter = terminal_adapter(ENABLED, GNOME_TERMINAL_CAPS);
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, ":si");
        terminal.key(&mut adapter, xkeysym::key::Return, 0);
        assert_eq!(terminal.sent, ":si\r");
        assert!(terminal.preedit.is_empty());
        terminal.type_text(&mut adapter, ":s");
        terminal.key(&mut adapter, 'c' as u32, CONTROL_MASK);
        assert_eq!(terminal.sent, ":si\r:s^");
        // Nothing held across the shortcut can complete a trigger.
        terminal.type_text(&mut adapter, "ig");
        assert_eq!(terminal.sent, ":si\r:s^ig");
    }

    #[test]
    fn a_modifier_press_keeps_the_text_held() {
        let mut adapter = terminal_adapter(
            "[settings]\nibus_terminal_preedit = true\n[[expansion]]\ntrigger = \":Sig\"\nreplacement = \"x\"\n",
            GNOME_TERMINAL_CAPS,
        );
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, ":");
        terminal.key(&mut adapter, xkeysym::key::Shift_L, 0);
        terminal.key(&mut adapter, 'S' as u32, SHIFT_MASK);
        terminal.key(&mut adapter, xkeysym::key::Shift_L, IBUS_RELEASE_MASK);
        terminal.type_text(&mut adapter, "ig");
        assert_eq!(terminal.sent, "x");
    }

    #[test]
    fn a_reset_leaves_held_text_to_the_client_and_matching_restarts() {
        let mut adapter = terminal_adapter(ENABLED, GNOME_TERMINAL_CAPS);
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, ":s");
        terminal.reset(&mut adapter);
        terminal.type_text(&mut adapter, "ig");
        assert_eq!(terminal.sent, ":sig");
        assert!(terminal.preedit.is_empty());
    }

    #[test]
    fn word_boundary_triggers_expand_on_their_boundary() {
        let mut adapter = terminal_adapter(
            "[settings]\nibus_terminal_preedit = true\n[[expansion]]\ntrigger = \"sig\"\nreplacement = \"Sam\"\nmatch_mode = \"word-boundary\"\n",
            GNOME_TERMINAL_CAPS,
        );
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, "a sig ");
        assert_eq!(terminal.sent, "a Sam ");
        terminal.type_text(&mut adapter, "sigs ");
        assert_eq!(terminal.sent, "a Sam sigs ");
    }

    #[test]
    fn a_reload_while_text_is_held_never_loses_or_reorders_it() {
        // Same configuration: the new matcher starts empty, so the trigger
        // in progress cannot complete, but every typed character arrives.
        let mut adapter = terminal_adapter(ENABLED, GNOME_TERMINAL_CAPS);
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, "a:s");
        assert_eq!(terminal.preedit, ":s");
        // The helper sets the compatibility mode in code; a real
        // configuration carries it.
        let reloaded = ENABLED.replace(
            "[settings]\n",
            "[settings]\ncompatibility_mode = \"tracked-focus\"\n",
        );
        adapter
            .replace_config(Config::parse(&reloaded).unwrap())
            .unwrap();
        terminal.type_text(&mut adapter, "ig");
        assert_eq!(format!("{}{}", terminal.sent, terminal.preedit), "a:sig");
        // Matching works again for the next trigger.
        terminal.type_text(&mut adapter, " :sig");
        assert!(
            terminal.sent.ends_with(" Best, Sam!"),
            "{:?}",
            terminal.sent
        );

        // Terminal preedit turned off: the held text is committed before
        // the next key, which then reaches the terminal as usual.
        let mut adapter = terminal_adapter(ENABLED, GNOME_TERMINAL_CAPS);
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, "a:s");
        adapter
            .replace_config(
                Config::parse(&ENABLED.replace("ibus_terminal_preedit = true", "")).unwrap(),
            )
            .unwrap();
        terminal.type_text(&mut adapter, "ig");
        assert_eq!(terminal.sent, "a:sig");
        assert!(terminal.preedit.is_empty());
    }

    #[test]
    fn a_field_that_turns_sensitive_releases_held_text_and_holds_nothing_more() {
        let mut adapter = terminal_adapter(ENABLED, GNOME_TERMINAL_CAPS);
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, ":s");
        adapter.set_content_type(IBUS_INPUT_PURPOSE_PASSWORD, 0);
        terminal.type_text(&mut adapter, "ig");
        assert_eq!(terminal.sent, ":sig");
        assert!(terminal.preedit.is_empty());
        // Back to a terminal: holding resumes.
        adapter.set_content_type(IBUS_INPUT_PURPOSE_TERMINAL, 0);
        terminal.type_text(&mut adapter, " :sig");
        assert!(
            terminal.sent.ends_with(" Best, Sam!"),
            "{:?}",
            terminal.sent
        );
    }

    /// A terminal that reports a normal input purpose, as Konsole does, in a
    /// window the tracker identifies as `app_id`.
    fn konsole_like_adapter(
        toml: &str,
        capabilities: u32,
        app_id: Option<&str>,
    ) -> IbusEngineAdapter {
        let config = Config::parse(toml).unwrap();
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap());
        adapter
            .engine
            .set_compatibility_mode(wayexpand_core::CompatibilityMode::TrackedFocus);
        adapter.set_telemetry(Arc::new(IbusTelemetry::new()));
        adapter.focus_in_for_context(Some("/org/freedesktop/IBus/Engine/WayExpand/7"));
        adapter.set_capabilities(capabilities);
        if let Some(app_id) = app_id {
            adapter.bind_gnome_focus(Some(&WindowContext {
                app_id: Some(app_id.into()),
                title: None,
                instance_id: Some("kwin:terminal-window".into()),
            }));
        }
        adapter.set_content_type(0, 0);
        adapter
    }

    const KONSOLE_LISTED: &str = r#"[settings]
ibus_terminal_preedit = true
terminal_apps = ["org.kde.konsole"]

[[expansion]]
trigger = ":sig"
replacement = "Best, Sam!"
"#;

    #[test]
    fn a_listed_terminal_app_with_a_normal_purpose_expands_through_preedit() {
        for capabilities in [GNOME_TERMINAL_CAPS, GTK_TERMINAL_CAPS] {
            let mut adapter =
                konsole_like_adapter(KONSOLE_LISTED, capabilities, Some("org.kde.konsole"));
            let mut terminal = Terminal::default();
            terminal.type_text(&mut adapter, "a:sig ");
            assert_eq!(terminal.sent, "aBest, Sam! ", "capabilities {capabilities}");
            assert!(terminal.preedit.is_empty());
            let field = adapter
                .telemetry
                .as_ref()
                .unwrap()
                .snapshot()
                .recent_fields
                .last()
                .cloned()
                .unwrap();
            assert!(field.terminal_purpose);
            assert_eq!(field.terminal_preedit_active, Some(true));
        }
    }

    #[test]
    fn an_unlisted_or_unknown_app_with_a_normal_purpose_is_not_treated_as_a_terminal() {
        for app_id in [Some("org.kde.kate"), None] {
            let mut adapter = konsole_like_adapter(KONSOLE_LISTED, GNOME_TERMINAL_CAPS, app_id);
            let mut terminal = Terminal::default();
            terminal.type_text(&mut adapter, ":sig ");
            assert_eq!(terminal.sent, ":sig ", "{app_id:?}");
            assert!(terminal.preedit.is_empty());
        }
    }

    #[test]
    fn a_listed_terminal_app_gets_the_trigger_unchanged_while_preedit_is_off() {
        let mut adapter = konsole_like_adapter(
            &KONSOLE_LISTED.replace("ibus_terminal_preedit = true\n", ""),
            GNOME_TERMINAL_CAPS,
            Some("org.kde.konsole"),
        );
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, ":sig ");
        assert_eq!(terminal.sent, ":sig ");
        assert!(terminal.preedit.is_empty());
    }

    #[test]
    fn regex_triggers_are_never_held_and_do_not_expand_in_terminals() {
        let mut adapter = terminal_adapter(
            "[settings]\nibus_terminal_preedit = true\n[[expansion]]\ntrigger = '(?P<n>[0-9]+)kg'\nmatch_mode = \"regex\"\nreplacement = \"{{capture:n}} kilograms\"\n",
            GNOME_TERMINAL_CAPS,
        );
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, "12k");
        assert_eq!(terminal.sent, "12k");
        assert!(terminal.preedit.is_empty());
        terminal.type_text(&mut adapter, "g");
        assert_eq!(terminal.sent, "12kg");
        assert!(terminal.preedit.is_empty());
    }

    #[test]
    fn single_character_regex_triggers_do_not_expand_in_terminals() {
        for (pattern, typed) in [("[0-9]", "5"), (".", "x")] {
            let mut adapter = terminal_adapter(
                &format!(
                    "[settings]\nibus_terminal_preedit = true\n[[expansion]]\ntrigger = '{pattern}'\nmatch_mode = \"regex\"\nreplacement = \"NUMBER\"\n"
                ),
                GNOME_TERMINAL_CAPS,
            );
            let mut terminal = Terminal::default();
            terminal.type_text(&mut adapter, typed);
            terminal.reset(&mut adapter);
            assert_eq!(terminal.sent, typed, "{pattern}");
        }
    }

    #[test]
    fn a_regex_matching_held_literal_text_does_not_expand_in_terminals() {
        // `;1` is held as the start of the literal `;123`, and the regex
        // `;12` matches it plus the key being typed: the held text confirms
        // the regex's match, which must still not expand in a terminal.
        let mut adapter = terminal_adapter(
            "[settings]\nibus_terminal_preedit = true\n[[expansion]]\ntrigger = \";123\"\nreplacement = \"literal\"\n[[expansion]]\ntrigger = ';12'\nmatch_mode = \"regex\"\nreplacement = \"REGEX\"\n",
            GNOME_TERMINAL_CAPS,
        );
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, ";1");
        assert_eq!(terminal.preedit, ";1", "the literal prefix is held");
        terminal.type_text(&mut adapter, "2");
        terminal.reset(&mut adapter);
        assert_eq!(terminal.sent, ";12");
        // Literal triggers still expand.
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, " ;123");
        terminal.reset(&mut adapter);
        assert_eq!(terminal.sent, " literal");
    }

    #[test]
    fn regex_matching_follows_the_focused_field_across_focus_changes_and_reloads() {
        const TOML: &str = "[settings]\ncompatibility_mode = \"tracked-focus\"\nibus_terminal_preedit = true\n[[expansion]]\ntrigger = '[0-9]kg'\nmatch_mode = \"regex\"\nreplacement = \"weight\"\n";
        let config = || Config::parse(TOML).unwrap();
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(config()).unwrap());
        let terminal_field = |adapter: &mut IbusEngineAdapter| {
            adapter.focus_out();
            adapter.focus_in();
            adapter.set_capabilities(GNOME_TERMINAL_CAPS);
            adapter.set_content_type(IBUS_INPUT_PURPOSE_TERMINAL, 0);
            let mut terminal = Terminal::default();
            terminal.type_text(adapter, "5kg");
            terminal.reset(adapter);
            terminal.sent
        };
        let text_field = |adapter: &mut IbusEngineAdapter| {
            adapter.focus_out();
            adapter.focus_in();
            adapter.set_capabilities(IBUS_CAP_SURROUNDING_TEXT);
            adapter.set_content_type(0, 0);
            let mut client = crate::tests::Client::default();
            client.type_text(adapter, "5kg");
            client.text()
        };
        for round in ["initial", "replace_config", "replace_validated_config"] {
            match round {
                "replace_config" => adapter.replace_config(config()).unwrap(),
                "replace_validated_config" => adapter
                    .replace_validated_config(Arc::new(config().validate_snapshot().unwrap())),
                _ => {}
            }
            assert_eq!(terminal_field(&mut adapter), "5kg", "{round}: terminal");
            assert_eq!(text_field(&mut adapter), "weight", "{round}: text field");
            assert_eq!(
                terminal_field(&mut adapter),
                "5kg",
                "{round}: terminal again"
            );
        }
    }

    #[test]
    fn multiline_permission_never_admits_other_control_characters() {
        let mut adapter = terminal_adapter(
            "[settings]\nibus_terminal_preedit = true\nterminal_paste_allow_multiline_typing = true\n[[expansion]]\ntrigger = \":esc\"\nreplacement = \"a\\u001b[2Jb\"\n",
            GNOME_TERMINAL_CAPS,
        );
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, ":esc");
        assert_eq!(terminal.sent, ":esc");
        assert!(terminal.preedit.is_empty());
    }

    #[test]
    fn line_breaks_need_the_multiline_opt_in() {
        let toml = |allow: bool| {
            format!(
                "[settings]\nibus_terminal_preedit = true\nterminal_paste_allow_multiline_typing = {allow}\n[[expansion]]\ntrigger = \":sig\"\nreplacement = \"a\\nb\"\n"
            )
        };
        let mut adapter = terminal_adapter(&toml(false), GNOME_TERMINAL_CAPS);
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, ":sig");
        assert_eq!(terminal.sent, ":sig");
        assert!(terminal.preedit.is_empty());

        let mut adapter = terminal_adapter(&toml(true), GNOME_TERMINAL_CAPS);
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, ":sig");
        assert_eq!(terminal.sent, "a\nb");
    }

    #[test]
    fn other_fields_keep_the_surrounding_text_rules() {
        let mut adapter = terminal_adapter(ENABLED, GNOME_TERMINAL_CAPS);
        adapter.set_content_type(0, 0);
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, ":sig");
        assert_eq!(terminal.sent, ":sig");
        assert!(terminal.preedit.is_empty());
    }

    #[test]
    fn password_fields_are_never_held() {
        let mut adapter = terminal_adapter(ENABLED, GNOME_TERMINAL_CAPS);
        // IBUS_INPUT_PURPOSE_PASSWORD.
        adapter.set_content_type(8, 0);
        let mut terminal = Terminal::default();
        terminal.type_text(&mut adapter, ":sig");
        assert_eq!(terminal.sent, ":sig");
        assert!(terminal.preedit.is_empty());
    }
}
