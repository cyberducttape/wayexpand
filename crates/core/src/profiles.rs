//! Exact focused-application to local profile assignments.

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use thiserror::Error;

const MAX_ASSIGNMENT_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProfileAssignments {
    /// Lowercase exact desktop application IDs, never globs or titles.
    #[serde(default)]
    pub applications: BTreeMap<String, String>,
}

/// The settings that describe the installation rather than a snippet
/// library (WX-1229C-05): how keys are captured and output, which
/// applications are terminals and how text reaches them, the compatibility
/// (safety) mode, and front-end preferences. `wayexpand setup` writes them
/// to the primary library, and an application profile always inherits
/// them from there: assigning Konsole to a profile written before IBus
/// terminal support was set up must not turn that support off for it, and
/// a profile must not lower the compatibility mode or widen raw capture.
///
/// The rest of `[settings]` (buffer size, undo chord, template environment,
/// clipboard use by snippets, disabled groups) belongs to the library and
/// stays the profile's own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallationSettings {
    libei_token_persistence: bool,
    fcitx5_direct_commit: bool,
    compatibility_mode: crate::CompatibilityMode,
    keystroke_max_chars: usize,
    ibus_commit_max_chars: usize,
    terminal_apps: Vec<String>,
    raw_capture_apps: Vec<String>,
    raw_capture_fallback_enabled: bool,
    terminal_paste: crate::TerminalPaste,
    terminal_paste_allow_clipboard_loss: bool,
    terminal_paste_allow_multiline_typing: bool,
    terminal_paste_selection: crate::PasteSelection,
    ibus_terminal_preedit: bool,
    ibus_preedit_without_surrounding: bool,
    font_scale: crate::FontScale,
    usage_stats: bool,
    refusal_notifications: bool,
}

impl InstallationSettings {
    /// The `[settings]` keys of the installation settings.
    pub const KEYS: &'static [&'static str] = &[
        "libei_token_persistence",
        "fcitx5_direct_commit",
        "compatibility_mode",
        "keystroke_max_chars",
        "ibus_commit_max_chars",
        "terminal_apps",
        "raw_capture_apps",
        "raw_capture_fallback_enabled",
        "terminal_paste",
        "terminal_paste_allow_clipboard_loss",
        "terminal_paste_allow_multiline_typing",
        "terminal_paste_selection",
        "ibus_terminal_preedit",
        "ibus_preedit_without_surrounding",
        "font_scale",
        "usage_stats",
        "refusal_notifications",
    ];

    /// `profile` as it must be activated as the primary library (`wayexpand
    /// profile switch`): its installation settings replaced, in the text,
    /// by the ones `primary` sets, keeping everything else (formatting,
    /// comments, snippets, library settings) as written. Without this a
    /// switch to a profile written before `wayexpand setup` ran would undo
    /// the setup. A key the primary leaves unset is removed, so it keeps
    /// its default (or a snippet layer's value) as it does now.
    pub fn carry_into(
        profile: &crate::LoadedConfig,
        primary: &crate::LoadedConfig,
    ) -> Result<crate::LoadedConfig, crate::ConfigError> {
        let parse = |text: &str| {
            text.parse::<toml_edit::DocumentMut>()
                .map_err(|_| crate::ConfigError::FormatPreservingEdit)
        };
        let primary_document = parse(primary.source())?;
        let mut document = parse(profile.source())?;
        let primary_settings = primary_document
            .get("settings")
            .and_then(toml_edit::Item::as_table_like);
        let changed = Self::KEYS.iter().any(|key| {
            let wanted = primary_settings.and_then(|table| table.get(key));
            let current = document
                .get("settings")
                .and_then(toml_edit::Item::as_table_like)
                .and_then(|table| table.get(key));
            wanted.map(ToString::to_string) != current.map(ToString::to_string)
        });
        if !changed {
            return crate::LoadedConfig::from_text(profile.source().to_owned());
        }
        if document.get("settings").is_none()
            && primary_settings
                .is_some_and(|table| Self::KEYS.iter().any(|key| table.contains_key(key)))
        {
            document.insert("settings", toml_edit::table());
        }
        // An inline `settings = { ... }` cannot hold the primary's values
        // as written: a trailing comment or a commented multi-line array
        // would end the inline table early and make the profile invalid
        // TOML. Such a table becomes a regular `[settings]` table, which
        // holds any value the primary's own table could (WX-1229D-05).
        if let Some(item) = document.get_mut("settings") {
            if let Some(inline) = item.as_inline_table().cloned() {
                *item = toml_edit::Item::Table(inline.into_table());
            }
        }
        if let Some(settings) = document
            .get_mut("settings")
            .and_then(toml_edit::Item::as_table_like_mut)
        {
            for key in Self::KEYS {
                match primary_settings.and_then(|table| table.get(key)) {
                    Some(value) => {
                        let mut value = value.clone();
                        // Values from an inline primary table carry no
                        // line structure; give each the usual ` = ` spacing.
                        if let Some(value) = value.as_value_mut() {
                            value.decor_mut().set_prefix(" ");
                        }
                        settings.insert(key, value);
                    }
                    None => {
                        settings.remove(key);
                    }
                }
            }
        }
        crate::LoadedConfig::from_text(document.to_string())
    }

    /// The installation settings of `primary`, the effective primary
    /// library (after snippet layers are merged).
    pub fn of(primary: &crate::Settings) -> Self {
        Self {
            libei_token_persistence: primary.libei_token_persistence,
            fcitx5_direct_commit: primary.fcitx5_direct_commit,
            compatibility_mode: primary.compatibility_mode,
            keystroke_max_chars: primary.keystroke_max_chars,
            ibus_commit_max_chars: primary.ibus_commit_max_chars,
            terminal_apps: primary.terminal_apps.clone(),
            raw_capture_apps: primary.raw_capture_apps.clone(),
            raw_capture_fallback_enabled: primary.raw_capture_fallback_enabled,
            terminal_paste: primary.terminal_paste,
            terminal_paste_allow_clipboard_loss: primary.terminal_paste_allow_clipboard_loss,
            terminal_paste_allow_multiline_typing: primary.terminal_paste_allow_multiline_typing,
            terminal_paste_selection: primary.terminal_paste_selection,
            ibus_terminal_preedit: primary.ibus_terminal_preedit,
            ibus_preedit_without_surrounding: primary.ibus_preedit_without_surrounding,
            font_scale: primary.font_scale,
            usage_stats: primary.usage_stats,
            refusal_notifications: primary.refusal_notifications,
        }
    }

    /// Replace a profile's installation settings with these. Call it on the
    /// merged profile before validation, so the profile is validated under
    /// the installation's compatibility mode.
    pub fn apply_to(&self, profile: &mut crate::Settings) {
        let Self {
            libei_token_persistence,
            fcitx5_direct_commit,
            compatibility_mode,
            keystroke_max_chars,
            ibus_commit_max_chars,
            terminal_apps,
            raw_capture_apps,
            raw_capture_fallback_enabled,
            terminal_paste,
            terminal_paste_allow_clipboard_loss,
            terminal_paste_allow_multiline_typing,
            terminal_paste_selection,
            ibus_terminal_preedit,
            ibus_preedit_without_surrounding,
            font_scale,
            usage_stats,
            refusal_notifications,
        } = self.clone();
        profile.libei_token_persistence = libei_token_persistence;
        profile.fcitx5_direct_commit = fcitx5_direct_commit;
        profile.compatibility_mode = compatibility_mode;
        profile.keystroke_max_chars = keystroke_max_chars;
        profile.ibus_commit_max_chars = ibus_commit_max_chars;
        profile.terminal_apps = terminal_apps;
        profile.raw_capture_apps = raw_capture_apps;
        profile.raw_capture_fallback_enabled = raw_capture_fallback_enabled;
        profile.terminal_paste = terminal_paste;
        profile.terminal_paste_allow_clipboard_loss = terminal_paste_allow_clipboard_loss;
        profile.terminal_paste_allow_multiline_typing = terminal_paste_allow_multiline_typing;
        profile.terminal_paste_selection = terminal_paste_selection;
        profile.ibus_terminal_preedit = ibus_terminal_preedit;
        profile.ibus_preedit_without_surrounding = ibus_preedit_without_surrounding;
        profile.font_scale = font_scale;
        profile.usage_stats = usage_stats;
        profile.refusal_notifications = refusal_notifications;
    }
}

#[derive(Debug, Error)]
pub enum ProfileAssignmentsError {
    #[error("profile assignment file must be a private user-owned regular file")]
    InsecureFile,
    #[error("profile assignment directory must be a private user-owned real directory")]
    InsecureDirectory,
    #[error("profile assignment file exceeds {MAX_ASSIGNMENT_BYTES} bytes")]
    TooLarge,
    #[error("profile assignments are invalid: {0}")]
    Invalid(String),
    #[error("could not read profile assignments: {0}")]
    Read(#[source] std::io::Error),
    #[error("could not write profile assignments: {0}")]
    Write(#[source] std::io::Error),
    #[error("profile assignments are being changed by another WayExpand process; try again")]
    Busy,
    #[error("profile assignments changed while being updated; nothing was saved, try again")]
    Conflict,
    #[error("could not take the profile assignment write lock: {0}")]
    Lock(String),
    /// The profiles directory belongs to another primary library
    /// (WX-1231G-01): its profiles and assignments are never served for
    /// this one.
    #[error("the profiles directory belongs to another library ({owner}); run `wayexpand profile list` with this library for what to do")]
    ForeignOwner { owner: String },
    #[error("the profiles directory owner cannot be read: {0}")]
    Owner(String),
}

impl ProfileAssignmentsError {
    /// A description without application IDs or profile names, for status
    /// files and readiness reports that may be shared.
    pub fn safe_summary(&self) -> String {
        match self {
            Self::Invalid(_) => {
                "profile assignments are invalid; run `wayexpand profile reset-assignments` (it shows the problem, and keeps the file it moves aside)".into()
            }
            Self::ForeignOwner { .. } => {
                "the profiles directory belongs to another library; run `wayexpand profile list` with this library for what to do".into()
            }
            other => other.to_string(),
        }
    }
}

/// Identity of the assignment file as last read: device, inode, size and
/// modification time. `None` when it did not exist.
type AssignmentStamp = Option<(u64, u64, u64, i64, i64)>;

fn assignment_stamp(path: &Path) -> Result<AssignmentStamp, ProfileAssignmentsError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some((
            metadata.dev(),
            metadata.ino(),
            metadata.size(),
            metadata.mtime(),
            metadata.mtime_nsec(),
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ProfileAssignmentsError::Read(error)),
    }
}

impl ProfileAssignments {
    /// Load the assignments of `primary`'s profiles directory, only if the
    /// directory belongs to that library (WX-1231G-01, see
    /// [`profile_ownership`]). Another library's directory is refused with
    /// `ForeignOwner`, which callers serve as no assignments (the library's
    /// own base snippets), never as that library's profiles.
    pub fn load_for_primary(primary: &Path) -> Result<Self, ProfileAssignmentsError> {
        match profile_ownership(primary) {
            Ok(ProfileOwnership::Ours) => Self::load(&profile_assignments_path(primary)),
            Ok(ProfileOwnership::Other(owner)) => {
                Err(ProfileAssignmentsError::ForeignOwner { owner })
            }
            // Unbound beside another library (an older release's
            // directory): served as that release served it, rather than
            // pausing everything; only the CLI refuses to bind it
            // implicitly, since a wrong binding could write over a profile.
            Ok(ProfileOwnership::Unattributed(_)) => Self::load(&profile_assignments_path(primary)),
            Err(error) => Err(ProfileAssignmentsError::Owner(error)),
        }
    }

    /// Load a bounded, private mapping. A missing mapping is an empty mapping;
    /// malformed or insecure state is an error so the daemon cannot guess.
    pub fn load(path: &Path) -> Result<Self, ProfileAssignmentsError> {
        let Some(parent) = path.parent() else {
            return Err(ProfileAssignmentsError::InsecureDirectory);
        };
        if matches!(fs::symlink_metadata(parent), Err(ref error) if error.kind() == std::io::ErrorKind::NotFound)
        {
            return Ok(Self::default());
        }
        validate_profile_directory(parent)?;
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default())
            }
            Err(error) => return Err(ProfileAssignmentsError::Read(error)),
        };
        if !metadata.file_type().is_file()
            || metadata.file_type().is_symlink()
            || metadata.uid() != rustix::process::geteuid().as_raw()
            || metadata.mode() & 0o777 != 0o600
            || metadata.len() > MAX_ASSIGNMENT_BYTES
        {
            return Err(if metadata.len() > MAX_ASSIGNMENT_BYTES {
                ProfileAssignmentsError::TooLarge
            } else {
                ProfileAssignmentsError::InsecureFile
            });
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path)
            .map_err(ProfileAssignmentsError::Read)?;
        let opened = file.metadata().map_err(ProfileAssignmentsError::Read)?;
        if !opened.file_type().is_file()
            || opened.uid() != rustix::process::geteuid().as_raw()
            || opened.mode() & 0o777 != 0o600
            || opened.len() > MAX_ASSIGNMENT_BYTES
        {
            return Err(ProfileAssignmentsError::InsecureFile);
        }
        let mut source = String::new();
        file.take(MAX_ASSIGNMENT_BYTES + 1)
            .read_to_string(&mut source)
            .map_err(ProfileAssignmentsError::Read)?;
        if source.len() as u64 > MAX_ASSIGNMENT_BYTES {
            return Err(ProfileAssignmentsError::TooLarge);
        }
        let mut assignments: Self = toml::from_str(&source)
            .map_err(|error| ProfileAssignmentsError::Invalid(error.to_string()))?;
        assignments.validate_and_normalize()?;
        Ok(assignments)
    }

    pub fn validate_and_normalize(&mut self) -> Result<(), ProfileAssignmentsError> {
        let mut normalized = BTreeMap::new();
        for (app_id, profile) in std::mem::take(&mut self.applications) {
            let app_id = Self::normalize_application_id(&app_id)?;
            validate_profile_name(&profile)?;
            if normalized.insert(app_id.clone(), profile).is_some() {
                return Err(ProfileAssignmentsError::Invalid(format!(
                    "application ID {app_id} is assigned more than once"
                )));
            }
        }
        self.applications = normalized;
        Ok(())
    }

    pub fn normalize_application_id(app_id: &str) -> Result<String, ProfileAssignmentsError> {
        let normalized = app_id.to_ascii_lowercase();
        if normalized.is_empty()
            || normalized.len() > 255
            || !normalized.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'_' | b'-')
            })
        {
            return Err(ProfileAssignmentsError::Invalid(
                "application IDs must be exact desktop IDs containing only letters, digits, dot, underscore, or hyphen".into(),
            ));
        }
        Ok(normalized)
    }

    pub fn profile_for_app(&self, app_id: Option<&str>) -> Option<&str> {
        let app_id = app_id?;
        // The daemon asks on every input event; normalized IDs are already
        // lowercase, so only allocate when there is something to fold.
        let profile = if app_id.bytes().any(|byte| byte.is_ascii_uppercase()) {
            self.applications.get(&app_id.to_ascii_lowercase())
        } else {
            self.applications.get(app_id)
        };
        profile.map(String::as_str)
    }

    /// Read, change and save the mapping as one serialized update
    /// (WX-1229-09). WayExpand processes (the CLI, and the GUI through it)
    /// hold the same private write lock beside the file as configuration
    /// writers do, so concurrent updates apply one after another instead of
    /// overwriting each other. A file replaced by something that does not
    /// take the lock while the update ran is reported as
    /// [`ProfileAssignmentsError::Conflict`] and not overwritten. `change`
    /// returning an error saves nothing.
    pub fn update<T>(
        path: &Path,
        change: impl FnOnce(&mut Self) -> Result<T, ProfileAssignmentsError>,
    ) -> Result<T, ProfileAssignmentsError> {
        let parent = path
            .parent()
            .ok_or(ProfileAssignmentsError::InsecureDirectory)?;
        validate_profile_directory(parent)?;
        let _lock = crate::config::ConfigWriteLock::acquire(path).map_err(|error| match error {
            crate::ConfigError::Busy { .. } => ProfileAssignmentsError::Busy,
            crate::ConfigError::Read { source, .. } => ProfileAssignmentsError::Write(source),
            // The lock file, not the assignment file, is what failed (an
            // insecure lock file, say): name it so it can be repaired.
            other => ProfileAssignmentsError::Lock(format!(
                "{} ({})",
                other.safe_summary(),
                parent
                    .join(format!(
                        ".{}.wayexpand.lock",
                        path.file_name()
                            .map(|name| name.to_string_lossy())
                            .unwrap_or_default()
                    ))
                    .display()
            )),
        })?;
        let before = assignment_stamp(path)?;
        let mut assignments = Self::load(path)?;
        let result = change(&mut assignments)?;
        if assignment_stamp(path)? != before {
            return Err(ProfileAssignmentsError::Conflict);
        }
        assignments.save(path)?;
        Ok(result)
    }

    /// Write through a private temporary file, then atomically replace the
    /// mapping so the daemon sees either the old or complete new table.
    /// Use [`Self::update`] to change an existing mapping.
    pub fn save(&self, path: &Path) -> Result<(), ProfileAssignmentsError> {
        let mut validated = self.clone();
        validated.validate_and_normalize()?;
        let text = toml::to_string_pretty(&validated)
            .map_err(|error| ProfileAssignmentsError::Invalid(error.to_string()))?;
        if text.len() as u64 > MAX_ASSIGNMENT_BYTES {
            return Err(ProfileAssignmentsError::TooLarge);
        }
        let parent = path
            .parent()
            .ok_or(ProfileAssignmentsError::InsecureDirectory)?;
        validate_profile_directory(parent)?;
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temporary = parent.join(format!(".applications-{}-{nonce}", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)
            .map_err(ProfileAssignmentsError::Write)?;
        // A failed write or rename must not leave the temporary file behind.
        if let Err(error) = file
            .write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .and_then(|()| fs::rename(&temporary, path))
        {
            let _ = fs::remove_file(&temporary);
            return Err(ProfileAssignmentsError::Write(error));
        }
        fs::File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(ProfileAssignmentsError::Write)?;
        Ok(())
    }
}

/// Which library a focused application should be served from. One decision
/// shared by every matcher (the daemon and each IBus input context), so the
/// same focus never selects different libraries in different components.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileSelection<'a> {
    /// The primary library: no assignments exist, or the focused
    /// application has none.
    Base,
    /// The application is assigned to this profile.
    Assigned(&'a str),
    /// Assignments exist but the focused application is not known, so the
    /// right library cannot be chosen. Matching must pause rather than guess
    /// (an assigned application must never get the primary library).
    UnknownApplication,
}

impl ProfileAssignments {
    /// Decide the library for the focused application. `app_id` must come
    /// from authenticated focus (never a window title).
    pub fn select(&self, app_id: Option<&str>) -> ProfileSelection<'_> {
        if self.applications.is_empty() {
            return ProfileSelection::Base;
        }
        match app_id {
            None => ProfileSelection::UnknownApplication,
            Some(app_id) => self
                .profile_for_app(Some(app_id))
                .map_or(ProfileSelection::Base, ProfileSelection::Assigned),
        }
    }
}

/// The identity (device, inode) of a profile library, which must be a
/// regular file of this user opened without following a link
/// (WX-1230E-09, WX-1230F-07). Profiles live in a private directory, and a
/// symbolic link there (to a library elsewhere, perhaps another user's) is
/// refused rather than read or written through. Hard links are not
/// refused: they cannot point outside the file system's own permissions.
/// `O_NONBLOCK` keeps a FIFO from blocking. Loaders compare the identity
/// before and after reading, so a file replaced by another file or a link
/// in between is refused. The read itself reopens the path by name, so a
/// link swapped in and the original moved back between the two checks is
/// not caught; that needs a writer in the private profiles directory.
pub fn profile_member_identity(path: &Path) -> Result<(u64, u64), crate::ConfigError> {
    use std::os::unix::fs::MetadataExt;
    let descriptor = rustix::fs::open(
        path,
        rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::CLOEXEC
            | rustix::fs::OFlags::NONBLOCK
            | rustix::fs::OFlags::NOFOLLOW,
        rustix::fs::Mode::empty(),
    )
    .map_err(|error| {
        if error == rustix::io::Errno::LOOP {
            crate::ConfigError::NotRegular {
                path: path.display().to_string(),
            }
        } else {
            crate::ConfigError::Read {
                path: path.display().to_string(),
                source: error.into(),
            }
        }
    })?;
    let metadata = std::fs::File::from(descriptor)
        .metadata()
        .map_err(|source| crate::ConfigError::Read {
            path: path.display().to_string(),
            source,
        })?;
    if !metadata.file_type().is_file() {
        return Err(crate::ConfigError::NotRegular {
            path: path.display().to_string(),
        });
    }
    let uid = rustix::process::geteuid().as_raw();
    if metadata.uid() != uid {
        return Err(crate::ConfigError::InsecureOwner {
            path: path.display().to_string(),
            uid: metadata.uid(),
        });
    }
    Ok((metadata.dev(), metadata.ino()))
}

/// The file in a profiles directory naming its owner library and active
/// profile.
pub const PROFILE_MARKER_FILE: &str = "active";

/// First line of an owner-bound marker; a marker without it is a legacy
/// one holding only a profile name.
const PROFILE_MARKER_HEADER: &str = "wayexpand-profile-active 1";

/// Owner path plus a profile name, with room to spare; anything longer is
/// not a marker.
pub const MAX_PROFILE_MARKER_BYTES: u64 = 8 * 1024;

/// What a profiles directory's marker records (WX-1231G-01): the library
/// that owns the directory, by its file name beside the directory, and its
/// active profile. The profiles directory is always the configured
/// library's directory plus `profiles/`, so libraries share one exactly
/// when they sit in one directory under different names; the name (not
/// the link target) is what tells them apart, and it survives a symlinked
/// library being replaced or retargeted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileMarker {
    /// The owner's file name; `None` for a legacy marker (a profile name
    /// only, written by an older release), whose owner is unknown.
    pub owner: Option<String>,
    /// The active profile, unvalidated (the caller checks the name);
    /// `None` when no profile is active.
    pub profile: Option<String>,
}

fn marker_field_ok(value: &str) -> bool {
    !value.contains(['\n', '\r'])
}

impl ProfileMarker {
    /// The owner-bound form. Only one with an owner is ever written.
    pub fn encode(&self) -> Option<String> {
        let owner = self.owner.as_deref()?;
        if owner.is_empty() || owner.contains('/') || !marker_field_ok(owner) {
            return None;
        }
        let profile = self.profile.as_deref().unwrap_or("");
        if !marker_field_ok(profile) {
            return None;
        }
        Some(format!(
            "{PROFILE_MARKER_HEADER}\nowner={owner}\nprofile={profile}\n"
        ))
    }

    /// Exactly what `encode` writes, or a legacy name-only marker; any
    /// other shape is refused.
    pub fn decode(text: &str) -> Option<Self> {
        if !text.starts_with(PROFILE_MARKER_HEADER) {
            // Legacy: the whole file is one profile name.
            if text.is_empty() || !marker_field_ok(text) {
                return None;
            }
            return Some(Self {
                owner: None,
                profile: Some(text.to_owned()),
            });
        }
        let rest = text
            .strip_prefix(PROFILE_MARKER_HEADER)?
            .strip_prefix('\n')?
            .strip_suffix('\n')?;
        let mut lines = rest.split('\n');
        let owner = lines.next()?.strip_prefix("owner=")?;
        let profile = lines.next()?.strip_prefix("profile=")?;
        if lines.next().is_some() {
            return None;
        }
        let marker = Self {
            owner: Some(owner.to_owned()),
            profile: (!profile.is_empty()).then(|| profile.to_owned()),
        };
        // Exactly what `encode` writes.
        (marker.encode().as_deref() == Some(text)).then_some(marker)
    }
}

/// The name a marker binds a library to: its file name beside the
/// profiles directory. `None` when it has none that can be recorded.
pub fn profile_owner_name(primary: &Path) -> Option<String> {
    primary
        .file_name()?
        .to_str()
        .filter(|name| !name.is_empty() && marker_field_ok(name))
        .map(str::to_owned)
}

/// Whose a profiles directory is, as seen by `primary`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileOwnership {
    /// `primary`'s: bound to its name, or unbound and taken by it.
    Ours,
    /// Bound to another library: the owner's file name.
    Other(String),
    /// Unbound (a legacy marker or none) with another snippet library
    /// beside `primary`, named here: whose it is cannot be told.
    Unattributed(String),
}

/// Whose `primary`'s profiles directory is (WX-1231G-01). A marker bound
/// to a name decides. An unbound directory (a legacy name-only marker, or
/// none yet) is `primary`'s only when no other file beside it looks like a
/// snippet library; otherwise which library its profiles belong to cannot
/// be told, and only an explicit `profile claim` binds it. The CLI and the
/// running service use this one rule. Err: the marker cannot be read.
pub fn profile_ownership(primary: &Path) -> Result<ProfileOwnership, String> {
    let root = profile_root(primary);
    if matches!(fs::symlink_metadata(&root), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        // No profiles yet: nothing to attribute.
        return Ok(ProfileOwnership::Ours);
    }
    let marker = read_profile_marker(&root.join(PROFILE_MARKER_FILE))?;
    let ours = profile_owner_name(primary);
    match marker.and_then(|marker| marker.owner) {
        Some(owner) if Some(&owner) == ours.as_ref() => Ok(ProfileOwnership::Ours),
        Some(owner) => Ok(ProfileOwnership::Other(owner)),
        // Unbound. A directory holding no profile (just created, or left
        // empty) is nobody's to mix up.
        None if !holds_a_profile(&root) => Ok(ProfileOwnership::Ours),
        None => Ok(match other_snippet_library_beside(primary) {
            None => ProfileOwnership::Ours,
            Some(other) => ProfileOwnership::Unattributed(other),
        }),
    }
}

/// Whether a profiles directory holds any `.toml` file (a profile or the
/// assignments).
fn holds_a_profile(root: &Path) -> bool {
    fs::read_dir(root).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry
                .path()
                .extension()
                .and_then(|extension| extension.to_str())
                == Some("toml")
        })
    })
}

/// The name of another file beside `primary` that is a snippet library,
/// if any (WX-1231G-01): a `.toml` file that parses with snippets or
/// hotkeys, unless it is `primary` itself under another name (a link to
/// it, or its link target) or the target of a profile link. Settings
/// files, notes and files that do not parse are not libraries anyone
/// serves.
pub fn other_snippet_library_beside(primary: &Path) -> Option<String> {
    let directory = primary.parent()?;
    let ours = primary.file_name()?;
    let mut same: Vec<std::path::PathBuf> = fs::canonicalize(primary).into_iter().collect();
    if let Ok(entries) = fs::read_dir(profile_root(primary)) {
        same.extend(
            entries
                .flatten()
                .filter_map(|entry| fs::canonicalize(entry.path()).ok()),
        );
    }
    fs::read_dir(directory).ok()?.flatten().find_map(|entry| {
        let path = entry.path();
        let candidate = entry.file_name() != ours
            && path.extension().and_then(|extension| extension.to_str()) == Some("toml")
            && !fs::canonicalize(&path).is_ok_and(|resolved| same.contains(&resolved))
            && may_be_snippet_library(&path);
        candidate.then(|| entry.file_name().to_string_lossy().into_owned())
    })
}

/// Whether `path` is a regular file of at most 1 MiB that parses as TOML
/// with an `expansion` or `hotkey` key. Opened without blocking.
fn may_be_snippet_library(path: &Path) -> bool {
    const LIMIT: u64 = 1024 * 1024;
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    else {
        // A dangling link or an unreadable file: not a library anyone uses.
        return false;
    };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return false;
    }
    let mut text = String::new();
    if file.take(LIMIT + 1).read_to_string(&mut text).is_err() || text.len() as u64 > LIMIT {
        return false;
    }
    toml::from_str::<toml::Table>(&text).is_ok_and(|table| {
        ["expansion", "hotkey"]
            .iter()
            .any(|key| table.contains_key(*key))
    })
}

/// Read a profiles directory's marker through one descriptor: opened
/// without following links or blocking, checked as a private regular file
/// of this user by that descriptor, and read only up to its bound. `None`
/// when there is no marker. The error is a plain description (no profile
/// content).
pub fn read_profile_marker(path: &Path) -> Result<Option<ProfileMarker>, String> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err("active profile state must be a private user-owned regular file".into())
        }
        Err(error) => return Err(format!("could not open active profile state: {error}")),
    };
    let metadata = file
        .metadata()
        .map_err(|error| format!("could not inspect active profile state: {error}"))?;
    if !metadata.file_type().is_file()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err("active profile state must be a private user-owned regular file".into());
    }
    if metadata.len() > MAX_PROFILE_MARKER_BYTES {
        return Err("active profile state is too large".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_PROFILE_MARKER_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("could not read active profile state: {error}"))?;
    if bytes.len() as u64 > MAX_PROFILE_MARKER_BYTES {
        return Err("active profile state is too large".into());
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| "active profile state is not valid UTF-8".to_owned())?;
    ProfileMarker::decode(&text)
        .map(Some)
        .ok_or_else(|| "active profile state is malformed".to_owned())
}

/// Run `load` on a profile library only while it is a regular file of
/// this user that nothing replaced during the read (WX-1230F-07). A
/// legacy profile's first load migrates its snippet IDs by an atomic
/// replacement, which changes its identity once; so a changed identity is
/// read again, and a read whose identity holds is accepted (WX-1231G-05).
/// A second change is refused as "changed while being read".
pub fn load_profile_member<T, E>(
    path: &Path,
    mut load: impl FnMut() -> Result<T, E>,
) -> Result<T, E>
where
    E: From<crate::ConfigError>,
{
    for _ in 0..2 {
        let before = profile_member_identity(path)?;
        let loaded = load()?;
        if profile_member_identity(path)? == before {
            return Ok(loaded);
        }
    }
    Err(crate::ConfigError::Read {
        path: path.display().to_string(),
        source: std::io::Error::other("profile library changed while being read"),
    }
    .into())
}

/// The private directory holding profiles beside a primary library.
pub fn profile_root(primary: &Path) -> PathBuf {
    primary
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("profiles")
}

/// The application-to-profile assignment file for a primary library.
pub fn profile_assignments_path(primary: &Path) -> PathBuf {
    profile_root(primary).join("applications.toml")
}

/// Exclusive hold on a profiles directory for one whole profile operation
/// (WX-1229C-03): creating, switching or removing a profile, assigning or
/// unassigning an application, or resetting the assignments. The checks an
/// operation makes (a profile exists, is not assigned, is not active) and
/// its writes happen under one hold, so another operation cannot change
/// what was checked in between.
///
/// Lock order: this lock first, then the assignment file's and the
/// library's write locks, which operations take inside it. Nothing takes
/// it while holding those, so the order cannot invert.
pub struct ProfileDirectoryLock {
    _lock: crate::config::ConfigWriteLock,
}

impl ProfileDirectoryLock {
    /// Take the lock on `profile_root` (which must exist), waiting a
    /// bounded time for another operation to finish.
    pub fn acquire(profile_root: &Path) -> Result<Self, ProfileAssignmentsError> {
        validate_profile_directory(profile_root)
            .map_err(|_| ProfileAssignmentsError::InsecureDirectory)?;
        crate::config::ConfigWriteLock::acquire(&profile_root.join("profiles-directory"))
            .map(|lock| Self { _lock: lock })
            .map_err(|error| ProfileAssignmentsError::Lock(error.safe_summary()))
    }
}

/// How to recover from an assignment file that cannot be loaded, decided
/// without loading it (WX-1229B-06).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssignmentRecovery {
    /// No assignment file: nothing to recover.
    Missing,
    /// The file loads: change it with `assign-app` / `unassign-app`.
    Valid,
    /// The profiles directory is not a private user-owned directory; this
    /// command names the repair (no file is moved).
    RepairDirectory(String),
    /// The file is a regular file with the wrong owner or mode; this
    /// command names the repair (no file is moved).
    RepairPermissions(String),
    /// The content cannot be used (invalid, too large, or not a regular
    /// file): set it aside to start from no assignments.
    SetAside(String),
}

impl ProfileAssignments {
    /// Classify why `path` cannot be loaded, reading nothing but metadata
    /// and the bounded loader's own verdict.
    pub fn recovery(path: &Path) -> AssignmentRecovery {
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return AssignmentRecovery::Missing;
            }
            Err(error) => {
                return AssignmentRecovery::RepairPermissions(format!(
                    "{} cannot be inspected ({}); check its permissions",
                    path.display(),
                    error.kind()
                ));
            }
        };
        if validate_profile_directory(parent).is_err() {
            return AssignmentRecovery::RepairDirectory(format!(
                "make {} a private directory you own: `chmod 700 {}` (and `chown \"$USER\" {}` if another user owns it)",
                parent.display(),
                parent.display(),
                parent.display()
            ));
        }
        if metadata.file_type().is_file()
            && (metadata.uid() != rustix::process::geteuid().as_raw()
                || metadata.mode() & 0o777 != 0o600)
        {
            return AssignmentRecovery::RepairPermissions(format!(
                "make {} private: `chmod 600 {}` (and `chown \"$USER\" {}` if another user owns it)",
                path.display(),
                path.display(),
                path.display()
            ));
        }
        match Self::load(path) {
            Ok(_) => AssignmentRecovery::Valid,
            Err(error) => AssignmentRecovery::SetAside(error.safe_summary()),
        }
    }

    /// Whether a moved-aside assignment file is really a snippet library (an
    /// older release let `profile create applications` write one here), so
    /// recovery can say where its snippets went. Inspection never blocks or
    /// follows links: the file is opened once with `O_NOFOLLOW|O_NONBLOCK`,
    /// must be a regular file by its descriptor, and is read only up to the
    /// configuration size limit. Anything else (a FIFO, a symlink, a device,
    /// an oversized or non-UTF-8 file, unparsable TOML) answers `false`; the
    /// file is never modified (WX-1229D-02, WX-1229D-03).
    pub fn holds_snippet_library(path: &Path) -> bool {
        let Ok(file) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path)
        else {
            return false;
        };
        let limit = crate::limits::MAX_CONFIG_BYTES as u64;
        match file.metadata() {
            Ok(opened) if opened.file_type().is_file() && opened.len() <= limit => {}
            _ => return false,
        }
        let mut bytes = Vec::new();
        if file.take(limit + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 > limit {
            return false;
        }
        std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| crate::Config::parse(text).ok())
            .is_some_and(|config| !config.expansion.is_empty() || !config.hotkey.is_empty())
    }

    /// Move an unusable assignment file aside to `applications.toml.broken-
    /// <seconds>` beside it (nothing is deleted), leaving no assignments.
    /// Refuses unless [`Self::recovery`] says the file must be set aside.
    pub fn set_aside(path: &Path) -> Result<PathBuf, ProfileAssignmentsError> {
        if !matches!(Self::recovery(path), AssignmentRecovery::SetAside(_)) {
            return Err(ProfileAssignmentsError::Invalid(
                "the assignment file does not need to be set aside".into(),
            ));
        }
        let parent = path
            .parent()
            .ok_or(ProfileAssignmentsError::InsecureDirectory)?;
        // The assignment writers take the same lock. Classify again under
        // it: a reset that waited while another reset moved the file and
        // `assign-app` wrote a valid one must not move that one.
        let _lock = crate::config::ConfigWriteLock::acquire(path)
            .map_err(|error| ProfileAssignmentsError::Lock(error.safe_summary()))?;
        if !matches!(Self::recovery(path), AssignmentRecovery::SetAside(_)) {
            return Err(ProfileAssignmentsError::Invalid(
                "the assignment file changed and no longer needs to be set aside".into(),
            ));
        }
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "applications.toml".into());
        let mut backup = parent.join(format!("{name}.broken-{seconds}"));
        let mut suffix = 1;
        while fs::symlink_metadata(&backup).is_ok() {
            backup = parent.join(format!("{name}.broken-{seconds}-{suffix}"));
            suffix += 1;
        }
        // rename moves a symlink itself, never its target.
        fs::rename(path, &backup).map_err(ProfileAssignmentsError::Write)?;
        fs::File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(ProfileAssignmentsError::Write)?;
        Ok(backup)
    }
}

/// The library a profile is served from: the primary library itself, or
/// `profiles/<name>.toml` beside it.
pub fn profile_library_path(primary: &Path, profile: Option<&str>) -> PathBuf {
    match profile {
        None => primary.to_path_buf(),
        Some(name) => profile_root(primary).join(format!("{name}.toml")),
    }
}

/// Whether `active` already equals `profile_library_path(primary, profile)`,
/// decided component by component so a per-event check never allocates.
pub fn is_profile_library_path(active: &Path, primary: &Path, profile: Option<&str>) -> bool {
    let Some(name) = profile else {
        return active == primary;
    };
    let directory = active.parent();
    active
        .extension()
        .is_some_and(|extension| extension == "toml")
        && active.file_stem().is_some_and(|stem| stem == name)
        && directory
            .and_then(Path::file_name)
            .is_some_and(|directory| directory == "profiles")
        && directory.and_then(Path::parent)
            == Some(primary.parent().unwrap_or_else(|| Path::new(".")))
}

/// Names a profile can never have, because `profiles/<name>.toml` is
/// internal metadata: `applications.toml` holds the application
/// assignments (WX-1229C-02).
pub const RESERVED_PROFILE_NAMES: &[&str] = &["applications"];

/// Why `name` cannot name a profile, if it cannot. The one rule for every
/// component: profile names are path components of `profiles/<name>.toml`.
pub fn profile_name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty()
        || name.len() > 32
        || !name.as_bytes()[0].is_ascii_lowercase()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Some("profile names must start with a lowercase letter and contain only lowercase letters, digits, or hyphens (max 32 characters)");
    }
    if RESERVED_PROFILE_NAMES.contains(&name) {
        return Some("this profile name is reserved: profiles/applications.toml holds the application assignments");
    }
    None
}

/// Whether `path` is a profile library inside a profiles directory, by
/// file name: `<valid name>.toml`, never internal metadata.
pub fn is_profile_library_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "toml")
        && path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| profile_name_problem(stem).is_none())
}

fn validate_profile_name(name: &str) -> Result<(), ProfileAssignmentsError> {
    match profile_name_problem(name) {
        Some(problem) => Err(ProfileAssignmentsError::Invalid(problem.into())),
        None => Ok(()),
    }
}

fn validate_profile_directory(path: &Path) -> Result<(), ProfileAssignmentsError> {
    let metadata = fs::symlink_metadata(path).map_err(ProfileAssignmentsError::Read)?;
    if !metadata.file_type().is_dir()
        || metadata.file_type().is_symlink()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o777 != 0o700
    {
        return Err(ProfileAssignmentsError::InsecureDirectory);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{profile_member_identity, InstallationSettings};

    /// `profile switch` keeps the primary's installation settings: they
    /// replace the profile's in its text, a key the primary leaves unset is
    /// removed, and everything else is kept as written.
    /// WX-1231G-01: which files beside a library may be another library,
    /// and that a library without a profiles directory is never
    /// unattributed.
    #[test]
    fn other_libraries_beside_are_told_by_their_keys() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::short_temp_dir().join(format!(
            "wx-profile-beside-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let primary = dir.join("expansions.toml");
        std::fs::write(&primary, "").unwrap();
        std::fs::write(dir.join("broker.toml"), "[broker]\nstrict_env = true\n").unwrap();
        std::fs::write(dir.join("gui-setup.toml"), "route = \"x\"\n").unwrap();
        std::fs::write(dir.join("notes.txt"), "[[expansion]]\n").unwrap();
        std::fs::write(dir.join("settings.toml"), "[settings]\n").unwrap();
        std::fs::write(dir.join("broken.toml"), "[[expansion]]\nnot = [valid").unwrap();
        assert_eq!(super::other_snippet_library_beside(&primary), None);
        for (name, text) in [
            ("spaced.toml", "[[ expansion ]]\ntrigger = \"a\"\n"),
            ("inline.toml", "expansion = [{ trigger = \"a\" }]\n"),
            ("keys.toml", "[[hotkey]]\n"),
        ] {
            let path = dir.join(name);
            std::fs::write(&path, text).unwrap();
            assert_eq!(
                super::other_snippet_library_beside(&primary).as_deref(),
                Some(name),
                "{name}"
            );
            std::fs::remove_file(path).unwrap();
        }
        // No profiles directory: ours, whatever is beside.
        std::fs::write(dir.join("work.toml"), "[[expansion]]\n").unwrap();
        assert_eq!(
            super::profile_ownership(&primary).unwrap(),
            super::ProfileOwnership::Ours
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_switched_profile_keeps_the_installation_settings() {
        let loaded = |text: &str| crate::LoadedConfig::from_text(text.to_owned()).unwrap();
        let primary = loaded(
            "[settings]\nibus_terminal_preedit = true\nterminal_apps = [\"org.kde.konsole\"]\nmax_buffer_chars = 64\n",
        );
        let profile = loaded(
            "# my work profile\n[settings]\nibus_terminal_preedit = false # old\nterminal_paste = \"always\"\nmax_buffer_chars = 96\n\n[[expansion]]\nid = \"3f0c1d9e-2f43-4b55-9a77-1c2d3e4f5a6b\"\ntrigger = \";w\"\nreplacement = \"Work\"\n",
        );
        let carried = InstallationSettings::carry_into(&profile, &primary).unwrap();
        let settings = &carried.config.settings;
        assert!(settings.ibus_terminal_preedit);
        assert_eq!(settings.terminal_apps, ["org.kde.konsole"]);
        // Unset in the primary: removed, so the default applies.
        assert_eq!(settings.terminal_paste, crate::TerminalPaste::default());
        assert!(!carried.source().contains("terminal_paste"));
        // The library's own settings, snippets and comments stay.
        assert_eq!(settings.max_buffer_chars, 96);
        assert_eq!(carried.config.expansion.len(), 1);
        assert!(carried.source().starts_with("# my work profile\n"));

        // Nothing to change: the text is kept byte for byte.
        let same = loaded("[settings]\nibus_terminal_preedit = true\nterminal_apps = [\"org.kde.konsole\"]\n# note\n");
        let kept = InstallationSettings::carry_into(&same, &primary).unwrap();
        assert_eq!(kept.source(), same.source());

        // A profile without a settings table gets one when needed.
        let bare = loaded("");
        let carried = InstallationSettings::carry_into(&bare, &primary).unwrap();
        assert!(carried.config.settings.ibus_terminal_preedit);
    }

    /// WX-1229D-05: carrying installation settings yields valid TOML for
    /// every layout of the profile's and the primary's settings, and keeps
    /// the profile's snippets (including legacy ones without IDs).
    #[test]
    fn carried_settings_are_valid_toml_for_every_layout() {
        let loaded = |text: &str| crate::LoadedConfig::from_text(text.to_owned()).unwrap();
        let commented = loaded(
            "[settings]\nibus_terminal_preedit = true # chosen by setup\nterminal_apps = [\n  \"org.kde.konsole\", # KDE\n  \"org.gnome.Ptyxis\",\n]\n",
        );
        let inline_primary = loaded(
            "settings = { ibus_terminal_preedit = true, terminal_apps = [\"org.kde.konsole\", \"org.gnome.Ptyxis\"] }\n",
        );
        let dotted_primary = loaded(
            "settings.ibus_terminal_preedit = true\nsettings.terminal_apps = [\"org.kde.konsole\", \"org.gnome.Ptyxis\"]\n",
        );
        let snippets = "[[expansion]]\ntrigger = \";w\"\nreplacement = \"Work\"\n";
        let profiles = [
            format!(
                "settings = {{ max_buffer_chars = 96, terminal_paste = \"always\" }}\n{snippets}"
            ),
            format!("[settings]\nmax_buffer_chars = 96 # mine\n\n{snippets}"),
            format!("settings.max_buffer_chars = 96\n{snippets}"),
            snippets.to_owned(),
            String::new(),
        ];
        for primary in [&commented, &inline_primary, &dotted_primary] {
            for profile in &profiles {
                let carried = InstallationSettings::carry_into(&loaded(profile), primary)
                    .unwrap_or_else(|error| {
                        panic!(
                            "{profile:?} from {:?}: {}",
                            primary.source(),
                            error.safe_summary()
                        )
                    });
                // The result parses on its own, as the switch will save it.
                let reparsed = crate::LoadedConfig::from_text(carried.source().to_owned())
                    .unwrap_or_else(|error| {
                        panic!("{}: {}", carried.source(), error.safe_summary())
                    });
                let settings = &reparsed.config.settings;
                assert!(settings.ibus_terminal_preedit, "{}", carried.source());
                assert_eq!(
                    settings.terminal_apps,
                    ["org.kde.konsole", "org.gnome.Ptyxis"],
                    "{}",
                    carried.source()
                );
                assert_eq!(settings.terminal_paste, crate::TerminalPaste::default());
                if profile.contains("96") {
                    assert_eq!(settings.max_buffer_chars, 96, "{}", carried.source());
                }
                assert_eq!(
                    reparsed.config.expansion.len(),
                    usize::from(profile.contains("[[expansion]]")),
                    "{}",
                    carried.source()
                );
            }
        }
    }

    /// Every `[settings]` field is classified: a new field fails to build
    /// here until it is listed as installation-wide (copied by
    /// `InstallationSettings`) or as the library's own (WX-1229C-05).
    #[test]
    fn every_setting_is_classified_for_profiles() {
        let mut primary = crate::Settings {
            ibus_terminal_preedit: true,
            ibus_preedit_without_surrounding: true,
            terminal_apps: vec!["org.kde.konsole".into()],
            terminal_paste: crate::TerminalPaste::Always,
            ..crate::Settings::default()
        };
        primary.max_buffer_chars = 64;
        let mut profile = crate::Settings {
            max_buffer_chars: 96,
            ..crate::Settings::default()
        };
        InstallationSettings::of(&primary).apply_to(&mut profile);
        let crate::Settings {
            // The library's own.
            max_buffer_chars,
            undo_chord: _,
            template_env: _,
            allow_clipboard: _,
            clipboard_mode: _,
            disabled_groups: _,
            // Installation-wide.
            font_scale: _,
            libei_token_persistence: _,
            fcitx5_direct_commit: _,
            usage_stats: _,
            compatibility_mode: _,
            keystroke_max_chars: _,
            ibus_commit_max_chars: _,
            terminal_apps,
            raw_capture_apps: _,
            raw_capture_fallback_enabled: _,
            terminal_paste,
            terminal_paste_allow_clipboard_loss: _,
            terminal_paste_allow_multiline_typing: _,
            terminal_paste_selection: _,
            refusal_notifications: _,
            ibus_terminal_preedit,
            ibus_preedit_without_surrounding,
        } = profile;
        assert_eq!(max_buffer_chars, 96);
        assert!(ibus_terminal_preedit);
        assert!(ibus_preedit_without_surrounding);
        assert_eq!(terminal_apps, ["org.kde.konsole"]);
        assert_eq!(terminal_paste, crate::TerminalPaste::Always);
    }

    use super::ProfileAssignments;
    use std::{
        collections::BTreeMap,
        os::unix::fs::{symlink, MetadataExt, PermissionsExt},
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn private_directory() -> PathBuf {
        static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-profile-assignments-{}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        directory
    }

    /// WX-1229D-02/03: inspecting a moved-aside file recognizes a snippet
    /// library (snippets or hotkeys only), never blocks on a FIFO, never
    /// follows a link, rejects oversized and non-UTF-8 files, and leaves the
    /// file unchanged.
    #[test]
    fn inspecting_a_moved_aside_file_is_bounded_and_never_follows_links() {
        let directory = private_directory();
        let write = |name: &str, bytes: &[u8]| {
            let path = directory.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let snippets = write(
            "snippets",
            b"[[expansion]]\ntrigger = ';sig'\nreplacement = 'Best'\n",
        );
        let hotkeys = write(
            "hotkeys",
            b"[[hotkey]]\nchord = 'Ctrl+Alt+T'\ncommand = { program = 'konsole' }\n",
        );
        let assignments = write("assignments", b"[applications]\n'org.example' = 'work'\n");
        let malformed = write("malformed", b"[[expansion]\ntrigger = \n");
        let not_utf8 = write(
            "not-utf8",
            b"[[expansion]]\ntrigger = ';\xff'\nreplacement = 'x'\n",
        );
        let oversized = directory.join("oversized");
        std::fs::File::create(&oversized)
            .unwrap()
            .set_len(crate::limits::MAX_CONFIG_BYTES as u64 + 1)
            .unwrap();
        let fifo = directory.join("fifo");
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            &fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
        )
        .unwrap();
        let link_to_file = directory.join("link-to-file");
        std::os::unix::fs::symlink(&snippets, &link_to_file).unwrap();
        let link_to_fifo = directory.join("link-to-fifo");
        std::os::unix::fs::symlink(&fifo, &link_to_fifo).unwrap();

        let before = std::fs::read(&snippets).unwrap();
        assert!(ProfileAssignments::holds_snippet_library(&snippets));
        assert!(ProfileAssignments::holds_snippet_library(&hotkeys));
        assert_eq!(std::fs::read(&snippets).unwrap(), before);
        for path in [
            &assignments,
            &malformed,
            &not_utf8,
            &oversized,
            &fifo,
            &link_to_file,
            &link_to_fifo,
            &directory,
            &directory.join("missing"),
        ] {
            assert!(
                !ProfileAssignments::holds_snippet_library(path),
                "{}",
                path.display()
            );
        }
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn assignments_normalize_ids_and_round_trip_with_private_permissions() {
        let directory = private_directory();
        let path = directory.join("applications.toml");
        let mut assignments = ProfileAssignments {
            applications: BTreeMap::from([("org.KDE.Konsole".into(), "work".into())]),
        };
        assignments.validate_and_normalize().unwrap();
        assert_eq!(
            assignments.profile_for_app(Some("ORG.KDE.KONSOLE")),
            Some("work")
        );
        assignments.save(&path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert_eq!(ProfileAssignments::load(&path).unwrap(), assignments);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn assignments_reject_patterns_bad_profiles_and_symlink_files() {
        let mut assignments = ProfileAssignments {
            applications: BTreeMap::from([("org.*".into(), "work".into())]),
        };
        assert!(assignments.validate_and_normalize().is_err());
        let mut assignments = ProfileAssignments {
            applications: BTreeMap::from([("org.example.app".into(), "../work".into())]),
        };
        assert!(assignments.validate_and_normalize().is_err());

        let directory = private_directory();
        let target = directory.join("target.toml");
        std::fs::write(&target, "[applications]\n\"org.example.app\" = \"work\"\n").unwrap();
        let path = directory.join("applications.toml");
        symlink(target, &path).unwrap();
        assert!(ProfileAssignments::load(&path).is_err());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn missing_assignments_are_empty_but_missing_profile_directory_is_safe() {
        let directory = private_directory();
        let missing = directory.join("profiles").join("applications.toml");
        assert_eq!(
            ProfileAssignments::load(&missing).unwrap(),
            ProfileAssignments::default()
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    fn names(directory: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// WX-1229-09: an update that starts while another is between its read
    /// and its save is applied after it, so neither assignment is lost.
    #[test]
    fn concurrent_updates_are_serialized_and_none_is_lost() {
        use std::sync::{mpsc, Arc};
        let directory = Arc::new(private_directory());
        let path = directory.join("applications.toml");
        ProfileAssignments::default().save(&path).unwrap();
        ProfileAssignments::update(&path, |assignments| {
            assignments
                .applications
                .insert("org.example.leaving".into(), "work".into());
            Ok(())
        })
        .unwrap();

        let (inside, entered) = mpsc::channel();
        let (release, wait) = mpsc::channel::<()>();
        let first = {
            let path = path.clone();
            std::thread::spawn(move || {
                ProfileAssignments::update(&path, |assignments| {
                    // Hold the update open after reading, as a slow writer.
                    inside.send(()).unwrap();
                    wait.recv().unwrap();
                    assignments
                        .applications
                        .insert("org.example.first".into(), "work".into());
                    Ok(())
                })
            })
        };
        entered.recv().unwrap();
        let second = {
            let path = path.clone();
            std::thread::spawn(move || {
                ProfileAssignments::update(&path, |assignments| {
                    assignments
                        .applications
                        .insert("org.example.second".into(), "personal".into());
                    // Concurrent unassignment of another application.
                    assignments.applications.remove("org.example.leaving");
                    Ok(())
                })
            })
        };
        // Give the second update time to reach the lock; it must wait.
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert_eq!(
            ProfileAssignments::load(&path).unwrap().applications.len(),
            1,
            "the second update did not wait for the first"
        );
        release.send(()).unwrap();
        first.join().unwrap().unwrap();
        second.join().unwrap().unwrap();

        let saved = ProfileAssignments::load(&path).unwrap();
        assert_eq!(
            saved.profile_for_app(Some("org.example.first")),
            Some("work")
        );
        assert_eq!(
            saved.profile_for_app(Some("org.example.second")),
            Some("personal")
        );
        assert_eq!(saved.profile_for_app(Some("org.example.leaving")), None);
        // Only the mapping and the private lock remain.
        assert_eq!(
            names(&directory),
            [".applications.toml.wayexpand.lock", "applications.toml"]
        );
        let lock = directory.join(".applications.toml.wayexpand.lock");
        assert_eq!(std::fs::metadata(lock).unwrap().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(&*directory).unwrap();
    }

    /// A writer that does not take the lock replaced the file during the
    /// update: report a conflict and keep its version.
    #[test]
    fn an_external_change_during_an_update_is_a_conflict() {
        let directory = private_directory();
        let path = directory.join("applications.toml");
        ProfileAssignments::default().save(&path).unwrap();
        let error = ProfileAssignments::update(&path, |assignments| {
            assignments
                .applications
                .insert("org.example.mine".into(), "work".into());
            let mut external = ProfileAssignments::default();
            external
                .applications
                .insert("org.example.theirs".into(), "personal".into());
            std::thread::sleep(std::time::Duration::from_millis(5));
            external.save(&path).unwrap();
            Ok(())
        })
        .unwrap_err();
        assert!(matches!(error, super::ProfileAssignmentsError::Conflict));
        let saved = ProfileAssignments::load(&path).unwrap();
        assert_eq!(
            saved.profile_for_app(Some("org.example.theirs")),
            Some("personal")
        );
        assert_eq!(saved.profile_for_app(Some("org.example.mine")), None);

        // A change that fails saves nothing.
        let error = ProfileAssignments::update(&path, |assignments| {
            assignments.applications.clear();
            Err::<(), _>(super::ProfileAssignmentsError::Invalid("refused".into()))
        })
        .unwrap_err();
        assert!(matches!(error, super::ProfileAssignmentsError::Invalid(_)));
        assert_eq!(ProfileAssignments::load(&path).unwrap(), saved);
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// A commit that fails leaves the old mapping and no temporary file.
    #[test]
    fn a_failed_commit_leaves_no_temporary_file() {
        let directory = private_directory();
        // The mapping's path is taken by a directory, so the final rename
        // fails after the temporary file was written.
        let path = directory.join("applications.toml");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("keep"), "").unwrap();
        let mut assignments = ProfileAssignments::default();
        assignments
            .applications
            .insert("org.example.app".into(), "work".into());
        assert!(matches!(
            assignments.save(&path),
            Err(super::ProfileAssignmentsError::Write(_))
        ));
        assert_eq!(names(&directory), ["applications.toml"]);
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// An insecure lock file is named as the problem, not the (healthy)
    /// assignment file.
    #[test]
    fn an_insecure_lock_file_is_reported_as_the_lock() {
        let directory = private_directory();
        let path = directory.join("applications.toml");
        let lock = directory.join(".applications.toml.wayexpand.lock");
        std::fs::write(&lock, "").unwrap();
        std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o644)).unwrap();
        let error = ProfileAssignments::update(&path, |_| Ok(())).unwrap_err();
        assert!(
            matches!(&error, super::ProfileAssignmentsError::Lock(detail)
                if detail.contains(".applications.toml.wayexpand.lock")),
            "{error}"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// Status and readiness output never carries application IDs.
    #[test]
    fn the_safe_summary_of_invalid_assignments_names_no_application() {
        let error =
            super::ProfileAssignmentsError::Invalid("org.secret.app is assigned twice".into());
        assert!(error.to_string().contains("org.secret.app"));
        assert!(!error.safe_summary().contains("org.secret.app"));
    }

    /// WX-1229B-06: recovery never depends on the broken file loading.
    #[test]
    fn an_unloadable_assignment_file_has_a_recovery_that_does_not_load_it() {
        use super::AssignmentRecovery;
        let directory = private_directory();
        let path = directory.join("applications.toml");
        assert_eq!(
            ProfileAssignments::recovery(&path),
            AssignmentRecovery::Missing
        );

        std::fs::write(&path, "[applications]\n\"org.example.app\" = \"work\"\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            ProfileAssignments::recovery(&path),
            AssignmentRecovery::Valid
        );
        // A valid file is never moved.
        assert!(ProfileAssignments::set_aside(&path).is_err());
        assert!(path.exists());

        // Wrong mode: a permission repair, not a move.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            ProfileAssignments::recovery(&path),
            AssignmentRecovery::RepairPermissions(_)
        ));
        assert!(ProfileAssignments::set_aside(&path).is_err());

        // Invalid content: set aside, kept byte for byte, assignments empty.
        let broken = "[applications\nnot toml";
        std::fs::write(&path, broken).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(
            ProfileAssignments::recovery(&path),
            AssignmentRecovery::SetAside(_)
        ));
        let backup = ProfileAssignments::set_aside(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), broken);
        assert!(!path.exists());
        assert!(ProfileAssignments::load(&path)
            .unwrap()
            .applications
            .is_empty());

        // A symlink in its place is moved itself; its target is untouched.
        let target = directory.join("elsewhere");
        std::fs::write(&target, "kept").unwrap();
        symlink(&target, &path).unwrap();
        let backup = ProfileAssignments::set_aside(&path).unwrap();
        assert!(std::fs::symlink_metadata(&backup)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "kept");

        // An insecure directory is named, nothing is moved.
        std::fs::write(&path, broken).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(
            ProfileAssignments::recovery(&path),
            AssignmentRecovery::RepairDirectory(_)
        ));
        assert!(ProfileAssignments::set_aside(&path).is_err());
        assert!(path.exists());
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    /// WX-1231G-05: a legacy profile (snippets without IDs) is migrated by
    /// an atomic replacement at its first load, which changes its identity
    /// once; the member load accepts the re-read, and still refuses a file
    /// that keeps changing.
    #[test]
    fn a_legacy_profile_member_loads_despite_its_id_migration() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::short_temp_dir().join(format!(
            "wx-profile-legacy-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let file = dir.join("work.toml");
        std::fs::write(
            &file,
            "[[expansion]]\ntrigger = \";w\"\nreplacement = \"W\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let before = profile_member_identity(&file).unwrap();
        let store = super::load_profile_member(&file, || crate::ConfigStore::load(&file))
            .expect("a migrated legacy profile loads");
        assert_ne!(profile_member_identity(&file).unwrap(), before, "migrated");
        assert!(std::fs::read_to_string(&file).unwrap().contains("id"));
        assert!(!store.snapshot().config.expansion.is_empty());
        // A file replaced at every read is refused.
        let mut round = 0;
        let error = super::load_profile_member(&file, || {
            round += 1;
            let next = dir.join(format!("next-{round}.toml"));
            std::fs::write(&next, "").unwrap();
            std::fs::rename(&next, &file).unwrap();
            Ok::<(), crate::ConfigError>(())
        })
        .unwrap_err();
        assert!(
            error.to_string().contains("changed while being read"),
            "{error}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn profile_members_are_regular_files_never_followed_links() {
        let dir = crate::short_temp_dir().join(format!(
            "wx-profile-member-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("work.toml");
        std::fs::write(&file, "").unwrap();
        let identity = profile_member_identity(&file).unwrap();
        assert_eq!(profile_member_identity(&file).unwrap(), identity);
        let link = dir.join("linked.toml");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(matches!(
            profile_member_identity(&link),
            Err(crate::ConfigError::NotRegular { .. })
        ));
        let dangling = dir.join("dangling.toml");
        std::os::unix::fs::symlink(dir.join("missing"), &dangling).unwrap();
        assert!(profile_member_identity(&dangling).is_err());
        assert!(matches!(
            profile_member_identity(&dir),
            Err(crate::ConfigError::NotRegular { .. })
        ));
        let fifo = dir.join("fifo.toml");
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &fifo,
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        assert!(matches!(
            profile_member_identity(&fifo),
            Err(crate::ConfigError::NotRegular { .. })
        ));
        // A hard link is the same file: allowed, with the same identity.
        let hard = dir.join("hard.toml");
        std::fs::hard_link(&file, &hard).unwrap();
        assert_eq!(profile_member_identity(&hard).unwrap(), identity);
        assert!(profile_member_identity(&dir.join("absent.toml")).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
