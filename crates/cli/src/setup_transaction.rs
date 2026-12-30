//! The route switch `wayexpand setup` makes when it starts a capture
//! service, as a journaled transaction.
//!
//! Before each change (the systemd user environment, the target unit's
//! enablement, its restart) setup writes the change to a journal under the
//! XDG state directory. A stable home-anchored locator lets recovery find
//! that journal if the environment changes. A failure, or a cancellation the GUI or a
//! terminal requests with SIGTERM or SIGINT, reverses exactly the recorded
//! changes: the target is stopped and its enablement restored, the previous
//! environment is put back, and only then is the previously active service
//! started again and checked to be serving its old route. A run that is
//! killed outright leaves the journal behind, and the next setup run (or
//! `wayexpand setup --recover`) finishes the rollback from it.

use std::{
    collections::BTreeMap,
    env,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicI32, AtomicU8, Ordering},
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::setup::run_setup_command;

pub(crate) const ROUTE_SERVICES: [&str; 4] = [
    "wayexpand.service",
    "wayexpand-input-method.service",
    "wayexpand-evdev.service",
    "wayexpand-control.service",
];

const JOURNAL_VERSION: u32 = 1;
/// How long a restored service may take to serve its previous route again.
const RESTORE_VERIFY_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RouteServiceState {
    pub(crate) unit: String,
    pub(crate) unit_file_state: String,
    pub(crate) active: bool,
}

/// What the previously active daemon reported, so a restore can be checked
/// against it rather than against `systemctl start` returning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ServedRoute {
    pub(crate) source: String,
    pub(crate) route_id: String,
    pub(crate) backend: String,
    pub(crate) connected: bool,
    /// The output route was available (`route_available=true`).
    #[serde(default)]
    pub(crate) output_available: bool,
    /// Matching was running (`matching_available=true`).
    #[serde(default)]
    pub(crate) matching_available: bool,
    /// The configuration loaded without error, and from which file.
    #[serde(default)]
    pub(crate) config_ok: bool,
    #[serde(default)]
    pub(crate) config_path: Option<String>,
    /// The daemon build, so a restore cannot pass with another build.
    #[serde(default)]
    pub(crate) daemon_commit: Option<String>,
    #[serde(default)]
    pub(crate) daemon_version: Option<String>,
    /// Exact daemon process used to test this route. Acceptance must not rely
    /// on insertion evidence from a process that has since restarted.
    #[serde(default)]
    pub(crate) daemon_instance_id: Option<String>,
    /// Content-free hash of the effective validated config used by the trial.
    #[serde(default)]
    pub(crate) config_fingerprint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrialVerificationIdentity {
    pub(crate) daemon_instance_id: String,
    pub(crate) config_fingerprint: String,
}

impl ServedRoute {
    pub(crate) fn from_status(status: &wayexpand_core::DaemonStatus) -> Option<Self> {
        let flag = |name| status.field(name) == Some("true");
        Some(Self {
            source: status.field("source")?.to_owned(),
            route_id: status.field("route_id")?.to_owned(),
            backend: status.field("backend")?.to_owned(),
            connected: status.field("state") == Some("connected"),
            output_available: flag("route_available"),
            matching_available: flag("matching_available"),
            config_ok: status.field("config_state") == Some("ok"),
            config_path: status.field("config_active_path").map(str::to_owned),
            daemon_commit: status.field("daemon_commit").map(str::to_owned),
            daemon_version: status.field("daemon_version").map(str::to_owned),
            daemon_instance_id: status.field("daemon_instance_id").map(str::to_owned),
            config_fingerprint: status.field("config_fingerprint").map(str::to_owned),
        })
    }

    /// Whether `status` shows the same route, build and configuration, with
    /// everything that worked before working again: capture, output,
    /// matching and the configuration. A route that could expand before is
    /// restored only once it can expand again.
    fn restored_by(&self, status: &wayexpand_core::DaemonStatus) -> bool {
        Self::from_status(status).is_some_and(|now| {
            now.source == self.source
                && now.route_id == self.route_id
                && now.backend == self.backend
                && now.daemon_commit == self.daemon_commit
                && now.daemon_version == self.daemon_version
                && now.config_path == self.config_path
                && self.config_fingerprint.as_ref().is_none_or(|expected| {
                    now.config_fingerprint
                        .as_ref()
                        .is_some_and(|actual| rollback_fingerprints_match(expected, actual))
                })
                && (now.connected || !self.connected)
                && (now.output_available || !self.output_available)
                && (now.matching_available || !self.matching_available)
                && (now.config_ok || !self.config_ok)
        })
    }

    fn still_served_by(&self, status: &wayexpand_core::DaemonStatus) -> bool {
        Self::from_status(status).is_some_and(|now| {
            self.same_route_and_configuration(&now)
                && self.daemon_instance_id.is_some()
                && now.daemon_instance_id == self.daemon_instance_id
                && now.connected
                && now.output_available
                && now.config_ok
                && matching_ready_or_waiting_on_application_scope(status)
        })
    }

    fn same_route_and_configuration(&self, now: &Self) -> bool {
        self.same_route_except_configuration(now)
            && self.config_fingerprint.is_some()
            && now.config_fingerprint == self.config_fingerprint
    }

    fn same_route_except_configuration(&self, now: &Self) -> bool {
        now.source == self.source
            && now.route_id == self.route_id
            && now.backend == self.backend
            && now.daemon_commit == self.daemon_commit
            && now.daemon_version == self.daemon_version
            && now.config_path == self.config_path
    }

    pub(crate) fn same_test_runtime_as(&self, now: &Self) -> bool {
        self.same_route_and_configuration(now)
            && self.daemon_instance_id.is_some()
            && now.daemon_instance_id == self.daemon_instance_id
    }

    fn refreshed_trial_route(&self, status: &wayexpand_core::DaemonStatus) -> Option<Self> {
        let current = Self::from_status(status)?;
        (self.same_route_except_configuration(&current)
            && current.daemon_instance_id.is_some()
            && current.config_fingerprint.is_some()
            && current.connected
            && current.output_available
            && current.config_ok
            && matching_ready_or_waiting_on_application_scope(status))
        .then_some(current)
    }
}

/// Main's pre-persistent fingerprint was an HMAC with a process-local key,
/// serialized under the misleading `sha256:` prefix. It cannot match after
/// a daemon restart or upgrade. During rollback only, accept that exact legacy
/// format when the restored daemon otherwise reports the same route, build,
/// config path, and healthy config. New-format fingerprints still require an
/// exact match.
fn rollback_fingerprints_match(expected: &str, actual: &str) -> bool {
    if expected == actual {
        return true;
    }
    let Some(legacy_digest) = expected.strip_prefix("sha256:") else {
        return false;
    };
    legacy_digest.len() == 64
        && legacy_digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        && actual.starts_with("hmac-sha256:v1:")
}

fn matching_ready_or_waiting_on_application_scope(status: &wayexpand_core::DaemonStatus) -> bool {
    matches!(
        (
            status.bool_field("matching_available"),
            status.field("matching_unavailable_reason"),
        ),
        (Some(true), Some("none"))
            | (
                Some(false),
                Some("application_scope_unknown" | "application_scope_denied")
            )
    )
}

fn verification_matches_route(identity: &TrialVerificationIdentity, route: &ServedRoute) -> bool {
    route.daemon_instance_id.as_deref() == Some(identity.daemon_instance_id.as_str())
        && route.config_fingerprint.as_deref() == Some(identity.config_fingerprint.as_str())
}

/// A change setup has started to make. Each is journaled before it is made,
/// so a rollback may reverse one that was interrupted halfway; every
/// reversal is safe to apply to a change that did not happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Step {
    EnvironmentChanged,
    TargetEnabled,
    TargetRestarted,
    /// The other enabled routes were disabled after the new one became
    /// ready, so exactly one route starts at the next login.
    OthersDisabled,
    ManagedFilesChanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ManagedFileState {
    path: PathBuf,
    contents: Option<Vec<u8>>,
    #[serde(default)]
    expected_after: Option<Vec<u8>>,
    mode: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RouteJournal {
    version: u32,
    pub(crate) target: String,
    pub(crate) previous_services: Vec<RouteServiceState>,
    pub(crate) previous_route: Option<ServedRoute>,
    /// The previous manager value of every variable setup changes; `None`
    /// means it was unset.
    pub(crate) environment: BTreeMap<String, Option<String>>,
    /// The graphical/logind session in which the manager environment was
    /// captured. Missing on journals written by older versions; those are
    /// conservatively treated as belonging to another session.
    #[serde(default)]
    session_identity: Option<SessionIdentity>,
    pub(crate) steps: Vec<Step>,
    /// Written, durably, before setup reports success. A journal found with
    /// this set belongs to a completed switch whose cleanup was cut short:
    /// recovery removes it and undoes nothing.
    #[serde(default)]
    pub(crate) committed: bool,
    /// A committed route whose first real insertion has not yet been
    /// confirmed. Keep its previous-route snapshot until the user confirms
    /// the route or explicitly rolls it back.
    #[serde(default)]
    pub(crate) unverified_trial: bool,
    #[serde(default)]
    pub(crate) trial_route: Option<ServedRoute>,
    #[serde(default)]
    managed_files: Vec<ManagedFileState>,
}

/// The reversals a rollback of `journal` performs, in order. Kept separate
/// from running them so the plan can be tested without systemd.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reversal {
    StopTarget,
    RestoreTargetEnablement(Option<String>),
    RestoreOtherEnablement(String, String),
    RestoreEnvironment,
    RestoreManagedFiles,
    StartPrevious(String),
    VerifyPrevious,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RollbackContext {
    /// The process that captured the prior environment is still running.
    Immediate,
    /// Recovery is running after an earlier setup process stopped.
    InterruptedRecovery,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecoveryPlan {
    restore_environment: bool,
    reversals: Vec<Reversal>,
}

impl RouteJournal {
    pub(crate) fn new(
        target: &str,
        previous_services: Vec<RouteServiceState>,
        previous_route: Option<ServedRoute>,
    ) -> Self {
        Self {
            version: JOURNAL_VERSION,
            target: target.to_owned(),
            previous_services,
            previous_route,
            environment: BTreeMap::new(),
            session_identity: Some(SessionIdentity::capture()),
            steps: Vec::new(),
            committed: false,
            unverified_trial: false,
            trial_route: None,
            managed_files: Vec::new(),
        }
    }

    /// The other routes that were enabled before the switch. Only one route
    /// may stay enabled, so a successful switch disables these.
    pub(crate) fn displaced_routes(&self) -> impl Iterator<Item = &RouteServiceState> {
        self.previous_services.iter().filter(|state| {
            state.unit != self.target
                && matches!(
                    state.unit_file_state.as_str(),
                    "enabled" | "enabled-runtime"
                )
        })
    }

    pub(crate) fn reversals(&self) -> Vec<Reversal> {
        if self.committed && !self.unverified_trial {
            return Vec::new();
        }
        let touched_target = self
            .steps
            .iter()
            .any(|step| matches!(step, Step::TargetEnabled | Step::TargetRestarted));
        let restarted = self.steps.contains(&Step::TargetRestarted);
        let mut plan = Vec::new();
        if touched_target {
            // Stopping comes first, so the environment is never restored
            // underneath a running replacement.
            if restarted {
                plan.push(Reversal::StopTarget);
            }
            plan.push(Reversal::RestoreTargetEnablement(
                self.previous_services
                    .iter()
                    .find(|state| state.unit == self.target)
                    .map(|state| state.unit_file_state.clone()),
            ));
        }
        if self.steps.contains(&Step::OthersDisabled) {
            plan.extend(self.displaced_routes().map(|state| {
                Reversal::RestoreOtherEnablement(state.unit.clone(), state.unit_file_state.clone())
            }));
        }
        if self.steps.contains(&Step::EnvironmentChanged) && !self.environment.is_empty() {
            plan.push(Reversal::RestoreEnvironment);
        }
        if self.steps.contains(&Step::ManagedFilesChanged) {
            plan.push(Reversal::RestoreManagedFiles);
        }
        // Only a restart displaced anything that was running: the target's
        // Conflicts= stopped the other route, or the target itself was
        // restarted with the new environment.
        if restarted {
            let active = self
                .previous_services
                .iter()
                .filter(|state| state.active)
                .map(|state| state.unit.clone())
                .collect::<Vec<_>>();
            let any_active = !active.is_empty();
            plan.extend(active.into_iter().map(Reversal::StartPrevious));
            if any_active && self.previous_route.is_some() {
                plan.push(Reversal::VerifyPrevious);
            }
        }
        plan
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SessionIdentity {
    boot_id: Option<String>,
    session_id: Option<String>,
    session_type: Option<String>,
    runtime_dir: Option<String>,
    wayland_display: Option<String>,
    display: Option<String>,
    compositor_signature: Option<String>,
    sockets: BTreeMap<String, FileIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FileIdentity {
    device: u64,
    inode: u64,
}

impl SessionIdentity {
    fn capture() -> Self {
        use std::os::unix::fs::MetadataExt;

        let get = |name: &str| env::var(name).ok().filter(|value| !value.is_empty());
        let runtime_dir = get("XDG_RUNTIME_DIR");
        // SAFETY: getuid cannot fail.
        let uid = unsafe { libc::getuid() };
        let mut candidates = BTreeMap::new();
        if let Some(display) = get("WAYLAND_DISPLAY") {
            let path = if Path::new(&display).is_absolute() {
                PathBuf::from(&display)
            } else {
                runtime_dir
                    .as_deref()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}")))
                    .join(display)
            };
            candidates.insert("wayland".to_owned(), path);
        }
        for name in ["SWAYSOCK", "NIRI_SOCKET"] {
            if let Some(path) = get(name) {
                candidates.insert(name.to_owned(), PathBuf::from(path));
            }
        }
        if let Some(display) = get("DISPLAY") {
            if let Some(number) = display
                .strip_prefix(':')
                .and_then(|value| value.split('.').next())
                .and_then(|value| value.parse::<u32>().ok())
            {
                candidates.insert(
                    "x11".to_owned(),
                    PathBuf::from(format!("/tmp/.X11-unix/X{number}")),
                );
            }
        }
        let sockets = candidates
            .into_iter()
            .filter_map(|(name, path)| {
                let metadata = fs::metadata(path).ok()?;
                Some((
                    name,
                    FileIdentity {
                        device: metadata.dev(),
                        inode: metadata.ino(),
                    },
                ))
            })
            .collect();
        Self {
            boot_id: fs::read_to_string("/proc/sys/kernel/random/boot_id")
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
            session_id: get("XDG_SESSION_ID"),
            session_type: get("XDG_SESSION_TYPE"),
            runtime_dir,
            wayland_display: get("WAYLAND_DISPLAY"),
            display: get("DISPLAY"),
            compositor_signature: get("HYPRLAND_INSTANCE_SIGNATURE"),
            sockets,
        }
    }

    fn is_same_session(&self, current: &Self) -> bool {
        if self.boot_id.is_none() || self.boot_id != current.boot_id {
            return false;
        }
        let session_anchor_matches = match (&self.session_id, &current.session_id) {
            (Some(recorded), Some(now)) => recorded == now,
            _ => !self.sockets.is_empty() && self.sockets == current.sockets,
        };
        if !session_anchor_matches {
            return false;
        }
        self.session_type == current.session_type
            && self.runtime_dir == current.runtime_dir
            && self.wayland_display == current.wayland_display
            && self.display == current.display
            && self.compositor_signature == current.compositor_signature
            && self.sockets == current.sockets
    }

    /// Whether the available evidence proves that the two snapshots belong
    /// to different graphical sessions. Missing evidence remains Unknown:
    /// CI and minimal compositor launchers do not always expose logind IDs or
    /// IPC socket paths, and that absence alone must not suppress an
    /// immediate in-process rollback.
    fn is_definitely_different(&self, current: &Self) -> bool {
        fn differs<T: PartialEq>(old: &Option<T>, new: &Option<T>) -> bool {
            matches!((old, new), (Some(old), Some(new)) if old != new)
        }

        differs(&self.boot_id, &current.boot_id)
            || differs(&self.session_id, &current.session_id)
            || differs(&self.session_type, &current.session_type)
            || differs(&self.runtime_dir, &current.runtime_dir)
            || differs(&self.wayland_display, &current.wayland_display)
            || differs(&self.display, &current.display)
            || differs(&self.compositor_signature, &current.compositor_signature)
            || (!self.sockets.is_empty()
                && !current.sockets.is_empty()
                && self.sockets != current.sockets)
    }
}

fn current_journal_path() -> Result<PathBuf> {
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    let state = env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| password_database_home(uid).map(|home| home.join(".local/state")))
        .context("cannot locate the user's state directory")?;
    Ok(state.join("wayexpand/setup-route-transaction.json"))
}

fn coordination_directory() -> Result<PathBuf> {
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    password_database_home(uid)
        .map(|home| home.join(".local/state/wayexpand"))
        .context("cannot locate the user's setup coordination directory")
}

fn journal_locator_path() -> Result<PathBuf> {
    Ok(coordination_directory()?.join("setup-route-transaction.location"))
}

/// The stable locator is anchored in the account's passwd home, not in
/// process environment. It points at the XDG-selected journal so changing
/// XDG_STATE_HOME between setup and recovery cannot hide an active rollback.
fn journal_path() -> Result<PathBuf> {
    let locator = journal_locator_path()?;
    journal_path_from_locator(&locator, current_journal_path)
}

fn journal_path_from_locator(
    locator: &Path,
    fallback: impl FnOnce() -> Result<PathBuf>,
) -> Result<PathBuf> {
    match fs::read_link(locator) {
        Ok(path) => {
            if !path.is_absolute() {
                bail!(
                    "the setup journal locator {} is not an absolute path",
                    locator.display()
                );
            }
            Ok(path)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => fallback(),
        Err(error) => Err(error).with_context(|| format!("could not read {}", locator.display())),
    }
}

fn remember_journal_path(path: &Path) -> Result<()> {
    use std::os::unix::fs::symlink;
    if !path.is_absolute() {
        bail!("setup journal path must be absolute");
    }
    let locator = journal_locator_path()?;
    let directory = locator.parent().expect("the locator path has a parent");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .with_context(|| format!("could not create {}", directory.display()))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = locator.with_extension(format!("location.{}.{}.tmp", std::process::id(), now));
    let written = (|| {
        symlink(path, &temporary)
            .with_context(|| format!("could not stage {}", temporary.display()))?;
        fs::rename(&temporary, &locator)
            .with_context(|| format!("could not update {}", locator.display()))
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written?;
    sync_directory(directory)
}

fn forget_journal_path(path: &Path) -> Result<()> {
    let locator = journal_locator_path()?;
    let current = match fs::read_link(&locator) {
        Ok(value) => value,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", locator.display()))
        }
    };
    if current != path {
        return Ok(());
    }
    match fs::remove_file(&locator) {
        Ok(()) => sync_directory(locator.parent().expect("locator has a parent")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("could not remove {}", locator.display())),
    }
}

/// Flush a directory's entries, so a rename or removal in it survives a
/// crash of the machine and not only of this process.
fn sync_directory(directory: &Path) -> Result<()> {
    fs::File::open(directory)
        .and_then(|directory| directory.sync_all())
        .with_context(|| format!("could not flush {}", directory.display()))
}

/// Replace the journal atomically and durably: write a temporary file,
/// flush it, rename it over the journal, then flush the directory. Only
/// after this returns may setup make the change the journal announces.
fn write_journal_at(path: &Path, journal: &RouteJournal) -> Result<()> {
    write_journal_at_with(path, journal, sync_directory).map_err(anyhow::Error::from)
}

#[derive(Debug)]
enum JournalWriteError {
    BeforeVisible(anyhow::Error),
    VisibleNotDurable(anyhow::Error),
}

impl std::fmt::Display for JournalWriteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BeforeVisible(error) => write!(formatter, "journal was not replaced: {error}"),
            Self::VisibleNotDurable(error) => write!(
                formatter,
                "journal replacement is visible, but directory durability is unknown: {error}"
            ),
        }
    }
}

impl std::error::Error for JournalWriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BeforeVisible(error) | Self::VisibleNotDurable(error) => Some(error.as_ref()),
        }
    }
}

fn write_journal_at_with(
    path: &Path,
    journal: &RouteJournal,
    sync_parent: impl FnOnce(&Path) -> Result<()>,
) -> std::result::Result<(), JournalWriteError> {
    let directory = path.parent().expect("the journal path has a parent");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .with_context(|| format!("could not create {}", directory.display()))
        .map_err(JournalWriteError::BeforeVisible)?;
    let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let replaced = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .with_context(|| format!("could not write {}", temporary.display()))?;
        file.write_all(&serde_json::to_vec(journal)?)?;
        file.sync_all()?;
        fs::rename(&temporary, path).with_context(|| format!("could not write {}", path.display()))
    })();
    if let Err(error) = replaced {
        let _ = fs::remove_file(&temporary);
        return Err(JournalWriteError::BeforeVisible(error));
    }
    sync_parent(directory).map_err(JournalWriteError::VisibleNotDurable)
}

fn read_journal_at(path: &Path) -> Result<Option<RouteJournal>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", path.display()))
        }
    };
    let journal: RouteJournal = serde_json::from_slice(&bytes).with_context(|| {
        format!(
            "the interrupted-setup journal {} is unreadable; inspect `systemctl --user status` and remove it once the services are as you want them",
            path.display()
        )
    })?;
    if journal.version != JOURNAL_VERSION || !ROUTE_SERVICES.contains(&journal.target.as_str()) {
        bail!(
            "the interrupted-setup journal {} was written by another WayExpand version; inspect `systemctl --user status` and remove it once the services are as you want them",
            path.display()
        );
    }
    Ok(Some(journal))
}

/// Move an unreadable or incompatible recovery journal aside without applying
/// any recorded actions. A journal this build can safely recover must use the
/// normal recovery operation instead.
pub(crate) fn quarantine_unreadable_journal(_lock: &SetupLock) -> Result<Option<PathBuf>> {
    let path = journal_path()?;
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            forget_journal_path(&path)?;
            return Ok(None);
        }
        Err(error) => {
            return Err(error).with_context(|| format!("could not inspect {}", path.display()))
        }
    };
    if metadata.uid() != unsafe { libc::getuid() } {
        bail!("cannot quarantine setup recovery record because it is not owned by this user");
    }
    if metadata.file_type().is_file() {
        if let Ok(bytes) = fs::read(&path) {
            if let Ok(journal) = serde_json::from_slice::<RouteJournal>(&bytes) {
                if metadata.permissions().mode() & 0o077 == 0
                    && journal.version == JOURNAL_VERSION
                    && ROUTE_SERVICES.contains(&journal.target.as_str())
                {
                    bail!("this recovery record is readable by the current build; run `wayexpand setup --recover` instead");
                }
            }
        }
    } else if !metadata.file_type().is_symlink() {
        bail!("setup recovery record is not a regular file or symlink; it was not moved");
    }
    let parent = path
        .parent()
        .context("setup recovery record has no parent")?;
    let name = path
        .file_name()
        .context("setup recovery record has no name")?
        .to_string_lossy();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let destination = (0..100)
        .map(|attempt| {
            parent.join(format!(
                "{name}.quarantined.{}.{}.{}.json",
                std::process::id(),
                now,
                attempt
            ))
        })
        .find(|candidate| {
            fs::symlink_metadata(candidate)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        })
        .context("could not allocate a unique quarantine file name")?;
    fs::rename(&path, &destination).with_context(|| {
        format!(
            "could not preserve unreadable recovery record as {}",
            destination.display()
        )
    })?;
    sync_directory(parent)?;
    forget_journal_path(&path)?;
    Ok(Some(destination))
}

fn capture_managed_files(changes: &[(PathBuf, Option<Vec<u8>>)]) -> Result<Vec<ManagedFileState>> {
    changes
        .iter()
        .map(|(path, expected_after)| {
            let metadata = match fs::symlink_metadata(path) {
                Ok(metadata) if metadata.file_type().is_file() => Some(metadata),
                Ok(_) => bail!(
                    "managed route file {} is not a regular file",
                    path.display()
                ),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot inspect {}", path.display()))
                }
            };
            let contents = match &metadata {
                Some(metadata) if metadata.len() <= 1024 * 1024 => Some(fs::read(path)?),
                Some(_) => bail!(
                    "managed route file {} exceeds the setup transaction limit",
                    path.display()
                ),
                None => None,
            };
            Ok(ManagedFileState {
                path: path.clone(),
                contents,
                expected_after: expected_after.clone(),
                mode: metadata.map_or(0o600, |metadata| metadata.permissions().mode() & 0o777),
            })
        })
        .collect()
}

pub(crate) fn write_managed_file(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .context("managed file has no parent directory")?;
    fs::create_dir_all(parent)?;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Some(metadata),
        Ok(_) => bail!(
            "managed route file {} is not a regular file",
            path.display()
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error).with_context(|| format!("cannot inspect {}", path.display()))
        }
    };
    let mode = metadata.map_or(0o644, |metadata| metadata.permissions().mode() & 0o777);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = parent.join(format!(".wayexpand-setup-{}-{nonce}", std::process::id()));
    let mut output = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(mode)
        .open(&temporary)?;
    output.write_all(contents)?;
    output.sync_all()?;
    drop(output);
    fs::rename(&temporary, path)?;
    sync_directory(parent)
}

fn restore_managed_files(files: &[ManagedFileState]) -> Result<()> {
    for file in files {
        let current = match fs::symlink_metadata(&file.path) {
            Ok(metadata) if metadata.file_type().is_file() && metadata.len() <= 1024 * 1024 => {
                Some(fs::read(&file.path)?)
            }
            Ok(_) => bail!(
                "managed route file {} changed type during setup; leaving it untouched",
                file.path.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("cannot inspect {}", file.path.display()))
            }
        };
        if current == file.contents {
            continue;
        }
        if current != file.expected_after {
            bail!(
                "managed route file {} changed after setup; leaving the newer contents untouched",
                file.path.display()
            );
        }
        if let Some(contents) = &file.contents {
            write_managed_file(&file.path, contents)?;
            fs::set_permissions(&file.path, fs::Permissions::from_mode(file.mode))?;
        } else {
            match fs::remove_file(&file.path) {
                Ok(()) => sync_directory(file.path.parent().expect("managed file has a parent"))?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("could not remove {}", file.path.display()))
                }
            }
        }
    }
    Ok(())
}

fn remove_journal_at(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("could not remove {}", path.display()))
        }
    }
    sync_directory(path.parent().expect("the journal path has a parent"))?;
    forget_journal_path(path)
}

// --- the per-user setup lock -------------------------------------------

/// Held for the whole of a route switch, a recovery and a login refresh,
/// so no two of them change services, the environment or the journal at
/// once (two GUI windows, or a terminal setup beside the GUI). Released
/// when dropped, or by the kernel when the process dies.
pub(crate) struct SetupLock {
    // The home-based lock is canonical. While the old runtime-directory lock
    // is present, also hold it so an already-running pre-upgrade setup still
    // coordinates with this process.
    _files: Vec<fs::File>,
}

impl Drop for SetupLock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // An flock lock belongs to the open file description, not to this
        // descriptor. A process spawned by any thread copies the descriptor
        // table and holds that description until it execs (close-on-exec
        // acts only then), so closing our descriptor alone can leave the
        // lock held after setup has finished. LOCK_UN releases it for every
        // copy.
        for file in &self._files {
            // SAFETY: flock on a descriptor this lock owns.
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

pub(crate) fn acquire_setup_lock() -> Result<SetupLock> {
    use std::os::unix::fs::MetadataExt;
    let mut lock = acquire_setup_lock_at(&canonical_lock_path()?)?;
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    let legacy_runtime = PathBuf::from(format!("/run/user/{uid}"));
    if fs::metadata(&legacy_runtime)
        .is_ok_and(|metadata| metadata.is_dir() && metadata.uid() == uid)
    {
        let mut legacy = acquire_setup_lock_at(&legacy_runtime.join("wayexpand-setup.lock"))?;
        lock._files.append(&mut legacy._files);
    }
    Ok(lock)
}

/// Serialize a setup mutation and recover any interrupted route switch before
/// the caller changes user or desktop configuration.
pub(crate) fn acquire_recovered_setup_lock() -> Result<SetupLock> {
    let lock = acquire_setup_lock()?;
    recover_interrupted(&lock)?;
    Ok(lock)
}

/// The canonical lock is anchored in the password-database home, independent
/// of the process environment. The caller also acquires the previous
/// runtime-directory lock when it exists to coordinate with an older process.
fn canonical_lock_path() -> Result<PathBuf> {
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    let home = password_database_home(uid)
        .context("cannot locate the setup lock: the user has no home directory")?;
    Ok(home.join(".local/state/wayexpand/setup.lock"))
}

fn password_database_home(uid: libc::uid_t) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: passwd is plain data filled in by getpwuid_r.
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result = std::ptr::null_mut();
    // SAFETY: every pointer refers to storage that outlives the call.
    let status = unsafe {
        libc::getpwuid_r(
            uid,
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() || entry.pw_dir.is_null() {
        return None;
    }
    // SAFETY: getpwuid_r succeeded, so pw_dir is a NUL-terminated string in buffer.
    let home = unsafe { std::ffi::CStr::from_ptr(entry.pw_dir) };
    let home = PathBuf::from(std::ffi::OsStr::from_bytes(home.to_bytes()));
    home.is_absolute().then_some(home)
}

fn acquire_setup_lock_at(path: &std::path::Path) -> Result<SetupLock> {
    use std::os::fd::AsRawFd;
    let directory = path.parent().expect("the lock path has a parent");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .with_context(|| format!("could not create {}", directory.display()))?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("could not open {}", path.display()))?;
    // SAFETY: flock on a descriptor this function owns.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::WouldBlock {
            bail!("another WayExpand setup, recovery or login refresh is running; wait for it to finish and try again");
        }
        return Err(error).with_context(|| format!("could not lock {}", path.display()));
    }
    Ok(SetupLock { _files: vec![file] })
}

// --- cancellation -----------------------------------------------------

// One state, so a cancellation and a commit cannot both claim the same
// moment: whichever moves it out of ACTIVE first decides the outcome.
const IDLE: u8 = 0;
const ACTIVE: u8 = 1;
const CANCELLED: u8 = 2;
const COMMITTING: u8 = 3;
static TRANSACTION_STATE: AtomicU8 = AtomicU8::new(IDLE);
/// A signal that arrived while the commit was being written; it is acted
/// on once the commit is complete and reported.
static DEFERRED_SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_termination_signal(signal: libc::c_int) {
    match TRANSACTION_STATE.compare_exchange(ACTIVE, CANCELLED, Ordering::SeqCst, Ordering::SeqCst)
    {
        Ok(_) | Err(CANCELLED) => {}
        Err(COMMITTING) => DEFERRED_SIGNAL.store(signal, Ordering::SeqCst),
        Err(_) => {
            // Nothing to undo: end as the default action would.
            // SAFETY: _exit is async-signal-safe.
            unsafe { libc::_exit(128 + signal) };
        }
    }
}

fn install_cancellation_handler() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        for signal in [libc::SIGTERM, libc::SIGINT] {
            // SAFETY: the handler only touches atomics and calls _exit.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction =
                    on_termination_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
                action.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut action.sa_mask);
                libc::sigaction(signal, &action, std::ptr::null_mut());
            }
        }
    });
}

/// Tests that drive the process-wide transaction state, or that call code
/// which reads it (anything reaching [`check_cancelled`]), take this, so a
/// test that briefly simulates a cancellation cannot fail another one.
#[cfg(test)]
pub(crate) static TRANSACTION_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Fail with a cancellation error once SIGTERM or SIGINT arrived during the
/// route switch. Long waits call this so the rollback can run.
pub(crate) fn check_cancelled() -> Result<()> {
    if TRANSACTION_STATE.load(Ordering::SeqCst) == CANCELLED {
        bail!("setup was cancelled");
    }
    Ok(())
}

// --- the transaction --------------------------------------------------

pub(crate) fn snapshot_route_services() -> Result<Vec<RouteServiceState>> {
    let mut states = Vec::new();
    for unit in ROUTE_SERVICES {
        let (status, output) = crate::setup_ibus::command_output_with_status(
            "systemctl",
            &[
                "--user",
                "show",
                unit,
                "--property=LoadState",
                "--property=UnitFileState",
                "--property=ActiveState",
            ],
        )
        .ok_or_else(|| anyhow::anyhow!("could not inspect {unit} before setup"))?;
        if !status.success() {
            bail!("systemd could not inspect {unit} before setup");
        }
        let fields = output
            .lines()
            .filter_map(|line| line.split_once('='))
            .collect::<std::collections::HashMap<_, _>>();
        if fields.get("LoadState").copied().unwrap_or_default() == "not-found" {
            continue;
        }
        let unit_file_state = fields.get("UnitFileState").copied().unwrap_or_default();
        let active_state = fields.get("ActiveState").copied().unwrap_or_default();
        if unit_file_state.is_empty() || active_state.is_empty() {
            bail!("systemd returned incomplete state for {unit}; setup made no service changes");
        }
        states.push(RouteServiceState {
            unit: unit.to_owned(),
            unit_file_state: unit_file_state.to_owned(),
            active: active_state == "active",
        });
    }
    Ok(states)
}

/// A route switch in progress. Every mutation goes through [`Self::record`]
/// first, so the journal on disk always covers what may have changed.
pub(crate) struct RouteTransaction {
    journal: RouteJournal,
    path: PathBuf,
}

/// How [`RouteTransaction::commit`] ended.
pub(crate) enum CommitOutcome {
    /// The commit is on disk; the new route stays.
    Committed,
    /// The route stays active, and the durable previous-route snapshot is
    /// retained until insertion is verified or the user rolls it back.
    UnverifiedTrialPending,
    /// A cancellation came first; the caller rolls back.
    Cancelled(RouteTransaction),
    /// The commit could not be recorded, so recovery would undo the switch
    /// later; the caller rolls back now instead.
    NotRecorded(RouteTransaction, anyhow::Error),
    /// The committed marker was renamed into place, but directory durability
    /// could not be confirmed. Do not roll back: recovery may already observe
    /// this committed marker.
    DurabilityUncertain(anyhow::Error),
}

impl RouteTransaction {
    pub(crate) fn begin(journal: RouteJournal) -> Result<Self> {
        let path = journal_path()?;
        remember_journal_path(&path)?;
        match Self::begin_at(path.clone(), journal) {
            Ok(transaction) => Ok(transaction),
            Err(error) => {
                let _ = forget_journal_path(&path);
                Err(error)
            }
        }
    }

    fn begin_at(path: PathBuf, journal: RouteJournal) -> Result<Self> {
        install_cancellation_handler();
        DEFERRED_SIGNAL.store(0, Ordering::SeqCst);
        write_journal_at(&path, &journal)?;
        TRANSACTION_STATE.store(ACTIVE, Ordering::SeqCst);
        Ok(Self { journal, path })
    }

    pub(crate) fn record_environment(
        &mut self,
        previous: &BTreeMap<String, Option<String>>,
    ) -> Result<()> {
        check_cancelled()?;
        self.journal.environment = previous.clone();
        self.journal.steps.push(Step::EnvironmentChanged);
        write_journal_at(&self.path, &self.journal)
    }

    /// Record exact managed drop-in contents before changing them. The
    /// expected replacement lets rollback preserve a user's later edit.
    pub(crate) fn record_managed_files(
        &mut self,
        changes: &[(PathBuf, Option<Vec<u8>>)],
    ) -> Result<()> {
        check_cancelled()?;
        self.journal.managed_files = capture_managed_files(changes)?;
        self.journal.steps.push(Step::ManagedFilesChanged);
        write_journal_at(&self.path, &self.journal)
    }

    pub(crate) fn record(&mut self, step: Step) -> Result<()> {
        check_cancelled()?;
        self.journal.steps.push(step);
        write_journal_at(&self.path, &self.journal)
    }

    pub(crate) fn displaced_routes(&self) -> impl Iterator<Item = &RouteServiceState> {
        self.journal.displaced_routes()
    }

    /// Keep the changes. A cancellation that arrived before this point
    /// wins: the commit is refused and the caller rolls back. One arriving
    /// while the commit is written is held until it is complete, then the
    /// process ends reporting that setup had already committed.
    #[cfg(test)]
    pub(crate) fn commit(self) -> CommitOutcome {
        self.commit_with(false, |path, journal| {
            write_journal_at_with(path, journal, sync_directory)
        })
    }

    /// Commit only if the exact route requested by setup is still the
    /// connected, output-ready route. This closes the gap between the first
    /// readiness check (and an optional user insertion test) and the durable
    /// transaction commit.
    pub(crate) fn commit_for_route(
        self,
        expected: &crate::setup_service::ExpectedSetupRoute,
        retain_for_trial: bool,
        tested_route: Option<&ServedRoute>,
    ) -> CommitOutcome {
        let current = crate::doctor::status::read_daemon_status()
            .map(|response| wayexpand_core::DaemonStatus::parse(&response))
            .ok();
        let Some(status) = current else {
            return CommitOutcome::NotRecorded(
                self,
                anyhow::anyhow!(
                    "the active route could not be verified immediately before setup commit"
                ),
            );
        };
        if !crate::setup_service::committed_route_matches(&status, expected) {
            return CommitOutcome::NotRecorded(
                self,
                anyhow::anyhow!(
                    "the active daemon no longer matches the requested route and configuration; setup was not committed"
                ),
            );
        }
        if let Some(tested_route) = tested_route {
            let Some(current_route) = ServedRoute::from_status(&status) else {
                return CommitOutcome::NotRecorded(
                    self,
                    anyhow::anyhow!(
                        "the active route identity could not be checked after the insertion test"
                    ),
                );
            };
            if !tested_route.same_test_runtime_as(&current_route) {
                return CommitOutcome::NotRecorded(
                    self,
                    anyhow::anyhow!("the daemon or effective configuration changed during the insertion test; the route was not marked verified"),
                );
            }
        }
        let mut transaction = self;
        if retain_for_trial {
            let Some(route) = ServedRoute::from_status(&status) else {
                return CommitOutcome::NotRecorded(
                    transaction,
                    anyhow::anyhow!("the active route could not be recorded for setup recovery"),
                );
            };
            transaction.journal.unverified_trial = true;
            transaction.journal.trial_route = Some(route);
        }
        transaction.commit_with(retain_for_trial, |path, journal| {
            write_journal_at_with(path, journal, sync_directory)
        })
    }

    fn commit_with(
        mut self,
        retain_for_trial: bool,
        write: impl FnOnce(&Path, &RouteJournal) -> std::result::Result<(), JournalWriteError>,
    ) -> CommitOutcome {
        if TRANSACTION_STATE
            .compare_exchange(ACTIVE, COMMITTING, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return CommitOutcome::Cancelled(self);
        }
        // The commit is durable before it is reported. If it cannot be
        // written, the journal on disk still describes an unfinished switch
        // that a later recovery would undo, so undo it now instead.
        self.journal.committed = true;
        if let Err(error) = write(&self.path, &self.journal) {
            match error {
                JournalWriteError::BeforeVisible(error) => {
                    self.journal.committed = false;
                    TRANSACTION_STATE.store(ACTIVE, Ordering::SeqCst);
                    return CommitOutcome::NotRecorded(self, error);
                }
                JournalWriteError::VisibleNotDurable(error) => {
                    // The path now names a committed journal. Rolling back
                    // while that marker is visible could make recovery treat
                    // an interrupted rollback as a completed setup.
                    TRANSACTION_STATE.store(IDLE, Ordering::SeqCst);
                    return CommitOutcome::DurabilityUncertain(error);
                }
            }
        }
        println!("WAYEXPAND_SETUP_ROLLBACK=committed");
        TRANSACTION_STATE.store(IDLE, Ordering::SeqCst);
        if retain_for_trial {
            println!("WAYEXPAND_SETUP_ROLLBACK=unverified-trial-pending");
        } else if let Err(error) = remove_journal_at(&self.path) {
            // Harmless: the record says the switch completed, so recovery
            // only removes it.
            eprintln!("warning: setup completed, but its finished record could not be removed ({error:#}); the next setup removes it without undoing anything");
        }
        let signal = DEFERRED_SIGNAL.swap(0, Ordering::SeqCst);
        if signal != 0 {
            use std::io::Write as _;
            let _ = std::io::stdout().flush();
            eprintln!(
                "Setup had already finished when it was cancelled; the new route stays enabled."
            );
            // SAFETY: ends the process as the deferred signal would have.
            unsafe { libc::_exit(128 + signal) };
        }
        if retain_for_trial {
            CommitOutcome::UnverifiedTrialPending
        } else {
            CommitOutcome::Committed
        }
    }

    /// Reverse the recorded changes. The journal is removed only when every
    /// reversal succeeded, so `--recover` can retry the rest.
    pub(crate) fn roll_back(self) -> Result<RollbackOutcome> {
        let outcome = roll_back_journal_at(&self.path, &self.journal, RollbackContext::Immediate);
        TRANSACTION_STATE.store(IDLE, Ordering::SeqCst);
        outcome
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RollbackOutcome {
    /// Nothing had been changed yet.
    NothingChanged,
    /// Everything changed was reversed, and a displaced service is serving
    /// its previous route again.
    Restored,
}

fn roll_back_journal_at(
    path: &Path,
    journal: &RouteJournal,
    context: RollbackContext,
) -> Result<RollbackOutcome> {
    let current_session = SessionIdentity::capture();
    let graphical_session = crate::setup_service::in_graphical_session();
    let plan = recovery_plan(journal, &current_session, graphical_session, context);
    let cross_session = !plan.restore_environment;
    let mut reversals = plan.reversals;
    let must_restart_previous = reversals
        .iter()
        .any(|reversal| matches!(reversal, Reversal::StartPrevious(_)));
    let mut environment_refresh_error = None;
    if cross_session && graphical_session && must_restart_previous {
        // The values saved in a cross-session journal belong to an obsolete
        // compositor. Publish the current session's values before starting
        // the restored service. If that cannot be done (for example, another
        // graphical session makes the shared manager environment ambiguous),
        // still restore persistent service selection below. Leave the route
        // stopped for this session; its next login refresh can start it with
        // a valid environment. Returning early here used to leave the
        // attempted route enabled and the previous route disabled forever.
        if let Err(error) = crate::setup_service::sync_session_environment() {
            environment_refresh_error = Some(error);
        }
    }
    let current_environment_ready = environment_refresh_error.is_none();
    let deferred_session_restart = cross_session
        && graphical_session
        && defer_cross_session_restart(&mut reversals, current_environment_ready);
    if reversals.is_empty() {
        remove_journal_at(path)?;
        println!("WAYEXPAND_SETUP_ROLLBACK=not_needed");
        return Ok(RollbackOutcome::NothingChanged);
    }
    let target = journal.target.as_str();
    let mut failures = Vec::new();
    for reversal in reversals {
        if deferred_session_restart
            && matches!(
                reversal,
                Reversal::StartPrevious(_) | Reversal::VerifyPrevious
            )
        {
            continue;
        }
        let result = match &reversal {
            Reversal::StopTarget => ensure(
                &["--user", "stop", target],
                format!("could not stop the attempted route {target}"),
            ),
            Reversal::RestoreTargetEnablement(previous) => {
                restore_enablement(target, previous.as_deref().unwrap_or("disabled"))
            }
            Reversal::RestoreOtherEnablement(unit, previous) => restore_enablement(unit, previous),
            Reversal::RestoreEnvironment => {
                if crate::setup_service::restore_manager_values(&journal.environment) {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!(
                        "could not restore the previous systemd user environment"
                    ))
                }
            }
            Reversal::RestoreManagedFiles => restore_managed_files(&journal.managed_files),
            Reversal::StartPrevious(unit) => ensure(
                &["--user", "start", unit],
                format!("could not start the previously active {unit}"),
            ),
            Reversal::VerifyPrevious => verify_previous_route(journal),
        };
        if let Err(error) = result {
            failures.push(format!("{error:#}"));
        }
    }
    if let Some(error) = environment_refresh_error {
        failures.push(format!(
            "the previous route's persistent selection was restored, but its service was not started because this session's environment could not be synchronized ({error:#}); the recovery record is retained"
        ));
    }
    if failures.is_empty() {
        remove_journal_at(path)?;
        println!("WAYEXPAND_SETUP_ROLLBACK=restored");
        if cross_session && !graphical_session {
            println!("The previous route's persistent selection was restored. It will start with the current graphical session at next login.");
        }
        Ok(RollbackOutcome::Restored)
    } else {
        println!("WAYEXPAND_SETUP_ROLLBACK=incomplete");
        if deferred_session_restart && failures.len() == 1 {
            bail!(
                "{}. The previous route is selected for the next login; once the desktop session environment is available, run `wayexpand setup --recover` or `wayexpand setup --sync-session` to start it",
                failures.join("; ")
            );
        }
        bail!(
            "{}. The record of what remains to undo is kept; run `wayexpand setup --recover` to retry",
            failures.join("; ")
        )
    }
}

fn recovery_plan(
    journal: &RouteJournal,
    current_session: &SessionIdentity,
    graphical_session: bool,
    context: RollbackContext,
) -> RecoveryPlan {
    let identity = journal.session_identity.as_ref();
    let same_session = identity.is_some_and(|recorded| recorded.is_same_session(current_session));
    let definitely_different =
        identity.is_some_and(|recorded| recorded.is_definitely_different(current_session));
    let restore_environment = match context {
        RollbackContext::Immediate => !definitely_different,
        RollbackContext::InterruptedRecovery => same_session,
    };
    let mut reversals = journal.reversals();
    if !restore_environment {
        reversals.retain(|reversal| !matches!(reversal, Reversal::RestoreEnvironment));
    }
    if !restore_environment && !graphical_session {
        reversals.retain(|reversal| {
            !matches!(
                reversal,
                Reversal::StartPrevious(_) | Reversal::VerifyPrevious
            )
        });
    }
    RecoveryPlan {
        restore_environment,
        reversals,
    }
}

/// Remove service start/verification from an interrupted rollback when the
/// current session's manager environment cannot be established. Persistent
/// enablement must still be restored so the failed route switch does not
/// strand the user without their previous route.
fn defer_cross_session_restart(reversals: &mut Vec<Reversal>, environment_ready: bool) -> bool {
    if environment_ready {
        return false;
    }
    let has_restart = reversals
        .iter()
        .any(|reversal| matches!(reversal, Reversal::StartPrevious(_)));
    if has_restart {
        reversals.retain(|reversal| {
            !matches!(
                reversal,
                Reversal::StartPrevious(_) | Reversal::VerifyPrevious
            )
        });
    }
    has_restart
}

/// The systemctl calls that put `unit` back to `previous`. Persistent and
/// runtime enablement are separate symlinks: setup's persistent `enable`
/// is removed before a runtime one is restored, or a unit that was only
/// enabled for this boot would stay enabled for good.
pub(crate) fn enablement_commands(unit: &str, previous: &str) -> Option<Vec<Vec<String>>> {
    let command = |words: &[&str]| {
        let mut command = vec!["--user".to_owned()];
        command.extend(words.iter().map(|word| (*word).to_owned()));
        command.push(unit.to_owned());
        command
    };
    Some(match previous {
        "enabled" => vec![command(&["disable", "--runtime"]), command(&["enable"])],
        "enabled-runtime" => vec![command(&["disable"]), command(&["enable", "--runtime"])],
        // Setup enabled a unit that was disabled or not installed; a route
        // left enabled would start again at every login.
        "disabled" => vec![command(&["disable"]), command(&["disable", "--runtime"])],
        // static, masked, linked, ...: setup does not manage these.
        _ => return None,
    })
}

fn restore_enablement(unit: &str, previous: &str) -> Result<()> {
    let Some(commands) = enablement_commands(unit, previous) else {
        return Ok(());
    };
    for arguments in &commands {
        let arguments = arguments.iter().map(String::as_str).collect::<Vec<_>>();
        ensure(
            &arguments,
            format!("could not restore {unit} to {previous}"),
        )?;
    }
    // Check the result rather than trusting the exit status.
    let (status, output) = crate::setup_ibus::command_output_with_status(
        "systemctl",
        &["--user", "show", unit, "--property=UnitFileState"],
    )
    .ok_or_else(|| anyhow::anyhow!("could not read {unit}'s enablement after restoring it"))?;
    let now = output
        .lines()
        .find_map(|line| line.strip_prefix("UnitFileState="))
        .unwrap_or_default()
        .trim();
    if !status.success() || !enablement_matches(previous, now) {
        bail!("{unit} should be {previous} again, but systemd reports {now:?}");
    }
    Ok(())
}

/// Whether systemd's reported `now` is the restored `previous` state. A
/// unit that was not installed before setup reports no state at all.
fn enablement_matches(previous: &str, now: &str) -> bool {
    now == previous || (previous == "disabled" && now.is_empty())
}

fn ensure(arguments: &[&str], message: String) -> Result<()> {
    if run_setup_command("systemctl", arguments)?.success() {
        Ok(())
    } else {
        Err(anyhow::anyhow!(message))
    }
}

fn verify_previous_route(journal: &RouteJournal) -> Result<()> {
    let Some(previous) = &journal.previous_route else {
        return Ok(());
    };
    let deadline = Instant::now() + RESTORE_VERIFY_TIMEOUT;
    loop {
        if let Ok(response) = crate::doctor::status::read_daemon_status() {
            if previous.restored_by(&wayexpand_core::DaemonStatus::parse(&response)) {
                println!(
                    "The previous service is serving its {} route again.",
                    previous.route_id
                );
                return Ok(());
            }
        }
        if Instant::now() >= deadline {
            bail!(
                "the previous service was started again, but within {} seconds it did not report its previous {} route{}",
                RESTORE_VERIFY_TIMEOUT.as_secs(),
                previous.route_id,
                if previous.connected { " as connected" } else { "" }
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Finish the rollback of a setup run that was killed before it could undo
/// its changes. Returns whether a journal was found. The caller holds the
/// setup lock, so a journal found here belongs to no running setup.
pub(crate) fn recover_interrupted(_lock: &SetupLock) -> Result<bool> {
    let path = journal_path()?;
    if !path.exists() {
        forget_journal_path(&path)?;
        return Ok(false);
    }
    recover_at(&path)
}

/// Login environment refresh is not a route change. Keep an unverified
/// trial's rollback snapshot while allowing the current graphical session
/// environment to be refreshed so the configured route can be tested.
pub(crate) fn recover_interrupted_for_session_refresh(_lock: &SetupLock) -> Result<bool> {
    let path = journal_path()?;
    recover_interrupted_for_session_refresh_at(&path)
}

fn recover_interrupted_for_session_refresh_at(path: &Path) -> Result<bool> {
    let Some(journal) = read_journal_at(path)? else {
        return Ok(false);
    };
    if is_unverified_trial(&journal) {
        println!("Keeping the unverified route active for this login; its previous-route snapshot remains available. Test it, accept it, or roll it back before changing routes.");
        return Ok(false);
    }
    recover_at(path)
}

/// Accept a user-verified route and discard its retained rollback snapshot.
/// If the route restarted or reloaded, the fresh test identity must match the
/// current daemon and effective configuration before the snapshot is cleared.
pub(crate) fn accept_unverified_trial(
    _lock: &SetupLock,
    verification_identity: Option<&TrialVerificationIdentity>,
) -> Result<bool> {
    let path = journal_path()?;
    let Some(journal) = read_journal_at(&path)? else {
        return Ok(false);
    };
    if !journal.committed || !journal.unverified_trial {
        return Ok(false);
    }
    let status = crate::doctor::status::read_daemon_status()
        .context("could not verify the active route before accepting its setup trial")?;
    let status = wayexpand_core::DaemonStatus::parse(&status);
    let Some(expected_route) = journal.trial_route.as_ref() else {
        bail!("the unverified route record has no identity; keep the rollback snapshot and run setup again");
    };
    let still_same_instance = expected_route.still_served_by(&status);
    // Explicit evidence is a claim about a particular test. Validate it even
    // when the original daemon is still running; manual acknowledgement has a
    // separate path which supplies no evidence.
    if let Some(identity) = verification_identity {
        let evidenced_route = if still_same_instance {
            Some(expected_route.clone())
        } else {
            expected_route.refreshed_trial_route(&status)
        };
        if !evidenced_route
            .as_ref()
            .is_some_and(|route| verification_matches_route(identity, route))
        {
            bail!("the supplied insertion-test evidence does not match the active daemon and configuration; the rollback snapshot was kept");
        }
    }
    if !still_same_instance {
        let Some(refreshed) = verification_identity
            .and_then(|_| expected_route.refreshed_trial_route(&status))
            .filter(|current| {
                verification_identity
                    .is_some_and(|identity| verification_matches_route(identity, current))
            })
        else {
            bail!("the active route changed since the last insertion test; the rollback snapshot was kept. Run a new desktop insertion test and accept it from the GUI, or provide the exact daemon instance and configuration fingerprint used by that test");
        };
        // The GUI or explicit CLI confirmation represents a fresh insertion
        // on this process/configuration. Persist the refreshed evidence before
        // discarding the prior-route snapshot so an interruption remains safe.
        let mut refreshed_journal = journal;
        refreshed_journal.trial_route = Some(refreshed);
        write_journal_at(&path, &refreshed_journal)
            .context("could not save the refreshed insertion-test identity")?;
    }
    remove_journal_at(&path).context("could not remove the accepted route rollback record")?;
    println!("The route's rollback record was cleared after user verification.");
    Ok(true)
}

/// Run a fresh harmless insertion test against the currently active daemon,
/// then bind acceptance to the exact daemon/configuration observed across the
/// test. The original rollback snapshot remains in the journal until every
/// check and durable write succeeds.
pub(crate) fn verify_and_accept_unverified_trial(
    _lock: &SetupLock,
    trigger: &str,
    verify: impl FnOnce(&str) -> Result<crate::commands::debug::DesktopTestResult>,
) -> Result<bool> {
    let path = journal_path()?;
    let Some(mut journal) = read_journal_at(&path)? else {
        return Ok(false);
    };
    if !journal.committed || !journal.unverified_trial {
        return Ok(false);
    }
    let expected = journal
        .trial_route
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("the unverified route record has no identity"))?;
    let before_response = crate::doctor::status::read_daemon_status()
        .context("could not verify the active route before its insertion test")?;
    let before_status = wayexpand_core::DaemonStatus::parse(&before_response);
    let before = expected
        .refreshed_trial_route(&before_status)
        .ok_or_else(|| anyhow::anyhow!("the active route is not ready for a fresh insertion test; the previous route can still be restored"))?;
    crate::setup::verify_route_trial(trigger, verify)?;
    let after_response = crate::doctor::status::read_daemon_status()
        .context("could not verify the active route after its insertion test")?;
    let after_status = wayexpand_core::DaemonStatus::parse(&after_response);
    let after = ServedRoute::from_status(&after_status).ok_or_else(|| {
        anyhow::anyhow!("the active route identity disappeared after the insertion test")
    })?;
    if !before.same_test_runtime_as(&after)
        || !after.connected
        || !after.output_available
        || !after.config_ok
        || !matching_ready_or_waiting_on_application_scope(&after_status)
    {
        bail!("the daemon or effective configuration changed during the insertion test; the route remains unverified and its rollback snapshot was kept");
    }
    journal.trial_route = Some(after);
    write_journal_at(&path, &journal)
        .context("could not save the freshly verified trial identity")?;
    remove_journal_at(&path).context("could not remove the verified route rollback record")?;
    println!(
        "The route passed a fresh insertion test; its previous-route rollback record was cleared."
    );
    Ok(true)
}

/// Restore the previously working services and environment for a configured
/// route that has not passed a real insertion test.
pub(crate) fn rollback_unverified_trial(_lock: &SetupLock) -> Result<bool> {
    let path = journal_path()?;
    rollback_unverified_trial_at(&path, roll_back_journal_at)
}

fn rollback_unverified_trial_at(
    path: &Path,
    rollback: impl FnOnce(&Path, &RouteJournal, RollbackContext) -> Result<RollbackOutcome>,
) -> Result<bool> {
    let Some(journal) = read_journal_at(path)? else {
        return Ok(false);
    };
    if !journal.committed || !journal.unverified_trial {
        bail!("there is no configured-but-unverified route to roll back");
    }
    // Persist the transition back to an interrupted (rollback-required)
    // journal before changing system state. If rollback itself is killed or
    // only partially succeeds, ordinary `--recover` must resume it instead
    // of mistaking the record for a still-committed trial.
    let rolling_back = mark_unverified_trial_rollback(path, journal)?;
    println!("Restoring the route that was active before the unverified setup trial.");
    // This command runs after the original setup process. The retained trial
    // journal may outlive a login or reboot, so restore session variables
    // only when the recorded and current session identities match.
    rollback(path, &rolling_back, RollbackContext::InterruptedRecovery)?;
    Ok(true)
}

/// Report whether a configured route still has a retained first-run rollback
/// snapshot. This is read-only so the GUI can restore the user's recovery
/// action after it has been closed or the session has restarted.
pub(crate) fn has_unverified_trial() -> Result<bool> {
    let path = journal_path()?;
    has_unverified_trial_at(&path)
}

fn has_unverified_trial_at(path: &Path) -> Result<bool> {
    Ok(read_journal_at(path)?.is_some_and(|journal| is_unverified_trial(&journal)))
}

fn mark_unverified_trial_rollback(path: &Path, mut journal: RouteJournal) -> Result<RouteJournal> {
    journal.committed = false;
    journal.unverified_trial = false;
    write_journal_at(path, &journal)
        .context("could not mark the unverified trial rollback as recoverable")?;
    Ok(journal)
}

fn recover_at(path: &Path) -> Result<bool> {
    let Some(journal) = read_journal_at(path)? else {
        return Ok(false);
    };
    if journal.committed {
        if is_unverified_trial(&journal) {
            bail!("the configured route has not been verified in a real application, so its rollback record is being kept. Run `wayexpand setup --verify-unverified` to test a known harmless tutorial expansion and clear the snapshot only when the route stays unchanged; run `wayexpand setup --rollback-unverified` to restore the previous route");
        }
        // A completed switch whose cleanup was cut short: nothing to undo.
        remove_journal_at(path)
            .context("an earlier setup completed but its record cannot be removed")?;
        println!(
            "An earlier setup run had completed; removed its leftover record. Nothing was undone."
        );
        return Ok(false);
    }
    println!(
        "An earlier setup run stopped before undoing its changes to {}; restoring the previous WayExpand services and environment first.",
        journal.target
    );
    install_cancellation_handler();
    roll_back_journal_at(path, &journal, RollbackContext::InterruptedRecovery)
        .context("could not finish undoing the interrupted setup run")?;
    Ok(true)
}

fn is_unverified_trial(journal: &RouteJournal) -> bool {
    journal.committed && journal.unverified_trial
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_test_directory(name: &str) -> PathBuf {
        for attempt in 0..100 {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = env::temp_dir().join(format!(
                "wayexpand-{name}-{}-{nonce}-{attempt}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return path,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("cannot create test directory {}: {error}", path.display()),
            }
        }
        panic!("could not allocate a unique temporary test directory for {name}");
    }

    #[test]
    fn managed_drop_ins_restore_after_interrupted_setup_and_preserve_later_edits() {
        use std::os::unix::fs::PermissionsExt;

        let directory = env::temp_dir().join(format!(
            "wayexpand-managed-drop-in-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        let output = directory.join("20-output.conf");
        let scope = directory.join("30-scope.conf");
        let created = directory.join("40-new.conf");
        let original = b"Environment=WAYEXPAND_BACKEND=libei\n";
        let intended = b"Environment=WAYEXPAND_BACKEND=uinput\n";
        fs::write(&output, original).unwrap();
        fs::write(&scope, b"Environment=WAYEXPAND_TERMINAL_APPS_ONLY=1\n").unwrap();
        fs::set_permissions(&output, fs::Permissions::from_mode(0o640)).unwrap();
        let mut interrupted = journal(Vec::new(), &[Step::ManagedFilesChanged]);
        interrupted.managed_files = capture_managed_files(&[
            (output.clone(), Some(intended.to_vec())),
            (scope.clone(), None),
            (created.clone(), Some(intended.to_vec())),
        ])
        .unwrap();
        interrupted = serde_json::from_slice(&serde_json::to_vec(&interrupted).unwrap()).unwrap();

        write_managed_file(&output, intended).unwrap();
        fs::remove_file(&scope).unwrap();
        write_managed_file(&created, intended).unwrap();
        restore_managed_files(&interrupted.managed_files).unwrap();
        assert_eq!(fs::read(&output).unwrap(), original);
        assert_eq!(
            fs::metadata(&output).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert!(scope.exists());
        assert!(!created.exists());

        write_managed_file(&output, intended).unwrap();
        fs::write(&output, b"user edit after setup\n").unwrap();
        assert!(restore_managed_files(&interrupted.managed_files).is_err());
        assert_eq!(fs::read(&output).unwrap(), b"user edit after setup\n");
        let _ = fs::remove_dir_all(directory);
    }

    fn state(unit: &str, unit_file_state: &str, active: bool) -> RouteServiceState {
        RouteServiceState {
            unit: unit.into(),
            unit_file_state: unit_file_state.into(),
            active,
        }
    }

    fn journal(previous: Vec<RouteServiceState>, steps: &[Step]) -> RouteJournal {
        let mut journal =
            RouteJournal::new("wayexpand-input-method.service", previous, Some(served()));
        journal
            .environment
            .insert("WAYLAND_DISPLAY".into(), Some("wayland-0".into()));
        journal.steps = steps.to_vec();
        journal
    }

    #[test]
    fn pending_rollback_journal_preserves_legacy_fingerprint_formats() {
        let legacy_fingerprint = format!("sha256:{}", "a".repeat(64));
        let mut pending = journal(
            vec![state("wayexpand-input-method.service", "enabled", true)],
            &[Step::EnvironmentChanged, Step::TargetRestarted],
        );
        let previous = pending.previous_route.as_mut().unwrap();
        previous.config_fingerprint = Some(legacy_fingerprint);
        let directory = unique_test_directory("legacy-fingerprint-journal");
        let path = directory.join("setup-route-transaction.json");
        fs::write(&path, serde_json::to_vec(&pending).unwrap()).unwrap();

        let recovered = read_journal_at(&path).unwrap().unwrap();
        assert_eq!(recovered.previous_route, pending.previous_route);
        assert_eq!(recovered.steps, pending.steps);
        let upgraded_status = wayexpand_core::DaemonStatus::parse(&READY.replace(
            "config_fingerprint=sha256:abc123",
            &format!("config_fingerprint=hmac-sha256:v1:{}", "b".repeat(64)),
        ));
        assert!(recovered
            .previous_route
            .as_ref()
            .unwrap()
            .restored_by(&upgraded_status));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_failure_before_any_change_reverses_nothing() {
        let previous = vec![state("wayexpand-input-method.service", "enabled", true)];
        assert!(journal(previous, &[]).reversals().is_empty());
    }

    #[test]
    fn an_environment_change_alone_does_not_touch_a_running_service() {
        let previous = vec![state("wayexpand-input-method.service", "enabled", true)];
        assert_eq!(
            journal(previous, &[Step::EnvironmentChanged]).reversals(),
            [Reversal::RestoreEnvironment]
        );
    }

    #[test]
    fn the_environment_is_restored_before_the_previous_service_starts() {
        let previous = vec![
            state("wayexpand-evdev.service", "enabled", true),
            state("wayexpand-input-method.service", "disabled", false),
        ];
        assert_eq!(
            journal(
                previous,
                &[
                    Step::EnvironmentChanged,
                    Step::TargetEnabled,
                    Step::TargetRestarted
                ]
            )
            .reversals(),
            [
                Reversal::StopTarget,
                Reversal::RestoreTargetEnablement(Some("disabled".into())),
                Reversal::RestoreEnvironment,
                Reversal::StartPrevious("wayexpand-evdev.service".into()),
                Reversal::VerifyPrevious,
            ]
        );
    }

    #[test]
    fn cross_session_recovery_keeps_current_environment_and_defers_offline_restart() {
        let previous = vec![state("wayexpand-evdev.service", "enabled", true)];
        let mut transaction = journal(
            previous,
            &[
                Step::EnvironmentChanged,
                Step::TargetEnabled,
                Step::TargetRestarted,
                Step::OthersDisabled,
            ],
        );
        let mut recorded = transaction.session_identity.clone().unwrap();
        recorded.boot_id = Some("boot-old".into());
        recorded.session_id = Some("old-session".into());
        transaction.session_identity = Some(recorded);
        let current = SessionIdentity {
            boot_id: Some("boot-new".into()),
            session_id: Some("new-session".into()),
            session_type: Some("wayland".into()),
            runtime_dir: Some("/run/user/1000".into()),
            wayland_display: Some("wayland-0".into()),
            display: None,
            compositor_signature: None,
            sockets: BTreeMap::new(),
        };

        let offline = recovery_plan(
            &transaction,
            &current,
            false,
            RollbackContext::InterruptedRecovery,
        );
        assert!(!offline.restore_environment);
        assert!(!offline
            .reversals
            .iter()
            .any(|step| matches!(step, Reversal::RestoreEnvironment)));
        assert!(!offline
            .reversals
            .iter()
            .any(|step| matches!(step, Reversal::StartPrevious(_) | Reversal::VerifyPrevious)));
        assert!(offline
            .reversals
            .contains(&Reversal::RestoreOtherEnablement(
                "wayexpand-evdev.service".into(),
                "enabled".into(),
            )));

        let graphical = recovery_plan(
            &transaction,
            &current,
            true,
            RollbackContext::InterruptedRecovery,
        );
        assert!(graphical
            .reversals
            .iter()
            .any(|step| matches!(step, Reversal::StartPrevious(_))));
        assert!(graphical
            .reversals
            .iter()
            .any(|step| matches!(step, Reversal::VerifyPrevious)));
        assert!(!graphical
            .reversals
            .iter()
            .any(|step| matches!(step, Reversal::RestoreEnvironment)));
    }

    #[test]
    fn immediate_rollback_restores_environment_when_session_identity_is_unknown() {
        let mut transaction = journal(
            vec![state("wayexpand-input-method.service", "enabled", true)],
            &[Step::EnvironmentChanged, Step::TargetRestarted],
        );
        let unknown = SessionIdentity {
            boot_id: None,
            session_id: None,
            session_type: None,
            runtime_dir: None,
            wayland_display: None,
            display: None,
            compositor_signature: None,
            sockets: BTreeMap::new(),
        };
        transaction.session_identity = Some(unknown.clone());

        let immediate = recovery_plan(&transaction, &unknown, false, RollbackContext::Immediate);
        assert!(immediate.restore_environment);
        assert!(immediate.reversals.contains(&Reversal::RestoreEnvironment));

        let interrupted = recovery_plan(
            &transaction,
            &unknown,
            false,
            RollbackContext::InterruptedRecovery,
        );
        assert!(!interrupted.restore_environment);
        assert!(!interrupted
            .reversals
            .contains(&Reversal::RestoreEnvironment));
    }

    #[test]
    fn immediate_rollback_restores_environment_when_session_identity_is_missing() {
        let mut transaction = journal(
            vec![state("wayexpand-input-method.service", "enabled", true)],
            &[Step::EnvironmentChanged, Step::TargetRestarted],
        );
        transaction.session_identity = None;
        let current = SessionIdentity {
            boot_id: None,
            session_id: None,
            session_type: None,
            runtime_dir: None,
            wayland_display: None,
            display: None,
            compositor_signature: None,
            sockets: BTreeMap::new(),
        };

        let plan = recovery_plan(&transaction, &current, false, RollbackContext::Immediate);
        assert!(plan.restore_environment);
        assert!(plan.reversals.contains(&Reversal::RestoreEnvironment));
    }

    #[test]
    fn retained_trial_rollback_does_not_restore_unknown_session_environment() {
        use std::cell::Cell;

        let mut transaction = journal(
            vec![state("wayexpand-input-method.service", "enabled", true)],
            &[Step::EnvironmentChanged, Step::TargetRestarted],
        );
        transaction.committed = true;
        transaction.unverified_trial = true;
        transaction.trial_route = Some(served());
        transaction.session_identity = None;
        let directory = scratch("retained-trial-session");
        let path = directory.join("journal.json");
        write_journal_at(&path, &transaction).unwrap();
        let current = SessionIdentity {
            boot_id: None,
            session_id: None,
            session_type: None,
            runtime_dir: None,
            wayland_display: None,
            display: None,
            compositor_signature: None,
            sockets: BTreeMap::new(),
        };
        let observed_safe_plan = Cell::new(false);
        assert!(rollback_unverified_trial_at(&path, |_, journal, context| {
            let plan = recovery_plan(journal, &current, true, context);
            observed_safe_plan.set(
                !plan.restore_environment
                    && !plan.reversals.contains(&Reversal::RestoreEnvironment),
            );
            Ok(RollbackOutcome::Restored)
        })
        .unwrap());
        assert!(observed_safe_plan.get());
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn immediate_rollback_preserves_new_session_environment_on_positive_change() {
        let mut transaction = journal(
            vec![state("wayexpand-input-method.service", "enabled", true)],
            &[Step::EnvironmentChanged, Step::TargetRestarted],
        );
        transaction.session_identity = Some(SessionIdentity {
            boot_id: Some("boot-old".into()),
            session_id: Some("session-old".into()),
            session_type: Some("wayland".into()),
            runtime_dir: Some("/run/user/1000".into()),
            wayland_display: Some("wayland-0".into()),
            display: None,
            compositor_signature: None,
            sockets: BTreeMap::new(),
        });
        let current = SessionIdentity {
            boot_id: Some("boot-new".into()),
            session_id: Some("session-new".into()),
            session_type: Some("wayland".into()),
            runtime_dir: Some("/run/user/1000".into()),
            wayland_display: Some("wayland-0".into()),
            display: None,
            compositor_signature: None,
            sockets: BTreeMap::new(),
        };

        let plan = recovery_plan(&transaction, &current, true, RollbackContext::Immediate);
        assert!(!plan.restore_environment);
        assert!(!plan.reversals.contains(&Reversal::RestoreEnvironment));
    }

    #[test]
    fn cross_session_recovery_can_restore_persistent_selection_without_stale_restart() {
        let previous = vec![state("wayexpand-evdev.service", "enabled", true)];
        let mut transaction = journal(
            previous,
            &[
                Step::EnvironmentChanged,
                Step::TargetEnabled,
                Step::TargetRestarted,
                Step::OthersDisabled,
            ],
        );
        let mut recorded = transaction.session_identity.clone().unwrap();
        recorded.boot_id = Some("boot-old".into());
        recorded.session_id = Some("old-session".into());
        transaction.session_identity = Some(recorded);
        let current = SessionIdentity {
            boot_id: Some("boot-new".into()),
            session_id: Some("new-session".into()),
            session_type: Some("wayland".into()),
            runtime_dir: Some("/run/user/1000".into()),
            wayland_display: Some("wayland-1".into()),
            display: None,
            compositor_signature: None,
            sockets: BTreeMap::new(),
        };

        let plan = recovery_plan(
            &transaction,
            &current,
            true,
            RollbackContext::InterruptedRecovery,
        );
        let mut reversals = plan.reversals;
        let deferred = defer_cross_session_restart(&mut reversals, false);

        assert!(deferred);
        assert!(!reversals.iter().any(|reversal| matches!(
            reversal,
            Reversal::RestoreEnvironment | Reversal::StartPrevious(_) | Reversal::VerifyPrevious
        )));
        assert!(reversals.contains(&Reversal::RestoreOtherEnablement(
            "wayexpand-evdev.service".into(),
            "enabled".into(),
        )));
        assert!(reversals.contains(&Reversal::RestoreTargetEnablement(None)));
    }

    #[test]
    fn an_enablement_without_a_restart_leaves_the_running_route_alone() {
        let previous = vec![state("wayexpand-input-method.service", "enabled", true)];
        assert_eq!(
            journal(previous, &[Step::TargetEnabled]).reversals(),
            [Reversal::RestoreTargetEnablement(Some("enabled".into()))]
        );
    }

    #[test]
    fn a_target_that_was_not_installed_is_disabled_again() {
        assert_eq!(
            journal(Vec::new(), &[Step::TargetEnabled, Step::TargetRestarted]).reversals(),
            [
                Reversal::StopTarget,
                Reversal::RestoreTargetEnablement(None)
            ]
        );
    }

    const READY: &str = "source=evdev\nroute_id=kde-evdev-libei\nbackend=libei\nstate=connected\nroute_available=true\nmatching_available=true\nmatching_unavailable_reason=none\nconfig_state=ok\nconfig_active_path=/home/u/.config/wayexpand/expansions.toml\ndaemon_commit=0123456789ab\ndaemon_version=1.3.7-dev+0123456789ab\ndaemon_instance_id=4242-123456789\nconfig_fingerprint=sha256:abc123\n";

    fn served() -> ServedRoute {
        ServedRoute::from_status(&wayexpand_core::DaemonStatus::parse(READY)).unwrap()
    }

    #[test]
    fn a_restore_must_be_as_ready_to_expand_as_before() {
        let previous = served();
        let status = |fields: &str| wayexpand_core::DaemonStatus::parse(fields);
        assert!(previous.restored_by(&status(READY)));
        for (from, to) in [
            ("state=connected", "state=starting"),
            ("route_available=true", "route_available=false"),
            ("matching_available=true", "matching_available=false"),
            ("config_state=ok", "config_state=error"),
            ("expansions.toml", "other.toml"),
            (
                "daemon_version=1.3.7-dev+0123456789ab",
                "daemon_version=1.3.6",
            ),
            ("source=evdev", "source=input-method"),
        ] {
            assert!(
                !previous.restored_by(&status(&READY.replace(from, to))),
                "{to}"
            );
        }
        // A route that had no output before is not held to a better state.
        let without_output = ServedRoute::from_status(&status(
            &READY.replace("route_available=true", "route_available=false"),
        ))
        .unwrap();
        assert!(without_output.restored_by(&status(
            &READY.replace("route_available=true", "route_available=false")
        )));
    }

    #[test]
    fn a_committed_unverified_trial_keeps_a_reversible_snapshot() {
        let mut journal = journal(
            vec![state("wayexpand-evdev.service", "enabled", true)],
            &[
                Step::TargetEnabled,
                Step::TargetRestarted,
                Step::OthersDisabled,
            ],
        );
        journal.committed = true;
        journal.unverified_trial = true;
        journal.trial_route = Some(served());
        assert!(!journal.reversals().is_empty());
        assert!(served().still_served_by(&wayexpand_core::DaemonStatus::parse(READY)));
        assert!(
            !served().still_served_by(&wayexpand_core::DaemonStatus::parse(
                &READY.replace("route_id=kde-evdev-libei", "route_id=input-method-v2")
            ))
        );
    }

    #[test]
    fn accepting_a_trial_requires_the_same_daemon_instance_and_config() {
        let expected = served();
        assert!(expected.still_served_by(&wayexpand_core::DaemonStatus::parse(READY)));

        for (from, to) in [
            (
                "daemon_instance_id=4242-123456789",
                "daemon_instance_id=4243-987654321",
            ),
            (
                "config_fingerprint=sha256:abc123",
                "config_fingerprint=sha256:def456",
            ),
        ] {
            let changed = wayexpand_core::DaemonStatus::parse(&READY.replace(from, to));
            assert!(
                !expected.still_served_by(&changed),
                "trial acceptance must reject changed {from}"
            );
        }

        let missing_identity = wayexpand_core::DaemonStatus::parse(
            &READY
                .replace("daemon_instance_id=4242-123456789\n", "")
                .replace("config_fingerprint=sha256:abc123\n", ""),
        );
        assert!(!expected.still_served_by(&missing_identity));
    }

    #[test]
    fn a_fresh_expansion_can_refresh_trial_identity_after_daemon_restart() {
        let expected = served();
        let restarted = wayexpand_core::DaemonStatus::parse(&READY.replace(
            "daemon_instance_id=4242-123456789",
            "daemon_instance_id=9001-777",
        ));
        assert!(!expected.still_served_by(&restarted));
        let refreshed = expected
            .refreshed_trial_route(&restarted)
            .expect("same route and config should accept fresh verification after restart");
        assert_eq!(refreshed.daemon_instance_id.as_deref(), Some("9001-777"));

        let restarted_and_reloaded = wayexpand_core::DaemonStatus::parse(
            &READY
                .replace(
                    "daemon_instance_id=4242-123456789",
                    "daemon_instance_id=9001-777",
                )
                .replace(
                    "config_fingerprint=sha256:abc123",
                    "config_fingerprint=sha256:new",
                ),
        );
        let refreshed_after_reload = expected
            .refreshed_trial_route(&restarted_and_reloaded)
            .expect("a new insertion test may refresh the current config identity");
        assert_eq!(
            refreshed_after_reload.config_fingerprint.as_deref(),
            Some("sha256:new")
        );
        let exact_test = TrialVerificationIdentity {
            daemon_instance_id: "9001-777".into(),
            config_fingerprint: "sha256:new".into(),
        };
        assert!(verification_matches_route(
            &exact_test,
            &refreshed_after_reload
        ));
        assert!(!verification_matches_route(
            &TrialVerificationIdentity {
                daemon_instance_id: "9001-777".into(),
                config_fingerprint: "sha256:abc123".into(),
            },
            &refreshed_after_reload
        ));

        let blocked = wayexpand_core::DaemonStatus::parse(
            &READY
                .replace(
                    "daemon_instance_id=4242-123456789",
                    "daemon_instance_id=9001-777",
                )
                .replace("matching_available=true", "matching_available=false")
                .replace(
                    "matching_unavailable_reason=none",
                    "matching_unavailable_reason=paused",
                ),
        );
        assert!(expected.refreshed_trial_route(&blocked).is_none());
    }

    #[test]
    fn setup_commit_rejects_daemon_or_config_changes_during_insertion_test() {
        let tested = served();
        let changed_daemon =
            ServedRoute::from_status(&wayexpand_core::DaemonStatus::parse(&READY.replace(
                "daemon_instance_id=4242-123456789",
                "daemon_instance_id=42-2",
            )))
            .unwrap();
        let changed_config =
            ServedRoute::from_status(&wayexpand_core::DaemonStatus::parse(&READY.replace(
                "config_fingerprint=sha256:abc123",
                "config_fingerprint=sha256:xyz",
            )))
            .unwrap();
        assert!(tested.same_test_runtime_as(&served()));
        assert!(!tested.same_test_runtime_as(&changed_daemon));
        assert!(!tested.same_test_runtime_as(&changed_config));
    }

    #[test]
    fn accepting_trial_allows_only_healthy_matching_or_application_scope_wait() {
        for reason in ["application_scope_unknown", "application_scope_denied"] {
            let scoped = READY
                .replace("matching_available=true", "matching_available=false")
                .replace(
                    "matching_unavailable_reason=none",
                    &format!("matching_unavailable_reason={reason}"),
                );
            assert!(served().still_served_by(&wayexpand_core::DaemonStatus::parse(&scoped)));
        }

        for reason in [
            "paused",
            "replacement_not_admitted",
            "organization_policy_route_incompatible",
            "keyboard_layout_unavailable",
        ] {
            let blocked = READY
                .replace("matching_available=true", "matching_available=false")
                .replace(
                    "matching_unavailable_reason=none",
                    &format!("matching_unavailable_reason={reason}"),
                );
            assert!(
                !served().still_served_by(&wayexpand_core::DaemonStatus::parse(&blocked)),
                "{reason} must keep the rollback snapshot"
            );
        }
    }

    #[test]
    fn automatic_recovery_preserves_an_unverified_trial_for_user_choice() {
        let directory = scratch("unverified-trial-recovery");
        let path = directory.join("journal.json");
        let mut journal = journal(
            vec![state("wayexpand-evdev.service", "enabled", true)],
            &[
                Step::TargetEnabled,
                Step::TargetRestarted,
                Step::OthersDisabled,
            ],
        );
        journal.committed = true;
        journal.unverified_trial = true;
        journal.trial_route = Some(served());
        write_journal_at(&path, &journal).unwrap();

        let error = recover_at(&path).unwrap_err();
        assert!(error.to_string().contains("--rollback-unverified"));
        assert!(read_journal_at(&path).unwrap().is_some());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn trial_status_reports_only_a_committed_unverified_trial() {
        let directory = scratch("unverified-trial-status");
        let path = directory.join("journal.json");
        assert!(!has_unverified_trial_at(&path).unwrap());

        let mut journal = journal(
            vec![state("wayexpand-evdev.service", "enabled", true)],
            &[
                Step::TargetEnabled,
                Step::TargetRestarted,
                Step::OthersDisabled,
            ],
        );
        journal.committed = true;
        journal.unverified_trial = true;
        journal.trial_route = Some(served());
        write_journal_at(&path, &journal).unwrap();
        assert!(has_unverified_trial_at(&path).unwrap());

        journal.committed = false;
        write_journal_at(&path, &journal).unwrap();
        assert!(!has_unverified_trial_at(&path).unwrap());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn login_refresh_keeps_an_unverified_trial_without_blocking_session_sync() {
        let directory = scratch("unverified-trial-login-refresh");
        let path = directory.join("journal.json");
        let mut journal = journal(
            vec![state("wayexpand-evdev.service", "enabled", true)],
            &[
                Step::TargetEnabled,
                Step::TargetRestarted,
                Step::OthersDisabled,
            ],
        );
        journal.committed = true;
        journal.unverified_trial = true;
        journal.trial_route = Some(served());
        write_journal_at(&path, &journal).unwrap();

        // Exercise the exact login-refresh recovery path without changing
        // the process-global XDG state path.
        assert!(!recover_interrupted_for_session_refresh_at(&path).unwrap());
        assert!(read_journal_at(&path).unwrap().is_some());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn interrupted_explicit_trial_rollback_becomes_recoverable() {
        let directory = scratch("unverified-trial-rollback-transition");
        let path = directory.join("journal.json");
        let mut journal = journal(
            vec![state("wayexpand-evdev.service", "enabled", true)],
            &[
                Step::TargetEnabled,
                Step::TargetRestarted,
                Step::OthersDisabled,
            ],
        );
        journal.committed = true;
        journal.unverified_trial = true;
        journal.trial_route = Some(served());

        let rolling_back = mark_unverified_trial_rollback(&path, journal).unwrap();
        assert!(!rolling_back.committed);
        assert!(!rolling_back.unverified_trial);
        let saved = read_journal_at(&path).unwrap().unwrap();
        assert!(!saved.committed);
        assert!(!saved.unverified_trial);
        assert!(!saved.reversals().is_empty());
        assert!(read_journal_at(&path).unwrap().is_some());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn a_completed_switch_leaves_only_the_new_route_enabled_for_the_next_login() {
        // evdev was the enabled, running route; setup switches to the input
        // method. After the switch only the target may stay enabled.
        let previous = vec![
            state("wayexpand-evdev.service", "enabled", true),
            state("wayexpand.service", "enabled-runtime", false),
            state("wayexpand-input-method.service", "disabled", false),
            state("wayexpand-control.service", "disabled", false),
        ];
        let journal = journal(previous.clone(), &[]);
        let displaced = journal
            .displaced_routes()
            .map(|state| state.unit.as_str())
            .collect::<Vec<_>>();
        assert_eq!(displaced, ["wayexpand-evdev.service", "wayexpand.service"]);
        // The next login sees exactly the new route enabled and starts it.
        let after = previous
            .iter()
            .filter(|state| ROUTE_SERVICES[..3].contains(&state.unit.as_str()))
            .map(|state| {
                let file = if state.unit == journal.target {
                    "enabled"
                } else if displaced.contains(&state.unit.as_str()) {
                    "disabled"
                } else {
                    state.unit_file_state.as_str()
                };
                let unit: &'static str = ROUTE_SERVICES
                    .iter()
                    .find(|unit| **unit == state.unit)
                    .unwrap();
                (unit, file.to_owned(), "failed".to_owned())
            })
            .collect::<Vec<_>>();
        assert_eq!(
            crate::setup_service::login_route_action(&after, false, false, false),
            crate::setup_service::LoginRouteAction::Recover(
                crate::route_topology::Topology::InputMethod
            )
        );
    }

    #[test]
    fn a_failure_after_disabling_the_old_routes_enables_them_again() {
        let previous = vec![
            state("wayexpand-evdev.service", "enabled", true),
            state("wayexpand.service", "enabled-runtime", false),
            state("wayexpand-input-method.service", "disabled", false),
        ];
        let reversals = journal(
            previous,
            &[
                Step::TargetEnabled,
                Step::TargetRestarted,
                Step::OthersDisabled,
            ],
        )
        .reversals();
        assert_eq!(
            reversals[..4],
            [
                Reversal::StopTarget,
                Reversal::RestoreTargetEnablement(Some("disabled".into())),
                Reversal::RestoreOtherEnablement(
                    "wayexpand-evdev.service".into(),
                    "enabled".into()
                ),
                Reversal::RestoreOtherEnablement(
                    "wayexpand.service".into(),
                    "enabled-runtime".into()
                ),
            ]
        );
        assert!(reversals.contains(&Reversal::StartPrevious("wayexpand-evdev.service".into())));
    }

    use super::TRANSACTION_TEST_LOCK as GLOBAL_STATE;

    fn scratch(name: &str) -> PathBuf {
        let directory = env::temp_dir().join(format!("wx-journal-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn running_as_root() -> bool {
        // SAFETY: geteuid cannot fail.
        unsafe { libc::geteuid() == 0 }
    }

    #[test]
    fn a_commit_that_cannot_be_recorded_is_rolled_back_not_reported() {
        if running_as_root() {
            return; // permissions do not stop root
        }
        let _guard = GLOBAL_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let directory = scratch("unrecorded");
        let path = directory.join("journal.json");
        let transaction = RouteTransaction::begin_at(
            path.clone(),
            journal(
                vec![state("wayexpand-evdev.service", "enabled", true)],
                &[
                    Step::TargetEnabled,
                    Step::TargetRestarted,
                    Step::OthersDisabled,
                ],
            ),
        )
        .unwrap();
        // A read-only state directory: the committed record cannot be written.
        set_mode(&directory, 0o500);
        let transaction = match transaction.commit() {
            CommitOutcome::NotRecorded(transaction, _) => transaction,
            CommitOutcome::Committed => panic!("reported committed without a durable record"),
            CommitOutcome::UnverifiedTrialPending => {
                panic!("reported a pending trial without a durable record")
            }
            CommitOutcome::Cancelled(_) => panic!("not cancelled"),
            CommitOutcome::DurabilityUncertain(_) => panic!("rename unexpectedly succeeded"),
        };
        // The journal on disk still describes an unfinished switch, and the
        // transaction is active again so the caller can roll it back.
        assert!(!read_journal_at(&path).unwrap().unwrap().committed);
        assert_eq!(TRANSACTION_STATE.load(Ordering::SeqCst), ACTIVE);
        // With the directory writable again the same transaction commits,
        // and leaves nothing behind.
        set_mode(&directory, 0o700);
        assert!(matches!(transaction.commit(), CommitOutcome::Committed));
        assert!(read_journal_at(&path).unwrap().is_none());
        assert_eq!(TRANSACTION_STATE.load(Ordering::SeqCst), IDLE);
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn directory_sync_failure_after_commit_rename_never_starts_an_in_memory_rollback() {
        let _guard = GLOBAL_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let directory = scratch("commit-sync-failure");
        let path = directory.join("journal.json");
        let in_progress = journal(
            vec![state("wayexpand-evdev.service", "enabled", true)],
            &[
                Step::TargetEnabled,
                Step::TargetRestarted,
                Step::OthersDisabled,
            ],
        );
        assert!(!in_progress.reversals().is_empty());
        let transaction = RouteTransaction::begin_at(path.clone(), in_progress).unwrap();
        let outcome = transaction.commit_with(false, |path, journal| {
            write_journal_at_with(path, journal, |_| {
                bail!("injected directory fsync failure after rename")
            })
        });

        assert!(matches!(outcome, CommitOutcome::DurabilityUncertain(_)));
        let visible = read_journal_at(&path).unwrap().unwrap();
        assert!(visible.committed);
        assert!(visible.reversals().is_empty());
        assert_eq!(TRANSACTION_STATE.load(Ordering::SeqCst), IDLE);

        // Simulate process interruption after the failed commit operation:
        // recovery observes the committed marker and removes it without
        // attempting any rollback steps.
        assert!(!recover_at(&path).unwrap());
        assert!(!path.exists());
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_committed_record_left_behind_is_cleaned_up_and_never_undone() {
        if running_as_root() {
            return;
        }
        let directory = scratch("leftover");
        let path = directory.join("journal.json");
        let mut finished = journal(
            vec![state("wayexpand-evdev.service", "enabled", true)],
            &[
                Step::EnvironmentChanged,
                Step::TargetEnabled,
                Step::TargetRestarted,
                Step::OthersDisabled,
            ],
        );
        finished.committed = true;
        // A completed switch with every step recorded plans no reversal.
        assert!(finished.reversals().is_empty());
        write_journal_at(&path, &finished).unwrap();
        // Removal fails (read-only directory): the record stays, marked
        // complete, and recovery refuses to proceed rather than undo it.
        set_mode(&directory, 0o500);
        assert!(remove_journal_at(&path).is_err());
        assert!(recover_at(&path).is_err());
        assert!(read_journal_at(&path).unwrap().unwrap().committed);
        // Once it can, recovery removes it and reports nothing to undo.
        set_mode(&directory, 0o700);
        assert!(!recover_at(&path).unwrap());
        assert!(read_journal_at(&path).unwrap().is_none());
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn an_unreadable_or_foreign_journal_is_never_acted_on() {
        let directory = scratch("foreign");
        let path = directory.join("journal.json");
        fs::write(&path, b"{not json").unwrap();
        assert!(recover_at(&path).is_err());
        fs::write(
            &path,
            serde_json::to_vec(&RouteJournal::new("evil.service", Vec::new(), None)).unwrap(),
        )
        .unwrap();
        assert!(recover_at(&path).is_err());
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn enablement_is_restored_with_its_own_kind_of_symlink() {
        let words = |unit: &str, previous: &str| {
            enablement_commands(unit, previous).map(|commands| {
                commands
                    .into_iter()
                    .map(|command| command[1..command.len() - 1].join(" "))
                    .collect::<Vec<_>>()
            })
        };
        let unit = "wayexpand-evdev.service";
        // Runtime-only before: setup's persistent enable must go, or the
        // unit would start at every boot from now on.
        assert_eq!(
            words(unit, "enabled-runtime").unwrap(),
            ["disable", "enable --runtime"]
        );
        assert_eq!(
            words(unit, "enabled").unwrap(),
            ["disable --runtime", "enable"]
        );
        assert_eq!(
            words(unit, "disabled").unwrap(),
            ["disable", "disable --runtime"]
        );
        assert_eq!(words(unit, "static"), None);
        assert!(enablement_matches("enabled-runtime", "enabled-runtime"));
        assert!(!enablement_matches("enabled-runtime", "enabled"));
        assert!(enablement_matches("disabled", ""));
        assert!(!enablement_matches("enabled", ""));
        assert!(enablement_commands(unit, "enabled")
            .unwrap()
            .iter()
            .all(|command| command[0] == "--user" && command.last().unwrap() == unit));
    }

    #[test]
    fn a_cancellation_and_a_commit_cannot_both_win() {
        let _guard = GLOBAL_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Cancelled while active: the commit's claim fails and setup rolls back.
        TRANSACTION_STATE.store(ACTIVE, Ordering::SeqCst);
        on_termination_signal(libc::SIGTERM);
        assert!(check_cancelled().is_err());
        assert!(TRANSACTION_STATE
            .compare_exchange(ACTIVE, COMMITTING, Ordering::SeqCst, Ordering::SeqCst)
            .is_err());
        // A second signal changes nothing.
        on_termination_signal(libc::SIGINT);
        assert_eq!(TRANSACTION_STATE.load(Ordering::SeqCst), CANCELLED);

        // Once the commit has claimed the state, a signal is held for it
        // instead of being reported as a cancellation it can no longer honor.
        TRANSACTION_STATE.store(COMMITTING, Ordering::SeqCst);
        on_termination_signal(libc::SIGTERM);
        assert_eq!(TRANSACTION_STATE.load(Ordering::SeqCst), COMMITTING);
        assert_eq!(DEFERRED_SIGNAL.swap(0, Ordering::SeqCst), libc::SIGTERM);
        assert!(check_cancelled().is_ok());
        TRANSACTION_STATE.store(IDLE, Ordering::SeqCst);
    }

    #[test]
    fn only_one_setup_holds_the_lock_at_a_time() {
        let home = unique_test_directory("lock-test");
        let path = home.join("wayexpand/setup.lock");
        let workers = 4;
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(workers + 1));
        let acquired = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for _ in 0..workers {
                let barrier = barrier.clone();
                let acquired = acquired.clone();
                let path = path.clone();
                handles.push(scope.spawn(move || {
                    barrier.wait();
                    let lock = acquire_setup_lock_at(&path);
                    if let Ok(_lock) = lock {
                        acquired.fetch_add(1, Ordering::SeqCst);
                        // Hold the winning lock until all contenders have
                        // attempted acquisition, so a later sequential win
                        // cannot conceal a broken exclusive-lock contract.
                        barrier.wait();
                    } else {
                        barrier.wait();
                    }
                }));
            }
            barrier.wait();
            barrier.wait();
            for handle in handles {
                handle.join().unwrap();
            }
        });
        assert_eq!(acquired.load(Ordering::SeqCst), 1);
        let released = acquire_setup_lock_at(&path).unwrap();
        drop(released);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn setup_lock_is_exclusive_across_processes() {
        const HELPER: &str = "WAYEXPAND_SETUP_LOCK_SUBPROCESS_PATH";
        const EXPECT: &str = "WAYEXPAND_SETUP_LOCK_SUBPROCESS_EXPECT";
        if let (Some(path), Some(expect)) = (std::env::var_os(HELPER), std::env::var_os(EXPECT)) {
            match (acquire_setup_lock_at(Path::new(&path)), expect == "acquire") {
                (Err(error), true) => panic!("could not acquire the released lock: {error:#}"),
                (Ok(_), false) => panic!("acquired a lock another process holds"),
                _ => return,
            }
        }

        let home = unique_test_directory("lock-subprocess");
        let path = home.join("wayexpand/setup.lock");
        let test_exe = std::env::current_exe().unwrap();
        let run_child = |expected: &str| {
            let output = std::process::Command::new(&test_exe)
                .args([
                    "--exact",
                    "setup_transaction::tests::setup_lock_is_exclusive_across_processes",
                    "--nocapture",
                ])
                .env(HELPER, &path)
                .env(EXPECT, expected)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "setup-lock subprocess failed: {expected}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };

        // Several cycles: other tests in this binary spawn processes
        // concurrently, which is what once kept a dropped lock held.
        for _ in 0..5 {
            let held = acquire_setup_lock_at(&path).unwrap();
            run_child("reject");
            drop(held);
            run_child("acquire");
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn dropping_the_lock_releases_it_while_a_copy_of_its_descriptor_is_open() {
        // A process spawned while setup holds the lock shares the lock's
        // open file description until it execs. Model that copy with dup.
        let home = unique_test_directory("lock-inherited");
        let path = home.join("wayexpand/setup.lock");
        let lock = acquire_setup_lock_at(&path).unwrap();
        let inherited = lock._files[0].try_clone().unwrap();
        drop(lock);
        let again = acquire_setup_lock_at(&path)
            .expect("the lock is released although a copy of its descriptor is still open");
        drop(again);
        drop(inherited);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn journal_locator_wins_over_a_changed_xdg_state_home() {
        let home = std::env::temp_dir().join(format!("wx-journal-locator-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&home).unwrap();
        let locator = home.join("stable/transaction.location");
        fs::create_dir_all(locator.parent().unwrap()).unwrap();
        let original_journal = home.join("custom-state/wayexpand/setup-route-transaction.json");
        std::os::unix::fs::symlink(&original_journal, &locator).unwrap();

        let resolved = journal_path_from_locator(&locator, || {
            Ok(home.join("different-state/wayexpand/setup-route-transaction.json"))
        })
        .unwrap();
        assert_eq!(resolved, original_journal);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn session_identity_rejects_a_new_login_or_restarted_compositor() {
        let original = SessionIdentity {
            boot_id: Some("boot-a".into()),
            session_id: Some("3".into()),
            session_type: Some("wayland".into()),
            runtime_dir: Some("/run/user/1000".into()),
            wayland_display: Some("wayland-0".into()),
            display: None,
            compositor_signature: None,
            sockets: BTreeMap::from([(
                "wayland".into(),
                FileIdentity {
                    device: 8,
                    inode: 42,
                },
            )]),
        };
        assert!(original.is_same_session(&original));

        let mut next_login = original.clone();
        next_login.session_id = Some("4".into());
        assert!(!original.is_same_session(&next_login));

        let mut restarted_compositor = original.clone();
        restarted_compositor.sockets.insert(
            "wayland".into(),
            FileIdentity {
                device: 8,
                inode: 43,
            },
        );
        assert!(!original.is_same_session(&restarted_compositor));

        let mut rebooted = original.clone();
        rebooted.boot_id = Some("boot-b".into());
        assert!(!original.is_same_session(&rebooted));
    }

    #[test]
    fn the_journal_round_trips_values_that_need_escaping() {
        let mut original = journal(Vec::new(), &[Step::EnvironmentChanged]);
        let awkward = "/home/u/My Config/\"quoted\"\\back'slash/ünï\tcode";
        original
            .environment
            .insert("XDG_CONFIG_HOME".into(), Some(awkward.into()));
        original.environment.insert("NIRI_SOCKET".into(), None);
        let restored: RouteJournal =
            serde_json::from_slice(&serde_json::to_vec(&original).unwrap()).unwrap();
        assert_eq!(restored, original);
        assert_eq!(
            restored.environment["XDG_CONFIG_HOME"].as_deref(),
            Some(awkward)
        );
    }

    #[test]
    fn legacy_journals_without_session_identity_fail_closed_to_cross_session_recovery() {
        let mut value = serde_json::to_value(journal(
            vec![state("wayexpand-input-method.service", "enabled", true)],
            &[Step::EnvironmentChanged, Step::TargetRestarted],
        ))
        .unwrap();
        value.as_object_mut().unwrap().remove("session_identity");
        let legacy: RouteJournal = serde_json::from_value(value).unwrap();
        let current = SessionIdentity::capture();
        let plan = recovery_plan(
            &legacy,
            &current,
            false,
            RollbackContext::InterruptedRecovery,
        );
        assert!(!plan.restore_environment);
        assert!(!plan
            .reversals
            .iter()
            .any(|reversal| matches!(reversal, Reversal::RestoreEnvironment)));
        assert!(!plan.reversals.iter().any(|reversal| matches!(
            reversal,
            Reversal::StartPrevious(_) | Reversal::VerifyPrevious
        )));
    }
}
