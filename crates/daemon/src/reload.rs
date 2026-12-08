use anyhow::{Context, Result};
mod files;
#[cfg(test)]
use files::{event_requests_rescan, WatchFilter};
use files::{
    file_content_fingerprint, file_stamp, read_regular_config_file, stable_content_fingerprint,
    start_config_watcher, FileStamp,
};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::hash_map::DefaultHasher,
    fs,
    hash::{Hash, Hasher},
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use tracing::{error, info, warn};
use wayexpand_core::{
    limits::MAX_CONFIG_BYTES, Config, ConfigError, ExpansionEngine, FleetConfig, FleetError,
    InjectorCapabilities, InputSourceCapabilities, OrganizationPolicy,
};

const MAX_CONSISTENCY_ATTEMPTS: usize = 3;
const INTEGRITY_CHECK_INTERVAL: Duration = Duration::from_secs(60);
const WATCH_DEBOUNCE: Duration = Duration::from_millis(100);
const RELOAD_RETRY_INITIAL_DELAY: Duration = Duration::from_secs(1);
const RELOAD_RETRY_MAX_DELAY: Duration = Duration::from_secs(60);
/// How often command workers that could not start are tried again.
const WORKER_RETRY_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, Default)]
pub(crate) struct ConfigDiagnostics {
    pub active_path: String,
    pub generation: u64,
    pub loaded_at_unix: u64,
    /// Fingerprint of the effective, validated configuration. This is a
    /// content-free identifier used to bind setup trials to the config that
    /// was actually loaded.
    pub config_fingerprint: String,
    pub last_successful_reload_unix: u64,
    pub enabled_expansions: usize,
    pub disabled_expansions: usize,
    pub generate_only_expansions: usize,
    pub last_reload_failure: String,
    pub validation_errors: String,
}

fn diagnostics_store() -> &'static Mutex<ConfigDiagnostics> {
    static STORE: OnceLock<Mutex<ConfigDiagnostics>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(ConfigDiagnostics::default()))
}

pub(crate) fn diagnostics_snapshot() -> ConfigDiagnostics {
    diagnostics_store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

fn record_initial_config(
    path: &Path,
    fingerprint: String,
    enabled: usize,
    disabled: usize,
    generate_only: usize,
) {
    let now = unix_now();
    let mut state = diagnostics_store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.generation = state.generation.saturating_add(1).max(1);
    state.active_path = path.display().to_string();
    state.loaded_at_unix = now;
    state.config_fingerprint = fingerprint;
    state.last_successful_reload_unix = now;
    state.enabled_expansions = enabled;
    state.disabled_expansions = disabled;
    state.generate_only_expansions = generate_only;
    state.validation_errors.clear();
}

fn record_reload_success(
    path: &Path,
    fingerprint: String,
    enabled: usize,
    disabled: usize,
    generate_only: usize,
) {
    let now = unix_now();
    let mut state = diagnostics_store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.generation = state.generation.saturating_add(1).max(1);
    state.active_path = path.display().to_string();
    state.loaded_at_unix = now;
    state.config_fingerprint = fingerprint;
    state.last_successful_reload_unix = now;
    state.enabled_expansions = enabled;
    state.disabled_expansions = disabled;
    state.generate_only_expansions = generate_only;
    state.validation_errors.clear();
}

fn record_reload_failure(error: &anyhow::Error) {
    let message = safe_reload_error(error);
    let mut state = diagnostics_store()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.last_reload_failure = message.clone();
    state.validation_errors = message;
}

pub struct ReloadableConfig {
    path: PathBuf,
    /// Latest immutable revision observed by the configuration worker. The
    /// reactor compares this token only; it never enumerates fleet paths.
    source_revision: Option<SourceRevision>,
    retry_state: ReloadRetryState,
    last_integrity_check: Instant,
    watch_dirty: Arc<AtomicBool>,
    watch_check_after: Option<Instant>,
    _watcher: Option<RecommendedWatcher>,
    watcher_update: Option<Receiver<(PathBuf, Option<RecommendedWatcher>)>>,
    fleet: bool,
    policy: OrganizationPolicy,
    route_injector: InjectorCapabilities,
    route_source: InputSourceCapabilities,
    pub engine: ExpansionEngine,
    healthy: bool,
    /// The reload being read and built on a worker thread, if any.
    in_flight: Option<InFlightReload>,
    /// A change was seen while a build was in flight, so its result is
    /// already stale; build again once it lands.
    rebuild_after_in_flight: bool,
    /// Wakes the reactor when a background build finishes.
    waker: Option<crate::waker::Waker>,
    /// The daemon runs command snippets on worker threads. Kept here so a
    /// reload, or a retry after a failed start, starts them again.
    async_workers: bool,
    /// Commands are off by enforced organization policy, apart from whether
    /// workers are running.
    commands_restricted: bool,
    /// When to try again after command workers failed to start.
    worker_retry_at: Option<Instant>,
    /// Old engines with live command workers are dropped by this reaper so
    /// their cooperative shutdown joins never run on the input reactor.
    retired_engine_sender: mpsc::Sender<RetiredEngine>,
    /// Completion of the currently retiring runtime. New workers wait until
    /// the old ones have exited, preserving the per-daemon worker limit.
    retiring_runtime: Option<Receiver<()>>,
}

/// A configuration read, validated, and turned into a matcher off the
/// reactor. At the snippet limit that takes a few hundred milliseconds,
/// during which typing would otherwise stall.
struct InFlightReload {
    result: Receiver<ConfigWorkResult>,
    path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SourceRevision {
    primary: Option<FileStamp>,
    fleet: u64,
}

enum ConfigWorkResult {
    Unchanged(SourceRevision),
    Built(SourceRevision, Box<BuildResult>),
    Stale,
}

/// Backoff for retryable load failures and incomplete fleet discovery. A
/// changed stamp bypasses the delay and starts a fresh attempt.
#[derive(Default)]
struct ReloadRetryState {
    revision: Option<SourceRevision>,
    failures: u32,
    retry_at: Option<Instant>,
}

impl ReloadRetryState {
    fn clear(&mut self) {
        *self = Self::default();
    }

    fn schedule(&mut self, revision: Option<SourceRevision>, now: Instant) {
        if self.revision == revision {
            self.failures = self.failures.saturating_add(1);
        } else {
            self.revision = revision;
            self.failures = 1;
        }
        let shift = self.failures.saturating_sub(1).min(6);
        let multiplier = 1u32 << shift;
        let delay = RELOAD_RETRY_INITIAL_DELAY
            .checked_mul(multiplier)
            .unwrap_or(RELOAD_RETRY_MAX_DELAY)
            .min(RELOAD_RETRY_MAX_DELAY);
        self.retry_at = Some(now + delay);
    }
}

struct BuiltConfig {
    engine: ExpansionEngine,
    config_fingerprint: String,
    expansions: usize,
    enabled_expansions: usize,
    disabled_expansions: usize,
    generate_only_expansions: usize,
}

/// Admission rule retained as a pure regression model for stale worker
/// results. Runtime admission now uses worker-produced source revisions and
/// never performs this filesystem comparison on the reactor.
#[cfg(test)]
fn reload_snapshot_is_current<S: PartialEq>(
    request_targets_active_path: bool,
    requested_stamp: &S,
    current_stamp: &S,
    requested_fleet_signature: u64,
    current_fleet_signature: u64,
    built_snapshot: Option<(&S, u64)>,
) -> bool {
    if !request_targets_active_path {
        return false;
    }

    match built_snapshot {
        Some((built_stamp, built_fleet_signature)) => {
            built_stamp == current_stamp && built_fleet_signature == current_fleet_signature
        }
        None => {
            requested_stamp == current_stamp && requested_fleet_signature == current_fleet_signature
        }
    }
}

enum BuildFailure {
    /// Reading or validating the files failed.
    Load(anyhow::Error),
    /// The configuration could not become a matcher.
    Engine(anyhow::Error),
}

type BuildResult = Result<BuiltConfig, BuildFailure>;

struct RetiredEngine {
    engine: ExpansionEngine,
    finished: mpsc::SyncSender<()>,
    waker: Option<crate::waker::Waker>,
}

fn build_config(path: &Path, fleet: bool, policy: &OrganizationPolicy) -> BuildResult {
    for attempt in 0..MAX_CONSISTENCY_ATTEMPTS {
        let fleet_before = if fleet {
            standard_fleet_signature(policy)
        } else {
            0
        };
        let loaded = load_for_mode(path, fleet, policy);
        let fleet_after = if fleet {
            standard_fleet_signature(policy)
        } else {
            0
        };
        if fleet_before != fleet_after {
            if attempt + 1 == MAX_CONSISTENCY_ATTEMPTS {
                return Err(BuildFailure::Load(anyhow::anyhow!(
                    "fleet configuration changed while being built after {MAX_CONSISTENCY_ATTEMPTS} attempts"
                )));
            }
            continue;
        }
        let (config, _) = loaded.map_err(BuildFailure::Load)?;
        let config_fingerprint = fingerprint_config(&config, path).map_err(BuildFailure::Load)?;
        let expansions = config.expansion.len();
        let enabled_expansions = config
            .expansion
            .iter()
            .filter(|entry| entry.is_keyboard_matchable())
            .count();
        let disabled_expansions = config
            .expansion
            .iter()
            .filter(|entry| !entry.enabled)
            .count();
        let generate_only_expansions = config
            .expansion
            .iter()
            .filter(|entry| {
                entry.enabled && entry.delivery == wayexpand_core::ExpansionDelivery::GenerateOnly
            })
            .count();
        let snapshot = config
            .validate_snapshot()
            .map_err(|error| BuildFailure::Engine(anyhow::Error::new(error)))?;
        warn_if_undo_unavailable(&config);
        let engine = ExpansionEngine::from_validated(Arc::new(snapshot));
        return Ok(BuiltConfig {
            engine,
            config_fingerprint,
            expansions,
            enabled_expansions,
            disabled_expansions,
            generate_only_expansions,
        });
    }
    unreachable!("fleet consistency loop returns or fails on every attempt")
}

fn fingerprint_config(config: &Config, config_path: &Path) -> anyhow::Result<String> {
    let serialized = serde_json::to_vec(config)?;
    let key = persistent_fingerprint_key(&fingerprint_key_path(config_path)?)?;
    Ok(fingerprint_config_with_key(&serialized, &key))
}

fn fingerprint_config_with_key(serialized: &[u8], key: &[u8; 32]) -> String {
    use sha2::Digest;
    use std::fmt::Write as _;
    // HMAC keeps status diagnostics from becoming an offline dictionary oracle
    // for short snippets or other low-entropy private config values. The key
    // is stored per user so a daemon restart does not change configuration
    // identity; daemon_instance_id separately binds insertion-test evidence.
    let mut inner = [0x36; 64];
    let mut outer = [0x5c; 64];
    for (index, byte) in key.iter().enumerate() {
        inner[index] ^= byte;
        outer[index] ^= byte;
    }
    let mut inner_hash = sha2::Sha256::new();
    inner_hash.update(inner);
    inner_hash.update(b"wayexpand-config-fingerprint:v1\0");
    inner_hash.update(serialized);
    let inner_digest = inner_hash.finalize();
    let mut outer_hash = sha2::Sha256::new();
    outer_hash.update(outer);
    outer_hash.update(inner_digest);
    let digest = outer_hash.finalize();
    let mut encoded = String::with_capacity(64);
    for byte in digest {
        let _ = write!(encoded, "{byte:02x}");
    }
    format!("hmac-sha256:v1:{encoded}")
}

/// Keep the key in a stable account-home location rather than a session or
/// configurable XDG directory. Setup recovery can run with a different
/// graphical-session environment, but must still compare the same config.
fn fingerprint_key_path(config_path: &Path) -> anyhow::Result<PathBuf> {
    #[cfg(test)]
    {
        let parent = config_path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("test config path has no parent"))?;
        Ok(parent.join(".wayexpand-test-private/config-fingerprint.key"))
    }
    #[cfg(not(test))]
    {
        let _ = config_path;
        // SAFETY: getuid cannot fail.
        let uid = unsafe { libc::getuid() };
        let home = password_database_home(uid)
            .ok_or_else(|| anyhow::anyhow!("cannot locate the user's home for config identity"))?;
        Ok(home.join(".local/state/wayexpand/config-fingerprint.key"))
    }
}

#[cfg(not(test))]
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

fn persistent_fingerprint_key(path: &Path) -> anyhow::Result<[u8; 32]> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let directory = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("config fingerprint key path has no parent"))?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .with_context(|| {
            format!(
                "could not create config identity directory {}",
                directory.display()
            )
        })?;
    let directory_metadata = fs::symlink_metadata(directory).with_context(|| {
        format!(
            "could not inspect config identity directory {}",
            directory.display()
        )
    })?;
    // The final private directory is the security boundary even if its XDG
    // ancestors are searchable. Refuse symlinks, other owners and broad modes.
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    if !directory_metadata.file_type().is_dir()
        || directory_metadata.uid() != uid
        || directory_metadata.permissions().mode() & 0o077 != 0
    {
        anyhow::bail!(
            "config identity directory {} is not private to this user",
            directory.display()
        );
    }

    if path.exists() {
        return read_fingerprint_key(path, uid);
    }

    let mut key = [0; 32];
    getrandom::fill(&mut key).context("could not generate config fingerprint key")?;
    let mut temporary = None;
    let mut file = None;
    for _ in 0..16 {
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let candidate = directory.join(format!(
            ".config-fingerprint-{}-{sequence}.tmp",
            std::process::id()
        ));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&candidate)
        {
            Ok(created) => {
                temporary = Some(candidate);
                file = Some(created);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).context("could not create private config key file"),
        }
    }
    let temporary = temporary.ok_or_else(|| {
        anyhow::anyhow!("could not reserve a temporary config fingerprint key file")
    })?;
    let result = (|| {
        let mut file = file.expect("temporary key path and file are created together");
        file.write_all(&key)
            .context("could not write config fingerprint key")?;
        file.sync_all()
            .context("could not synchronize config fingerprint key")?;
        drop(file);
        match fs::hard_link(&temporary, path) {
            Ok(()) => {
                fs::remove_file(&temporary)
                    .context("could not remove temporary config fingerprint key")?;
                fs::File::open(directory)
                    .and_then(|directory| directory.sync_all())
                    .context("could not synchronize config identity directory")?;
                Ok(key)
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                fs::remove_file(&temporary)
                    .context("could not remove losing temporary config fingerprint key")?;
                read_fingerprint_key(path, uid)
            }
            Err(error) => Err(error).context("could not publish config fingerprint key"),
        }
    })();
    if temporary.exists() {
        let _ = fs::remove_file(&temporary);
    }
    // Do not cache a transient I/O failure. A later reload can retry.
    result
}

fn read_fingerprint_key(path: &Path, uid: libc::uid_t) -> anyhow::Result<[u8; 32]> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = fs::symlink_metadata(path).with_context(|| {
        format!(
            "could not inspect config fingerprint key {}",
            path.display()
        )
    })?;
    if !metadata.file_type().is_file()
        || metadata.uid() != uid
        || metadata.permissions().mode() & 0o077 != 0
        || metadata.len() != 32
    {
        anyhow::bail!(
            "config fingerprint key {} has unsafe ownership, permissions, or contents",
            path.display()
        );
    }
    let mut file = fs::File::open(path)
        .with_context(|| format!("could not open config fingerprint key {}", path.display()))?;
    let mut key = [0; 32];
    file.read_exact(&mut key)
        .context("config fingerprint key could not be read completely")?;
    Ok(key)
}

fn source_revision(path: &Path, fleet: bool, policy: &OrganizationPolicy) -> SourceRevision {
    SourceRevision {
        primary: file_stamp(path),
        fleet: if fleet {
            standard_fleet_signature(policy)
        } else {
            0
        },
    }
}

/// Filesystem discovery and engine construction share a configuration worker.
/// The reactor receives only the immutable source revision and prepared build.
fn config_work(
    path: &Path,
    fleet: bool,
    policy: &OrganizationPolicy,
    known_revision: Option<SourceRevision>,
    force: bool,
) -> ConfigWorkResult {
    let before = source_revision(path, fleet, policy);
    if !force && known_revision == Some(before) {
        return ConfigWorkResult::Unchanged(before);
    }
    let built = build_config(path, fleet, policy);
    let after = source_revision(path, fleet, policy);
    if before != after {
        return ConfigWorkResult::Stale;
    }
    ConfigWorkResult::Built(after, Box::new(built))
}

/// Disable automatic expansion on `engine` while the active route cannot
/// satisfy its effective organization policy.
fn apply_backend_policy_gate(
    engine: &mut ExpansionEngine,
    route_injector: InjectorCapabilities,
    route_source: InputSourceCapabilities,
) {
    let violation = engine.capability_violation_for_source(route_injector, route_source);
    engine.set_backend_policy_blocked(violation.is_some());
    if let Some(violation) = violation {
        warn!(reason = %violation, "active backend cannot satisfy effective policy; automatic expansion is disabled");
    }
}

/// No current daemon output route can verify that the application applied
/// an expansion, so the daemon never records undo state. Say so rather than
/// leaving a configured `undo_chord` silently inert.
fn warn_if_undo_unavailable(config: &wayexpand_core::Config) {
    if config.settings.undo_chord.is_some() {
        warn!(
            "undo_chord is set, but expansion undo is unavailable: no current output route can verify the application text it would undo"
        );
    }
}

impl ReloadableConfig {
    pub fn load_with_fleet_and_policy(
        path: impl Into<PathBuf>,
        policy: OrganizationPolicy,
    ) -> Result<Self> {
        Self::load_mode_with_policy(path.into(), true, policy)
    }

    pub fn load_with_policy(path: impl Into<PathBuf>, policy: OrganizationPolicy) -> Result<Self> {
        Self::load_mode_with_policy(path.into(), false, policy)
    }

    fn load_mode_with_policy(
        path: PathBuf,
        fleet: bool,
        policy: OrganizationPolicy,
    ) -> Result<Self> {
        // Take the change-detection baseline before loading. If a fleet layer
        // changes during startup, the first integrity scan will see it rather
        // than accepting a post-load signature for an engine built from older
        // contents.
        let initial_revision = source_revision(&path, fleet, &policy);
        let (config, _stamp) = load_for_mode(&path, fleet, &policy)?;
        let enabled_expansions = config
            .expansion
            .iter()
            .filter(|entry| entry.is_keyboard_matchable())
            .count();
        let disabled_expansions = config
            .expansion
            .iter()
            .filter(|entry| !entry.enabled)
            .count();
        let generate_only_expansions = config
            .expansion
            .iter()
            .filter(|entry| {
                entry.enabled && entry.delivery == wayexpand_core::ExpansionDelivery::GenerateOnly
            })
            .count();
        let snapshot = config
            .validate_snapshot()
            .map_err(|error| anyhow::anyhow!("invalid configuration: {error}"))?;
        warn_if_undo_unavailable(&config);
        let engine = ExpansionEngine::from_validated(Arc::new(snapshot));
        record_initial_config(
            &path,
            fingerprint_config(&config, &path)?,
            enabled_expansions,
            disabled_expansions,
            generate_only_expansions,
        );
        let (retired_engine_sender, retired_engine_receiver) = mpsc::channel::<RetiredEngine>();
        thread::Builder::new()
            .name("wayexpand-engine-reaper".into())
            .spawn(move || {
                while let Ok(retired) = retired_engine_receiver.recv() {
                    drop(retired.engine);
                    let _ = retired.finished.send(());
                    if let Some(waker) = retired.waker {
                        waker.wake();
                    }
                }
            })?;
        let watch_dirty = Arc::new(AtomicBool::new(false));
        let watcher = start_config_watcher(&path, fleet, Arc::clone(&watch_dirty));
        Ok(Self {
            path,
            source_revision: Some(initial_revision),
            retry_state: ReloadRetryState::default(),
            // Recheck the pre-load revision as soon as the reactor starts.
            // The potentially slow filesystem scan itself runs in a worker.
            last_integrity_check: Instant::now()
                .checked_sub(INTEGRITY_CHECK_INTERVAL)
                .unwrap_or_else(Instant::now),
            watch_dirty,
            watch_check_after: None,
            _watcher: watcher,
            watcher_update: None,
            fleet,
            policy,
            route_injector: InjectorCapabilities::default(),
            route_source: InputSourceCapabilities::default(),
            engine,
            healthy: true,
            in_flight: None,
            rebuild_after_in_flight: false,
            waker: None,
            async_workers: false,
            commands_restricted: false,
            worker_retry_at: None,
            retired_engine_sender,
            retiring_runtime: None,
        })
    }

    /// Wake the reactor through `waker` when a background reload finishes.
    pub fn set_waker(&mut self, waker: crate::waker::Waker) {
        self.waker = Some(waker);
    }

    /// Store the negotiated route contract and apply it to the active policy.
    /// Every future reload is checked against this same live route before its
    /// engine is published.
    pub fn set_route_capabilities(
        &mut self,
        injector: InjectorCapabilities,
        source: InputSourceCapabilities,
    ) {
        self.route_injector = injector;
        self.route_source = source;
        self.refresh_backend_policy_gate();
    }

    fn refresh_backend_policy_gate(&mut self) {
        apply_backend_policy_gate(&mut self.engine, self.route_injector, self.route_source);
    }

    /// Run command snippets and hotkey actions on worker threads, now and
    /// after every reload. `restricted` is the enforced organization policy's
    /// decision to disable commands. Returns whether the
    /// workers started; if not, commands stay off and starting is retried.
    pub fn start_async_workers(&mut self, restricted: bool) -> bool {
        self.async_workers = true;
        self.commands_restricted = restricted;
        self.ensure_async_workers()
    }

    /// Start command workers if they should run and are not running, and
    /// set whether commands may run accordingly.
    fn ensure_async_workers(&mut self) -> bool {
        if !self.async_workers {
            // Not a daemon host: commands keep whatever state was inherited.
            return true;
        }
        if let Some(retiring) = &self.retiring_runtime {
            match retiring.try_recv() {
                Ok(()) | Err(TryRecvError::Disconnected) => self.retiring_runtime = None,
                Err(TryRecvError::Empty) => {
                    if !self.engine.requires_async_workers() {
                        self.worker_retry_at = None;
                        return true;
                    }
                    self.engine
                        .set_commands_disabled(self.commands_restricted || self.async_workers);
                    self.worker_retry_at = None;
                    return false;
                }
            }
        }
        if !self.engine.requires_async_workers() {
            self.worker_retry_at = None;
            return true;
        }
        let running = self.engine.enable_async_commands();
        self.worker_retry_at = (!running).then(|| Instant::now() + WORKER_RETRY_INTERVAL);
        self.engine
            .set_commands_disabled(self.commands_restricted || !running);
        running
    }

    fn retry_async_workers(&mut self) {
        if self.retiring_runtime.is_some() {
            if self.ensure_async_workers() {
                info!("command workers restarted after old runtime shutdown");
            }
            return;
        }
        if self
            .worker_retry_at
            .is_some_and(|retry_at| Instant::now() >= retry_at)
            && self.ensure_async_workers()
        {
            info!("command workers started; command-backed actions are enabled again");
        }
    }

    /// Parse first, then replace the live engine. Invalid edits leave the old
    /// configuration running and are reported to the operator.
    pub fn reload_if_changed(&mut self) {
        self.collect_watcher_update();
        self.retry_async_workers();
        let now = Instant::now();
        if self.watch_dirty.swap(false, Ordering::AcqRel) {
            if self.in_flight.is_some() {
                // The active worker's snapshot may now be stale. Drop its
                // result and scan again after it completes instead of doing
                // reactor-side metadata checks before promotion.
                self.rebuild_after_in_flight = true;
                self.watch_check_after = None;
            } else if self.watch_check_after.is_none() {
                self.watch_check_after = Some(now + WATCH_DEBOUNCE);
            }
        }
        self.collect_reload();
        let watch_due = self
            .watch_check_after
            .is_some_and(|deadline| now >= deadline);
        let integrity_due =
            now.duration_since(self.last_integrity_check) >= INTEGRITY_CHECK_INTERVAL;
        let retry_due = self.retry_state.revision == self.source_revision
            && self
                .retry_state
                .retry_at
                .is_some_and(|deadline| now >= deadline);
        if !watch_due && !integrity_due && !retry_due {
            return;
        }
        if watch_due {
            self.watch_check_after = None;
        }
        if integrity_due {
            self.last_integrity_check = now;
        }
        if watch_due || integrity_due || retry_due {
            // Watcher events force a rebuild because coarse filesystems can
            // report a content change without changing metadata. Integrity
            // polls only scan on a worker and build when its generation token
            // differs from the last accepted one.
            self.start_config_work(watch_due || retry_due);
        }
    }

    pub fn reload_now(&mut self) {
        // Do not collect an already-finished build before recording this
        // request. The worker may finish between the caller's edit and this
        // method, which otherwise makes a second reload depend on scheduling:
        // the first result can be applied and the follow-up request can be
        // lost at the boundary. Queue the request explicitly and let
        // `collect_reload` start the follow-up after the current result is
        // applied.
        if self.in_flight.is_some() {
            self.rebuild_after_in_flight = true;
            self.last_integrity_check = Instant::now();
            self.watch_check_after = None;
            self.watch_dirty.store(false, Ordering::Release);
            self.retry_state.clear();
            return;
        }
        self.collect_reload();
        self.last_integrity_check = Instant::now();
        self.watch_check_after = None;
        self.watch_dirty.store(false, Ordering::Release);
        self.retry_state.clear();
        self.start_config_work(true);
    }

    /// Select a different primary library. The old engine remains installed
    /// while the new one is built; callers should pause matching until the
    /// selected path is healthy.
    pub fn switch_path(&mut self, path: PathBuf) {
        if self.path == path && self.healthy {
            self.reload_now();
            return;
        }
        if self.path == path
            && self
                .in_flight
                .as_ref()
                .is_some_and(|load| load.path == path)
        {
            return;
        }
        self.path = path;
        self.healthy = false;
        self.source_revision = None;
        self.retry_state.clear();
        self.watch_dirty.store(false, Ordering::Release);
        self.watch_check_after = None;
        self.last_integrity_check = Instant::now();
        self._watcher = None;
        self.start_watcher_update();
        if self.in_flight.is_some() {
            self.rebuild_after_in_flight = true;
        } else {
            self.start_config_work(true);
        }
    }

    /// Install the watcher for a switched config path off the keyboard
    /// reactor. Watch setup canonicalizes paths and touches filesystem state.
    fn start_watcher_update(&mut self) {
        let path = self.path.clone();
        let fleet = self.fleet;
        let dirty = Arc::clone(&self.watch_dirty);
        let (sender, receiver) = mpsc::sync_channel(1);
        match thread::Builder::new()
            .name("wayexpand-config-watcher".into())
            .spawn(move || {
                let watcher = start_config_watcher(&path, fleet, dirty);
                let _ = sender.send((path, watcher));
            }) {
            Ok(_) => self.watcher_update = Some(receiver),
            Err(error) => {
                warn!(%error, "could not start configuration watcher worker; integrity polling remains enabled")
            }
        }
    }

    fn collect_watcher_update(&mut self) {
        let Some(receiver) = self.watcher_update.as_ref() else {
            return;
        };
        match receiver.try_recv() {
            Ok((path, watcher)) => {
                self.watcher_update = None;
                if path == self.path {
                    self._watcher = watcher;
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.watcher_update = None;
                warn!("configuration watcher worker ended without a result; integrity polling remains enabled");
            }
        }
    }

    /// Discover source metadata and build a changed generation off the
    /// reactor. The result contains only an immutable revision and snapshot.
    fn start_config_work(&mut self, force: bool) {
        if self.in_flight.is_some() {
            self.rebuild_after_in_flight |= force;
            return;
        }
        let (sender, result) = mpsc::sync_channel(1);
        let path = self.path.clone();
        let in_flight_path = path.clone();
        let fleet = self.fleet;
        let policy = self.policy.clone();
        let known_revision = self.source_revision;
        let waker = self.waker.clone();
        let spawned = thread::Builder::new()
            .name("wayexpand-config-worker".into())
            .spawn(move || {
                // A dropped receiver (daemon stopping) just discards it.
                let work = config_work(&path, fleet, &policy, known_revision, force);
                let _ = sender.send(work);
                if let Some(waker) = waker {
                    waker.wake();
                }
            });
        match spawned {
            Ok(_) => {
                self.in_flight = Some(InFlightReload {
                    result,
                    path: in_flight_path,
                })
            }
            Err(error) => {
                warn!(%error, "could not start configuration worker; retaining the active engine and scheduling a retry");
                self.retry_state
                    .schedule(self.source_revision, Instant::now());
            }
        }
    }

    /// Apply a finished background reload, without waiting for one that is
    /// still being built.
    fn collect_reload(&mut self) {
        let Some(in_flight) = self.in_flight.as_ref() else {
            return;
        };
        let work = match in_flight.result.try_recv() {
            Ok(work) => work,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                warn!("configuration worker ended without a result; scheduling another scan");
                self.in_flight = None;
                self.rebuild_after_in_flight = false;
                self.retry_state
                    .schedule(self.source_revision, Instant::now());
                return;
            }
        };
        let built_path = in_flight.path.clone();
        self.in_flight = None;
        let invalidated = std::mem::take(&mut self.rebuild_after_in_flight);
        if built_path == self.path && !invalidated {
            match work {
                ConfigWorkResult::Unchanged(revision) => {
                    self.source_revision = Some(revision);
                }
                ConfigWorkResult::Built(revision, built) => {
                    self.source_revision = Some(revision);
                    self.apply_reload(*built, revision);
                }
                ConfigWorkResult::Stale => {
                    // The worker saw a source change during discovery/build.
                    // Immediately prepare the newer generation off-reactor.
                    self.rebuild_after_in_flight = true;
                }
            }
        } else {
            self.rebuild_after_in_flight = true;
        }
        if std::mem::take(&mut self.rebuild_after_in_flight) {
            self.start_config_work(true);
        }
    }

    /// Wait for a background reload and apply it.
    #[cfg(test)]
    pub fn finish_pending_reload(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.in_flight.is_some() || self.rebuild_after_in_flight {
            assert!(
                Instant::now() < deadline,
                "configuration reload never finished"
            );
            self.collect_reload();
            if std::mem::take(&mut self.rebuild_after_in_flight) {
                self.start_config_work(true);
            }
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Swap in a built engine, carrying the live runtime state over, or
    /// keep the running configuration and report why the new one was refused.
    fn apply_reload(&mut self, built: BuildResult, revision: SourceRevision) {
        match built {
            Ok(BuiltConfig {
                mut engine,
                config_fingerprint,
                expansions,
                enabled_expansions,
                disabled_expansions,
                generate_only_expansions,
            }) => {
                // Pause, password-field, composition and window state,
                // command restrictions and host hooks all carry over, as of
                // now rather than when the build started; losing any of them
                // would, for example, resume matching inside a password field.
                engine.inherit_runtime_state(&self.engine);
                // Gate the new engine before it replaces the old one, so no
                // turn ever runs it ungated.
                apply_backend_policy_gate(&mut engine, self.route_injector, self.route_source);
                // A host that enabled workers on the engine directly wants
                // them after the reload too.
                self.async_workers |= self.engine.async_commands_enabled();
                // The old runtime's Drop joins its command and hotkey workers.
                // Hand it to a reaper so a blocked cancellation cannot stall
                // this input-reactor turn. New workers remain disabled until
                // the reaper confirms the old set has exited.
                let old_engine = std::mem::replace(&mut self.engine, engine);
                crate::status::set_raw_capture_fallback(
                    self.engine.raw_capture_fallback_enabled(),
                    self.engine.raw_capture_app_count(),
                );
                let old_runtime_enabled = old_engine.async_commands_enabled();
                self.async_workers |= old_runtime_enabled;
                if old_runtime_enabled {
                    let (finished, completion) = mpsc::sync_channel(1);
                    self.retiring_runtime = Some(completion);
                    let retired = RetiredEngine {
                        engine: old_engine,
                        finished,
                        waker: self.waker.clone(),
                    };
                    if let Err(error) = self.retired_engine_sender.send(retired) {
                        // The reaper only exits when ReloadableConfig is
                        // dropped. A disconnected channel therefore means a
                        // broken reaper; keep teardown correct and surface
                        // the exceptional synchronous fallback.
                        warn!("engine reaper stopped unexpectedly; disposing old engine inline");
                        drop(error.0.engine);
                        let _ = error.0.finished.send(());
                    }
                } else {
                    drop(old_engine);
                }
                if !self.ensure_async_workers() {
                    warn!(
                        "command workers could not restart after configuration reload; command-backed actions are disabled until old workers exit or a retry succeeds"
                    );
                }
                self.source_revision = Some(revision);
                self.retry_state.clear();
                self.last_integrity_check = Instant::now();
                self.healthy = true;
                record_reload_success(
                    &self.path,
                    config_fingerprint,
                    enabled_expansions,
                    disabled_expansions,
                    generate_only_expansions,
                );
                info!(expansions, "configuration reloaded");
            }
            Err(BuildFailure::Engine(error)) => {
                self.healthy = false;
                self.source_revision = Some(revision);
                self.retry_state.clear();
                record_reload_failure(&error);
                error!(
                    reason = %safe_reload_error(&error),
                    "configuration reload rejected; keeping previous configuration"
                )
            }
            Err(BuildFailure::Load(error)) => {
                self.healthy = false;
                self.source_revision = Some(revision);
                record_reload_failure(&error);
                if transient_reload_failure(&error) {
                    self.retry_state.schedule(Some(revision), Instant::now());
                    info!(
                        retry_after_seconds = self
                            .retry_state
                            .retry_at
                            .map(|deadline| deadline
                                .saturating_duration_since(Instant::now())
                                .as_secs())
                            .unwrap_or(0),
                        "retryable configuration load or fleet discovery failure; retry scheduled"
                    );
                } else {
                    self.retry_state.clear();
                }
                error!(
                    reason = %safe_reload_error(&error),
                    "configuration reload rejected; keeping previous configuration"
                )
            }
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn healthy(&self) -> bool {
        self.healthy
    }

    /// Operational state for status and user-facing diagnostics. A config
    /// path switch is reported as loading until its current target finishes;
    /// an invalid completed load remains distinctly rejected.
    pub fn status_state(&self) -> &'static str {
        if self.healthy {
            "ok"
        } else if self.rebuild_after_in_flight
            || self
                .in_flight
                .as_ref()
                .is_some_and(|load| load.path == self.path)
        {
            "loading"
        } else {
            "reload-rejected"
        }
    }
}

fn transient_reload_failure(error: &anyhow::Error) -> bool {
    if let Some(error) = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<ConfigError>())
    {
        return match error {
            ConfigError::Busy { .. } => true,
            ConfigError::Read { source, .. } => source.kind() != std::io::ErrorKind::InvalidInput,
            _ => false,
        };
    }
    if error
        .chain()
        .any(|cause| cause.downcast_ref::<FleetError>().is_some())
    {
        // A fleet over-limit result is not necessarily stable: deterministic
        // fallback signatures sample only a bounded part of a large tree, so
        // periodically rerun discovery even when that metadata revision looks
        // unchanged. Syntax and merge conflicts remain rejected until edited.
        return error.chain().any(|cause| {
            cause
                .downcast_ref::<FleetError>()
                .is_some_and(|fleet_error| {
                    matches!(
                        fleet_error,
                        FleetError::LimitExceeded { .. }
                            | FleetError::OrganizationPathNotRootOwned { .. }
                            | FleetError::InvalidOrganizationDirectory { .. }
                    )
                })
        });
    }
    let message = error.to_string();
    message.contains("changed while being read") || message.contains("changed while being built")
}

pub(crate) fn safe_reload_error(error: &anyhow::Error) -> String {
    if let Some(error) = error.downcast_ref::<ConfigError>() {
        return error.safe_summary();
    }
    // Previously wrapped in an untyped message, so a fleet conflict was
    // logged as "configuration could not be read consistently".
    if let Some(error) = error.downcast_ref::<FleetError>() {
        return format!("fleet configuration invalid: {}", error.safe_summary());
    }
    "configuration could not be read consistently".into()
}

fn load_consistent(path: &Path) -> Result<(Config, Option<FileStamp>, String)> {
    for _attempt in 0..MAX_CONSISTENCY_ATTEMPTS {
        let before = file_stamp(path);
        let content_before = file_content_fingerprint(path);
        let loaded = Config::load_versioned(path)?;
        let source = loaded.source().to_owned();
        let config = loaded.config;
        let after = file_stamp(path);
        let content_after = file_content_fingerprint(path);
        if before == after && content_before == content_after {
            return Ok((config, after, source));
        }
    }
    anyhow::bail!(
        "configuration changed while being read after {MAX_CONSISTENCY_ATTEMPTS} attempts"
    )
}

fn load_for_mode(
    path: &Path,
    fleet: bool,
    policy: &OrganizationPolicy,
) -> Result<(Config, Option<FileStamp>)> {
    // Layer files in snippets.d are validated by the fleet loader, which is
    // the only daemon path that reads them (and follows symlinks as it does).
    // A layer can change while that merge is in progress, so take a signature
    // before and after the full load and retry rather than briefly promoting a
    // mixed snapshot of the library.
    for attempt in 0..MAX_CONSISTENCY_ATTEMPTS {
        let (mut base, stamp, base_source) = load_consistent(path)?;
        if fleet {
            let before = standard_fleet_content_signature(policy);
            // Kept typed so `safe_reload_error` can report what went wrong.
            let merged =
                FleetConfig::load_standard_with_base_source_and_policy(base, &base_source, policy)
                    .map_err(anyhow::Error::new)?;
            let after = standard_fleet_content_signature(policy);
            if before != after {
                if attempt + 1 == MAX_CONSISTENCY_ATTEMPTS {
                    anyhow::bail!(
                        "fleet configuration changed while being read after {MAX_CONSISTENCY_ATTEMPTS} attempts"
                    );
                }
                continue;
            }
            for violation in &merged.policy_violations {
                super::policy::log_violation(policy, violation);
            }
            base = merged.config;
        }

        base.apply_administrator_policy(policy)
            .map_err(anyhow::Error::new)?;

        return Ok((base, stamp));
    }
    unreachable!("fleet consistency loop returns or fails on every attempt")
}

fn standard_fleet_signature(policy: &OrganizationPolicy) -> u64 {
    FleetConfig::standard_source_signature_for_policy(policy)
}

// Test helper for computing a deterministic metadata signature over explicit
// paths. Runtime source discovery uses `source_revision` on the worker.
#[cfg(test)]
fn fleet_signature_for(paths: impl IntoIterator<Item = PathBuf>) -> u64 {
    FleetConfig::source_metadata_signature(paths)
}

/// Exact content signature for the background fleet load consistency check.
/// Keep content I/O off the reactor; `fleet_signature_for` above is the fast
/// metadata-only change probe used there.
fn standard_fleet_content_signature(policy: &OrganizationPolicy) -> u64 {
    match FleetConfig::standard_source_files_for_policy(policy) {
        Ok(paths) => {
            let mut hasher = DefaultHasher::new();
            let mut paths: Vec<_> = paths.into_iter().collect();
            paths.sort();
            for path in paths {
                path.hash(&mut hasher);
                match read_regular_config_file(&path) {
                    Some((_, contents)) => {
                        b"contents".hash(&mut hasher);
                        stable_content_fingerprint(&contents).hash(&mut hasher);
                    }
                    None => {
                        b"unavailable".hash(&mut hasher);
                        if let Ok(metadata) = fs::metadata(&path) {
                            metadata.len().hash(&mut hasher);
                            metadata.ino().hash(&mut hasher);
                            metadata.ctime().hash(&mut hasher);
                            metadata.ctime_nsec().hash(&mut hasher);
                        }
                    }
                }
            }
            hasher.finish()
        }
        Err(error) => {
            let mut hasher = DefaultHasher::new();
            error.to_string().hash(&mut hasher);
            hasher.finish()
        }
    }
}

#[cfg(test)]
mod tests;

/// Scheduler model for the reload/async-completion handoff. ReloadableConfig
/// promotes engines and drains completions on the same reactor; each engine
/// owns its completion queue, so a retired engine's result cannot be consumed
/// by the replacement engine. The model uses separate per-epoch mailboxes to
/// exercise that ownership boundary while invoking the production reload
/// snapshot admission predicate.
#[cfg(all(test, feature = "loom-tests"))]
mod reload_async_loom {
    use loom::sync::{Arc, Mutex};
    use loom::thread;

    use super::reload_snapshot_is_current;

    #[derive(Default)]
    struct ReactorState {
        active_epoch: u8,
        promoted: bool,
        applied: Option<(u8, u8, bool)>,
    }

    #[test]
    fn reload_promotion_never_applies_a_retired_engine_completion() {
        loom::model(|| {
            // The build and current file both describe snapshot 2. Stale file
            // and fleet snapshots are exhaustively tested against this same
            // production predicate by reload_admission_exhaustively... below.
            let old_engine_completion = Arc::new(loom::sync::atomic::AtomicBool::new(false));
            let replacement_engine_completion =
                Arc::new(loom::sync::atomic::AtomicBool::new(false));
            let reactor = Arc::new(Mutex::new(ReactorState {
                active_epoch: 1,
                ..ReactorState::default()
            }));

            let completion_mailbox = Arc::clone(&old_engine_completion);
            let command_worker = thread::spawn(move || {
                thread::yield_now();
                // Completion remains in the mailbox owned by engine epoch 1.
                completion_mailbox.store(true, loom::sync::atomic::Ordering::Release);
            });

            let promotion_state = Arc::clone(&reactor);
            let promoter = thread::spawn(move || {
                thread::yield_now();
                // Reload promotion and completion draining are serialized by
                // the production input reactor. File metadata can still
                // change independently while the predicate is evaluated.
                let mut state = promotion_state.lock().unwrap();
                let still_current =
                    reload_snapshot_is_current(true, &2_u8, &2_u8, 4, 4, Some((&2_u8, 4)));
                if still_current {
                    state.active_epoch = 2;
                    state.promoted = true;
                }
            });

            let drain_state = Arc::clone(&reactor);
            let old_mailbox = Arc::clone(&old_engine_completion);
            let new_mailbox = Arc::clone(&replacement_engine_completion);
            let drainer = thread::spawn(move || {
                thread::yield_now();
                let mut state = drain_state.lock().unwrap();
                let active_epoch = state.active_epoch;
                let pending = match active_epoch {
                    1 => old_mailbox.swap(false, loom::sync::atomic::Ordering::AcqRel),
                    2 => new_mailbox.swap(false, loom::sync::atomic::Ordering::AcqRel),
                    _ => unreachable!("model has exactly two runtime epochs"),
                };
                if pending {
                    state.applied = Some((1, active_epoch, state.promoted));
                }
            });

            command_worker.join().unwrap();
            promoter.join().unwrap();
            drainer.join().unwrap();

            let state = reactor.lock().unwrap();
            if let Some((completion_epoch, applied_epoch, promoted_before_apply)) = state.applied {
                assert_eq!(completion_epoch, applied_epoch);
                assert!(
                    !promoted_before_apply,
                    "a retired engine completion was applied after reload promotion"
                );
            }
            if state.promoted {
                assert_eq!(state.active_epoch, 2);
                assert!(
                    !replacement_engine_completion.load(loom::sync::atomic::Ordering::Acquire),
                    "the replacement runtime must not inherit the retired completion"
                );
            }
        });
    }

    /// Compose the boundaries exercised by the individual models: an old
    /// output is in flight while the reactor changes target/consent, publishes
    /// a new engine epoch, and starts shutdown. A late worker completion must
    /// neither mutate the new engine nor make the uncertain output replayable.
    #[test]
    fn output_reload_focus_and_shutdown_interleaving_quarantines_stale_work() {
        use loom::sync::Mutex;
        use wayexpand_core::FocusCheck;

        use crate::{
            assurance::tracked_output_baseline_is_valid,
            pending_output::{outcome_invalidates_context, OutputIntegrityGate},
        };

        const AUTHORIZED_MODE: u64 = (1 << 2) | 1;
        const REVOKED_AND_REGRANTED_MODE: u64 = (3 << 2) | 1;

        #[derive(Default)]
        struct State {
            active_epoch: u8,
            focus_generation: u8,
            mode_state: u64,
            shutdown: bool,
            output_events: usize,
            output_events_after_invalidation: usize,
            worker_completion_epoch: Option<u8>,
            completion_applied: bool,
            command_completion_epoch: Option<u8>,
            command_completion_applied: bool,
            partial_injector_failure_seen: bool,
            partial_failure_invalidates_context: bool,
            quarantined: bool,
            replay_count: usize,
            integrity: OutputIntegrityGate,
        }

        // The additional command worker adds an independent completion
        // actor. Bound scheduler preemptions while retaining exhaustive
        // coverage of every transition point in this compact model.
        let mut builder = loom::model::Builder::new();
        builder.preemption_bound = Some(3);
        builder.max_branches = 10_000;
        builder.check(|| {
            let state = Arc::new(Mutex::new(State {
                active_epoch: 1,
                focus_generation: 1,
                mode_state: AUTHORIZED_MODE,
                ..State::default()
            }));

            // This worker models a paced two-unit stream. There is a gap
            // between each checkpoint and backend call. Invalidation may
            // race with one admitted call but must stop the next checkpoint;
            // already-emitted text cannot be retracted.
            let worker_state = Arc::clone(&state);
            let worker = thread::spawn(move || {
                for _unit in 0..2 {
                    let admitted = {
                        let state = worker_state.lock().unwrap();
                        let focus = if state.focus_generation == 1 {
                            FocusCheck::Unchanged
                        } else {
                            FocusCheck::Changed
                        };
                        !state.shutdown && tracked_output_baseline_is_valid(state.mode_state, focus)
                    };
                    if !admitted {
                        break;
                    }
                    thread::yield_now();

                    let mut state = worker_state.lock().unwrap();
                    state.output_events += 1;
                    if state.shutdown
                        || state.focus_generation != 1
                        || state.mode_state != AUTHORIZED_MODE
                    {
                        state.output_events_after_invalidation += 1;
                        state.integrity.interrupt_for_physical_input();
                    }
                }

                let mut state = worker_state.lock().unwrap();
                if state.output_events > 0 {
                    // Model the injector failing after a previously submitted
                    // output unit. The same production classifier used by the
                    // reactor must make this result non-replayable.
                    let outcome = wayexpand_core::TransactionOutcome::UnknownPartialFailure {
                        source: wayexpand_core::InjectorError::input_interrupted("loom-model"),
                    };
                    state.partial_injector_failure_seen = true;
                    state.partial_failure_invalidates_context =
                        outcome_invalidates_context(&outcome);
                }
                // Completion belongs to runtime epoch 1 even if epoch 2 has
                // already been promoted by the reactor.
                state.worker_completion_epoch = Some(1);
            });

            // A command was admitted by the old engine before reload. Its
            // completion remains tagged with that engine epoch even if it
            // races the output worker and the reactor's reload transition.
            let command_state = Arc::clone(&state);
            let command_worker = thread::spawn(move || {
                thread::yield_now();
                command_state.lock().unwrap().command_completion_epoch = Some(1);
            });

            let reactor_state = Arc::clone(&state);
            let reactor = thread::spawn(move || {
                thread::yield_now();
                let mut state = reactor_state.lock().unwrap();

                // A→B→A still changes the identity generation; revoking then
                // restoring consent also has a distinct generation.
                state.focus_generation += 1;
                state.mode_state = REVOKED_AND_REGRANTED_MODE;
                state.integrity.interrupt_for_physical_input();

                // Promote a validated replacement configuration and request
                // shutdown while the previous worker may still be finishing.
                let reload_is_current =
                    reload_snapshot_is_current(true, &2_u8, &2_u8, 9, 9, Some((&2_u8, 9)));
                if reload_is_current {
                    state.active_epoch = 2;
                }
                state.shutdown = true;

                if state.worker_completion_epoch == Some(state.active_epoch) {
                    state.completion_applied = true;
                }
                if state.command_completion_epoch == Some(state.active_epoch) {
                    state.command_completion_applied = true;
                }
            });

            worker.join().unwrap();
            command_worker.join().unwrap();
            reactor.join().unwrap();

            let mut state = state.lock().unwrap();
            assert_eq!(state.active_epoch, 2);
            assert_eq!(state.worker_completion_epoch, Some(1));
            assert!(
                !state.completion_applied,
                "retired completion crossed the reload epoch"
            );
            assert_eq!(state.command_completion_epoch, Some(1));
            assert!(
                !state.command_completion_applied,
                "a pending command completion crossed the reload epoch"
            );
            if state.partial_injector_failure_seen {
                assert!(
                    state.partial_failure_invalidates_context,
                    "partial injector failure must invalidate output context"
                );
            }
            // Resolve only after the output worker's terminal result is
            // published. A partial injector failure uses the production
            // classifier, while focus/consent/shutdown invalidation remains
            // independently terminal.
            let invalidate_context = state.partial_failure_invalidates_context
                || state.focus_generation != 1
                || state.mode_state != AUTHORIZED_MODE
                || state.shutdown;
            state.quarantined = state.integrity.resolve(invalidate_context);
            let continuation = crate::pending_output::output_continuation(
                crate::pending_output::OutputOrigin::Command,
                state.quarantined,
                false,
            );
            if continuation == crate::pending_output::OutputContinuation::ReplayFollowUp {
                state.replay_count += 1;
            }
            if state.partial_injector_failure_seen {
                assert_eq!(
                    continuation,
                    crate::pending_output::OutputContinuation::Quarantine,
                    "uncertain command output must never be replayed"
                );
            }
            assert!(
                state.quarantined,
                "invalidated output must quarantine the target context"
            );
            assert_eq!(
                state.replay_count, 0,
                "uncertain output must never be replayed"
            );
            assert!(
                state.output_events_after_invalidation <= 1,
                "only one backend call admitted before invalidation may still be in flight"
            );
        });
    }
}
