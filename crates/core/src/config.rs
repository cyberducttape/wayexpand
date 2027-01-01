use crate::{ClipboardReader, KeyChord, Matcher, TemplateContext, TemplateError};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    os::fd::{AsRawFd, OwnedFd},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;

mod edit;

use crate::limits::COMMAND_LIMITS;
use crate::limits::{
    MAX_ALIASES, MAX_APP_FILTERS, MAX_APP_FILTER_CHARS, MAX_CATEGORY_CHARS, MAX_DESCRIPTION_CHARS,
    MAX_EXPANSIONS, MAX_HOTKEYS, MAX_HOTKEY_DESCRIPTION_CHARS, MAX_REPLACEMENT_BYTES, MAX_TAGS,
    MAX_TAG_CHARS, MAX_TEMPLATE_ENV, MAX_TRIGGER_CHARS,
};
pub(crate) use crate::limits::{
    MAX_CONFIG_BYTES, MAX_EFFECTIVE_TRIGGERS, MAX_EFFECTIVE_TRIGGER_SCALARS,
    MAX_TOTAL_TRIGGER_CHARS,
};
const MAX_COMMAND_ARGS: usize = COMMAND_LIMITS.max_args;
const MAX_COMMAND_PROGRAM_CHARS: usize = COMMAND_LIMITS.max_program_chars;
const MAX_COMMAND_ARG_CHARS: usize = COMMAND_LIMITS.max_arg_chars;
const MAX_COMMAND_ARG_DATA_CHARS: usize = COMMAND_LIMITS.max_arg_data_chars;
const MAX_COMMAND_ENV_VARS: usize = COMMAND_LIMITS.max_env_vars;
const MAX_COMMAND_ENV_NAME_CHARS: usize = COMMAND_LIMITS.max_env_name_chars;
const MAX_COMMAND_TIMEOUT_MS: u64 = COMMAND_LIMITS.max_timeout_ms;
const MAX_COMMAND_CACHE_MS: u64 = COMMAND_LIMITS.max_cache_ms;
const CONFIG_LOCK_TIMEOUT: Duration = Duration::from_secs(2);
static EXPANSION_ID_FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(1);

fn new_expansion_id() -> String {
    let mut bytes = [0_u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let counter = EXPANSION_ID_FALLBACK_COUNTER.fetch_add(1, Ordering::Relaxed);
        bytes[..8].copy_from_slice(&(timestamp as u64).to_be_bytes());
        bytes[8..12].copy_from_slice(&std::process::id().to_be_bytes());
        bytes[12..].copy_from_slice(&(counter as u32).to_be_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut hex = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            hex.push('-');
        }
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Assign deterministic UUID-shaped IDs to legacy snippets loaded from a
/// read-only source. The canonical source path separates independent files;
/// the trigger is the stable per-entry key available before migration.
/// Writable adoption still replaces these compatibility IDs with persisted
/// random UUIDs through the normal migration path.
pub(crate) fn assign_read_only_legacy_ids(config: &mut Config, source: &str, path: &Path) -> bool {
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;
    use std::os::unix::ffi::OsStrExt;

    let Ok(document) = toml::from_str::<toml::Value>(source) else {
        return false;
    };
    let Some(entries) = document.get("expansion").and_then(toml::Value::as_array) else {
        return false;
    };
    let mut modified = false;
    let mut trigger_counts = HashMap::<String, usize>::new();
    for expansion in &config.expansion {
        *trigger_counts.entry(expansion.trigger.clone()).or_default() += 1;
    }
    let mut trigger_occurrences = HashMap::<String, usize>::new();
    for (index, expansion) in config.expansion.iter_mut().enumerate() {
        let occurrence = trigger_occurrences
            .entry(expansion.trigger.clone())
            .or_default();
        let ordinal = *occurrence;
        *occurrence += 1;
        let has_id = entries
            .get(index)
            .and_then(toml::Value::as_table)
            .is_some_and(|table| table.contains_key("id"));
        if has_id {
            continue;
        }
        modified = true;
        let mut digest = Sha256::new();
        digest.update(b"WayExpand read-only legacy expansion ID v1\0");
        digest.update(path.as_os_str().as_bytes());
        digest.update([0]);
        digest.update(expansion.trigger.as_bytes());
        // Keep existing compatibility IDs for unique triggers. When a
        // trigger occurs more than once (for example a disabled alternate),
        // include its deterministic source-order ordinal to avoid assigning
        // the same identity to distinct legacy entries.
        if trigger_counts
            .get(&expansion.trigger)
            .is_some_and(|count| *count > 1)
        {
            digest.update([0]);
            digest.update((ordinal as u64).to_be_bytes());
        }
        let digest = digest.finalize();
        let mut bytes: [u8; 16] = digest[..16].try_into().expect("SHA-256 prefix length");
        // Version 8 is the RFC-defined slot for custom deterministic hashes.
        bytes[6] = (bytes[6] & 0x0f) | 0x80;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let mut id = String::with_capacity(36);
        for (index, byte) in bytes.iter().enumerate() {
            if matches!(index, 4 | 6 | 8 | 10) {
                id.push('-');
            }
            use std::fmt::Write as _;
            let _ = write!(id, "{byte:02x}");
        }
        expansion.id = id;
    }
    modified
}

fn source_has_legacy_expansion_ids(source: &str) -> bool {
    let Ok(document) = toml::from_str::<toml::Value>(source) else {
        return false;
    };
    document
        .get("expansion")
        .and_then(toml::Value::as_array)
        .is_some_and(|expansions| {
            expansions.iter().any(|expansion| {
                expansion
                    .as_table()
                    .is_some_and(|table| !table.contains_key("id"))
            })
        })
}

/// Add generated IDs to a validated legacy source without reserializing any
/// unrelated configuration fields or replacing snippet tables.
fn add_missing_expansion_ids(source: &str, config: &Config) -> Result<String, ConfigError> {
    let mut document = source
        .parse::<toml_edit::DocumentMut>()
        .map_err(|_| ConfigError::FormatPreservingEdit)?;
    let expansions = document
        .get_mut("expansion")
        .ok_or(ConfigError::FormatPreservingEdit)?;

    if let Some(tables) = expansions.as_array_of_tables_mut() {
        if tables.len() != config.expansion.len() {
            return Err(ConfigError::FormatPreservingEdit);
        }
        for (table, expansion) in tables.iter_mut().zip(&config.expansion) {
            if table.get("id").is_none() {
                table.insert("id", toml_edit::value(&expansion.id));
            }
        }
    } else if let Some(values) = expansions
        .as_value_mut()
        .and_then(toml_edit::Value::as_array_mut)
    {
        if values.len() != config.expansion.len() {
            return Err(ConfigError::FormatPreservingEdit);
        }
        for (value, expansion) in values.iter_mut().zip(&config.expansion) {
            let toml_edit::Value::InlineTable(table) = value else {
                return Err(ConfigError::FormatPreservingEdit);
            };
            if !table.contains_key("id") {
                table.insert("id", expansion.id.clone().into());
            }
        }
    } else {
        return Err(ConfigError::FormatPreservingEdit);
    }

    Ok(document.to_string())
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub expansion: Vec<ExpansionConfig>,
    #[serde(default)]
    pub hotkey: Vec<HotkeyConfig>,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub organization: OrganizationPolicy,
}

/// Exact validated source snapshot used to detect a stale editor before save.
/// The source is shared with `LoadedConfig` so format-preserving editors can
/// parse the same bytes without reopening the path.
#[derive(Clone, PartialEq, Eq)]
pub struct ConfigRevision(Arc<str>);

/// A known setting field. Keeping keys closed prevents mutations from
/// silently creating misspelled TOML keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingKey {
    MaxBufferChars,
    UndoChord,
    FontScale,
    LibeiTokenPersistence,
    Fcitx5DirectCommit,
    TemplateEnv,
    AllowClipboard,
    ClipboardMode,
    UsageStats,
    CompatibilityMode,
    KeystrokeMaxChars,
    IbusCommitMaxChars,
    TerminalApps,
    RawCaptureApps,
    RawCaptureFallbackEnabled,
    TerminalPaste,
    TerminalPasteAllowClipboardLoss,
    TerminalPasteAllowMultilineTyping,
    RefusalNotifications,
    IbusTerminalPreedit,
    IbusPreeditWithoutSurrounding,
    DisabledGroups,
}

impl SettingKey {
    pub const fn as_toml_key(self) -> &'static str {
        match self {
            Self::MaxBufferChars => "max_buffer_chars",
            Self::UndoChord => "undo_chord",
            Self::FontScale => "font_scale",
            Self::LibeiTokenPersistence => "libei_token_persistence",
            Self::Fcitx5DirectCommit => "fcitx5_direct_commit",
            Self::TemplateEnv => "template_env",
            Self::AllowClipboard => "allow_clipboard",
            Self::ClipboardMode => "clipboard_mode",
            Self::UsageStats => "usage_stats",
            Self::CompatibilityMode => "compatibility_mode",
            Self::KeystrokeMaxChars => "keystroke_max_chars",
            Self::IbusCommitMaxChars => "ibus_commit_max_chars",
            Self::TerminalApps => "terminal_apps",
            Self::RawCaptureApps => "raw_capture_apps",
            Self::RawCaptureFallbackEnabled => "raw_capture_fallback_enabled",
            Self::TerminalPaste => "terminal_paste",
            Self::TerminalPasteAllowClipboardLoss => "terminal_paste_allow_clipboard_loss",
            Self::TerminalPasteAllowMultilineTyping => "terminal_paste_allow_multiline_typing",
            Self::RefusalNotifications => "refusal_notifications",
            Self::IbusTerminalPreedit => "ibus_terminal_preedit",
            Self::IbusPreeditWithoutSurrounding => "ibus_preedit_without_surrounding",
            Self::DisabledGroups => "disabled_groups",
        }
    }
}

/// One source-aware configuration operation. `SetSetting` always records a
/// local value, including a default; `InheritSetting` removes the local key.
#[derive(Debug, Clone, PartialEq)]
pub enum ConfigMutation {
    /// Apply a sequence of source-aware edits to one in-memory document and
    /// validate the final result before writing it.
    Batch(Vec<ConfigMutation>),
    ReplaceConfig(Config),
    SetSetting {
        key: SettingKey,
        value: toml::Value,
    },
    InheritSetting {
        key: SettingKey,
    },
    UpdateSnippet(ExpansionConfig),
    AddSnippet(ExpansionConfig),
    RemoveSnippet {
        id: String,
    },
    AssignMissingIds,
    RestoreSource {
        source: ConfigRevision,
    },
}

impl std::fmt::Debug for ConfigRevision {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ConfigRevision")
            .field("bytes", &self.0.len())
            .finish_non_exhaustive()
    }
}

impl ConfigRevision {
    /// The validated source text this revision identifies.
    pub(crate) fn source(&self) -> &str {
        &self.0
    }

    /// Stable content identifier for binding a review step to an apply step.
    /// The digest discloses no configuration text and prevents an apply from
    /// silently using a backup or active file changed after preview.
    pub fn fingerprint(&self) -> String {
        use sha2::Digest;
        use std::fmt::Write as _;
        let digest = sha2::Sha256::digest(self.0.as_bytes());
        let mut encoded = String::with_capacity(64);
        for byte in digest {
            let _ = write!(encoded, "{byte:02x}");
        }
        format!("sha256:{encoded}")
    }
}

#[derive(Debug)]
pub struct LoadedConfig {
    pub config: Config,
    pub revision: ConfigRevision,
    /// Validated source text, including explicit assignments whose values are
    /// equal to serde defaults. Format-preserving mutations must retain this
    /// presence information for fleet precedence decisions.
    pub(crate) source: Arc<str>,
}

impl LoadedConfig {
    /// Parse `text` as a library, with `text` as its revision.
    pub(crate) fn from_text(text: String) -> Result<Self, ConfigError> {
        let config = Config::parse(&text)?;
        let source: Arc<str> = Arc::from(text);
        Ok(Self {
            config,
            revision: ConfigRevision(source.clone()),
            source,
        })
    }

    pub fn source(&self) -> &str {
        &self.source
    }
}

/// A keyboard chord which invokes a bounded direct program action.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HotkeyConfig {
    pub chord: String,
    #[serde(default)]
    pub description: String,
    pub command: CommandConfig,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub max_buffer_chars: usize,
    /// A key chord (e.g. `"Ctrl+Z"`) that, pressed immediately after a
    /// successful expansion with no other keystroke in between, reverts it
    /// -- erasing the inserted replacement and typing the original trigger
    /// back. `None` (the default) disables this entirely, matching every
    /// config written before it existed. The explicit string `"off"` also
    /// represents `None` while preserving a local override over fleet layers.
    #[serde(default, deserialize_with = "deserialize_undo_chord")]
    pub undo_chord: Option<String>,
    /// Font size scaling for the GUI (Small, Normal, Large, ExtraLarge, Huge).
    /// Defaults to Normal (1.0x). Enables accessibility for vision-impaired users
    /// and high-DPI displays.
    #[serde(default)]
    pub font_scale: FontScale,
    /// Enable persistent portal session tokens for libei/RemoteDesktop portal.
    /// When enabled, the daemon stores session restoration tokens to avoid
    /// showing consent dialogs on every reconnect. Tokens are stored in
    /// ~/.config/wayexpand/ with mode 0600 (user-only read/write).
    /// Defaults to true. Set to false to request fresh consent every time.
    /// Standalone processes use `$XDG_CONFIG_HOME/wayexpand` (or
    /// `$HOME/.config/wayexpand`); packaged systemd units provide the
    /// absolute `WAYEXPAND_PORTAL_TOKEN_PATH` override explicitly.
    #[serde(default = "default_libei_persistence")]
    pub libei_token_persistence: bool,
    /// Use an installed Fcitx5 direct-commit bridge when the libei route is
    /// active. The bridge is optional and disabled by default.
    #[serde(default)]
    pub fcitx5_direct_commit: bool,
    /// Environment variables snippets may read with `{{env:NAME}}`. Only
    /// names listed here are readable; any other name is a config error.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub template_env: Vec<String>,
    /// Allow `{{clipboard}}`. Off by default: the clipboard often holds
    /// passwords and other secrets. Organization policy can still block it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub allow_clipboard: bool,
    /// Clipboard expansion consistency policy. Prefetch is the historical
    /// behavior; Fresh reads at render time and Disabled rejects the
    /// clipboard template variable even when allow_clipboard is true.
    /// Omitted when default so saved configs still load in older readers,
    /// which reject unknown settings.
    #[serde(skip_serializing_if = "ClipboardMode::is_prefetch")]
    pub clipboard_mode: ClipboardMode,
    /// Record local usage statistics (snippet IDs, counts, and dates; never
    /// text) next to the configuration. On by default; nothing leaves the
    /// machine.
    #[serde(default = "default_usage_stats", skip_serializing_if = "is_true")]
    pub usage_stats: bool,
    /// Whether non-atomic routes may replace triggers automatically.
    /// Off by default, including routes that verify surrounding text: only
    /// atomic replacement is admitted. Non-atomic routes leave the trigger
    /// intact for manual recovery unless compatibility is explicitly enabled.
    /// Omitted when off so saved configs still load in older readers.
    #[serde(skip_serializing_if = "CompatibilityMode::is_off")]
    pub compatibility_mode: CompatibilityMode,
    /// Longest payload, in characters, that a paced keystroke route will type
    /// or a non-atomic route will use for replacement. Replacement still
    /// requires explicit compatibility consent and verified focus admission.
    /// The default is intentionally short; raising it accepts a longer
    /// non-atomic output window. Omitted when default so saved configs still
    /// load in older readers.
    #[serde(
        default = "default_keystroke_max_chars",
        skip_serializing_if = "is_default_keystroke_max_chars"
    )]
    pub keystroke_max_chars: usize,
    /// Longest replacement, in characters, carried by the IBus route's
    /// `CommitText` signal. Trigger deletion is a separate D-Bus signal, so
    /// this is not a typing-time budget like `keystroke_max_chars` and does
    /// not make replacement atomic; compatibility consent and
    /// surrounding-text confirmation are still required.
    /// Omitted when default so saved configs still load in older readers.
    #[serde(
        default = "default_ibus_commit_max_chars",
        skip_serializing_if = "is_default_ibus_commit_max_chars"
    )]
    pub ibus_commit_max_chars: usize,
    /// Terminal apps, as app IDs (`app_id_exact:` by default,
    /// `app_id_glob:`), compositor-verified executable paths
    /// (`process_executable_exact:`), or explicitly accepted Linux process
    /// names (`process_name_exact:`). Process names are weaker identities:
    /// applications can change them. Terminals cannot report the text before the cursor,
    /// so input-method routes cannot replace text there. A daemon started
    /// with `--terminal-apps-only` expands automatically only while one of
    /// these apps is focused. Omitted when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub terminal_apps: Vec<String>,
    /// Additional applications owned by the explicitly enabled evdev
    /// fallback beside IBus. IBus suppresses its own matcher in these apps,
    /// while the evdev daemon is restricted to this list and `terminal_apps`.
    /// Raw evdev still observes all keyboard events and cannot identify
    /// sensitive fields.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub raw_capture_apps: Vec<String>,
    /// Setup-managed switch for app ownership handoff to the evdev companion.
    /// When enabled, IBus yields matching in both `terminal_apps` and
    /// `raw_capture_apps`; merely listing apps never disables IBus matching.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub raw_capture_fallback_enabled: bool,
    /// Deliver replacements in `terminal_apps` by pasting them (the terminal's
    /// Ctrl+Shift+V) instead of typing them key by key. Pasting is not
    /// limited by `keystroke_max_chars`, is much faster, and lets a shell's
    /// bracketed paste hold multi-line text until Enter is pressed instead of
    /// running each line as it is typed. Omitted when off.
    #[serde(skip_serializing_if = "TerminalPaste::is_off")]
    pub terminal_paste: TerminalPaste,
    /// Permit terminal paste to replace and later clear clipboard selections
    /// whose complete contents WayExpand cannot snapshot and restore. This
    /// may discard rich clipboard data; sensitive metadata and incomplete
    /// MIME advertisements are always refused.
    #[serde(default, skip_serializing_if = "is_false")]
    pub terminal_paste_allow_clipboard_loss: bool,
    /// Allow terminal replacements containing line breaks or tabs to be sent
    /// as synthetic key presses when clipboard paste is unavailable or off.
    /// This can execute shell lines or trigger completion; disabled by default.
    #[serde(default, skip_serializing_if = "is_false")]
    pub terminal_paste_allow_multiline_typing: bool,
    /// Which selection terminal paste uses. `clipboard` (the default) puts
    /// the replacement on the clipboard and presses Ctrl+Shift+V. `primary`
    /// uses the primary selection and Shift+Insert, for terminals that paste
    /// the primary selection with that key (xterm, urxvt, foot); the
    /// clipboard is then never touched. Applies only to `terminal_apps`;
    /// other apps always use the clipboard. Omitted when `clipboard`.
    #[serde(default, skip_serializing_if = "PasteSelection::is_clipboard")]
    pub terminal_paste_selection: PasteSelection,
    /// Show a desktop notification when the typing route refuses a snippet
    /// it cannot type here (too long, a character the layout lacks, a cursor
    /// move it cannot make). The notification names only the reason, never
    /// the trigger or text, and offers to copy the snippet; nothing is put on
    /// the clipboard unless that button is pressed. On by default; omitted
    /// when on.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub refusal_notifications: bool,
    /// Let the IBus engine expand in terminal fields, which report no
    /// surrounding text. A possible trigger is held as preedit (shown at the
    /// cursor but not yet sent to the terminal) and then committed either as
    /// the replacement or unchanged, so nothing is ever deleted. Experimental
    /// and off by default: held characters are drawn even at a password
    /// prompt that does not echo. Replacements with line breaks or tabs also
    /// need `terminal_paste_allow_multiline_typing`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ibus_terminal_preedit: bool,
    /// Use IBus preedit for literal triggers in normal, non-sensitive fields,
    /// so a client with stale surrounding text cannot leave a trigger stuck.
    /// Possible triggers remain preedit until completed or disproved; no
    /// client text is deleted. Off by default.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ibus_preedit_without_surrounding: bool,
    /// Snippet groups that are switched off: their snippets keep their own
    /// `enabled` state but do not expand. Omitted when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disabled_groups: Vec<String>,
}

/// The selection terminal paste puts a replacement on, and with it the
/// paste key: the clipboard with Ctrl+Shift+V, or the primary selection
/// with Shift+Insert.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PasteSelection {
    #[default]
    Clipboard,
    Primary,
}

impl PasteSelection {
    fn is_clipboard(&self) -> bool {
        *self == Self::Clipboard
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clipboard => "clipboard",
            Self::Primary => "primary",
        }
    }
}

/// When replacements in terminal apps are pasted rather than typed.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum TerminalPaste {
    /// Always type replacements key by key.
    #[default]
    Off,
    /// Paste replacements that contain a line break, or that are longer than
    /// `keystroke_max_chars`; type the rest.
    Multiline,
    /// Paste every replacement.
    Always,
}

impl TerminalPaste {
    fn is_off(&self) -> bool {
        *self == Self::Off
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Multiline => "multiline",
            Self::Always => "always",
        }
    }

    /// Whether `text` should be pasted under this mode. `typed_limit` is the
    /// longest replacement the paced keystroke route will type.
    pub fn pastes(self, text: &str, typed_limit: usize) -> bool {
        match self {
            Self::Off => false,
            Self::Always => !text.is_empty(),
            Self::Multiline => text.contains(['\n', '\r']) || text.chars().count() > typed_limit,
        }
    }
}

/// Upper bound on `settings.terminal_apps` entries.
pub const MAX_TERMINAL_APPS: usize = 64;
/// Upper bound on applications assigned to the explicit evdev fallback.
pub const MAX_RAW_CAPTURE_APPS: usize = 64;

/// About 100 ms of paced typing at the measured libei keysym fallback rate.
pub const DEFAULT_KEYSTROKE_MAX_CHARS: usize = 8;
/// About a minute of paced typing.
pub const MAX_KEYSTROKE_MAX_CHARS: usize = 5_000;

fn default_keystroke_max_chars() -> usize {
    DEFAULT_KEYSTROKE_MAX_CHARS
}

fn is_default_keystroke_max_chars(value: &usize) -> bool {
    *value == DEFAULT_KEYSTROKE_MAX_CHARS
}

/// Covers multi-paragraph templates and configuration snippets.
pub const DEFAULT_IBUS_COMMIT_MAX_CHARS: usize = 4_096;
pub const MAX_IBUS_COMMIT_MAX_CHARS: usize = 65_536;

fn default_ibus_commit_max_chars() -> usize {
    DEFAULT_IBUS_COMMIT_MAX_CHARS
}

fn is_default_ibus_commit_max_chars(value: &usize) -> bool {
    *value == DEFAULT_IBUS_COMMIT_MAX_CHARS
}

/// Explicit consent for automatic replacement on non-atomic routes, including
/// routes that verify surrounding text but emit deletion and insertion as
/// separate operations.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum CompatibilityMode {
    /// Non-atomic routes never replace: typed triggers remain for manual use.
    #[default]
    Off,
    /// Permit non-atomic replacement only while a window tracker confirms,
    /// right before output, that the trigger's window still has focus.
    TrackedFocus,
    /// Also erase when no tracker can confirm focus. A detected focus change
    /// is still refused.
    UntrackedFocus,
}

impl CompatibilityMode {
    fn is_off(&self) -> bool {
        *self == Self::Off
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::TrackedFocus => "tracked-focus",
            Self::UntrackedFocus => "untracked-focus",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ClipboardMode {
    #[default]
    Prefetch,
    Fresh,
    Disabled,
}

impl ClipboardMode {
    fn is_prefetch(&self) -> bool {
        *self == Self::Prefetch
    }
}

fn default_usage_stats() -> bool {
    true
}

fn deserialize_undo_chord<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    Ok((value != "off").then_some(value))
}

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn default_libei_persistence() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum MatchMode {
    #[default]
    Immediate,
    WordBoundary,
    /// `trigger` is a regular expression matched against the end of what
    /// was typed; its named groups are available as `{{capture:NAME}}`.
    /// Fires as soon as it matches, when no literal trigger completes on
    /// the same keystroke.
    Regex,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum FontScale {
    Small,
    #[default]
    Normal,
    Large,
    ExtraLarge,
    Huge,
}

impl FontScale {
    pub fn multiplier(&self) -> f32 {
        match self {
            FontScale::Small => 0.8,
            FontScale::Normal => 1.0,
            FontScale::Large => 1.2,
            FontScale::ExtraLarge => 1.5,
            FontScale::Huge => 2.0,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_buffer_chars: 128,
            undo_chord: None,
            font_scale: FontScale::Normal,
            libei_token_persistence: true,
            fcitx5_direct_commit: false,
            template_env: Vec::new(),
            allow_clipboard: false,
            clipboard_mode: ClipboardMode::Prefetch,
            usage_stats: true,
            compatibility_mode: CompatibilityMode::Off,
            keystroke_max_chars: DEFAULT_KEYSTROKE_MAX_CHARS,
            ibus_commit_max_chars: DEFAULT_IBUS_COMMIT_MAX_CHARS,
            terminal_apps: Vec::new(),
            raw_capture_apps: Vec::new(),
            raw_capture_fallback_enabled: false,
            terminal_paste: TerminalPaste::Off,
            terminal_paste_allow_clipboard_loss: false,
            terminal_paste_allow_multiline_typing: false,
            terminal_paste_selection: PasteSelection::Clipboard,
            refusal_notifications: true,
            ibus_terminal_preedit: false,
            ibus_preedit_without_surrounding: false,
            disabled_groups: Vec::new(),
        }
    }
}

impl Settings {
    /// Check if settings match defaults (no custom configuration)
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

/// The explicitly selected source and matching strength of an app filter.
/// The serialized configuration remains a string for compatibility with the
/// existing TOML shape, but is parsed before matching so backends cannot
/// accidentally reinterpret a filter as a different kind of selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppFilter {
    AppIdExact(String),
    AppIdGlob(String),
    ProcessExecutableExact(String),
    ProcessNameExact(String),
    TitleContains(String),
}

/// Reserved internal namespace used when a trusted compositor reports an
/// executable path but no desktop application ID. Configurations select this
/// identity only with `process_executable_exact:`; ordinary app-ID filters
/// cannot match it.
pub const PROCESS_EXECUTABLE_APP_ID_PREFIX: &str = "process-executable:";
/// Reserved identity used only when the user explicitly opted into a Linux
/// process-name scope. The kernel comm field can be changed by the process.
pub const PROCESS_NAME_APP_ID_PREFIX: &str = "process-name:";

/// Whether `app_id` uses one of the reserved process-identity namespaces,
/// ignoring ASCII case. Window trackers must discard client-supplied app IDs
/// for which this is true: only a tracker's own verified process lookup may
/// produce these identities, or a client could name itself
/// `process-executable:/usr/bin/konsole` and satisfy an exact executable
/// filter.
pub fn is_reserved_process_app_id(app_id: &str) -> bool {
    [PROCESS_EXECUTABLE_APP_ID_PREFIX, PROCESS_NAME_APP_ID_PREFIX]
        .iter()
        .any(|prefix| {
            app_id
                .get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        })
}

impl AppFilter {
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        if raw.is_empty() || raw.contains('\0') {
            return None;
        }
        let (operator, value) = raw.split_once(':').unwrap_or(("app_id_exact", raw));
        let value = value.trim();
        if value.is_empty() || value.contains('\0') {
            return None;
        }
        if operator == "process_executable_exact" {
            let path = std::path::Path::new(value);
            if value.chars().count() > crate::limits::MAX_PROCESS_EXECUTABLE_PATH_CHARS
                || value.chars().any(char::is_control)
                || !path.is_absolute()
                || path.components().any(|component| {
                    matches!(
                        component,
                        std::path::Component::CurDir | std::path::Component::ParentDir
                    )
                })
                || value
                    .split('/')
                    .skip(1)
                    .any(|component| component.is_empty() || matches!(component, "." | ".."))
                || path.file_name().is_none()
            {
                return None;
            }
            return Some(Self::ProcessExecutableExact(value.to_owned()));
        }
        if operator == "process_name_exact" {
            if value.len() > crate::limits::MAX_PROCESS_NAME_BYTES
                || !value.is_ascii()
                || !value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
            {
                return None;
            }
            return Some(Self::ProcessNameExact(value.to_ascii_lowercase()));
        }
        let value = value.to_lowercase();
        match operator {
            "app_id_exact"
                if !value.starts_with(PROCESS_EXECUTABLE_APP_ID_PREFIX)
                    && !value.starts_with(PROCESS_NAME_APP_ID_PREFIX) =>
            {
                Some(Self::AppIdExact(value))
            }
            "app_id_glob" => Some(Self::AppIdGlob(value)),
            "title_contains" => Some(Self::TitleContains(value)),
            _ => None,
        }
    }

    pub fn is_weak(&self) -> bool {
        !matches!(self, Self::AppIdExact(_) | Self::ProcessExecutableExact(_))
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ExpansionConfig {
    /// Stable identity independent of the editable trigger. Older writable
    /// configs are migrated atomically on first load; read-only loads derive a
    /// deterministic compatibility UUID from source identity and trigger.
    #[serde(default = "new_expansion_id")]
    pub id: String,
    pub trigger: String,
    /// Additional triggers for the same replacement, e.g. `:addr` with
    /// aliases `:address` and `:office`. Each alias follows the trigger's
    /// rules and match mode.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    pub replacement: String,
    /// Formatted version of `replacement`, as HTML. Where WayExpand can
    /// paste (a compositor with `ext-data-control-v1`, through the daemon's
    /// output route), an application that is not a terminal receives this
    /// through the clipboard and Ctrl+V, with `replacement` offered beside it
    /// as plain text; everywhere else `replacement` is typed. Both must be
    /// static text: no templates, commands, forms or case propagation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    /// How this entry is delivered. `generate_only` entries are available to
    /// `wayexpand new` for reviewed file/stdout generation, but are never
    /// considered by the passive keyboard matcher.
    #[serde(default, skip_serializing_if = "ExpansionDelivery::is_default")]
    pub delivery: ExpansionDelivery,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub category: String,
    /// Snippet group, switched on and off as a whole with
    /// `settings.disabled_groups` (`wayexpand group`). Empty means no group:
    /// always on.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
    /// App filters. Bare values are exact normalized desktop app IDs.
    /// Explicit operators are `app_id_exact:...`, `app_id_glob:...`, and
    /// `title_contains:...`; only the first is a security-strength match.
    /// Empty means unrestricted. If window tracking is unavailable, a
    /// non-empty filter fails closed rather than firing everywhere.
    #[serde(default)]
    pub app_filter: Vec<String>,
    #[serde(default)]
    pub match_mode: MatchMode,
    #[serde(default)]
    pub command: Option<CommandConfig>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// When the typed trigger is all-uppercase or capitalized, apply the
    /// same casing to the replacement before inserting it (e.g. typing
    /// `SIG` instead of `sig` yields an uppercased replacement). Mixed-case
    /// triggers are left unchanged because they do not communicate a reliable
    /// recasing rule. Off by default so existing configs keep behaving exactly
    /// as before.
    #[serde(default)]
    pub propagate_case: bool,
    /// File name `wayexpand new` writes this snippet to, relative to the
    /// current directory (for example `Dockerfile` or
    /// `.github/workflows/ci.yml`). Snippets with it are listed as file
    /// templates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_file: Option<String>,
}

/// Delivery route for an expansion entry.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExpansionDelivery {
    /// Insert the rendered text when the trigger is typed.
    #[default]
    Insert,
    /// Generate the rendered text only through an explicit CLI workflow.
    GenerateOnly,
}

impl ExpansionDelivery {
    fn is_default(delivery: &Self) -> bool {
        *delivery == Self::Insert
    }
}

/// Replacement of the tutorial snippet the first-run guide creates.
pub const ONBOARDING_TUTORIAL_REPLACEMENT: &str = "WayExpand is working!";
/// Trigger and replacement of the greeting a new library starts with.
pub const SHIPPED_GREETING_TRIGGER: &str = ";;hello";
pub const SHIPPED_GREETING_REPLACEMENT: &str = "Hello from Wayland!";

impl ExpansionConfig {
    /// Whether `trigger` is a regular expression rather than literal text.
    pub fn is_regex(&self) -> bool {
        self.match_mode == MatchMode::Regex
    }

    /// Whether this entry is enabled for passive keyboard matching.
    pub fn is_keyboard_matchable(&self) -> bool {
        self.enabled && self.delivery == ExpansionDelivery::Insert
    }

    /// Whether a first-run or setup test may type this snippet's trigger on
    /// its own: an enabled, global, static, plain-text snippet that expands
    /// the moment its trigger is typed (the tests tell the user to type the
    /// trigger once, with nothing after it), and one of the two known
    /// harmless snippets. Arbitrary user snippets are never repurposed: their
    /// text may be private or surprising. The CLI's setup and
    /// argument-free desktop test and the GUI's first-run check all use this.
    pub fn is_onboarding_candidate(&self) -> bool {
        self.is_onboarding_tutorial() || self.is_shipped_greeting()
    }

    /// The tutorial snippet the first-run guide creates.
    pub fn is_onboarding_tutorial(&self) -> bool {
        self.is_onboarding_safe()
            && self.replacement == ONBOARDING_TUTORIAL_REPLACEMENT
            && self.tags.iter().any(|tag| tag == "tutorial")
    }

    /// The greeting every new library starts with, under its trigger or an
    /// alias.
    pub fn is_shipped_greeting(&self) -> bool {
        self.is_onboarding_safe()
            && self.answers_to(SHIPPED_GREETING_TRIGGER)
            && self.replacement == SHIPPED_GREETING_REPLACEMENT
    }

    fn is_onboarding_safe(&self) -> bool {
        self.is_keyboard_matchable()
            && self.match_mode == MatchMode::Immediate
            && self.app_filter.is_empty()
            && self.command.is_none()
            && self.html.is_none()
            && !self.replacement.contains("{{")
    }

    /// Whether `trigger` is this snippet's trigger or one of its aliases,
    /// exactly as configured (no case or normalization variants).
    pub fn answers_to(&self, trigger: &str) -> bool {
        self.trigger == trigger || self.aliases.iter().any(|alias| alias == trigger)
    }

    /// Generate an RFC 4122 version-4 UUID for a new snippet.
    pub fn new_id() -> String {
        new_expansion_id()
    }

    /// The trigger strings this expansion actually inserts into the
    /// matcher's trie: just `trigger`, or (when `propagate_case` is
    /// enabled) `trigger` plus its uppercase and capitalized forms -- see
    /// `ExpansionEngine::new`, which builds the matcher from exactly this
    /// per expansion. `validate()` checks collisions across these effective
    /// triggers rather than the literal `trigger` field: two expansions
    /// whose configured triggers never collide as written can still
    /// collide once case variants are generated (`:sig` with
    /// `propagate_case` generates `:SIG`, which would otherwise silently
    /// shadow an unrelated, literally-configured `:SIG` expansion in the
    /// matcher with no validation error at all).
    /// Return the literal trigger plus the case variants generated when case
    /// propagation is enabled. Useful to avoid merge-time collisions using
    /// the same semantics as runtime matching and configuration validation.
    pub fn effective_triggers(&self) -> Vec<String> {
        // Insertion-ordered set: `variants` keeps the order callers rely on,
        // `seen` makes each duplicate check O(1) instead of a linear scan
        // over up to (aliases x case x normalization) variants.
        let mut variants = Vec::with_capacity(1 + self.aliases.len());
        let mut seen = std::collections::HashSet::with_capacity(1 + self.aliases.len());
        let mut push = |variants: &mut Vec<String>, candidate: String| {
            if seen.insert(candidate.clone()) {
                variants.push(candidate);
            }
        };
        for trigger in std::iter::once(&self.trigger).chain(&self.aliases) {
            push(&mut variants, trigger.clone());
        }
        if self.propagate_case {
            for index in 0..variants.len() {
                let uppercase = variants[index].to_uppercase();
                let capitalized = capitalize_first_letter(&variants[index]);
                push(&mut variants, uppercase);
                push(&mut variants, capitalized);
            }
        }
        // Canonically equivalent spellings must match too: a trigger saved
        // decomposed (`e` + U+0301, common in files from macOS) would
        // otherwise never fire for precomposed keyboard input, and vice
        // versa. Matching still consumes exactly the scalars that were
        // typed, so deletion counts stay correct.
        use unicode_normalization::UnicodeNormalization;
        for index in 0..variants.len() {
            let composed = variants[index].nfc().collect::<String>();
            let decomposed = variants[index].nfd().collect::<String>();
            push(&mut variants, composed);
            push(&mut variants, decomposed);
        }
        variants
    }
}

/// Capitalizes the first alphabetic character of `text`, leaving everything
/// else (including any non-alphabetic prefix, e.g. a `:` trigger sigil)
/// unchanged. Shared by `ExpansionConfig::effective_triggers` (to generate
/// the capitalized trigger variant) and the engine's replacement recasing
/// for `propagate_case` (to capitalize the *output* text the same way).
pub(crate) fn capitalize_first_letter(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut capitalized = false;
    for character in text.chars() {
        if !capitalized && character.is_alphabetic() {
            result.extend(character.to_uppercase());
            capitalized = true;
        } else {
            result.push(character);
        }
    }
    result
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CommandConfig {
    /// Named policy-controlled action executed by the optional Action Broker.
    /// This is mutually exclusive with `program`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default)]
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_command_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub cache_ms: u64,
    /// Environment policy for the child process. Minimal is the secure
    /// default; inherit must be explicitly requested for desktop commands.
    #[serde(default, skip_serializing_if = "CommandEnvironment::is_minimal")]
    pub environment: CommandEnvironment,
    /// Additional variables copied from the daemon environment in minimal
    /// mode. Values are never stored in the configuration file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pass_env: Vec<String>,
}

/// Validate the invariants shared by expansion and hotkey commands.
///
/// Context-specific checks, such as organization policy for executable paths,
/// remain at the owning configuration layer. Keeping the command shape and
/// resource limits here prevents the two command consumers from drifting.
pub fn validate_command_config(command: &CommandConfig) -> Result<(), &'static str> {
    let has_action = command.action.is_some();
    let has_program = !command.program.trim().is_empty();
    if has_action == has_program {
        return Err("command must specify exactly one of action or program");
    }
    if let Some(action) = &command.action {
        if action.trim().is_empty()
            || action.chars().count() > MAX_COMMAND_PROGRAM_CHARS
            || action.contains('\0')
        {
            return Err("action ID is empty, too long, or contains NUL");
        }
    }
    if command.program.chars().count() > MAX_COMMAND_PROGRAM_CHARS || command.program.contains('\0')
    {
        return Err("program is too long or contains NUL");
    }
    if command.args.len() > MAX_COMMAND_ARGS {
        return Err("too many arguments");
    }
    let mut argument_chars = 0usize;
    for argument in &command.args {
        if argument.chars().count() > MAX_COMMAND_ARG_CHARS || argument.contains('\0') {
            return Err("argument is too long or contains NUL");
        }
        argument_chars = argument_chars.saturating_add(argument.chars().count());
        if argument_chars > MAX_COMMAND_ARG_DATA_CHARS {
            return Err("argument data is too large");
        }
    }
    if !(1..=MAX_COMMAND_TIMEOUT_MS).contains(&command.timeout_ms) {
        return Err("timeout must be between 1 and 5000 milliseconds");
    }
    if command.cache_ms > MAX_COMMAND_CACHE_MS {
        return Err("cache must be between 0 and 60000 milliseconds");
    }
    if command.pass_env.len() > MAX_COMMAND_ENV_VARS
        || command.pass_env.iter().any(|name| {
            name.is_empty()
                || name.chars().count() > MAX_COMMAND_ENV_NAME_CHARS
                || name.contains('=')
                || name.contains('\0')
        })
    {
        return Err("pass_env contains an invalid or excessive environment name");
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CommandEnvironment {
    #[default]
    Minimal,
    Inherit,
}

impl CommandEnvironment {
    fn is_minimal(&self) -> bool {
        matches!(self, Self::Minimal)
    }
}

fn default_command_timeout_ms() -> u64 {
    500
}

fn default_enabled() -> bool {
    true
}

/// Every enabled expansion's effective triggers as `(expansion index,
/// trigger)`, sorted by trigger and known to be collision-free. Validation
/// computes this anyway, so engine construction reuses it for the matcher.
pub(crate) type EffectiveTriggers = Vec<(usize, String)>;

/// Immutable configuration snapshot plus the derived data validated from it.
/// Runtime consumers should use this object rather than parsing triggers,
/// filters, templates, IDs, or hotkeys independently.
#[derive(Clone)]
pub struct ValidatedConfig {
    pub(crate) config: Arc<Config>,
    /// Shared immutable identifiers and command data retained by match plans
    /// and output transactions. These Arcs are created with the validated
    /// generation and let in-flight work outlive a configuration reload.
    pub(crate) compiled_expansions: Vec<CompiledExpansionMetadata>,
    pub(crate) resolved_policy: OrganizationPolicy,
    pub(crate) normalized_ids: Vec<String>,
    pub(crate) effective_triggers: EffectiveTriggers,
    /// Immutable compiled trie shared by all engine instances using this
    /// validated generation. Per-engine typing buffers remain independent.
    pub(crate) matcher: Arc<Matcher>,
    /// Immutable clipboard-prefix matchers are also generation-derived, so
    /// contexts can share them instead of rebuilding duplicate tries.
    pub(crate) clipboard_triggers: Option<Arc<crate::engine::cache::ClipboardTriggers>>,
    pub(crate) app_filters: Vec<Vec<AppFilter>>,
    /// Parsed once during validation and reused by matching and diagnostics.
    pub(crate) form_fields: Vec<Option<Arc<Vec<crate::FormField>>>>,
    /// Variable names parsed once for each configured expansion.
    pub(crate) template_variables: Vec<Vec<String>>,
    /// Each replacement compiled once during validation and rendered from
    /// here; `None` for command-backed expansions, whose replacement is not
    /// a template.
    pub(crate) compiled_templates: Vec<Option<Arc<crate::CompiledTemplate>>>,
    pub(crate) snippets: Arc<crate::SnippetLibrary>,
    pub(crate) undo_chord: Option<KeyChord>,
    pub(crate) hotkeys: HashMap<KeyChord, usize>,
    /// Compiled regex triggers; `None` when the configuration has none.
    pub(crate) regex_triggers: Option<Arc<crate::regex_trigger::RegexTriggers>>,
}

#[derive(Clone)]
pub(crate) struct CompiledExpansionMetadata {
    pub(crate) id: Arc<str>,
    pub(crate) trigger: Arc<str>,
    pub(crate) replacement: Arc<str>,
    pub(crate) command: Option<Arc<CommandConfig>>,
    pub(crate) template_dependencies: crate::TemplateDependencyMetadata,
    /// The snippet's formatted version, shared with every result it yields.
    pub(crate) html: Option<Arc<zeroize::Zeroizing<String>>>,
}

pub(crate) struct ValidatedMetadata {
    pub(crate) effective_triggers: EffectiveTriggers,
    pub(crate) app_filters: Vec<Vec<AppFilter>>,
    pub(crate) form_fields: Vec<Option<Arc<Vec<crate::FormField>>>>,
    pub(crate) template_variables: Vec<Vec<String>>,
    pub(crate) compiled_templates: Vec<Option<Arc<crate::CompiledTemplate>>>,
    pub(crate) snippets: Arc<crate::SnippetLibrary>,
    pub(crate) template_dependencies: Vec<crate::TemplateDependencyMetadata>,
    pub(crate) undo_chord: Option<KeyChord>,
    pub(crate) hotkeys: HashMap<KeyChord, usize>,
    pub(crate) regex_triggers: Option<crate::regex_trigger::RegexTriggers>,
}

impl ValidatedConfig {
    /// The exact immutable source configuration this snapshot validates.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The administrator and user policy values resolved for runtime use.
    pub fn resolved_policy(&self) -> &OrganizationPolicy {
        &self.resolved_policy
    }

    /// Lowercase stable identifiers in expansion order.
    pub fn normalized_ids(&self) -> &[String] {
        &self.normalized_ids
    }

    /// Precomputed privacy classification for an expansion in this snapshot.
    pub fn clipboard_content_class(
        &self,
        expansion_index: usize,
    ) -> Option<crate::ClipboardContentClass> {
        self.compiled_expansions
            .get(expansion_index)
            .map(|metadata| metadata.template_dependencies.clipboard_class)
    }

    /// Static capabilities and snippet dependencies resolved for one
    /// expansion in this immutable configuration generation.
    pub fn template_dependencies(
        &self,
        expansion_index: usize,
    ) -> Option<&crate::TemplateDependencyMetadata> {
        self.compiled_expansions
            .get(expansion_index)
            .map(|metadata| &metadata.template_dependencies)
    }
}

impl Config {
    /// The snippet a first-run or setup test may type: the tutorial if
    /// present, otherwise the shipped greeting. See
    /// [`ExpansionConfig::is_onboarding_candidate`]. The test types the
    /// snippet's `trigger` once, so only a candidate the real engine expands
    /// alone on its last character ([`crate::OnboardingTriggerResult::Ready`])
    /// is chosen; that also leaves out snippets in a disabled group.
    pub fn onboarding_test_expansion(&self) -> Option<&ExpansionConfig> {
        let candidates = || {
            self.expansion
                .iter()
                .filter(|expansion| self.expansion_is_active(expansion))
        };
        let tutorials = candidates().filter(|expansion| expansion.is_onboarding_tutorial());
        let greetings = candidates().filter(|expansion| expansion.is_shipped_greeting());
        let mut ordered = tutorials.chain(greetings).peekable();
        ordered.peek()?;
        let mut matcher = crate::OnboardingMatcher::new(self)?;
        ordered.find(|expansion| {
            matcher.verify(&expansion.trigger) == crate::OnboardingTriggerResult::Ready
        })
    }

    /// Type `trigger` once into the real engine over this configuration and
    /// report whether exactly its own snippet expands. See
    /// [`crate::OnboardingMatcher`]; build one directly to check several
    /// triggers against one engine.
    pub fn verify_onboarding_trigger(&self, trigger: &str) -> crate::OnboardingTriggerResult {
        crate::OnboardingMatcher::new(self).map_or(
            crate::OnboardingTriggerResult::Unavailable,
            |mut matcher| matcher.verify(trigger),
        )
    }

    /// Validate and merge the primary configuration with every portable layer
    /// file next to it, so malformed files and cross-file collisions cannot be
    /// synchronized or reported valid unnoticed.
    pub fn validate_library_files(path: impl AsRef<Path>) -> Result<(), crate::FleetError> {
        let path = path.as_ref();
        let base = Self::load_read_only(path)
            .map_err(crate::FleetError::Config)?
            .config;
        let directory = path.parent().unwrap_or_else(|| Path::new("."));
        crate::FleetConfig::validate_library(base, directory)
    }

    /// Validate each `snippets.d/*.toml` layer next to the configuration at
    /// `path`. Layers are loaded like the fleet loader does: symlinks are
    /// followed, and `Config::load` rejects non-regular or unsafe targets.
    pub fn validate_layer_files(path: impl AsRef<Path>) -> Result<(), ConfigError> {
        let Some(directory) = path.as_ref().parent() else {
            return Ok(());
        };
        for file in Self::layer_files(directory)? {
            Self::load_read_only(file)?;
        }
        Ok(())
    }

    /// The sorted `snippets.d/*.toml` entries next to a configuration.
    pub fn layer_files(directory: &Path) -> Result<Vec<std::path::PathBuf>, ConfigError> {
        let snippets = directory.join("snippets.d");
        let entries = match fs::read_dir(&snippets) {
            Ok(entries) => entries,
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => {
                return Err(ConfigError::Read {
                    path: snippets.display().to_string(),
                    source,
                })
            }
        };
        let mut files = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| ConfigError::Read {
                path: snippets.display().to_string(),
                source,
            })?;
            let file = entry.path();
            if file
                .extension()
                .is_some_and(|extension| extension == "toml")
            {
                files.push(file);
            }
        }
        files.sort();
        Ok(files)
    }

    /// Whether snippets in `group` may expand: the empty group always may,
    /// a named one unless `settings.disabled_groups` lists it.
    pub fn group_enabled(&self, group: &str) -> bool {
        group.is_empty()
            || !self
                .settings
                .disabled_groups
                .iter()
                .any(|name| name == group)
    }

    /// Whether the passive matcher considers `expansion`: enabled, inserted
    /// rather than generate-only, and in a group that is switched on.
    pub fn expansion_is_active(&self, expansion: &ExpansionConfig) -> bool {
        expansion.is_keyboard_matchable() && self.group_enabled(&expansion.group)
    }

    /// Named groups in first-use order, with their snippet count.
    pub fn groups(&self) -> Vec<(String, usize)> {
        let mut groups: Vec<(String, usize)> = Vec::new();
        for expansion in &self.expansion {
            if expansion.group.is_empty() {
                continue;
            }
            match groups.iter_mut().find(|(name, _)| *name == expansion.group) {
                Some((_, count)) => *count += 1,
                None => groups.push((expansion.group.clone(), 1)),
            }
        }
        groups
    }

    /// Static snippet replacements by trigger and alias, for
    /// `{{snippet:TRIGGER}}`. Command-backed and disabled snippets, and
    /// snippets in a switched-off group, are not includable. Each snippet's
    /// replacement is stored once and shared by its trigger and every alias.
    pub fn includable_snippets(&self) -> std::sync::Arc<crate::SnippetLibrary> {
        let mut snippets = HashMap::new();
        for expansion in self.expansion.iter().filter(|expansion| {
            // Form snippets are not includable: their fields could
            // only be filled by the form of the snippet that owns them.
            // A regex trigger has no literal name to include it by, and
            // its captures exist only when it matched.
            self.expansion_is_active(expansion)
                && !expansion.is_regex()
                && expansion.command.is_none()
                && crate::form_fields(&expansion.replacement).is_ok_and(|fields| fields.is_empty())
        }) {
            let replacement: std::sync::Arc<str> = expansion.replacement.as_str().into();
            for trigger in std::iter::once(&expansion.trigger).chain(&expansion.aliases) {
                snippets.insert(trigger.clone(), std::sync::Arc::clone(&replacement));
            }
        }
        std::sync::Arc::new(snippets)
    }

    /// Build generation-stable static template dependency metadata without
    /// constructing a matcher. This is useful to secondary consumers such as
    /// the picker that need the same analysis but do not run expansion.
    pub fn template_dependency_metadata(&self) -> Vec<crate::TemplateDependencyMetadata> {
        let snippets = self.includable_snippets();
        let mut index = crate::clipboard_policy::TemplateDependencyIndex::new(&snippets);
        self.expansion
            .iter()
            .map(|expansion| index.analyze(&expansion.replacement, expansion.command.is_some()))
            .collect()
    }

    /// The context snippets render with: built-ins, allowlisted environment
    /// variables, includable snippets, and the clipboard reader when the user
    /// enabled `{{clipboard}}`. Organization policy (safe mode) can disable
    /// the environment and clipboard variables.
    pub fn template_context(&self, clipboard: Option<ClipboardReader>) -> TemplateContext {
        self.template_context_with_snippets(clipboard, self.includable_snippets())
    }

    /// [`Config::template_context`] with an already-built snippet library, so
    /// engine construction builds the library once for validation and use.
    pub(crate) fn template_context_with_snippets(
        &self,
        clipboard: Option<ClipboardReader>,
        snippets: std::sync::Arc<crate::SnippetLibrary>,
    ) -> TemplateContext {
        let enforcement = self.organization.effective_enforcement_policy();
        let env = if enforcement.disable_template_env {
            std::collections::BTreeMap::new()
        } else {
            self.settings
                .template_env
                .iter()
                .map(|name| (name.clone(), std::env::var(name).unwrap_or_default()))
                .collect()
        };
        TemplateContext {
            env: std::sync::Arc::new(env),
            snippets,
            clipboard: clipboard.filter(|_| {
                self.settings.allow_clipboard
                    && self.settings.clipboard_mode != ClipboardMode::Disabled
                    && !enforcement.disable_clipboard
            }),
            ..TemplateContext::system()
        }
    }

    /// The context used to validate templates: the same variables are
    /// allowed as at runtime, but nothing is read.
    fn validation_template_context(
        &self,
        snippets: std::sync::Arc<crate::SnippetLibrary>,
    ) -> TemplateContext {
        TemplateContext {
            env: std::sync::Arc::new(
                self.settings
                    .template_env
                    .iter()
                    .map(|name| (name.clone(), String::new()))
                    .collect(),
            ),
            snippets,
            clipboard: (self.settings.allow_clipboard
                && self.settings.clipboard_mode != ClipboardMode::Disabled)
                .then(|| ClipboardReader(std::sync::Arc::new(|| Some(String::new())))),
            validating: true,
            // Render at the current time, as expansion does. At the epoch, a
            // backward date offset such as `{{date-1d}}` would underflow and
            // be rejected even though it always renders at runtime.
            unix_timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs()),
            ..TemplateContext::default()
        }
    }

    /// Create the empty per-user configuration when it does not exist, then
    /// load it through the same secure path used for existing files.
    ///
    /// This is intentionally an explicit onboarding operation. Read-only
    /// commands such as `validate` and `doctor` continue to report a missing
    /// configuration instead of mutating the user's filesystem.
    pub fn ensure_user_config(path: impl AsRef<Path>) -> Result<LoadedConfig, ConfigError> {
        let path = path.as_ref();
        match Self::load_versioned(path) {
            Ok(loaded) => Ok(loaded),
            Err(ConfigError::Read { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                if let Some(parent) = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                {
                    let parent_exists = parent.exists();
                    // Every directory created here (including a missing
                    // ~/.config) is private. With the umask alone, Ubuntu's
                    // default 0002 would create group-writable ancestors that
                    // the loader then rejects as insecure.
                    std::fs::DirBuilder::new()
                        .recursive(true)
                        .mode(0o700)
                        .create(parent)
                        .map_err(|source| ConfigError::Read {
                            path: parent.display().to_string(),
                            source,
                        })?;
                    if !parent_exists {
                        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(
                            |source| ConfigError::Read {
                                path: parent.display().to_string(),
                                source,
                            },
                        )?;
                    }
                }
                let resolved = resolve_config_target(path)?;
                validate_parent_directories(&resolved)?;
                {
                    // Another GUI process may have initialized the library
                    // after our first read. Recheck while holding the same
                    // lock as ordinary config writers so we never replace
                    // that process's first edit with an empty default.
                    let _lock = ConfigWriteLock::acquire(&resolved)?;
                    Self::create_user_config_if_missing_locked(&resolved)?;
                }
                Self::load_versioned(&resolved)
            }
            Err(error) => Err(error),
        }
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::load_versioned(path).map(|loaded| loaded.config)
    }

    /// Ensure a per-user config exists while the caller holds its write lock.
    fn create_user_config_if_missing_locked(path: &Path) -> Result<(), ConfigError> {
        match Self::load_versioned_once(path) {
            Ok(_) => Ok(()),
            Err(ConfigError::Read { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                let config = Self {
                    expansion: Vec::new(),
                    hotkey: Vec::new(),
                    settings: Settings::default(),
                    organization: OrganizationPolicy::default(),
                };
                let serialized = toml::to_string_pretty(&config)?;
                Self::save_atomic_serialized(path, serialized.as_bytes())
            }
            Err(error) => Err(error),
        }
    }

    /// Load and validate a configuration with the same secure read as
    /// [`Self::load_versioned`], but never write to it. Legacy snippet IDs
    /// are assigned in memory only, so the file keeps its exact bytes,
    /// comments and formatting, and no write lock is created beside it.
    ///
    /// Use this for files that are inspected rather than adopted as the
    /// active library: backups, profiles, diff inputs, synced content under
    /// review, and every validation-only command.
    pub fn load_read_only(path: impl AsRef<Path>) -> Result<LoadedConfig, ConfigError> {
        let path = path.as_ref();
        let canonical_path = fs::canonicalize(path).map_err(|source| ConfigError::Read {
            path: path.display().to_string(),
            source,
        })?;
        let mut loaded = Self::load_versioned_once(&canonical_path)?;
        if assign_read_only_legacy_ids(&mut loaded.config, &loaded.source, &canonical_path) {
            loaded.config.validate()?;
        }
        Ok(loaded)
    }

    /// Load, validate, and retain the exact source document from one secure
    /// descriptor read. Legacy snippet IDs are migrated atomically before
    /// returning. The migration is serialized and rechecks the file under the
    /// write lock, so concurrent readers converge on one ID set. Editors
    /// should keep the revision and use it for conditional saves rather than
    /// re-reading the file independently.
    ///
    /// A legacy file this process cannot write (for example a root-managed
    /// configuration read by a service user) is still loaded with deterministic
    /// in-memory IDs scoped to its canonical path and trigger until an
    /// administrator saves the file.
    pub fn load_versioned(path: impl AsRef<Path>) -> Result<LoadedConfig, ConfigError> {
        let path = path.as_ref();
        let loaded = Self::load_versioned_once(path)?;
        if !source_has_legacy_expansion_ids(&loaded.source) {
            return Ok(loaded);
        }
        // An editor that saves while the migration commits makes it fail
        // with a plain revision conflict (the editor's save wins and nothing
        // was kept aside). Retry on the newer file a few times; if editors
        // keep racing it, return the conflict rather than hide the race. A
        // conflict that kept a displaced version aside is
        // returned at once, so its file is reported, never buried.
        let mut result = Self::persist_legacy_id_migration(path);
        for _ in 0..3 {
            if !matches!(result, Err(ConfigError::RevisionConflict)) {
                break;
            }
            result = Self::persist_legacy_id_migration(path);
        }
        match result {
            Err(error) if error.is_unwritable_target() => {
                let canonical_path =
                    fs::canonicalize(path).map_err(|source| ConfigError::Read {
                        path: path.display().to_string(),
                        source,
                    })?;
                let mut loaded = loaded;
                if assign_read_only_legacy_ids(&mut loaded.config, &loaded.source, &canonical_path)
                {
                    loaded.config.validate()?;
                }
                Ok(loaded)
            }
            result => result,
        }
    }

    /// Securely read a configuration source and compare it with a previously
    /// validated revision without parsing or validating the TOML a second
    /// time. Callers still get the same path, ownership, permission, size, and
    /// descriptor checks as [`Self::load_versioned`].
    pub fn source_matches_revision(
        path: impl AsRef<Path>,
        expected: &ConfigRevision,
    ) -> Result<bool, ConfigError> {
        let source = Self::read_secure_source(path.as_ref())?;
        Ok(source == expected.0.as_ref())
    }

    /// The text the first writable load of `source` at `path` would write
    /// back: its legacy snippets given the IDs they are served with
    /// (deterministic for a path and source). `None` when there is nothing
    /// to migrate or the migration would not be written. Lets a caller
    /// that recorded a file's bytes recognise that migration as its own
    /// rewrite rather than an edit (WX-1231G-02).
    pub fn legacy_id_migration_text(source: &str, path: &Path) -> Option<String> {
        if !source_has_legacy_expansion_ids(source) {
            return None;
        }
        let resolved = resolve_config_target(path).ok()?;
        let mut config = Self::parse(source).ok()?;
        config.validate().ok()?;
        assign_read_only_legacy_ids(&mut config, source, &resolved);
        let migrated = add_missing_expansion_ids(source, &config).ok()?;
        Self::parse(&migrated)
            .is_ok_and(|parsed| {
                parsed
                    .expansion
                    .iter()
                    .map(|expansion| &expansion.id)
                    .eq(config.expansion.iter().map(|expansion| &expansion.id))
            })
            .then_some(migrated)
    }

    fn persist_legacy_id_migration(path: &Path) -> Result<LoadedConfig, ConfigError> {
        let resolved = resolve_config_target(path)?;
        validate_parent_directories(&resolved)?;
        let _lock = ConfigWriteLock::acquire(&resolved)?;
        let current = Self::load_versioned_once(&resolved)?;
        if source_has_legacy_expansion_ids(&current.source) {
            current.config.validate()?;
            // Persist the IDs read-only loads already use for this file, so
            // an editor or picker that opened it before the migration keeps
            // finding the same snippets afterwards.
            let mut config = current.config.clone();
            assign_read_only_legacy_ids(&mut config, &current.source, &resolved);
            let migrated = add_missing_expansion_ids(&current.source, &config)?;
            // Never replace a readable file with one WayExpand cannot load:
            // the migrated text must itself load (the added IDs can push a
            // file past MAX_CONFIG_BYTES) and carry exactly these IDs. If it
            // does not, the file is left as it is and served with the same
            // IDs in memory, which is what a later successful migration
            // writes.
            let migrated_is_loadable = Self::parse(&migrated).is_ok_and(|parsed| {
                parsed
                    .expansion
                    .iter()
                    .map(|expansion| &expansion.id)
                    .eq(config.expansion.iter().map(|expansion| &expansion.id))
            });
            if !migrated_is_loadable {
                config.validate()?;
                let mut unchanged = current;
                unchanged.config = config;
                return Ok(unchanged);
            }
            Self::save_text_if_revision_matches_locked(&resolved, &migrated, &current.revision)?;
            Self::load_versioned_once(&resolved)
        } else {
            Ok(current)
        }
    }

    fn load_versioned_once(path: impl AsRef<Path>) -> Result<LoadedConfig, ConfigError> {
        let path = path.as_ref();
        let text = Self::read_secure_source(path)?;
        let config = Self::parse(&text)?;
        let source: Arc<str> = Arc::from(text);
        Ok(LoadedConfig {
            config,
            revision: ConfigRevision(source.clone()),
            source,
        })
    }

    fn read_secure_source(path: &Path) -> Result<String, ConfigError> {
        // Resolve symlinks before validating ancestors and opening the file.
        // Validating the link's parent alone would allow a link swap to point
        // at a file below an untrusted directory. Opening the resolved path
        // also makes the validated location the one read by this call.
        let resolved_path = fs::canonicalize(path).map_err(|source| ConfigError::Read {
            path: path.display().to_string(),
            source,
        })?;
        validate_parent_directories(&resolved_path)?;
        // Open once and validate the resulting descriptor. O_NONBLOCK keeps a
        // FIFO or device node from blocking the service before we can reject
        // it, and descriptor metadata removes the path check/open race.
        let descriptor = rustix::fs::open(
            &resolved_path,
            rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::CLOEXEC | rustix::fs::OFlags::NONBLOCK,
            rustix::fs::Mode::empty(),
        )
        .map_err(|source| ConfigError::Read {
            path: path.display().to_string(),
            source: source.into(),
        })?;
        let file = fs::File::from(descriptor);
        let metadata = file.metadata().map_err(|source| ConfigError::Read {
            path: path.display().to_string(),
            source,
        })?;
        if !metadata.file_type().is_file() {
            return Err(ConfigError::NotRegular {
                path: path.display().to_string(),
            });
        }
        let uid = metadata.uid();
        let current_uid = rustix::process::geteuid().as_raw();
        if uid != current_uid && uid != 0 {
            return Err(ConfigError::InsecureOwner {
                path: path.display().to_string(),
                uid,
            });
        }
        if uid == 0 {
            validate_root_managed_parent_chain(&resolved_path)?;
        }
        let mode = metadata.permissions().mode() & 0o777;
        // Personal configuration may contain private snippets, addresses, and
        // command arguments, so require a private 0600 confidentiality
        // boundary. Root-owned managed configuration is an administrator-
        // controlled integrity boundary and may remain readable (for example
        // 0644), provided no non-root user can modify it.
        let permissions_insecure = if uid == current_uid {
            mode != 0o600
        } else {
            mode & 0o022 != 0
        };
        if permissions_insecure {
            return Err(ConfigError::InsecurePermissions {
                path: path.display().to_string(),
                mode,
            });
        }
        if metadata.len() > MAX_CONFIG_BYTES as u64 {
            return Err(ConfigError::ConfigTooLarge {
                length: usize::try_from(metadata.len()).unwrap_or(usize::MAX),
                maximum: MAX_CONFIG_BYTES,
            });
        }
        let mut bytes = Vec::new();
        file.take(MAX_CONFIG_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|source| ConfigError::Read {
                path: path.display().to_string(),
                source,
            })?;
        if bytes.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::ConfigTooLarge {
                length: bytes.len(),
                maximum: MAX_CONFIG_BYTES,
            });
        }
        let text = String::from_utf8(bytes).map_err(|source| ConfigError::InvalidUtf8 {
            path: path.display().to_string(),
            source,
        })?;
        Ok(text)
    }

    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        if text.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::ConfigTooLarge {
                length: text.len(),
                maximum: MAX_CONFIG_BYTES,
            });
        }
        let config: Self = toml::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    /// Atomically replace a trusted configuration file. The full document is
    /// serialized with canonical TOML formatting, so comments and manual
    /// formatting are not preserved. A missing target is created with private
    /// permissions, which lets settings frontends initialize a first-run
    /// library without weakening the same parent and ownership checks used for
    /// existing files.
    pub fn save_atomic(&self, path: impl AsRef<Path>) -> Result<(), ConfigError> {
        self.validate()?;
        let serialized = toml::to_string_pretty(self)?;
        Self::save_text_unconditionally(path, &serialized)
    }

    /// Atomically replace a trusted configuration file with TOML supplied by
    /// a format-preserving editor. Parse and validate it before touching the
    /// target so callers cannot bypass the configuration safety checks.
    pub fn save_atomic_text(path: impl AsRef<Path>, text: &str) -> Result<(), ConfigError> {
        Self::parse(text)?;
        Self::save_text_unconditionally(path, text)
    }

    fn save_text_unconditionally(path: impl AsRef<Path>, text: &str) -> Result<(), ConfigError> {
        let resolved = resolve_config_target(path.as_ref())?;
        validate_parent_directories(&resolved)?;
        let _lock = ConfigWriteLock::acquire(&resolved)?;
        Self::save_atomic_serialized(&resolved, text.as_bytes())
    }

    /// Save only if the exact validated source snapshot is still current.
    /// A stable per-path advisory lock serializes cooperating WayExpand
    /// writers; revision comparisons before staging and immediately before
    /// replacement detect external edits made during staging, even when those
    /// editors do not participate in that lock protocol. No filesystem API
    /// here can make the final pathname rename conditional against an
    /// uncoordinated writer racing in the interval after the last comparison.
    pub fn save_atomic_if_revision_matches(
        &self,
        path: impl AsRef<Path>,
        expected: &ConfigRevision,
    ) -> Result<ConfigRevision, ConfigError> {
        self.validate()?;
        let serialized = toml::to_string_pretty(self)?;
        Self::save_text_if_revision_matches(path, &serialized, expected)
    }

    /// Save a typed configuration mutation over the validated source snapshot
    /// while retaining unchanged TOML fields, including explicitly assigned
    /// values equal to serde defaults. Fleet precedence depends on whether a
    /// setting was present, so ordinary edits must not serialize that fact
    /// away.
    pub fn save_preserving_source_if_revision_matches(
        &self,
        path: impl AsRef<Path>,
        expected: &ConfigRevision,
    ) -> Result<ConfigRevision, ConfigError> {
        self.save_preserving_source_and_text_if_revision_matches(path, expected)
            .map(|(revision, _)| revision)
    }

    /// Save a mutation through the format-preserving editor and return the
    /// exact source text that was committed alongside its revision.
    pub fn save_preserving_source_and_text_if_revision_matches(
        &self,
        path: impl AsRef<Path>,
        expected: &ConfigRevision,
    ) -> Result<(ConfigRevision, String), ConfigError> {
        Self::apply_mutation_and_text_if_revision_matches(
            path,
            expected,
            ConfigMutation::ReplaceConfig(self.clone()),
        )
    }

    /// Apply one source-aware operation and atomically save it only if the
    /// configuration still has the supplied revision.
    pub fn apply_mutation_if_revision_matches(
        path: impl AsRef<Path>,
        expected: &ConfigRevision,
        mutation: ConfigMutation,
    ) -> Result<ConfigRevision, ConfigError> {
        Self::apply_mutation_and_text_if_revision_matches(path, expected, mutation)
            .map(|(revision, _)| revision)
    }

    /// Apply one source-aware operation and return the committed source for
    /// callers that also need to refresh their in-memory TOML document.
    pub fn apply_mutation_and_text_if_revision_matches(
        path: impl AsRef<Path>,
        expected: &ConfigRevision,
        mutation: ConfigMutation,
    ) -> Result<(ConfigRevision, String), ConfigError> {
        let (revision, source, _) =
            Self::apply_mutation_and_config_and_text_if_revision_matches(path, expected, mutation)?;
        Ok((revision, source))
    }

    /// Apply and validate a mutation once, then return the exact committed
    /// source and its parsed configuration from that same validation pass.
    pub fn apply_mutation_and_config_and_text_if_revision_matches(
        path: impl AsRef<Path>,
        expected: &ConfigRevision,
        mutation: ConfigMutation,
    ) -> Result<(ConfigRevision, String, Config), ConfigError> {
        // A legacy file whose migration could not be written (it would not
        // load) is served with deterministic IDs. Give the edit the same
        // IDs, so an operation addressing a snippet by the ID it was loaded
        // with finds it; the result is validated (size included) as usual.
        let migrated;
        let base: &str = if source_has_legacy_expansion_ids(&expected.0)
            && !matches!(mutation, ConfigMutation::RestoreSource { .. })
        {
            let resolved = resolve_config_target(path.as_ref())?;
            let mut legacy = Self::parse(&expected.0)?;
            assign_read_only_legacy_ids(&mut legacy, &expected.0, &resolved);
            migrated = add_missing_expansion_ids(&expected.0, &legacy)?;
            &migrated
        } else {
            &expected.0
        };
        let (rendered, config) = edit::render_mutation(base, mutation)?;
        check_layers_still_load(path.as_ref(), &expected.0, &rendered, &config)?;
        let revision = Self::save_text_if_revision_matches(path, &rendered, expected)?;
        Ok((revision, rendered, config))
    }

    /// Restore an exact previously loaded source snapshot, provided the
    /// current file still matches `expected_current`. `source` is opaque and
    /// can only be obtained from a validated load or save operation, so this
    /// preserves field presence and formatting without reconstructing them
    /// from typed defaults.
    pub fn restore_source_if_revision_matches(
        path: impl AsRef<Path>,
        source: &ConfigRevision,
        expected_current: &ConfigRevision,
    ) -> Result<ConfigRevision, ConfigError> {
        Self::apply_mutation_if_revision_matches(
            path,
            expected_current,
            ConfigMutation::RestoreSource {
                source: source.clone(),
            },
        )
    }

    /// Format-preserving counterpart to `save_atomic_if_revision_matches`.
    pub fn save_atomic_text_if_revision_matches(
        path: impl AsRef<Path>,
        text: &str,
        expected: &ConfigRevision,
    ) -> Result<ConfigRevision, ConfigError> {
        Self::parse(text)?;
        Self::save_text_if_revision_matches(path, text, expected)
    }

    fn save_text_if_revision_matches(
        path: impl AsRef<Path>,
        text: &str,
        expected: &ConfigRevision,
    ) -> Result<ConfigRevision, ConfigError> {
        let resolved = resolve_config_target(path.as_ref())?;
        validate_parent_directories(&resolved)?;
        let _lock = ConfigWriteLock::acquire(&resolved)?;
        Self::save_text_if_revision_matches_locked(&resolved, text, expected)
    }

    /// Caller holds the per-configuration write lock. Keeping this part
    /// separate lets migrations use the same content-revision and atomic
    /// replacement checks without recursively acquiring that lock.
    fn save_text_if_revision_matches_locked(
        resolved: &Path,
        text: &str,
        expected: &ConfigRevision,
    ) -> Result<ConfigRevision, ConfigError> {
        // Not `load_versioned`: its legacy-ID migration takes this same lock
        // again and would time out as Busy. Legacy content on disk cannot
        // match a revision handed out by `load_versioned`, so it is reported
        // as the conflict it is.
        let current = Self::load_versioned_once(resolved)?;
        if current.revision != *expected {
            return Err(ConfigError::RevisionConflict);
        }
        #[cfg(target_os = "linux")]
        {
            let file_name = resolved
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("expansions.toml");
            storage::save_atomic_serialized_relative_if_revision_matches(
                resolved,
                file_name,
                text.as_bytes(),
                expected,
            )?;
        }
        #[cfg(not(target_os = "linux"))]
        Self::save_atomic_serialized(resolved, text.as_bytes())?;
        Ok(ConfigRevision(Arc::from(text)))
    }

    #[cfg(not(target_os = "linux"))]
    fn save_atomic_serialized(
        path: impl AsRef<Path>,
        serialized: &[u8],
    ) -> Result<(), ConfigError> {
        let path = path.as_ref();
        let resolved = resolve_config_target(path)?;
        validate_parent_directories(&resolved)?;
        Self::validate_save_target_owner(&resolved)?;
        let parent = resolved.parent().unwrap_or_else(|| Path::new("."));
        let file_name = resolved
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("expansions.toml");
        let mut last_error = None;
        for attempt in 0..16 {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default();
            let temp = parent.join(format!(
                ".{file_name}.tmp.{}.{}.{}",
                std::process::id(),
                nonce,
                attempt
            ));
            let mut file = match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)
            {
                Ok(file) => file,
                Err(source) if source.kind() == std::io::ErrorKind::AlreadyExists => {
                    last_error = Some(ConfigError::Read {
                        path: temp.display().to_string(),
                        source,
                    });
                    continue;
                }
                Err(source) => {
                    return Err(ConfigError::Read {
                        path: temp.display().to_string(),
                        source,
                    });
                }
            };
            let result = (|| -> Result<(), ConfigError> {
                file.write_all(serialized)
                    .map_err(|source| ConfigError::Read {
                        path: temp.display().to_string(),
                        source,
                    })?;
                file.sync_all().map_err(|source| ConfigError::Read {
                    path: temp.display().to_string(),
                    source,
                })?;
                // Recheck immediately before replacement to avoid downgrading
                // a target that became root-owned while the temporary file was
                // being written. Linux uses the descriptor-relative variant
                // below; this path is the portable fallback.
                Self::validate_save_target_owner(&resolved)?;
                fs::rename(&temp, &resolved).map_err(|source| ConfigError::Read {
                    path: resolved.display().to_string(),
                    source,
                })?;
                fs::File::open(parent)
                    .and_then(|directory| directory.sync_all())
                    .map_err(|source| ConfigError::CommitDurabilityUncertain {
                        path: resolved.display().to_string(),
                        source,
                    })?;
                Ok(())
            })();
            if result.is_err() {
                let _ = fs::remove_file(&temp);
            }
            return result;
        }
        Err(last_error.unwrap_or_else(|| ConfigError::Read {
            path: parent.display().to_string(),
            source: std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "could not allocate a unique configuration temporary file",
            ),
        }))
    }

    #[cfg(target_os = "linux")]
    fn save_atomic_serialized(
        path: impl AsRef<Path>,
        serialized: &[u8],
    ) -> Result<(), ConfigError> {
        let resolved = resolve_config_target(path.as_ref())?;
        validate_parent_directories(&resolved)?;
        Self::validate_save_target_owner(&resolved)?;
        let file_name = resolved
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("expansions.toml");
        save_atomic_serialized_relative(&resolved, file_name, serialized)
    }

    fn validate_save_target_owner(path: &Path) -> Result<(), ConfigError> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(source) => {
                return Err(ConfigError::Read {
                    path: path.display().to_string(),
                    source,
                });
            }
        };
        if !metadata.file_type().is_file() {
            return Err(ConfigError::NotRegular {
                path: path.display().to_string(),
            });
        }
        let current_uid = rustix::process::geteuid().as_raw();
        if root_owned_target_requires_admin(metadata.uid(), current_uid) {
            return Err(ConfigError::RootOwnedWriteRequiresAdmin {
                path: path.display().to_string(),
            });
        }
        if metadata.uid() != current_uid {
            return Err(ConfigError::InsecureOwner {
                path: path.display().to_string(),
                uid: metadata.uid(),
            });
        }
        Ok(())
    }
}

fn is_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

mod error;
mod organization;
mod storage;
mod validation;

pub use error::ConfigError;
pub use organization::OrganizationPolicy;
pub(crate) use storage::ConfigWriteLock;
use storage::{
    resolve_config_target, root_owned_target_requires_admin, save_atomic_serialized_relative,
    validate_parent_directories, validate_root_managed_parent_chain,
};
pub use validation::relative_output_path;

/// The daemon loads the default library together with every layer
/// (`snippets.d`, organization snippets, installed packs), and a trigger or
/// hotkey defined in two of them stops it loading. An edit is refused when
/// the served library would fail to load with it, unless it fails in
/// exactly the same way without it: an unrelated existing problem (or an
/// unreadable organization policy, which stops the daemon too) does not
/// block saving, but an edit that adds a different failure is refused.
fn check_layers_still_load(
    path: &Path,
    old_source: &str,
    new_source: &str,
    new_config: &Config,
) -> Result<(), ConfigError> {
    if !crate::serves_standard_layers(path) {
        // Served alone: the edit's own validation is the whole check.
        return Ok(());
    }
    let policy = crate::load_organization_policy();
    layers_still_load_with(old_source, new_source, new_config, |config, source| {
        let policy = policy
            .as_ref()
            .map_err(|error| crate::EffectiveLibraryError::Policy(error.clone()))?;
        crate::EffectiveLibrary::with_primary(path, policy, config, source)
    })
}

fn layers_still_load_with(
    old_source: &str,
    new_source: &str,
    new_config: &Config,
    loads: impl Fn(Config, &str) -> Result<crate::EffectiveLibrary, crate::EffectiveLibraryError>,
) -> Result<(), ConfigError> {
    // The previous text was saved by WayExpand and validated then; if it no
    // longer parses (a newer limit, say), the edit is judged on its own.
    let current = match Config::parse(old_source) {
        Ok(old_config) => loads(old_config, old_source),
        Err(error) => Err(crate::EffectiveLibraryError::Primary(error)),
    };
    match crate::candidate_regresses(&current, loads(new_config.clone(), new_source)) {
        None => Ok(()),
        Some(error) => Err(ConfigError::LayerConflict {
            reason: error.safe_summary(),
        }),
    }
}

#[cfg(test)]
mod tests;
