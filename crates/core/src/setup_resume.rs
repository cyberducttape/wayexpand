//! Small, content-free continuation marker for setup that spans a desktop login.

use std::{error::Error, fmt};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const GNOME_IBUS_RESUME_MARKER: &str = "setup-resume-gnome-ibus";
/// v4 markers live in the account's state directory, bind one configuration
/// (`config_sha256=`) and carry a transaction id (`transaction=`). v2 and v3
/// markers sat next to the configuration and are never resumed.
const MARKER_VERSION: &str = "wayexpand-setup-resume-v4";
const CONFIG_PREFIX: &str = "config_sha256=";
const TRANSACTION_PREFIX: &str = "transaction=";
const MAX_RESUME_AGE_SECS: u64 = 14 * 24 * 60 * 60;
/// Markers are a few hundred bytes; anything larger is not one.
const MAX_MARKER_BYTES: u64 = 4096;
static TEMPORARY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum SetupResumeError {
    NotCommitted(std::io::Error),
    DurabilityUncertain(std::io::Error),
}

impl SetupResumeError {
    pub fn marker_is_visible(&self) -> bool {
        matches!(self, Self::DurabilityUncertain(_))
    }

    fn kind(&self) -> std::io::ErrorKind {
        match self {
            Self::NotCommitted(error) | Self::DurabilityUncertain(error) => error.kind(),
        }
    }
}

impl fmt::Display for SetupResumeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotCommitted(error) => write!(formatter, "setup continuation was not saved: {error}"),
            Self::DurabilityUncertain(error) => write!(
                formatter,
                "setup continuation was written, but its directory entry could not be synchronized; durability is uncertain: {error}"
            ),
        }
    }
}

impl Error for SetupResumeError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::NotCommitted(error) | Self::DurabilityUncertain(error) => Some(error),
        }
    }
}

/// The configuration a continuation belongs to: the file a path names,
/// with every symbolic link resolved, so any path to one file is one
/// configuration and two files are two, wherever the paths live. The
/// identity does not change when the file comes into existence: a dangling
/// link (or chain) is followed to its target, and a path under missing
/// directories is named through its deepest existing ancestor. Computed
/// once per operation and shared by the resume marker and the login entry.
struct ConfigIdentity {
    /// The resolved path.
    path: PathBuf,
    /// SHA-256 of the resolved path, as lowercase hex.
    digest: String,
}

impl ConfigIdentity {
    fn of(config_path: &Path) -> Self {
        let path = resolve_config_path(config_path);
        use sha2::{Digest, Sha256};
        use std::os::unix::ffi::OsStrExt;
        let digest = Sha256::digest(path.as_os_str().as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Self { path, digest }
    }

    /// The configuration's own marker in the account's state directory,
    /// named after its identity: every path to one configuration finds the
    /// same marker, no two configurations share one, and a read-only or
    /// shared configuration directory is never written to.
    fn marker_path(&self) -> Option<PathBuf> {
        marker_directory()
            .map(|dir| dir.join(format!("{GNOME_IBUS_RESUME_MARKER}-{}", &self.digest[..32])))
    }
}

/// The kernel's own limit on symbolic links followed for one lookup.
const MAX_SYMLINK_HOPS: usize = 40;

/// `path` with symbolic links resolved, as [`fs::canonicalize`] gives it
/// once everything exists, and the same before: a configuration's identity
/// must not change when its file, its directory or a link's missing target
/// appears later.
///
/// Resolution walks the path one component at a time, as the kernel does.
/// Every symbolic link is followed wherever it sits, dangling or not,
/// relative to the directory holding it or absolute; `..` applies to the
/// resolved prefix; components that do not exist yet are kept as written.
/// More than [`MAX_SYMLINK_HOPS`] links (a loop) gives up resolving and keeps
/// the lexically normalised absolute path, which stays the same for as long
/// as the loop does.
fn resolve_config_path(path: &Path) -> PathBuf {
    use std::collections::VecDeque;
    use std::ffi::OsString;
    use std::path::Component;

    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut pending: VecDeque<OsString> = VecDeque::new();
    let push_components = |pending: &mut VecDeque<OsString>, path: &Path, front: bool| {
        let parts: Vec<OsString> = path
            .components()
            .filter_map(|component| match component {
                Component::Normal(name) => Some(name.to_os_string()),
                Component::ParentDir => Some(OsString::from("..")),
                Component::RootDir | Component::CurDir | Component::Prefix(_) => None,
            })
            .collect();
        if front {
            for part in parts.into_iter().rev() {
                pending.push_front(part);
            }
        } else {
            pending.extend(parts);
        }
    };
    push_components(&mut pending, &absolute, false);

    let mut resolved = PathBuf::from("/");
    let mut hops = 0;
    while let Some(name) = pending.pop_front() {
        if name == ".." {
            resolved.pop();
            continue;
        }
        let candidate = resolved.join(&name);
        let is_link = fs::symlink_metadata(&candidate)
            .is_ok_and(|metadata| metadata.file_type().is_symlink());
        if !is_link {
            // An existing file or directory, or one that does not exist yet.
            resolved = candidate;
            continue;
        }
        hops += 1;
        let target = match fs::read_link(&candidate) {
            Ok(target) if hops <= MAX_SYMLINK_HOPS => target,
            _ => return lexically_normal(&absolute),
        };
        if target.is_absolute() {
            resolved = PathBuf::from("/");
        }
        push_components(&mut pending, &target, true);
    }
    resolved
}

/// `path` with `.` and `..` removed without consulting the filesystem.
fn lexically_normal(path: &Path) -> PathBuf {
    let mut normal = PathBuf::from("/");
    for component in path.components() {
        match component {
            std::path::Component::Normal(name) => normal.push(name),
            std::path::Component::ParentDir => {
                normal.pop();
            }
            _ => {}
        }
    }
    normal
}

/// `~/.local/state/wayexpand/setup-resume`, from the account's home in the
/// password database: setup from a terminal, the GUI started by the login
/// entry and systemd services may see different `XDG_STATE_HOME` values, but
/// must all find the same marker (as for the configuration fingerprint key).
fn marker_directory() -> Option<PathBuf> {
    #[cfg(test)]
    {
        Some(std::env::temp_dir().join(format!(
            "wayexpand-test-state-{}/setup-resume",
            std::process::id()
        )))
    }
    #[cfg(not(test))]
    {
        crate::config_identity::passwd_database_home()
            .map(|home| home.join(".local/state/wayexpand/setup-resume"))
    }
}

fn no_state_directory() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "could not resolve this account's home directory for the setup continuation",
    )
}

fn marker_path(config_path: &Path) -> Option<PathBuf> {
    ConfigIdentity::of(config_path).marker_path()
}

/// Markers earlier versions kept next to the configuration: v2 shared by
/// the directory, v3 per configuration. Neither is resumed.
fn legacy_marker_paths(config_path: &Path, identity: &ConfigIdentity) -> Vec<PathBuf> {
    let mut paths = vec![
        directory_of(config_path).join(GNOME_IBUS_RESUME_MARKER),
        directory_of(&identity.path).join(GNOME_IBUS_RESUME_MARKER),
    ];
    if let Ok(resolved) = fs::canonicalize(config_path) {
        use sha2::{Digest, Sha256};
        use std::os::unix::ffi::OsStrExt;
        let v3: String = Sha256::digest(resolved.as_os_str().as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        paths.push(
            directory_of(&resolved).join(format!("{GNOME_IBUS_RESUME_MARKER}-{}", &v3[..16])),
        );
    }
    paths
}

fn directory_of(path: &Path) -> PathBuf {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

fn marker_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// A pending GNOME setup continuation, read from its marker in one go: the
/// marker is opened once without following links, checked through that open
/// file (a private, user-owned regular file), read with a size bound and
/// parsed. Everything a caller decides (whether it is pending, which
/// transaction it is, which plan it paused with) comes from this one
/// snapshot, never from a second read that a replaced file could answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupResumeTransaction {
    /// Random id of this pause; a login entry and a `--finish-setup` launch
    /// act only on the transaction they were made for.
    pub id: String,
    /// The setup plan it paused with (see [`gnome_setup_plan`]).
    pub plan: Option<String>,
}

/// The marker's bytes, if it is a private regular file this user owns.
fn read_marker(path: &Path) -> Option<String> {
    use std::io::Read;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.file_type().is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.len() > MAX_MARKER_BYTES
    {
        return None;
    }
    let mut contents = String::new();
    file.take(MAX_MARKER_BYTES + 1)
        .read_to_string(&mut contents)
        .ok()?;
    (contents.len() as u64 <= MAX_MARKER_BYTES).then_some(contents)
}

fn pending_transaction(identity: &ConfigIdentity) -> Option<SetupResumeTransaction> {
    let contents = read_marker(&identity.marker_path()?)?;
    parse_transaction(&contents, &identity.digest, unix_now())
}

/// The pending continuation for `config_path`, if it is current, unexpired
/// and bound to this configuration, regardless of the current desktop.
pub fn gnome_ibus_setup_resume_transaction(config_path: &Path) -> Option<SetupResumeTransaction> {
    pending_transaction(&ConfigIdentity::of(config_path))
}

/// True only for a current, versioned GNOME Wayland transaction that has not
/// expired. The environment check intentionally uses complete desktop tokens
/// so values such as `KDE:GNOME-compat` cannot accidentally resume it.
pub fn gnome_ibus_setup_resume_pending(config_path: &Path) -> bool {
    let desktops = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let is_gnome = desktops
        .split(':')
        .any(|desktop| desktop.eq_ignore_ascii_case("gnome"));
    let is_wayland = std::env::var("XDG_SESSION_TYPE")
        .is_ok_and(|session| session.eq_ignore_ascii_case("wayland"));
    gnome_ibus_setup_resume_pending_for_session(config_path, is_gnome, is_wayland)
}

/// Check a resume marker against the detected session. Exposed separately so
/// setup and the GUI can use their compositor probe rather than trusting a
/// marker to choose the backend.
pub fn gnome_ibus_setup_resume_pending_for_session(
    config_path: &Path,
    is_gnome: bool,
    is_wayland: bool,
) -> bool {
    is_gnome && is_wayland && gnome_ibus_setup_resume_transaction_pending(config_path)
}

/// Whether a valid, unexpired transaction exists, regardless of the current
/// desktop. This is for diagnostics and explicit cancellation guidance only;
/// callers must use the session-aware predicate before resuming it.
pub fn gnome_ibus_setup_resume_transaction_pending(config_path: &Path) -> bool {
    gnome_ibus_setup_resume_transaction(config_path).is_some()
}

fn transaction_pending(identity: &ConfigIdentity) -> bool {
    pending_transaction(identity).is_some()
}

/// A private user-owned marker is present, including an expired or
/// unsupported transaction that must not be resumed automatically.
pub fn gnome_ibus_setup_resume_marker_present(config_path: &Path) -> bool {
    marker_path(config_path).is_some_and(|path| read_marker(&path).is_some())
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn parse_transaction(
    contents: &str,
    config_digest: &str,
    now: u64,
) -> Option<SetupResumeTransaction> {
    let mut lines = contents.lines();
    if lines.next() != Some(MARKER_VERSION)
        || lines.next() != Some("desktop=gnome")
        || lines.next() != Some("session=wayland")
    {
        return None;
    }
    let created = lines
        .next()?
        .strip_prefix("created_at_unix=")?
        .parse::<u64>()
        .ok()?;
    // The marker must name this configuration, whatever its file name says.
    if lines.next()?.strip_prefix(CONFIG_PREFIX)? != config_digest {
        return None;
    }
    let id = lines.next()?.strip_prefix(TRANSACTION_PREFIX)?;
    if !valid_transaction_id(id) {
        return None;
    }
    let plan = match lines.next() {
        None => None,
        Some(line) => Some(line.strip_prefix(PLAN_PREFIX)?.to_owned()),
    };
    (lines.next().is_none()
        && created <= now.saturating_add(300)
        && now.saturating_sub(created) <= MAX_RESUME_AGE_SECS)
        .then(|| SetupResumeTransaction {
            id: id.to_owned(),
            plan,
        })
}

/// 128 random bits as 32 lowercase hex digits.
fn valid_transaction_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn new_transaction_id() -> std::io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

const PLAN_PREFIX: &str = "plan=";

/// Version of the plan format below; bump it whenever what a plan covers
/// changes, so a marker written under an older meaning never matches.
const PLAN_FORMAT: &str = "plan-v1";

/// The exact build a setup plan belongs to, from the binary's
/// `WAYEXPAND_BUILD_VERSION` (`1.3.7`, or `1.3.7-dev+<sha>[.<digest>]` for a
/// development or dirty build) and `WAYEXPAND_COMMIT`. `None` when the
/// commit is unknown: two such builds cannot be told apart, so their plans
/// must never be treated as the same.
pub fn setup_build_identity(build_version: &str, commit: &str) -> Option<String> {
    let usable = |value: &str| {
        !value.is_empty()
            && value != "unknown"
            && !value
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || c == ';')
    };
    (usable(build_version) && usable(commit)).then(|| format!("{build_version}@{commit}"))
}

/// The setup plan a GNOME continuation was paused with: the IBus route, the
/// replacement mode in force, the extra evdev coverage requested
/// (`--terminals`, `--evdev-apps`), and the exact build from
/// [`setup_build_identity`]. A continuation may finish without showing the
/// review again only while the plan that would run now is identical; a
/// changed mode, any other build (even with the same version), or a pause
/// started with options the finishing run would not pass reopens the review.
pub fn gnome_setup_plan(
    mode: crate::CompatibilityMode,
    terminals: bool,
    evdev_apps: bool,
    build: &str,
) -> String {
    format!(
        "{PLAN_FORMAT};ibus;compatibility-mode={};terminals={terminals};evdev-apps={evdev_apps};build={build}",
        mode.as_str(),
    )
}

/// Whether a recorded plan asked IBus to serve terminals (`--terminals`).
/// The finishing run (the GUI's Finish setup, or a bare `wayexpand setup`)
/// passes no flags, so it replays this choice instead of dropping it.
pub fn gnome_setup_plan_terminals(plan: &str) -> bool {
    let mut parts = plan.split(';');
    parts.next() == Some(PLAN_FORMAT)
        && parts.next() == Some("ibus")
        && parts.any(|part| part == "terminals=true")
}

/// The recorded options in which `current` differs from `paused` (both
/// from [`gnome_setup_plan`]): any of `compatibility-mode`, `terminals`,
/// `evdev-apps` and `build`, in that order (WX-1229C-08). A plan in another
/// format differs in every option.
pub fn gnome_setup_plan_differences(paused: &str, current: &str) -> Vec<&'static str> {
    fn fields(plan: &str) -> Option<std::collections::BTreeMap<&str, &str>> {
        let mut parts = plan.split(';');
        if parts.next() != Some(PLAN_FORMAT) || parts.next() != Some("ibus") {
            return None;
        }
        Some(parts.filter_map(|part| part.split_once('=')).collect())
    }
    const OPTIONS: [&str; 4] = ["compatibility-mode", "terminals", "evdev-apps", "build"];
    match (fields(paused), fields(current)) {
        (Some(paused), Some(current)) => OPTIONS
            .into_iter()
            .filter(|option| paused.get(option) != current.get(option))
            .collect(),
        _ => OPTIONS.to_vec(),
    }
}

/// The plan recorded with the pending continuation for `config_path`, if
/// the continuation is current and recorded one.
pub fn gnome_ibus_setup_resume_plan(config_path: &Path) -> Option<String> {
    gnome_ibus_setup_resume_transaction(config_path)?.plan
}

/// Persist only the fixed continuation action, its originating session and
/// timestamp, a new random transaction id, and the setup plan it paused
/// with (see [`gnome_setup_plan`]). No user choices or consent are stored.
pub fn mark_gnome_ibus_setup_resume(config_path: &Path, plan: Option<&str>) -> std::io::Result<()> {
    mark_gnome_ibus_setup_resume_detailed(config_path, plan)
        .map_err(|error| std::io::Error::new(error.kind(), error))
}

/// As [`mark_gnome_ibus_setup_resume`], while distinguishing a pre-rename
/// failure from a post-rename directory-sync failure. Callers that may roll
/// back setup work must not treat the latter as though the marker were absent.
pub fn mark_gnome_ibus_setup_resume_detailed(
    config_path: &Path,
    plan: Option<&str>,
) -> Result<(), SetupResumeError> {
    mark_gnome_ibus_setup_resume_with_sync(config_path, plan, |parent| {
        fs::File::open(parent)?.sync_all()
    })
}

fn mark_gnome_ibus_setup_resume_with_sync(
    config_path: &Path,
    plan: Option<&str>,
    sync_directory: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<(), SetupResumeError> {
    // A plan that could break the line format is left out: the continuation
    // then always shows the review.
    let plan_line = plan
        .filter(|plan| !plan.chars().any(char::is_control))
        .map(|plan| format!("{PLAN_PREFIX}{plan}\n"))
        .unwrap_or_default();
    let identity = ConfigIdentity::of(config_path);
    let path = identity
        .marker_path()
        .ok_or_else(|| SetupResumeError::NotCommitted(no_state_directory()))?;
    let parent = marker_parent(&path);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(SetupResumeError::NotCommitted)?;
    let transaction = new_transaction_id().map_err(SetupResumeError::NotCommitted)?;
    // Use a unique temporary name so a process crash before rename cannot
    // strand a fixed `.tmp` file that blocks every later setup continuation.
    let (temporary, mut file) =
        create_resume_temporary(parent).map_err(SetupResumeError::NotCommitted)?;
    let prepared = write!(
        file,
        "{MARKER_VERSION}\ndesktop=gnome\nsession=wayland\ncreated_at_unix={}\n{CONFIG_PREFIX}{}\n{TRANSACTION_PREFIX}{transaction}\n{plan_line}",
        unix_now(),
        identity.digest
    )
    .and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = prepared {
        let _ = fs::remove_file(temporary);
        return Err(SetupResumeError::NotCommitted(error));
    }
    if let Err(error) = fs::rename(&temporary, &path) {
        let _ = fs::remove_file(temporary);
        return Err(SetupResumeError::NotCommitted(error));
    }
    sync_directory(parent).map_err(SetupResumeError::DurabilityUncertain)
}

fn create_resume_temporary(parent: &Path) -> std::io::Result<(PathBuf, fs::File)> {
    for _ in 0..128 {
        let sequence = TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let candidate = parent.join(format!(
            ".{GNOME_IBUS_RESUME_MARKER}.{}.{nonce}.{sequence}.tmp",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate a unique setup continuation temporary file",
    ))
}

pub fn clear_gnome_ibus_setup_resume(config_path: &Path) -> std::io::Result<()> {
    let identity = ConfigIdentity::of(config_path);
    // Markers from earlier versions are never resumed; remove them with this
    // configuration's so they do not linger. A v2 marker binds no
    // configuration, so removing it cancels nothing another could resume.
    for legacy in legacy_marker_paths(config_path, &identity) {
        if fs::symlink_metadata(&legacy).is_ok_and(|metadata| {
            metadata.file_type().is_file() && metadata.uid() == unsafe { libc::geteuid() }
        }) {
            let _ = fs::remove_file(&legacy);
        }
    }
    let Some(path) = identity.marker_path() else {
        return Ok(());
    };
    match fs::symlink_metadata(&path) {
        Ok(metadata)
            if metadata.file_type().is_file() && metadata.uid() == unsafe { libc::geteuid() } =>
        {
            fs::remove_file(&path)?;
            fs::File::open(marker_parent(&path))?.sync_all()?;
            Ok(())
        }
        Ok(_) => Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "setup continuation marker is not a regular user-owned file",
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// The exact line setup prints when it stops on purpose so GNOME can load
/// the WayExpand extension at the next login. Front ends recognize the pause
/// by this line alone, never by looser remediation wording that a real
/// failure can also print.
pub const SETUP_PAUSED_FOR_LOGOUT_LINE: &str = "WX-GNOME-SESSION-RESTART-001: GNOME must load the WayExpand Shell extension before IBus setup can continue.";

/// Whether setup output reports the intentional pause for a GNOME logout.
pub fn setup_output_paused_for_logout(output: &str) -> bool {
    output
        .lines()
        .any(|line| line.trim() == SETUP_PAUSED_FOR_LOGOUT_LINE)
}

/// The argument a one-time login entry passes to `wayexpand-gui` so it
/// continues a pending GNOME setup without another click.
pub const FINISH_SETUP_ARGUMENT: &str = "--finish-setup";
const FINISH_SETUP_AUTOSTART_FILE: &str = "wayexpand-finish-setup.desktop";
const FINISH_SETUP_AUTOSTART_MARKER: &str =
    "# Managed by WayExpand: reopens WayExpand once after login to finish GNOME setup.";

/// `$XDG_CONFIG_HOME/autostart`, or `~/.config/autostart`; `None` unless
/// absolute, so a relative variable cannot place the entry somewhere odd.
fn user_autostart_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|path| !path.is_empty())
                .map(|home| PathBuf::from(home).join(".config"))
        })?;
    base.is_absolute().then(|| base.join("autostart"))
}

/// A path quoted as one `Exec` argument. Only paths [`entry_safe_path`]
/// accepted reach here, so quoting needs no escapes beyond `%`.
fn desktop_exec_quote(value: &str) -> String {
    format!("\"{}\"", value.replace('%', "%%"))
}

/// `path` as text that is written to a desktop entry unchanged: absolute,
/// UTF-8, and free of control characters and of the characters the entry's
/// string and `Exec` quoting rules would have to escape (`"`, `` ` ``, `$`,
/// `\\`), whose escaping GLib and other parsers do not agree on.
fn entry_safe_path(path: &Path, what: &str) -> std::io::Result<String> {
    let text = path.to_str().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("the {what} path is not valid UTF-8"),
        )
    })?;
    if !path.is_absolute()
        || text
            .chars()
            .any(|c| c.is_control() || matches!(c, '"' | '`' | '$' | '\\'))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("the {what} path cannot be written safely to a login entry"),
        ));
    }
    Ok(text.to_owned())
}

const FINISH_SETUP_CONFIG_KEY: &str = "X-WayExpand-Config=";
/// The configuration's identity digest (see `ConfigIdentity`), which decides
/// whose entry it is; the path above is what the GUI opens.
const FINISH_SETUP_DIGEST_KEY: &str = "X-WayExpand-Config-SHA256=";
/// The setup transaction the entry continues, also passed to the GUI as
/// [`FINISH_SETUP_TRANSACTION_OPTION`]: a delayed launch for a cancelled
/// pause can then never remove or continue a newer pause of the same
/// configuration.
const FINISH_SETUP_TRANSACTION_KEY: &str = "X-WayExpand-Transaction=";
/// `wayexpand-gui --finish-setup CONFIG --transaction=ID`.
pub const FINISH_SETUP_TRANSACTION_OPTION: &str = "--transaction=";

/// Install the login entry that reopens `gui` once with
/// [`FINISH_SETUP_ARGUMENT`] and the configuration `config` whose setup
/// paused for a GNOME logout, so a custom configuration's continuation is
/// the one resumed. It runs only in GNOME sessions, and the GUI removes it
/// as soon as it starts, so WayExpand is never left starting at every login.
pub fn install_finish_setup_autostart(gui: &Path, config: &Path) -> std::io::Result<PathBuf> {
    let dir = user_autostart_dir().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "could not resolve the user's absolute XDG config directory",
        )
    })?;
    // The entry continues one paused transaction; with none there is
    // nothing to reopen for.
    let transaction = gnome_ibus_setup_resume_transaction(config).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no paused setup for this configuration to continue after login",
        )
    })?;
    install_finish_setup_autostart_with(
        &dir,
        gui,
        config,
        Some(&transaction.id),
        SYSTEM_ENTRY_FS,
        || {},
    )
}

#[cfg(test)]
fn install_finish_setup_autostart_in(
    dir: &Path,
    gui: &Path,
    config: &Path,
) -> std::io::Result<PathBuf> {
    install_finish_setup_autostart_with(dir, gui, config, None, SYSTEM_ENTRY_FS, || {})
}

/// As [`install_finish_setup_autostart_in`], with the filesystem operations
/// `ops` and running `before_commit` after the new entry is written and just
/// before it is put in place, so tests can change the destination at the
/// worst moment or simulate a filesystem without hard links.
fn install_finish_setup_autostart_with(
    dir: &Path,
    gui: &Path,
    config: &Path,
    transaction: Option<&str>,
    ops: EntryFs,
    before_commit: impl FnOnce(),
) -> std::io::Result<PathBuf> {
    if transaction.is_some_and(|id| !valid_transaction_id(id)) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid setup transaction id",
        ));
    }
    let identity = ConfigIdentity::of(config);
    let gui = entry_safe_path(gui, "WayExpand program")?;
    // The resolved path: the marker lives next to it, and it names the same
    // configuration however the user reached it.
    let config = entry_safe_path(&identity.path, "configuration")?;
    fs::create_dir_all(dir)?;
    let path = dir.join(FINISH_SETUP_AUTOSTART_FILE);
    match fs::read_to_string(&path) {
        // Quick refusals; `commit_managed_entry` makes the binding check.
        Ok(existing) if !existing.contains(FINISH_SETUP_AUTOSTART_MARKER) => {
            return Err(not_managed(&path));
        }
        Ok(existing) if !entry_replaceable_by(&existing, &identity) => {
            return Err(held_by_other_setup(&existing));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let (transaction_line, transaction_argument) = transaction
        .map(|id| {
            (
                format!("{FINISH_SETUP_TRANSACTION_KEY}{id}\n"),
                format!(" {FINISH_SETUP_TRANSACTION_OPTION}{id}"),
            )
        })
        .unwrap_or_default();
    let contents = format!(
        "[Desktop Entry]\nType=Application\nName=Finish WayExpand setup\nComment=Reopens WayExpand once to finish setting up typing\n{FINISH_SETUP_AUTOSTART_MARKER}\n{FINISH_SETUP_CONFIG_KEY}{config}\n{FINISH_SETUP_DIGEST_KEY}{}\n{transaction_line}Exec={} {FINISH_SETUP_ARGUMENT} {}{transaction_argument}\nIcon=wayexpand\nTerminal=false\nNoDisplay=true\nOnlyShowIn=GNOME;\nX-GNOME-Autostart-enabled=true\n",
        identity.digest,
        desktop_exec_quote(&gui),
        desktop_exec_quote(&config)
    );
    let sequence = TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let temporary = dir.join(format!(
        ".{FINISH_SETUP_AUTOSTART_FILE}.{}.{sequence}.tmp",
        std::process::id()
    ));
    let written = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(&temporary)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    // An entry this filesystem cannot remove safely would start WayExpand at
    // every login for good: refuse to create one. Probing on the private
    // temporary file touches nothing else.
    let probe = temporary.with_extension("probe");
    match (ops.rename_no_replace)(&temporary, &probe) {
        Ok(()) => {
            if let Err(error) = (ops.rename_no_replace)(&probe, &temporary) {
                let _ = fs::remove_file(&probe);
                return Err(error);
            }
        }
        Err(error) => {
            let _ = fs::remove_file(&temporary);
            return Err(if unsupported(&error) {
                std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    format!(
                        "this filesystem cannot remove a login entry safely ({error}), so none was added"
                    ),
                )
            } else {
                error
            });
        }
    }
    before_commit();
    commit_managed_entry(dir, &temporary, &path, &identity, ops)?;
    fs::File::open(dir)?.sync_all()?;
    Ok(path)
}

fn not_managed(path: &Path) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!(
            "{} exists and is not managed by WayExpand; leaving it untouched",
            path.display()
        ),
    )
}

/// The filesystem operations the login entry relies on, replaceable in
/// tests to simulate filesystems that lack them.
#[derive(Clone, Copy)]
struct EntryFs {
    /// Rename `from` to `to`; fails if `to` exists.
    rename_no_replace: fn(&Path, &Path) -> std::io::Result<()>,
}

const SYSTEM_ENTRY_FS: EntryFs = EntryFs { rename_no_replace };

/// Whether `error` says the filesystem does not offer the operation (some
/// network and FUSE home directories lack hard links or `renameat2` flags),
/// rather than that it failed.
fn unsupported(error: &std::io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::EPERM | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS | libc::EXDEV)
    )
}

/// Put the entry at `temporary` in place at `path` without ever replacing
/// or deleting a file WayExpand does not manage, even one created or
/// swapped in at any moment. The complete, synced entry is published with
/// one no-replace rename, which fails when anything is at `path` and never
/// shows a partly written entry (the install has already checked the
/// filesystem supports it). When something is
/// there, it is removed only through [`remove_finish_setup_autostart_with`],
/// which deletes nothing but a WayExpand entry it has moved to a private
/// name. `temporary` is gone on return.
fn commit_managed_entry(
    dir: &Path,
    temporary: &Path,
    path: &Path,
    identity: &ConfigIdentity,
    ops: EntryFs,
) -> std::io::Result<()> {
    let result = (|| {
        for _ in 0..3 {
            match (ops.rename_no_replace)(temporary, path) {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            let replaceable = |entry: &str| entry_replaceable_by(entry, identity);
            match remove_entry_matching(dir, &replaceable, ops, || {}, || {})? {
                // WayExpand's previous entry was removed: publish again.
                true => continue,
                // Not ours, or another setup's that is still pending: leave
                // it. Gone meanwhile: publish again.
                false => match fs::read_to_string(path) {
                    Ok(entry) if entry.contains(FINISH_SETUP_AUTOSTART_MARKER) => {
                        return Err(held_by_other_setup(&entry));
                    }
                    Ok(_) => return Err(not_managed(path)),
                    Err(_) if fs::symlink_metadata(path).is_ok() => {
                        return Err(not_managed(path));
                    }
                    Err(_) => continue,
                },
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            format!("{} kept changing; leaving it untouched", path.display()),
        ))
    })();
    let _ = fs::remove_file(temporary);
    result
}

/// The path a login entry should name for the installed GUI at `gui`:
/// a stable installer symlink (such as `~/.local/bin/wayexpand-gui`) that
/// resolves to it when one exists, so the entry survives an upgrade that
/// replaces the versioned directory; otherwise `gui` itself.
pub fn stable_gui_executable(gui: &Path) -> PathBuf {
    let Ok(resolved) = fs::canonicalize(gui) else {
        return gui.to_path_buf();
    };
    [
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/bin/wayexpand-gui")),
        Some(PathBuf::from("/usr/bin/wayexpand-gui")),
        Some(PathBuf::from("/usr/local/bin/wayexpand-gui")),
    ]
    .into_iter()
    .flatten()
    .find(|candidate| fs::canonicalize(candidate).is_ok_and(|path| path == resolved))
    .unwrap_or(resolved)
}

/// The configuration a WayExpand-managed login entry continues, or `None`
/// when `entry` is not WayExpand's.
fn entry_config(entry: &str) -> Option<PathBuf> {
    if !entry.contains(FINISH_SETUP_AUTOSTART_MARKER) {
        return None;
    }
    entry
        .lines()
        .find_map(|line| line.strip_prefix(FINISH_SETUP_CONFIG_KEY))
        .map(PathBuf::from)
}

/// Whether a WayExpand-managed `entry` continues the configuration
/// `identity`. Entries record the configuration's identity digest; one from
/// before that is matched by resolving the path it names now.
fn entry_belongs_to_identity(entry: &str, identity: &ConfigIdentity) -> bool {
    if !entry.contains(FINISH_SETUP_AUTOSTART_MARKER) {
        return false;
    }
    if let Some(digest) = entry
        .lines()
        .find_map(|line| line.strip_prefix(FINISH_SETUP_DIGEST_KEY))
    {
        return digest == identity.digest;
    }
    match entry_config(entry) {
        Some(entry_config) => ConfigIdentity::of(&entry_config).digest == identity.digest,
        // A WayExpand entry from before entries named their configuration
        // belongs to whichever configuration finds it, so it is not left
        // behind for good.
        None => true,
    }
}

fn entry_belongs_to(entry: &str, config: &Path) -> bool {
    entry_belongs_to_identity(entry, &ConfigIdentity::of(config))
}

/// Whether setup for `identity` may replace the managed `entry`. Only one
/// setup reopens at login at a time, since setups change the shared GNOME
/// session: another configuration's entry is replaced only once its
/// continuation is no longer pending (finished, cancelled or expired).
fn entry_replaceable_by(entry: &str, identity: &ConfigIdentity) -> bool {
    entry.contains(FINISH_SETUP_AUTOSTART_MARKER)
        && (entry_belongs_to_identity(entry, identity)
            || entry_config(entry)
                .is_none_or(|other| !transaction_pending(&ConfigIdentity::of(&other))))
}

/// Why the login entry could not be added: another configuration's setup,
/// still pending, holds it. Carried inside the `io::Error` so front ends can
/// explain it, and name that configuration, instead of a generic failure.
#[derive(Debug)]
pub struct LoginEntryHeldByOtherSetup {
    /// The configuration whose setup holds the entry, when the entry names it.
    pub config: Option<PathBuf>,
}

impl fmt::Display for LoginEntryHeldByOtherSetup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let other = self
            .config
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "another configuration".into());
        write!(
            formatter,
            "setup for {other} is already set to reopen WayExpand at the next login, and only one setup reopens at a time; finish or cancel that one first"
        )
    }
}

impl Error for LoginEntryHeldByOtherSetup {}

fn held_by_other_setup(entry: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        LoginEntryHeldByOtherSetup {
            config: entry_config(entry),
        },
    )
}

/// Whether WayExpand's login entry is in place for `config`'s setup, so the
/// GUI can say truthfully whether it will reopen by itself after logout.
pub fn finish_setup_autostart_installed_for(config: &Path) -> bool {
    user_autostart_dir().is_some_and(|dir| {
        fs::read_to_string(dir.join(FINISH_SETUP_AUTOSTART_FILE))
            .is_ok_and(|entry| entry_belongs_to(&entry, config))
    })
}

/// The transaction a managed entry continues, if it records one.
fn entry_transaction(entry: &str) -> Option<&str> {
    entry
        .lines()
        .find_map(|line| line.strip_prefix(FINISH_SETUP_TRANSACTION_KEY))
}

/// For a GUI launched by a login entry: remove the entry only if it is the
/// one that launched it, for `config` and the same `transaction` (`None`
/// for an entry that records none). A delayed launch from a cancelled pause
/// thus leaves the entry of a newer pause of the same configuration alone.
pub fn remove_finish_setup_autostart_for_transaction(
    config: &Path,
    transaction: Option<&str>,
) -> std::io::Result<bool> {
    let Some(dir) = user_autostart_dir() else {
        return Ok(false);
    };
    let identity = ConfigIdentity::of(config);
    let matches = |entry: &str| {
        entry_belongs_to_identity(entry, &identity) && entry_transaction(entry) == transaction
    };
    remove_entry_matching(&dir, &matches, SYSTEM_ENTRY_FS, || {}, || {})
}

/// Remove WayExpand's login entry only if it continues `config`'s setup:
/// finishing, cancelling or opening another configuration leaves a pending
/// continuation of a different configuration alone.
pub fn remove_finish_setup_autostart_for(config: &Path) -> std::io::Result<bool> {
    match user_autostart_dir() {
        Some(dir) => remove_finish_setup_autostart_in(&dir, Some(config)),
        None => Ok(false),
    }
}

fn remove_finish_setup_autostart_in(dir: &Path, config: Option<&Path>) -> std::io::Result<bool> {
    remove_finish_setup_autostart_with(dir, config, SYSTEM_ENTRY_FS, || {}, || {})
}

/// As [`remove_finish_setup_autostart_in`], with the filesystem operations
/// `ops`, running `before_take` just before the entry is taken and
/// `after_take` just after, so tests can swap files at the worst moments.
///
/// The decision is made on the file actually removed: whatever is at the
/// entry's path is first moved atomically to a private name, inspected
/// there, and deleted only if it is the matching WayExpand entry. Anything
/// else is moved back without replacing a file that appeared meanwhile; if
/// one did, it is left in place and the moved file keeps its private name,
/// which the error reports. On a filesystem without no-replace renames
/// nothing is removed and the error says how to remove the entry by hand.
fn remove_finish_setup_autostart_with(
    dir: &Path,
    config: Option<&Path>,
    ops: EntryFs,
    before_take: impl FnOnce(),
    after_take: impl FnOnce(),
) -> std::io::Result<bool> {
    let identity = config.map(ConfigIdentity::of);
    let matches = |entry: &str| {
        entry.contains(FINISH_SETUP_AUTOSTART_MARKER)
            && identity
                .as_ref()
                .is_none_or(|identity| entry_belongs_to_identity(entry, identity))
    };
    remove_entry_matching(dir, &matches, ops, before_take, after_take)
}

/// As [`remove_finish_setup_autostart_with`], removing the managed entry only
/// when `matches` accepts it.
fn remove_entry_matching(
    dir: &Path,
    matches: &dyn Fn(&str) -> bool,
    ops: EntryFs,
    before_take: impl FnOnce(),
    after_take: impl FnOnce(),
) -> std::io::Result<bool> {
    let path = dir.join(FINISH_SETUP_AUTOSTART_FILE);
    // A quick check, so the usual case of no entry or another
    // configuration's entry touches nothing.
    match fs::read_to_string(&path) {
        Ok(existing) if matches(&existing) => {}
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    }
    before_take();
    let sequence = TEMPORARY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let taken = dir.join(format!(
        ".{FINISH_SETUP_AUTOSTART_FILE}.{}.{sequence}.removing",
        std::process::id()
    ));
    match (ops.rename_no_replace)(&path, &taken) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        // Without a no-replace rename, nothing can rule out deleting a file
        // swapped in after the check: leave the entry and say how to remove
        // it by hand.
        Err(error) if unsupported(&error) => return Err(unsafe_removal(&path, &error)),
        Err(error) => return Err(error),
    }
    after_take();
    let is_ours = fs::symlink_metadata(&taken).is_ok_and(|metadata| metadata.file_type().is_file())
        && fs::read_to_string(&taken).is_ok_and(|entry| matches(&entry));
    if is_ours {
        fs::remove_file(&taken)?;
        fs::File::open(dir)?.sync_all()?;
        return Ok(true);
    }
    match (ops.rename_no_replace)(&taken, &path) {
        Ok(()) => Ok(false),
        Err(error) => Err(std::io::Error::new(
            error.kind(),
            format!(
                "{} was replaced while WayExpand removed its entry, and putting it back failed ({error}); it is at {}",
                path.display(),
                taken.display()
            ),
        )),
    }
}

fn unsafe_removal(path: &Path, error: &std::io::Error) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!(
            "this filesystem cannot remove {} safely ({error}); it was left in place. Check that it contains \"{FINISH_SETUP_AUTOSTART_MARKER}\", then delete it by hand",
            path.display()
        ),
    )
}

fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let from = std::ffi::CString::new(from.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let to = std::ffi::CString::new(to.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    // SAFETY: both are NUL-terminated paths that outlive the call.
    let renamed = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if renamed == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn plan_differences_name_every_changed_option() {
        use crate::CompatibilityMode::TrackedFocus as Safe;
        let paused = gnome_setup_plan(Safe, true, true, "1.0+abc");
        assert!(gnome_setup_plan_differences(&paused, &paused).is_empty());
        let finishing = gnome_setup_plan(Safe, true, false, "1.0+abc");
        assert_eq!(
            gnome_setup_plan_differences(&paused, &finishing),
            ["evdev-apps"]
        );
        let rebuilt = gnome_setup_plan(crate::CompatibilityMode::Off, false, true, "1.1+def");
        assert_eq!(
            gnome_setup_plan_differences(&paused, &rebuilt),
            ["compatibility-mode", "terminals", "build"]
        );
        assert_eq!(gnome_setup_plan_differences("old-format", &paused).len(), 4);
    }

    #[test]
    fn a_paused_plan_replays_the_terminals_choice() {
        assert!(super::gnome_setup_plan_terminals(&super::gnome_setup_plan(
            crate::CompatibilityMode::TrackedFocus,
            true,
            false,
            "1.0+abc"
        )));
        assert!(!super::gnome_setup_plan_terminals(
            &super::gnome_setup_plan(
                crate::CompatibilityMode::TrackedFocus,
                false,
                false,
                "1.0+abc"
            )
        ));
        assert!(!super::gnome_setup_plan_terminals(
            "plan-v0;ibus;terminals=true"
        ));
        assert!(!super::gnome_setup_plan_terminals("garbage"));
    }

    use super::*;

    fn scratch_dir(label: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "wayexpand-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn finish_setup_autostart_reopens_the_gui_once_with_its_configuration() {
        let dir = scratch_dir("finish-autostart");
        let autostart = dir.join("autostart");
        let config = Path::new("/home/a user/My Profiles/work 100%.toml");
        let path = install_finish_setup_autostart_in(
            &autostart,
            Path::new("/home/a user/.local/bin/wayexpand-gui"),
            config,
        )
        .unwrap();
        let entry = fs::read_to_string(&path).unwrap();
        assert!(entry.contains(
            "Exec=\"/home/a user/.local/bin/wayexpand-gui\" --finish-setup \"/home/a user/My Profiles/work 100%%.toml\"\n"
        ));
        assert!(entry.contains("X-WayExpand-Config=/home/a user/My Profiles/work 100%.toml\n"));
        assert!(entry.contains("OnlyShowIn=GNOME;\n"));
        assert!(entry.contains("NoDisplay=true\n"));
        assert_eq!(entry_config(&entry).as_deref(), Some(config));
        // Another configuration neither sees nor removes it.
        let other = Path::new("/home/a user/.config/wayexpand/expansions.toml");
        assert!(!remove_finish_setup_autostart_in(&autostart, Some(other)).unwrap());
        assert!(path.exists());
        // Reinstalling replaces WayExpand's own entry.
        install_finish_setup_autostart_in(&autostart, Path::new("/usr/bin/wayexpand-gui"), other)
            .unwrap();
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("Exec=\"/usr/bin/wayexpand-gui\" --finish-setup \"/home/a user/.config/wayexpand/expansions.toml\"\n"));
        assert!(remove_finish_setup_autostart_in(&autostart, Some(other)).unwrap());
        assert!(!path.exists());
        install_finish_setup_autostart_in(&autostart, Path::new("/usr/bin/wayexpand-gui"), config)
            .unwrap();
        // The launch the entry started removes it whichever config it names.
        assert!(remove_finish_setup_autostart_in(&autostart, None).unwrap());
        assert!(!remove_finish_setup_autostart_in(&autostart, None).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_exact_pause_line_reports_a_logout_pause() {
        assert!(setup_output_paused_for_logout(&format!(
            "SETUP RESULT: ACTION REQUIRED\n{SETUP_PAUSED_FOR_LOGOUT_LINE}\n"
        )));
        assert!(!setup_output_paused_for_logout(
            "Fix: log out of GNOME and log back in only after confirming the installed extension"
        ));
        assert!(!setup_output_paused_for_logout(
            "WX-GNOME-SESSION-RESTART-001: GNOME requires a logout/login, but WayExpand could not save the resume marker"
        ));
    }

    #[test]
    fn stable_gui_path_falls_back_to_the_resolved_program() {
        let dir = scratch_dir("stable-gui");
        let gui = dir.join("wayexpand-gui");
        fs::write(&gui, "").unwrap();
        assert_eq!(stable_gui_executable(&gui), fs::canonicalize(&gui).unwrap());
        let missing = dir.join("missing-gui");
        assert_eq!(stable_gui_executable(&missing), missing);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn finish_setup_autostart_leaves_unmanaged_entries_alone() {
        let dir = scratch_dir("finish-autostart-foreign");
        let path = dir.join(FINISH_SETUP_AUTOSTART_FILE);
        fs::write(&path, "[Desktop Entry]\nExec=something-else\n").unwrap();
        let config = Path::new("/home/u/.config/wayexpand/expansions.toml");
        assert!(install_finish_setup_autostart_in(
            &dir,
            Path::new("/usr/bin/wayexpand-gui"),
            config
        )
        .is_err());
        assert!(!remove_finish_setup_autostart_in(&dir, None).unwrap());
        assert!(!remove_finish_setup_autostart_in(&dir, Some(config)).unwrap());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[Desktop Entry]\nExec=something-else\n"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_unmanaged_entry_written_just_before_the_commit_is_never_replaced() {
        let gui = Path::new("/usr/bin/wayexpand-gui");
        let config = Path::new("/home/u/.config/wayexpand/expansions.toml");
        let foreign = "[Desktop Entry]\nExec=someone-else\n";
        let leftovers = |dir: &Path| {
            fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| name != FINISH_SETUP_AUTOSTART_FILE)
                .collect::<Vec<_>>()
        };
        // No entry at the check; another program creates one before the
        // commit.
        let dir = scratch_dir("autostart-race-new");
        let path = dir.join(FINISH_SETUP_AUTOSTART_FILE);
        let error =
            install_finish_setup_autostart_with(&dir, gui, config, None, SYSTEM_ENTRY_FS, || {
                fs::write(&path, foreign).unwrap();
            })
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&path).unwrap(), foreign);
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
        fs::remove_dir_all(dir).unwrap();
        // WayExpand's own entry at the check; another program replaces it
        // before the commit.
        let dir = scratch_dir("autostart-race-replace");
        let path = install_finish_setup_autostart_in(&dir, gui, config).unwrap();
        let error =
            install_finish_setup_autostart_with(&dir, gui, config, None, SYSTEM_ENTRY_FS, || {
                fs::write(&path, foreign).unwrap();
            })
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&path).unwrap(), foreign);
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
        fs::remove_dir_all(dir).unwrap();
        // WayExpand's own entry vanishes before the commit: the new one is
        // linked in.
        let dir = scratch_dir("autostart-race-vanish");
        let path = install_finish_setup_autostart_in(&dir, gui, config).unwrap();
        install_finish_setup_autostart_with(&dir, gui, config, None, SYSTEM_ENTRY_FS, || {
            fs::remove_file(&path).unwrap();
        })
        .unwrap();
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains(FINISH_SETUP_AUTOSTART_MARKER));
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn removal_never_deletes_a_file_swapped_in_after_the_check() {
        let gui = Path::new("/usr/bin/wayexpand-gui");
        let config = Path::new("/home/u/.config/wayexpand/expansions.toml");
        let foreign = "[Desktop Entry]\nExec=someone-else\n";
        let only_entry = |dir: &Path| {
            fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect::<Vec<_>>()
                == [FINISH_SETUP_AUTOSTART_FILE]
        };
        for scope in [None, Some(config)] {
            let dir = scratch_dir("autostart-remove-race");
            let path = install_finish_setup_autostart_in(&dir, gui, config).unwrap();
            let removed = remove_finish_setup_autostart_with(
                &dir,
                scope,
                SYSTEM_ENTRY_FS,
                || fs::write(&path, foreign).unwrap(),
                || {},
            )
            .unwrap();
            assert!(!removed);
            assert_eq!(fs::read_to_string(&path).unwrap(), foreign);
            assert!(only_entry(&dir));
            fs::remove_dir_all(dir).unwrap();
        }
        // The entry vanishing after the check is not an error.
        let dir = scratch_dir("autostart-remove-vanish");
        let path = install_finish_setup_autostart_in(&dir, gui, config).unwrap();
        assert!(!remove_finish_setup_autostart_with(
            &dir,
            None,
            SYSTEM_ENTRY_FS,
            || fs::remove_file(&path).unwrap(),
            || {},
        )
        .unwrap());
        fs::remove_dir_all(dir).unwrap();

        // A second program writes a file while the first foreign file is
        // being put back: neither is replaced or deleted. The newer one stays
        // in place, the older keeps its private name, and the error names it.
        let dir = scratch_dir("autostart-remove-second-swap");
        let path = install_finish_setup_autostart_in(&dir, gui, config).unwrap();
        let second = "[Desktop Entry]\nExec=a-third-program\n";
        let error = remove_finish_setup_autostart_with(
            &dir,
            None,
            SYSTEM_ENTRY_FS,
            || fs::write(&path, foreign).unwrap(),
            || fs::write(&path, second).unwrap(),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(fs::read_to_string(&path).unwrap(), second);
        let kept: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|kept| kept != &path)
            .collect();
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(fs::read_to_string(&kept[0]).unwrap(), foreign);
        assert!(error.contains(&kept[0].display().to_string()), "{error}");
        fs::remove_dir_all(dir).unwrap();
    }

    // Home directories on some network and FUSE filesystems lack hard links
    // or no-replace renames. Hard links are never needed. Without no-replace
    // renames no entry is created, because it could neither be published
    // atomically nor removed safely, and an existing one is left in place.
    #[test]
    fn the_login_entry_on_filesystems_without_no_replace_renames() {
        fn refuse(_: &Path, _: &Path) -> std::io::Result<()> {
            Err(std::io::Error::from_raw_os_error(libc::EPERM))
        }
        let no_renames = EntryFs {
            rename_no_replace: refuse,
        };
        let gui = Path::new("/usr/bin/wayexpand-gui");
        let config = Path::new("/home/u/.config/wayexpand/expansions.toml");
        let names = |dir: &Path| {
            fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect::<Vec<_>>()
        };

        // Without no-replace renames: no entry is created.
        let dir = scratch_dir("autostart-no-renames");
        let path = dir.join(FINISH_SETUP_AUTOSTART_FILE);
        let error = install_finish_setup_autostart_with(&dir, gui, config, None, no_renames, || {})
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
        assert!(names(&dir).is_empty(), "{:?}", names(&dir));
        // An entry already there is left in place, with how to remove it.
        install_finish_setup_autostart_in(&dir, gui, config).unwrap();
        let error =
            remove_finish_setup_autostart_with(&dir, Some(config), no_renames, || {}, || {})
                .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
        assert!(error.to_string().contains("delete it by hand"), "{error}");
        assert!(path.exists());
        assert_eq!(names(&dir), [FINISH_SETUP_AUTOSTART_FILE]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn finish_setup_autostart_refuses_unsafe_program_paths() {
        let dir = scratch_dir("finish-autostart-unsafe");
        let config = Path::new("/home/u/.config/wayexpand/expansions.toml");
        for gui in [
            "relative/wayexpand-gui",
            "/usr/bin/wayexpand\n-gui",
            "/opt/$x/wayexpand-gui",
            "/opt/a\"b/wayexpand-gui",
            "/opt/a\\b/wayexpand-gui",
            "/opt/`y`/wayexpand-gui",
        ] {
            assert!(install_finish_setup_autostart_in(&dir, Path::new(gui), config).is_err());
        }
        // A relative configuration path is resolved first, so only unsafe
        // characters are refused.
        for config in ["/home/u/$HOME.toml", "/home/u/a\nb.toml"] {
            assert!(install_finish_setup_autostart_in(
                &dir,
                Path::new("/usr/bin/wayexpand-gui"),
                Path::new(config)
            )
            .is_err());
        }
        assert!(!dir.join(FINISH_SETUP_AUTOSTART_FILE).exists());
        assert_eq!(desktop_exec_quote("/opt/100%/x"), "\"/opt/100%%/x\"");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_continuation_records_the_plan_it_paused_with() {
        let dir = scratch_dir("resume-plan");
        let config = dir.join("expansions.toml");
        let build = setup_build_identity("1.3.7-dev+abc", "abc").unwrap();
        let plan = gnome_setup_plan(crate::CompatibilityMode::TrackedFocus, false, false, &build);
        assert_eq!(
            plan,
            "plan-v1;ibus;compatibility-mode=tracked-focus;terminals=false;evdev-apps=false;build=1.3.7-dev+abc@abc"
        );
        assert_ne!(
            plan,
            gnome_setup_plan(crate::CompatibilityMode::TrackedFocus, true, false, &build)
        );
        // Two builds with the same version but different commits differ.
        let other = setup_build_identity("1.3.7-dev+def", "def").unwrap();
        assert_ne!(
            plan,
            gnome_setup_plan(crate::CompatibilityMode::TrackedFocus, false, false, &other)
        );
        // A build whose commit is unknown has no identity.
        assert_eq!(setup_build_identity("1.3.7", "unknown"), None);
        assert_eq!(setup_build_identity("1.3.7", ""), None);
        assert_eq!(setup_build_identity("1.3.7;x", "abc"), None);
        mark_gnome_ibus_setup_resume(&config, Some(&plan)).unwrap();
        assert!(gnome_ibus_setup_resume_transaction_pending(&config));
        assert_eq!(gnome_ibus_setup_resume_plan(&config), Some(plan));
        // A marker without a plan, as older builds wrote, still resumes but
        // reports no plan, so the review is shown.
        mark_gnome_ibus_setup_resume(&config, None).unwrap();
        assert!(gnome_ibus_setup_resume_transaction_pending(&config));
        assert_eq!(gnome_ibus_setup_resume_plan(&config), None);
        // A plan that would break the format is not written.
        mark_gnome_ibus_setup_resume(&config, Some("a\ncreated_at_unix=0")).unwrap();
        assert!(gnome_ibus_setup_resume_transaction_pending(&config));
        assert_eq!(gnome_ibus_setup_resume_plan(&config), None);
        // Anything after the plan line is not a valid transaction.
        let now = unix_now();
        assert!(!is_current_transaction(
            &format!("{}plan=x\nextra\n", transaction(now)),
            DIGEST,
            now
        ));
        // The marker lives in the shared state directory, not in `dir`.
        clear_gnome_ibus_setup_resume(&config).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    const DIGEST: &str = "00ff";
    const TRANSACTION: &str = "0123456789abcdef0123456789abcdef";

    fn transaction(created_at: u64) -> String {
        format!("{MARKER_VERSION}\ndesktop=gnome\nsession=wayland\ncreated_at_unix={created_at}\n{CONFIG_PREFIX}{DIGEST}\n{TRANSACTION_PREFIX}{TRANSACTION}\n")
    }

    fn is_current_transaction(contents: &str, digest: &str, now: u64) -> bool {
        parse_transaction(contents, digest, now).is_some()
    }

    #[test]
    fn resume_requires_matching_gnome_wayland_session() {
        let now = unix_now();
        let current = transaction(now);
        assert!(is_current_transaction(&current, DIGEST, now));
        assert!(!is_current_transaction(
            &current,
            DIGEST,
            now + MAX_RESUME_AGE_SECS + 1
        ));
        assert!(!is_current_transaction(
            &transaction(now + 301),
            DIGEST,
            now
        ));
        assert!(!is_current_transaction(
            &format!("{MARKER_VERSION}\ndesktop=kde\nsession=wayland\ncreated_at_unix={now}\n{CONFIG_PREFIX}{DIGEST}\n"),
            DIGEST,
            now
        ));
        assert!(!is_current_transaction(
            "wayexpand-setup-resume-v1 gnome-ibus\n",
            DIGEST,
            now
        ));
        assert_eq!(
            parse_transaction(&current, DIGEST, now).map(|pending| pending.id),
            Some(TRANSACTION.to_owned())
        );
        // A v3 marker (no transaction) or a malformed transaction id is not
        // a continuation.
        for id_line in [
            "",
            "transaction=\n",
            "transaction=XYZ\n",
            "transaction=0123\n",
        ] {
            let marker = format!("{MARKER_VERSION}\ndesktop=gnome\nsession=wayland\ncreated_at_unix={now}\n{CONFIG_PREFIX}{DIGEST}\n{id_line}");
            assert!(!is_current_transaction(&marker, DIGEST, now), "{id_line:?}");
        }
        // Another configuration's marker, or one naming none (v2), is not
        // this configuration's continuation.
        assert!(!is_current_transaction(&current, "11aa", now));
        assert!(!is_current_transaction(
            &format!("wayexpand-setup-resume-v2\ndesktop=gnome\nsession=wayland\ncreated_at_unix={now}\n"),
            DIGEST,
            now
        ));
    }

    // Two configurations in one directory each have their own continuation:
    // pausing one is not pending for the other, and the other can neither
    // overwrite nor cancel it. Two links to one file are one configuration.
    // Every path to one configuration file reaches one continuation and one
    // login entry: a symbolic link in another directory, a chain of links,
    // a path with `..`, a relative path.
    #[test]
    fn every_path_to_a_configuration_shares_its_continuation_and_entry() {
        use std::os::unix::fs::symlink;
        let dir = scratch_dir("resume-aliases");
        let real_dir = dir.join("config/wayexpand");
        let elsewhere = dir.join("configs");
        fs::create_dir_all(&real_dir).unwrap();
        fs::create_dir_all(elsewhere.join("sub")).unwrap();
        let work = real_dir.join("work.toml");
        fs::write(&work, "").unwrap();
        let linked = elsewhere.join("work.toml");
        symlink(&work, &linked).unwrap();
        let chained = elsewhere.join("chained.toml");
        symlink(&linked, &chained).unwrap();
        let dotted = elsewhere.join("sub/../work.toml");
        let cwd = std::env::current_dir().unwrap();
        let relative = PathBuf::from("../".repeat(cwd.components().count() - 1))
            .join(work.strip_prefix("/").unwrap());
        assert!(relative.is_relative());
        let aliases = [&linked, &chained, &dotted, &relative];

        // One marker, in the state directory, whichever path pauses setup.
        for alias in aliases {
            assert_eq!(
                marker_path(alias),
                marker_path(&work),
                "{}",
                alias.display()
            );
        }
        assert_eq!(
            marker_path(&linked).unwrap().parent(),
            marker_directory().as_deref()
        );
        mark_gnome_ibus_setup_resume(&linked, Some("plan")).unwrap();
        for path in [&work, &chained, &dotted, &relative] {
            assert!(
                gnome_ibus_setup_resume_transaction_pending(path),
                "{}",
                path.display()
            );
            assert_eq!(gnome_ibus_setup_resume_plan(path).as_deref(), Some("plan"));
        }
        assert!(fs::read_dir(&elsewhere).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("setup-resume")));
        // Cancelling through another path cancels it.
        clear_gnome_ibus_setup_resume(&chained).unwrap();
        assert!(!gnome_ibus_setup_resume_marker_present(&work));

        // The login entry: added through a link, recognized and removed
        // through any path, and it opens the real file.
        let autostart = dir.join("autostart");
        let gui = Path::new("/usr/bin/wayexpand-gui");
        let entry_path = install_finish_setup_autostart_in(&autostart, gui, &linked).unwrap();
        let entry = fs::read_to_string(&entry_path).unwrap();
        assert_eq!(entry_config(&entry), Some(fs::canonicalize(&work).unwrap()));
        for path in [&work, &chained, &dotted, &relative] {
            assert!(entry_belongs_to(&entry, path), "{}", path.display());
        }
        assert!(remove_finish_setup_autostart_in(&autostart, Some(&relative)).unwrap());
        assert!(!entry_path.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    // A configuration keeps its identity, and so its continuation, when the
    // file it names comes into existence, disappears, or sits in a
    // directory WayExpand may not write to: a dangling link, a dangling
    // chain, a path under directories that do not exist yet, a deleted
    // target, a read-only configuration directory.
    #[test]
    fn a_configuration_keeps_its_continuation_as_files_come_and_go() {
        use std::os::unix::fs::symlink;
        let dir = scratch_dir("resume-identity-stable");
        let links = dir.join("links");
        fs::create_dir(&links).unwrap();
        // Dangling link, then a chain of dangling links, to a file in
        // directories that do not exist yet.
        let target = dir.join("later/nested/work.toml");
        let link = links.join("work.toml");
        symlink(&target, &link).unwrap();
        let chain = links.join("chain.toml");
        symlink("work.toml", &chain).unwrap();
        let before = [
            marker_path(&link),
            marker_path(&chain),
            marker_path(&target),
        ];
        assert!(before.iter().all(|path| *path == before[0]));
        mark_gnome_ibus_setup_resume(&chain, Some("plan")).unwrap();
        let id = gnome_ibus_setup_resume_transaction(&link).unwrap().id;

        // The target appears: same identity, same continuation.
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "").unwrap();
        for path in [&link, &chain, &target] {
            assert_eq!(marker_path(path), before[0], "{}", path.display());
            assert_eq!(
                gnome_ibus_setup_resume_transaction(path).map(|pending| pending.id),
                Some(id.clone())
            );
        }
        // The target is deleted again: still the same.
        fs::remove_file(&target).unwrap();
        assert_eq!(marker_path(&chain), before[0]);
        assert!(gnome_ibus_setup_resume_transaction_pending(&chain));

        // A read-only configuration directory: the continuation is written
        // to the state directory, never beside the configuration.
        let read_only = dir.join("read-only");
        fs::create_dir(&read_only).unwrap();
        let config = read_only.join("expansions.toml");
        fs::write(&config, "").unwrap();
        fs::set_permissions(&read_only, fs::Permissions::from_mode(0o500)).unwrap();
        // A failed assertion must not leave the directory read-only: its
        // file could then not be deleted, not even by `rm -rf`.
        struct Writable<'a>(&'a Path);
        impl Drop for Writable<'_> {
            fn drop(&mut self) {
                let _ = fs::set_permissions(self.0, fs::Permissions::from_mode(0o700));
            }
        }
        let writable = Writable(&read_only);
        mark_gnome_ibus_setup_resume(&config, None).unwrap();
        assert!(gnome_ibus_setup_resume_transaction_pending(&config));
        assert_eq!(fs::read_dir(&read_only).unwrap().count(), 1);
        clear_gnome_ibus_setup_resume(&config).unwrap();
        assert!(!gnome_ibus_setup_resume_marker_present(&config));
        drop(writable);
        clear_gnome_ibus_setup_resume(&chain).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    // WX-1214-03: a link anywhere in the path, not only the last component,
    // may dangle; the identity must not change when its target appears.
    #[test]
    fn dangling_directory_links_keep_the_identity_when_their_target_appears() {
        use std::os::unix::fs::symlink;
        let dir = scratch_dir("resume-identity-parent-links");
        let canonical = |path: &Path| fs::canonicalize(path).unwrap();

        // ~/config-link -> ~/missing-directory, config in the link.
        let absolute_link = dir.join("config-link");
        symlink(dir.join("missing-directory"), &absolute_link).unwrap();
        let config = absolute_link.join("expansions.toml");
        // A relative link through `..`, and a chain of two directory links.
        fs::create_dir(dir.join("links")).unwrap();
        let relative_link = dir.join("links/relative");
        symlink("../later/./work", &relative_link).unwrap();
        let relative_config = relative_link.join("nested/expansions.toml");
        let chained_link = dir.join("chained");
        symlink("links/relative", &chained_link).unwrap();
        let chained_config = chained_link.join("nested/expansions.toml");

        let before = [
            resolve_config_path(&config),
            resolve_config_path(&relative_config),
            resolve_config_path(&chained_config),
        ];
        assert_eq!(before[0], dir.join("missing-directory/expansions.toml"));
        assert_eq!(before[1], dir.join("later/work/nested/expansions.toml"));
        assert_eq!(before[1], before[2]);
        mark_gnome_ibus_setup_resume(&config, None).unwrap();
        let id = gnome_ibus_setup_resume_transaction(&config).unwrap().id;

        // Everything appears: the same paths as canonicalize, so the same
        // identity and the same continuation.
        fs::create_dir(dir.join("missing-directory")).unwrap();
        fs::write(&config, "").unwrap();
        fs::create_dir_all(dir.join("later/work/nested")).unwrap();
        fs::write(&relative_config, "").unwrap();
        assert_eq!(resolve_config_path(&config), canonical(&config));
        assert_eq!(resolve_config_path(&config), before[0]);
        assert_eq!(
            resolve_config_path(&relative_config),
            canonical(&relative_config)
        );
        assert_eq!(resolve_config_path(&relative_config), before[1]);
        assert_eq!(resolve_config_path(&chained_config), before[2]);
        assert_eq!(
            gnome_ibus_setup_resume_transaction(&config).map(|pending| pending.id),
            Some(id)
        );

        // `..` after a link applies to the link's target, as in the kernel.
        let through_parent = chained_link.join("nested/../nested/expansions.toml");
        assert_eq!(
            resolve_config_path(&through_parent),
            canonical(&through_parent)
        );

        clear_gnome_ibus_setup_resume(&config).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn symlink_loops_resolve_to_a_stable_path_without_hanging() {
        use std::os::unix::fs::symlink;
        let dir = scratch_dir("resume-identity-loops");
        symlink("b", dir.join("a")).unwrap();
        symlink("a", dir.join("b")).unwrap();
        symlink("self", dir.join("self")).unwrap();
        for config in [
            dir.join("a/expansions.toml"),
            dir.join("self"),
            dir.join("b/../a/x.toml"),
        ] {
            let first = resolve_config_path(&config);
            assert_eq!(resolve_config_path(&config), first, "{}", config.display());
            assert_eq!(first, lexically_normal(&config));
        }
        // More links than the kernel follows is a loop too.
        let mut previous = dir.join("end");
        for hop in 0..=MAX_SYMLINK_HOPS {
            let link = dir.join(format!("hop{hop}"));
            symlink(&previous, &link).unwrap();
            previous = link;
        }
        let deep = previous.join("x.toml");
        assert_eq!(resolve_config_path(&deep), lexically_normal(&deep));
        fs::remove_dir_all(dir).unwrap();
    }

    // The marker is read once, through the file it opened: a link in its
    // place, a file another user could have written, or an oversized file
    // is not a continuation.
    #[test]
    fn the_marker_is_validated_through_the_file_it_reads() {
        let dir = scratch_dir("resume-marker-read");
        let config = dir.join("work.toml");
        fs::write(&config, "").unwrap();
        mark_gnome_ibus_setup_resume(&config, Some("plan")).unwrap();
        let marker = marker_path(&config).unwrap();
        let contents = fs::read_to_string(&marker).unwrap();
        assert!(gnome_ibus_setup_resume_transaction_pending(&config));

        // A symbolic link to a valid marker is not followed.
        let elsewhere = dir.join("elsewhere");
        fs::write(&elsewhere, &contents).unwrap();
        fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o600)).unwrap();
        fs::remove_file(&marker).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &marker).unwrap();
        assert!(!gnome_ibus_setup_resume_transaction_pending(&config));
        assert!(!gnome_ibus_setup_resume_marker_present(&config));
        fs::remove_file(&marker).unwrap();

        // Group- or world-accessible: not private, not trusted.
        fs::write(&marker, &contents).unwrap();
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!gnome_ibus_setup_resume_transaction_pending(&config));
        // Oversized, even when it starts with a valid marker.
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(gnome_ibus_setup_resume_transaction_pending(&config));
        let padded = format!("{contents}{}", "x".repeat(MAX_MARKER_BYTES as usize));
        fs::write(&marker, padded).unwrap();
        assert!(!gnome_ibus_setup_resume_transaction_pending(&config));
        clear_gnome_ibus_setup_resume(&config).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    // Each pause is its own transaction. A login entry and a launch from it
    // act only on theirs: after a cancel and a new pause of the same
    // configuration, the old entry's delayed launch removes nothing and
    // continues nothing.
    #[test]
    fn a_delayed_launch_never_touches_a_newer_pause_of_the_same_configuration() {
        let dir = scratch_dir("resume-transactions");
        let config = dir.join("work.toml");
        fs::write(&config, "").unwrap();
        let autostart = dir.join("autostart");
        let gui = Path::new("/usr/bin/wayexpand-gui");

        mark_gnome_ibus_setup_resume(&config, None).unwrap();
        let first = gnome_ibus_setup_resume_transaction(&config).unwrap().id;
        let path = install_finish_setup_autostart_with(
            &autostart,
            gui,
            &config,
            Some(&first),
            SYSTEM_ENTRY_FS,
            || {},
        )
        .unwrap();
        let entry = fs::read_to_string(&path).unwrap();
        assert_eq!(entry_transaction(&entry), Some(first.as_str()));
        assert!(entry.contains(&format!(" {FINISH_SETUP_TRANSACTION_OPTION}{first}\n")));

        // Cancel, then pause again: a new transaction and a new entry.
        clear_gnome_ibus_setup_resume(&config).unwrap();
        mark_gnome_ibus_setup_resume(&config, None).unwrap();
        let second = gnome_ibus_setup_resume_transaction(&config).unwrap().id;
        assert_ne!(first, second);
        install_finish_setup_autostart_with(
            &autostart,
            gui,
            &config,
            Some(&second),
            SYSTEM_ENTRY_FS,
            || {},
        )
        .unwrap();

        // The first entry's delayed launch: nothing of the second is touched.
        let identity = ConfigIdentity::of(&config);
        let launch = |transaction: Option<&str>| {
            let matches = |entry: &str| {
                entry_belongs_to_identity(entry, &identity)
                    && entry_transaction(entry) == transaction
            };
            remove_entry_matching(&autostart, &matches, SYSTEM_ENTRY_FS, || {}, || {}).unwrap()
        };
        assert!(!launch(Some(&first)));
        // A launch from an entry without a transaction neither.
        assert!(!launch(None));
        assert_eq!(
            entry_transaction(&fs::read_to_string(&path).unwrap()),
            Some(second.as_str())
        );
        // The second entry's own launch removes it.
        assert!(launch(Some(&second)));
        assert!(!path.exists());
        // An invalid transaction id is never written into an entry.
        assert!(install_finish_setup_autostart_with(
            &autostart,
            gui,
            &config,
            Some("x; rm -rf ~"),
            SYSTEM_ENTRY_FS,
            || {},
        )
        .is_err());
        clear_gnome_ibus_setup_resume(&config).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    // Setups change the shared GNOME session, so only one reopens at login:
    // a pending setup's entry is not replaced by another configuration's,
    // while an entry whose setup is no longer pending is.
    #[test]
    fn only_one_pending_setup_holds_the_login_entry() {
        let dir = scratch_dir("autostart-one-setup");
        let work = dir.join("work.toml");
        let personal = dir.join("personal.toml");
        fs::write(&work, "").unwrap();
        fs::write(&personal, "").unwrap();
        let autostart = dir.join("autostart");
        let gui = Path::new("/usr/bin/wayexpand-gui");

        mark_gnome_ibus_setup_resume(&work, None).unwrap();
        let path = install_finish_setup_autostart_in(&autostart, gui, &work).unwrap();
        mark_gnome_ibus_setup_resume(&personal, None).unwrap();
        let error = install_finish_setup_autostart_in(&autostart, gui, &personal).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(error.to_string().contains("work.toml"), "{error}");
        assert!(entry_belongs_to(&fs::read_to_string(&path).unwrap(), &work));
        // The same configuration may refresh its own entry.
        install_finish_setup_autostart_in(&autostart, gui, &work).unwrap();
        assert!(entry_belongs_to(&fs::read_to_string(&path).unwrap(), &work));

        // Once work's setup is cancelled, its leftover entry gives way.
        clear_gnome_ibus_setup_resume(&work).unwrap();
        install_finish_setup_autostart_in(&autostart, gui, &personal).unwrap();
        let entry = fs::read_to_string(&path).unwrap();
        assert!(entry_belongs_to(&entry, &personal));
        assert!(!entry_belongs_to(&entry, &work));
        clear_gnome_ibus_setup_resume(&personal).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn continuations_are_bound_to_one_configuration() {
        let dir = scratch_dir("resume-per-config");
        let work = dir.join("work.toml");
        let personal = dir.join("personal.toml");
        fs::write(&work, "").unwrap();
        fs::write(&personal, "").unwrap();
        assert_ne!(marker_path(&work), marker_path(&personal));

        mark_gnome_ibus_setup_resume(&work, Some("work-plan")).unwrap();
        assert!(gnome_ibus_setup_resume_pending_for_session(
            &work, true, true
        ));
        assert!(!gnome_ibus_setup_resume_pending_for_session(
            &personal, true, true
        ));
        assert!(!gnome_ibus_setup_resume_marker_present(&personal));
        assert_eq!(gnome_ibus_setup_resume_plan(&personal), None);

        // The other configuration's own pause and cancel leave it alone.
        mark_gnome_ibus_setup_resume(&personal, Some("personal-plan")).unwrap();
        clear_gnome_ibus_setup_resume(&personal).unwrap();
        assert!(!gnome_ibus_setup_resume_pending_for_session(
            &personal, true, true
        ));
        assert_eq!(
            gnome_ibus_setup_resume_plan(&work).as_deref(),
            Some("work-plan")
        );

        // A marker copied to another configuration's name is not resumed
        // there: the contents name the configuration they belong to.
        fs::copy(marker_path(&work).unwrap(), marker_path(&personal).unwrap()).unwrap();
        assert!(!gnome_ibus_setup_resume_pending_for_session(
            &personal, true, true
        ));
        fs::remove_file(marker_path(&personal).unwrap()).unwrap();

        // A symbolic link to the work file is the work configuration.
        let link = dir.join("link.toml");
        std::os::unix::fs::symlink(&work, &link).unwrap();
        assert_eq!(marker_path(&link), marker_path(&work));
        assert!(gnome_ibus_setup_resume_pending_for_session(
            &link, true, true
        ));

        // A shared v2 marker is never resumed, and cancelling removes it.
        let legacy = directory_of(&work).join(GNOME_IBUS_RESUME_MARKER);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&legacy)
            .unwrap();
        write!(
            file,
            "wayexpand-setup-resume-v2\ndesktop=gnome\nsession=wayland\ncreated_at_unix={}\n",
            unix_now()
        )
        .unwrap();
        drop(file);
        assert!(!gnome_ibus_setup_resume_pending_for_session(
            &personal, true, true
        ));
        clear_gnome_ibus_setup_resume(&work).unwrap();
        assert!(!legacy.exists());
        assert!(!gnome_ibus_setup_resume_pending_for_session(
            &work, true, true
        ));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn marker_is_versioned_private_and_cancelable() {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "wayexpand-setup-resume-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let config = dir.join("expansions.toml");

        mark_gnome_ibus_setup_resume(&config, None).unwrap();
        assert!(gnome_ibus_setup_resume_marker_present(&config));
        assert!(gnome_ibus_setup_resume_pending_for_session(
            &config, true, true
        ));
        assert!(!gnome_ibus_setup_resume_pending_for_session(
            &config, false, true
        ));
        assert!(!gnome_ibus_setup_resume_pending_for_session(
            &config, true, false
        ));
        let payload = fs::read_to_string(marker_path(&config).unwrap()).unwrap();
        assert!(payload.starts_with(
            "wayexpand-setup-resume-v4\ndesktop=gnome\nsession=wayland\ncreated_at_unix="
        ));
        // Private, in a private directory, and nothing beside the configuration.
        let marker = marker_path(&config).unwrap();
        assert_eq!(
            fs::metadata(&marker).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(marker.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);

        clear_gnome_ibus_setup_resume(&config).unwrap();
        assert!(!gnome_ibus_setup_resume_marker_present(&config));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_sync_failure_reports_an_installed_marker() {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "wayexpand-setup-resume-sync-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let config = dir.join("expansions.toml");

        let error = mark_gnome_ibus_setup_resume_with_sync(&config, None, |_| {
            Err(std::io::Error::other("simulated directory sync failure"))
        })
        .unwrap_err();

        assert!(error.marker_is_visible());
        assert!(gnome_ibus_setup_resume_pending_for_session(
            &config, true, true
        ));
        clear_gnome_ibus_setup_resume(&config).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stale_markers_remain_visible_for_diagnostics_but_never_resume() {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let dir = std::env::temp_dir().join(format!(
            "wayexpand-setup-resume-stale-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let config = dir.join("expansions.toml");
        let expired_at = unix_now().saturating_sub(MAX_RESUME_AGE_SECS + 1);
        let path = marker_path(&config).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut marker = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        marker
            .write_all(transaction(expired_at).as_bytes())
            .unwrap();
        marker.sync_all().unwrap();

        assert!(gnome_ibus_setup_resume_marker_present(&config));
        assert!(!gnome_ibus_setup_resume_pending_for_session(
            &config, true, true
        ));
        assert!(!gnome_ibus_setup_resume_pending_for_session(
            &config, true, false
        ));
        clear_gnome_ibus_setup_resume(&config).unwrap();
        assert!(!gnome_ibus_setup_resume_marker_present(&config));
        fs::remove_dir_all(dir).unwrap();
    }
}
