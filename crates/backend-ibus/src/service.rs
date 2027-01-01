use super::{
    profiles::ProfileRouting,
    telemetry::{self, ConfigWatcherState, IbusTelemetry, ReloadOutcome},
    IbusAction, IbusEngineAdapter,
};
use notify::{RecursiveMode, Watcher};
use std::{
    collections::{HashMap, HashSet},
    env,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tracing::{info, warn};
use wayexpand_core::{
    default_config_path, Config, ConfigError, ConfigSnapshot, ConfigStore, FleetConfig,
    LibraryLoadMode, OrganizationPolicy, ValidatedConfig, WindowContext, WindowTracker,
};
use wayexpand_session::{Compositor, SessionResolution, WindowTrackerKind};
use zbus::{
    blocking::{connection::Builder, Connection},
    interface,
    zvariant::{OwnedObjectPath, OwnedValue, StructureBuilder, Value},
};

/// Must equal the component `<name>` in `desktop/wayexpand-ibus.xml`:
/// ibus-daemon launches the component's `exec`, then waits for this exact
/// name to gain an owner before it sends `CreateEngine` to the factory. Any
/// other name leaves engine selection hanging until IBus times out.
pub(crate) const BUS_NAME: &str = "org.freedesktop.IBus.WayExpand";
const FACTORY_PATH: &str = "/org/freedesktop/IBus/Factory";
const ENGINE_PATH: &str = "/org/freedesktop/IBus/Engine/WayExpand";
/// Input contexts are normally single digits per application. This generous
/// ceiling bounds broken or hostile clients without constraining desktops.
pub(crate) const MAX_IBUS_ENGINE_INSTANCES: usize = 256;

#[derive(Debug, thiserror::Error)]
pub enum IbusServiceError {
    /// Shown through [`wayexpand_core::ConfigError::safe_summary`], and
    /// deliberately not exposed as the error source: the full error can
    /// quote the configuration (a TOML parse error carries the whole file).
    #[error("could not load WayExpand configuration: {}", .0.safe_summary())]
    Config(wayexpand_core::ConfigError),
    #[error("D-Bus service failed: {0}")]
    Dbus(#[from] zbus::Error),
    #[error("could not start configuration watcher: {0}")]
    Thread(String),
    #[error("organization policy is invalid: {0}")]
    Policy(String),
    #[error("could not load snippet layers: {0}")]
    Fleet(String),
    /// The bus reached is served by another process than the ibus-daemon
    /// that launched this engine (WX-1230F-09).
    #[error("the IBus bus this engine reached (process {peer}) is not the ibus-daemon that launched it (process {launcher}); another ibus-daemon is running in this session. Run `wayexpand ibus restart`, or end the extra ibus-daemon")]
    WrongIbusDaemon { peer: u32, launcher: u32 },
}

impl From<wayexpand_core::ConfigError> for IbusServiceError {
    fn from(error: wayexpand_core::ConfigError) -> Self {
        Self::Config(error)
    }
}

/// Feed only authenticated GNOME Shell focus updates to IBus engines. A
/// tracker error clears the snapshot before reconnecting, so consumers
/// immediately lose app identity instead of retaining stale focus metadata.
fn spawn_session_focus_tracker(
    focus: Arc<Mutex<Option<WindowContext>>>,
) -> Result<(), IbusServiceError> {
    std::thread::Builder::new()
        .name("wayexpand-ibus-window-focus".into())
        .spawn(move || loop {
            match connect_session_window_tracker() {
                Ok(mut tracker) => loop {
                    match tracker.next_window_timeout(Duration::from_millis(250)) {
                        Ok(Some(window)) => {
                            if let Ok(mut current) = focus.lock() {
                                *current = window;
                            }
                        }
                        Ok(None) => {}
                        Err(error) => {
                            warn!(%error, "compositor focus tracking unavailable to IBus; app-scoped routing fails closed");
                            if let Ok(mut current) = focus.lock() {
                                *current = None;
                            }
                            break;
                        }
                    }
                },
                Err(error) => {
                    warn!(%error, "compositor focus tracking unavailable to IBus; app-scoped routing fails closed");
                    if let Ok(mut current) = focus.lock() {
                        *current = None;
                    }
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        })
        .map_err(|error| IbusServiceError::Thread(error.to_string()))?;
    Ok(())
}

/// How often the engine looks at the pause state. `wayexpand pause` waits
/// for the engine to publish the operation it applied, so this bounds how
/// long a pause takes to be acknowledged, not whether one is missed.
const EXPANSION_PAUSE_POLL: Duration = Duration::from_millis(100);

/// How long one look waits for outputs admitted before a pause change to
/// finish before trying again at the next look.
const EXPANSION_PAUSE_DRAIN: Duration = Duration::from_millis(50);

/// Keep every context's user pause current from the shared state the daemon
/// writes (WX-1229D-01), and publish each operation once it is in effect
/// (WX-1230-03/04): the pause changes first, then every output admitted
/// before the change finishes, and only then is the operation published.
/// So once `wayexpand pause` sees its operation acknowledged, no key or
/// completion can begin a new expansion. Called before the engine connects
/// to IBus, so no context is served before the recorded state applies.
fn spawn_expansion_pause_watcher(
    pause: Arc<super::profiles::UserPause>,
    telemetry: Arc<IbusTelemetry>,
) -> Result<(), IbusServiceError> {
    spawn_expansion_pause_watcher_at(wayexpand_core::expansion_pause_path(), pause, telemetry)
}

fn spawn_expansion_pause_watcher_at(
    path: Option<std::path::PathBuf>,
    pause: Arc<super::profiles::UserPause>,
    telemetry: Arc<IbusTelemetry>,
) -> Result<(), IbusServiceError> {
    if path.is_none() {
        // Neither WAYEXPAND_SOCKET nor XDG_RUNTIME_DIR: no pause state to
        // follow, so `wayexpand pause` could never reach this engine, and
        // no scan could tell which route it serves. It stays paused rather
        // than expand uncontrolled (WX-1231G-07).
        tracing::error!("neither WAYEXPAND_SOCKET nor XDG_RUNTIME_DIR is set, so this engine cannot follow `wayexpand pause`; it stays paused. Start ibus-daemon from the desktop session (which sets XDG_RUNTIME_DIR) to expand");
        pause.set(true);
        telemetry.set_expansion_paused(true, None);
        return Ok(());
    }
    let read = move || {
        path.as_deref().map_or(
            wayexpand_core::ExpansionPauseReading::Absent,
            wayexpand_core::read_expansion_pause_at,
        )
    };
    let mut applied = read();
    pause.set(applied.paused());
    telemetry.set_expansion_paused(applied.paused(), applied.token());
    let mut published = applied.clone();
    std::thread::Builder::new()
        .name("wayexpand-ibus-pause".into())
        .spawn(move || loop {
            std::thread::sleep(EXPANSION_PAUSE_POLL);
            let current = read();
            if current != applied {
                // Every new operation is a change, even one that repeats the
                // level (a resume and a pause between two looks).
                pause.change(current.paused());
                applied = current;
            }
            if published != applied && pause.drain(EXPANSION_PAUSE_DRAIN) {
                telemetry.set_expansion_paused(applied.paused(), applied.token());
                published = applied.clone();
            }
        })
        .map_err(|error| IbusServiceError::Thread(error.to_string()))?;
    Ok(())
}

/// Keep IBus's app-scoped handoff tied to a live evdev companion. The daemon
/// status request is bounded by DaemonClient's absolute I/O deadline. Any
/// missing, stale, paused, disconnected, unhealthy, or out-of-scope status
/// leaves the IBus engine as the sole owner.
fn spawn_evdev_fallback_health(
    ready: Arc<super::EvdevFallbackReadiness>,
    config_generation: Arc<AtomicU64>,
    validated_config: Arc<Mutex<Arc<ValidatedConfig>>>,
    config_path: std::path::PathBuf,
) -> Result<(), IbusServiceError> {
    std::thread::Builder::new()
        .name("wayexpand-ibus-evdev-health".into())
        .spawn(move || {
            let mut fingerprint_generation = None;
            let mut expected_fingerprint = None;
            loop {
                let generation_before = config_generation.load(Ordering::Acquire);
                if fingerprint_generation != Some(generation_before)
                    || expected_fingerprint.is_none()
                {
                    let fingerprint = validated_config.lock().ok().and_then(|config| {
                        wayexpand_core::config_fingerprint(config.config()).ok()
                    });
                    if fingerprint.is_some() {
                        expected_fingerprint = fingerprint;
                        fingerprint_generation = Some(generation_before);
                    } else {
                        // Initialization and storage errors may be transient.
                        // Leave this generation uncached so the next health
                        // cycle retries rather than disabling fallback until
                        // the user edits the configuration.
                        expected_fingerprint = None;
                        fingerprint_generation = None;
                    }
                }
                let healthy = expected_fingerprint.as_deref().is_some_and(|fingerprint| {
                    wayexpand_core::DaemonClient::from_environment()
                        .and_then(|client| client.status())
                        .is_ok_and(|status| {
                            evdev_fallback_status_is_healthy(&status, &config_path, fingerprint)
                        })
                });
                let generation_after = config_generation.load(Ordering::Acquire);
                ready.update(
                    healthy && generation_before == generation_after,
                    generation_after,
                );
                std::thread::sleep(Duration::from_millis(500));
            }
        })
        .map_err(|error| IbusServiceError::Thread(error.to_string()))?;
    Ok(())
}

fn evdev_fallback_status_is_healthy(
    status: &str,
    expected_config_path: &std::path::Path,
    expected_config_fingerprint: &str,
) -> bool {
    let field = |name: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
    };
    field("source") == Some("evdev")
        && field("status_schema").and_then(|value| value.parse::<u32>().ok())
            == Some(wayexpand_core::CONTROL_STATUS_SCHEMA)
        && field("daemon_commit") == Some(env!("WAYEXPAND_COMMIT"))
        && field("daemon_version") == Some(env!("WAYEXPAND_BUILD_VERSION"))
        && field("daemon_instance_id").is_some_and(|value| !value.is_empty())
        && field("state") == Some("connected")
        && field("paused") == Some("false")
        && field("config_active_path") == Some(expected_config_path.to_string_lossy().as_ref())
        && field("config_state") == Some("ok")
        && field("config_fingerprint") == Some(expected_config_fingerprint)
        && field("config_generation")
            .is_some_and(|value| value.parse::<u64>().is_ok_and(|generation| generation > 0))
        && field("matching_available") == Some("true")
        && field("output_connection_state") == Some("connected")
        && field("raw_capture_fallback_enabled") == Some("true")
        && field("raw_capture_app_count")
            .is_some_and(|value| value.parse::<usize>().is_ok_and(|count| count > 0))
}

/// Connect the focused-window bridge of this session's compositor, resolved
/// exactly as the daemon resolves it. When the evidence does not identify
/// the session (conflicting endpoints in a nested session, or a compositor
/// that does not own this display), no bridge is selected.
fn connect_session_window_tracker() -> Result<Box<dyn WindowTracker>, String> {
    match Compositor::resolve() {
        SessionResolution::Resolved(compositor) => WindowTrackerKind::for_compositor(compositor)
            .ok_or_else(|| format!("{} has no window tracker", compositor.name()))?
            .connect(),
        SessionResolution::MissingMetadata => {
            Err("nothing identifies this session's compositor yet".into())
        }
        SessionResolution::ConflictingEndpoints => {
            Err("endpoints of more than one compositor reached this session".into())
        }
        SessionResolution::Unverified => {
            Err("this session's compositor could not be confirmed".into())
        }
    }
}

/// IBus factory state. Each CreateEngine call gets its own adapter and object
/// path; IBus may create multiple engines for separate input contexts. Engine
/// objects are removed from this map by their Destroy method.
struct Factory {
    connection: Arc<Mutex<Option<Connection>>>,
    validated_config: Arc<Mutex<Arc<ValidatedConfig>>>,
    config_generation: Arc<AtomicU64>,
    evdev_fallback_ready: Arc<super::EvdevFallbackReadiness>,
    policy: Arc<OrganizationPolicy>,
    instances: Arc<Mutex<HashMap<OwnedObjectPath, EngineInstance>>>,
    next_id: AtomicU64,
    /// Wakes the completion pump with the path of an engine whose
    /// asynchronous command finished.
    completions: mpsc::Sender<OwnedObjectPath>,
    /// Content-free activity shared by every engine of this process.
    telemetry: Option<Arc<IbusTelemetry>>,
    gnome_focus: Arc<Mutex<Option<WindowContext>>>,
    profiles: ProfileRouting,
}

type Instances = Arc<Mutex<HashMap<OwnedObjectPath, EngineInstance>>>;

struct EngineInstance {
    adapter: Arc<Mutex<IbusEngineAdapter>>,
    config_generation: AtomicU64,
    /// D-Bus unique name that created this context. `None` is possible only
    /// for peer-to-peer test transports without D-Bus daemon ownership.
    owner: Option<String>,
    /// The factory's profile routing, so an asynchronous completion is
    /// emitted only under the latest published profile generation.
    profiles: ProfileRouting,
    /// The authenticated focus snapshot, revalidated before a completion
    /// is routed exactly as before a key.
    gnome_focus: Arc<Mutex<Option<WindowContext>>>,
}

#[interface(name = "org.freedesktop.IBus.Factory")]
impl Factory {
    /// Async so the object is registered through the async object server.
    /// Packaged builds share zbus with crates that enable its tokio backend,
    /// where a blocking zbus call from inside a handler panics ("cannot start
    /// a runtime from within a runtime") and the engine is never created.
    async fn create_engine(
        &self,
        name: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        self.create_engine_with_owner(
            name,
            header.sender().map(|sender| sender.as_str().to_owned()),
        )
        .await
    }
}

impl Factory {
    async fn create_engine_with_owner(
        &self,
        name: &str,
        owner: Option<String>,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        if name != "wayexpand" && name != "WayExpand" {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "unsupported WayExpand engine name: {name}"
            )));
        }
        if self
            .instances
            .lock()
            .map_err(|_| zbus::fdo::Error::Failed("IBus instance lock poisoned".into()))?
            .len()
            >= MAX_IBUS_ENGINE_INSTANCES
        {
            if let Some(telemetry) = &self.telemetry {
                telemetry.context_admission_rejected();
            }
            return Err(zbus::fdo::Error::Failed(
                "WayExpand IBus context limit reached; retry after an existing context is released"
                    .into(),
            ));
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let path = engine_path(id);
        let (validated, generation) = {
            let current = self
                .validated_config
                .lock()
                .map_err(|_| zbus::fdo::Error::Failed("IBus config lock poisoned".into()))?;
            (
                Arc::clone(&current),
                self.config_generation.load(Ordering::Acquire),
            )
        };
        let mut adapter =
            IbusEngineAdapter::with_validated_config(validated, (*self.policy).clone());
        adapter.set_evdev_fallback_readiness(Arc::clone(&self.evdev_fallback_ready));
        let completions = self.completions.clone();
        let completed_path = path.clone();
        adapter.set_completion_notifier(Some(Arc::new(move || {
            let _ = completions.send(completed_path.clone());
        })));
        if let Some(telemetry) = &self.telemetry {
            adapter.set_telemetry(Arc::clone(telemetry));
        }
        let adapter = Arc::new(Mutex::new(adapter));
        let engine = EngineObject {
            adapter: Arc::clone(&adapter),
            connection: Arc::clone(&self.connection),
            path: path.clone(),
            instances: Arc::clone(&self.instances),
            telemetry: self.telemetry.clone(),
            gnome_focus: Arc::clone(&self.gnome_focus),
            profiles: self.profiles.clone(),
        };
        let connection = self
            .connection
            .lock()
            .map_err(|_| zbus::fdo::Error::Failed("IBus connection lock poisoned".into()))?
            .clone()
            .ok_or_else(|| zbus::fdo::Error::Failed("IBus connection unavailable".into()))?;
        {
            // Lock order is config snapshot, then instances, then adapter.
            // Reload uses the same order. Re-read after adapter construction
            // so a context racing a reload is brought to the current
            // generation before it becomes visible to IBus.
            let current = self
                .validated_config
                .lock()
                .map_err(|_| zbus::fdo::Error::Failed("IBus config lock poisoned".into()))?;
            let mut instances = self
                .instances
                .lock()
                .map_err(|_| zbus::fdo::Error::Failed("IBus instance lock poisoned".into()))?;
            if instances.len() >= MAX_IBUS_ENGINE_INSTANCES {
                if let Some(telemetry) = &self.telemetry {
                    telemetry.context_admission_rejected();
                }
                return Err(zbus::fdo::Error::Failed(
                    "WayExpand IBus context limit reached; retry after an existing context is released"
                        .into(),
                ));
            }
            let current_generation = self.config_generation.load(Ordering::Acquire);
            if current_generation != generation {
                let mut adapter = adapter
                    .lock()
                    .map_err(|_| zbus::fdo::Error::Failed("IBus engine lock poisoned".into()))?;
                adapter.replace_validated_config(Arc::clone(&current));
            }
            instances.insert(
                path.clone(),
                EngineInstance {
                    adapter: Arc::clone(&adapter),
                    config_generation: AtomicU64::new(current_generation),
                    owner,
                    profiles: self.profiles.clone(),
                    gnome_focus: Arc::clone(&self.gnome_focus),
                },
            );
        }
        let properties = OrderedEngineProperties {
            adapter: Arc::clone(&engine.adapter),
        };
        let object_server = connection.inner().object_server();
        let registered = async {
            object_server.at(path.as_str(), engine).await?;
            // See `OrderedEngineProperties`: replace the built-in handler,
            // which runs each Set in a separately spawned task, before IBus
            // learns this path and can set a content type on it.
            object_server
                .remove::<zbus::fdo::Properties, _>(path.as_str())
                .await?;
            object_server.at(path.as_str(), properties).await?;
            Ok::<(), zbus::Error>(())
        }
        .await;
        if let Err(error) = registered {
            let _ = object_server.remove::<EngineObject, _>(path.as_str()).await;
            let removed = self
                .instances
                .lock()
                .map_err(|_| zbus::fdo::Error::Failed("IBus instance lock poisoned".into()))?
                .remove(&path)
                .is_some();
            if removed {
                if let Some(telemetry) = &self.telemetry {
                    refresh_context_diagnostics(self.instances.as_ref(), telemetry);
                }
            }
            return Err(zbus::fdo::Error::ZBus(error));
        }
        if let Some(telemetry) = &self.telemetry {
            refresh_context_diagnostics(self.instances.as_ref(), telemetry);
        }
        Ok(path)
    }
}

fn config_generation_mismatch_count(
    instances: &HashMap<OwnedObjectPath, EngineInstance>,
    generation: u64,
) -> usize {
    instances
        .values()
        .filter(|instance| instance.config_generation.load(Ordering::Acquire) != generation)
        .count()
}

fn refresh_context_diagnostics(
    instances: &Mutex<HashMap<OwnedObjectPath, EngineInstance>>,
    telemetry: &IbusTelemetry,
) {
    let status = telemetry.snapshot();
    let generation = status.config_generation_requested;
    match instances.lock() {
        Ok(instances) => telemetry.set_context_diagnostics(
            generation,
            instances.len(),
            config_generation_mismatch_count(&instances, generation),
        ),
        Err(_) => {
            // A poisoned registry means the service can no longer establish
            // that every live context uses the published generation. Keep
            // the last successful generation, but make readiness fail
            // visibly instead of leaving stale diagnostics that look healthy.
            telemetry.config_generation_failed(
                generation,
                "WX-IBUS-RELOAD-001",
                status.engines as usize,
            );
            warn!(
                problem_id = "WX-IBUS-RELOAD-001",
                config_generation = generation,
                "IBus engine-instance registry lock poisoned while refreshing generation diagnostics"
            );
        }
    }
    if let Ok(instances) = instances.lock() {
        let owners = instances
            .values()
            .filter_map(|instance| instance.owner.as_deref())
            .collect::<HashSet<_>>()
            .len();
        telemetry.set_context_lifecycle(owners, MAX_IBUS_ENGINE_INSTANCES);
    }
}

/// Install a validated generation as one handoff. The caller already holds
/// the factory snapshot mutex. The instance map blocks context creation and
/// destruction while all adapter locks are first acquired. If any lock is
/// poisoned, no adapter or factory snapshot is changed.
fn publish_config_generation(
    current: &mut Arc<ValidatedConfig>,
    current_generation: &AtomicU64,
    instances: &Instances,
    validated: Arc<ValidatedConfig>,
    generation: u64,
) -> Result<(), (&'static str, usize, String)> {
    let instances = instances.lock().map_err(|_| {
        (
            "WX-IBUS-RELOAD-001",
            0,
            "IBus engine-instance registry lock is poisoned".to_owned(),
        )
    })?;
    let mut adapters = Vec::with_capacity(instances.len());
    for instance in instances.values() {
        match instance.adapter.lock() {
            Ok(adapter) => adapters.push(adapter),
            Err(_) => {
                let mismatches = instances
                    .values()
                    .filter(|instance| {
                        instance.config_generation.load(Ordering::Acquire) != generation
                    })
                    .count();
                return Err((
                    "WX-IBUS-RELOAD-001",
                    mismatches,
                    "an IBus engine-context lock is poisoned".to_owned(),
                ));
            }
        }
    }

    for (instance, adapter) in instances.values().zip(adapters.iter_mut()) {
        // A context serving an application profile keeps its profile's
        // library; the profile loader keeps that current.
        if adapter.active_profile().is_none() {
            adapter.replace_validated_config(Arc::clone(&validated));
        }
        instance
            .config_generation
            .store(generation, Ordering::Release);
    }
    *current = validated;
    current_generation.store(generation, Ordering::Release);
    Ok(())
}

fn validate_config_for_policy(
    config: &Config,
    policy: &OrganizationPolicy,
) -> Result<Arc<ValidatedConfig>, wayexpand_core::ConfigError> {
    let mut effective = config.clone();
    effective.apply_administrator_policy(policy)?;
    Ok(Arc::new(effective.validate_snapshot()?))
}

const FLEET_CONSISTENCY_ATTEMPTS: usize = 3;

/// The configuration the engine serves, the fleet-source signature it was
/// built from (zero without layers), and a content-free error summary.
pub(crate) type EffectiveConfig = Result<(Arc<ValidatedConfig>, u64), String>;

/// Build the served configuration: the primary file, with the standard snippet
/// layers merged on top when `fleet` is set, then administrator policy. A
/// layer that changes during the merge is retried rather than served as a
/// mixed snapshot.
///
/// `installation` is given for an application profile: the primary
/// library's installation settings replace the profile's own, after the
/// layers are merged and before validation (WX-1229C-05).
pub(crate) fn build_effective_config(
    snapshot: &ConfigSnapshot,
    fleet: bool,
    policy: &OrganizationPolicy,
    installation: Option<&wayexpand_core::InstallationSettings>,
) -> EffectiveConfig {
    if !fleet {
        let validated = match installation {
            Some(installation) => {
                let mut config = (*snapshot.config).clone();
                installation.apply_to(&mut config.settings);
                validate_config_for_policy(&config, policy)
            }
            None => validate_config_for_policy(&snapshot.config, policy),
        };
        return validated
            .map(|validated| (validated, 0))
            .map_err(|error| error.safe_summary());
    }
    for _ in 0..FLEET_CONSISTENCY_ATTEMPTS {
        let before = FleetConfig::standard_source_signature_for_policy(policy);
        let base = (*snapshot.config).clone();
        let merged = match snapshot.source.as_deref() {
            Some(source) => FleetConfig::load_standard_with_base_source_and_policy(
                base,
                source,
                policy,
                LibraryLoadMode::Activate,
            ),
            None => FleetConfig::load_standard_with_base_and_policy(
                base,
                policy,
                LibraryLoadMode::Activate,
            ),
        }
        .map_err(|error| error.safe_summary())?;
        let after = FleetConfig::standard_source_signature_for_policy(policy);
        if before != after {
            continue;
        }
        let mut merged = merged;
        if let Some(installation) = installation {
            installation.apply_to(&mut merged.config.settings);
        }
        for violation in &merged.policy_violations {
            warn!(
                audit_prefix = %policy.audit_prefix,
                violation = %violation,
                "IBus snippet layer excluded by organization policy"
            );
        }
        return validate_config_for_policy(&merged.config, policy)
            .map(|validated| (validated, after))
            .map_err(|error| error.safe_summary());
    }
    Err("snippet layers kept changing while being loaded".into())
}

fn engine_path(id: u64) -> OwnedObjectPath {
    OwnedObjectPath::try_from(format!("{ENGINE_PATH}/{id}"))
        .expect("generated IBus engine path must be valid")
}

struct EngineObject {
    adapter: Arc<Mutex<IbusEngineAdapter>>,
    connection: Arc<Mutex<Option<Connection>>>,
    path: OwnedObjectPath,
    instances: Arc<Mutex<HashMap<OwnedObjectPath, EngineInstance>>>,
    telemetry: Option<Arc<IbusTelemetry>>,
    gnome_focus: Arc<Mutex<Option<WindowContext>>>,
    profiles: ProfileRouting,
}

impl EngineObject {
    fn connection(&self) -> zbus::fdo::Result<zbus::Connection> {
        Ok(self
            .connection
            .lock()
            .map_err(|_| zbus::fdo::Error::Failed("IBus connection lock poisoned".into()))?
            .clone()
            .ok_or_else(|| zbus::fdo::Error::Failed("IBus connection unavailable".into()))?
            .into_inner())
    }

    async fn emit_actions(&self, actions: &[IbusAction]) -> zbus::fdo::Result<()> {
        if actions.is_empty() {
            return Ok(());
        }
        let connection = self.connection()?;
        for action in actions {
            let result = match action {
                IbusAction::DeleteSurroundingText { nchars } => {
                    connection
                        .emit_signal(
                            None::<&str>,
                            self.path.as_str(),
                            "org.freedesktop.IBus.Engine",
                            "DeleteSurroundingText",
                            &(-(*nchars as i32), *nchars),
                        )
                        .await
                }
                IbusAction::CommitText(text) => {
                    connection
                        .emit_signal(
                            None::<&str>,
                            self.path.as_str(),
                            "org.freedesktop.IBus.Engine",
                            "CommitText",
                            &(Value::from(ibus_text_value(text.as_str())),),
                        )
                        .await
                }
                IbusAction::UpdatePreedit(text) => {
                    connection
                        .emit_signal(
                            None::<&str>,
                            self.path.as_str(),
                            "org.freedesktop.IBus.Engine",
                            "UpdatePreeditText",
                            &preedit_signal_body(text.as_str()),
                        )
                        .await
                }
            };
            result.map_err(zbus::fdo::Error::ZBus)?;
        }
        Ok(())
    }

    /// Ask the client to start reporting surrounding text. IBus clients only
    /// send `SetSurroundingText` after an engine has requested it, and
    /// replacements are refused without it.
    async fn require_surrounding_text(&self) {
        if let Ok(connection) = self.connection() {
            let _ = connection
                .emit_signal(
                    None::<&str>,
                    self.path.as_str(),
                    "org.freedesktop.IBus.Engine",
                    "RequireSurroundingText",
                    &(),
                )
                .await;
        }
    }
}

/// `IBUS_ENGINE_PREEDIT_COMMIT`: a client that resets or loses focus
/// commits the preedit instead of discarding it.
const IBUS_ENGINE_PREEDIT_COMMIT: u32 = 1;

/// `UpdatePreeditText(v text, u cursor_pos, b visible, u mode)`. The cursor
/// sits after the held text; empty text hides the preedit.
fn preedit_signal_body(text: &str) -> (Value<'static>, u32, bool, u32) {
    let cursor = u32::try_from(text.chars().count()).unwrap_or(u32::MAX);
    (
        Value::from(ibus_text_value(text)),
        cursor,
        !text.is_empty(),
        IBUS_ENGINE_PREEDIT_COMMIT,
    )
}

/// Emit replacement actions as IBus engine signals from a plain thread (the
/// completion pump). D-Bus handlers use [`EngineObject::emit_actions`].
fn emit_actions(
    connection: &Connection,
    path: &OwnedObjectPath,
    actions: &[IbusAction],
) -> zbus::fdo::Result<()> {
    for action in actions {
        let result = match action {
            IbusAction::DeleteSurroundingText { nchars } => connection.emit_signal(
                None::<&str>,
                path.as_str(),
                "org.freedesktop.IBus.Engine",
                "DeleteSurroundingText",
                &(-(*nchars as i32), *nchars),
            ),
            IbusAction::CommitText(text) => connection.emit_signal(
                None::<&str>,
                path.as_str(),
                "org.freedesktop.IBus.Engine",
                "CommitText",
                &(Value::from(ibus_text_value(text.as_str())),),
            ),
            IbusAction::UpdatePreedit(text) => connection.emit_signal(
                None::<&str>,
                path.as_str(),
                "org.freedesktop.IBus.Engine",
                "UpdatePreeditText",
                &preedit_signal_body(text.as_str()),
            ),
        };
        result.map_err(zbus::fdo::Error::ZBus)?;
    }
    Ok(())
}

/// Deliver asynchronous command results. Expansion workers wake this loop
/// with the owning engine's path; it blocks on the channel rather than
/// polling. Each result is validated and emitted under the engine's adapter
/// lock, and recorded as applied only after its signals were emitted; that is
/// not a client-document receipt. `ProcessKeyEvent` emits its own signals
/// after releasing that lock, so a completion for an engine whose key output
/// is still in flight is deferred and retried until it has finished.
/// How often the IBus configuration thread tries again to start a watcher
/// that could not be started.
const WATCHER_RETRY_INTERVAL: Duration = Duration::from_secs(30);

/// Start a watcher on the configuration file's directory. Its events set
/// `dirty` and leave one wake token in `wake`. `None` means the engine
/// polls instead.
fn start_config_watcher(
    path: &std::path::Path,
    dirty: &Arc<AtomicBool>,
    wake: &mpsc::SyncSender<()>,
) -> Option<notify::RecommendedWatcher> {
    let callback_dirty = Arc::clone(dirty);
    let callback_wake = wake.clone();
    let mut watcher = match notify::recommended_watcher(move |_event| {
        callback_dirty.store(true, Ordering::Release);
        let _ = callback_wake.try_send(());
    }) {
        Ok(watcher) => watcher,
        Err(error) => {
            warn!(error = %error, "IBus configuration watch unavailable; using fallback polling");
            return None;
        }
    };
    let watch_path = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    if let Err(error) = watcher.watch(watch_path, RecursiveMode::NonRecursive) {
        warn!(
            error = %error,
            path = %watch_path.display(),
            "IBus configuration watch unavailable; using fallback polling"
        );
        return None;
    }
    Some(watcher)
}

/// When to try again to start a configuration watcher that is missing.
struct WatcherRecovery {
    retry_at: Option<Instant>,
}

impl WatcherRecovery {
    fn new(started: bool, now: Instant) -> Self {
        Self {
            retry_at: (!started).then(|| now + WATCHER_RETRY_INTERVAL),
        }
    }

    /// With no watcher and a retry due, call `start` once. Returns whether
    /// that installed a watcher; a failure schedules the next attempt.
    fn retry<W>(
        &mut self,
        watcher: &mut Option<W>,
        now: Instant,
        start: impl FnOnce() -> Option<W>,
    ) -> bool {
        if watcher.is_some() || self.retry_at.is_some_and(|retry_at| now < retry_at) {
            return false;
        }
        *watcher = start();
        if watcher.is_some() {
            self.retry_at = None;
            true
        } else {
            self.retry_at = Some(now + WATCHER_RETRY_INTERVAL);
            false
        }
    }
}

/// How the configuration thread learns of edits: a filesystem watcher on
/// the configuration directory (and, with fleet layers, on each layer
/// directory), or fallback polling while none could be started.
struct ConfigWatch {
    path: PathBuf,
    layer_directories: Option<fn() -> Vec<PathBuf>>,
    // Filesystem notifications are hints to rescan, not work items. Keep
    // one wake token and coalesce all changes behind the flag.
    dirty: Arc<AtomicBool>,
    wake: mpsc::SyncSender<()>,
    woken: mpsc::Receiver<()>,
    watcher: Option<notify::RecommendedWatcher>,
    recovery: WatcherRecovery,
    layers: LayerWatches,
    /// The directory of the file a symlinked configuration resolves to,
    /// when that is not the link's own directory: edits to the real file
    /// produce events only there.
    target: LayerWatches,
}

impl ConfigWatch {
    fn start(path: PathBuf, layer_directories: Option<fn() -> Vec<PathBuf>>, now: Instant) -> Self {
        let dirty = Arc::new(AtomicBool::new(false));
        let (wake, woken) = mpsc::sync_channel(1);
        let watcher = start_config_watcher(&path, &dirty, &wake);
        Self {
            recovery: WatcherRecovery::new(watcher.is_some(), now),
            path,
            layer_directories,
            dirty,
            wake,
            woken,
            watcher,
            layers: LayerWatches::default(),
            target: LayerWatches::default(),
        }
    }

    fn state(&self) -> ConfigWatcherState {
        match &self.watcher {
            None => ConfigWatcherState::Polling,
            Some(_) if !self.layers.complete() || !self.target.complete() => {
                ConfigWatcherState::Partial
            }
            Some(_) => ConfigWatcherState::Active,
        }
    }

    /// Try to attach the watches that are missing.
    ///
    /// A watcher that could not start (for example with the inotify
    /// instance limit exhausted) is tried again, so the engine does not poll
    /// until it is restarted. Only this configuration thread is involved:
    /// input contexts and an expansion in progress are not touched. An edit
    /// saved after the last check but before a watch attached produced no
    /// event, so an attachment is followed by an immediate check rather
    /// than a 30 s wait: when this returns true, skip [`Self::block`].
    fn attach(&mut self, now: impl Fn() -> Instant) -> bool {
        let mut attached = false;
        let (path, dirty, wake) = (&self.path, &self.dirty, &self.wake);
        if self.recovery.retry(&mut self.watcher, now(), || {
            start_config_watcher(path, dirty, wake)
        }) {
            info!("IBus configuration watcher started; fallback polling stopped");
            self.layers = LayerWatches::default();
            self.target = LayerWatches::default();
            attached = true;
        }
        if let (Some(watcher), Some(directories)) = (self.watcher.as_mut(), self.layer_directories)
        {
            attached |= self
                .layers
                .update(watcher, directories(), RecursiveMode::Recursive, now());
        }
        if let Some(watcher) = self.watcher.as_mut() {
            attached |= self.target.update(
                watcher,
                symlink_target_directory(&self.path),
                RecursiveMode::NonRecursive,
                now(),
            );
        }
        if attached {
            self.dirty.store(false, Ordering::Release);
            while self.woken.try_recv().is_ok() {}
        }
        attached
    }

    /// Return when the configuration should be checked again: after a
    /// watch event (debounced), after 30 s with a watcher, or after 250 ms
    /// without one.
    fn block(&mut self) {
        if self.watcher.is_none() {
            std::thread::sleep(Duration::from_millis(250));
            return;
        }
        if self.woken.recv_timeout(Duration::from_secs(30)).is_ok() {
            // Debounce bursts, with a ceiling so a continuously active
            // directory cannot postpone a reload forever.
            let maximum = Instant::now() + Duration::from_millis(500);
            self.dirty.swap(false, Ordering::AcqRel);
            loop {
                let now = Instant::now();
                if now >= maximum {
                    break;
                }
                let quiet_until = (now + Duration::from_millis(100)).min(maximum);
                match self
                    .woken
                    .recv_timeout(quiet_until.saturating_duration_since(now))
                {
                    Ok(()) => {
                        self.dirty.swap(false, Ordering::AcqRel);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => break,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
    }
}

fn run_completion_pump(
    wakeups: mpsc::Receiver<OwnedObjectPath>,
    instances: Instances,
    connection: Arc<Mutex<Option<Connection>>>,
) {
    let mut next_cache_maintenance = Instant::now() + Duration::from_millis(250);
    let mut deferred: Vec<OwnedObjectPath> = Vec::new();
    let mut deferred_since: HashMap<OwnedObjectPath, Instant> = HashMap::new();
    loop {
        let mut wait = next_cache_maintenance.saturating_duration_since(Instant::now());
        if !deferred.is_empty() {
            wait = wait.min(DEFERRED_COMPLETION_RETRY);
        }
        let path = match wakeups.recv_timeout(wait) {
            Ok(path) => Some(path),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        let mut retry = std::mem::take(&mut deferred);
        if let Some(path) = path {
            if !retry.contains(&path) {
                retry.push(path);
            }
        }
        for path in retry {
            let form_wait_expired = deferred_since
                .get(&path)
                .is_some_and(|started| started.elapsed() >= FORM_SURROUNDING_WAIT);
            match dispatch_completion_after_form_wait(
                &path,
                &instances,
                &connection,
                !form_wait_expired,
            ) {
                CompletionDispatch::AwaitingFormContext => {
                    deferred_since
                        .entry(path.clone())
                        .or_insert_with(Instant::now);
                    deferred.push(path);
                }
                // A busy slot, a profile publication or a key's output in
                // flight never starts a form's wait (WX-1230E-06). Once it
                // has started, the wait is a bounded wall-clock total
                // (FORM_SURROUNDING_WAIT) that later busy periods also
                // count against (WX-1230F-10).
                CompletionDispatch::Deferred => deferred.push(path),
                // Parked: retried on the next wakeup for this path, never
                // polled while the user fills the form in.
                CompletionDispatch::AwaitingFormResult => {}
                CompletionDispatch::Done => {
                    deferred_since.remove(&path);
                }
            }
        }
        // Maintenance runs on its own cadence after any queued completion
        // has been handled. It only takes opportunistic locks, so cache
        // cleanup can never wait behind a busy input context.
        if Instant::now() >= next_cache_maintenance {
            expire_instance_command_caches(&instances);
            next_cache_maintenance = Instant::now() + Duration::from_millis(250);
        }
    }
}

/// Whether a completion was handled or must be retried after a key's
/// output finishes.
#[derive(Debug, PartialEq, Eq)]
enum CompletionDispatch {
    Done,
    Deferred,
    /// Deferred because a form result waits for its context to return
    /// with fresh surrounding text; only this starts the form wait.
    AwaitingFormContext,
    /// A form is still being filled in: park the path without polling.
    /// The form worker's completion notifier wakes it when the result
    /// arrives (as does any later completion on the path).
    AwaitingFormResult,
}

#[cfg(test)]
fn dispatch_completion(
    path: &OwnedObjectPath,
    instances: &Instances,
    connection: &Arc<Mutex<Option<Connection>>>,
) -> CompletionDispatch {
    dispatch_completion_after_form_wait(path, instances, connection, false)
}

fn dispatch_completion_after_form_wait(
    path: &OwnedObjectPath,
    instances: &Instances,
    connection: &Arc<Mutex<Option<Connection>>>,
    defer_form_without_surrounding: bool,
) -> CompletionDispatch {
    let instance = match instances.lock() {
        Ok(instances) => instances.get(path).map(|instance| {
            (
                Arc::clone(&instance.adapter),
                instance.profiles.clone(),
                Arc::clone(&instance.gnome_focus),
            )
        }),
        Err(_) => return CompletionDispatch::Done,
    };
    // A destroyed engine's late completion has nowhere to go.
    let Some((adapter_slot, profiles, gnome_focus)) = instance else {
        return CompletionDispatch::Done;
    };
    // WX-1229B-04: adopt the latest published profile generation before
    // emitting. A different library replaces the engine, which drops the
    // old library's pending results; a pause makes the engine refuse them.
    // `apply` takes the slots in the documented order (primary, libraries,
    // adapter) and releases them before the adapter is locked below.
    // Revalidate the application identity first, as before a key: a
    // tracker that disconnected while the command ran leaves the identity
    // unknown, which pauses an assigned context instead of routing it by a
    // stale application ID.
    let focus = gnome_focus.lock().ok().and_then(|focus| focus.clone());
    if !profiles.apply(&adapter_slot, |adapter| {
        adapter.update_gnome_focus(focus.as_ref())
    }) {
        return CompletionDispatch::Done;
    }
    let connection = connection.lock().ok().and_then(|slot| slot.clone());
    let Ok(mut adapter) = adapter_slot.lock() else {
        return CompletionDispatch::Done;
    };
    // A generation published after `apply` released its locks: apply it
    // first. `try_lock` never waits while the adapter is held, so this
    // cannot invert the lock order.
    if !profiles.adapter_is_current(&adapter) {
        return CompletionDispatch::Deferred;
    }
    // A form result may be ready at the same moment its window closes. Focus
    // has returned, but the application has not yet answered IBus'
    // RequireSurroundingText request. Keep the completion in the engine's
    // queue for a bounded retry window; once text arrives the ordinary
    // trigger check below remains authoritative. If text never arrives, the
    // timeout path drains and safely refuses the result.
    if defer_form_without_surrounding && adapter.form_waiting_for_surrounding_text() {
        // Only the form's own result starts its bounded wait; another
        // completion while the user is still filling the form in is parked
        // without using that time up (it is drained with the form's).
        return if adapter.form_result_ready() {
            CompletionDispatch::AwaitingFormContext
        } else {
            CompletionDispatch::AwaitingFormResult
        };
    }
    // The authorization point (WX-1230-04): a pause that changed after
    // `apply` makes the engine refuse these results here; one changed
    // later waits for this admission before it is acknowledged.
    let _admission = profiles.admit_output(&mut adapter);
    if adapter.key_output_in_flight() {
        // A key's delete/commit signals are still being emitted. Emitting
        // this result now could interleave the two edits; retry shortly.
        return CompletionDispatch::Deferred;
    }
    let Some(connection) = connection else {
        // Without a bus nothing can be emitted; drop the results so the
        // engine does not later apply them at a moved cursor.
        let _ = adapter.drain_completed_commands_with(|_| {
            Err(zbus::fdo::Error::Failed(
                "IBus connection unavailable".into(),
            ))
        });
        return CompletionDispatch::Done;
    };
    if let Err(error) =
        adapter.drain_completed_commands_with(|actions| emit_actions(&connection, path, actions))
    {
        warn!(error = %error, "IBus could not emit an asynchronous expansion; engine reset");
    }
    CompletionDispatch::Done
}

/// How often a key is routed again when a profile or primary-library
/// publication races its admission, before it is left unexpanded.
const MAX_KEY_ROUTINGS: u32 = 3;

/// How often a key's admission is tried again while a profile slot is
/// merely held by someone else for a moment, before it is left unexpanded.
const MAX_BUSY_ADMISSIONS: u32 = 1000;

/// Retry interval for completions deferred behind a key's output.
const DEFERRED_COMPLETION_RETRY: Duration = Duration::from_millis(5);
const FORM_SURROUNDING_WAIT: Duration = Duration::from_secs(2);

fn run_context_reaper(
    instances: Instances,
    connection: Arc<Mutex<Option<Connection>>>,
    telemetry: Arc<IbusTelemetry>,
) {
    loop {
        std::thread::sleep(Duration::from_secs(5));
        let active_connection = connection.lock().ok().and_then(|slot| slot.clone());
        let Some(active_connection) = active_connection else {
            continue;
        };
        let reaped = reap_disconnected_context_owners(&active_connection, &instances);
        if reaped > 0 {
            telemetry.stale_contexts_reaped(reaped);
            refresh_context_diagnostics(&instances, &telemetry);
        }
    }
}

/// Remove contexts whose D-Bus client has disconnected without sending IBus
/// Destroy. Unique names are never reused, so a negative NameHasOwner result
/// is safe to associate with these retained objects. Bus errors preserve the
/// contexts and are retried on the next sweep.
fn reap_disconnected_context_owners(connection: &Connection, instances: &Instances) -> usize {
    let owners = match instances.lock() {
        Ok(instances) => instances
            .values()
            .filter_map(|instance| instance.owner.clone())
            .collect::<HashSet<_>>(),
        Err(_) => return 0,
    };
    let mut disconnected = HashSet::new();
    for owner in owners {
        let still_owned = connection
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "NameHasOwner",
                &(owner.as_str(),),
            )
            .ok()
            .and_then(|reply| reply.body().deserialize::<bool>().ok());
        if still_owned == Some(false) {
            disconnected.insert(owner);
        }
    }
    if disconnected.is_empty() {
        return 0;
    }
    let removed = remove_disconnected_owner_instances(instances, &disconnected);
    if !removed.is_empty() {
        zbus::block_on(async {
            for path in &removed {
                let _ = connection
                    .inner()
                    .object_server()
                    .remove::<EngineObject, _>(path.as_str())
                    .await;
            }
        });
    }
    removed.len()
}

fn remove_disconnected_owner_instances(
    instances: &Instances,
    disconnected: &HashSet<String>,
) -> Vec<OwnedObjectPath> {
    let Ok(mut instances) = instances.lock() else {
        return Vec::new();
    };
    let stale_paths = instances
        .iter()
        .filter(|(_, instance)| {
            instance
                .owner
                .as_ref()
                .is_some_and(|owner| disconnected.contains(owner))
        })
        .map(|(path, _)| path.clone())
        .collect::<Vec<_>>();
    for path in &stale_paths {
        instances.remove(path);
    }
    stale_paths
}

fn expire_instance_command_caches(instances: &Instances) {
    let adapters = match instances.try_lock() {
        Ok(instances) => instances
            .values()
            .map(|instance| Arc::clone(&instance.adapter))
            .collect::<Vec<_>>(),
        Err(std::sync::TryLockError::WouldBlock | std::sync::TryLockError::Poisoned(_)) => return,
    };
    for adapter in adapters {
        if let Ok(mut adapter) = adapter.try_lock() {
            adapter.expire_cached_command_output();
        }
    }
}

/// Extract the string from a serialized IBusText variant.
fn ibus_text_string(value: &Value<'_>) -> Option<String> {
    match value {
        Value::Value(inner) => ibus_text_string(inner),
        Value::Structure(structure) => match structure.fields() {
            [Value::Str(name), _, Value::Str(text), ..] if name.as_str() == "IBusText" => {
                Some(text.to_string())
            }
            _ => None,
        },
        _ => None,
    }
}

/// `org.freedesktop.DBus.Properties` on an engine object, in place of zbus's
/// built-in handler. IBus sets the field's content type as the `ContentType`
/// property during FocusIn, before it forwards any key of the new field, but
/// only when the type changed. The built-in handler dispatches each `Set` in
/// a newly spawned task, so a key handled in order (see `EngineObject`) could
/// run first, with the previous field's type: moving from a text field to a
/// password field would leave capture on for that key. Like the engine
/// interface, this one is dispatched in arrival order, so the new type is
/// always applied before the next key. Only the write-only `ContentType` is
/// supported; nothing on the engine is readable.
struct OrderedEngineProperties {
    adapter: Arc<Mutex<IbusEngineAdapter>>,
}

#[interface(name = "org.freedesktop.DBus.Properties", spawn = false)]
impl OrderedEngineProperties {
    fn get(&self, interface_name: &str, property_name: &str) -> zbus::fdo::Result<OwnedValue> {
        Err(zbus::fdo::Error::UnknownProperty(format!(
            "{interface_name}.{property_name} is not readable"
        )))
    }

    fn get_all(&self, _interface_name: &str) -> HashMap<String, OwnedValue> {
        HashMap::new()
    }

    fn set(
        &self,
        interface_name: &str,
        property_name: &str,
        value: Value<'_>,
    ) -> zbus::fdo::Result<()> {
        if interface_name != "org.freedesktop.IBus.Engine" || property_name != "ContentType" {
            return Err(zbus::fdo::Error::UnknownProperty(format!(
                "{interface_name}.{property_name} is not writable"
            )));
        }
        let value = match value {
            Value::Value(inner) => *inner,
            value => value,
        };
        let (purpose, hints) = <(u32, u32)>::try_from(value).map_err(|_| {
            zbus::fdo::Error::InvalidArgs("ContentType must be (purpose, hints)".into())
        })?;
        if let Ok(mut adapter) = self.adapter.lock() {
            adapter.set_content_type(purpose, hints);
        }
        Ok(())
    }
}

/// `spawn = false` handles calls to engine objects one at a time, in arrival
/// order, so key events and the signals they emit cannot be reordered. The
/// adapter lock is never held across an `.await`.
#[interface(name = "org.freedesktop.IBus.Engine", spawn = false)]
impl EngineObject {
    async fn process_key_event(&self, keyval: u32, keycode: u32, state: u32) -> bool {
        // Revalidate focus and choose this context's application library
        // before the key reaches a matcher.
        let focus = self.gnome_focus.lock().ok().and_then(|focus| focus.clone());
        // The authorization point (WX-1230-04, WX-1230B-01): with the adapter
        // locked, the key is admitted, reads the pause in effect, and must
        // find the profile generation and primary library it was routed
        // with still current. A publication between routing and admission
        // routes the key again; after a few such races in a row the key is
        // left to the application unexpanded rather than matched against a
        // superseded library. The admission lasts until the output is
        // emitted, so a pause is acknowledged only after an edit it did not
        // stop has finished whole.
        let mut routings = 0;
        let mut busy = 0;
        let (result, admission) = loop {
            if !self.profiles.apply(&self.adapter, |adapter| {
                adapter.update_gnome_focus(focus.as_ref())
            }) {
                return false;
            }
            let Ok(mut adapter) = self.adapter.lock() else {
                return false;
            };
            let admission = self.profiles.admit_output(&mut adapter);
            match self.profiles.adapter_currency(&adapter) {
                crate::profiles::Currency::Current => {}
                crate::profiles::Currency::Stale => {
                    routings += 1;
                    if routings >= MAX_KEY_ROUTINGS {
                        return false;
                    }
                    continue;
                }
                // Another context holding a slot for a moment is no reload
                // race: try again without spending a routing, within bounds.
                crate::profiles::Currency::Busy => {
                    busy += 1;
                    if busy >= MAX_BUSY_ADMISSIONS {
                        return false;
                    }
                    drop(admission);
                    drop(adapter);
                    std::thread::yield_now();
                    continue;
                }
            }
            let result = adapter.process_key_event(keyval, keycode, state);
            if !result.actions.is_empty() {
                // The signals below are emitted after this lock is
                // released; completions must not interleave with them.
                adapter.begin_key_output();
            }
            break (result, admission);
        };
        let output_started = Instant::now();
        let emitted = self.emit_actions(&result.actions).await;
        let duration_us = output_started.elapsed().as_micros().min(u64::MAX as u128) as u64;
        if emitted.is_err() {
            // IBus emits delete and commit as separate signals. An error may
            // therefore leave a partial edit; retire this engine until a new
            // focus lifecycle instead of allowing more expansions in an
            // uncertain document state.
            if let Ok(mut adapter) = self.adapter.lock() {
                adapter.output_failed_after(Some(duration_us));
            }
            return false;
        }
        if let Ok(mut adapter) = self.adapter.lock() {
            adapter.output_succeeded_after(Some(duration_us));
        }
        drop(admission);
        result.handled
    }

    async fn focus_in(&self) {
        let focus = self.gnome_focus.lock().ok().and_then(|focus| focus.clone());
        let path = self.path.as_str();
        self.profiles.apply(&self.adapter, |adapter| {
            adapter.focus_in_for_context(Some(path));
            adapter.bind_gnome_focus(focus.as_ref());
        });
        self.require_surrounding_text().await;
    }
    fn focus_out(&self) {
        if let Ok(mut adapter) = self.adapter.lock() {
            adapter.focus_out();
        }
    }
    fn reset(&self) {
        if let Ok(mut adapter) = self.adapter.lock() {
            adapter.reset();
        }
    }
    async fn enable(&self) {
        if let Ok(mut adapter) = self.adapter.lock() {
            adapter.enable();
        }
        self.require_surrounding_text().await;
    }
    fn disable(&self) {
        if let Ok(mut adapter) = self.adapter.lock() {
            adapter.focus_out();
        }
    }
    /// IBus calls Destroy when the input context releases this engine. Remove
    /// both the retained adapter and its D-Bus object so context churn cannot
    /// grow the service forever.
    ///
    /// Async so the object-server removal is awaited on the dispatcher
    /// rather than blocking it: removal takes the object tree's write lock,
    /// which a blocking call from inside a handler could wait on forever.
    async fn destroy(&self) -> zbus::fdo::Result<()> {
        let removed = {
            let mut instances = self
                .instances
                .lock()
                .map_err(|_| zbus::fdo::Error::Failed("IBus instance lock poisoned".into()))?;
            instances.remove(&self.path).is_some()
        };
        if !removed {
            return Ok(());
        }
        if let Some(telemetry) = &self.telemetry {
            refresh_context_diagnostics(self.instances.as_ref(), telemetry);
        }
        let connection = self
            .connection
            .lock()
            .map_err(|_| zbus::fdo::Error::Failed("IBus connection lock poisoned".into()))?
            .clone()
            .ok_or_else(|| zbus::fdo::Error::Failed("IBus connection unavailable".into()))?;
        connection
            .inner()
            .object_server()
            .remove::<EngineObject, _>(self.path.as_str())
            .await
            .map_err(zbus::fdo::Error::ZBus)?;
        Ok(())
    }
    fn set_cursor_location(&self, _x: i32, _y: i32, _w: i32, _h: i32) {}
    fn set_capabilities(&self, caps: u32) {
        if let Ok(mut adapter) = self.adapter.lock() {
            adapter.set_capabilities(caps);
        }
    }
    /// Capture is enabled only by a known non-sensitive content type; see
    /// [`crate::content_type_is_sensitive`].
    ///
    /// IBus delivers the content type as the write-only `ContentType`
    /// property, set through `org.freedesktop.DBus.Properties.Set`; the
    /// engine interface has no `SetContentType` method. Declared here so
    /// introspection advertises it; the write itself arrives through
    /// `OrderedEngineProperties`, which replaces the built-in handler that
    /// would otherwise call this.
    #[zbus(property)]
    fn set_content_type(&self, content_type: (u32, u32)) {
        let (purpose, hints) = content_type;
        if let Ok(mut adapter) = self.adapter.lock() {
            adapter.set_content_type(purpose, hints);
        }
    }
    fn set_surrounding_text(&self, text: OwnedValue, cursor_pos: u32, anchor_pos: u32) {
        let Ok(mut adapter) = self.adapter.lock() else {
            return;
        };
        match ibus_text_string(&text) {
            Some(text) => adapter.set_surrounding_text(&text, cursor_pos, anchor_pos),
            // Unreadable text must not leave an older model in place.
            None => adapter.clear_surrounding_text(),
        }
    }
}

/// Watch each standard snippet-layer root that exists and is not yet watched.
/// Roots can appear after startup (a first pack install, a new `snippets.d`),
/// so this runs on every wakeup; the 30 s wait bounds how late that is noticed.
/// Fleet layer directories under the configuration watcher. A directory
/// whose registration failed (for example with the inotify watch limit
/// reached) is tried again on the watcher retry schedule instead of being
/// left to the 30 s fallback check for good, and makes the watcher partial
/// until it succeeds.
#[derive(Default)]
struct LayerWatches {
    /// Each watched directory with the device and inode it had when the
    /// watch was added: a directory removed and recreated at the same path
    /// lost its inotify watch with the old inode.
    watched: HashMap<PathBuf, (u64, u64)>,
    failed: HashSet<PathBuf>,
    retry_at: Option<Instant>,
}

impl LayerWatches {
    /// Watch each existing directory not yet watched; one that failed
    /// before is tried only when a retry is due. Returns whether a directory
    /// was newly attached: an edit inside it before then produced no event,
    /// so the caller rescans.
    fn update(
        &mut self,
        watcher: &mut impl Watcher,
        directories: impl IntoIterator<Item = PathBuf>,
        mode: RecursiveMode,
        now: Instant,
    ) -> bool {
        let directories: Vec<PathBuf> = directories.into_iter().collect();
        let retry_due = self.retry_at.is_none_or(|retry_at| now >= retry_at);
        let mut attached = false;
        self.failed
            .retain(|directory| directory.is_dir() && directories.contains(directory));
        self.watched.retain(|directory, identity| {
            if directories.contains(directory) && directory_identity(directory) == Some(*identity) {
                return true;
            }
            // Gone, replaced (its watch went with the old directory; a
            // recreated one is watched again below) or no longer wanted (a
            // re-pointed symlink's old target).
            let _ = watcher.unwatch(directory);
            false
        });
        for directory in directories {
            if self.watched.contains_key(&directory) {
                continue;
            }
            let Some(identity) = directory_identity(&directory) else {
                continue;
            };
            let failed_before = self.failed.contains(&directory);
            if failed_before && !retry_due {
                continue;
            }
            match watcher.watch(&directory, mode) {
                Ok(()) => {
                    if failed_before {
                        info!(path = %directory.display(), "snippet layer directory is now watched");
                        self.failed.remove(&directory);
                    }
                    self.watched.insert(directory, identity);
                    attached = true;
                }
                Err(error) => {
                    if !failed_before {
                        warn!(
                            error = %error,
                            path = %directory.display(),
                            "could not watch snippet layer directory; checking it every 30 s and retrying the watch"
                        );
                    }
                    self.failed.insert(directory);
                }
            }
        }
        if retry_due || self.retry_at.is_none() {
            self.retry_at = (!self.failed.is_empty()).then(|| now + WATCHER_RETRY_INTERVAL);
        }
        attached
    }

    fn complete(&self) -> bool {
        self.failed.is_empty()
    }
}

/// The directory of the file `path` resolves to, if that differs from the
/// directory `path` is in (compared resolved, so a symlinked parent
/// directory is not watched twice).
fn symlink_target_directory(path: &std::path::Path) -> Vec<PathBuf> {
    let link_directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let Ok(target) = std::fs::canonicalize(path) else {
        return Vec::new();
    };
    let Some(target_directory) = target.parent() else {
        return Vec::new();
    };
    if std::fs::canonicalize(link_directory).is_ok_and(|resolved| resolved == target_directory) {
        return Vec::new();
    }
    vec![target_directory.to_path_buf()]
}

/// The device and inode of `path` if it is a directory (following
/// symlinks, as the watch does).
fn directory_identity(path: &std::path::Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path)
        .ok()
        .filter(std::fs::Metadata::is_dir)
        .map(|metadata| (metadata.dev(), metadata.ino()))
}

/// Build and run the IBus engine process. The process owns a private bus name,
/// registers a factory, and creates one isolated engine object per request
/// while zbus dispatches method calls on its internal async-io executor.
/// Direct executable expansions are disabled in this non-hardened session
/// service. Managed Action Broker expansions remain available when the broker
/// is configured and healthy; they fail closed when it is unavailable.
pub fn run_service(config_path: Option<std::path::PathBuf>) -> Result<(), IbusServiceError> {
    let path = config_path.unwrap_or_else(default_config_path);
    // The standard snippet layers (`snippets.d`, `/etc/wayexpand/snippets.d`
    // and installed packs) belong to the default library only; the daemon,
    // the CLI and the GUI decide with the same rule (WX-1229-05).
    let fleet = wayexpand_core::serves_standard_layers(&path);
    let store = ConfigStore::load(&path)?;
    let policy =
        Arc::new(wayexpand_core::load_organization_policy().map_err(IbusServiceError::Policy)?);
    let initial_snapshot = store.snapshot();
    let initial_status = store.status();
    let connection_slot = Arc::new(Mutex::new(None));
    let telemetry = Arc::new(IbusTelemetry::new());
    telemetry.set_config_active_path(&path);
    let (initial_validated, initial_fleet_signature) = if fleet {
        build_effective_config(&initial_snapshot, true, &policy, None)
            .map_err(IbusServiceError::Fleet)?
    } else {
        (
            validate_config_for_policy(&initial_snapshot.config, &policy)?,
            0,
        )
    };
    info!(
        config_state = initial_status.state,
        config_generation = initial_snapshot.generation,
        snippet_layers = fleet,
        "IBus configuration loaded"
    );
    telemetry.config_generation_published(initial_snapshot.generation, 0);
    start_status_writer(Arc::clone(&telemetry))?;
    let factory_config = Arc::new(Mutex::new(initial_validated));
    let config_generation = Arc::new(AtomicU64::new(initial_snapshot.generation));
    let evdev_fallback_ready = Arc::new(crate::EvdevFallbackReadiness::new(Arc::clone(
        &config_generation,
    )));
    // The handoff is switched off, so nothing reads this readiness: do not
    // wake twice a second to keep it fresh.
    if crate::EVDEV_FALLBACK_HANDOFF_ENABLED {
        spawn_evdev_fallback_health(
            Arc::clone(&evdev_fallback_ready),
            Arc::clone(&config_generation),
            Arc::clone(&factory_config),
            path.clone(),
        )?;
    }
    let instances: Instances = Arc::new(Mutex::new(HashMap::new()));
    let gnome_focus = Arc::new(Mutex::new(None));
    // App-scoped evdev ownership and app-filtered snippets require a live,
    // authenticated compositor focus source. Probe the actual bridge rather
    // than enabling tracking from a desktop-name heuristic.
    spawn_session_focus_tracker(Arc::clone(&gnome_focus))?;
    let profile_routing = ProfileRouting::new(Arc::clone(&factory_config));
    spawn_expansion_pause_watcher(
        Arc::clone(&profile_routing.user_pause),
        Arc::clone(&telemetry),
    )?;
    super::profiles::start_profile_loader(
        &profile_routing,
        path.clone(),
        fleet,
        Arc::clone(&policy),
        Arc::clone(&telemetry),
    )
    .map_err(|error| IbusServiceError::Thread(error.to_string()))?;
    let (completion_sender, completion_receiver) = mpsc::channel();
    let factory = Factory {
        connection: Arc::clone(&connection_slot),
        validated_config: Arc::clone(&factory_config),
        config_generation: Arc::clone(&config_generation),
        evdev_fallback_ready,
        policy: Arc::clone(&policy),
        instances: Arc::clone(&instances),
        next_id: AtomicU64::new(1),
        completions: completion_sender,
        telemetry: Some(Arc::clone(&telemetry)),
        gnome_focus,
        profiles: profile_routing,
    };
    let pump_instances = Arc::clone(&instances);
    let pump_connection = Arc::clone(&connection_slot);
    std::thread::Builder::new()
        .name("wayexpand-ibus-completions".into())
        .spawn(move || run_completion_pump(completion_receiver, pump_instances, pump_connection))
        .map_err(|error| IbusServiceError::Thread(error.to_string()))?;
    let reaper_instances = Arc::clone(&instances);
    let reaper_connection = Arc::clone(&connection_slot);
    let reaper_telemetry = Arc::clone(&telemetry);
    std::thread::Builder::new()
        .name("wayexpand-ibus-context-reaper".into())
        .spawn(move || run_context_reaper(reaper_instances, reaper_connection, reaper_telemetry))
        .map_err(|error| IbusServiceError::Thread(error.to_string()))?;
    let reload_receiver = store.subscribe();
    let reload_store = Arc::clone(&store);
    let reload_instances = Arc::clone(&instances);
    let reload_policy = Arc::clone(&policy);
    let reload_validated_config = Arc::clone(&factory_config);
    let reload_config_generation = Arc::clone(&config_generation);
    let reload_telemetry = Arc::clone(&telemetry);
    let config_watch_path = path;
    std::thread::Builder::new()
        .name("wayexpand-ibus-config".into())
        .spawn(move || {
            let layer_directories: Option<fn() -> Vec<PathBuf>> =
                fleet.then_some(FleetConfig::standard_source_directories);
            let mut config_watch =
                ConfigWatch::start(config_watch_path, layer_directories, Instant::now());
            let mut published_watcher_state = None;
            // Generations count published configurations, so a layer edit
            // advances them even when the primary file is unchanged.
            let mut generation = initial_snapshot.generation;
            let mut fleet_signature = initial_fleet_signature;
            let mut reload_error = None;
            loop {
                let attached = config_watch.attach(Instant::now);
                let watcher_state = config_watch.state();
                if published_watcher_state != Some(watcher_state) {
                    published_watcher_state = Some(watcher_state);
                    reload_telemetry.config_watcher(watcher_state);
                }
                if !attached {
                    config_watch.block();
                }
                let mut store_changed = false;
                match reload_store.reload_if_changed() {
                    Ok(true) => {
                        store_changed = true;
                        let status = reload_store.status();
                        if reload_error.take().is_some() {
                            info!(
                                config_state = status.state,
                                config_generation = status.generation,
                                "IBus configuration reload recovered"
                            );
                        }
                    }
                    Ok(false) => {}
                    Err(error) => {
                        let summary = error.safe_summary();
                        generation = generation.wrapping_add(1);
                        let retry_pending = matches!(error, ConfigError::Read { .. } | ConfigError::Busy { .. });
                        let outcome = if retry_pending {
                            ReloadOutcome::RetryPending
                        } else {
                            ReloadOutcome::Rejected
                        };
                        let error_id = if retry_pending {
                            "WX-IBUS-RELOAD-002"
                        } else {
                            "WX-IBUS-RELOAD-003"
                        };
                        reload_telemetry.config_reload_finished(
                            outcome,
                            generation,
                            reload_config_generation.load(Ordering::Acquire),
                            reload_telemetry.snapshot().engines as usize,
                            Some(error_id),
                        );
                        if reload_error.as_deref() != Some(summary.as_str()) {
                            let status = reload_store.status();
                            warn!(
                                config_state = status.state,
                                config_error = %summary,
                                config_generation = status.generation,
                                "IBus configuration reload rejected; keeping previous configuration"
                            );
                            reload_error = Some(summary);
                        }
                        // Do not build from a stale primary snapshot after its
                        // requested reload failed. Transient reads will be
                        // retried by ConfigStore; invalid content stays rejected.
                        continue;
                    }
                }
                let mut primary_changed = false;
                while reload_receiver.try_recv().is_ok() {
                    primary_changed = true;
                }
                let layers_changed =
                    fleet
                        && FleetConfig::standard_source_signature_for_policy(&reload_policy)
                            != fleet_signature;
                if !store_changed && !primary_changed && !layers_changed {
                    if reload_error.is_none() {
                        let effective = reload_config_generation.load(Ordering::Acquire);
                        reload_telemetry.config_reload_unchanged(generation, effective);
                    }
                    continue;
                }
                let snapshot = reload_store.snapshot();
                let next_generation = generation.wrapping_add(1);
                let validated =
                    match build_effective_config(&snapshot, fleet, &reload_policy, None) {
                        Ok((validated, signature)) => {
                            fleet_signature = signature;
                            validated
                        }
                        Err(summary) => {
                            generation = next_generation;
                            // Do not retry the same broken layers on every
                            // wakeup; the next edit changes the signature.
                            if fleet {
                                fleet_signature = FleetConfig::standard_source_signature_for_policy(
                                    &reload_policy,
                                );
                            }
                            if reload_error.as_deref() != Some(summary.as_str()) {
                                warn!(
                                    config_error = %summary,
                                    "IBus configuration rejected; keeping previous configuration"
                                );
                                reload_error = Some(summary);
                            }
                            reload_telemetry.config_reload_finished(
                                ReloadOutcome::Rejected,
                                generation,
                                reload_config_generation.load(Ordering::Acquire),
                                reload_telemetry.snapshot().engines as usize,
                                Some("WX-IBUS-RELOAD-004"),
                            );
                            continue;
                        }
                    };
                generation = next_generation;
                if let Ok(mut current) = reload_validated_config.lock() {
                    let publish = publish_config_generation(
                        &mut current,
                        &reload_config_generation,
                        &reload_instances,
                        Arc::clone(&validated),
                        generation,
                    );
                    match publish {
                        Ok(()) => {
                            reload_telemetry.config_generation_published(generation, 0);
                            if reload_error.take().is_some() {
                                info!(
                                    config_generation = generation,
                                    "IBus configuration reload recovered"
                                );
                            }
                        }
                        Err((error_id, mismatches, detail)) => {
                            let mismatches = if mismatches == 0 {
                                reload_telemetry.snapshot().engines as usize
                            } else {
                                mismatches
                            };
                            reload_telemetry.config_reload_finished(
                                ReloadOutcome::Rejected,
                                generation,
                                reload_config_generation.load(Ordering::Acquire),
                                mismatches,
                                Some(error_id),
                            );
                            if reload_error.as_deref() != Some(error_id) {
                                warn!(
                                    problem_id = error_id,
                                    config_generation = generation,
                                    context_mismatches = mismatches,
                                    error = detail,
                                    "IBus configuration generation handoff failed; retaining previous published generation"
                                );
                            }
                            reload_error = Some(error_id.to_owned());
                        }
                    }
                } else {
                    let error_id = "WX-IBUS-RELOAD-001";
                    let mismatches = reload_telemetry.snapshot().engines as usize;
                    reload_telemetry.config_reload_finished(
                        ReloadOutcome::Rejected,
                        generation,
                        reload_config_generation.load(Ordering::Acquire),
                        mismatches,
                        Some(error_id),
                    );
                    warn!(
                        problem_id = error_id,
                        config_generation = generation,
                        context_mismatches = mismatches,
                        "IBus factory config lock poisoned; retaining previous generation"
                    );
                    reload_error = Some(error_id.to_owned());
                }
            }
        })
        .map_err(|error| IbusServiceError::Thread(error.to_string()))?;
    // IBus engines must connect to IBus' private bus, not the ordinary
    // desktop session bus. First choice is the bus of the ibus-daemon that
    // launched this engine: it issued CreateEngine and forwards the input
    // method's keys only to its own engine. An inherited IBUS_ADDRESS can
    // name another daemon: GNOME Shell 46 started a second ibus-daemon
    // ("-r --xim") in the same second as the first, the first launched
    // the engine with the second's address, and the engine joined a daemon
    // the Shell's input method never talks to (WX-1230-06). Then
    // IBUS_ADDRESS, then the address file (manual startup).
    // Captured once: whether this engine was launched by an ibus-daemon,
    // and that daemon's bus when it can be read.
    let launched_by_ibus = parent_is_ibus_daemon();
    let launcher = launched_by_ibus.then(launcher_ibus_address).flatten();
    let inherited = env::var("IBUS_ADDRESS").ok();
    if let (Some(launcher), Some(inherited)) = (&launcher, &inherited) {
        if launcher.address().to_string() != *inherited {
            // Bus addresses are private; the reason is enough.
            warn!(
                "IBUS_ADDRESS names another ibus-daemon than the one that launched this engine; connecting to the launcher"
            );
        }
    }
    let builder = match (launcher, inherited) {
        (Some(launcher), _) => Builder::address(launcher.address())?,
        (None, Some(address)) => Builder::address(address.as_str())?,
        (None, None) => Builder::ibus()?,
    };
    // Publish the factory connection before acquiring the well-known name.
    // IBus treats name ownership as the readiness signal and can call
    // CreateEngine immediately afterward. Acquiring the name in Builder::build
    // exposed a small window where CreateEngine ran while this slot was still
    // None, returning "IBus connection unavailable" and failing activation.
    let connection = builder.serve_at(FACTORY_PATH, factory)?.build()?;
    *connection_slot
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(connection.clone());
    // Which daemon this connection actually reaches; the address file can
    // name a different one when two daemons run (WX-1229-01).
    let ibus_daemon_pid = zbus::block_on(connection.inner().peer_creds())
        .ok()
        .and_then(|credentials| credentials.process_id());
    let launcher_pid = std::os::unix::process::parent_id();
    telemetry.set_ibus_connection(ibus_daemon_pid, Some(launcher_pid));
    // WX-1230F-09: a bus known to be served by another process than the
    // ibus-daemon that launched this engine is never served: that daemon
    // issued CreateEngine and forwards keys only to its own engine, so an
    // engine on another daemon's bus would claim readiness and expand
    // nothing. The factory is withdrawn and the name never requested. A
    // peer that cannot be identified (restricted /proc, no credentials)
    // or an engine started by hand keeps the previous behaviour.
    if let Some(peer) = ibus_daemon_pid.filter(|pid| launched_by_ibus && *pid != launcher_pid) {
        *connection_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        return Err(IbusServiceError::WrongIbusDaemon {
            peer,
            launcher: launcher_pid,
        });
    }
    if launched_by_ibus && ibus_daemon_pid.is_none() {
        warn!("the IBus bus's process could not be identified; assuming it is the ibus-daemon that launched this engine");
    }
    connection.request_name(BUS_NAME)?;
    watch_ibus_connection(&connection);
    Ok(())
}

/// Whether this engine's parent process is ibus-daemon.
fn parent_is_ibus_daemon() -> bool {
    let parent = std::os::unix::process::parent_id();
    std::fs::read_to_string(format!("/proc/{parent}/comm"))
        .is_ok_and(|comm| comm.trim_end() == "ibus-daemon")
}

/// The bus of the ibus-daemon that launched this engine, read from that
/// daemon's own listening socket (WX-1230-06), so neither an inherited
/// IBUS_ADDRESS nor the address file (both of which can name another
/// daemon of the session) decides it. `None` when the parent is not
/// ibus-daemon or does not hold exactly one listening socket.
fn launcher_ibus_address() -> Option<LauncherSocket> {
    let parent = std::os::unix::process::parent_id();
    let mut inodes = HashSet::new();
    for entry in std::fs::read_dir(format!("/proc/{parent}/fd")).ok()? {
        let Ok(entry) = entry else { continue };
        if let Ok(target) = std::fs::read_link(entry.path()) {
            if let Some(inode) = target
                .to_str()
                .and_then(|target| target.strip_prefix("socket:["))
                .and_then(|target| target.strip_suffix(']'))
            {
                inodes.insert(inode.to_owned());
            }
        }
    }
    listening_address(&std::fs::read("/proc/net/unix").ok()?, &inodes)
}

/// The launcher's listening socket, as the raw bytes `/proc/net/unix`
/// shows. Handed to zbus as a typed address: zbus reads a `path=` value in
/// an address string literally (it does not decode `%xx`), so a path with
/// a space, `@` or `+` must never go through an escaped string.
#[derive(Debug, Clone, PartialEq, Eq)]
enum LauncherSocket {
    Path(Vec<u8>),
    Abstract(Vec<u8>),
}

impl LauncherSocket {
    fn address(&self) -> zbus::Address {
        use std::os::unix::ffi::OsStringExt;
        use zbus::address::transport::{Transport, Unix, UnixSocket};
        let socket = match self {
            Self::Path(path) => UnixSocket::File(std::ffi::OsString::from_vec(path.clone()).into()),
            Self::Abstract(name) => {
                UnixSocket::Abstract(std::ffi::OsString::from_vec(name.clone()))
            }
        };
        zbus::Address::new(Transport::Unix(Unix::new(socket)))
    }
}

/// The D-Bus address of the one listening Unix socket among `inodes` in a
/// `/proc/net/unix` table, read as bytes: the path is everything after the
/// inode field's single separator, so repeated spaces and bytes that are
/// not UTF-8 are kept (and escaped) exactly (WX-1230F-09).
fn listening_address(table: &[u8], inodes: &HashSet<String>) -> Option<LauncherSocket> {
    /// `__SO_ACCEPTCON`: the socket listens.
    const LISTENING: u32 = 0x0001_0000;
    let mut found = table
        .split(|&byte| byte == b'\n')
        .skip(1)
        .filter_map(|line| {
            // Seven space-separated fields, then one space, then the path.
            let mut rest = line;
            let mut fields = Vec::with_capacity(7);
            for _ in 0..7 {
                let start = rest.iter().position(|&byte| byte != b' ')?;
                rest = &rest[start..];
                let end = rest
                    .iter()
                    .position(|&byte| byte == b' ')
                    .unwrap_or(rest.len());
                fields.push(&rest[..end]);
                rest = &rest[end..];
            }
            let flags = u32::from_str_radix(std::str::from_utf8(fields[3]).ok()?, 16).ok()?;
            let inode = std::str::from_utf8(fields[6]).ok()?;
            if flags & LISTENING == 0 || !inodes.contains(inode) {
                return None;
            }
            let path = rest.strip_prefix(b" ").filter(|path| !path.is_empty())?;
            Some(match path.strip_prefix(b"@") {
                Some(name) => LauncherSocket::Abstract(name.to_vec()),
                None => LauncherSocket::Path(path.to_vec()),
            })
        });
    let address = found.next()?;
    found.next().is_none().then_some(address)
}

/// Block until this engine should exit: its IBus connection is gone, or
/// another WayExpand engine owns the engine name. A restarted ibus-daemon
/// launches a fresh engine, so an engine that outlives its daemon serves
/// nothing; it used to stay parked forever, one more stale process per IBus
/// restart. A single failed check can be a busy daemon, so the connection
/// is treated as gone only after several in a row.
fn watch_ibus_connection(connection: &Connection) {
    const CHECK_INTERVAL: Duration = Duration::from_secs(5);
    const FAILURES_BEFORE_EXIT: u32 = 3;
    let own_name = connection.unique_name().map(ToString::to_string);
    let mut failures = 0;
    loop {
        std::thread::sleep(CHECK_INTERVAL);
        let owner = zbus::blocking::fdo::DBusProxy::new(connection).and_then(|proxy| {
            proxy
                .get_name_owner(BUS_NAME.try_into()?)
                .map_err(zbus::Error::from)
        });
        match owner {
            Ok(owner) if own_name.as_deref() == Some(owner.as_str()) => failures = 0,
            Ok(_) => {
                info!("another WayExpand engine owns the IBus engine name; exiting");
                return;
            }
            Err(error) => {
                failures += 1;
                if failures >= FAILURES_BEFORE_EXIT {
                    info!(error = %error, "IBus connection closed; exiting");
                    return;
                }
            }
        }
    }
}

/// Publish engine activity for `wayexpand doctor` and `wayexpand ibus`.
/// Writes are coalesced: at most a few per second however fast keys arrive.
fn start_status_writer(telemetry: Arc<IbusTelemetry>) -> Result<(), IbusServiceError> {
    let Some(path) = telemetry::status_path() else {
        warn!("XDG_RUNTIME_DIR is unset; IBus activity diagnostics are unavailable");
        return Ok(());
    };
    let initial = telemetry.snapshot();
    std::thread::Builder::new()
        .name("wayexpand-ibus-status".into())
        .spawn(move || {
            let mut reported_error = false;
            let mut publish =
                |status: &telemetry::IbusStatus| match telemetry::write_status(&path, status) {
                    Ok(()) => reported_error = false,
                    Err(error) if !reported_error => {
                        warn!(error = %error, "could not publish IBus activity diagnostics");
                        reported_error = true;
                    }
                    Err(_) => {}
                };
            publish(&initial);
            loop {
                if let Some(status) = telemetry.wait_for_change(Duration::from_secs(30)) {
                    publish(&status);
                    std::thread::sleep(Duration::from_millis(250));
                }
            }
        })
        .map_err(|error| IbusServiceError::Thread(error.to_string()))?;
    Ok(())
}

/// Build the serialized IBusText object with an empty attribute list. IBus
/// represents text as a serialized object inside a D-Bus variant.
fn ibus_text_value(text: &str) -> zbus::zvariant::Structure<'static> {
    let empty: HashMap<String, Value<'static>> = HashMap::new();
    let attrs = StructureBuilder::new()
        .add_field("IBusAttrList")
        .add_field(empty.clone())
        .add_field(Vec::<Value<'static>>::new())
        .build()
        .expect("valid IBus attribute structure");
    StructureBuilder::new()
        .add_field("IBusText")
        .add_field(empty)
        .add_field(text.to_owned())
        .add_field(Value::from(attrs))
        .build()
        .expect("valid IBus text structure")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WX-1231G-07: an engine with no pause state to follow (neither
    /// WAYEXPAND_SOCKET nor XDG_RUNTIME_DIR) stays paused and says so.
    #[test]
    fn an_engine_without_a_pause_path_stays_paused() {
        let pause = Arc::new(crate::profiles::UserPause::default());
        let telemetry = Arc::new(IbusTelemetry::new());
        spawn_expansion_pause_watcher_at(None, Arc::clone(&pause), Arc::clone(&telemetry)).unwrap();
        assert!(pause.get().1);
        assert_eq!(telemetry.snapshot().expansion_paused, Some(true));
    }

    /// A broken configuration is reported by location only. The parse error
    /// itself carries the whole file, and the engine's stderr is the journal.
    #[test]
    fn configuration_errors_do_not_quote_the_configuration() {
        let error = wayexpand_core::Config::parse(
            "[[expansion]]\ntrigger = \":pw\"\nreplacement = \"hunter2-secret\n",
        )
        .expect_err("malformed TOML must fail");
        let error = IbusServiceError::from(error);
        let mut chained = error.to_string();
        let mut cause = std::error::Error::source(&error);
        while let Some(current) = cause {
            chained.push_str(&format!(": {current}"));
            cause = current.source();
        }
        assert!(
            chained.starts_with("could not load WayExpand configuration: "),
            "{chained}"
        );
        assert!(!chained.contains("hunter2"), "{chained}");
    }
    use wayexpand_core::ExpansionEngine;

    #[test]
    fn evdev_handoff_requires_live_matching_output_and_raw_scope() {
        let healthy = format!(
            "source=evdev\nstatus_schema={}\ndaemon_commit={}\ndaemon_version={}\ndaemon_instance_id=100-abc\nstate=connected\npaused=false\nconfig_active_path=/tmp/wayexpand.toml\nconfig_state=ok\nconfig_fingerprint=hmac:effective-config\nconfig_generation=42\nmatching_available=true\noutput_connection_state=connected\nraw_capture_fallback_enabled=true\nraw_capture_app_count=1\n",
            wayexpand_core::CONTROL_STATUS_SCHEMA,
            env!("WAYEXPAND_COMMIT"),
            env!("WAYEXPAND_BUILD_VERSION"),
        );
        assert!(evdev_fallback_status_is_healthy(
            &healthy,
            std::path::Path::new("/tmp/wayexpand.toml"),
            "hmac:effective-config"
        ));

        for stale in [
            healthy.replace("state=connected", "state=disconnected"),
            healthy.replace("paused=false", "paused=true"),
            healthy.replace("daemon_commit=", "daemon_commit=stale-"),
            healthy.replace("daemon_instance_id=100-abc", "daemon_instance_id="),
            healthy.replace(
                "config_active_path=/tmp/wayexpand.toml",
                "config_active_path=/tmp/other.toml",
            ),
            healthy.replace(
                "config_fingerprint=hmac:effective-config",
                "config_fingerprint=hmac:other",
            ),
            healthy.replace("config_generation=42", "config_generation=0"),
            healthy.replace("matching_available=true", "matching_available=false"),
            healthy.replace(
                "output_connection_state=connected",
                "output_connection_state=disconnected",
            ),
            healthy.replace("config_state=ok", "config_state=invalid"),
            healthy.replace(
                "raw_capture_fallback_enabled=true",
                "raw_capture_fallback_enabled=false",
            ),
        ] {
            assert!(
                !evdev_fallback_status_is_healthy(
                    &stale,
                    std::path::Path::new("/tmp/wayexpand.toml"),
                    "hmac:effective-config"
                ),
                "{stale}"
            );
        }
        assert!(evdev_fallback_status_is_healthy(
            &healthy.replace("config_generation=42", "config_generation=7"),
            std::path::Path::new("/tmp/wayexpand.toml"),
            "hmac:effective-config"
        ));
        assert!(!evdev_fallback_status_is_healthy(
            &healthy,
            std::path::Path::new("/tmp/wayexpand.toml"),
            "hmac:another-config"
        ));
    }

    #[test]
    fn cache_maintenance_skips_busy_contexts_and_does_not_gate_other_completions() {
        let config: Config =
            toml::from_str("[[expansion]]\ntrigger = \":x\"\nreplacement = \"x\"\n").unwrap();
        let target = Arc::new(Mutex::new(IbusEngineAdapter::new(
            ExpansionEngine::new(config.clone()).unwrap(),
        )));
        let unrelated = Arc::new(Mutex::new(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        )));
        let target_path = engine_path(1);
        let instances: Instances = Arc::new(Mutex::new(HashMap::from([
            (
                target_path.clone(),
                EngineInstance {
                    adapter: Arc::clone(&target),
                    config_generation: AtomicU64::new(1),
                    profiles: ProfileRouting::default(),
                    gnome_focus: Arc::new(Mutex::new(None)),
                    owner: None,
                },
            ),
            (
                engine_path(2),
                EngineInstance {
                    adapter: Arc::clone(&unrelated),
                    config_generation: AtomicU64::new(1),
                    profiles: ProfileRouting::default(),
                    gnome_focus: Arc::new(Mutex::new(None)),
                    owner: None,
                },
            ),
        ])));
        let connection = Arc::new(Mutex::new(None));
        let unrelated_guard = unrelated.lock().unwrap();

        let started = Instant::now();
        expire_instance_command_caches(&instances);
        dispatch_completion(&target_path, &instances, &connection);
        assert!(started.elapsed() < Duration::from_millis(100));

        drop(unrelated_guard);
    }

    /// While a form is still being filled in, another completion on its
    /// context is parked (no polling, no form wait started); the wait
    /// starts only once the form's own result is ready.
    #[test]
    fn a_completion_during_an_open_form_is_parked_not_polled() {
        let config = Config::parse("[[expansion]]\ntrigger = ':x'\nreplacement = 'y'\n").unwrap();
        let adapter = Arc::new(Mutex::new(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        )));
        let path = engine_path(1);
        let instances: Instances = Arc::new(Mutex::new(HashMap::from([(
            path.clone(),
            EngineInstance {
                adapter: Arc::clone(&adapter),
                config_generation: AtomicU64::new(1),
                profiles: ProfileRouting::default(),
                gnome_focus: Arc::new(Mutex::new(None)),
                owner: None,
            },
        )])));
        let connection = Arc::new(Mutex::new(None));
        adapter
            .lock()
            .unwrap()
            .engine
            .set_form_open_for_diagnostics(true);
        assert!(adapter.lock().unwrap().form_waiting_for_surrounding_text());
        assert_eq!(
            dispatch_completion_after_form_wait(&path, &instances, &connection, true),
            CompletionDispatch::AwaitingFormResult
        );
    }

    #[test]
    fn completions_wait_while_a_key_output_is_being_emitted() {
        let config = Config::parse("[[expansion]]\ntrigger = ':x'\nreplacement = 'y'\n").unwrap();
        let adapter = Arc::new(Mutex::new(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        )));
        let path = engine_path(1);
        let instances: Instances = Arc::new(Mutex::new(HashMap::from([(
            path.clone(),
            EngineInstance {
                adapter: Arc::clone(&adapter),
                config_generation: AtomicU64::new(1),
                profiles: ProfileRouting::default(),
                gnome_focus: Arc::new(Mutex::new(None)),
                owner: None,
            },
        )])));
        let connection = Arc::new(Mutex::new(None));

        adapter.lock().unwrap().begin_key_output();
        assert_eq!(
            dispatch_completion(&path, &instances, &connection),
            CompletionDispatch::Deferred
        );
        adapter.lock().unwrap().output_succeeded_after(None);
        assert_eq!(
            dispatch_completion(&path, &instances, &connection),
            CompletionDispatch::Done
        );

        adapter.lock().unwrap().begin_key_output();
        adapter.lock().unwrap().output_failed_after(None);
        assert!(!adapter.lock().unwrap().key_output_in_flight());
    }

    #[test]
    fn bus_name_matches_the_ibus_component_name() {
        let manifest = include_str!("../../../desktop/wayexpand-ibus.xml");
        let component_name = manifest
            .split_once("<name>")
            .and_then(|(_, rest)| rest.split_once("</name>"))
            .map(|(name, _)| name.trim())
            .expect("component manifest declares a name");
        assert_eq!(BUS_NAME, component_name);
    }
    use wayexpand_core::{Config, ReplacementGuarantee};
    use zbus::zvariant::DynamicType;

    #[test]
    fn ibus_text_has_the_serialized_object_signature() {
        let text = ibus_text_value("hello");
        assert_eq!(text.signature().to_string(), "(sa{sv}sv)");
        let signal_body = (Value::from(text),);
        assert_eq!(signal_body.signature().to_string(), "(v)");
    }

    #[test]
    fn delete_signal_uses_signed_offset_and_unsigned_character_count() {
        let body = (-4_i32, 4_u32);
        assert_eq!(body.signature().to_string(), "(iu)");
    }

    #[test]
    fn factory_allocates_distinct_engine_paths() {
        let first = engine_path(1);
        let second = engine_path(2);
        assert_eq!(first.as_str(), "/org/freedesktop/IBus/Engine/WayExpand/1");
        assert_eq!(second.as_str(), "/org/freedesktop/IBus/Engine/WayExpand/2");
        assert_ne!(first, second);
    }

    #[test]
    fn poisoned_context_registry_invalidates_generation_readiness() {
        let instances = Arc::new(Mutex::new(HashMap::new()));
        let poison_target = Arc::clone(&instances);
        let _ = std::thread::spawn(move || {
            let _guard = poison_target.lock().unwrap();
            panic!("inject registry lock poison");
        })
        .join();

        let telemetry = IbusTelemetry::new();
        telemetry.config_generation_published(7, 0);
        refresh_context_diagnostics(instances.as_ref(), &telemetry);

        let status = telemetry.snapshot();
        assert_eq!(status.config_generation, 7);
        assert_eq!(status.config_generation_requested, 7);
        assert_eq!(
            status.config_reload_error.as_deref(),
            Some("WX-IBUS-RELOAD-001")
        );
        assert_eq!(status.config_reload_failures, 1);
    }

    #[test]
    fn factory_rejects_unknown_engine_names() {
        let config: Config =
            toml::from_str("[[expansion]]\ntrigger = \":x\"\nreplacement = \"x\"\n").unwrap();
        let policy = Arc::new(OrganizationPolicy::default());
        let factory = Factory {
            connection: Arc::new(Mutex::new(None)),
            validated_config: Arc::new(Mutex::new(
                validate_config_for_policy(&config, &policy).unwrap(),
            )),
            config_generation: Arc::new(AtomicU64::new(1)),
            evdev_fallback_ready: Arc::new(crate::EvdevFallbackReadiness::new(Arc::new(
                AtomicU64::new(1),
            ))),
            policy,
            instances: Arc::new(Mutex::new(HashMap::new())),
            next_id: AtomicU64::new(1),
            completions: mpsc::channel().0,
            telemetry: None,
            gnome_focus: Arc::new(Mutex::new(None)),
            profiles: ProfileRouting::default(),
        };
        assert!(matches!(
            zbus::block_on(factory.create_engine_with_owner("not-wayexpand", None)),
            Err(zbus::fdo::Error::InvalidArgs(_))
        ));
    }

    #[test]
    fn factory_bounds_live_contexts_and_reports_rejections() {
        let config: Config =
            toml::from_str("[[expansion]]\ntrigger = \":x\"\nreplacement = \"x\"\n").unwrap();
        let policy = Arc::new(OrganizationPolicy::default());
        let telemetry = Arc::new(IbusTelemetry::new());
        let instances: Instances = Arc::new(Mutex::new(HashMap::new()));
        let adapter = Arc::new(Mutex::new(IbusEngineAdapter::new(
            ExpansionEngine::new(config.clone()).unwrap(),
        )));
        for id in 0..MAX_IBUS_ENGINE_INSTANCES {
            instances.lock().unwrap().insert(
                engine_path(id as u64 + 1),
                EngineInstance {
                    adapter: Arc::clone(&adapter),
                    config_generation: AtomicU64::new(1),
                    profiles: ProfileRouting::default(),
                    gnome_focus: Arc::new(Mutex::new(None)),
                    owner: Some(":1.42".to_owned()),
                },
            );
        }
        let factory = Factory {
            connection: Arc::new(Mutex::new(None)),
            validated_config: Arc::new(Mutex::new(
                validate_config_for_policy(&config, &policy).unwrap(),
            )),
            config_generation: Arc::new(AtomicU64::new(1)),
            evdev_fallback_ready: Arc::new(crate::EvdevFallbackReadiness::new(Arc::new(
                AtomicU64::new(1),
            ))),
            policy,
            instances: Arc::clone(&instances),
            next_id: AtomicU64::new(1),
            completions: mpsc::channel().0,
            telemetry: Some(Arc::clone(&telemetry)),
            gnome_focus: Arc::new(Mutex::new(None)),
            profiles: ProfileRouting::default(),
        };

        let error = zbus::block_on(factory.create_engine_with_owner("wayexpand", None))
            .expect_err("full registry must reject additional contexts");
        assert!(error.to_string().contains("context limit reached"));
        assert_eq!(telemetry.snapshot().context_admission_rejections, 1);

        instances.lock().unwrap().remove(&engine_path(1));
        let error = zbus::block_on(factory.create_engine_with_owner("wayexpand", None))
            .expect_err("connection is unavailable after capacity admission");
        assert!(error.to_string().contains("connection unavailable"));
    }

    #[test]
    fn disconnected_client_cleanup_reaps_only_owned_contexts() {
        let config: Config =
            toml::from_str("[[expansion]]\ntrigger = \":x\"\nreplacement = \"x\"\n").unwrap();
        let adapter = Arc::new(Mutex::new(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        )));
        let instances: Instances = Arc::new(Mutex::new(HashMap::new()));
        for (id, owner) in [(1, Some(":1.dead")), (2, Some(":1.live")), (3, None)] {
            instances.lock().unwrap().insert(
                engine_path(id),
                EngineInstance {
                    adapter: Arc::clone(&adapter),
                    config_generation: AtomicU64::new(1),
                    profiles: ProfileRouting::default(),
                    gnome_focus: Arc::new(Mutex::new(None)),
                    owner: owner.map(str::to_owned),
                },
            );
        }
        let removed = remove_disconnected_owner_instances(
            &instances,
            &[":1.dead".to_owned()].into_iter().collect(),
        );
        assert_eq!(removed, vec![engine_path(1)]);
        let remaining = instances.lock().unwrap();
        assert!(remaining.contains_key(&engine_path(2)));
        assert!(remaining.contains_key(&engine_path(3)));
    }

    #[test]
    fn destroy_removes_instance_before_connection_teardown() {
        let path = engine_path(7);
        let instances = Arc::new(Mutex::new(HashMap::new()));
        let config: Config =
            toml::from_str("[[expansion]]\ntrigger = \":x\"\nreplacement = \"x\"\n").unwrap();
        instances.lock().unwrap().insert(
            path.clone(),
            EngineInstance {
                adapter: Arc::new(Mutex::new(IbusEngineAdapter::new(
                    ExpansionEngine::new(config).unwrap(),
                ))),
                config_generation: AtomicU64::new(1),
                profiles: ProfileRouting::default(),
                gnome_focus: Arc::new(Mutex::new(None)),
                owner: None,
            },
        );
        let engine = EngineObject {
            adapter: Arc::new(Mutex::new(IbusEngineAdapter::new(
                ExpansionEngine::new(
                    toml::from_str("[[expansion]]\ntrigger = \":x\"\nreplacement = \"x\"\n")
                        .unwrap(),
                )
                .unwrap(),
            ))),
            connection: Arc::new(Mutex::new(None)),
            path,
            instances: Arc::clone(&instances),
            telemetry: None,
            gnome_focus: Arc::new(Mutex::new(None)),
            profiles: ProfileRouting::default(),
        };

        assert!(zbus::block_on(engine.destroy()).is_err());
        assert!(instances.lock().unwrap().is_empty());
    }

    #[test]
    fn password_and_pin_content_types_disable_expansion() {
        let config: Config =
            toml::from_str("[[expansion]]\ntrigger = \":x\"\nreplacement = \"expanded\"\n")
                .unwrap();
        let engine = EngineObject {
            adapter: Arc::new(Mutex::new(IbusEngineAdapter::new(
                ExpansionEngine::new(config).unwrap(),
            ))),
            connection: Arc::new(Mutex::new(None)),
            path: engine_path(1),
            instances: Arc::new(Mutex::new(HashMap::new())),
            telemetry: None,
            gnome_focus: Arc::new(Mutex::new(None)),
            profiles: ProfileRouting::default(),
        };
        let properties = OrderedEngineProperties {
            adapter: Arc::clone(&engine.adapter),
        };
        let content_type = |purpose: u32| {
            Value::new(
                StructureBuilder::new()
                    .add_field(purpose)
                    .add_field(0u32)
                    .build()
                    .unwrap(),
            )
        };
        properties
            .set(
                "org.freedesktop.IBus.Engine",
                "ContentType",
                content_type(8),
            )
            .unwrap();
        assert!(!zbus::block_on(engine.process_key_event('a' as u32, 0, 0)));
        properties
            .set(
                "org.freedesktop.IBus.Engine",
                "ContentType",
                content_type(0),
            )
            .unwrap();
        assert!(!engine.adapter.lock().unwrap().engine().is_sensitive_focus());
        // Nothing else is writable or readable.
        assert!(properties
            .set("org.freedesktop.IBus.Engine", "Other", content_type(0))
            .is_err());
        assert!(properties
            .get("org.freedesktop.IBus.Engine", "ContentType")
            .is_err());
    }

    #[test]
    fn synchronous_signal_failure_disables_the_engine_until_refocus() {
        let config: Config = toml::from_str(
            r#"[[expansion]]
trigger = "sig"
replacement = "signature"
"#,
        )
        .unwrap();
        let adapter = Arc::new(Mutex::new(IbusEngineAdapter::new(
            ExpansionEngine::new(config).unwrap(),
        )));
        {
            let mut adapter = adapter.lock().unwrap();
            adapter
                .engine_mut()
                .set_compatibility_mode(wayexpand_core::CompatibilityMode::TrackedFocus);
            adapter.focus_in();
            adapter.set_capabilities(crate::IBUS_CAP_SURROUNDING_TEXT);
            adapter.set_content_type(0, 0);
            adapter.set_surrounding_text("", 0, 0);
        }
        let engine = EngineObject {
            adapter: Arc::clone(&adapter),
            connection: Arc::new(Mutex::new(None)),
            path: engine_path(2),
            instances: Arc::new(Mutex::new(HashMap::new())),
            telemetry: None,
            gnome_focus: Arc::new(Mutex::new(None)),
            profiles: ProfileRouting::default(),
        };

        // Ordinary key output fails because there is no live D-Bus transport.
        // The service must retire this engine rather than processing a
        // partial trigger if more keys arrive in the same focus context.
        assert!(!zbus::block_on(engine.process_key_event('s' as u32, 0, 0)));
        zbus::block_on(engine.enable());
        assert!(
            !adapter
                .lock()
                .unwrap()
                .process_key_event('i' as u32, 0, 0)
                .handled
        );
    }

    /// Broker-backed tests share the process-wide broker socket variable, so
    /// they must not overlap even when tests run on many threads.
    static BROKER_LOCK: Mutex<()> = Mutex::new(());

    const BROKER_CONFIG: &str =
        "[settings]\ncompatibility_mode = \"tracked-focus\"\nundo_chord = \"Ctrl+Z\"\n\
         [[expansion]]\ntrigger = \":ok\"\nreplacement = \"\"\n\
         [expansion.command]\naction = \"status\"\ntimeout_ms = 5000\n";

    /// Serve exactly one broker request on `socket`, answering with `stdout`
    /// after `delay`. Returns the action id the engine asked for.
    fn fake_broker(
        socket: std::path::PathBuf,
        stdout: &'static str,
        delay: Duration,
    ) -> (
        std::thread::JoinHandle<Result<String, String>>,
        mpsc::Receiver<()>,
    ) {
        use std::io::{BufRead, Write};
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let (request_sender, request_receiver) = mpsc::channel();
        let broker = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let (stream, _) = loop {
                match listener.accept() {
                    Ok(accepted) => break accepted,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if std::time::Instant::now() >= deadline {
                            return Err("no broker request arrived within 10 seconds".into());
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => return Err(format!("broker accept failed: {error}")),
                }
            };
            let mut request = String::new();
            std::io::BufReader::new(stream.try_clone().map_err(|error| error.to_string())?)
                .read_line(&mut request)
                .map_err(|error| error.to_string())?;
            let _ = request_sender.send(());
            std::thread::sleep(delay);
            let response = serde_json::json!({ "Success": {
                "exit_code": 0, "stdout": stdout, "stderr": "",
                "stdout_truncated": false, "stderr_truncated": false, "duration_ms": 1,
            }});
            let mut stream = stream;
            // Destroy/focus tests intentionally close the client while the
            // broker is working; a broken pipe is expected there and is not
            // evidence that the request failed to reach the fake broker.
            let _ = writeln!(stream, "{response}");
            let request: serde_json::Value =
                serde_json::from_str(&request).map_err(|error| error.to_string())?;
            Ok(request["action_id"].as_str().unwrap_or_default().to_owned())
        });
        (broker, request_receiver)
    }

    /// A broker answering one request, with the socket variable pointing at
    /// it for the lifetime of the value.
    struct BrokerFixture {
        _guard: std::sync::MutexGuard<'static, ()>,
        root: std::path::PathBuf,
        previous_socket: Option<std::ffi::OsString>,
        broker: Option<std::thread::JoinHandle<Result<String, String>>>,
        request_received: mpsc::Receiver<()>,
    }

    impl BrokerFixture {
        fn start(name: &str, stdout: &'static str, delay: Duration) -> Self {
            let guard = BROKER_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let root = wayexpand_core::short_temp_dir()
                .join(format!("wayexpand-ibus-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let socket = root.join("broker.sock");
            let previous_socket = std::env::var_os("WAYEXPAND_ACTION_BROKER_SOCKET");
            std::env::set_var("WAYEXPAND_ACTION_BROKER_SOCKET", &socket);
            let (broker, request_received) = fake_broker(socket, stdout, delay);
            Self {
                _guard: guard,
                root,
                previous_socket,
                broker: Some(broker),
                request_received,
            }
        }

        /// Wait until an action is actually in flight before changing the
        /// input-context state under test.
        fn wait_for_request(&self) {
            self.request_received
                .recv_timeout(Duration::from_secs(10))
                .expect("fake broker did not receive a request before the test changed focus");
        }

        /// Wait until the broker has answered; returns the requested action.
        fn answered(&mut self) -> String {
            self.broker
                .take()
                .unwrap()
                .join()
                .expect("fake broker thread panicked")
                .expect("fake broker did not receive and answer an action")
        }
    }

    impl Drop for BrokerFixture {
        fn drop(&mut self) {
            match self.previous_socket.take() {
                Some(value) => std::env::set_var("WAYEXPAND_ACTION_BROKER_SOCKET", value),
                None => std::env::remove_var("WAYEXPAND_ACTION_BROKER_SOCKET"),
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// The real factory, completion pump, and engine objects behind a
    /// peer-to-peer D-Bus connection, with a client that records every
    /// `CommitText` it receives.
    struct Harness {
        client: Connection,
        engine: OwnedObjectPath,
        gnome_focus: Arc<Mutex<Option<WindowContext>>>,
        commits: mpsc::Receiver<String>,
        deletions: mpsc::Receiver<u32>,
        instances: Instances,
        telemetry: Arc<IbusTelemetry>,
        connection_slot: Arc<Mutex<Option<Connection>>>,
        profiles: ProfileRouting,
        completion_pump: Option<std::thread::JoinHandle<()>>,
        message_reader: Option<std::thread::JoinHandle<()>>,
    }

    impl Harness {
        /// A retired result is its own output category: nothing emitted and
        /// nothing recorded as emitted or uncertain (it was not refused by a
        /// safety check either; it simply no longer applied).
        fn assert_retired_without_output(&self) {
            let status = self.telemetry.snapshot();
            assert!(
                status.recent_outputs.is_empty(),
                "{:?}",
                status.recent_outputs
            );
            assert_eq!(status.last_transaction_id, None);
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            // The test server owns Factory, and Factory owns this slot. Clear
            // the connection to break that test-only Arc cycle and let its
            // D-Bus objects drop so the pump and client reader can terminate.
            if let Ok(mut slot) = self.connection_slot.lock() {
                slot.take();
            }
            if let Ok(mut instances) = self.instances.lock() {
                instances.clear();
            }
            if let Some(pump) = self.completion_pump.take() {
                let _ = pump.join();
            }
            if let Some(reader) = self.message_reader.take() {
                let _ = reader.join();
            }
        }
    }

    impl Harness {
        fn start(config: &str) -> Self {
            let config: Config = toml::from_str(config).unwrap();
            let policy = Arc::new(OrganizationPolicy::default());
            let connection_slot = Arc::new(Mutex::new(None));
            let instances: Instances = Arc::new(Mutex::new(HashMap::new()));
            let telemetry = Arc::new(IbusTelemetry::new());
            let (completion_sender, completion_receiver) = mpsc::channel();
            let gnome_focus = Arc::new(Mutex::new(None));
            let validated_config = Arc::new(Mutex::new(
                validate_config_for_policy(&config, &policy).unwrap(),
            ));
            let profiles = ProfileRouting::new(Arc::clone(&validated_config));
            let factory = Factory {
                connection: Arc::clone(&connection_slot),
                validated_config,
                config_generation: Arc::new(AtomicU64::new(1)),
                evdev_fallback_ready: Arc::new(crate::EvdevFallbackReadiness::new(Arc::new(
                    AtomicU64::new(1),
                ))),
                policy,
                instances: Arc::clone(&instances),
                next_id: AtomicU64::new(1),
                completions: completion_sender,
                telemetry: Some(Arc::clone(&telemetry)),
                gnome_focus: Arc::clone(&gnome_focus),
                profiles: profiles.clone(),
            };
            let (server_stream, client_stream) = std::os::unix::net::UnixStream::pair().unwrap();
            let server = std::thread::spawn(move || {
                Builder::async_io_unix_stream(server_stream)
                    .server(zbus::Guid::generate())
                    .unwrap()
                    .p2p()
                    .serve_at(FACTORY_PATH, factory)
                    .unwrap()
                    .build()
                    .unwrap()
            });
            let client = Builder::async_io_unix_stream(client_stream)
                .p2p()
                .build()
                .unwrap();
            let server = server.join().unwrap();
            *connection_slot.lock().unwrap() = Some(server);
            let completion_pump = {
                let instances = Arc::clone(&instances);
                let connection = Arc::clone(&connection_slot);
                std::thread::spawn(move || {
                    run_completion_pump(completion_receiver, instances, connection)
                })
            };
            let (commit_sender, commits) = mpsc::channel();
            let (deletion_sender, deletions) = mpsc::channel();
            let messages = zbus::blocking::MessageIterator::from(&client);
            let message_reader = std::thread::spawn(move || {
                for message in messages.flatten() {
                    match message.header().member().map(|member| member.as_str()) {
                        Some("CommitText") => {
                            let (text,): (OwnedValue,) = message.body().deserialize().unwrap();
                            let _ = commit_sender.send(ibus_text_string(&text).unwrap());
                        }
                        Some("DeleteSurroundingText") => {
                            let (_, nchars): (i32, u32) = message.body().deserialize().unwrap();
                            let _ = deletion_sender.send(nchars);
                        }
                        _ => {}
                    }
                }
            });
            let engine: OwnedObjectPath = client
                .call_method(
                    None::<&str>,
                    FACTORY_PATH,
                    Some("org.freedesktop.IBus.Factory"),
                    "CreateEngine",
                    &("wayexpand",),
                )
                .unwrap()
                .body()
                .deserialize()
                .unwrap();
            Self {
                client,
                engine,
                gnome_focus,
                commits,
                deletions,
                instances,
                telemetry,
                connection_slot,
                profiles,
                completion_pump: Some(completion_pump),
                message_reader: Some(message_reader),
            }
        }

        fn call<B>(&self, method: &str, body: &B) -> zbus::Message
        where
            B: zbus::export::serde::Serialize + zbus::zvariant::DynamicType,
        {
            self.call_on(&self.engine, method, body)
        }

        fn call_on<B>(&self, engine: &OwnedObjectPath, method: &str, body: &B) -> zbus::Message
        where
            B: zbus::export::serde::Serialize + zbus::zvariant::DynamicType,
        {
            self.client
                .call_method(
                    None::<&str>,
                    engine.as_str(),
                    Some("org.freedesktop.IBus.Engine"),
                    method,
                    body,
                )
                .unwrap()
        }

        /// Set the content type the way ibus-daemon does: through the
        /// engine's write-only `ContentType` property.
        fn set_content_type(&self, purpose: u32, hints: u32) -> zbus::Message {
            self.client
                .call_method(
                    None::<&str>,
                    self.engine.as_str(),
                    Some("org.freedesktop.DBus.Properties"),
                    "Set",
                    &(
                        "org.freedesktop.IBus.Engine",
                        "ContentType",
                        Value::from((purpose, hints)),
                    ),
                )
                .unwrap()
        }

        fn introspect(&self) -> String {
            self.client
                .call_method(
                    None::<&str>,
                    self.engine.as_str(),
                    Some("org.freedesktop.DBus.Introspectable"),
                    "Introspect",
                    &(),
                )
                .unwrap()
                .body()
                .deserialize()
                .unwrap()
        }

        /// The sequence ibus-daemon sends when an ordinary text field gains
        /// focus.
        fn focus_text_field(&self) {
            self.focus_text_field_on(&self.engine);
        }

        fn focus_text_field_on(&self, engine: &OwnedObjectPath) {
            self.call_on(engine, "FocusIn", &());
            self.call_on(engine, "Enable", &());
            self.call_on(
                engine,
                "SetCapabilities",
                &(crate::IBUS_CAP_SURROUNDING_TEXT,),
            );
            self.client
                .call_method(
                    None::<&str>,
                    engine.as_str(),
                    Some("org.freedesktop.DBus.Properties"),
                    "Set",
                    &(
                        "org.freedesktop.IBus.Engine",
                        "ContentType",
                        Value::from((0_u32, 0_u32)),
                    ),
                )
                .unwrap();
        }

        /// Report `before` as the text before the cursor, then press `key`.
        fn key(&self, key: char, before: &str) -> bool {
            self.key_on(&self.engine, key, before)
        }

        fn key_on(&self, engine: &OwnedObjectPath, key: char, before: &str) -> bool {
            let cursor = before.chars().count() as u32;
            self.call_on(
                engine,
                "SetSurroundingText",
                &(Value::from(ibus_text_value(before)), cursor, cursor),
            );
            self.call_on(engine, "ProcessKeyEvent", &(key as u32, 0_u32, 0_u32))
                .body()
                .deserialize()
                .unwrap()
        }

        fn create_engine(&self) -> OwnedObjectPath {
            self.client
                .call_method(
                    None::<&str>,
                    FACTORY_PATH,
                    Some("org.freedesktop.IBus.Factory"),
                    "CreateEngine",
                    &("wayexpand",),
                )
                .unwrap()
                .body()
                .deserialize()
                .unwrap()
        }

        /// Type `:ok`: `:` passes through, `o` and `k` are committed by the
        /// engine, and `k` queues the broker action.
        fn type_trigger(&self) {
            let handled: Vec<bool> = [(':', ""), ('o', ":"), ('k', ":o")]
                .into_iter()
                .map(|(key, before)| self.key(key, before))
                .collect();
            assert_eq!(handled, [false, true, true]);
        }

        /// Every commit received until `quiet` passes with nothing new.
        fn commits(&self, quiet: Duration) -> Vec<String> {
            let mut commits = Vec::new();
            while let Ok(text) = self.commits.recv_timeout(quiet) {
                commits.push(text);
            }
            commits
        }

        /// Wait for the correlated asynchronous result instead of treating a
        /// short quiet period after the trigger commits as proof that the
        /// completion pump has finished. Release-mode workspace tests can
        /// schedule the action worker later under load.
        fn commits_through(&self, expected: &str, timeout: Duration) -> Vec<String> {
            let deadline = std::time::Instant::now() + timeout;
            let mut commits = Vec::new();
            while std::time::Instant::now() < deadline {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                match self.commits.recv_timeout(remaining) {
                    Ok(text) => {
                        let matched = text == expected;
                        commits.push(text);
                        if matched {
                            commits.extend(self.commits.try_iter());
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            commits
        }
    }

    /// libibus declares `<property name='ContentType' type='(uu)'
    /// access='write' />` on `org.freedesktop.IBus.Engine`, and ibus-daemon
    /// sets it with `Properties.Set`. Pin that shape so capture cannot
    /// silently stay disabled again.
    #[test]
    fn content_type_is_the_write_only_property_ibus_daemon_sets() {
        let harness = Harness::start(BROKER_CONFIG);
        let xml = harness.introspect();
        assert!(
            xml.contains(r#"<property name="ContentType" type="(uu)" access="write""#),
            "engine introspection lacks IBus' ContentType property:\n{xml}"
        );
        assert!(!xml.contains(r#"name="SetContentType""#));
        harness.set_content_type(0, 0);
    }

    #[test]
    fn repeated_context_create_and_destroy_returns_registry_to_baseline() {
        let harness = Harness::start(BROKER_CONFIG);
        for _ in 0..12 {
            let path: OwnedObjectPath = harness
                .client
                .call_method(
                    None::<&str>,
                    FACTORY_PATH,
                    Some("org.freedesktop.IBus.Factory"),
                    "CreateEngine",
                    &("wayexpand",),
                )
                .unwrap()
                .body()
                .deserialize()
                .unwrap();
            assert_eq!(harness.instances.lock().unwrap().len(), 2);
            harness
                .call_on(&path, "Destroy", &())
                .body()
                .deserialize::<()>()
                .expect("Destroy reply");
            assert_eq!(harness.instances.lock().unwrap().len(), 1);
        }
        let status = harness.telemetry.snapshot();
        assert_eq!(status.engines, 1);
        assert_eq!(status.context_limit, MAX_IBUS_ENGINE_INSTANCES as u64);
    }

    #[test]
    fn focus_in_binds_forms_to_the_factory_input_context_path() {
        let harness = Harness::start(
            "[settings]\ncompatibility_mode = 'tracked-focus'\n\n[[expansion]]\ntrigger = ':incident'\nreplacement = 'Incident {{field:hostname}}'\n",
        );
        assert_eq!(
            harness.instances.lock().unwrap()[&harness.engine]
                .adapter
                .lock()
                .unwrap()
                .engine()
                .compatibility_mode(),
            wayexpand_core::CompatibilityMode::TrackedFocus
        );
        harness.focus_text_field();
        let instances = harness.instances.lock().unwrap();
        let instance = instances.get(&harness.engine).expect("created IBus engine");
        let adapter = instance.adapter.lock().unwrap();
        let context = adapter
            .engine()
            .current_window()
            .expect("focused input context identity");
        assert_eq!(
            context.instance_id.as_deref(),
            Some(format!("ibus-context:{}", harness.engine.as_str()).as_str())
        );
        assert_eq!(
            adapter.engine().form_replacement_guarantee(),
            ReplacementGuarantee::VerifiedSurroundingText
        );
    }

    /// WX-1229B-04: a completion revalidates the application identity
    /// before it is routed. A tracker that lost focus while a command ran
    /// pauses the assigned context instead of leaving its old profile.
    #[test]
    fn a_completion_revalidates_application_identity_before_routing() {
        let harness = Harness::start(
            "[settings]\ncompatibility_mode = 'tracked-focus'\n\
             [[expansion]]\ntrigger = ';ok'\nreplacement = 'home'\n",
        );
        let work: Config = toml::from_str(
            "[settings]\ncompatibility_mode = 'tracked-focus'\n\
             [[expansion]]\ntrigger = ';ok'\nreplacement = 'work'\n",
        )
        .unwrap();
        let work = validate_config_for_policy(&work, &OrganizationPolicy::default()).unwrap();
        *harness.profiles.libraries.lock().unwrap() =
            Arc::new(crate::profiles::ProfileLibraries::for_tests(
                &[("org.example.work", "work")],
                &[("work", Some(work))],
            ));
        *harness.gnome_focus.lock().unwrap() = Some(WindowContext {
            app_id: Some("org.example.work".into()),
            title: None,
            instance_id: Some("w1".into()),
        });
        harness.focus_text_field();
        let profile_of = || {
            let instances = harness.instances.lock().unwrap();
            let adapter = instances[&harness.engine].adapter.lock().unwrap();
            (
                adapter.active_profile().map(str::to_owned),
                adapter.profile_pause(),
            )
        };
        assert_eq!(profile_of(), (Some("work".into()), None));

        // The tracker disconnects; no key or FocusOut arrives.
        *harness.gnome_focus.lock().unwrap() = None;
        dispatch_completion(
            &harness.engine,
            &harness.instances,
            &Arc::new(Mutex::new(None)),
        );
        // Paused: the engine refuses the stale completion.
        assert_eq!(
            profile_of().1,
            Some(crate::ProfilePause::UnknownApplication)
        );
    }

    /// WX-1230-06: the launcher's bus is its one listening socket, as a
    /// path or an abstract name; connected or foreign sockets do not count,
    /// and two listening sockets are ambiguous.
    #[test]
    fn the_launchers_bus_is_its_one_listening_socket() {
        let table = "Num       RefCount Protocol Flags    Type St Inode Path\n\
            0000000000000000: 00000002 00000000 00010000 0001 01 101 /home/u/.cache/ibus/dbus-AbC\n\
            0000000000000000: 00000003 00000000 00000000 0001 03 102\n\
            0000000000000000: 00000002 00000000 00010000 0001 01 103 @/tmp/dbus-other\n\
            0000000000000000: 00000002 00000000 00010000 0001 01 104 /run/user/1/with space\n\
            0000000000000000: 00000002 00000000 00010000 0001 01 105 /run/user/1/two  spaces\n";
        let mut bytes = table.as_bytes().to_vec();
        bytes.extend_from_slice(
            b"0000000000000000: 00000002 00000000 00010000 0001 01 106 /run/\xff\n",
        );
        let table = bytes.as_slice();
        let set = |inodes: &[&str]| inodes.iter().map(|inode| inode.to_string()).collect();
        assert_eq!(
            listening_address(table, &set(&["101", "102"])),
            Some(LauncherSocket::Path(
                b"/home/u/.cache/ibus/dbus-AbC".to_vec()
            ))
        );
        assert_eq!(
            listening_address(table, &set(&["103"])),
            Some(LauncherSocket::Abstract(b"/tmp/dbus-other".to_vec()))
        );
        assert_eq!(
            listening_address(table, &set(&["104"])),
            Some(LauncherSocket::Path(b"/run/user/1/with space".to_vec()))
        );
        assert_eq!(listening_address(table, &set(&["102"])), None);
        assert_eq!(listening_address(table, &set(&["999"])), None);
        assert_eq!(listening_address(table, &set(&["101", "103"])), None);
        // Repeated spaces and bytes that are not UTF-8 are kept exactly.
        assert_eq!(
            listening_address(table, &set(&["105"])),
            Some(LauncherSocket::Path(b"/run/user/1/two  spaces".to_vec()))
        );
        assert_eq!(
            listening_address(table, &set(&["106"])),
            Some(LauncherSocket::Path(b"/run/\xff".to_vec()))
        );
    }

    /// zbus is given the socket path itself, never an escaped string it
    /// would read literally: `@`, spaces and `%` reach the connect call
    /// unchanged.
    #[test]
    fn the_launchers_socket_reaches_zbus_unescaped() {
        use zbus::address::transport::{Transport, UnixSocket};
        let path = b"/home/jane@corp.example/a b+%41".to_vec();
        let address = LauncherSocket::Path(path.clone()).address();
        let Transport::Unix(unix) = address.transport() else {
            panic!("{address:?}");
        };
        assert_eq!(
            unix.path(),
            &UnixSocket::File(std::path::PathBuf::from(
                std::str::from_utf8(&path).unwrap()
            ))
        );
    }

    /// WX-1229D-01: the user's pause stops expansion in the IBus engine,
    /// including in a context whose application profile is (re)chosen while
    /// paused, lets keys through to the application, and lifts on resume.
    #[test]
    fn the_user_pause_stops_ibus_expansion_until_resumed() {
        let harness = Harness::start(
            "[settings]\ncompatibility_mode = 'tracked-focus'\n\
             [[expansion]]\ntrigger = ';ok'\nreplacement = 'home'\n",
        );
        let work: Config = toml::from_str(
            "[settings]\ncompatibility_mode = 'tracked-focus'\n\
             [[expansion]]\ntrigger = ';ok'\nreplacement = 'work'\n",
        )
        .unwrap();
        let work = validate_config_for_policy(&work, &OrganizationPolicy::default()).unwrap();
        *harness.profiles.libraries.lock().unwrap() =
            Arc::new(crate::profiles::ProfileLibraries::for_tests(
                &[("org.example.work", "work")],
                &[("work", Some(work))],
            ));
        *harness.gnome_focus.lock().unwrap() = Some(WindowContext {
            app_id: Some("org.example.work".into()),
            title: None,
            instance_id: Some("w1".into()),
        });
        harness.focus_text_field();
        let expand = || {
            let handled: Vec<bool> = [(';', ""), ('o', ";"), ('k', ";o")]
                .into_iter()
                .map(|(key, before)| harness.key_on(&harness.engine, key, before))
                .collect();
            (handled, harness.commits(Duration::from_millis(150)))
        };
        let paused_in_adapter = || {
            let instances = harness.instances.lock().unwrap();
            let adapter = instances[&harness.engine].adapter.lock().unwrap();
            adapter.user_paused()
        };

        harness.profiles.user_pause.set(true);
        let (handled, commits) = expand();
        assert!(handled.iter().all(|handled| !handled), "{handled:?}");
        assert!(commits.is_empty(), "{commits:?}");
        // The work profile was chosen for this context while paused; the
        // library choice did not clear the user's pause.
        assert!(paused_in_adapter());

        harness.profiles.user_pause.set(false);
        harness.call_on(&harness.engine, "Reset", &());
        let (_, commits) = expand();
        assert_eq!(
            commits.last().map(String::as_str),
            Some("work"),
            "{commits:?}"
        );
        assert!(!paused_in_adapter());
    }

    /// WX-1230-04: a pause recorded after a key's profile routing but
    /// before the key reaches the matcher still stops it, because the key is
    /// admitted and reads the pause with the adapter locked, just before
    /// matching. The same key without the pause expands.
    #[test]
    fn a_pause_between_routing_and_matching_stops_the_key() {
        let harness = Harness::start(
            "[settings]\ncompatibility_mode = 'tracked-focus'\n\
             [[expansion]]\ntrigger = ';ok'\nreplacement = 'home'\n",
        );
        harness.focus_text_field();
        let adapter = Arc::clone(&harness.instances.lock().unwrap()[&harness.engine].adapter);
        let last_key_after_routing = |pause: bool| {
            harness.call_on(&harness.engine, "Reset", &());
            harness.key_on(&harness.engine, ';', "");
            harness.key_on(&harness.engine, 'o', ";");
            harness.call_on(
                &harness.engine,
                "SetSurroundingText",
                &(Value::from(ibus_text_value(";o")), 2_u32, 2_u32),
            );
            // The key's routing runs while expansion is allowed ...
            assert!(harness.profiles.apply(&adapter, |_| {}));
            // ... and the pause changes before it is matched.
            if pause {
                harness.profiles.user_pause.change(true);
            }
            let mut adapter = adapter.lock().unwrap();
            let admission = harness.profiles.admit_output(&mut adapter);
            assert_eq!(harness.profiles.user_pause.in_flight(), 1);
            let result = adapter.process_key_event('k' as u32, 0, 0);
            if !result.actions.is_empty() {
                // Settle the edit as the key path would after emitting it.
                adapter.output_succeeded_after(None);
            }
            drop(admission);
            assert_eq!(harness.profiles.user_pause.in_flight(), 0);
            result
        };
        let unpaused = last_key_after_routing(false);
        assert!(
            !unpaused.actions.is_empty(),
            "the control case did not expand"
        );
        let paused = last_key_after_routing(true);
        assert!(!paused.handled);
        assert!(paused.actions.is_empty(), "{:?}", paused.actions);
    }

    /// WX-1230B-01: a profile generation or a primary library (with the
    /// installation's safety settings) published after a key's routing
    /// makes the adapter stale at admission, so the key is routed again
    /// instead of being matched against what it was routed with.
    #[test]
    fn a_publication_between_routing_and_admission_is_caught_at_admission() {
        let text = "[settings]\ncompatibility_mode = 'tracked-focus'\n\
                    [[expansion]]\ntrigger = ';ok'\nreplacement = 'home'\n";
        let harness = Harness::start(text);
        harness.focus_text_field();
        let adapter = Arc::clone(&harness.instances.lock().unwrap()[&harness.engine].adapter);
        let current = || {
            let adapter = adapter.lock().unwrap();
            harness.profiles.adapter_is_current(&adapter)
        };
        assert!(harness.profiles.apply(&adapter, |_| {}));
        assert!(current());

        // A new profile generation is published after routing.
        let mut libraries = crate::profiles::ProfileLibraries::for_tests(&[], &[]);
        libraries.generation = 7;
        *harness.profiles.libraries.lock().unwrap() = Arc::new(libraries);
        assert!(!current());
        assert!(harness.profiles.apply(&adapter, |_| {}));
        assert!(current());

        // A new primary library is published after routing.
        let config: Config = toml::from_str(text).unwrap();
        let replacement =
            validate_config_for_policy(&config, &OrganizationPolicy::default()).unwrap();
        let primary = harness.profiles.primary.as_ref().unwrap();
        *primary.lock().unwrap() = replacement;
        assert!(!current());
        assert!(harness.profiles.apply(&adapter, |_| {}));
        assert!(current());

        // A slot held at the moment (a publication in progress, or another
        // context routing) is not current either, but busy, not stale: the
        // key path tries again without spending a routing.
        let currency = || {
            let adapter = adapter.lock().unwrap();
            harness.profiles.adapter_currency(&adapter)
        };
        let held = primary.lock().unwrap();
        assert!(!current());
        assert_eq!(currency(), crate::profiles::Currency::Busy);
        drop(held);
        let held = harness.profiles.libraries.lock().unwrap();
        assert_eq!(currency(), crate::profiles::Currency::Busy);
        drop(held);
        assert_eq!(currency(), crate::profiles::Currency::Current);

        // The real key path routes again and expands from what is current.
        harness.call_on(&harness.engine, "Reset", &());
        for (key, before) in [(';', ""), ('o', ";"), ('k', ";o")] {
            harness.key_on(&harness.engine, key, before);
        }
        assert_eq!(
            harness
                .commits(Duration::from_millis(150))
                .last()
                .map(String::as_str),
            Some("home")
        );
    }

    /// WX-1229-02: each IBus context serves its focused application's
    /// profile. The same trigger expands from the assigned profile, from
    /// the primary library for an unassigned application, and not at all
    /// for an unknown application or an unavailable profile.
    #[test]
    fn ibus_contexts_serve_the_profile_assigned_to_their_application() {
        let harness = Harness::start(
            "[settings]\ncompatibility_mode = 'tracked-focus'\n\
             [[expansion]]\ntrigger = ';ok'\nreplacement = 'home'\n",
        );
        let work: Config = toml::from_str(
            "[settings]\ncompatibility_mode = 'tracked-focus'\n\
             [[expansion]]\ntrigger = ';ok'\nreplacement = 'work'\n",
        )
        .unwrap();
        let work = validate_config_for_policy(&work, &OrganizationPolicy::default()).unwrap();
        *harness.profiles.libraries.lock().unwrap() =
            Arc::new(crate::profiles::ProfileLibraries::for_tests(
                &[
                    ("org.example.work", "work"),
                    ("org.example.broken", "broken"),
                ],
                &[("work", Some(work)), ("broken", None)],
            ));
        let window = |app: Option<&str>, instance: &str| WindowContext {
            app_id: app.map(str::to_owned),
            title: None,
            instance_id: Some(instance.into()),
        };
        let expand = |engine: &OwnedObjectPath| {
            let handled: Vec<bool> = [(';', ""), ('o', ";"), ('k', ";o")]
                .into_iter()
                .map(|(key, before)| harness.key_on(engine, key, before))
                .collect();
            (handled, harness.commits(Duration::from_millis(150)))
        };
        let profile_of = |engine: &OwnedObjectPath| {
            let instances = harness.instances.lock().unwrap();
            let adapter = instances[engine].adapter.lock().unwrap();
            (
                adapter.active_profile().map(str::to_owned),
                adapter.profile_pause(),
            )
        };

        *harness.gnome_focus.lock().unwrap() = Some(window(Some("org.example.work"), "w1"));
        harness.focus_text_field();
        let (_, commits) = expand(&harness.engine);
        assert_eq!(
            commits.last().map(String::as_str),
            Some("work"),
            "{commits:?}"
        );
        assert_eq!(profile_of(&harness.engine), (Some("work".into()), None));

        // Another application in a second context gets the primary library
        // while the first context keeps its profile.
        let mail = harness.create_engine();
        harness.call_on(&harness.engine, "FocusOut", &());
        *harness.gnome_focus.lock().unwrap() = Some(window(Some("org.example.mail"), "w2"));
        harness.focus_text_field_on(&mail);
        let (_, commits) = expand(&mail);
        assert_eq!(
            commits.last().map(String::as_str),
            Some("home"),
            "{commits:?}"
        );
        assert_eq!(profile_of(&mail), (None, None));
        assert_eq!(profile_of(&harness.engine).0.as_deref(), Some("work"));

        // Switching the same context to the work application switches its
        // library; the next trigger uses the work profile.
        harness.call_on(&mail, "FocusOut", &());
        *harness.gnome_focus.lock().unwrap() = Some(window(Some("org.example.work"), "w3"));
        harness.focus_text_field_on(&mail);
        let (_, commits) = expand(&mail);
        assert_eq!(
            commits.last().map(String::as_str),
            Some("work"),
            "{commits:?}"
        );

        // Unknown application and unavailable profile: keys pass through.
        for (focus, reason) in [
            (None, crate::ProfilePause::UnknownApplication),
            (
                Some(window(Some("org.example.broken"), "w4")),
                crate::ProfilePause::ProfileUnavailable,
            ),
            (
                Some(window(None, "w5")),
                crate::ProfilePause::UnknownApplication,
            ),
        ] {
            harness.call_on(&mail, "FocusOut", &());
            *harness.gnome_focus.lock().unwrap() = focus;
            harness.focus_text_field_on(&mail);
            let (handled, commits) = expand(&mail);
            assert_eq!(handled, [false, false, false], "{reason:?}");
            assert!(commits.is_empty(), "{reason:?}: {commits:?}");
            assert_eq!(profile_of(&mail).1, Some(reason));
        }

        // Back to an unassigned application: the primary library resumes.
        harness.call_on(&mail, "FocusOut", &());
        *harness.gnome_focus.lock().unwrap() = Some(window(Some("org.example.mail"), "w6"));
        harness.focus_text_field_on(&mail);
        let (_, commits) = expand(&mail);
        assert_eq!(
            commits.last().map(String::as_str),
            Some("home"),
            "{commits:?}"
        );
        assert_eq!(profile_of(&mail), (None, None));
    }

    #[test]
    fn app_filtered_expansion_is_bound_to_each_ibus_context_across_focus_changes() {
        let harness = Harness::start(
            "[settings]\ncompatibility_mode = 'tracked-focus'\n\
             [[expansion]]\ntrigger = ';ok'\nreplacement = 'editor'\n\
             app_filter = ['app_id_exact:org.gnome.TextEditor']\n",
        );
        let editor = WindowContext {
            app_id: Some("org.gnome.TextEditor".into()),
            title: None,
            instance_id: Some("mutter:editor-window".into()),
        };
        *harness.gnome_focus.lock().unwrap() = Some(editor.clone());
        harness.focus_text_field();

        let first_identity = harness.instances.lock().unwrap()[&harness.engine]
            .adapter
            .lock()
            .unwrap()
            .engine()
            .current_window()
            .unwrap()
            .instance_id
            .clone()
            .unwrap();
        assert_eq!(
            first_identity,
            format!("ibus-context:{}", harness.engine.as_str())
        );

        let second_engine = harness.create_engine();
        let terminal = WindowContext {
            app_id: Some("org.gnome.Terminal".into()),
            title: None,
            instance_id: Some("mutter:terminal-window".into()),
        };
        harness.call_on(&harness.engine, "FocusOut", &());
        *harness.gnome_focus.lock().unwrap() = Some(terminal.clone());
        harness.focus_text_field_on(&second_engine);

        let instances = harness.instances.lock().unwrap();
        let first_context = instances[&harness.engine]
            .adapter
            .lock()
            .unwrap()
            .engine()
            .current_window()
            .cloned();
        let second_context = instances[&second_engine]
            .adapter
            .lock()
            .unwrap()
            .engine()
            .current_window()
            .cloned()
            .expect("second IBus context should have its own target");
        drop(instances);
        assert!(first_context.is_none(), "FocusOut must clear context one");
        assert_eq!(second_context.app_id.as_deref(), Some("org.gnome.Terminal"));
        assert_eq!(
            second_context.instance_id.as_deref(),
            Some(format!("ibus-context:{}", second_engine.as_str()).as_str())
        );
        assert_ne!(
            second_context.instance_id.as_deref(),
            Some(first_identity.as_str()),
            "IBus context identities must remain isolated"
        );

        // An app-filtered trigger in the terminal is passed through; it must
        // not emit a deletion or replacement into that unrelated context.
        let terminal_handled = [(';', ""), ('o', ";"), ('k', ";o")]
            .into_iter()
            .map(|(key, before)| harness.key_on(&second_engine, key, before))
            .collect::<Vec<_>>();
        assert_eq!(terminal_handled, [false, true, true]);
        assert!(harness
            .deletions
            .recv_timeout(Duration::from_millis(100))
            .is_err());
        assert!(!harness
            .commits(Duration::from_millis(100))
            .iter()
            .any(|text| text == "editor"));

        // The same IBus context may later focus the allowed editor. A fresh
        // FocusIn binds the new tracker identity and permits the expansion.
        harness.call_on(&second_engine, "FocusOut", &());
        *harness.gnome_focus.lock().unwrap() = Some(editor.clone());
        harness.focus_text_field_on(&second_engine);
        let editor_handled = [(';', ""), ('o', ";"), ('k', ";o")]
            .into_iter()
            .map(|(key, before)| harness.key_on(&second_engine, key, before))
            .collect::<Vec<_>>();
        assert_eq!(editor_handled, [false, true, true]);
        assert_eq!(
            harness.deletions.recv_timeout(Duration::from_secs(2)),
            Ok(2)
        );
        let commits = harness.commits_through("editor", Duration::from_secs(2));
        assert!(
            commits.iter().any(|text| text == "editor"),
            "the allowed app-filtered result was not committed: {commits:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn form_completion_pump_delivers_after_the_origin_context_refocuses() {
        form_completion_pump_delivers_after_refocus(false);
    }

    /// WX-1230E-06: the helper can return while the original context is
    /// still unfocused; the result must wait for FocusIn and fresh text,
    /// not be drained (and refused) against the unfocused context.
    #[cfg(unix)]
    #[test]
    fn form_completion_pump_waits_when_the_form_returns_before_focus_in() {
        form_completion_pump_delivers_after_refocus(true);
    }

    #[cfg(unix)]
    fn form_completion_pump_delivers_after_refocus(return_before_focus_in: bool) {
        use std::os::unix::fs::PermissionsExt;

        let _env_lock = crate::FORM_HELPER_ENV_LOCK.lock().unwrap();
        let root = wayexpand_core::short_temp_dir().join(format!(
            "wayexpand-ibus-form-pump-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let helper = root.join("form-helper");
        let release = root.join("release");
        let script = format!(
            "#!/bin/sh\nwhile [ ! -e '{}' ]; do sleep 0.01; done\nprintf '%s' '{{\"field:hostname\":\"node-a\"}}'\n",
            release.display()
        );
        std::fs::write(&helper, script).unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();

        struct RestoreFormHelper {
            previous: Option<std::ffi::OsString>,
            root: std::path::PathBuf,
        }
        impl Drop for RestoreFormHelper {
            fn drop(&mut self) {
                if let Some(value) = self.previous.take() {
                    std::env::set_var("WAYEXPAND_FORM_HELPER", value);
                } else {
                    std::env::remove_var("WAYEXPAND_FORM_HELPER");
                }
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }
        let _restore_helper = RestoreFormHelper {
            previous: std::env::var_os("WAYEXPAND_FORM_HELPER"),
            root,
        };
        std::env::set_var("WAYEXPAND_FORM_HELPER", &helper);

        let harness = Harness::start(
            "[[expansion]]\ntrigger = ':incident'\nreplacement = 'Incident {{field:hostname}}'\n",
        );
        harness.focus_text_field();
        let mut before = String::new();
        for character in ":incident".chars() {
            harness.key(character, &before);
            before.push(character);
        }
        harness.instances.lock().unwrap()[&harness.engine]
            .adapter
            .lock()
            .unwrap()
            .engine_mut()
            .set_compatibility_mode(wayexpand_core::CompatibilityMode::TrackedFocus);

        // Hold the helper open while its IBus context loses and regains focus.
        // This exercises the real completion pump, not just adapter polling.
        harness.call("FocusOut", &());
        if return_before_focus_in {
            std::fs::write(&release, "ready").unwrap();
            let unfocused = harness.commits(Duration::from_millis(150));
            assert!(
                !unfocused.iter().any(|text| text == "Incident node-a"),
                "nothing may be emitted while the origin is unfocused: {unfocused:?}"
            );
            harness.focus_text_field();
        } else {
            harness.focus_text_field();
            std::fs::write(&release, "ready").unwrap();
        }

        // Some clients answer RequireSurroundingText after the form helper
        // exits, not as part of FocusIn. The completion must stay queued until
        // that answer arrives instead of being dropped on the empty model.
        let early = harness.commits(Duration::from_millis(100));
        assert!(
            !early.iter().any(|text| text == "Incident node-a"),
            "the completion must wait for restored surrounding text: {early:?}"
        );

        let cursor = before.chars().count() as u32;
        harness.call(
            "SetSurroundingText",
            &(Value::from(ibus_text_value(&before)), cursor, cursor),
        );

        let commits = harness.commits(Duration::from_secs(2));
        assert!(
            commits.iter().any(|text| text == "Incident node-a"),
            "form result was not committed after refocus: {commits:?}"
        );
        assert_eq!(
            harness
                .deletions
                .recv_timeout(Duration::from_millis(100))
                .expect("form replacement must delete the original trigger"),
            ":incident".chars().count() as u32
        );
    }

    /// WX-1231G-10, through the real completion pump and bus: a form that is
    /// cancelled, killed or answers with malformed output inserts and
    /// deletes nothing, and does not keep the next form on that context from
    /// being delivered, exactly once.
    #[cfg(unix)]
    #[test]
    fn a_form_without_a_result_emits_nothing_and_the_next_one_is_delivered() {
        use std::os::unix::fs::PermissionsExt;

        struct Helper {
            previous: Option<std::ffi::OsString>,
            root: std::path::PathBuf,
        }
        impl Drop for Helper {
            fn drop(&mut self) {
                match self.previous.take() {
                    Some(value) => std::env::set_var("WAYEXPAND_FORM_HELPER", value),
                    None => std::env::remove_var("WAYEXPAND_FORM_HELPER"),
                }
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }
        let _env_lock = crate::FORM_HELPER_ENV_LOCK.lock().unwrap();
        let root = wayexpand_core::short_temp_dir().join(format!(
            "wayexpand-ibus-form-outcomes-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let _restore = Helper {
            previous: std::env::var_os("WAYEXPAND_FORM_HELPER"),
            root: root.clone(),
        };
        let helper = root.join("form-helper");
        let mode = root.join("mode");
        std::fs::write(
            &helper,
            format!(
                "#!/bin/sh\ncase \"$(cat '{}')\" in\nsubmit) printf '%s' '{{\"field:hostname\":\"node-a\"}}' ;;\ncancel) exit 1 ;;\nkilled) kill -9 $$ ;;\n*) printf 'not json' ;;\nesac\n",
                mode.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::env::set_var("WAYEXPAND_FORM_HELPER", &helper);

        let harness = Harness::start(
            "[settings]\ncompatibility_mode = 'tracked-focus'\n\n[[expansion]]\ntrigger = ':incident'\nreplacement = 'Incident {{field:hostname}}'\n",
        );
        for outcome in [
            "cancel",
            "submit",
            "malformed",
            "submit",
            "killed",
            "submit",
        ] {
            std::fs::write(&mode, outcome).unwrap();
            harness.focus_text_field();
            let mut before = String::new();
            for character in ":incident".chars() {
                harness.key(character, &before);
                before.push(character);
            }
            // The form window takes the focus and gives it back.
            harness.call("FocusOut", &());
            harness.focus_text_field();
            let cursor = before.chars().count() as u32;
            harness.call(
                "SetSurroundingText",
                &(Value::from(ibus_text_value(&before)), cursor, cursor),
            );
            let mut commits = if outcome == "submit" {
                harness.commits_through("Incident node-a", Duration::from_secs(10))
            } else {
                Vec::new()
            };
            // Anything after it would be a second delivery.
            commits.extend(harness.commits(Duration::from_millis(400)));
            commits.retain(|text| text.starts_with("Incident"));
            if outcome == "submit" {
                assert_eq!(commits, ["Incident node-a"]);
                assert_eq!(
                    harness.deletions.recv_timeout(Duration::from_millis(100)),
                    Ok(cursor)
                );
            } else {
                assert!(commits.is_empty(), "{outcome}: {commits:?}");
            }
            assert!(harness.deletions.try_recv().is_err(), "{outcome}");
            assert!(
                !harness.instances.lock().unwrap()[&harness.engine]
                    .adapter
                    .lock()
                    .unwrap()
                    .engine()
                    .is_form_open(),
                "{outcome}: form left open"
            );
        }
    }

    #[test]
    fn broker_result_reaches_the_ibus_client_through_the_completion_pump() {
        let mut broker =
            BrokerFixture::start("delivered", "from-broker", Duration::from_millis(150));
        let harness = Harness::start(BROKER_CONFIG);
        harness.focus_text_field();
        harness.type_trigger();
        assert_eq!(broker.answered(), "status");
        // Workspace tests start many subprocess-backed cases in parallel;
        // retain a finite bound and include content-free runtime state if the
        // command worker fails to deliver under runner contention.
        let commits = harness.commits_through("from-broker", Duration::from_secs(35));
        let engine_metrics = harness.instances.lock().unwrap()[&harness.engine]
            .adapter
            .lock()
            .unwrap()
            .engine()
            .command_metrics();
        assert_eq!(
            commits,
            ["o", "k", "from-broker"],
            "command metrics: {engine_metrics:?}; IBus telemetry: {:?}",
            harness.telemetry.snapshot()
        );
    }

    #[test]
    fn completion_after_destroy_is_dropped_without_output() {
        let mut broker =
            BrokerFixture::start("destroyed", "from-broker", Duration::from_millis(200));
        let harness = Harness::start(BROKER_CONFIG);
        harness.focus_text_field();
        harness.type_trigger();
        broker.wait_for_request();
        harness.call("Destroy", &());
        assert!(harness.instances.lock().unwrap().is_empty());
        broker.answered();
        assert_eq!(harness.commits(Duration::from_millis(500)), ["o", "k"]);
    }

    #[test]
    fn switching_to_a_password_field_discards_an_in_flight_result() {
        let mut broker = BrokerFixture::start("to-password", "from-broker", Duration::from_secs(1));
        let harness = Harness::start(BROKER_CONFIG);
        harness.focus_text_field();
        harness.type_trigger();
        broker.wait_for_request();
        harness.set_content_type(8, 0);
        broker.answered();
        assert_eq!(harness.commits(Duration::from_millis(500)), ["o", "k"]);
    }

    /// A ContentType write and the key after it are applied in arrival
    /// order even when the client sends both without waiting for a reply,
    /// as ibus-daemon does on FocusIn. Each round leaves `:` typed in a text
    /// field, then queues "this is a password field" and `x`: had `x` been
    /// handled first, `:x` would expand. The control at the end shows the
    /// same keys expand in a text field, so a reordering would be seen.
    #[test]
    fn a_queued_content_type_applies_before_the_next_key() {
        let harness = Harness::start(
            "[settings]\ncompatibility_mode = \"tracked-focus\"\n\
             [[expansion]]\ntrigger = \":x\"\nreplacement = \"ok\"\n",
        );
        harness.focus_text_field();
        let queued = |message: zbus::Message| {
            zbus::block_on(harness.client.inner().send(&message)).unwrap();
        };
        for _ in 0..100 {
            harness.set_content_type(0, 0);
            harness.call("Reset", &());
            assert!(!harness.key(':', ""));
            harness.call(
                "SetSurroundingText",
                &(Value::from(ibus_text_value(":")), 1_u32, 1_u32),
            );
            queued(
                zbus::Message::method_call(harness.engine.as_str(), "Set")
                    .unwrap()
                    .interface("org.freedesktop.DBus.Properties")
                    .unwrap()
                    .build(&(
                        "org.freedesktop.IBus.Engine",
                        "ContentType",
                        Value::from((8_u32, 0_u32)),
                    ))
                    .unwrap(),
            );
            queued(
                zbus::Message::method_call(harness.engine.as_str(), "ProcessKeyEvent")
                    .unwrap()
                    .interface("org.freedesktop.IBus.Engine")
                    .unwrap()
                    .build(&('x' as u32, 0_u32, 0_u32))
                    .unwrap(),
            );
        }
        // An ordered round trip: everything queued before it has run.
        harness.set_content_type(0, 0);
        assert!(harness.commits(Duration::from_millis(300)).is_empty());

        harness.call("Reset", &());
        assert!(!harness.key(':', ""));
        harness.key('x', ":");
        assert!(!harness.commits(Duration::from_millis(500)).is_empty());
    }

    /// The sequence captured from ibus-daemon 1.5.34 when focus returns to a
    /// field whose content type equals the last one it set: FocusOut,
    /// FocusIn and SetCapabilities, with no ContentType property write.
    #[test]
    fn refocus_to_a_field_of_the_same_type_keeps_capture_enabled() {
        // This test only checks that the trigger remains capturable after the
        // focus lifecycle. Keep it snippet-only: broker fixtures temporarily
        // set a process-wide socket override, and an unrelated command-backed
        // test could otherwise race with their one-request fake broker.
        let harness = Harness::start(
            "[settings]\ncompatibility_mode = \"tracked-focus\"\n\
             [[expansion]]\ntrigger = \":ok\"\nreplacement = \"ok\"\n",
        );
        harness.focus_text_field();
        harness.call("FocusOut", &());
        harness.call("FocusIn", &());
        harness.call("SetCapabilities", &(crate::IBUS_CAP_SURROUNDING_TEXT,));
        harness.type_trigger();
    }

    /// Telemetry explains both outcomes seen on a real desktop: an editor
    /// that reports its text expands, and a terminal-like client that
    /// reports only empty text is refused with a specific reason.
    #[test]
    fn telemetry_distinguishes_expanding_fields_from_terminal_like_fields() {
        let harness = Harness::start(
            "[settings]\ncompatibility_mode = 'tracked-focus'\n\n[[expansion]]\ntrigger = ';ok'\nreplacement = 'done'\n",
        );
        harness.focus_text_field();
        assert!(!harness.key(';', ""));
        assert!(harness.key('o', ";"));
        assert!(harness.key('k', ";o"));
        assert_eq!(
            harness.deletions.recv_timeout(Duration::from_secs(2)),
            Ok(2)
        );
        let editor = harness.telemetry.snapshot().recent_fields.pop().unwrap();
        assert_eq!(editor.expansions, 1);
        assert_eq!(editor.content_type, telemetry::IbusContentTypeState::Normal);
        assert_eq!(
            crate::IbusFieldVerdict::of(&editor),
            crate::IbusFieldVerdict::OutputEmittedUnverified
        );

        // A terminal: same content type (IBus does not set it again), one
        // empty surrounding-text report, then keys with no further reports.
        harness.call("FocusOut", &());
        harness.call("FocusIn", &());
        harness.call("SetCapabilities", &(crate::IBUS_CAP_SURROUNDING_TEXT,));
        harness.call(
            "SetSurroundingText",
            &(Value::from(ibus_text_value("")), 0_u32, 0_u32),
        );
        for key in [';', 'o', 'k'] {
            harness.call("ProcessKeyEvent", &(key as u32, 0_u32, 0_u32));
        }
        let status = harness.telemetry.snapshot();
        let terminal = status.recent_fields.last().unwrap();
        assert_eq!(terminal.expansions, 0);
        assert_eq!(terminal.refusals.surrounding_text_empty, 1);
        assert_eq!(
            crate::IbusFieldVerdict::of(terminal),
            crate::IbusFieldVerdict::NoSurroundingText
        );
        assert_eq!(status.totals.expansions, 1);
        assert_eq!(status.engines, 1);
    }

    #[test]
    fn refocus_without_a_content_type_discards_an_in_flight_result() {
        let mut broker = BrokerFixture::start("refocus", "from-broker", Duration::from_millis(200));
        let harness = Harness::start(BROKER_CONFIG);
        harness.focus_text_field();
        harness.type_trigger();
        broker.wait_for_request();
        harness.call("FocusOut", &());
        harness.call("FocusIn", &());
        broker.answered();
        assert_eq!(harness.commits(Duration::from_millis(500)), ["o", "k"]);
    }

    /// WX-1229D-08: the generation admission order, driven step by step.
    /// A key is admitted under the library `apply` chose; a profile
    /// publication that lands while its command runs decides the result:
    /// a publication that changes this context's library (or makes its
    /// profile unavailable) retires it, and one that reuses the same
    /// library (unchanged sources) lets it through. `publish` swaps the
    /// libraries slot exactly as the loader does.
    fn publish_while_a_command_runs(
        name: &str,
        publish: impl FnOnce(&Harness),
    ) -> (Harness, BrokerFixture) {
        let broker = BrokerFixture::start(name, "from-broker", Duration::from_millis(300));
        let harness = Harness::start(BROKER_CONFIG);
        *harness.gnome_focus.lock().unwrap() = Some(WindowContext {
            app_id: Some("org.example.work".into()),
            title: None,
            instance_id: Some("w1".into()),
        });
        harness.focus_text_field();
        harness.type_trigger();
        broker.wait_for_request();
        publish(&harness);
        (harness, broker)
    }

    fn next_generation(
        harness: &Harness,
        assignments: &[(&str, &str)],
        libraries: &[(&str, Option<Arc<ValidatedConfig>>)],
    ) {
        let mut slot = harness.profiles.libraries.lock().unwrap();
        let mut next = crate::profiles::ProfileLibraries::for_tests(assignments, libraries);
        next.generation = slot.generation + 1;
        *slot = Arc::new(next);
    }

    #[test]
    fn a_publication_that_changes_the_library_retires_a_pending_result() {
        let (harness, mut broker) = publish_while_a_command_runs("republished", |harness| {
            let work: Config = toml::from_str(
                "[settings]\ncompatibility_mode = 'tracked-focus'\n\
                 [[expansion]]\ntrigger = ';w'\nreplacement = 'Work'\n",
            )
            .unwrap();
            let work = validate_config_for_policy(&work, &OrganizationPolicy::default()).unwrap();
            next_generation(
                harness,
                &[("org.example.work", "work")],
                &[("work", Some(work))],
            );
        });
        broker.answered();
        assert_eq!(harness.commits(Duration::from_millis(600)), ["o", "k"]);
        harness.assert_retired_without_output();
    }

    #[test]
    fn a_profile_that_becomes_unavailable_retires_a_pending_result() {
        let (harness, mut broker) = publish_while_a_command_runs("unavailable", |harness| {
            next_generation(harness, &[("org.example.work", "work")], &[("work", None)]);
        });
        broker.answered();
        assert_eq!(harness.commits(Duration::from_millis(600)), ["o", "k"]);
        harness.assert_retired_without_output();
        let instances = harness.instances.lock().unwrap();
        let adapter = instances[&harness.engine].adapter.lock().unwrap();
        assert_eq!(
            adapter.profile_pause(),
            Some(crate::ProfilePause::ProfileUnavailable)
        );
    }

    #[test]
    fn a_publication_that_reuses_the_library_keeps_a_pending_result() {
        // A new generation in which this application still gets the same
        // (primary) library: its admission is unaffected.
        let (harness, mut broker) = publish_while_a_command_runs("reused", |harness| {
            next_generation(
                harness,
                &[("org.example.other", "other")],
                &[("other", None)],
            );
        });
        assert_eq!(broker.answered(), "status");
        let commits = harness.commits_through("from-broker", Duration::from_secs(35));
        assert_eq!(
            commits.last().map(String::as_str),
            Some("from-broker"),
            "{commits:?}"
        );
        // Delivered: the one output category that records an emission. The
        // client can have the text before the engine has recorded it.
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut outputs = harness.telemetry.snapshot().recent_outputs;
        while outputs.is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
            outputs = harness.telemetry.snapshot().recent_outputs;
        }
        assert_eq!(
            outputs
                .iter()
                .map(|output| output.outcome.as_str())
                .collect::<Vec<_>>(),
            ["emitted-unverified"]
        );
    }

    #[test]
    fn typing_before_completion_discards_the_stale_result() {
        let mut broker =
            BrokerFixture::start("typing-on", "from-broker", Duration::from_millis(200));
        let harness = Harness::start(BROKER_CONFIG);
        harness.focus_text_field();
        harness.type_trigger();
        broker.wait_for_request();
        assert!(harness.key('x', ":ok"));
        broker.answered();
        assert_eq!(harness.commits(Duration::from_millis(500)), ["o", "k", "x"]);
    }

    /// An adapter holding a completed `:ok` command result, in a text field
    /// whose surrounding text confirms the trigger; not yet drained.
    fn completed_broker_result(name: &str) -> IbusEngineAdapter {
        let mut broker = BrokerFixture::start(name, "from-broker", Duration::from_millis(50));
        let config: Config = toml::from_str(BROKER_CONFIG).unwrap();
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap());
        adapter
            .engine_mut()
            .set_compatibility_mode(wayexpand_core::CompatibilityMode::TrackedFocus);
        let (sender, completion) = mpsc::channel();
        adapter.set_completion_notifier(Some(Arc::new(move || {
            let _ = sender.send(());
        })));
        adapter.focus_in();
        adapter.set_capabilities(crate::IBUS_CAP_SURROUNDING_TEXT);
        adapter.set_content_type(0, 0);
        for (key, before) in [(':', ""), ('o', ":"), ('k', ":o")] {
            let cursor = before.chars().count() as u32;
            adapter.set_surrounding_text(before, cursor, cursor);
            adapter.process_key_event(key as u32, 0, 0);
        }
        adapter.set_surrounding_text(":ok", 3, 3);
        broker.answered();
        completion.recv_timeout(Duration::from_secs(5)).unwrap();
        // The result is complete; the fixture (which holds a process-wide
        // guard) must go before the next one starts.
        drop(broker);
        adapter
    }

    /// WX-1229D-08: the four things that can become of a completed command
    /// result, told apart. Each starts from the same completed `:ok` result
    /// in a field whose surrounding text confirms the trigger:
    /// - delivered: emitted, recorded as emitted but unverified;
    /// - partial: emission failed midway, recorded as uncertain, never
    ///   retried, and matching stops until a new focus lifecycle;
    /// - refused: the field's text no longer confirms the trigger, so
    ///   nothing is emitted and the state says refused;
    /// - retired: the result no longer applies (here the context's profile
    ///   became unavailable), so nothing is emitted and nothing is recorded,
    ///   neither as an output nor as a refusal.
    #[test]
    fn completed_results_fall_into_four_distinct_output_categories() {
        use crate::{IbusExpansionOutcome as Outcome, IbusReplacementState as State};
        let completed = completed_broker_result;
        let drain = |adapter: &mut IbusEngineAdapter, fail: bool| {
            let mut emitted = Vec::new();
            let result = adapter.drain_completed_commands_with(|actions| {
                emitted.extend_from_slice(actions);
                if fail {
                    Err("commit signal failed")
                } else {
                    Ok(())
                }
            });
            (result, emitted)
        };

        let mut delivered = completed("category-delivered");
        let (result, emitted) = drain(&mut delivered, false);
        assert_eq!(result, Ok(1));
        assert!(emitted.contains(&IbusAction::CommitText("from-broker".into())));
        let delivered = (
            delivered.last_replacement_state(),
            delivered.last_expansion_outcome(),
        );
        assert_eq!(
            delivered,
            (Some(State::Emitted), Some(Outcome::EmittedUnverified))
        );

        let mut partial = completed("category-partial");
        let (result, emitted) = drain(&mut partial, true);
        assert_eq!(result, Err("commit signal failed"));
        assert!(!emitted.is_empty());
        assert_eq!(
            drain(&mut partial, false),
            (Ok(0), Vec::new()),
            "never retried"
        );
        let partial = (
            partial.last_replacement_state(),
            partial.last_expansion_outcome(),
        );
        assert_eq!(
            partial,
            (
                Some(State::PartialUnknown),
                Some(Outcome::UnknownPartialEmission)
            )
        );

        let mut refused = completed("category-refused");
        refused.set_surrounding_text("other", 5, 5);
        assert_eq!(drain(&mut refused, false), (Ok(0), Vec::new()));
        let refused = (
            refused.last_replacement_state(),
            refused.last_expansion_outcome(),
        );
        assert_eq!(refused, (Some(State::Refused), None));

        let mut retired = completed("category-retired");
        let before = retired.last_replacement_state();
        retired.apply_profile_choice(crate::ProfileChoice::Pause(
            crate::ProfilePause::ProfileUnavailable,
        ));
        assert_eq!(drain(&mut retired, false), (Ok(0), Vec::new()));
        let retired = (
            retired.last_replacement_state(),
            retired.last_expansion_outcome(),
        );
        assert_eq!(retired, (before, None));
        assert_ne!(retired.0, Some(State::Refused));

        let categories = [delivered, partial, refused, retired];
        for (index, category) in categories.iter().enumerate() {
            assert!(
                !categories[index + 1..].contains(category),
                "{categories:?}"
            );
        }
    }

    /// WX-1229D-08: a safety setting changed while the command ran applies
    /// to its result. Admission is checked again when the result is drained,
    /// so turning replacement off refuses it, emits nothing, and leaves the
    /// typed trigger in place.
    #[test]
    fn a_safety_setting_changed_during_a_command_refuses_its_result() {
        let mut adapter = completed_broker_result("safety-changed");
        adapter
            .engine_mut()
            .set_compatibility_mode(wayexpand_core::CompatibilityMode::Off);
        let mut emitted = Vec::new();
        let drained = adapter.drain_completed_commands_with(|actions| {
            emitted.extend_from_slice(actions);
            Ok::<(), &str>(())
        });
        assert_eq!(drained, Ok(0));
        assert!(emitted.is_empty(), "{emitted:?}");
        assert_eq!(adapter.last_expansion_outcome(), None);
    }

    #[test]
    fn failed_emission_after_delete_resets_without_recording_the_expansion() {
        // Fault injection: the delete was sent but the commit failed. The
        // engine must reset, must not record an undoable expansion, and must
        // not emit the result again.
        let mut broker =
            BrokerFixture::start("emit-fails", "from-broker", Duration::from_millis(50));
        let config: Config = toml::from_str(BROKER_CONFIG).unwrap();
        let mut adapter = IbusEngineAdapter::new(ExpansionEngine::new(config).unwrap());
        adapter
            .engine_mut()
            .set_compatibility_mode(wayexpand_core::CompatibilityMode::TrackedFocus);
        let (completed, completion) = mpsc::channel();
        adapter.set_completion_notifier(Some(Arc::new(move || {
            let _ = completed.send(());
        })));
        adapter.focus_in();
        adapter.set_capabilities(crate::IBUS_CAP_SURROUNDING_TEXT);
        adapter.set_content_type(0, 0);
        for (key, before) in [(':', ""), ('o', ":"), ('k', ":o")] {
            let cursor = before.chars().count() as u32;
            adapter.set_surrounding_text(before, cursor, cursor);
            adapter.process_key_event(key as u32, 0, 0);
        }
        broker.answered();
        completion.recv_timeout(Duration::from_secs(5)).unwrap();

        let mut attempted = Vec::new();
        let result = adapter.drain_completed_commands_with(|actions| {
            attempted.extend_from_slice(actions);
            Err("commit signal failed")
        });
        assert_eq!(result, Err("commit signal failed"));
        assert_eq!(
            attempted,
            [
                IbusAction::DeleteSurroundingText { nchars: 3 },
                IbusAction::CommitText("from-broker".into())
            ]
        );
        let undo = wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap();
        assert!(adapter.engine().prepare_undo(&undo).is_none());
        assert!(!adapter.process_key_event('x' as u32, 0, 0).handled);
        assert_eq!(
            adapter.drain_completed_commands_with(|_| Ok::<(), &str>(())),
            Ok(0)
        );
    }

    /// WX-1226F-02: a missing configuration watcher is tried again on a
    /// bounded schedule instead of leaving the engine polling until restart.
    #[test]
    fn a_missing_configuration_watcher_is_retried_on_a_schedule() {
        let start = Instant::now();
        let mut recovery = WatcherRecovery::new(false, start);
        let mut watcher: Option<u8> = None;
        let mut attempts = 0;
        // Not due yet: nothing is tried.
        assert!(!recovery.retry(&mut watcher, start, || {
            attempts += 1;
            Some(1)
        }));
        assert_eq!(attempts, 0);
        // Due, but the start fails again: the next attempt is scheduled.
        let due = start + WATCHER_RETRY_INTERVAL;
        assert!(!recovery.retry(&mut watcher, due, || {
            attempts += 1;
            None
        }));
        assert_eq!(attempts, 1);
        assert!(!recovery.retry(&mut watcher, due, || {
            attempts += 1;
            Some(1)
        }));
        assert_eq!(
            attempts, 1,
            "a failed attempt is not repeated before the interval"
        );
        // The next due attempt installs the watcher, and then nothing more.
        let next = due + WATCHER_RETRY_INTERVAL;
        assert!(recovery.retry(&mut watcher, next, || {
            attempts += 1;
            Some(1)
        }));
        assert_eq!(watcher, Some(1));
        assert!(
            !recovery.retry(&mut watcher, next + WATCHER_RETRY_INTERVAL * 10, || {
                attempts += 1;
                Some(2)
            })
        );
        assert_eq!((attempts, watcher), (2, Some(1)));
        // A watcher that started at once never retries.
        let mut started = WatcherRecovery::new(true, start);
        let mut present = Some(1);
        assert!(!started.retry(&mut present, start + WATCHER_RETRY_INTERVAL, || Some(2)));
    }

    /// A watcher that refuses the directories in `refuse`, like inotify at
    /// its watch limit.
    #[derive(Default)]
    struct LimitedWatcher {
        refuse: HashSet<PathBuf>,
        attempts: Vec<PathBuf>,
    }

    impl Watcher for LimitedWatcher {
        fn new<F: notify::EventHandler>(_: F, _: notify::Config) -> notify::Result<Self> {
            Ok(Self::default())
        }

        fn watch(&mut self, path: &std::path::Path, _: RecursiveMode) -> notify::Result<()> {
            self.attempts.push(path.to_path_buf());
            if self.refuse.contains(path) {
                Err(notify::Error::generic("watch limit reached"))
            } else {
                Ok(())
            }
        }

        fn unwatch(&mut self, _: &std::path::Path) -> notify::Result<()> {
            Ok(())
        }

        fn kind() -> notify::WatcherKind {
            notify::WatcherKind::NullWatcher
        }
    }

    fn temporary_directory(name: &str) -> PathBuf {
        let directory = wayexpand_core::short_temp_dir().join(format!(
            "wayexpand-ibus-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    /// WX-1226G-02: a layer directory whose watch failed was recorded as
    /// watched and never tried again, leaving it to the 30 s check for
    /// good. It is retried on the watcher schedule, the watcher reads as
    /// partial meanwhile, and success asks for a rescan.
    #[test]
    fn a_layer_directory_that_could_not_be_watched_is_retried() {
        let root = temporary_directory("layer-retry");
        let (user, pack) = (root.join("user"), root.join("pack"));
        std::fs::create_dir_all(&user).unwrap();
        std::fs::create_dir_all(&pack).unwrap();
        let directories = || vec![user.clone(), pack.clone()];
        let mut watcher = LimitedWatcher {
            refuse: HashSet::from([pack.clone()]),
            ..LimitedWatcher::default()
        };
        let mut layers = LayerWatches::default();
        let start = Instant::now();

        assert!(layers.update(&mut watcher, directories(), RecursiveMode::Recursive, start));
        assert!(!layers.complete(), "one directory is not watched");
        assert_eq!(watcher.attempts, directories());

        // Not before the retry interval: no repeated attempts or warnings.
        let soon = start + WATCHER_RETRY_INTERVAL / 2;
        assert!(!layers.update(&mut watcher, directories(), RecursiveMode::Recursive, soon));
        assert_eq!(watcher.attempts.len(), 2);

        // Due, still refused: tried once more and rescheduled.
        let due = start + WATCHER_RETRY_INTERVAL;
        assert!(!layers.update(&mut watcher, directories(), RecursiveMode::Recursive, due));
        assert_eq!(watcher.attempts.len(), 3);
        assert!(!layers.update(&mut watcher, directories(), RecursiveMode::Recursive, due));
        assert_eq!(watcher.attempts.len(), 3);

        // Resources are back: the next due attempt attaches it.
        watcher.refuse.clear();
        let next = due + WATCHER_RETRY_INTERVAL;
        assert!(layers.update(&mut watcher, directories(), RecursiveMode::Recursive, next));
        assert!(layers.complete());
        assert_eq!(watcher.attempts.last(), Some(&pack));
        assert!(!layers.update(
            &mut watcher,
            directories(),
            RecursiveMode::Recursive,
            next + WATCHER_RETRY_INTERVAL
        ));
        assert_eq!(watcher.attempts.len(), 4);

        // A refused directory that is removed no longer makes it partial.
        let mut layers = LayerWatches::default();
        watcher.refuse.insert(pack.clone());
        layers.update(&mut watcher, directories(), RecursiveMode::Recursive, start);
        assert!(!layers.complete());
        std::fs::remove_dir_all(&pack).unwrap();
        layers.update(&mut watcher, directories(), RecursiveMode::Recursive, start);
        assert!(layers.complete());
        let _ = std::fs::remove_dir_all(root);
    }

    /// A watched layer directory that is removed and recreated (a package
    /// upgrade can do that) lost its inotify watch with the old inode, so
    /// edits inside the new one waited for the 30 s check. It is watched
    /// again, and the new watch asks for a rescan.
    #[test]
    fn a_recreated_layer_directory_is_watched_again() {
        let root = temporary_directory("layer-recreated");
        let pack = root.join("pack");
        std::fs::create_dir_all(&pack).unwrap();
        let directories = || vec![pack.clone()];
        let mut watcher = LimitedWatcher::default();
        let mut layers = LayerWatches::default();
        let start = Instant::now();

        assert!(layers.update(&mut watcher, directories(), RecursiveMode::Recursive, start));
        assert!(!layers.update(&mut watcher, directories(), RecursiveMode::Recursive, start));
        assert_eq!(watcher.attempts.len(), 1);

        // Keep the old inode alive so the new directory cannot reuse it.
        let moved = root.join("pack.old");
        std::fs::rename(&pack, &moved).unwrap();
        std::fs::create_dir_all(&pack).unwrap();
        assert!(layers.update(&mut watcher, directories(), RecursiveMode::Recursive, start));
        assert_eq!(watcher.attempts, vec![pack.clone(), pack.clone()]);
        assert!(layers.complete());

        // Removed for good: forgotten, so a later directory is watched.
        std::fs::remove_dir_all(&pack).unwrap();
        assert!(!layers.update(&mut watcher, directories(), RecursiveMode::Recursive, start));
        std::fs::create_dir_all(&pack).unwrap();
        assert!(layers.update(&mut watcher, directories(), RecursiveMode::Recursive, start));
        assert_eq!(watcher.attempts.len(), 3);
        let _ = std::fs::remove_dir_all(root);
    }

    /// WX-1226G-03: an edit saved while the engine was between fallback
    /// checks and its watcher was missing produced no event. When the
    /// watcher attaches, the configuration is checked at once instead of
    /// after the next 30 s wait.
    #[test]
    fn a_recovered_watcher_asks_for_an_immediate_rescan() {
        let root = temporary_directory("watch-recovery");
        let directory = root.join("wayexpand");
        let path = directory.join("expansions.toml");
        let start = Instant::now();
        let mut watch = ConfigWatch::start(path.clone(), None, start);
        assert_eq!(watch.state(), ConfigWatcherState::Polling);

        // The snippet is saved while nothing is watched.
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(&path, "[[expansions]]\n").unwrap();
        assert!(!watch.attach(|| start), "not due yet");
        assert_eq!(watch.state(), ConfigWatcherState::Polling);

        assert!(
            watch.attach(|| start + WATCHER_RETRY_INTERVAL),
            "the configuration must be checked now, not after the 30 s wait"
        );
        assert_eq!(watch.state(), ConfigWatcherState::Active);
        // Nothing more to attach: the loop then waits for events.
        assert!(!watch.attach(|| start + WATCHER_RETRY_INTERVAL * 2));
        let _ = std::fs::remove_dir_all(root);
    }

    /// Wait up to 5 s for a watch event to mark the configuration dirty.
    fn becomes_dirty(watch: &ConfigWatch) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if watch.dirty.swap(false, Ordering::AcqRel) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// Wait until the watcher has raised no event for 300 ms (at most 5 s),
    /// so a negative check is not tripped by the trailing events (modify,
    /// close-write) of an earlier write.
    fn settles(watch: &ConfigWatch) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut quiet_since = Instant::now();
        while Instant::now() < deadline {
            if watch.dirty.swap(false, Ordering::AcqRel) {
                quiet_since = Instant::now();
            } else if quiet_since.elapsed() >= Duration::from_millis(300) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// A symlinked configuration (a dotfile manager's, say) was watched
    /// only in the link's directory, so an edit to the real file produced
    /// no event and waited for the 30 s check while the watcher read as
    /// active. The real file's directory is watched too, and after the link
    /// is re-pointed, the new one instead of the old.
    #[test]
    fn a_symlinked_configuration_is_watched_where_it_resolves() {
        let root = temporary_directory("symlinked-config");
        let (config, first, second) =
            (root.join("config"), root.join("first"), root.join("second"));
        for directory in [&config, &first, &second] {
            std::fs::create_dir_all(directory).unwrap();
        }
        std::fs::write(first.join("expansions.toml"), "one").unwrap();
        std::fs::write(second.join("expansions.toml"), "two").unwrap();
        let path = config.join("expansions.toml");
        std::os::unix::fs::symlink(first.join("expansions.toml"), &path).unwrap();

        let start = Instant::now();
        let mut watch = ConfigWatch::start(path.clone(), None, start);
        assert!(
            watch.attach(|| start),
            "the target directory was not watched"
        );
        assert_eq!(watch.state(), ConfigWatcherState::Active);
        assert!(!watch.attach(|| start));
        std::thread::sleep(Duration::from_millis(100));
        watch.dirty.store(false, Ordering::Release);

        std::fs::write(first.join("expansions.toml"), "one edited").unwrap();
        assert!(
            becomes_dirty(&watch),
            "an edit to the real file produced no event"
        );

        let staged = config.join("expansions.toml.new");
        std::os::unix::fs::symlink(second.join("expansions.toml"), &staged).unwrap();
        std::fs::rename(&staged, &path).unwrap();
        assert!(becomes_dirty(&watch), "the re-point produced no event");
        assert!(
            watch.attach(|| start),
            "the new target directory was not watched"
        );
        std::thread::sleep(Duration::from_millis(100));
        watch.dirty.store(false, Ordering::Release);

        std::fs::write(second.join("expansions.toml"), "two edited").unwrap();
        assert!(
            becomes_dirty(&watch),
            "an edit in the new target produced no event"
        );
        // The old target is no longer watched. The edit above can still be
        // delivering events; wait for quiet first.
        assert!(settles(&watch), "the watcher never went quiet");
        std::fs::write(first.join("expansions.toml"), "stale").unwrap();
        assert!(!becomes_dirty(&watch), "the old target is still watched");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A configuration in a directory reached through a symlinked parent is
    /// not watched twice.
    #[test]
    fn a_configuration_in_its_own_directory_needs_no_target_watch() {
        let root = temporary_directory("plain-config");
        let real = root.join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("expansions.toml"), "one").unwrap();
        std::os::unix::fs::symlink(&real, root.join("linked")).unwrap();
        assert!(symlink_target_directory(&real.join("expansions.toml")).is_empty());
        assert!(symlink_target_directory(&root.join("linked").join("expansions.toml")).is_empty());
        assert!(symlink_target_directory(&root.join("missing.toml")).is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_configuration_watcher_starts_once_its_directory_can_be_watched() {
        let root = wayexpand_core::short_temp_dir().join(format!(
            "wayexpand-ibus-watcher-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let directory = root.join("wayexpand");
        let path = directory.join("expansions.toml");
        let dirty = Arc::new(AtomicBool::new(false));
        let (wake, woken) = mpsc::sync_channel(1);
        // The directory does not exist yet, so nothing can be watched.
        assert!(start_config_watcher(&path, &dirty, &wake).is_none());

        std::fs::create_dir_all(&directory).unwrap();
        let watcher = start_config_watcher(&path, &dirty, &wake);
        assert!(watcher.is_some());
        std::fs::write(&path, "").unwrap();
        assert!(woken.recv_timeout(Duration::from_secs(10)).is_ok());
        assert!(dirty.load(Ordering::Acquire));
        drop(watcher);
        let _ = std::fs::remove_dir_all(root);
    }
}
