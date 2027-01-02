mod async_runtime;
pub(crate) mod cache;
pub mod command_runtime;
mod commands;
pub mod expansion;
pub mod explain;
mod hotkeys;
mod insertion;
pub mod matching;
mod policy;
mod preview_sandbox;
mod runtime_state;
mod state;
pub mod transaction;
mod undo;
mod usage;
pub use async_runtime::CompletionNotifier;
pub use commands::{
    BrokerOperation, BrokerProtocolFailure, BrokerUnavailableReason, CommandError,
    CommandErrorKind, CommandMetrics, ExpansionError, HotkeyError, HotkeyResult,
    ProcessWaitFailure, ProcessWaitOperation,
};
pub use explain::{CheckStatus, ExplainCheck, Explanation, RouteFit};
pub use hotkeys::{KeyBinding, KeyResolution};
pub use insertion::InsertError;
pub use matching::CaseStyle;
pub use state::ReservationId;
pub use state::{
    ExpansionResult, InputEvent, MatchPlan, PendingExpansionDispatch, PendingExpansionResult,
    SensitiveText, WindowContext,
};
pub use transaction::{
    route_limit, RouteLimit, TransactionOutcome, TransactionPhase, TransactionReport,
};

use cache::{ClipboardTriggers, CommandCacheEntry};
use expansion::MatchScratch;
use matching::GlobPattern;
use state::NormalizedWindowContext;

use async_runtime::{AsyncCommandJob, AsyncCommandRuntime, FormOrigin};
pub use command_runtime::{run_command, run_command_cancellable};
use command_runtime::{CommandMetricsState, QueueSendError};
pub use preview_sandbox::{command_preview_sandboxed, run_command_preview};

use crate::{
    AppFilter, CommandConfig, CommandEnvironment, Config, ConfigError, HotkeyConfig,
    InjectorCapabilities, KeyChord, Matcher,
};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, VecDeque},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex, RwLock,
    },
    time::{Duration, Instant},
};
use zeroize::{Zeroize, Zeroizing};

pub(crate) use crate::limits::{
    MAX_COMMAND_CACHE_BYTES, MAX_COMMAND_OUTPUT_BYTES, MAX_RESULTS_PER_EVENT,
    MAX_RESULT_BYTES_PER_EVENT,
};
const MINIMAL_COMMAND_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const ASYNC_COMMAND_QUEUE_CAPACITY: usize = 16;
const ASYNC_COMMAND_WORKER_COUNT: usize = 4;
const ASYNC_HOTKEY_WORKER_COUNT: usize = 1;
const ASYNC_COMMAND_POOL_QUEUE_CAPACITY: usize = 256;
const ASYNC_HOTKEY_POOL_QUEUE_CAPACITY: usize = 64;
const COMMAND_FAILURE_HISTORY_LIMIT: usize = 16;

/// Shared byte accounting for sensitive command-cache allocations. Engines
/// share only this counter; cached values remain owned by their engine.
pub struct CommandCacheBudget {
    max_bytes: usize,
    used_bytes: AtomicUsize,
}

impl CommandCacheBudget {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            used_bytes: AtomicUsize::new(0),
        }
    }

    pub fn used_bytes(&self) -> usize {
        self.used_bytes.load(Ordering::Acquire)
    }

    fn reserve(&self, bytes: usize) -> bool {
        self.used_bytes
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(bytes)
                    .filter(|next| *next <= self.max_bytes)
            })
            .is_ok()
    }

    fn release(&self, bytes: usize) {
        let _ = self
            .used_bytes
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                Some(used.saturating_sub(bytes))
            });
    }
}

/// A deferred command may only be delivered while the input context that
/// scheduled it is still current. Kept as a tiny shared predicate so worker
/// preflight and engine postflight use the same generation contract.
#[inline]
pub(crate) const fn input_generation_matches(expected: u64, current: u64) -> bool {
    expected == current
}

struct DeferredMatchReservation {
    id: ReservationId,
    matched_text: SensitiveText,
    command_backed: bool,
    /// [`ExpansionEngine::buffer_epoch`] once the match was consumed: while
    /// it is unchanged, the buffer holds exactly what followed the match.
    buffer_epoch: u64,
}

/// What an outcome reported for a deferred match applies to.
enum Settlement {
    /// The match is still reserved.
    Reserved(DeferredMatchReservation),
    /// The first outcome, but later input (or a reload) already released the
    /// reservation: where the output landed relative to the buffer is unknown.
    Released,
    /// The match already had an outcome.
    Repeated,
}

/// Maximum accepted size for opaque backend-provided toplevel identities.
pub const MAX_WINDOW_INSTANCE_ID_BYTES: usize = 192;

/// A cached [`crate::OnboardingMatcher`] and the configuration generation
/// it was built for.
pub(crate) struct DiagnosticMatcher {
    pub(crate) validated: Arc<crate::ValidatedConfig>,
    pub(crate) matcher: crate::OnboardingMatcher,
}

/// The sanitized diagnostics engine for one configuration generation (the
/// validated snapshot it belongs to), built at most once per generation.
/// `ExpansionEngine` is not `Sync`, so diagnoses on one engine never run
/// at the same time (the daemon runs them on one worker thread) and
/// cannot build it twice.
pub(crate) enum DiagnosticCache {
    Empty,
    Ready(Box<DiagnosticMatcher>),
    /// The engine cannot be built for this configuration.
    Failed(Arc<crate::ValidatedConfig>),
}

pub struct ExpansionEngine {
    config: Arc<Config>,
    /// The validated source snapshot remains alive for this engine's entire
    /// lifetime, so runtime matching and diagnostics share its interpretation.
    validated: Arc<crate::ValidatedConfig>,
    /// Runtime-only restrictions supplied by the host (for example command
    /// worker availability) are kept outside the immutable source snapshot.
    runtime_policy: crate::OrganizationPolicy,
    /// The host has determined that this engine's active route cannot satisfy
    /// the effective organization policy. Input may still be observed for
    /// lifecycle updates, but it must not produce automatic expansions.
    backend_policy_blocked: bool,
    compatibility_mode_override: Option<crate::CompatibilityMode>,
    /// Pairs of configured chords (the one that ran, the one it shadowed)
    /// already reported by [`Self::take_new_key_ambiguity`].
    reported_key_ambiguities: std::collections::HashSet<(String, String)>,
    /// Compiled app-id globs corresponding positionally to `app_filters`.
    app_filter_globs: Vec<Vec<Option<GlobPattern>>>,
    /// `settings.terminal_apps`, parsed and compiled.
    terminal_app_scope: Vec<(AppFilter, Option<GlobPattern>)>,
    /// How many leading `terminal_app_scope` entries come from
    /// `settings.terminal_apps` (the rest are `raw_capture_apps`).
    terminal_apps_len: usize,
    /// `settings.raw_capture_apps`, parsed and compiled for diagnostic and
    /// ownership checks against the explicit evdev fallback.
    raw_capture_app_scope: Vec<(AppFilter, Option<GlobPattern>)>,
    raw_capture_fallback_enabled: bool,
    /// Host restriction: expand automatically only in `terminal_apps`.
    terminal_apps_only: bool,
    matcher: Arc<Matcher>,
    /// Which triggers the focused window allows, so a trigger limited to
    /// another application neither holds back a shorter one nor hides it as
    /// the longest match. `None` when no active snippet has an `app_filter`:
    /// then every trigger is eligible and nothing is computed.
    eligible_triggers: Option<crate::EligibleTriggers>,
    /// What `eligible_triggers` was computed from, to skip recomputing it
    /// for window updates no filter reads (a retitle with no title filter).
    eligibility_inputs: Option<EligibilityInputs>,
    /// The trigger eligibility the buffered text was typed under, kept when
    /// eligibility changes between keystrokes (a retitle, or window context
    /// restored after a reload) until the next character is buffered. A
    /// trigger already complete when the change came may then only complete
    /// if it was allowed both when typed and now: a change cannot revive a
    /// refused trigger, nor promote a longer one over the shorter one that
    /// was pending. The inner `None` means every trigger was eligible.
    eligibility_when_typed: Option<Option<crate::EligibleTriggers>>,
    /// Reused temporary storage for NFC normalization and raw-offset mapping
    /// of decomposed input suffixes.
    match_scratch: MatchScratch,
    /// Named groups of the regex trigger being taken, read by
    /// [`Self::template_context`] while its replacement renders and wiped
    /// right after.
    regex_captures: std::sync::Arc<crate::FormValues>,
    buffer: VecDeque<char>,
    /// UTF-8 length of `buffer`, maintained with the character deque so
    /// grapheme backspace can address bounded suffix chunks without rescanning
    /// or materializing the complete history.
    buffered_bytes: usize,
    /// Number of non-ASCII scalars in `buffer`. An all-ASCII buffer is
    /// necessarily NFC, so matching can skip rescanning it on every input.
    non_ascii_buffer_chars: usize,
    max_buffer_chars: usize,
    /// Set whenever the buffer evicts a character from the front because it
    /// exceeded `max_buffer_chars`, and cleared only by `buffer.clear()`
    /// (a known boundary, e.g. after a match). Lets `match_allowed`
    /// distinguish "truly at the start of input" from "a preceding
    /// character existed but was evicted" -- the two cases an empty
    /// `rev().nth(length)` cannot tell apart on its own.
    buffer_truncated: bool,
    /// Set when an already delivered Enter or Tab emptied the buffer, until
    /// it is cleared again. The text before that key is unknown, and a
    /// Backspace on the empty buffer deletes the key and returns to it.
    after_delivered_key: bool,
    /// The sanitized engine diagnostics trace text with, built on first use
    /// for the current validated configuration and rebuilt when it changes.
    diagnostic_matcher: std::sync::Mutex<DiagnosticCache>,
    /// How many times the diagnostics engine was built, for tests.
    #[cfg(test)]
    diagnostic_builds: std::sync::atomic::AtomicUsize,
    /// For each buffered character, whether it begins an extended grapheme
    /// cluster, decided when it was typed. Boundary rules look only at a
    /// character and what precedes it, and at that moment up to
    /// `max_buffer_chars` of preceding text is still buffered, so eviction
    /// cannot later hide context a boundary depended on (`👩` before `‍💻`, or
    /// regional-indicator parity).
    grapheme_starts: VecDeque<bool>,
    /// How many regional indicators directly precede the cursor in the
    /// document, counted as typed so the count outlives eviction; `None`
    /// when the run began in unknown text. Flag pairing depends on the
    /// parity of the whole run, which the retained text alone may not show.
    regional_indicator_run: Option<usize>,
    /// User-initiated pause state. Independent from sensitive field detection.
    user_paused: bool,
    /// Compositor/backend signal that focused field is sensitive (password,
    /// OTP, etc.). Independent from user_paused.
    sensitive_focus: bool,
    /// Backend-reported active IME/dead-key/Compose composition state.
    composition_active: bool,
    /// Backend-specific isolation gate for direct executable commands. Named
    /// broker actions use their own IPC boundary and are not blocked by this.
    direct_commands_disabled: bool,
    command_cache: Vec<Option<CommandCacheEntry>>,
    command_cache_expirations: BinaryHeap<Reverse<(Instant, usize, u64)>>,
    next_command_cache_generation: u64,
    command_cache_access_clock: u64,
    command_cache_bytes: usize,
    command_cache_budget: Arc<CommandCacheBudget>,
    command_cache_limit_bytes: usize,
    current_window: Option<WindowContext>,
    normalized_window: Option<NormalizedWindowContext>,
    /// The most recent successful expansion, kept only until the very next
    /// event of any other kind (see `process`): `(text to type back,
    /// exact text to erase)`. Not set for a result with a `{{cursor}}`
    /// marker, since undoing after the user has typed more text at that
    /// repositioned cursor has no single well-defined "erase N characters
    /// backward" meaning.
    last_expansion: Option<(String, String)>,
    /// Trigger text removed while a deferred result is being prepared. The
    /// reservation is released only after successful injection; otherwise it
    /// is restored before subsequent input is matched.
    deferred_matches: Vec<DeferredMatchReservation>,
    /// Matches whose outcome was already reported.
    settled_matches: state::SettledMatches,
    /// Counts how often the buffer was cleared.
    buffer_epoch: u64,
    /// How many trailing buffer characters were restored from deferred
    /// reservations. They already matched once, so they are context for
    /// later input but must not complete a trigger again on their own.
    restored_reservation_chars: usize,
    /// Bounded content-free categories for command completions that never
    /// reached output. Hosts drain these into their diagnostics surfaces.
    command_failures: VecDeque<CommandErrorKind>,
    input_generation: u64,
    shared_input_generation: Arc<AtomicU64>,
    /// Serializes context invalidation with the irreversible spawn boundary
    /// for direct expansion commands. A stale command either spawns before an
    /// input transition is applied, or observes the new generation and is
    /// refused; it cannot pass the generation check and spawn across it.
    command_start_gate: Arc<Mutex<()>>,
    /// Authorization epoch for snippet forms, separate from the input
    /// generation (WX-1230E-01). A form survives the focus excursion to its
    /// own window, so it cannot follow the input generation; a pause revokes
    /// it instead. A form job remembers the epoch it was opened under and is
    /// refused, before starting its action and before any output, once the
    /// epoch moved on. Resuming never makes an older form valid again.
    form_authorization: Arc<AtomicU64>,
    async_commands: Option<AsyncCommandRuntime>,
    /// Called by expansion workers after each completion is queued, so a host
    /// without its own event loop can drain results on wakeup instead of
    /// polling. Shared with running workers so it can be set at any time.
    completion_notifier: Arc<RwLock<Option<CompletionNotifier>>>,
    expansion_metrics: Arc<CommandMetricsState>,
    hotkey_metrics: Arc<CommandMetricsState>,
    /// Whether a terminating character is carried through the replacement:
    /// erased together with the trigger and typed again after the insert.
    /// Every live source has already delivered the delimiter to the
    /// application by the time it matches (the input method commits each
    /// typed character; evdev is non-exclusive), so hosts keep this enabled.
    reinsert_terminators: bool,
    /// Set by a host that can confirm only literal trigger text (IBus
    /// terminal preedit): regex triggers do not match while it is set.
    literal_triggers_only: bool,
    /// Environment and include values for templates, built once per config.
    template_base: crate::TemplateContext,
    /// Supplied by the host when it can read the clipboard.
    clipboard: Option<crate::ClipboardReader>,
    /// Optional host hook that starts a clipboard read early (see
    /// [`ExpansionEngine::set_clipboard_prefetch`]).
    clipboard_prefetch: Option<crate::ClipboardPrefetch>,
    /// Forward trie of the effective triggers of `{{clipboard}}` snippets,
    /// used only to decide when to prefetch. `None` when there are none.
    clipboard_triggers: Option<Arc<ClipboardTriggers>>,
    /// The prefetch hook already fired for the prefix currently being typed.
    clipboard_prefetch_armed: bool,
    /// Applied expansions not yet collected by the host; see
    /// [`ExpansionEngine::drain_usage_events`].
    usage_events: VecDeque<(u64, crate::UsageEvent)>,
    /// Events evicted when the host does not collect usage events promptly.
    usage_events_dropped: u64,
    /// A snippet form is open; capture is suspended until it completes.
    form_active: bool,
    /// What the host's current output route guarantees about erasing the
    /// trigger. A form completes after focus has left and returned, so the
    /// caret may have moved (a mouse click is invisible to every capture
    /// backend); forms are opened and applied only when the route refuses to
    /// replace unless the trigger is still at the cursor.
    form_replacement_guarantee: crate::ReplacementGuarantee,
}

/// The window details trigger eligibility was computed from.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EligibilityInputs {
    window_known: bool,
    app_id: Option<String>,
    /// Only when some active filter reads the title.
    title: Option<String>,
}

impl ExpansionEngine {
    /// Whether the active snippet snapshot needs focused-window titles for
    /// an explicitly configured `title_contains` filter. Window trackers
    /// should request title metadata only while this is true.
    pub fn requires_window_titles(&self) -> bool {
        !self.runtime_policy.disable_title_matching
            && self
                .config
                .expansion
                .iter()
                .zip(self.validated.app_filters.iter())
                .filter(|(expansion, _)| self.config.expansion_is_active(expansion))
                .flat_map(|(_, filters)| filters.iter())
                .any(|filter| matches!(filter, AppFilter::TitleContains(_)))
    }

    /// Resolve KWin process identities when an exact executable or explicit
    /// process-name filter is configured, or when terminal-only mode needs a
    /// fallback for a compositor-only window identity.
    pub fn requires_process_executable_identity(&self) -> bool {
        let expansion_filter_requires_process = self
            .config
            .expansion
            .iter()
            .zip(self.validated.app_filters.iter())
            .filter(|(expansion, _)| self.config.expansion_is_active(expansion))
            .flat_map(|(_, filters)| filters.iter())
            .any(|filter| {
                matches!(
                    filter,
                    AppFilter::ProcessExecutableExact(_) | AppFilter::ProcessNameExact(_)
                )
            });
        expansion_filter_requires_process
            || self.terminal_app_scope.iter().any(|(filter, _)| {
                matches!(
                    filter,
                    AppFilter::ProcessExecutableExact(_) | AppFilter::ProcessNameExact(_)
                )
            })
            || (self.terminal_apps_only && !self.terminal_app_scope.is_empty())
    }

    /// The immutable validated source and derived metadata used by this
    /// engine. Runtime-only host restrictions are exposed separately through
    /// policy diagnostics and do not mutate the snapshot.
    pub fn validated_config(&self) -> &Arc<crate::ValidatedConfig> {
        &self.validated
    }

    pub fn new(config: Config) -> Result<Self, ConfigError> {
        Self::new_with_snippets(config, None)
    }

    /// Construct an engine using an externally supplied static snippet
    /// library for template validation and rendering. Trigger matching still
    /// compiles only the expansions in `config`.
    pub fn new_with_snippets(
        config: Config,
        snippets: Option<Arc<crate::SnippetLibrary>>,
    ) -> Result<Self, ConfigError> {
        let validated = Arc::new(config.validate_snapshot_with_snippets(snippets)?);
        Ok(Self::from_validated(validated))
    }

    /// Construct directly from a snapshot that has already passed the full
    /// validator. Reload and preview paths can carry the same object through
    /// validation and engine construction without reparsing derived data.
    pub fn from_validated(validated: Arc<crate::ValidatedConfig>) -> Self {
        let config = Arc::clone(&validated.config);
        // Triggers match literally (see `Matcher`, a case-sensitive char
        // trie), so a `propagate_case` expansion is matched by inserting
        // its uppercase and capitalized forms as additional trigger
        // strings mapped to the same config entry, rather than by making
        // matching itself case-insensitive (which would affect every
        // expansion, not just ones that opted in). `take_match` later reads
        // back which form was actually typed to decide how to case the
        // replacement. Validation builds these from `effective_triggers()`
        // and rejects collisions across exactly these variants, so its
        // result is reused here instead of being recomputed.
        // Snapshot validation caps effective triggers far below the matcher's
        // representable index count. Keep the public constructor fallible for
        // arbitrary callers; this internal boundary consumes validated data.
        let matcher = Arc::clone(&validated.matcher);
        let app_filter_globs = validated
            .app_filters
            .iter()
            .map(|filters| {
                filters
                    .iter()
                    .map(|filter| match filter {
                        AppFilter::AppIdGlob(pattern) => Some(GlobPattern::compile(pattern)),
                        _ => None,
                    })
                    .collect()
            })
            .collect();
        let raw_capture_fallback_enabled = config.settings.raw_capture_fallback_enabled;
        let raw_capture_apps = if raw_capture_fallback_enabled {
            config.settings.raw_capture_apps.as_slice()
        } else {
            &[]
        };
        let terminal_apps_len = config
            .settings
            .terminal_apps
            .iter()
            .filter(|raw| AppFilter::parse(raw).is_some())
            .count();
        let terminal_app_scope = config
            .settings
            .terminal_apps
            .iter()
            .chain(raw_capture_apps.iter())
            .filter_map(|raw| AppFilter::parse(raw))
            .map(|filter| {
                let glob = match &filter {
                    AppFilter::AppIdGlob(pattern) => Some(GlobPattern::compile(pattern)),
                    _ => None,
                };
                (filter, glob)
            })
            .collect();
        let raw_capture_app_scope = config
            .settings
            .raw_capture_apps
            .iter()
            .filter_map(|raw| AppFilter::parse(raw))
            .map(|filter| {
                let glob = match &filter {
                    AppFilter::AppIdGlob(pattern) => Some(GlobPattern::compile(pattern)),
                    _ => None,
                };
                (filter, glob)
            })
            .collect();
        let template_base =
            config.template_context_with_snippets(None, Arc::clone(&validated.snippets));
        let max_buffer_chars = config.settings.max_buffer_chars;
        let command_cache = std::iter::repeat_with(|| None)
            .take(config.expansion.len())
            .collect();
        let mut engine = Self {
            config,
            validated: Arc::clone(&validated),
            runtime_policy: validated.resolved_policy.clone(),
            backend_policy_blocked: false,
            compatibility_mode_override: None,
            reported_key_ambiguities: std::collections::HashSet::new(),
            app_filter_globs,
            terminal_app_scope,
            terminal_apps_len,
            raw_capture_app_scope,
            raw_capture_fallback_enabled,
            terminal_apps_only: false,
            matcher,
            eligible_triggers: None,
            eligibility_inputs: None,
            eligibility_when_typed: None,
            match_scratch: MatchScratch::default(),
            regex_captures: Default::default(),
            buffer: VecDeque::new(),
            buffered_bytes: 0,
            non_ascii_buffer_chars: 0,
            max_buffer_chars,
            buffer_truncated: false,
            after_delivered_key: false,
            diagnostic_matcher: std::sync::Mutex::new(DiagnosticCache::Empty),
            #[cfg(test)]
            diagnostic_builds: std::sync::atomic::AtomicUsize::new(0),
            grapheme_starts: VecDeque::new(),
            regional_indicator_run: Some(0),
            user_paused: false,
            sensitive_focus: false,
            composition_active: false,
            direct_commands_disabled: false,
            command_cache,
            command_cache_expirations: BinaryHeap::new(),
            next_command_cache_generation: 0,
            command_cache_access_clock: 0,
            command_cache_bytes: 0,
            command_cache_budget: Arc::new(CommandCacheBudget::new(MAX_COMMAND_CACHE_BYTES)),
            command_cache_limit_bytes: MAX_COMMAND_CACHE_BYTES,
            current_window: None,
            normalized_window: None,
            last_expansion: None,
            deferred_matches: Vec::new(),
            settled_matches: state::SettledMatches::default(),
            buffer_epoch: 0,
            restored_reservation_chars: 0,
            command_failures: VecDeque::with_capacity(COMMAND_FAILURE_HISTORY_LIMIT),
            input_generation: 0,
            shared_input_generation: Arc::new(AtomicU64::new(0)),
            command_start_gate: Arc::new(Mutex::new(())),
            form_authorization: Arc::new(AtomicU64::new(0)),
            async_commands: None,
            completion_notifier: Arc::new(RwLock::new(None)),
            expansion_metrics: Arc::new(CommandMetricsState::new()),
            hotkey_metrics: Arc::new(CommandMetricsState::new()),
            reinsert_terminators: true,
            literal_triggers_only: false,
            template_base,
            clipboard: None,
            clipboard_prefetch: None,
            clipboard_triggers: validated.clipboard_triggers.clone(),
            clipboard_prefetch_armed: false,
            usage_events: VecDeque::new(),
            usage_events_dropped: 0,
            form_active: false,
            form_replacement_guarantee: crate::ReplacementGuarantee::Unsupported,
        };
        engine.refresh_trigger_eligibility(true);
        engine
    }

    /// Recompute [`ExpansionEngine::eligible_triggers`] after anything an
    /// `app_filter` reads may have changed. Skipped when the inputs the
    /// filters actually read (application ID, and the title only if some
    /// filter reads it) are unchanged; `force` after a policy or snippet
    /// change. A trigger typed while it was not allowed cannot complete
    /// once it is: see `eligibility_when_typed`.
    pub(super) fn refresh_trigger_eligibility(&mut self, force: bool) {
        let active_filtered = || {
            self.config.expansion.iter().filter(|expansion| {
                !expansion.app_filter.is_empty() && self.config.expansion_is_active(expansion)
            })
        };
        if active_filtered().next().is_none() {
            self.remember_eligibility_when_typed(None);
            self.eligibility_inputs = None;
            return;
        }
        let reads_title = !self.runtime_policy.disable_title_matching
            && self
                .config
                .expansion
                .iter()
                .zip(self.validated.app_filters.iter())
                .filter(|(expansion, _)| self.config.expansion_is_active(expansion))
                .flat_map(|(_, filters)| filters.iter())
                .any(|filter| matches!(filter, AppFilter::TitleContains(_)));
        let inputs = EligibilityInputs {
            window_known: self.normalized_window.is_some(),
            app_id: self
                .normalized_window
                .as_ref()
                .and_then(|window| window.app_id.clone()),
            title: reads_title
                .then(|| {
                    self.normalized_window
                        .as_ref()
                        .and_then(|window| window.title.clone())
                })
                .flatten(),
        };
        if !force
            && self.eligible_triggers.is_some()
            && self.eligibility_inputs.as_ref() == Some(&inputs)
        {
            return;
        }
        // One filter evaluation per snippet, shared by its aliases and case
        // variants.
        let allowed: Vec<bool> = self
            .config
            .expansion
            .iter()
            .enumerate()
            .map(|(index, expansion)| self.app_filter_allows(index, expansion))
            .collect();
        let eligible = self.matcher.eligible_triggers(|index| {
            self.validated
                .effective_triggers
                .get(index)
                .is_some_and(|(config_index, _)| allowed[*config_index])
        });
        self.remember_eligibility_when_typed(Some(eligible));
        self.eligibility_inputs = Some(inputs);
    }

    /// Install `eligible`, keeping what the buffered text was typed under
    /// (see `eligibility_when_typed`) if this is the first change since the
    /// last buffered character.
    fn remember_eligibility_when_typed(&mut self, eligible: Option<crate::EligibleTriggers>) {
        let previous = std::mem::replace(&mut self.eligible_triggers, eligible);
        if self.eligibility_when_typed.is_none() && !self.buffer.is_empty() {
            self.eligibility_when_typed = Some(previous);
        }
    }

    /// Replace the library portion of template context without rebuilding the
    /// trigger matcher. Editor previews use this to retain `{{snippet:name}}`
    /// semantics while compiling only the draft trigger.
    pub fn set_template_context(&mut self, context: crate::TemplateContext) {
        self.template_base = context;
    }

    /// Apply administrator-owned policy to an already constructed engine.
    /// This changes policy metadata only; matching state and runtime state are
    /// preserved.
    pub fn apply_administrator_policy(
        &mut self,
        policy: &crate::OrganizationPolicy,
    ) -> Result<(), ConfigError> {
        let mut candidate = (*self.config).clone();
        candidate.apply_administrator_policy(policy)?;
        let validated = Arc::new(
            candidate
                .validate_snapshot_with_snippets(Some(Arc::clone(&self.validated.snippets)))?,
        );
        self.config = Arc::clone(&validated.config);
        self.runtime_policy = validated.resolved_policy.clone();
        self.validated = validated;
        self.refresh_trigger_eligibility(true);
        Ok(())
    }

    /// Refuse automatic expansion when the connected route cannot satisfy the
    /// effective policy. This is refreshed when a configuration is promoted
    /// or a backend is reconnected.
    pub fn set_backend_policy_blocked(&mut self, blocked: bool) {
        if self.backend_policy_blocked != blocked {
            self.backend_policy_blocked = blocked;
            self.on_reset();
            // An undo record would replay output through the blocked route.
            self.clear_undo_state();
        }
    }

    pub fn backend_policy_blocked(&self) -> bool {
        self.backend_policy_blocked
    }

    /// Configure whether a match's terminating delimiter is erased with the
    /// trigger and reinserted after the replacement. Enabled by default; only
    /// a host whose source withholds the delimiter from the application
    /// should disable it.
    pub fn set_reinsert_terminators(&mut self, enabled: bool) {
        self.reinsert_terminators = enabled;
    }

    /// The configured rolling-buffer size: no match is longer than this.
    pub fn max_buffer_chars(&self) -> usize {
        self.max_buffer_chars
    }

    pub fn reinserts_terminators(&self) -> bool {
        self.reinsert_terminators
    }

    /// Match only literal triggers while `enabled`. A host that confirms a
    /// replacement against text it held back itself (IBus terminal preedit
    /// holds only literal trigger prefixes) cannot confirm what a regex
    /// matched, so a regex trigger there must not match at all, rather
    /// than match, be refused, and discard a literal trigger in progress.
    pub fn set_literal_triggers_only(&mut self, enabled: bool) {
        self.literal_triggers_only = enabled;
    }

    /// Supply the clipboard reader for `{{clipboard}}`. It is used only when
    /// the configuration enables the variable and policy allows it.
    pub fn set_clipboard_reader(&mut self, reader: Option<crate::ClipboardReader>) {
        self.clipboard = reader;
    }

    /// Supply a hook that starts a clipboard read as soon as the typed text
    /// can only be completed into a `{{clipboard}}` snippet, so the render
    /// does not wait for `wl-paste`. Called at most once per typed prefix,
    /// and only when the clipboard variable is enabled and allowed.
    pub fn set_clipboard_prefetch(&mut self, prefetch: Option<crate::ClipboardPrefetch>) {
        self.clipboard_prefetch = prefetch;
    }

    /// The registered prefetch hook, for carrying it across a reload.
    pub fn clipboard_prefetch(&self) -> Option<crate::ClipboardPrefetch> {
        self.clipboard_prefetch.clone()
    }

    /// Fire the prefetch hook when a clipboard trigger is being typed.
    pub(crate) fn maybe_prefetch_clipboard(&mut self) {
        let (Some(prefetch), Some(triggers)) = (&self.clipboard_prefetch, &self.clipboard_triggers)
        else {
            return;
        };
        let enforcement = self.config.organization.effective_enforcement_policy();
        if !self.config.settings.allow_clipboard
            || self.config.settings.clipboard_mode != crate::ClipboardMode::Prefetch
            || enforcement.disable_clipboard
            || self.clipboard.is_none()
        {
            return;
        }
        if triggers.prefix_pending(&self.buffer) {
            if !self.clipboard_prefetch_armed {
                self.clipboard_prefetch_armed = true;
                (prefetch.0)();
            }
        } else {
            self.clipboard_prefetch_armed = false;
        }
    }

    /// The registered clipboard reader, for carrying it across a reload.
    pub fn clipboard_reader(&self) -> Option<crate::ClipboardReader> {
        self.clipboard.clone()
    }

    /// The context a snippet renders with right now.
    pub(crate) fn template_context(&self) -> crate::TemplateContext {
        let enforcement = self.config.organization.effective_enforcement_policy();
        crate::TemplateContext {
            env: std::sync::Arc::clone(&self.template_base.env),
            snippets: std::sync::Arc::clone(&self.template_base.snippets),
            clipboard: self
                .clipboard
                .clone()
                .filter(|_| self.config.settings.allow_clipboard && !enforcement.disable_clipboard),
            session_context: self.template_base.session_context.clone(),
            captures: std::sync::Arc::clone(&self.regex_captures),
            ..crate::TemplateContext::system()
        }
    }

    /// Render expansion `index` from the template compiled at validation.
    pub(crate) fn render_replacement(
        &self,
        index: usize,
    ) -> Result<(SensitiveText, Option<usize>), crate::TemplateError> {
        match self
            .validated
            .compiled_templates
            .get(index)
            .and_then(Option::as_ref)
        {
            Some(compiled) => compiled.render_sensitive_with_cursor(&self.template_context()),
            None => crate::template::render_template_with_cursor_sensitive(
                &self.config.expansion[index].replacement,
                &self.template_context(),
            ),
        }
    }

    /// Register a wakeup for asynchronous expansion completions. Applies to
    /// workers that are already running as well as ones started later.
    pub fn set_completion_notifier(&mut self, notifier: Option<CompletionNotifier>) {
        match self.completion_notifier.write() {
            Ok(mut guard) => *guard = notifier,
            Err(poisoned) => *poisoned.into_inner() = notifier,
        }
    }

    /// The registered completion wakeup, for carrying it across a reload.
    pub fn completion_notifier(&self) -> Option<CompletionNotifier> {
        match self.completion_notifier.read() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Run command-backed expansions and hotkey actions on separate bounded
    /// worker queues. A slow expansion command cannot delay an urgent hotkey.
    /// This is enabled by the daemon; CLI and GUI previews remain synchronous
    /// so an explicit preview call can return its result directly.
    pub fn enable_async_commands(&mut self) -> bool {
        if self.async_commands.is_some() {
            return true;
        }
        let Some(runtime) = AsyncCommandRuntime::start(
            Arc::clone(&self.shared_input_generation),
            Arc::clone(&self.command_start_gate),
            Arc::clone(&self.form_authorization),
            Arc::clone(&self.completion_notifier),
            Arc::clone(&self.expansion_metrics),
            Arc::clone(&self.hotkey_metrics),
        ) else {
            return false;
        };
        self.async_commands = Some(runtime);
        true
    }

    /// Whether this configuration has enabled command expansions, form
    /// expansions, or hotkeys that need the asynchronous command runtime.
    pub fn requires_async_workers(&self) -> bool {
        self.config
            .expansion
            .iter()
            .enumerate()
            .any(|(index, expansion)| {
                self.config.expansion_is_active(expansion)
                    && (expansion.command.is_some()
                        || self
                            .validated
                            .form_fields
                            .get(index)
                            .is_some_and(Option::is_some))
            })
            || self.config.hotkey.iter().any(|hotkey| hotkey.enabled)
    }

    /// Return completed command expansions that are still safe to apply.
    /// Any intervening input, focus, pause, or window event advances the
    /// generation and causes late output to be discarded rather than erasing
    /// text at a cursor that may have moved.
    pub fn drain_completed_commands(&mut self) -> Vec<ExpansionResult> {
        let Some(runtime) = self.async_commands.as_ref() else {
            return Vec::new();
        };
        let completions: Vec<_> = runtime.receiver.try_iter().collect();
        let form_result_ready = Arc::clone(&runtime.form_result_ready);
        let mut results = Vec::new();
        for completion in completions {
            if let Some(origin) = &completion.form {
                self.form_active = false;
                form_result_ready.store(false, Ordering::Release);
                let output = match completion.output {
                    Ok(output) => output,
                    Err(error) => {
                        self.remember_command_failure(error.kind());
                        self.restore_failed_command_match(completion.result.reservation);
                        continue;
                    }
                };
                // Apply only where the form was opened: focus must be back in
                // that exact toplevel, not merely another window of the same
                // application. Backends without a strong window ID never
                // start a form job (see queue_form).
                let returned_to_origin = self.normalized_window.as_ref().is_some_and(|window| {
                    window.app_id == origin.app_id
                        && window.instance_id.as_deref() == Some(origin.instance_id.as_str())
                });
                let target_verifiable = self.form_target_verifiable();
                let revoked =
                    origin.authorization != self.form_authorization.load(Ordering::Acquire);
                let failure_kind = if self.sensitive_focus || self.user_paused || revoked {
                    Some(CommandErrorKind::UnsafeContext)
                } else if !returned_to_origin || !target_verifiable {
                    Some(CommandErrorKind::WindowIdentity)
                } else {
                    None
                };
                if let Some(kind) = failure_kind {
                    self.remember_command_failure(kind);
                    self.restore_failed_command_match(completion.result.reservation);
                    continue;
                }
                let mut result = completion.result;
                let (output, cursor_offset) = match finalize_output(
                    &result.matched_text,
                    output,
                    result.cursor_offset,
                    self.config.expansion[completion.config_index].propagate_case,
                    [
                        self.config.organization.max_replacement_size,
                        completion.additional_max_size,
                    ],
                ) {
                    Ok(finalized) => finalized,
                    Err(error) => {
                        self.remember_command_failure(error.kind());
                        self.restore_failed_command_match(result.reservation);
                        continue;
                    }
                };
                result.cursor_offset = cursor_offset;
                result.set_output(output);
                results.push(result);
                continue;
            }
            let output = match completion.output {
                Ok(output) => output,
                Err(error) => {
                    self.remember_command_failure(error.kind());
                    self.restore_failed_command_match(completion.result.reservation);
                    continue;
                }
            };

            // Postflight policy: the output must still belong to the current
            // input generation, and the session must not have become paused
            // or sensitive while the command ran.
            if !self.postflight_allows(completion.generation) {
                let kind = if self.sensitive_focus || self.user_paused {
                    CommandErrorKind::UnsafeContext
                } else {
                    CommandErrorKind::StaleInput
                };
                self.remember_command_failure(kind);
                self.restore_failed_command_match(completion.result.reservation);
                continue;
            }
            let limits = [
                self.config.organization.max_replacement_size,
                completion.additional_max_size,
            ];
            // The cache keeps the command's own output: each use applies the
            // casing its trigger was typed in, and checks that result.
            if completion.cache_ms > 0 && within_size_limits(output.len(), limits).is_ok() {
                self.cache_command_output(
                    completion.config_index,
                    completion.cache_ms,
                    output.clone(),
                );
            }
            let mut result = completion.result;
            match finalize_output(
                &result.matched_text,
                output,
                None,
                self.config.expansion[completion.config_index].propagate_case,
                limits,
            ) {
                Ok((output, _)) => result.set_output(output),
                Err(error) => {
                    self.remember_command_failure(error.kind());
                    self.restore_failed_command_match(result.reservation);
                    continue;
                }
            }
            results.push(result);
        }
        results
    }

    /// Drain bounded, content-free reasons why completed command expansions
    /// were discarded before reaching the output backend.
    pub fn drain_command_failures(&mut self) -> Vec<CommandErrorKind> {
        self.command_failures.drain(..).collect()
    }

    fn remember_command_failure(&mut self, kind: CommandErrorKind) {
        if self.command_failures.len() == COMMAND_FAILURE_HISTORY_LIMIT {
            self.command_failures.pop_front();
        }
        self.command_failures.push_back(kind);
    }

    /// Complete a deferred match after caller-side preflight policy approval.
    /// Cache and case state are prepared here; undo state is committed only
    /// after the caller successfully injects the returned result.
    /// `additional_max_size` is a separately loaded administrator limit;
    /// zero means that only the limit carried by the engine is applied.
    fn execute_pending_inline(
        &mut self,
        pending: PendingExpansionResult,
        additional_max_size: usize,
    ) -> Result<ExpansionResult, CommandError> {
        // Static results are completed immediately after their input event has
        // been parsed, so a later scalar in that same event may have advanced
        // the per-scalar generation. Command-backed results must still match
        // the current generation because they can complete asynchronously.
        if (pending.command.is_some() && pending.generation != self.input_generation)
            || self.user_paused
            || self.sensitive_focus
            || (pending.command.is_some() && pending.captured_window != self.current_window)
        {
            return Err(CommandError::StaleInput);
        }
        if pending
            .command
            .as_ref()
            .is_some_and(|command| self.command_execution_disabled(command))
        {
            return Err(CommandError::PolicyBlocked);
        }

        let command_backed = pending.command.is_some();
        let clipboard_class = pending.template_text.clipboard_content_class();
        let output = if let Some(cached) = pending.cached_output {
            cached
        } else if let Some(command) = &pending.command {
            run_command(command)?.into()
        } else {
            pending.template_text
        };

        let limits = [pending.max_replacement_size, additional_max_size];
        if command_backed
            && pending.cache_ms > 0
            && within_size_limits(output.len(), limits).is_ok()
        {
            self.cache_command_output(pending.config_index, pending.cache_ms, output.clone());
        }

        let (mut insert, cursor_offset) = finalize_output(
            &pending.matched_text,
            output,
            pending.cursor_offset,
            pending.propagate_case,
            limits,
        )?;
        insert.set_clipboard_content_class(clipboard_class);
        Ok(ExpansionResult {
            snippet_id: pending.snippet_id,
            trigger: pending.trigger,
            matched_text: pending.matched_text,
            insert,
            cursor_offset,
            reinsert_after: pending.reinsert_after,
            command_backed,
            undoable: pending.undoable,
            folded_suffix_chars: 0,
            reservation: Some(pending.reservation),
        })
    }

    /// Complete static/cache-hit matches immediately and queue uncached
    /// commands on the bounded expansion worker. Command execution never
    /// falls back to the caller thread when workers are unavailable.
    pub fn dispatch_pending_with_policy(
        &mut self,
        pending: PendingExpansionResult,
        additional_max_size: usize,
    ) -> Result<PendingExpansionDispatch, CommandError> {
        let reservation = pending.reservation;
        if (pending.command.is_some() && pending.generation != self.input_generation)
            || self.user_paused
            || self.sensitive_focus
            || (pending.command.is_some() && pending.captured_window != self.current_window)
        {
            if pending.command.is_some() {
                self.restore_failed_command_match(Some(reservation));
            } else {
                self.restore_deferred_match(reservation);
            }
            return Err(CommandError::StaleInput);
        }
        if pending
            .command
            .as_ref()
            .is_some_and(|command| self.command_execution_disabled(command))
        {
            self.restore_failed_command_match(Some(reservation));
            return Err(CommandError::PolicyBlocked);
        }
        if let Some(fields) = pending.form.clone() {
            return self.queue_form(pending, fields, additional_max_size);
        }

        let Some(command) = pending.command.as_ref() else {
            return match self.execute_pending_inline(pending, additional_max_size) {
                Ok(result) => Ok(PendingExpansionDispatch::Ready(result)),
                Err(error) => {
                    self.restore_deferred_match(reservation);
                    Err(error)
                }
            };
        };
        if pending.cached_output.is_some() {
            return match self.execute_pending_inline(pending, additional_max_size) {
                Ok(result) => Ok(PendingExpansionDispatch::Ready(result)),
                Err(error) => {
                    self.restore_deferred_match(reservation);
                    Err(error)
                }
            };
        }

        let Some(runtime) = self.async_commands.as_ref() else {
            self.restore_deferred_match(reservation);
            return Err(CommandError::WorkerUnavailable);
        };
        let mut placeholder = SensitiveText::default();
        placeholder.set_clipboard_content_class(pending.template_text.clipboard_content_class());
        let result = ExpansionResult {
            snippet_id: pending.snippet_id.clone(),
            trigger: pending.trigger,
            matched_text: pending.matched_text,
            insert: placeholder,
            cursor_offset: pending.cursor_offset,
            reinsert_after: pending.reinsert_after,
            command_backed: true,
            undoable: pending.undoable,
            folded_suffix_chars: 0,
            reservation: Some(pending.reservation),
        };
        let job = AsyncCommandJob::Expansion {
            config_index: pending.config_index,
            generation: pending.generation,
            additional_max_size,
            command: command.clone(),
            result,
        };
        if let Err(error) = runtime.try_send_command(job) {
            self.restore_deferred_match(reservation);
            return Err(match error {
                QueueSendError::Full => CommandError::QueueFull,
                QueueSendError::Unavailable => CommandError::WorkerUnavailable,
            });
        }
        Ok(PendingExpansionDispatch::Queued)
    }

    fn queue_form(
        &mut self,
        pending: PendingExpansionResult,
        fields: Arc<Vec<crate::FormField>>,
        additional_max_size: usize,
    ) -> Result<PendingExpansionDispatch, CommandError> {
        let reservation = pending.reservation;
        if self.form_active || pending.generation != self.input_generation {
            self.restore_deferred_match(reservation);
            return Err(CommandError::StaleInput);
        }
        let authorization = self.form_authorization.load(Ordering::Acquire);
        let origin = self.normalized_window.as_ref().and_then(|window| {
            let instance_id = window.instance_id.as_ref()?;
            (!instance_id.is_empty() && instance_id.len() <= MAX_WINDOW_INSTANCE_ID_BYTES).then(
                || FormOrigin {
                    app_id: window.app_id.clone(),
                    instance_id: instance_id.clone(),
                    authorization,
                },
            )
        });
        let Some(origin) = origin else {
            self.restore_deferred_match(reservation);
            return Err(CommandError::WindowIdentityUnavailable);
        };
        if !self.form_target_verifiable() {
            self.restore_deferred_match(reservation);
            return Err(CommandError::FormTargetUnverifiable);
        }
        let Some(runtime) = self.async_commands.as_ref() else {
            self.restore_deferred_match(reservation);
            return Err(CommandError::WorkerUnavailable);
        };
        let command_backed = pending.command.is_some();
        let job = AsyncCommandJob::Form {
            config_index: pending.config_index,
            additional_max_size,
            template: pending.form_template.unwrap_or_else(|| Arc::from("")),
            fields,
            command: pending.command.clone(),
            context: Box::new(self.template_context()),
            title: pending.trigger.to_string(),
            case_style: pending
                .propagate_case
                .then(|| CaseStyle::classify(&pending.matched_text)),
            origin,
            result: ExpansionResult {
                snippet_id: pending.snippet_id,
                trigger: pending.trigger,
                matched_text: pending.matched_text,
                insert: {
                    let mut placeholder = SensitiveText::default();
                    placeholder.set_clipboard_content_class(
                        pending.template_text.clipboard_content_class(),
                    );
                    placeholder
                },
                cursor_offset: None,
                reinsert_after: pending.reinsert_after,
                command_backed,
                undoable: pending.undoable,
                folded_suffix_chars: 0,
                reservation: Some(pending.reservation),
            },
        };
        if let Err(error) = runtime.try_send_command(job) {
            self.restore_deferred_match(reservation);
            return Err(match error {
                QueueSendError::Full => CommandError::QueueFull,
                QueueSendError::Unavailable => CommandError::WorkerUnavailable,
            });
        }
        self.form_active = true;
        Ok(PendingExpansionDispatch::Queued)
    }

    /// Declare the current output route's replacement guarantee. Hosts must
    /// keep this current; the default refuses every form.
    pub fn set_form_replacement_guarantee(&mut self, guarantee: crate::ReplacementGuarantee) {
        self.form_replacement_guarantee = guarantee;
    }

    pub fn form_replacement_guarantee(&self) -> crate::ReplacementGuarantee {
        self.form_replacement_guarantee
    }

    fn form_target_verifiable(&self) -> bool {
        self.form_replacement_guarantee >= crate::ReplacementGuarantee::VerifiedSurroundingText
    }

    /// Whether a deferred result still holds its trigger reservation: it was
    /// matched and dispatched but neither injected nor restored yet, as while
    /// its command runs on the expansion worker.
    pub fn has_deferred_reservations(&self) -> bool {
        !self.deferred_matches.is_empty()
    }

    /// Whether a deferred result came from a regex trigger. Call it while
    /// handling the event that produced the result, before the configuration
    /// can change. A result this engine cannot place counts as regex, so a
    /// host that refuses regex matches fails closed.
    pub fn pending_is_regex(&self, pending: &PendingExpansionResult) -> bool {
        self.config
            .expansion
            .get(pending.config_index)
            .is_none_or(|expansion| expansion.is_regex())
    }

    /// Restore a deferred trigger when its result will not be injected. The
    /// trigger is put back before any later input (such as the delimiter that
    /// completed it) so matcher order remains the same as the non-exclusive
    /// application's input stream. Does nothing for a match that is already
    /// settled.
    pub fn restore_deferred_match(&mut self, reservation: ReservationId) {
        if let Settlement::Reserved(reserved) = self.settle(reservation) {
            self.restore_reserved(&reserved.matched_text, reserved.buffer_epoch);
        }
        debug_assert!(self.buffer.len() <= self.max_buffer_chars);
    }

    /// Take in an outcome for a deferred match. Only the first one counts.
    fn settle(&mut self, id: ReservationId) -> Settlement {
        let reserved = self.take_deferred_reservation(id);
        if !self.settled_matches.settle(id) {
            return Settlement::Repeated;
        }
        reserved.map_or(Settlement::Released, Settlement::Reserved)
    }

    fn take_deferred_reservation(&mut self, id: ReservationId) -> Option<DeferredMatchReservation> {
        let index = self
            .deferred_matches
            .iter()
            .position(|reservation| reservation.id == id)?;
        Some(self.deferred_matches.remove(index))
    }

    /// Restore a deferred result that will not be injected, including any
    /// characters a host folded into it: they are already in the target.
    pub fn restore_deferred_result(&mut self, result: &ExpansionResult) {
        let Some(Settlement::Reserved(reserved)) = result.reservation.map(|id| self.settle(id))
        else {
            return;
        };
        // A matched result may have staged undo text before its host
        // attempted output. Restoring the trigger means that text was not
        // applied, so its provisional undo must not survive this result.
        self.discard_undo();
        if result.folded_suffix_chars > 0 {
            if reserved.buffer_epoch == self.buffer_epoch {
                // The folded characters already include the delimiter the
                // buffer holds.
                self.consume_matched_text();
                self.restore_buffered(&result.matched_text);
            }
        } else {
            self.restore_reserved(&reserved.matched_text, reserved.buffer_epoch);
        }
    }

    fn restore_deferred_matches(&mut self) {
        // Newest first: each is put in front of what followed it.
        while let Some(reservation) = self.deferred_matches.pop() {
            self.restore_reserved_as_context(&reservation.matched_text, reservation.buffer_epoch);
        }
        debug_assert!(self.buffer.len() <= self.max_buffer_chars);
    }

    /// A command reservation becomes stale as soon as later text arrives.
    /// Restore it before scanning that text so the buffer follows document
    /// order, and keep it context-only so the completed command cannot run a
    /// second time. Static deferred results remain reserved until their
    /// caller applies them.
    fn restore_stale_command_reservations(&mut self) {
        while let Some(index) = self
            .deferred_matches
            .iter()
            .rposition(|reservation| reservation.command_backed)
        {
            let reservation = self.deferred_matches.remove(index);
            self.restore_reserved_as_context(&reservation.matched_text, reservation.buffer_epoch);
        }
        debug_assert!(self.buffer.len() <= self.max_buffer_chars);
    }

    /// Whether a suffix of `length` characters lies entirely inside text that
    /// was restored from deferred reservations.
    fn suffix_is_restored_reservation(&self, length: usize) -> bool {
        length <= self.restored_reservation_chars.min(self.buffer.len())
    }

    /// Append restored text through the same bounded path as ordinary input.
    /// Deferred work may restore several reservations at once, so bypassing
    /// this helper can temporarily violate the matcher's rolling-buffer cap.
    fn restore_buffered(&mut self, text: &str) {
        for character in text.chars() {
            self.push_buffered(character);
        }
    }

    /// Put a reserved trigger back in front of what was typed after it, as
    /// the document has it. A delimiter that already follows it therefore
    /// keeps it from completing again: erasing the trigger and the next
    /// delimiter would take the wrong characters. Returns whether the
    /// trigger now ends the buffer.
    ///
    /// If the buffer was cleared since (a later match, a reset, another
    /// window or field, a pause), what follows the trigger is unknown or
    /// belongs to another context, and the trigger stays out.
    fn restore_reserved(&mut self, text: &str, epoch: u64) -> bool {
        if epoch != self.buffer_epoch {
            return false;
        }
        let following = Zeroizing::new(self.buffer.iter().copied().collect::<Vec<char>>());
        let typed_under = self.eligibility_when_typed.take();
        let truncated = self.buffer_truncated;
        self.clear_buffer();
        self.buffer_epoch = epoch;
        self.buffer_truncated = truncated;
        self.restore_buffered(text);
        for character in following.iter() {
            self.push_buffered(*character);
        }
        if !following.is_empty() {
            self.eligibility_when_typed = typed_under;
        }
        following.is_empty()
    }

    /// Restore a trigger that already matched as context only: the next
    /// character cannot complete it again. Used where a retry would be wrong
    /// -- the result went stale because later input arrived, or its command
    /// failed -- because matching again would rerun the command or erase the
    /// user's newer text. Known not-applied injections use the plain restore,
    /// so the next keystroke retries them.
    fn restore_reserved_as_context(&mut self, text: &str, epoch: u64) {
        if self.restore_reserved(text, epoch) {
            self.restored_reservation_chars = text.chars().count().min(self.buffer.len());
        }
    }

    /// Put back, as context only, a match that later text of the same event
    /// overtook (see [`PendingExpansionResult::is_superseded`]).
    pub fn restore_superseded_match(&mut self, reservation: ReservationId) {
        self.restore_failed_command_match(Some(reservation));
        debug_assert!(self.buffer.len() <= self.max_buffer_chars);
    }

    /// Restore a discarded command completion's trigger as context only.
    fn restore_failed_command_match(&mut self, reservation: Option<ReservationId>) {
        if let Some(Settlement::Reserved(reserved)) = reservation.map(|id| self.settle(id)) {
            self.restore_reserved_as_context(&reserved.matched_text, reserved.buffer_epoch);
        }
    }

    /// Append one character while maintaining the configured rolling-buffer
    /// bound and its word-boundary truncation metadata.
    fn push_buffered(&mut self, character: char) {
        self.eligibility_when_typed = None;
        self.restored_reservation_chars = 0;
        self.buffered_bytes = self.buffered_bytes.saturating_add(character.len_utf8());
        if !character.is_ascii() {
            self.non_ascii_buffer_chars += 1;
        }
        self.buffer.push_back(character);
        // Decided before eviction, while the preceding context is present.
        let starts = self.last_buffered_starts_grapheme();
        self.grapheme_starts.push_back(starts);
        self.regional_indicator_run = if !is_regional_indicator(character) {
            Some(0)
        } else if self.buffer.len() >= 2 {
            if is_regional_indicator(self.buffer[self.buffer.len() - 2]) {
                self.regional_indicator_run.map(|run| run + 1)
            } else {
                Some(1)
            }
        } else if self.buffer_truncated {
            None
        } else {
            Some(1)
        };
        while self.buffer.len() > self.max_buffer_chars {
            let mut evicted =
                pop_front_zeroized(&mut self.buffer).expect("buffer length exceeded its cap");
            self.grapheme_starts.pop_front();
            if !evicted.is_ascii() {
                self.non_ascii_buffer_chars -= 1;
            }
            self.buffered_bytes -= evicted.len_utf8();
            evicted.zeroize();
            self.buffer_truncated = true;
        }
    }

    fn pop_buffered_back(&mut self) {
        let mut removed = pop_back_zeroized(&mut self.buffer)
            .expect("grapheme cleanup exceeded the buffer length");
        self.grapheme_starts.pop_back();
        self.regional_indicator_run = if is_regional_indicator(removed) {
            self.regional_indicator_run.map(|run| run.saturating_sub(1))
        } else {
            // The run now ends at the new last character; count it.
            let run = self
                .buffer
                .iter()
                .rev()
                .take_while(|character| is_regional_indicator(**character))
                .count();
            (run < self.buffer.len() || !self.buffer_truncated).then_some(run)
        };
        if !removed.is_ascii() {
            self.non_ascii_buffer_chars -= 1;
        }
        self.buffered_bytes -= removed.len_utf8();
        removed.zeroize();
    }

    /// Unified commit: apply all post-execution logic to create final ExpansionResult.
    /// This is the single path for committing any expansion (static or command-backed).
    /// Handles case propagation, undo state, and result metadata.
    /// Takes the plan by value: it is always the caller's last use of it, and
    /// the trigger and matched text move straight into the result instead of
    /// being copied out of a plan that is dropped on the next line.
    ///
    /// `None` if the final text is over the organization's size limit.
    fn commit_expansion(
        &mut self,
        plan: MatchPlan,
        insert: SensitiveText,
    ) -> Option<ExpansionResult> {
        let (mut final_insert, cursor_offset) = finalize_output(
            &plan.matched_text,
            insert,
            plan.cursor_offset,
            plan.propagate_case,
            [self.config.organization.max_replacement_size, 0],
        )
        .ok()?;
        final_insert.set_clipboard_content_class(plan.replacement_text.clipboard_content_class());

        let reinsert_after = plan.terminating_char.filter(|_| self.reinsert_terminators);

        // Save undo state (only if no cursor offset - cursor marker expansions don't support undo)
        // Skip undo for async commands since they return empty immediately
        if plan.cursor_offset.is_none()
            && (!plan.is_command_backed() || self.async_commands.is_none())
            && self.validated.undo_chord.is_some()
        {
            self.clear_undo_state();
            self.last_expansion = Some(transaction::transaction_texts(
                &plan.matched_text,
                &final_insert,
                reinsert_after,
            ));
        }

        let command_backed = plan.is_command_backed();
        Some(ExpansionResult {
            snippet_id: plan.snippet_id,
            command_backed,
            trigger: plan.trigger_config,
            matched_text: plan.matched_text,
            insert: final_insert,
            cursor_offset,
            reinsert_after,
            undoable: true,
            folded_suffix_chars: 0,
            reservation: None,
        })
    }

    fn take_match(
        &mut self,
        config_index: usize,
        length: usize,
        terminating_char: Option<char>,
    ) -> Option<ExpansionResult> {
        // Generate match plan with full context
        let mut plan = self.take_match_plan(config_index, length, terminating_char)?;
        // Forms need the deferred, asynchronous path; a synchronous match
        // must never type the raw field markers.
        if plan.form.is_some() {
            return None;
        }

        // Apply preflight policy
        if !self.preflight_allows(&plan) {
            return None;
        }

        // Check cache before deciding on async vs sync
        let cache_ms = self.config.expansion[config_index]
            .command
            .as_ref()
            .map_or(0, |command| command.cache_ms);
        let cached_command = (cache_ms > 0)
            .then(|| self.cached_command_output(config_index))
            .flatten();

        // Cached command: use cache
        if let Some(cached_value) = cached_command {
            self.consume_matched_text();
            // Commit with cached value (already cached, no re-caching needed)
            return self.commit_expansion(plan, cached_value);
        }

        let expansion = &self.config.expansion[config_index];

        // Async command: queue and return empty
        if let Some(runtime) = self.async_commands.as_ref() {
            // Binding the command here rather than testing `is_some()` and
            // unwrapping below keeps the queueing path free of a panic that
            // only a future edit could ever trigger.
            if let Some(command) = plan.command.clone() {
                let reinsert_after = plan.terminating_char.filter(|_| self.reinsert_terminators);
                let job = AsyncCommandJob::Expansion {
                    config_index,
                    generation: self.input_generation,
                    additional_max_size: 0,
                    command,
                    result: ExpansionResult {
                        snippet_id: plan.snippet_id,
                        trigger: plan.trigger_config,
                        matched_text: plan.matched_text,
                        insert: String::new().into(),
                        cursor_offset: None,
                        reinsert_after,
                        command_backed: true,
                        undoable: true,
                        folded_suffix_chars: 0,
                        reservation: None,
                    },
                };
                if let Err(error) = runtime.try_send_command(job) {
                    self.remember_command_failure(match error {
                        QueueSendError::Full => CommandErrorKind::QueueFull,
                        QueueSendError::Unavailable => CommandErrorKind::WorkerUnavailable,
                    });
                    return None;
                }
                // Do not consume the trigger until the worker has accepted
                self.consume_matched_text();
                self.clear_undo_state();
                return None;
            }
        }

        // Sync fallback: static templates were rendered as part of the plan;
        // command output still executes here (or uses its cache above).
        // The rendered template moves out of the plan -- `commit_expansion`
        // never reads it back, so copying it here allocated a second full
        // replacement string on every plain-text expansion.
        let clipboard_class = plan.replacement_text.clipboard_content_class();
        let mut insert = if expansion.command.is_some() {
            self.render_expansion(config_index).ok()?
        } else {
            std::mem::take(&mut plan.replacement_text)
        };
        insert.set_clipboard_content_class(clipboard_class);
        // `commit_expansion` reads this metadata from the plan after the
        // rendered allocation has moved into `insert`.
        plan.replacement_text
            .set_clipboard_content_class(clipboard_class);
        self.consume_matched_text();
        self.commit_expansion(plan, insert)
    }

    /// Deferred execution variant: returns pending results without executing commands.
    /// Caller must check policy and complete through the
    /// engine so cache and case propagation are prepared. Undo state is
    /// committed by the caller only after successful injection.
    fn take_match_deferred(
        &mut self,
        config_index: usize,
        length: usize,
        terminating_char: Option<char>,
    ) -> Option<PendingExpansionResult> {
        // Generate match plan with full context
        let mut plan = self.take_match_plan(config_index, length, terminating_char)?;
        let cache_ms = plan.command.as_ref().map_or(0, |command| command.cache_ms);
        let cached_output = (cache_ms > 0)
            .then(|| self.cached_command_output(config_index))
            .flatten();

        // Policy is checked by the caller before deferred completion.

        // Static templates were rendered once while creating the plan. For a
        // command-backed match this field is unused until command completion.
        let template_text = if plan.command.is_some() || plan.form.is_some() {
            SensitiveText::default()
        } else {
            std::mem::take(&mut plan.replacement_text)
        };

        // Consume buffer
        self.consume_matched_text();
        let reservation = ReservationId::next();
        self.deferred_matches.push(DeferredMatchReservation {
            id: reservation,
            matched_text: plan.matched_text.clone(),
            command_backed: plan.command.is_some(),
            buffer_epoch: self.buffer_epoch,
        });

        Some(PendingExpansionResult {
            reservation,
            snippet_id: plan.snippet_id,
            trigger: plan.trigger_config,
            matched_text: plan.matched_text,
            template_text,
            cursor_offset: plan.cursor_offset,
            reinsert_after: plan.terminating_char.filter(|_| self.reinsert_terminators),
            max_replacement_size: self.config.organization.max_replacement_size,
            config_index,
            generation: plan.generation,
            // Only command-backed results complete late enough to need it.
            captured_window: plan
                .command
                .as_ref()
                .and_then(|_| self.current_window.clone()),
            propagate_case: plan.propagate_case,
            cache_ms,
            cached_output,
            undoable: true,
            command: plan.command.clone(),
            form_template: plan.form_template,
            form: plan.form,
        })
    }

    /// Execute a command-backed expansion, using the short-lived cache when
    /// configured. Static templates are rendered while creating `MatchPlan`.
    fn render_expansion(&mut self, config_index: usize) -> Result<SensitiveText, ()> {
        let Some(command) = self.config.expansion[config_index].command.clone() else {
            return Err(());
        };
        if command.cache_ms > 0 {
            if let Some(value) = self.cached_command_output(config_index) {
                return Ok(value);
            }
        }
        let value = SensitiveText::from(run_command(&command).map_err(|_| ())?);
        if command.cache_ms > 0 {
            self.cache_command_output(config_index, command.cache_ms, value.clone());
        }
        Ok(value)
    }

    /// Drop a matched trigger from the buffer together with everything typed
    /// before it. The replacement is not mirrored in the buffer, so that
    /// earlier text is no longer what precedes the cursor: kept, a Backspace
    /// into the replacement would pop it instead, and it could resurface to
    /// complete a trigger the document does not contain (and erase the
    /// user's text in its place). What precedes the cursor is now unknown,
    /// so a word-boundary trigger typed straight after the replacement does
    /// not match as if it began the input.
    fn consume_matched_text(&mut self) {
        self.clear_buffer();
        self.buffer_truncated = true;
    }

    /// Expire and wipe command output cache entries. The heap keeps cleanup
    /// proportional to entries actually expiring rather than scanning the
    /// entire snippet library on each keystroke.
    pub fn set_command_cache_budget(
        &mut self,
        budget: Arc<CommandCacheBudget>,
        per_engine_limit: usize,
    ) {
        self.clear_command_cache_entries();
        self.command_cache_budget = budget;
        self.command_cache_limit_bytes = per_engine_limit.min(MAX_COMMAND_CACHE_BYTES);
    }

    /// Shared accounting object used by this engine's command-output cache.
    /// Hosts can use pointer identity to verify that related engines enforce
    /// one aggregate cache budget.
    pub fn command_cache_budget(&self) -> &Arc<CommandCacheBudget> {
        &self.command_cache_budget
    }

    /// Maximum cached command-output bytes this engine may retain.
    pub fn command_cache_limit_bytes(&self) -> usize {
        self.command_cache_limit_bytes
    }

    pub fn expire_command_cache(&mut self) {
        let now = Instant::now();
        while let Some(Reverse((expires_at, index, generation))) =
            self.command_cache_expirations.peek().copied()
        {
            if expires_at > now {
                break;
            }
            self.command_cache_expirations.pop();
            let expired_current_entry = self
                .command_cache
                .get(index)
                .and_then(Option::as_ref)
                .is_some_and(|entry| entry.generation == generation && entry.expires_at <= now);
            if expired_current_entry {
                if let Some(entry) = self.command_cache[index].take() {
                    self.command_cache_bytes = self.command_cache_bytes.saturating_sub(entry.bytes);
                    self.command_cache_budget.release(entry.bytes);
                    drop(entry);
                }
            }
        }
    }

    fn cached_command_output(&mut self, index: usize) -> Option<SensitiveText> {
        self.expire_command_cache();
        let access = self.next_command_cache_access();
        self.command_cache
            .get_mut(index)
            .and_then(Option::as_mut)
            .map(|entry| {
                entry.last_access = access;
                entry.value.clone()
            })
    }

    fn cache_command_output(&mut self, index: usize, ttl_ms: u64, value: SensitiveText) {
        if ttl_ms == 0 || index >= self.command_cache.len() {
            return;
        }
        self.expire_command_cache();
        // Count the owned allocation rather than just its initialized bytes.
        let bytes = value.byte_capacity();
        if bytes > self.command_cache_limit_bytes {
            return;
        }
        if let Some(previous) = self.command_cache[index].take() {
            self.command_cache_bytes = self.command_cache_bytes.saturating_sub(previous.bytes);
            self.command_cache_budget.release(previous.bytes);
            drop(previous);
        }
        while self.command_cache_bytes.saturating_add(bytes) > self.command_cache_limit_bytes {
            let least_recently_used = self
                .command_cache
                .iter()
                .enumerate()
                .filter_map(|(candidate, entry)| {
                    entry
                        .as_ref()
                        .map(|entry| ((entry.last_access, candidate), candidate))
                })
                .min_by_key(|(age, _)| *age)
                .map(|(_, candidate)| candidate);
            let Some(least_recently_used) = least_recently_used else {
                break;
            };
            if let Some(entry) = self.command_cache[least_recently_used].take() {
                self.command_cache_bytes = self.command_cache_bytes.saturating_sub(entry.bytes);
                self.command_cache_budget.release(entry.bytes);
                drop(entry);
            }
        }
        if self.command_cache_bytes.saturating_add(bytes) > self.command_cache_limit_bytes
            || !self.command_cache_budget.reserve(bytes)
        {
            return;
        }
        let expires_at = Instant::now() + Duration::from_millis(ttl_ms);
        self.next_command_cache_generation = self.next_command_cache_generation.wrapping_add(1);
        let generation = self.next_command_cache_generation;
        let last_access = self.next_command_cache_access();
        self.command_cache[index] = Some(CommandCacheEntry {
            expires_at,
            generation,
            last_access,
            bytes,
            value,
        });
        self.command_cache_bytes += bytes;
        self.command_cache_expirations
            .push(Reverse((expires_at, index, generation)));

        // Replaced cache entries leave stale heap records until their old
        // deadlines. Compact on cache writes once those records exceed a
        // small multiple of the configured snippet count.
        let heap_limit = self.command_cache.len().saturating_mul(4).max(64);
        if self.command_cache_expirations.len() > heap_limit {
            self.command_cache_expirations.clear();
            for (index, entry) in self.command_cache.iter().enumerate() {
                if let Some(entry) = entry {
                    self.command_cache_expirations.push(Reverse((
                        entry.expires_at,
                        index,
                        entry.generation,
                    )));
                }
            }
        }
    }

    fn next_command_cache_access(&mut self) -> u64 {
        self.command_cache_access_clock = self.command_cache_access_clock.wrapping_add(1);
        self.command_cache_access_clock
    }

    /// Resets the matcher buffer to a known boundary. Always use this
    /// instead of `self.buffer.clear()` directly: it also clears
    /// `buffer_truncated`, since a fresh boundary means whatever preceded it
    /// is no longer relevant to word-boundary checks.
    fn clear_buffer(&mut self) {
        self.buffer_epoch = self.buffer_epoch.wrapping_add(1);
        self.eligibility_when_typed = None;
        self.zeroize_buffer_contents();
        self.buffer.clear();
        self.match_scratch.clear();
        self.buffered_bytes = 0;
        self.restored_reservation_chars = 0;
        self.non_ascii_buffer_chars = 0;
        self.buffer_truncated = false;
        self.after_delivered_key = false;
        self.grapheme_starts.clear();
        self.regional_indicator_run = Some(0);
        self.clipboard_prefetch_armed = false;
    }

    fn zeroize_buffer_contents(&mut self) {
        for character in &mut self.buffer {
            character.zeroize();
        }
    }

    fn zeroize_undo_contents(&mut self) {
        if let Some((restore, erase)) = self.last_expansion.as_mut() {
            restore.zeroize();
            erase.zeroize();
        }
    }

    fn clear_undo_state(&mut self) {
        self.zeroize_undo_contents();
        self.last_expansion = None;
    }
}

/// Whether a normalized focused app ID satisfies one app-ID scope filter.
/// This is the single rule shared by snippet `app_filter`s, `terminal_apps`
/// and `raw_capture_apps`: ordinary app-ID filters never match the reserved
/// process-identity namespaces, and those namespaces match only their own
/// explicit `process_*_exact:` filters. Title filters are not app-ID scopes.
fn app_id_matches_scope(app_id: &str, filter: &AppFilter, glob: Option<&GlobPattern>) -> bool {
    let reserved = app_id.starts_with(crate::PROCESS_EXECUTABLE_APP_ID_PREFIX)
        || app_id.starts_with(crate::PROCESS_NAME_APP_ID_PREFIX);
    match filter {
        AppFilter::AppIdExact(expected) => !reserved && app_id == expected,
        AppFilter::AppIdGlob(_) => !reserved && glob.is_some_and(|glob| glob.matches(app_id)),
        AppFilter::ProcessExecutableExact(expected) => app_id
            .strip_prefix(crate::PROCESS_EXECUTABLE_APP_ID_PREFIX)
            .is_some_and(|path| path == expected),
        AppFilter::ProcessNameExact(expected) => app_id
            .strip_prefix(crate::PROCESS_NAME_APP_ID_PREFIX)
            .is_some_and(|name| name == expected),
        _ => false,
    }
}

impl Drop for ExpansionEngine {
    fn drop(&mut self) {
        self.clear_sensitive_runtime_state();
    }
}

impl ExpansionEngine {
    fn clear_sensitive_runtime_state(&mut self) {
        self.clear_buffer();
        self.clear_undo_state();
        for reservation in &mut self.deferred_matches {
            reservation.matched_text.zeroize();
        }
        self.deferred_matches.clear();
        self.clear_command_cache_entries();
    }

    fn clear_command_cache_entries(&mut self) {
        // CommandCacheEntry wipes its output when each cache slot is dropped.
        for slot in &mut self.command_cache {
            slot.take();
        }
        self.command_cache_expirations.clear();
        self.command_cache_budget.release(self.command_cache_bytes);
        self.command_cache_bytes = 0;
    }
}

fn pop_front_zeroized(buffer: &mut VecDeque<char>) -> Option<char> {
    let character = *buffer.front()?;
    buffer.front_mut()?.zeroize();
    buffer.pop_front();
    Some(character)
}

fn pop_back_zeroized(buffer: &mut VecDeque<char>) -> Option<char> {
    let character = *buffer.back()?;
    buffer.back_mut()?.zeroize();
    buffer.pop_back();
    Some(character)
}

#[cfg(test)]
mod tests;

/// A regional indicator symbol: two in a row form one flag.
/// Check `length` bytes against the size limits that apply; zero is none.
fn within_size_limits(length: usize, limits: [usize; 2]) -> Result<(), CommandError> {
    match limits
        .into_iter()
        .find(|limit| *limit > 0 && length > *limit)
    {
        Some(limit) => Err(CommandError::PolicyOutputTooLarge {
            size: length,
            limit,
        }),
        None => Ok(()),
    }
}

/// Turn a rendered replacement into the text that is inserted, and hold that
/// to the size limits. Every path ends here: upper-casing can make text
/// longer, so a check before it would admit what the limit forbids.
fn finalize_output(
    typed: &str,
    output: SensitiveText,
    cursor_offset: Option<usize>,
    propagate_case: bool,
    limits: [usize; 2],
) -> Result<(SensitiveText, Option<usize>), CommandError> {
    let (output, cursor_offset) = if propagate_case {
        matching::apply_case_style_with_cursor(typed, output, cursor_offset)
    } else {
        (output, cursor_offset)
    };
    within_size_limits(output.len(), limits)?;
    Ok((output, cursor_offset))
}

pub(super) fn is_regional_indicator(character: char) -> bool {
    ('\u{1f1e6}'..='\u{1f1ff}').contains(&character)
}
