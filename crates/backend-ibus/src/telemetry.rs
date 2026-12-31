//! Content-free activity telemetry for the IBus engine.
//!
//! The engine publishes what it observed about recently focused fields so
//! diagnostics can explain why a trigger did or did not expand without a
//! D-Bus monitor. Only counters and states are recorded: never typed
//! characters, surrounding text, triggers, or replacements.

use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    env, fs,
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Condvar, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Version of the status file contract read by `wayexpand doctor`.
pub const IBUS_STATUS_SCHEMA: u32 = 2;
const STATUS_FILE_NAME: &str = "wayexpand-ibus-status.json";
const MAX_RECENT_FIELDS: usize = 8;
const MAX_RECENT_OUTPUTS: usize = 8;
const MAX_STATUS_BYTES: u64 = 64 * 1024;
static TRANSACTION_ID_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// What the focused client last reported about the field's type.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IbusContentTypeState {
    /// IBus has not set a content type for this engine; capture stays off.
    #[default]
    Unknown,
    Normal,
    Sensitive,
}

/// Why a matched trigger was not replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IbusRefusal {
    /// The client does not advertise `IBUS_CAP_SURROUNDING_TEXT`.
    NoSurroundingCapability,
    /// The client has not reported its text since the last change.
    SurroundingTextUnknown,
    /// The client reports empty text even after typing (typical of terminals).
    SurroundingTextEmpty,
    /// The reported text does not end with the trigger, or has a selection.
    SurroundingTextMismatch,
    /// Organization policy or the compatibility setting refused the edit.
    Policy,
    /// The replacement has line breaks or tabs and
    /// `terminal_paste_allow_multiline_typing` is off (WX-1230F-10).
    MultilineConsent,
    /// IBus preedit (terminal preedit or `ibus_preedit_without_surrounding`)
    /// cannot apply this kind of snippet: command output and forms arrive
    /// after the key, and a regex match cannot be confirmed from held text.
    PreeditUnsupported,
}

/// Counters for one refusal reason each, so the JSON stays flat.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IbusRefusalCounts {
    pub no_surrounding_capability: u64,
    pub surrounding_text_unknown: u64,
    pub surrounding_text_empty: u64,
    pub surrounding_text_mismatch: u64,
    pub policy: u64,
    #[serde(default)]
    pub multiline_consent: u64,
    #[serde(default)]
    pub preedit_unsupported: u64,
}

impl IbusRefusalCounts {
    fn add(&mut self, refusal: IbusRefusal) {
        let counter = match refusal {
            IbusRefusal::NoSurroundingCapability => &mut self.no_surrounding_capability,
            IbusRefusal::SurroundingTextUnknown => &mut self.surrounding_text_unknown,
            IbusRefusal::SurroundingTextEmpty => &mut self.surrounding_text_empty,
            IbusRefusal::SurroundingTextMismatch => &mut self.surrounding_text_mismatch,
            IbusRefusal::Policy => &mut self.policy,
            IbusRefusal::MultilineConsent => &mut self.multiline_consent,
            IbusRefusal::PreeditUnsupported => &mut self.preedit_unsupported,
        };
        *counter = counter.saturating_add(1);
    }

    pub fn total(&self) -> u64 {
        self.no_surrounding_capability
            .saturating_add(self.surrounding_text_unknown)
            .saturating_add(self.surrounding_text_empty)
            .saturating_add(self.surrounding_text_mismatch)
            .saturating_add(self.policy)
            .saturating_add(self.multiline_consent)
            .saturating_add(self.preedit_unsupported)
    }
}

/// Activity observed while one field had focus.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IbusFieldActivity {
    /// Increases by one for every focus-in this engine process has seen.
    pub sequence: u64,
    pub focused: bool,
    pub started_unix: u64,
    /// Time of the most recent key event in this focus interval. This is
    /// content-free and lets diagnostics retain useful evidence after the
    /// user moves to another field to ask for help.
    #[serde(default)]
    pub last_key_unix: u64,
    pub content_type: IbusContentTypeState,
    /// The field reported the terminal input purpose. Terminals share no
    /// text before the cursor, so without `ibus_terminal_preedit` they
    /// refuse replacement; diagnostics use this to say so rather than
    /// suggest the installation is broken. Absent (false) in older status.
    #[serde(default)]
    pub terminal_purpose: bool,
    /// Whether experimental terminal preedit (`ibus_terminal_preedit`) was
    /// on for this terminal field. `None` for a field that is not a
    /// terminal and in status written by an engine that did not report it,
    /// so diagnostics never tell the user to enable a setting that may
    /// already be on.
    #[serde(default)]
    pub terminal_preedit_active: Option<bool>,
    /// Whether the configured normal-field preedit fallback was active for
    /// this field. This records the decision only; it never records text or
    /// application identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preedit_without_surrounding_active: Option<bool>,
    pub surrounding_capability: bool,
    pub surrounding_reports: u64,
    pub surrounding_nonempty: bool,
    pub keys: u64,
    /// Latest matcher result for this field. The counters below are
    /// cumulative for the focus interval; this state prevents an earlier
    /// emitted expansion from being mistaken for the latest attempt.
    #[serde(default)]
    pub latest_match: IbusLatestMatch,
    /// `latest_match` is `Unknown` as current evidence, not because the
    /// status predates `latest_match`: a change in the field's state (its
    /// content purpose, or terminal preedit through a reload) made the
    /// previous outcome evidence about another configuration, or the latest
    /// key was not captured. Classification then ignores the cumulative
    /// counters instead of reading them as the latest result. Absent
    /// (false) in older status.
    #[serde(default)]
    pub latest_match_cleared: bool,
    /// Keys passed through untouched because capture was off or sensitive.
    pub keys_without_capture: u64,
    /// Keys IBus left to the app-scoped evdev route because the focused app
    /// is in `terminal_apps` or an enabled `raw_capture_apps`. Also counted
    /// in `keys` and `keys_without_capture`.
    #[serde(default)]
    pub keys_owned_by_evdev: u64,
    pub expansions: u64,
    pub refusals: IbusRefusalCounts,
    pub last_refusal: Option<IbusRefusal>,
    pub output_failures: u64,
    /// The application profile this field's matcher served (`None`: the
    /// primary library). Profile names are user-chosen labels, never
    /// snippet content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Set while application-profile selection paused matching in this
    /// field: `paused-unknown-application` or `paused-profile-unavailable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_pause: Option<String>,
}

/// Application-profile libraries the engine serves (WX-1229-02).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IbusProfileStatus {
    /// Applications with an assigned profile.
    pub assigned_applications: usize,
    /// Assigned profiles whose library loaded and validated.
    pub profiles_loaded: usize,
    /// Assigned profiles whose library could not be served; contexts of
    /// their applications pause matching.
    pub profiles_failed: usize,
    /// Content-free reason the assignment file was rejected, if it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignments_error: Option<String>,
    /// No valid assignment file has been read, so every field pauses
    /// rather than guess which library an application should get.
    #[serde(default)]
    pub assignments_unavailable: bool,
    /// The profile sources kept changing during every build attempt, so no
    /// coherent generation could be published; every field pauses until a
    /// later poll builds one (WX-1229B-03).
    #[serde(default)]
    pub sources_unsettled: bool,
    /// Generation of the published profile libraries; it increases with
    /// every publication.
    #[serde(default)]
    pub generation: u64,
}

impl IbusFieldActivity {
    /// Whether the app-scoped evdev route owned every key in this field.
    pub fn is_owned_by_evdev(&self) -> bool {
        self.keys > 0 && self.keys_owned_by_evdev == self.keys
    }
}

/// Content-free result of the latest captured key evaluated by the matcher.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IbusLatestMatch {
    #[default]
    Unknown,
    NoMatch,
    Refused,
    OutputSubmitted,
}

/// How the IBus engine learns of configuration edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigWatcherState {
    Active,
    Partial,
    Polling,
}

impl ConfigWatcherState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Partial => "partial",
            Self::Polling => "polling",
        }
    }
}

/// Terminal state of the most recent IBus configuration reload attempt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReloadOutcome {
    /// Sources were checked and no configuration change was found.
    #[default]
    Unchanged,
    /// The requested generation became effective.
    Applied,
    /// The requested generation was invalid or could not be published.
    Rejected,
    /// A transient failure is being retried by the configuration store.
    RetryPending,
}

/// Totals since the engine process started.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IbusTotals {
    pub focus_ins: u64,
    pub keys: u64,
    pub expansions: u64,
    pub refusals: IbusRefusalCounts,
    pub output_failures: u64,
}

/// The published status file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IbusStatus {
    pub schema: u32,
    pub pid: u32,
    pub version: String,
    /// Exact source build identity; absent only in older status producers.
    #[serde(default)]
    pub build_commit: Option<String>,
    #[serde(default)]
    pub build_version: Option<String>,
    /// The ibus-daemon this engine's IBus connection actually reaches, from
    /// the socket's peer credentials. With two daemons in one session (GNOME
    /// can start a replacement before the first has published its address)
    /// the bus address file can name another daemon; this one is proof of
    /// which daemon routes keys here. `None` until connected, and in status
    /// from older engines.
    #[serde(default)]
    pub ibus_daemon_pid: Option<u32>,
    /// The process that launched this engine (normally its ibus-daemon).
    /// Differs from `ibus_daemon_pid` when the engine connected to a daemon
    /// other than the one that started it.
    #[serde(default)]
    pub parent_pid: Option<u32>,
    /// Application-profile libraries; absent in status from older engines.
    #[serde(default)]
    pub application_profiles: Option<IbusProfileStatus>,
    /// The user's expansion pause as this engine applies it to every input
    /// context (WX-1229D-01); absent in status from older engines, which do
    /// not obey a pause.
    #[serde(default)]
    pub expansion_paused: Option<bool>,
    /// The pause or resume operation that applied state comes from
    /// (`wayexpand_core::ExpansionPauseState::token`), published only once
    /// every context obeys it and every output admitted before it has
    /// finished; `None` when no operation was recorded or the state file is
    /// unreadable (which counts as paused). Lets `wayexpand pause` and
    /// `resume` confirm their own operation rather than another one with
    /// the same true or false (WX-1230-03).
    #[serde(default)]
    pub expansion_pause_operation: Option<String>,
    pub started_unix: u64,
    pub updated_unix: u64,
    /// Whether this engine build publishes generation handoff diagnostics.
    /// False distinguishes older status files from a real generation zero.
    #[serde(default)]
    pub config_generation_diagnostics_available: bool,
    /// Source file used to construct this live engine's configuration store.
    /// This is a path only; it contains no configuration content.
    #[serde(default)]
    pub config_active_path: Option<String>,
    /// Configuration generation currently published to newly created IBus
    /// contexts.
    #[serde(default)]
    pub config_generation: u64,
    /// Latest validated on-disk generation that the service attempted to
    /// publish.
    #[serde(default)]
    pub config_generation_requested: u64,
    /// Terminal state of the latest reload attempt.
    #[serde(default)]
    pub config_reload_outcome: ReloadOutcome,
    /// Count of live contexts that do not have the requested generation installed.
    #[serde(default)]
    pub config_generation_mismatches: u64,
    /// Number of reload attempts that were rejected or are pending retry.
    #[serde(default)]
    pub config_reload_failures: u64,
    /// Stable, content-free error identifier for the last failed reload attempt.
    #[serde(default)]
    pub config_reload_error: Option<String>,
    /// `active` while a filesystem watcher reports configuration edits,
    /// `partial` while it does but some snippet layer directory could not be
    /// watched (that directory is checked, and its watch retried, every
    /// 30 s), `polling` while none could be started and the engine checks
    /// the files every 250 ms instead (a new watcher is tried every 30 s).
    /// Absent in older status and before the watcher was first set up.
    #[serde(default)]
    pub config_watcher: Option<String>,
    /// Engine objects IBus currently holds.
    pub engines: u64,
    /// Distinct D-Bus clients currently owning engine contexts.
    #[serde(default)]
    pub context_owners: u64,
    /// Admission ceiling for simultaneous engine contexts.
    #[serde(default)]
    pub context_limit: u64,
    /// Context creation requests rejected because the registry was full.
    #[serde(default)]
    pub context_admission_rejections: u64,
    /// Contexts removed after their D-Bus owner disappeared.
    #[serde(default)]
    pub stale_contexts_reaped: u64,
    pub totals: IbusTotals,
    /// Most recent last.
    pub recent_fields: Vec<IbusFieldActivity>,
    /// Bounded, content-free output history. `emitted-unverified` means the
    /// IBus signals were sent; it does not confirm the application's document.
    #[serde(default)]
    pub recent_outputs: Vec<IbusOutputRecord>,
    /// Opaque ID for the most recently emitted expansion, unrelated to text.
    #[serde(default)]
    pub last_transaction_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IbusOutputRecord {
    pub transaction_id: String,
    pub at_unix: u64,
    pub backend: String,
    /// IBus context sequence, not an application identity.
    pub focus_generation: Option<u64>,
    pub target_identity_state: String,
    pub expected_characters: usize,
    pub duration_us: Option<u64>,
    /// `emitted-unverified` or `partial-uncertain`.
    pub outcome: String,
}

#[derive(Debug)]
struct State {
    status: IbusStatus,
    fields: VecDeque<IbusFieldActivity>,
    outputs: VecDeque<IbusOutputRecord>,
    dirty: bool,
}

/// Shared recorder for every engine object in one engine process.
#[derive(Debug)]
pub struct IbusTelemetry {
    state: Mutex<State>,
    changed: Condvar,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

impl Default for IbusTelemetry {
    fn default() -> Self {
        Self::new()
    }
}

impl IbusTelemetry {
    pub fn new() -> Self {
        let now = now_unix();
        Self {
            state: Mutex::new(State {
                status: IbusStatus {
                    schema: IBUS_STATUS_SCHEMA,
                    pid: std::process::id(),
                    version: env!("CARGO_PKG_VERSION").to_owned(),
                    build_commit: Some(env!("WAYEXPAND_COMMIT").to_owned()),
                    build_version: Some(env!("WAYEXPAND_BUILD_VERSION").to_owned()),
                    ibus_daemon_pid: None,
                    parent_pid: None,
                    application_profiles: None,
                    expansion_paused: None,
                    expansion_pause_operation: None,
                    started_unix: now,
                    updated_unix: now,
                    config_generation_diagnostics_available: false,
                    config_active_path: None,
                    config_generation: 0,
                    config_generation_requested: 0,
                    config_reload_outcome: ReloadOutcome::Unchanged,
                    config_generation_mismatches: 0,
                    config_reload_failures: 0,
                    config_reload_error: None,
                    config_watcher: None,
                    engines: 0,
                    context_owners: 0,
                    context_limit: 0,
                    context_admission_rejections: 0,
                    stale_contexts_reaped: 0,
                    totals: IbusTotals::default(),
                    recent_fields: Vec::new(),
                    recent_outputs: Vec::new(),
                    last_transaction_id: None,
                },
                fields: VecDeque::new(),
                outputs: VecDeque::new(),
                dirty: true,
            }),
            changed: Condvar::new(),
        }
    }

    fn update(&self, change: impl FnOnce(&mut State)) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        change(&mut state);
        state.dirty = true;
        drop(state);
        self.changed.notify_one();
    }

    fn update_field(&self, sequence: Option<u64>, change: impl FnOnce(&mut IbusFieldActivity)) {
        let Some(sequence) = sequence else {
            return;
        };
        self.update(|state| {
            if let Some(field) = state
                .fields
                .iter_mut()
                .rev()
                .find(|field| field.sequence == sequence)
            {
                change(field);
            }
        });
    }

    /// Record which ibus-daemon the engine's connection reaches and which
    /// process launched the engine.
    pub fn set_ibus_connection(&self, ibus_daemon_pid: Option<u32>, parent_pid: Option<u32>) {
        self.update(|state| {
            state.status.ibus_daemon_pid = ibus_daemon_pid;
            state.status.parent_pid = parent_pid;
        });
    }

    pub fn set_config_active_path(&self, path: &Path) {
        let path = path.to_string_lossy().into_owned();
        self.update(|state| state.status.config_active_path = Some(path));
    }

    pub fn set_context_diagnostics(&self, generation: u64, engines: usize, mismatches: usize) {
        self.update(|state| {
            if state.status.config_generation_requested == generation {
                state.status.engines = engines as u64;
                state.status.config_generation_mismatches = mismatches as u64;
            }
        });
    }

    pub fn set_context_lifecycle(&self, owners: usize, limit: usize) {
        self.update(|state| {
            state.status.context_owners = owners as u64;
            state.status.context_limit = limit as u64;
        });
    }

    pub fn context_admission_rejected(&self) {
        self.update(|state| {
            state.status.context_admission_rejections =
                state.status.context_admission_rejections.saturating_add(1);
        });
    }

    pub fn stale_contexts_reaped(&self, count: usize) {
        self.update(|state| {
            state.status.stale_contexts_reaped = state
                .status
                .stale_contexts_reaped
                .saturating_add(count as u64);
        });
    }

    /// Publish the generation visible to new and existing contexts after a
    /// complete handoff. The mismatch count is content-free and doesn't
    /// expose context object paths.
    pub fn config_generation_published(&self, generation: u64, mismatches: usize) {
        self.config_reload_finished(
            ReloadOutcome::Applied,
            generation,
            generation,
            mismatches,
            None,
        );
    }

    /// Keep the last successful generation visible and expose a stable
    /// failure when a new generation could not be installed everywhere.
    pub fn config_generation_failed(
        &self,
        requested_generation: u64,
        error_id: &'static str,
        mismatches: usize,
    ) {
        let effective_generation = self.snapshot().config_generation;
        self.config_reload_finished(
            ReloadOutcome::Rejected,
            requested_generation,
            effective_generation,
            mismatches,
            Some(error_id),
        );
    }

    /// Publish whether configuration edits are watched or polled.
    pub fn config_watcher(&self, state: ConfigWatcherState) {
        self.update(|telemetry| {
            telemetry.status.config_watcher = Some(state.label().into());
        });
    }

    /// Publish a complete reload result without exposing configuration data.
    /// A check found nothing new. The context mismatch count is kept: it
    /// comes from the last handoff and from context diagnostics, and a
    /// check that installed nothing has no new count to report.
    pub fn config_reload_unchanged(&self, requested_generation: u64, effective_generation: u64) {
        self.update(|state| {
            state.status.config_generation_diagnostics_available = true;
            state.status.config_generation_requested = requested_generation;
            state.status.config_generation = effective_generation;
            state.status.config_reload_outcome = ReloadOutcome::Unchanged;
            state.status.config_reload_error = None;
        });
    }

    pub fn config_reload_finished(
        &self,
        outcome: ReloadOutcome,
        requested_generation: u64,
        effective_generation: u64,
        mismatches: usize,
        error_id: Option<&'static str>,
    ) {
        self.update(|state| {
            state.status.config_generation_diagnostics_available = true;
            state.status.config_generation_requested = requested_generation;
            state.status.config_generation = effective_generation;
            state.status.config_reload_outcome = outcome;
            state.status.config_generation_mismatches = mismatches as u64;
            if matches!(
                outcome,
                ReloadOutcome::Rejected | ReloadOutcome::RetryPending
            ) {
                state.status.config_reload_failures =
                    state.status.config_reload_failures.saturating_add(1);
            }
            state.status.config_reload_error = error_id.map(str::to_owned);
        });
    }

    /// Start a field record and return its sequence number.
    pub fn focus_in(&self, previous: Option<u64>) -> u64 {
        let mut sequence = 0;
        self.update(|state| {
            if let Some(previous) = previous {
                if let Some(field) = state.fields.iter_mut().find(|f| f.sequence == previous) {
                    field.focused = false;
                }
            }
            state.status.totals.focus_ins = state.status.totals.focus_ins.saturating_add(1);
            sequence = state.status.totals.focus_ins;
            if state.fields.len() == MAX_RECENT_FIELDS {
                state.fields.pop_front();
            }
            state.fields.push_back(IbusFieldActivity {
                sequence,
                focused: true,
                started_unix: now_unix(),
                ..IbusFieldActivity::default()
            });
        });
        sequence
    }

    /// Record the library a field's matcher serves, when it changed.
    pub fn field_profile(&self, field: Option<u64>, profile: Option<&str>, pause: Option<&str>) {
        let Some(sequence) = field else {
            return;
        };
        let unchanged = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state
                .fields
                .iter()
                .rev()
                .find(|field| field.sequence == sequence)
                .is_none_or(|field| {
                    field.profile.as_deref() == profile && field.profile_pause.as_deref() == pause
                })
        };
        if !unchanged {
            self.update_field(field, |field| {
                field.profile = profile.map(str::to_owned);
                field.profile_pause = pause.map(str::to_owned);
            });
        }
    }

    /// Publish the pause every context now obeys and the operation it
    /// comes from.
    pub fn set_expansion_paused(&self, paused: bool, operation: Option<String>) {
        self.update(|state| {
            state.status.expansion_paused = Some(paused);
            state.status.expansion_pause_operation = operation;
        });
    }

    pub fn set_application_profiles(&self, profiles: IbusProfileStatus) {
        self.update(|state| state.status.application_profiles = Some(profiles));
    }

    pub fn focus_out(&self, field: Option<u64>) {
        self.update_field(field, |field| field.focused = false);
    }

    pub fn capabilities(&self, field: Option<u64>, surrounding: bool) {
        self.update_field(field, |field| field.surrounding_capability = surrounding);
    }

    pub fn content_type(&self, field: Option<u64>, sensitive: bool) {
        self.update_field(field, |field| {
            field.content_type = if sensitive {
                IbusContentTypeState::Sensitive
            } else {
                IbusContentTypeState::Normal
            };
            // A content-purpose change makes the prior key outcome historical
            // evidence for a different field state.
            field.latest_match = IbusLatestMatch::Unknown;
            field.latest_match_cleared = true;
            field.last_refusal = None;
        });
    }

    /// Record whether the field is a terminal and, for a terminal, whether
    /// terminal preedit was on. A change (such as a reload turning terminal
    /// preedit on while the field keeps focus) makes the previous key
    /// outcome evidence about a different configuration, so it is dropped:
    /// a refusal recorded with preedit off must not read as preedit failing.
    pub fn terminal_purpose(&self, field: Option<u64>, terminal: bool, preedit_enabled: bool) {
        self.update_field(field, |field| {
            let preedit = terminal.then_some(preedit_enabled);
            if field.terminal_purpose != terminal || field.terminal_preedit_active != preedit {
                field.latest_match = IbusLatestMatch::Unknown;
                field.latest_match_cleared = true;
                field.last_refusal = None;
            }
            field.terminal_purpose = terminal;
            field.terminal_preedit_active = preedit;
        });
    }

    /// Record whether normal-field preedit was actually enabled for the
    /// current field, separate from the persisted setting value.
    pub fn preedit_without_surrounding(&self, field: Option<u64>, active: bool) {
        self.update_field(field, |field| {
            let active = Some(active);
            if field.preedit_without_surrounding_active != active {
                field.latest_match = IbusLatestMatch::Unknown;
                field.latest_match_cleared = true;
                field.last_refusal = None;
            }
            field.preedit_without_surrounding_active = active;
        });
    }

    pub fn surrounding_text(&self, field: Option<u64>, nonempty: bool) {
        self.update_field(field, |field| {
            field.surrounding_reports = field.surrounding_reports.saturating_add(1);
            field.surrounding_nonempty |= nonempty;
        });
    }

    /// A key IBus passed through because the app-scoped evdev route owns
    /// the focused app; that route, not IBus, expands there.
    pub fn key_owned_by_evdev(&self, field: Option<u64>) {
        self.key(field, false);
        self.update_field(field, |field| {
            field.keys_owned_by_evdev = field.keys_owned_by_evdev.saturating_add(1);
        });
    }

    pub fn key(&self, field: Option<u64>, captured: bool) {
        self.update(|state| state.status.totals.keys = state.status.totals.keys.saturating_add(1));
        self.update_field(field, |field| {
            field.keys = field.keys.saturating_add(1);
            field.last_key_unix = now_unix();
            if !captured {
                field.keys_without_capture = field.keys_without_capture.saturating_add(1);
            }
            field.latest_match = if captured {
                IbusLatestMatch::NoMatch
            } else {
                IbusLatestMatch::Unknown
            };
            // An uncaptured key's Unknown is what this engine knows now (for
            // example a terminal after a reload turned terminal preedit off).
            field.latest_match_cleared = !captured;
            field.last_refusal = None;
        });
    }

    pub fn expansion(&self, field: Option<u64>) {
        self.update(|state| {
            state.status.totals.expansions = state.status.totals.expansions.saturating_add(1);
        });
        self.update_field(field, |field| {
            field.expansions = field.expansions.saturating_add(1);
            field.latest_match = IbusLatestMatch::OutputSubmitted;
            field.latest_match_cleared = false;
        });
    }

    /// Record output protocol evidence without recording any text. The
    /// outcome describes what WayExpand observed at the protocol boundary,
    /// never whether the target application committed the edit.
    pub fn output_record(
        &self,
        field: Option<u64>,
        target_identity_state: &'static str,
        expected_characters: usize,
        duration_us: Option<u64>,
        outcome: &'static str,
    ) {
        let transaction_id = format!(
            "{:x}-{:x}",
            std::process::id(),
            TRANSACTION_ID_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        self.update(|state| {
            state.status.last_transaction_id = Some(transaction_id.clone());
            state.outputs.push_back(IbusOutputRecord {
                transaction_id,
                at_unix: now_unix(),
                backend: "ibus".into(),
                focus_generation: field,
                target_identity_state: target_identity_state.into(),
                expected_characters,
                duration_us,
                outcome: outcome.into(),
            });
            while state.outputs.len() > MAX_RECENT_OUTPUTS {
                state.outputs.pop_front();
            }
        });
    }

    pub fn refusal(&self, field: Option<u64>, refusal: IbusRefusal) {
        self.update(|state| state.status.totals.refusals.add(refusal));
        self.update_field(field, |field| {
            field.refusals.add(refusal);
            field.last_refusal = Some(refusal);
            field.latest_match = IbusLatestMatch::Refused;
            field.latest_match_cleared = false;
        });
    }

    pub fn output_failure(&self, field: Option<u64>) {
        self.update(|state| {
            state.status.totals.output_failures =
                state.status.totals.output_failures.saturating_add(1)
        });
        self.update_field(field, |field| {
            field.output_failures = field.output_failures.saturating_add(1)
        });
    }

    /// A copy of the current status.
    pub fn snapshot(&self) -> IbusStatus {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        Self::snapshot_of(&state)
    }

    fn snapshot_of(state: &State) -> IbusStatus {
        let mut status = state.status.clone();
        status.updated_unix = now_unix();
        status.recent_fields = state.fields.iter().cloned().collect();
        status.recent_outputs = state.outputs.iter().cloned().collect();
        status
    }

    /// Block until something changed (or `timeout` passes), then return a
    /// snapshot if there is anything new to publish.
    pub fn wait_for_change(&self, timeout: Duration) -> Option<IbusStatus> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let (mut state, _) = self
            .changed
            .wait_timeout_while(state, timeout, |state| !state.dirty)
            .unwrap_or_else(|poison| poison.into_inner());
        if !state.dirty {
            return None;
        }
        state.dirty = false;
        Some(Self::snapshot_of(&state))
    }
}

/// Where the engine publishes its status: the user's private runtime
/// directory. `None` without a usable `XDG_RUNTIME_DIR`.
pub fn status_path() -> Option<PathBuf> {
    let runtime = env::var_os("XDG_RUNTIME_DIR").filter(|value| !value.is_empty())?;
    let runtime = PathBuf::from(runtime);
    runtime
        .is_absolute()
        .then(|| runtime.join(STATUS_FILE_NAME))
}

/// Only publish into a directory that belongs to this user and that no one
/// else can write, so the file cannot be redirected or replaced.
fn private_directory(directory: &Path) -> bool {
    fs::symlink_metadata(directory).is_ok_and(|metadata| {
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.permissions().mode() & 0o022 == 0
    })
}

/// Atomically replace the status file with `status` (mode 0600).
pub fn write_status(path: &Path, status: &IbusStatus) -> std::io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| std::io::Error::other("status path has no parent"))?;
    if !private_directory(directory) {
        return Err(std::io::Error::other(
            "runtime directory is not private to this user",
        ));
    }
    let body = serde_json::to_vec(status).map_err(std::io::Error::other)?;
    let temporary = directory.join(format!(".{STATUS_FILE_NAME}.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&temporary);
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&body)?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// A status file read back by diagnostics.
#[derive(Debug, Clone)]
pub struct IbusStatusReading {
    pub status: IbusStatus,
    /// The publishing engine process is still running.
    pub live: bool,
}

/// Read the engine's published status. Files that are not private, too
/// large, from another schema, or unparsable are ignored.
pub fn read_status() -> Option<IbusStatusReading> {
    read_status_at(&status_path()?)
}

pub fn read_status_at(path: &Path) -> Option<IbusStatusReading> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.len() > MAX_STATUS_BYTES
    {
        return None;
    }
    let status: IbusStatus = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    if status.schema != IBUS_STATUS_SCHEMA {
        return None;
    }
    let live = fs::read_to_string(format!("/proc/{}/comm", status.pid))
        .is_ok_and(|comm| comm.trim() == "wayexpand-ibus");
    Some(IbusStatusReading { status, live })
}

/// A plain-language verdict about one observed field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IbusFieldVerdict {
    /// IBus emitted replacement actions, but the client result is unknown.
    OutputEmittedUnverified,
    /// The field reported normal content and surrounding text. This is a
    /// prerequisite only; policy admission and client insertion are unknown.
    ReplacementContextObserved,
    /// IBus never told the engine the field's type, so capture stayed off.
    NoContentType,
    /// The field is a password, PIN, or private field; capture stays off.
    Sensitive,
    /// The client cannot show the engine its text (terminals, some
    /// Electron/XWayland clients); IBus cannot replace text here.
    NoSurroundingText,
    /// A trigger matched but the client's text did not confirm it.
    Mismatch,
    /// A trigger matched but policy or the compatibility setting refused.
    Policy,
    /// A multiline replacement waits for the explicit multiline consent.
    MultilineConsent,
    /// The snippet is a kind IBus preedit cannot apply (a command, a form
    /// or a regex trigger).
    PreeditUnsupported,
    /// The engine saw no keys in this field.
    Idle,
    /// Every key went to the app-scoped evdev route, which owns this app.
    EvdevRoute,
}

/// What a terminal field's lack of replacement means, from whether terminal
/// preedit was on. Only for a terminal whose verdict is
/// [`IbusFieldVerdict::NoSurroundingText`] or [`IbusFieldVerdict::Mismatch`]:
/// every other verdict means the same in a terminal as anywhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalFieldState {
    /// Terminal preedit is off, so terminals never get replacement.
    PreeditOff,
    /// The status does not say whether terminal preedit was on (written by
    /// an engine from before it was recorded).
    PreeditUnknown,
    /// Terminal preedit is on, but the latest replacement was refused: the
    /// held text did not confirm the trigger.
    ReplacementRefused,
    /// Terminal preedit is on and nothing was refused: the field is ready,
    /// it simply shares no text before the cursor.
    PreeditReady,
}

impl TerminalFieldState {
    pub fn of(field: &IbusFieldActivity) -> Option<Self> {
        if !field.terminal_purpose
            || !matches!(
                IbusFieldVerdict::of(field),
                IbusFieldVerdict::NoSurroundingText | IbusFieldVerdict::Mismatch
            )
        {
            return None;
        }
        let refused = field.latest_match == IbusLatestMatch::Refused;
        Some(match field.terminal_preedit_active {
            Some(false) => Self::PreeditOff,
            None => Self::PreeditUnknown,
            Some(true) if refused => Self::ReplacementRefused,
            Some(true) => Self::PreeditReady,
        })
    }
}

/// What a field's latest evidence means, decided once so `wayexpand why`
/// and the GUI's next step cannot disagree; each only words and acts on it.
///
/// The order matters:
/// 1. a terminal with terminal preedit off refuses replacement whatever the
///    trigger, so pointing at the snippet would send the user the wrong way;
/// 2. a no-match from the latest key is the newest evidence about the field;
/// 3. otherwise a terminal's own state decides what its lack of replacement
///    means;
/// 4. otherwise the field verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldDiagnosis {
    TerminalPreeditOff,
    TriggerNotMatched,
    /// A terminal whose state is not [`TerminalFieldState::PreeditOff`].
    /// The verdict is kept for front ends that word an unknown terminal
    /// state through it.
    Terminal {
        state: TerminalFieldState,
        verdict: IbusFieldVerdict,
    },
    Verdict(IbusFieldVerdict),
}

impl FieldDiagnosis {
    pub fn of(field: &IbusFieldActivity) -> Self {
        Self::from_parts(
            IbusFieldVerdict::of(field),
            TerminalFieldState::of(field),
            Some(field.latest_match),
        )
    }

    /// The diagnosis from a field's verdict, terminal state and latest
    /// outcome, for callers that keep those parts rather than the field.
    pub fn from_parts(
        verdict: IbusFieldVerdict,
        terminal: Option<TerminalFieldState>,
        latest_match: Option<IbusLatestMatch>,
    ) -> Self {
        match terminal {
            Some(TerminalFieldState::PreeditOff) => Self::TerminalPreeditOff,
            _ if latest_match == Some(IbusLatestMatch::NoMatch) => Self::TriggerNotMatched,
            Some(state) => Self::Terminal { state, verdict },
            None => Self::Verdict(verdict),
        }
    }
}

impl IbusFieldVerdict {
    pub fn of(field: &IbusFieldActivity) -> Self {
        if field.is_owned_by_evdev() {
            return Self::EvdevRoute;
        }
        match field.latest_match {
            IbusLatestMatch::OutputSubmitted => return Self::OutputEmittedUnverified,
            IbusLatestMatch::NoMatch | IbusLatestMatch::Refused => {}
            IbusLatestMatch::Unknown if field.expansions > 0 && !field.latest_match_cleared => {
                // Older status files contain only cumulative counters and
                // cannot correlate them with the latest key.
                return Self::OutputEmittedUnverified;
            }
            IbusLatestMatch::Unknown => {}
        }
        match field.content_type {
            IbusContentTypeState::Sensitive => return Self::Sensitive,
            IbusContentTypeState::Unknown if field.keys > 0 => return Self::NoContentType,
            _ => {}
        }
        let latest_refusal = match field.latest_match {
            IbusLatestMatch::NoMatch => None,
            _ => field.last_refusal,
        };
        match latest_refusal {
            Some(IbusRefusal::Policy) => return Self::Policy,
            Some(IbusRefusal::MultilineConsent) => return Self::MultilineConsent,
            Some(IbusRefusal::PreeditUnsupported) => return Self::PreeditUnsupported,
            Some(IbusRefusal::SurroundingTextMismatch) if field.surrounding_nonempty => {
                return Self::Mismatch
            }
            Some(_) => return Self::NoSurroundingText,
            None => {}
        }
        if field.keys == 0 {
            return Self::Idle;
        }
        // Typing without a matched trigger: judge readiness from what the
        // client reported, so an app can be checked before a trigger is typed.
        if !field.surrounding_capability || !field.surrounding_nonempty {
            Self::NoSurroundingText
        } else {
            Self::ReplacementContextObserved
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::OutputEmittedUnverified => "output-emitted-unverified",
            Self::ReplacementContextObserved => "replacement-context-observed",
            Self::NoContentType => "no-content-type",
            Self::Sensitive => "sensitive",
            Self::NoSurroundingText => "no-surrounding-text",
            Self::Mismatch => "text-mismatch",
            Self::Policy => "refused-by-policy",
            Self::MultilineConsent => "multiline-consent-required",
            Self::PreeditUnsupported => "snippet-unsupported-in-preedit",
            Self::Idle => "idle",
            Self::EvdevRoute => "handled-by-evdev-route",
        }
    }

    pub fn explanation(self) -> &'static str {
        match self {
            Self::OutputEmittedUnverified => "IBus emitted replacement actions, but the target application result is unknown; inspect the field before continuing",
            Self::ReplacementContextObserved => "the field reported normal content and surrounding text; policy admission, trigger matching, and target insertion are not verified",
            Self::NoContentType => {
                "IBus never reported this field's type, so capture stayed off (restart the engine: `ibus engine wayexpand`; if it persists, report a bug with `wayexpand support-bundle`)"
            }
            Self::Sensitive => "password, PIN, or private field: expansion is intentionally off",
            Self::NoSurroundingText => {
                "this app did not provide IBus with the text before the cursor, so replacement was refused; telemetry does not identify the app. Use `wayexpand-gui --picker --copy-only` to copy a snippet and paste it manually. In a terminal that reports itself to IBus as one (VTE terminals such as Ptyxis and GNOME Terminal), you can opt in to `ibus_terminal_preedit = true`, which holds a possible trigger as preedit instead of deleting it; that is not a browser workaround."
            }
            Self::Mismatch => {
                "the app's reported text did not end with the trigger (cursor moved, selection, or autocorrect), so the replacement was refused"
            }
            Self::Policy => {
                "organization policy, compatibility consent, or `ibus_commit_max_chars` refused the replacement; see `wayexpand doctor --security`"
            }
            Self::MultilineConsent => {
                "the replacement contains line breaks or tabs, which IBus preedit commits only with `terminal_paste_allow_multiline_typing = true` (a newline in a terminal can run a command; in this mode a terminal that is not in `terminal_apps` cannot be told from an ordinary field)"
            }
            Self::PreeditUnsupported => {
                "IBus preedit (terminal preedit or `ibus_preedit_without_surrounding`) cannot apply this snippet: command-backed snippets and forms finish after the key, and regex triggers cannot be confirmed from held text. Use a literal trigger with plain text here, or Quick Picker"
            }
            Self::Idle => "no keys were seen in this field",
            Self::EvdevRoute => "this app is assigned to the app-scoped evdev route (settings.terminal_apps or raw_capture_apps), which expands here instead of IBus",
        }
    }
}

/// Classify why surrounding text failed to confirm a trigger: the client
/// lacks the capability, never reported any text for this field (terminals
/// report nothing or an empty string), has not reported since the last
/// change, or reported text that does not end with the trigger.
pub(crate) fn classify_surrounding_refusal(
    capability: bool,
    text_seen: bool,
    model_present: bool,
) -> IbusRefusal {
    if !capability {
        IbusRefusal::NoSurroundingCapability
    } else if !text_seen {
        IbusRefusal::SurroundingTextEmpty
    } else if !model_present {
        IbusRefusal::SurroundingTextUnknown
    } else {
        IbusRefusal::SurroundingTextMismatch
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WX-1229-01: the status names the ibus-daemon the engine's connection
    /// reaches and the engine's launcher, so a daemon named by a stale or
    /// competing bus address file cannot pass for the one serving keys.
    #[test]
    fn status_records_the_connected_daemon_and_launcher() {
        let telemetry = IbusTelemetry::new();
        assert_eq!(telemetry.snapshot().ibus_daemon_pid, None);
        telemetry.set_ibus_connection(Some(13118), Some(13118));
        let status = telemetry.snapshot();
        assert_eq!(status.ibus_daemon_pid, Some(13118));
        assert_eq!(status.parent_pid, Some(13118));
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["ibus_daemon_pid"], 13118);

        // Status from an older engine has neither field.
        let mut older = json;
        let object = older.as_object_mut().unwrap();
        object.remove("ibus_daemon_pid");
        object.remove("parent_pid");
        let parsed: IbusStatus = serde_json::from_value(older).unwrap();
        assert_eq!(parsed.ibus_daemon_pid, None);
        assert_eq!(parsed.parent_pid, None);
    }

    /// An unchanged check must not clear a context mismatch that the
    /// `config-generation` route check relies on.
    #[test]
    fn an_unchanged_reload_keeps_the_context_mismatch_count() {
        let telemetry = IbusTelemetry::new();
        telemetry.config_generation_published(3, 0);
        telemetry.set_context_diagnostics(3, 2, 1);
        telemetry.config_reload_unchanged(3, 3);
        let status = telemetry.snapshot();
        assert_eq!(status.config_reload_outcome, ReloadOutcome::Unchanged);
        assert_eq!(status.config_generation, 3);
        assert_eq!(status.config_generation_mismatches, 1);
    }

    #[test]
    fn field_records_are_bounded_and_ordered() {
        let telemetry = IbusTelemetry::new();
        let mut previous = None;
        for _ in 0..(MAX_RECENT_FIELDS + 3) {
            previous = Some(telemetry.focus_in(previous));
        }
        let status = telemetry.snapshot();
        assert_eq!(status.recent_fields.len(), MAX_RECENT_FIELDS);
        assert_eq!(
            status.recent_fields.last().unwrap().sequence,
            (MAX_RECENT_FIELDS + 3) as u64
        );
        assert_eq!(status.recent_fields.iter().filter(|f| f.focused).count(), 1);
    }

    #[test]
    fn expansion_telemetry_exposes_only_an_opaque_transaction_id() {
        let telemetry = IbusTelemetry::new();
        let field = Some(telemetry.focus_in(None));
        telemetry.expansion(field);
        telemetry.output_record(
            field,
            "ibus-context-only",
            5,
            Some(10),
            "emitted-unverified",
        );
        let status = telemetry.snapshot();
        let id = status
            .last_transaction_id
            .expect("emitted expansion has an ID");
        assert!(id.contains('-'));
        assert_eq!(status.totals.expansions, 1);
        assert!(!id.contains("trigger"));
        assert!(!id.contains("replacement"));
    }

    #[test]
    fn output_flight_recorder_is_bounded_and_content_free() {
        let telemetry = IbusTelemetry::new();
        for _ in 0..MAX_RECENT_OUTPUTS + 2 {
            telemetry.output_record(
                Some(7),
                "ibus-context-only",
                128,
                Some(42),
                "emitted-unverified",
            );
        }
        let status = telemetry.snapshot();
        assert_eq!(status.recent_outputs.len(), MAX_RECENT_OUTPUTS);
        let record = status.recent_outputs.last().unwrap();
        assert_eq!(record.backend, "ibus");
        assert_eq!(record.focus_generation, Some(7));
        assert_eq!(record.expected_characters, 128);
        assert_eq!(record.duration_us, Some(42));
        assert_eq!(record.outcome, "emitted-unverified");
        let serialized = serde_json::to_string(&status).unwrap();
        assert!(!serialized.contains("private-trigger"));
        assert!(!serialized.contains("replacement contents"));
    }

    #[test]
    fn a_refusal_with_terminal_preedit_off_is_not_blamed_on_preedit_after_a_reload() {
        let telemetry = IbusTelemetry::new();
        let field = Some(telemetry.focus_in(None));
        telemetry.capabilities(field, true);
        telemetry.content_type(field, false);
        telemetry.surrounding_text(field, false);
        telemetry.terminal_purpose(field, true, false);
        telemetry.key(field, true);
        telemetry.terminal_purpose(field, true, false);
        telemetry.refusal(field, IbusRefusal::SurroundingTextEmpty);
        let off = telemetry.snapshot().recent_fields.pop().unwrap();
        assert_eq!(
            TerminalFieldState::of(&off),
            Some(TerminalFieldState::PreeditOff)
        );

        // A reload turns terminal preedit on while the terminal keeps focus.
        telemetry.terminal_purpose(field, true, true);
        let reloaded = telemetry.snapshot().recent_fields.pop().unwrap();
        assert_eq!(reloaded.last_refusal, None);
        assert_eq!(reloaded.latest_match, IbusLatestMatch::Unknown);
        assert_ne!(
            TerminalFieldState::of(&reloaded),
            Some(TerminalFieldState::ReplacementRefused)
        );

        // A refusal under the new configuration is reported as one.
        telemetry.key(field, true);
        telemetry.terminal_purpose(field, true, true);
        telemetry.refusal(field, IbusRefusal::SurroundingTextEmpty);
        let refused = telemetry.snapshot().recent_fields.pop().unwrap();
        assert_eq!(
            TerminalFieldState::of(&refused),
            Some(TerminalFieldState::ReplacementRefused)
        );
    }

    /// WX-1226G-04: the one classification order `wayexpand why` and the
    /// GUI share.
    #[test]
    fn field_diagnosis_puts_terminal_preedit_off_then_a_no_match_first() {
        use IbusFieldVerdict as V;
        use TerminalFieldState as T;
        let no_match = Some(IbusLatestMatch::NoMatch);
        let refused = Some(IbusLatestMatch::Refused);
        assert_eq!(
            FieldDiagnosis::from_parts(V::NoSurroundingText, Some(T::PreeditOff), no_match),
            FieldDiagnosis::TerminalPreeditOff
        );
        for terminal in [None, Some(T::PreeditUnknown), Some(T::PreeditReady)] {
            assert_eq!(
                FieldDiagnosis::from_parts(V::NoContentType, terminal, no_match),
                FieldDiagnosis::TriggerNotMatched,
                "{terminal:?}"
            );
        }
        assert_eq!(
            FieldDiagnosis::from_parts(V::Mismatch, Some(T::ReplacementRefused), refused),
            FieldDiagnosis::Terminal {
                state: T::ReplacementRefused,
                verdict: V::Mismatch
            }
        );
        assert_eq!(
            FieldDiagnosis::from_parts(V::Sensitive, None, None),
            FieldDiagnosis::Verdict(V::Sensitive)
        );
    }

    /// WX-1226F-03: an expansion made with terminal preedit on is not read
    /// as the latest result after a reload turns it off in the same focus
    /// interval, while status from an engine without `latest_match` still
    /// falls back to the cumulative counters.
    #[test]
    fn an_earlier_expansion_does_not_hide_terminal_preedit_turned_off() {
        let telemetry = IbusTelemetry::new();
        let field = Some(telemetry.focus_in(None));
        telemetry.capabilities(field, true);
        telemetry.content_type(field, false);
        telemetry.surrounding_text(field, false);
        telemetry.terminal_purpose(field, true, true);
        telemetry.key(field, true);
        telemetry.expansion(field);
        let expanded = telemetry.snapshot().recent_fields.pop().unwrap();
        assert_eq!(
            IbusFieldVerdict::of(&expanded),
            IbusFieldVerdict::OutputEmittedUnverified
        );

        // A reload turns terminal preedit off while the terminal keeps focus.
        telemetry.terminal_purpose(field, true, false);
        let off = telemetry.snapshot().recent_fields.pop().unwrap();
        assert_eq!(off.expansions, 1, "cumulative counters are kept");
        assert_ne!(
            IbusFieldVerdict::of(&off),
            IbusFieldVerdict::OutputEmittedUnverified
        );
        assert_eq!(
            TerminalFieldState::of(&off),
            Some(TerminalFieldState::PreeditOff)
        );

        // The next key there is not captured (terminal preedit is off and
        // a terminal shares no surrounding text): still not the old
        // expansion.
        telemetry.key(field, false);
        let typed_again = telemetry.snapshot().recent_fields.pop().unwrap();
        assert_ne!(
            IbusFieldVerdict::of(&typed_again),
            IbusFieldVerdict::OutputEmittedUnverified
        );
        assert_eq!(
            TerminalFieldState::of(&typed_again),
            Some(TerminalFieldState::PreeditOff)
        );

        // Status written before latest_match existed: no flag, so the
        // counters still stand in for the latest result.
        let mut legacy = serde_json::to_value(&off).unwrap();
        let legacy = legacy.as_object_mut().unwrap();
        legacy.remove("latest_match");
        legacy.remove("latest_match_cleared");
        let legacy: IbusFieldActivity =
            serde_json::from_value(serde_json::Value::Object(legacy.clone())).unwrap();
        assert_eq!(
            IbusFieldVerdict::of(&legacy),
            IbusFieldVerdict::OutputEmittedUnverified
        );
    }

    #[test]
    fn verdicts_explain_terminal_like_and_sensitive_fields() {
        let telemetry = IbusTelemetry::new();
        let field = Some(telemetry.focus_in(None));
        telemetry.capabilities(field, true);
        telemetry.content_type(field, false);
        telemetry.surrounding_text(field, false);
        for _ in 0..3 {
            telemetry.key(field, true);
        }
        telemetry.refusal(field, IbusRefusal::SurroundingTextEmpty);
        let terminal = telemetry.snapshot().recent_fields.pop().unwrap();
        assert_eq!(
            IbusFieldVerdict::of(&terminal),
            IbusFieldVerdict::NoSurroundingText
        );
        let explanation = IbusFieldVerdict::NoSurroundingText.explanation();
        assert!(explanation.contains("telemetry does not identify the app"));
        assert!(explanation.contains("not a browser workaround"));
        assert!(explanation.contains("ibus_terminal_preedit = true"));
        assert!(!explanation.contains("--terminals"));

        let field = Some(telemetry.focus_in(field));
        telemetry.content_type(field, true);
        telemetry.key(field, false);
        let password = telemetry.snapshot().recent_fields.pop().unwrap();
        assert_eq!(IbusFieldVerdict::of(&password), IbusFieldVerdict::Sensitive);

        let field = Some(telemetry.focus_in(field));
        telemetry.capabilities(field, true);
        telemetry.content_type(field, false);
        telemetry.surrounding_text(field, true);
        telemetry.key(field, true);
        let editor = telemetry.snapshot().recent_fields.pop().unwrap();
        assert_eq!(
            IbusFieldVerdict::of(&editor),
            IbusFieldVerdict::ReplacementContextObserved
        );
        telemetry.expansion(field);
        let editor = telemetry.snapshot().recent_fields.pop().unwrap();
        assert_eq!(
            IbusFieldVerdict::of(&editor),
            IbusFieldVerdict::OutputEmittedUnverified
        );
        assert_eq!(
            IbusFieldVerdict::of(&editor).label(),
            "output-emitted-unverified"
        );
        assert!(IbusFieldVerdict::of(&editor)
            .explanation()
            .contains("target application result is unknown"));
    }

    #[test]
    fn status_round_trips_through_a_private_file_only() {
        let directory =
            std::env::temp_dir().join(format!("wayexpand-ibus-status-{}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.join(STATUS_FILE_NAME);
        let telemetry = IbusTelemetry::new();
        telemetry.focus_in(None);
        write_status(&path, &telemetry.snapshot()).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let reading = read_status_at(&path).unwrap();
        assert_eq!(reading.status.recent_fields.len(), 1);
        // A group- or world-readable file is not trusted.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_status_at(&path).is_none());
        // Neither is a shared directory.
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(write_status(&path, &telemetry.snapshot()).is_err());
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn status_never_serializes_text() {
        let status = IbusTelemetry::new().snapshot();
        let json = serde_json::to_value(&status).unwrap();
        let field = serde_json::to_value(IbusFieldActivity::default()).unwrap();
        let keys: Vec<&str> = field
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert!(keys
            .iter()
            .all(|key| !matches!(*key, "text" | "trigger" | "replacement")));
        assert!(json.get("recent_fields").is_some());
    }
}
