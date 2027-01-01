//! Configuration errors and their content-free summaries.

use super::*;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("could not read {path}: {source}")]
    Read {
        path: String,
        source: std::io::Error,
    },
    #[error("configuration {path} is not a regular file")]
    NotRegular { path: String },
    #[error("configuration {path} has insecure permissions (mode {mode:04o})")]
    InsecurePermissions { path: String, mode: u32 },
    #[error("configuration {path} is owned by uid {uid}; expected the current user or root")]
    InsecureOwner { path: String, uid: u32 },
    #[error("refusing to replace root-owned configuration {path} from an unprivileged process")]
    RootOwnedWriteRequiresAdmin { path: String },
    #[error("configuration changed since it was loaded; reload before saving")]
    RevisionConflict,
    /// Another writer's version of the configuration was displaced while
    /// saving and kept at `preserved`. When `replaced_live` is set, this
    /// save's text is live; otherwise the other writer's newest save is.
    ///
    /// `restricted` says the kept file's group and other permissions were
    /// removed (it was a regular file owned by this user); `durable` says
    /// the directory change was synced. Neither is claimed when it failed.
    #[error(
        "configuration {path} changed while saving; {} another version was kept at {preserved}{}{}",
        if *replaced_live { "this save was applied, and" } else { "this save was not applied;" },
        if *restricted { "" } else { " (its permissions could not be restricted)" },
        if *durable { "" } else { " (it may not survive a crash)" }
    )]
    RevisionConflictPreserved {
        path: String,
        preserved: String,
        replaced_live: bool,
        restricted: bool,
        durable: bool,
    },
    /// The filesystem holding the configuration supports neither
    /// `RENAME_EXCHANGE` nor hard links, so a revision-checked save cannot
    /// guarantee that a concurrent edit survives; it is refused.
    #[error(
        "the filesystem holding {path} cannot replace it without risking a concurrent edit (no rename-exchange or hard links); the save was refused"
    )]
    ConditionalSaveUnsupported { path: String },
    #[error("could not prepare a format-preserving configuration update")]
    FormatPreservingEdit,
    #[error(
        "configuration {path} was replaced, but its directory could not be synced; durability is uncertain: {source}"
    )]
    CommitDurabilityUncertain {
        path: String,
        source: std::io::Error,
    },
    #[error("configuration {path} is busy; another writer holds its lock")]
    Busy { path: String },
    #[error(
        "configuration parent {path} is writable by group or other users without sticky protection (mode {mode:04o})"
    )]
    InsecureParent { path: String, mode: u32 },
    #[error(
        "configuration parent {path} is owned by uid {uid}; expected the current user or root"
    )]
    InsecureParentOwner { path: String, uid: u32 },
    #[error("configuration {path} is not valid UTF-8: {source}")]
    InvalidUtf8 {
        path: String,
        source: std::string::FromUtf8Error,
    },
    #[error("invalid TOML: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("expansion {index} has an empty trigger")]
    EmptyTrigger { index: usize },
    #[error("expansion {index} has an invalid UUID id")]
    InvalidExpansionId { index: usize },
    #[error("expansion ids at indexes {first} and {second} are duplicated")]
    DuplicateExpansionId { first: usize, second: usize },
    #[error("expansion {index} {field} contains a NUL character")]
    NulCharacter { index: usize, field: &'static str },
    #[error("expansion {index} trigger is too long ({length} characters; maximum is {maximum})")]
    TriggerTooLong {
        index: usize,
        length: usize,
        maximum: usize,
    },
    #[error("settings.template_env is invalid: {reason}")]
    InvalidTemplateEnv { reason: &'static str },
    #[error("expansion {index} has too many aliases (maximum is {maximum})")]
    TooManyAliases { index: usize, maximum: usize },
    #[error("expansion {index} replacement is too large ({length} bytes; maximum is {maximum})")]
    ReplacementTooLarge {
        index: usize,
        length: usize,
        maximum: usize,
    },
    #[error("expansion {index} description is too long (maximum is {maximum} characters)")]
    DescriptionTooLong { index: usize, maximum: usize },
    #[error("expansion {index} has invalid tags")]
    InvalidTags { index: usize },
    #[error("expansion {index} has an invalid app filter")]
    InvalidAppFilter { index: usize },
    #[error("expansion {index} has an invalid category")]
    InvalidCategory { index: usize },
    #[error("expansion {index} has an invalid group name (at most 64 characters, no control characters)")]
    InvalidGroup { index: usize },
    #[error("settings.disabled_groups is invalid (at most 256 names of at most 64 characters, no control characters)")]
    InvalidDisabledGroups,
    #[error("expansion {index} has an invalid output_file: {reason}")]
    InvalidOutputFile { index: usize, reason: &'static str },
    #[error("expansion {index} has an invalid regex trigger: {reason}")]
    InvalidRegexTrigger { index: usize, reason: &'static str },
    #[error("expansion {index} has invalid html: {reason}")]
    InvalidHtml { index: usize, reason: &'static str },
    #[error("too many regex triggers: {count} (maximum {maximum})")]
    TooManyRegexTriggers { count: usize, maximum: usize },
    #[error("the {count} regex triggers together compile to a program that is too large; simplify or remove some")]
    RegexTriggersTooLarge { count: usize },
    #[error("expansion {index} has an invalid command: {reason}")]
    InvalidCommand { index: usize, reason: &'static str },
    #[error("expansion {index} uses generate_only delivery with a command; generate-only entries must contain static text")]
    InvalidDelivery { index: usize },
    #[error("duplicate trigger {trigger:?} in expansions {first} and {second}")]
    DuplicateTrigger {
        trigger: String,
        first: usize,
        second: usize,
    },
    #[error("the edit would stop the combined library loading with its other layers: {reason}")]
    LayerConflict { reason: String },
    #[error("max_buffer_chars must be between 1 and 4096")]
    InvalidBufferLimit,
    #[error("keystroke_max_chars must be between 1 and {maximum}")]
    InvalidKeystrokeLimit { maximum: usize },
    #[error("ibus_commit_max_chars must be between 1 and {maximum}")]
    InvalidIbusCommitLimit { maximum: usize },
    #[error("settings.terminal_apps entry {index} must be an app ID, exact executable path (`process_executable_exact:`), or explicit process name (`process_name_exact:`); at most {maximum} entries")]
    InvalidTerminalApp { index: usize, maximum: usize },
    #[error("settings.raw_capture_apps entry {index} must be an app ID, exact executable path (`process_executable_exact:`), or explicit process name (`process_name_exact:`); at most {maximum} entries")]
    InvalidRawCaptureApp { index: usize, maximum: usize },
    #[error("settings.undo_chord is invalid: {reason}")]
    InvalidUndoChord { reason: &'static str },
    #[error("configuration contains {count} expansions; maximum is {maximum}")]
    TooManyExpansions { count: usize, maximum: usize },
    #[error("configuration contains {count} hotkeys; maximum is {maximum}")]
    TooManyHotkeys { count: usize, maximum: usize },
    #[error("template dependency analysis exceeded the configuration generation budget")]
    TemplateAnalysisLimit,
    #[error("hotkey {index} is invalid: {reason}")]
    InvalidHotkey { index: usize, reason: &'static str },
    #[error("duplicate hotkey {chord:?} in entries {first} and {second}")]
    DuplicateHotkey {
        chord: String,
        first: usize,
        second: usize,
    },
    #[error("hotkey {index} collides with settings.undo_chord ({chord:?})")]
    UndoHotkeyCollision { chord: String, index: usize },
    #[error("expansion {index}'s trigger needs {length} characters, but max_buffer_chars is {maximum}, so it can never be typed in full; increase max_buffer_chars to at least {length}")]
    TriggerLongerThanBuffer {
        index: usize,
        length: usize,
        maximum: usize,
    },
    #[error("enabled triggers contain {length} characters; maximum is {maximum}")]
    TriggerDataTooLarge { length: usize, maximum: usize },
    #[error(
        "effective triggers contain {scalars} scalars (maximum {maximum_scalars}) across {triggers} entries (maximum {maximum_triggers})"
    )]
    EffectiveTriggerDataTooLarge {
        scalars: usize,
        maximum_scalars: usize,
        triggers: usize,
        maximum_triggers: usize,
    },
    #[error("configuration is too large ({length} bytes; maximum is {maximum})")]
    ConfigTooLarge { length: usize, maximum: usize },
    #[error("could not serialize configuration: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("expansion {index} has an invalid replacement template: {source}")]
    InvalidTemplate { index: usize, source: TemplateError },
    #[error("organization policy configuration error: {0}")]
    InvalidPolicyConfig(String),
}

impl ConfigError {
    /// The expansion this error is about, when it is about exactly one.
    pub(crate) fn expansion_index(&self) -> Option<usize> {
        match self {
            Self::EmptyTrigger { index, .. }
            | Self::InvalidExpansionId { index, .. }
            | Self::NulCharacter { index, .. }
            | Self::TriggerTooLong { index, .. }
            | Self::TooManyAliases { index, .. }
            | Self::ReplacementTooLarge { index, .. }
            | Self::DescriptionTooLong { index, .. }
            | Self::InvalidTags { index, .. }
            | Self::InvalidAppFilter { index, .. }
            | Self::InvalidCategory { index, .. }
            | Self::InvalidGroup { index, .. }
            | Self::InvalidOutputFile { index, .. }
            | Self::InvalidRegexTrigger { index, .. }
            | Self::InvalidHtml { index, .. }
            | Self::InvalidCommand { index, .. }
            | Self::InvalidDelivery { index, .. }
            | Self::TriggerLongerThanBuffer { index, .. }
            | Self::InvalidTemplate { index, .. } => Some(*index),
            _ => None,
        }
    }

    /// Whether a write failed only because this process may not modify the
    /// target (permissions, a read-only mount, or a root-owned file).
    /// The configuration changed while it was being saved, whether or not
    /// a displaced version had to be kept as a conflict file. Callers
    /// should reload and let the user retry.
    pub fn is_revision_conflict(&self) -> bool {
        matches!(
            self,
            Self::RevisionConflict | Self::RevisionConflictPreserved { .. }
        )
    }

    pub(super) fn is_unwritable_target(&self) -> bool {
        match self {
            Self::RootOwnedWriteRequiresAdmin { .. } | Self::ConditionalSaveUnsupported { .. } => {
                true
            }
            Self::Read { source, .. } => matches!(
                source.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
            ),
            _ => false,
        }
    }

    /// Return operator-useful diagnostics without echoing configuration text.
    /// The `Display` implementation remains detailed for library callers, but
    /// user-facing health checks should use this boundary-safe form.
    pub fn safe_summary(&self) -> String {
        match self {
            Self::Read { source, .. } => format!("read failed ({})", source.kind()),
            Self::NotRegular { .. } => "path is not a regular file".into(),
            Self::InsecurePermissions { mode, .. } => {
                format!("file permissions are insecure (mode {mode:04o})")
            }
            // The owner's uid is left out: `doctor` prints it beside the
            // path, and summaries are logged.
            Self::InsecureOwner { .. } => "file owner is not trusted".into(),
            Self::RootOwnedWriteRequiresAdmin { .. } => {
                "replacing an administrator-owned config requires an administrative process".into()
            }
            Self::RevisionConflict => {
                "configuration changed externally; reload before saving".into()
            }
            Self::ConditionalSaveUnsupported { .. } => {
                "this filesystem cannot replace the configuration without risking a concurrent \
                 edit (no rename-exchange or hard links); the save was refused. Edit the file \
                 directly, or keep it on a local filesystem"
                    .into()
            }
            Self::RevisionConflictPreserved {
                preserved,
                replaced_live,
                restricted,
                durable,
                ..
            } => {
                let name = Path::new(preserved)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let applied = if *replaced_live {
                    "this save was applied, but"
                } else {
                    "this save was not applied, and"
                };
                let restricted = if *restricted {
                    ""
                } else {
                    " (its permissions could not be restricted; check who can read it)"
                };
                let durable = if *durable {
                    ""
                } else {
                    " (the directory could not be synced; it may not survive a crash)"
                };
                format!(
                    "configuration changed externally while saving; {applied} another \
                     version was kept as {name} beside it{restricted}{durable}; reload, compare \
                     and merge it, then delete it"
                )
            }
            Self::FormatPreservingEdit => {
                "could not prepare a format-preserving configuration update".into()
            }
            Self::CommitDurabilityUncertain { .. } => {
                "configuration was replaced, but its durability could not be confirmed; reload and verify it before retrying".into()
            }
            Self::Busy { .. } => "configuration is busy; another writer holds its lock".into(),
            Self::InsecureParent { mode, .. } => format!(
                "parent directory is insecure (mode {mode:04o}): a directory above the \
                 configuration is writable by other users; remove that access with \
                 `chmod go-w` on it"
            ),
            Self::InsecureParentOwner { .. } => "parent directory owner is not trusted".into(),
            Self::InvalidUtf8 { source, .. } => {
                format!(
                    "file is not valid UTF-8 (invalid at byte {})",
                    source.utf8_error().valid_up_to()
                )
            }
            Self::Parse(error) => parse_error_summary(error),
            Self::EmptyTrigger { index } => format!("expansion {index} has an empty trigger"),
            Self::InvalidExpansionId { index } => format!("expansion {index} has an invalid id"),
            Self::DuplicateExpansionId { first, second } => {
                format!("expansions {first} and {second} have duplicate ids")
            }
            Self::NulCharacter { index, field } => {
                format!("expansion {index} {field} contains a NUL character")
            }
            Self::TriggerTooLong {
                index,
                length,
                maximum,
            } => format!("expansion {index} trigger is too long ({length}; maximum {maximum})"),
            Self::InvalidTemplateEnv { reason } => {
                format!("settings.template_env is invalid: {reason}")
            }
            Self::TooManyAliases { index, maximum } => {
                format!("expansion {index} has too many aliases (maximum {maximum})")
            }
            Self::ReplacementTooLarge {
                index,
                length,
                maximum,
            } => {
                format!("expansion {index} replacement is too large ({length}; maximum {maximum})")
            }
            Self::DescriptionTooLong { index, maximum } => {
                format!("expansion {index} description is too long (maximum {maximum})")
            }
            Self::InvalidTags { index } => format!("expansion {index} has invalid tags"),
            Self::InvalidAppFilter { index } => {
                format!("expansion {index} has an invalid app filter")
            }
            Self::InvalidCategory { index } => {
                format!("expansion {index} has an invalid category")
            }
            Self::InvalidGroup { index } => format!("expansion {index} has an invalid group name"),
            Self::InvalidDisabledGroups => "settings.disabled_groups is invalid".into(),
            Self::InvalidOutputFile { index, reason } => {
                format!("expansion {index} has an invalid output_file: {reason}")
            }
            Self::InvalidRegexTrigger { index, reason } => {
                format!("expansion {index} has an invalid regex trigger: {reason}")
            }
            Self::InvalidHtml { index, reason } => {
                format!("expansion {index} has invalid html: {reason}")
            }
            Self::RegexTriggersTooLarge { count } => format!(
                "the {count} regex triggers together compile to a program that is too large"
            ),
            Self::TooManyRegexTriggers { count, maximum } => {
                format!("too many regex triggers: {count} (maximum {maximum})")
            }
            Self::InvalidCommand { index, reason } => {
                format!("expansion {index} has an invalid command ({reason})")
            }
            Self::InvalidDelivery { index } => format!(
                "expansion {index} cannot use generate_only delivery with a command"
            ),
            Self::DuplicateTrigger { first, second, .. } => {
                format!("duplicate trigger in expansions {first} and {second}")
            }
            Self::LayerConflict { reason } => format!(
                "the edit would stop the combined library loading with its other layers: {reason}"
            ),
            Self::InvalidBufferLimit => "max_buffer_chars is outside the allowed range".into(),
            Self::InvalidKeystrokeLimit { maximum } => {
                format!("keystroke_max_chars must be between 1 and {maximum}")
            }
            Self::InvalidIbusCommitLimit { maximum } => {
                format!("ibus_commit_max_chars must be between 1 and {maximum}")
            }
            Self::InvalidTerminalApp { index, maximum } => format!(
                "settings.terminal_apps entry {index} must be an app ID, exact executable path (process_executable_exact:), or explicit process name (process_name_exact:); at most {maximum} entries"
            ),
            Self::InvalidRawCaptureApp { index, maximum } => format!(
                "settings.raw_capture_apps entry {index} must be an app ID, exact executable path (process_executable_exact:), or explicit process name (process_name_exact:); at most {maximum} entries"
            ),
            Self::InvalidUndoChord { reason } => format!("settings.undo_chord is invalid ({reason})"),
            Self::TooManyExpansions { count, maximum } => {
                format!("too many expansions ({count}; maximum {maximum})")
            }
            Self::TooManyHotkeys { count, maximum } => {
                format!("too many hotkeys ({count}; maximum {maximum})")
            }
            Self::TemplateAnalysisLimit => {
                "template dependency analysis exceeded its resource budget".into()
            }
            Self::InvalidHotkey { index, reason } => {
                format!("hotkey {index} is invalid ({reason})")
            }
            Self::DuplicateHotkey { first, second, .. } => {
                format!("duplicate hotkey in entries {first} and {second}")
            }
            Self::UndoHotkeyCollision { index, .. } => {
                format!("hotkey {index} collides with settings.undo_chord")
            }
            Self::TriggerLongerThanBuffer {
                index,
                length,
                maximum,
            } => format!(
                "expansion {index}'s trigger needs {length} characters, but max_buffer_chars is {maximum}; increase max_buffer_chars to at least {length}"
            ),
            Self::TriggerDataTooLarge { length, maximum } => {
                format!("enabled trigger data is too large ({length}; maximum {maximum})")
            }
            Self::EffectiveTriggerDataTooLarge {
                scalars,
                maximum_scalars,
                triggers,
                maximum_triggers,
            } => format!(
                "effective matcher data is too large ({scalars} scalars/{triggers} triggers; maximum {maximum_scalars}/{maximum_triggers})"
            ),
            Self::ConfigTooLarge { length, maximum } => {
                format!("configuration is too large ({length} bytes; maximum {maximum})")
            }
            Self::Serialize(_) => "configuration could not be serialized".into(),
            Self::InvalidTemplate { index, source } => {
                format!(
                    "expansion {index} has an invalid replacement template ({})",
                    source.safe_summary()
                )
            }
            Self::InvalidPolicyConfig(msg) => {
                format!("organization policy configuration error: {msg}")
            }
        }
    }
}

/// Describe a TOML/schema error by location only. The `Display` form of a
/// `toml` error quotes the offending source line, which can be snippet
/// content, so only its "line N, column M" header is kept. Missing-field
/// errors are named because serde reports schema field names there, never
/// user-provided text.
pub(super) fn parse_error_summary(error: &toml::de::Error) -> String {
    let rendered = error.to_string();
    let location = rendered
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("TOML parse error at "))
        .filter(|location| {
            location.starts_with("line ")
                && location
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || " ,".contains(character))
        });
    let missing_field = error
        .message()
        .strip_prefix("missing field `")
        .and_then(|rest| rest.strip_suffix('`'))
        .filter(|field| {
            field
                .chars()
                .all(|character| character.is_ascii_lowercase() || character == '_')
        });
    let mut summary = String::from("invalid TOML");
    if let Some(location) = location {
        summary.push_str(" at ");
        summary.push_str(location);
    }
    if let Some(field) = missing_field {
        summary.push_str(&format!(" (missing field `{field}`)"));
    }
    summary
}
