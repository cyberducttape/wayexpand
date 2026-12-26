//! Compositor-backed XKB layout state for raw evdev capture.
//!
//! KDE exposes the active XKB group and layout list over session D-Bus. The
//! provider cross-checks them against KWin's config, or systemd-localed's
//! keyboard properties when KWin has no per-user config. It listens for
//! KWin layout signals and reconciles with a slower fallback poll; snapshots
//! are published from a worker so the input reactor never performs I/O.

use std::{
    collections::{hash_map::DefaultHasher, HashMap, HashSet},
    env, fs,
    hash::{Hash, Hasher},
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use futures_lite::StreamExt;
use wayexpand_backend_evdev::{KeyboardLayoutProvider, KeyboardLayoutSnapshot};
use wayexpand_backend_libei::{ActiveKeyboardLayout, ActiveLayoutProvider};
use xkbcommon_rs::{xkb_keymap::RuleNames, Context, Keymap};
#[cfg(test)]
use zbus::blocking::{connection::Builder, Connection, Proxy};

const DBUS_TIMEOUT: Duration = Duration::from_millis(250);
const LAYOUT_FALLBACK_POLL_INTERVAL: Duration = Duration::from_secs(1);
const LAYOUT_STOP_CHECK_INTERVAL: Duration = Duration::from_millis(100);
const UNAVAILABLE_RETRY_INTERVAL: Duration = Duration::from_millis(500);
const INITIAL_SNAPSHOT_WAIT: Duration = Duration::from_millis(300);
const HYPRLAND_SOCKET_TIMEOUT: Duration = Duration::from_millis(100);
const HYPRLAND_RESPONSE_LIMIT: usize = 256 * 1024;
const HYPRLAND_EVENT_READ_TIMEOUT: Duration = Duration::from_secs(5);
const HYPRLAND_RECONCILE_INTERVAL: Duration = Duration::from_secs(5);
const HYPRLAND_EVENT_BUFFER_LIMIT: usize = 64 * 1024;
const HYPRLAND_RECONNECT_INTERVAL: Duration = Duration::from_secs(2);
const GNOME_LAYOUT_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Stop polling GNOME Shell after this long without a layout request. Evdev
/// capture asks on every key and libei before it types, so an idle desktop
/// (and the control service, which only types for quick insert) stops
/// waking GNOME Shell twice a second.
const GNOME_LAYOUT_IDLE_AFTER: Duration = Duration::from_secs(30);

/// When the GNOME layout poll runs: continuously while layouts are being
/// requested, not at all after `idle_after` without a request.
#[derive(Clone, Copy)]
struct GnomePollTimings {
    poll: Duration,
    idle_after: Duration,
    /// How long the first request after an idle period waits for a fresh
    /// read before reporting the layout unavailable.
    fresh_wait: Duration,
}

const GNOME_POLL_TIMINGS: GnomePollTimings = GnomePollTimings {
    poll: GNOME_LAYOUT_POLL_INTERVAL,
    idle_after: GNOME_LAYOUT_IDLE_AFTER,
    fresh_wait: INITIAL_SNAPSHOT_WAIT,
};

#[derive(Default)]
struct GnomeDemandState {
    last_request: Option<Instant>,
    reads_completed: u64,
    worker_idle: bool,
    /// Set when a request wakes the idle poll: the cached layout may be
    /// stale until read number `fresh_target` completes. Every request
    /// before then gets no layout, including requests made after an
    /// earlier one gave up waiting.
    fresh_target: Option<u64>,
}

#[derive(Default)]
struct GnomeDemand {
    state: Mutex<GnomeDemandState>,
    changed: Condvar,
}

static SHARED_PROVIDER: std::sync::OnceLock<Arc<Mutex<Box<dyn KeyboardLayoutProvider>>>> =
    std::sync::OnceLock::new();

pub(crate) fn provider() -> Box<dyn KeyboardLayoutProvider> {
    let provider =
        Arc::clone(SHARED_PROVIDER.get_or_init(|| Arc::new(Mutex::new(create_provider()))));
    Box::new(SharedLayoutProvider(provider))
}

pub(crate) fn libei_provider() -> ActiveLayoutProvider {
    let mut provider = provider();
    Box::new(move || {
        provider.snapshot().map(|snapshot| ActiveKeyboardLayout {
            generation: snapshot.generation,
            group: snapshot.group,
            rules: snapshot.rules,
            model: snapshot.model,
            layout: snapshot.layout,
            variant: snapshot.variant,
            options: snapshot.options,
        })
    })
}

struct SharedLayoutProvider(Arc<Mutex<Box<dyn KeyboardLayoutProvider>>>);

impl KeyboardLayoutProvider for SharedLayoutProvider {
    fn snapshot(&mut self) -> Option<KeyboardLayoutSnapshot> {
        self.0.lock().ok()?.snapshot()
    }

    fn has_device_specific_snapshots(&self) -> bool {
        self.0
            .lock()
            .is_ok_and(|provider| provider.has_device_specific_snapshots())
    }

    fn snapshot_for_device(&mut self, device_name: &str) -> Option<KeyboardLayoutSnapshot> {
        self.0.lock().ok()?.snapshot_for_device(device_name)
    }
}

fn create_provider() -> Box<dyn KeyboardLayoutProvider> {
    let compositor = wayexpand_backend_selection::Compositor::detect();
    match layout_provider_kind(compositor) {
        LayoutProviderKind::Mir => {
            // miracle-wm sets SWAYSOCK, but its IPC has no get_inputs; the
            // Sway provider must not be selected from that inherited variable.
            configured_static_provider("Mir")
        }
        LayoutProviderKind::X11 => {
            // The X server's own layout; never another desktop's interface,
            // whose name the X11 session may also carry.
            match wayexpand_backend_x11::X11KeyboardLayout::start() {
                Ok(layout) => Box::new(X11LayoutProvider(layout)),
                Err(error) => {
                    tracing::warn!(%error, "cannot read the X server's keyboard layout; evdev matching is unavailable");
                    Box::new(NoLayoutProvider)
                }
            }
        }
        LayoutProviderKind::Hyprland => Box::new(HyprlandKeyboardLayoutProvider::new()),
        LayoutProviderKind::Sway => {
            // Sway's get_inputs reports layout names, not the effective XKB
            // rules/model/variant/options, so the keymap itself is taken from
            // the compositor over Wayland and matched to each keyboard by name.
            Box::new(sway_layout::SwayKeyboardLayoutProvider::new())
        }
        LayoutProviderKind::Niri => {
            // Like Sway: niri's IPC names the layouts and the active one;
            // the keymap itself comes from the compositor over Wayland.
            Box::new(niri_layout::NiriKeyboardLayoutProvider::new())
        }
        LayoutProviderKind::Gnome => Box::new(GnomeKeyboardLayoutProvider::new()),
        LayoutProviderKind::Kde => Box::new(KwinKeyboardLayoutProvider::new()),
        LayoutProviderKind::StaticFallback => {
            // A static fallback is deliberately opt-in and accepts only one XKB
            // group. It does not claim to follow compositor layout switches or
            // device-specific maps; those must remain unavailable unless the
            // operator explicitly supplies the session's known layout.
            configured_static_provider(compositor.name())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LayoutProviderKind {
    Hyprland,
    Sway,
    Niri,
    Gnome,
    Kde,
    X11,
    Mir,
    StaticFallback,
}

fn layout_provider_kind(compositor: wayexpand_backend_selection::Compositor) -> LayoutProviderKind {
    use wayexpand_backend_selection::Compositor;
    match compositor {
        Compositor::Hyprland => LayoutProviderKind::Hyprland,
        Compositor::Sway => LayoutProviderKind::Sway,
        Compositor::Niri => LayoutProviderKind::Niri,
        Compositor::Gnome => LayoutProviderKind::Gnome,
        Compositor::KdePlasma => LayoutProviderKind::Kde,
        Compositor::X11 => LayoutProviderKind::X11,
        Compositor::Mir => LayoutProviderKind::Mir,
        Compositor::Cosmic
        | Compositor::River
        | Compositor::Wayfire
        | Compositor::Labwc
        | Compositor::Unknown => LayoutProviderKind::StaticFallback,
    }
}

fn configured_static_provider(desktop: &str) -> Box<dyn KeyboardLayoutProvider> {
    match configured_xkb_fallback_from_env() {
        Some(snapshot) => {
            tracing::warn!(
                desktop,
                layout = snapshot.layout.as_deref().unwrap_or("unknown"),
                "using explicitly configured static XKB fallback; live layout and per-device changes are not tracked"
            );
            Box::new(StaticLayoutProvider(Some(snapshot)))
        }
        None => {
            tracing::info!(
                desktop,
                "no keyboard layout provider; evdev matching is unavailable"
            );
            Box::new(NoLayoutProvider)
        }
    }
}

const FALLBACK_LAYOUT_ENV: &str = "WAYEXPAND_XKB_FALLBACK_LAYOUT";
const FALLBACK_VARIANT_ENV: &str = "WAYEXPAND_XKB_FALLBACK_VARIANT";
const FALLBACK_MODEL_ENV: &str = "WAYEXPAND_XKB_FALLBACK_MODEL";
const FALLBACK_OPTIONS_ENV: &str = "WAYEXPAND_XKB_FALLBACK_OPTIONS";

fn configured_xkb_fallback_from_env() -> Option<KeyboardLayoutSnapshot> {
    let layout = env::var(FALLBACK_LAYOUT_ENV).ok()?;
    let variant = env::var(FALLBACK_VARIANT_ENV).unwrap_or_default();
    let model = env::var(FALLBACK_MODEL_ENV).unwrap_or_else(|_| "pc105".into());
    let options = env::var(FALLBACK_OPTIONS_ENV).unwrap_or_default();
    match snapshot_for_configured_xkb(&layout, &variant, &model, &options) {
        Ok(snapshot) => Some(snapshot),
        Err(error) => {
            tracing::warn!(%error, "ignoring invalid configured XKB fallback");
            None
        }
    }
}

fn snapshot_for_configured_xkb(
    layout: &str,
    variant: &str,
    model: &str,
    options: &str,
) -> anyhow::Result<KeyboardLayoutSnapshot> {
    if !valid_xkb_name(layout)
        || !valid_xkb_name(model)
        || (!variant.is_empty() && !valid_variant(variant))
        || (!options.is_empty()
            && options
                .split(',')
                .any(|option| option.is_empty() || !valid_options(option)))
    {
        anyhow::bail!("configured XKB fallback contains invalid names");
    }
    let context =
        Context::new(0).map_err(|error| anyhow::anyhow!("cannot initialize XKB: {error}"))?;
    let keymap = Keymap::new_from_names(
        context,
        Some(RuleNames {
            rules: Some("evdev".into()),
            model: Some(model.into()),
            layout: Some(layout.into()),
            variant: Some(variant.into()),
            options: Some(options.into()),
        }),
        0,
    )
    .map_err(|error| anyhow::anyhow!("cannot compile configured XKB fallback: {error:?}"))?;
    if keymap.num_layouts() != 1 {
        anyhow::bail!("configured XKB fallback must resolve to exactly one layout group");
    }

    let layouts = vec![(layout.to_owned(), variant.to_owned())];
    let config = KwinLayoutConfig {
        model: model.to_owned(),
        layouts: vec![layout.to_owned()],
        variants: vec![variant.to_owned()],
        options: (!options.is_empty()).then(|| options.to_owned()),
    };
    let generation = layout_generation(&config, &layouts, 0, Some("evdev"));
    Ok(KeyboardLayoutSnapshot {
        generation,
        group: 0,
        rules: Some("evdev".into()),
        model: Some(model.into()),
        layout: Some(layout.into()),
        variant: Some(variant.into()),
        options: (!options.is_empty()).then(|| options.to_owned()),
        keymap: None,
        x11_caps_lock_mismatches: Vec::new(),
    })
}

struct StaticLayoutProvider(Option<KeyboardLayoutSnapshot>);

impl KeyboardLayoutProvider for StaticLayoutProvider {
    fn snapshot(&mut self) -> Option<KeyboardLayoutSnapshot> {
        self.0.clone()
    }
}

/// The X server's layout in an X11 session.
struct X11LayoutProvider(wayexpand_backend_x11::X11KeyboardLayout);

impl KeyboardLayoutProvider for X11LayoutProvider {
    fn snapshot(&mut self) -> Option<KeyboardLayoutSnapshot> {
        self.0.snapshot().map(shared_from_x11)
    }
}

/// The shared layout as XTEST output reads it, so output and raw capture
/// always agree on the layout and its generation.
pub(crate) fn x11_layout_source() -> wayexpand_backend_x11::LayoutSource {
    let mut provider = provider();
    Box::new(move || provider.snapshot().map(x11_from_shared))
}

fn shared_from_x11(snapshot: wayexpand_backend_x11::X11LayoutSnapshot) -> KeyboardLayoutSnapshot {
    KeyboardLayoutSnapshot {
        generation: snapshot.generation,
        group: snapshot.group,
        rules: snapshot.rules,
        model: snapshot.model,
        layout: snapshot.layout,
        variant: snapshot.variant,
        options: snapshot.options,
        keymap: None,
        x11_caps_lock_mismatches: snapshot
            .caps_lock_mismatches
            .iter()
            .map(|mismatch| (mismatch.keycode, mismatch.shift, mismatch.level3))
            .collect(),
    }
}

/// The shared snapshot back as XTEST output reads it. The Caps Lock
/// mismatches must survive the round trip, or output would type the
/// server's other character under Caps Lock.
fn x11_from_shared(snapshot: KeyboardLayoutSnapshot) -> wayexpand_backend_x11::X11LayoutSnapshot {
    wayexpand_backend_x11::X11LayoutSnapshot {
        generation: snapshot.generation,
        group: snapshot.group,
        rules: snapshot.rules,
        model: snapshot.model,
        layout: snapshot.layout,
        variant: snapshot.variant,
        options: snapshot.options,
        caps_lock_mismatches: snapshot
            .x11_caps_lock_mismatches
            .iter()
            .map(
                |&(keycode, shift, level3)| wayexpand_backend_x11::CapsLockMismatch {
                    keycode,
                    shift,
                    level3,
                },
            )
            .collect(),
    }
}

/// Used where no compositor-backed layout source is known: every key stays
/// untranslated, so evdev matching fails closed.
struct NoLayoutProvider;

impl KeyboardLayoutProvider for NoLayoutProvider {
    fn snapshot(&mut self) -> Option<KeyboardLayoutSnapshot> {
        None
    }
}

#[path = "evdev_layout_sway.rs"]
mod sway_layout;

#[path = "evdev_layout_niri.rs"]
mod niri_layout;

/// Tracks Hyprland's per-keyboard keymaps from compositor-owned device data.
pub(crate) struct HyprlandKeyboardLayoutProvider {
    shared: Arc<SharedSnapshot>,
    stopping: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl HyprlandKeyboardLayoutProvider {
    pub(crate) fn new() -> Self {
        let shared = Arc::new(SharedSnapshot {
            value: Mutex::new(None),
            device_values: Mutex::new(HyprlandDeviceLayouts::default()),
            first_attempt: Mutex::new(false),
            ready: Condvar::new(),
        });
        let stopping = Arc::new(AtomicBool::new(false));
        let worker_shared = Arc::clone(&shared);
        let worker_stopping = Arc::clone(&stopping);
        let worker = thread::Builder::new()
            .name("wayexpand-hyprland-layout".into())
            .spawn(move || hyprland_layout_worker(worker_shared, worker_stopping))
            .ok();
        if let Ok(attempted) = shared.first_attempt.lock() {
            if !*attempted {
                let _ = shared.ready.wait_timeout_while(
                    attempted,
                    INITIAL_SNAPSHOT_WAIT,
                    |attempted| !*attempted,
                );
            }
        }
        Self {
            shared,
            stopping,
            worker,
        }
    }
}

impl KeyboardLayoutProvider for HyprlandKeyboardLayoutProvider {
    fn snapshot(&mut self) -> Option<KeyboardLayoutSnapshot> {
        self.shared
            .value
            .lock()
            .ok()
            .and_then(|value| value.clone())
    }

    fn has_device_specific_snapshots(&self) -> bool {
        true
    }

    fn snapshot_for_device(&mut self, device_name: &str) -> Option<KeyboardLayoutSnapshot> {
        let name = normalize_keyboard_name(device_name);
        let devices = self.shared.device_values.lock().ok()?;
        if devices.ambiguous.contains(&name) {
            return None;
        }
        devices.by_name.get(&name).cloned()
    }
}

impl Drop for HyprlandKeyboardLayoutProvider {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Reads the live XKB source from the WayExpand GNOME Shell extension. The
/// extension asks GNOME Shell's InputSourceManager, so source switching is
/// observed independently of the deprecated gsettings `current` key.
pub(crate) struct GnomeKeyboardLayoutProvider {
    shared: Arc<SharedSnapshot>,
    demand: Arc<GnomeDemand>,
    timings: GnomePollTimings,
    stopping: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

type GnomeLayoutRead =
    Box<dyn FnMut() -> anyhow::Result<(String, String, String, String, Vec<String>)> + Send>;

impl GnomeKeyboardLayoutProvider {
    pub(crate) fn new() -> Self {
        // One bus connection for the whole poll, not a new one per read.
        let mut reader = wayexpand_backend_gnome_window::KeyboardLayoutReader::new();
        Self::with_reader(
            Box::new(move || reader.read().map_err(Into::into)),
            GNOME_POLL_TIMINGS,
        )
    }

    fn with_reader(read: GnomeLayoutRead, timings: GnomePollTimings) -> Self {
        let shared = Arc::new(SharedSnapshot {
            value: Mutex::new(None),
            device_values: Mutex::new(HyprlandDeviceLayouts::default()),
            first_attempt: Mutex::new(false),
            ready: Condvar::new(),
        });
        let stopping = Arc::new(AtomicBool::new(false));
        let demand = Arc::new(GnomeDemand::default());
        let worker_shared = Arc::clone(&shared);
        let worker_demand = Arc::clone(&demand);
        let worker_stopping = Arc::clone(&stopping);
        let worker = thread::Builder::new()
            .name("wayexpand-gnome-layout".into())
            .spawn(move || {
                gnome_layout_worker(worker_shared, worker_demand, worker_stopping, read, timings)
            })
            .ok();
        if let Ok(attempted) = shared.first_attempt.lock() {
            if !*attempted {
                let _ = shared.ready.wait_timeout_while(
                    attempted,
                    INITIAL_SNAPSHOT_WAIT,
                    |attempted| !*attempted,
                );
            }
        }
        Self {
            shared,
            demand,
            timings,
            stopping,
            worker,
        }
    }
}

impl KeyboardLayoutProvider for GnomeKeyboardLayoutProvider {
    fn snapshot(&mut self) -> Option<KeyboardLayoutSnapshot> {
        let Ok(mut state) = self.demand.state.lock() else {
            return None;
        };
        state.last_request = Some(Instant::now());
        if state.worker_idle && state.fresh_target.is_none() {
            // The cached layout may be stale: the user can switch input
            // sources while nothing is polling. Wake the poll and use only
            // a read that starts after this request.
            state.fresh_target = Some(state.reads_completed + 1);
            self.demand.changed.notify_all();
        }
        if let Some(target) = state.fresh_target {
            let (state, timeout) = match self.demand.changed.wait_timeout_while(
                state,
                self.timings.fresh_wait,
                |state| state.reads_completed < target,
            ) {
                Ok(result) => result,
                Err(_) => return None,
            };
            if timeout.timed_out() && state.reads_completed < target {
                // As if the read had failed: no layout rather than a stale one.
                return None;
            }
        } else {
            drop(state);
        }
        self.shared
            .value
            .lock()
            .ok()
            .and_then(|value| value.clone())
    }
}

impl Drop for GnomeKeyboardLayoutProvider {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Ok(_state) = self.demand.state.lock() {
            self.demand.changed.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// After a read, wait for the next one: a poll interval while layouts are
/// being requested, or until the next request once they have not been for
/// `idle_after`. Returns false when stopping.
fn wait_for_next_gnome_read(
    demand: &GnomeDemand,
    stopping: &AtomicBool,
    timings: GnomePollTimings,
) -> bool {
    let Ok(mut state) = demand.state.lock() else {
        return false;
    };
    let hot = state
        .last_request
        .is_some_and(|request| request.elapsed() < timings.idle_after);
    if hot {
        drop(state);
        sleep_or_stop(stopping, timings.poll);
        return !stopping.load(Ordering::Acquire);
    }
    state.worker_idle = true;
    let idle_since = Instant::now();
    while !stopping.load(Ordering::Acquire) {
        if state
            .last_request
            .is_some_and(|request| request >= idle_since)
        {
            state.worker_idle = false;
            return true;
        }
        state = match demand
            .changed
            .wait_timeout(state, LAYOUT_STOP_CHECK_INTERVAL)
        {
            Ok((state, _)) => state,
            Err(_) => return false,
        };
    }
    false
}

fn gnome_layout_worker(
    shared: Arc<SharedSnapshot>,
    demand: Arc<GnomeDemand>,
    stopping: Arc<AtomicBool>,
    mut read: GnomeLayoutRead,
    timings: GnomePollTimings,
) {
    let mut last_layout: Option<(String, String, String, String, Vec<String>)> = None;
    while !stopping.load(Ordering::Acquire) {
        match read() {
            Ok((kind, id, xkb_id, model, options)) => {
                let layout = (
                    kind.clone(),
                    id.clone(),
                    xkb_id.clone(),
                    model.clone(),
                    options.clone(),
                );
                if last_layout.as_ref() != Some(&layout) {
                    match snapshot_for_gnome_source(&kind, &id, &xkb_id, &model, &options) {
                        Ok(snapshot) => {
                            publish_snapshot(&shared, Some(snapshot));
                            last_layout = Some(layout);
                        }
                        Err(error) => {
                            tracing::debug!(%error, "GNOME active keyboard layout is unavailable or inconsistent");
                            publish_snapshot(&shared, None);
                            last_layout = None;
                        }
                    }
                }
            }
            Err(error) => {
                tracing::debug!(%error, "GNOME active keyboard layout could not be read");
                publish_snapshot(&shared, None);
                last_layout = None;
            }
        }
        if let Ok(mut state) = demand.state.lock() {
            state.reads_completed += 1;
            if state
                .fresh_target
                .is_some_and(|target| state.reads_completed >= target)
            {
                state.fresh_target = None;
            }
            demand.changed.notify_all();
        }
        if !wait_for_next_gnome_read(&demand, &stopping, timings) {
            return;
        }
    }
}

fn snapshot_for_gnome_source(
    kind: &str,
    source_id: &str,
    xkb_id: &str,
    model: &str,
    options: &[String],
) -> anyhow::Result<KeyboardLayoutSnapshot> {
    if !matches!(kind, "xkb" | "ibus")
        || source_id.is_empty()
        || source_id.len() > 256
        || source_id.chars().any(char::is_control)
        || xkb_id.is_empty()
        || xkb_id.len() > 128
        || !valid_xkb_name(model)
    {
        anyhow::bail!("GNOME did not report a usable active source and XKB map");
    }
    let (layout, variant) = if let Some(value) = xkb_id.strip_prefix("xkb:") {
        let fields = value.split(':').collect::<Vec<_>>();
        if !(2..=3).contains(&fields.len()) {
            anyhow::bail!("GNOME reported an invalid XKB source identifier");
        }
        (fields[0], fields[1])
    } else {
        let (layout, variant) = xkb_id.split_once('+').unwrap_or((xkb_id, ""));
        (layout, variant)
    };
    if layout.is_empty()
        || !layout
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-+".contains(&byte))
        || !variant
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-+".contains(&byte))
        || options.iter().any(|option| !valid_options(option))
    {
        anyhow::bail!("GNOME reported an invalid XKB source identifier or options");
    }
    let options = options.join(",");
    let context =
        Context::new(0).map_err(|error| anyhow::anyhow!("cannot initialize XKB: {error}"))?;
    let keymap = Keymap::new_from_names(
        context,
        Some(RuleNames {
            rules: Some("evdev".into()),
            model: Some(model.into()),
            layout: Some(layout.into()),
            variant: Some(variant.into()),
            options: Some(options.clone()),
        }),
        0,
    )
    .map_err(|error| anyhow::anyhow!("cannot compile GNOME's active XKB source: {error:?}"))?;
    if keymap.num_layouts() != 1 {
        anyhow::bail!("GNOME's active source did not resolve to one unambiguous XKB layout");
    }
    let config = KwinLayoutConfig {
        model: model.into(),
        layouts: vec![layout.into()],
        variants: vec![variant.into()],
        options: (!options.is_empty()).then_some(options),
    };
    let generation = layout_generation(
        &config,
        &[(layout.into(), variant.into())],
        0,
        Some("evdev"),
    );
    Ok(KeyboardLayoutSnapshot {
        generation,
        group: 0,
        rules: Some("evdev".into()),
        model: Some(config.model),
        layout: Some(layout.into()),
        variant: Some(variant.into()),
        options: config.options,
        keymap: None,
        x11_caps_lock_mismatches: Vec::new(),
    })
}

#[derive(Debug, serde::Deserialize)]
struct HyprDevices {
    keyboards: Vec<HyprKeyboard>,
}

#[derive(Debug, serde::Deserialize)]
struct HyprKeyboard {
    name: String,
    #[serde(default)]
    main: bool,
    rules: String,
    model: String,
    layout: String,
    variant: String,
    options: String,
    active_keymap: String,
}

#[derive(Default)]
struct HyprlandDeviceLayouts {
    by_name: HashMap<String, KeyboardLayoutSnapshot>,
    ambiguous: HashSet<String>,
}

fn hyprland_layout_worker(shared: Arc<SharedSnapshot>, stopping: Arc<AtomicBool>) {
    while !stopping.load(Ordering::Acquire) {
        match hyprland_socket_dir() {
            Ok(dir) => match UnixStream::connect(dir.join(".socket2.sock")) {
                Ok(mut events) => {
                    if let Err(error) = events.set_read_timeout(Some(HYPRLAND_EVENT_READ_TIMEOUT)) {
                        tracing::debug!(%error, "cannot configure Hyprland event socket");
                        publish_snapshot(&shared, None);
                        sleep_or_stop(&stopping, HYPRLAND_RECONNECT_INTERVAL);
                        continue;
                    }
                    // Subscribe before the initial query so a layout switch
                    // racing startup is either reflected by this query or by
                    // the queued activelayout event.
                    refresh_hyprland_layout(&shared);
                    hyprland_event_loop(&mut events, &shared, &stopping);
                }
                Err(error) => {
                    tracing::debug!(%error, "Hyprland event socket is unavailable");
                    publish_snapshot(&shared, None);
                }
            },
            Err(error) => {
                tracing::debug!(%error, "Hyprland runtime directory is unavailable");
                publish_snapshot(&shared, None);
            }
        }
        sleep_or_stop(&stopping, HYPRLAND_RECONNECT_INTERVAL);
    }
}

fn refresh_hyprland_layout(shared: &SharedSnapshot) {
    match hyprland_snapshot() {
        Ok(snapshots) => publish_hyprland_snapshots(shared, snapshots),
        Err(error) => {
            tracing::debug!(%error, "Hyprland keyboard layout is unavailable or inconsistent");
            publish_snapshot(shared, None);
        }
    }
}

fn hyprland_event_loop(events: &mut UnixStream, shared: &SharedSnapshot, stopping: &AtomicBool) {
    let mut next_reconcile = Instant::now() + HYPRLAND_RECONCILE_INTERVAL;
    let mut buffer = Vec::with_capacity(4096);
    let mut chunk = [0_u8; 4096];
    while !stopping.load(Ordering::Acquire) {
        if Instant::now() >= next_reconcile {
            refresh_hyprland_layout(shared);
            next_reconcile = Instant::now() + HYPRLAND_RECONCILE_INTERVAL;
            continue;
        }
        let read_timeout = next_reconcile
            .saturating_duration_since(Instant::now())
            .min(HYPRLAND_EVENT_READ_TIMEOUT);
        if let Err(error) = events.set_read_timeout(Some(read_timeout)) {
            tracing::debug!(%error, "cannot update Hyprland event read deadline");
            return;
        }

        match events.read(&mut chunk) {
            Ok(0) => {
                tracing::debug!("Hyprland event socket closed");
                return;
            }
            Ok(count) => {
                if buffer.len().saturating_add(count) > HYPRLAND_EVENT_BUFFER_LIMIT {
                    tracing::debug!("Hyprland event line exceeded its size limit");
                    return;
                }
                buffer.extend_from_slice(&chunk[..count]);
                let mut layout_changed = false;
                while let Some(newline) = buffer.iter().position(|byte| *byte == b'\n') {
                    let line: Vec<_> = buffer.drain(..=newline).collect();
                    if is_hyprland_active_layout_event(&line) {
                        layout_changed = true;
                    }
                }
                if layout_changed {
                    refresh_hyprland_layout(shared);
                    next_reconcile = Instant::now() + HYPRLAND_RECONCILE_INTERVAL;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                // A socket timeout is the normal reconciliation wakeup. The
                // bounded timer also recovers from lost compositor events.
                if Instant::now() >= next_reconcile {
                    refresh_hyprland_layout(shared);
                    next_reconcile = Instant::now() + HYPRLAND_RECONCILE_INTERVAL;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                tracing::debug!(%error, "Hyprland event socket read failed");
                return;
            }
        }
        if buffer.len() > HYPRLAND_EVENT_BUFFER_LIMIT {
            tracing::debug!("Hyprland event line exceeded its size limit");
            return;
        }
    }
}

fn is_hyprland_active_layout_event(line: &[u8]) -> bool {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    line.starts_with(b"activelayout>>")
}

fn sleep_or_stop(stopping: &AtomicBool, duration: Duration) {
    let deadline = Instant::now() + duration;
    while !stopping.load(Ordering::Acquire) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        thread::sleep(left.min(LAYOUT_STOP_CHECK_INTERVAL));
    }
}

fn hyprland_socket_dir() -> anyhow::Result<PathBuf> {
    let runtime = env::var_os("XDG_RUNTIME_DIR")
        .ok_or_else(|| anyhow::anyhow!("XDG_RUNTIME_DIR is unavailable"))?;
    let signature = env::var("HYPRLAND_INSTANCE_SIGNATURE")?;
    if signature.is_empty() || signature.contains('/') || signature.contains("..") {
        anyhow::bail!("invalid Hyprland instance signature");
    }
    Ok(PathBuf::from(runtime).join("hypr").join(signature))
}

fn hyprland_snapshot() -> anyhow::Result<HyprlandSnapshots> {
    let socket_path = hyprland_socket_dir()?.join(".socket.sock");
    let mut socket = UnixStream::connect(socket_path)?;
    socket.set_read_timeout(Some(HYPRLAND_SOCKET_TIMEOUT))?;
    socket.set_write_timeout(Some(HYPRLAND_SOCKET_TIMEOUT))?;
    socket.write_all(b"j/devices")?;
    let deadline = Instant::now() + HYPRLAND_SOCKET_TIMEOUT;
    let mut response = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        if Instant::now() >= deadline {
            anyhow::bail!("timed out reading Hyprland device response");
        }
        match socket.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                if response.len().saturating_add(count) > HYPRLAND_RESPONSE_LIMIT {
                    anyhow::bail!("Hyprland device response exceeds size limit");
                }
                response.extend_from_slice(&chunk[..count]);
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) && Instant::now() >= deadline =>
            {
                anyhow::bail!("timed out reading Hyprland device response");
            }
            Err(error) => return Err(error.into()),
        }
    }
    let devices: HyprDevices = serde_json::from_slice(&response)?;
    snapshots_for_hyprland_devices(devices)
}

fn snapshots_for_hyprland_devices(devices: HyprDevices) -> anyhow::Result<HyprlandSnapshots> {
    let main = devices
        .keyboards
        .iter()
        .filter(|keyboard| keyboard.main)
        .collect::<Vec<_>>();
    let [main] = main.as_slice() else {
        anyhow::bail!("Hyprland did not report exactly one active main keyboard");
    };
    let main_snapshot = snapshot_for_hyprland_keyboard(main)?;
    let mut by_name: HashMap<String, KeyboardLayoutSnapshot> = HashMap::new();
    let mut ambiguous = HashSet::new();
    for keyboard in &devices.keyboards {
        let name = normalize_keyboard_name(&keyboard.name);
        if name.is_empty() {
            continue;
        }
        let snapshot = match snapshot_for_hyprland_keyboard(keyboard) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::debug!(device = %keyboard.name, %error, "Hyprland keyboard layout could not be compiled");
                by_name.remove(&name);
                ambiguous.insert(name);
                continue;
            }
        };
        if ambiguous.contains(&name) {
            continue;
        }
        if let Some(previous) = by_name.get(&name) {
            if previous.generation != snapshot.generation {
                by_name.remove(&name);
                ambiguous.insert(name);
            }
        } else {
            by_name.insert(name, snapshot);
        }
    }
    Ok(HyprlandSnapshots {
        main: main_snapshot,
        devices: HyprlandDeviceLayouts { by_name, ambiguous },
    })
}

#[cfg(test)]
fn snapshot_for_hyprland_devices(devices: HyprDevices) -> anyhow::Result<KeyboardLayoutSnapshot> {
    Ok(snapshots_for_hyprland_devices(devices)?.main)
}

struct HyprlandSnapshots {
    main: KeyboardLayoutSnapshot,
    devices: HyprlandDeviceLayouts,
}

fn snapshot_for_hyprland_keyboard(
    keyboard: &HyprKeyboard,
) -> anyhow::Result<KeyboardLayoutSnapshot> {
    if keyboard.layout.is_empty() {
        anyhow::bail!(
            "Hyprland did not provide an XKB layout for {}",
            keyboard.name
        );
    }
    let context =
        Context::new(0).map_err(|error| anyhow::anyhow!("cannot initialize XKB: {error}"))?;
    let keymap = Keymap::new_from_names(
        context,
        Some(RuleNames {
            rules: Some(keyboard.rules.clone()),
            model: Some(keyboard.model.clone()),
            layout: Some(keyboard.layout.clone()),
            variant: Some(keyboard.variant.clone()),
            options: Some(keyboard.options.clone()),
        }),
        0,
    )
    .map_err(|error| anyhow::anyhow!("cannot compile compositor XKB keymap: {error:?}"))?;
    let groups = (0..keymap.num_layouts())
        .filter(|group| keymap.layout_get_name(*group) == Some(keyboard.active_keymap.as_str()))
        .collect::<Vec<_>>();
    let [group] = groups.as_slice() else {
        anyhow::bail!(
            "active Hyprland layout name does not uniquely match the reported XKB keymap"
        );
    };
    let mut hasher = DefaultHasher::new();
    keyboard.rules.hash(&mut hasher);
    keyboard.model.hash(&mut hasher);
    keyboard.layout.hash(&mut hasher);
    keyboard.variant.hash(&mut hasher);
    keyboard.options.hash(&mut hasher);
    keyboard.active_keymap.hash(&mut hasher);
    Ok(KeyboardLayoutSnapshot {
        generation: hasher.finish(),
        group: *group as u32,
        rules: Some(keyboard.rules.clone()),
        model: Some(keyboard.model.clone()),
        layout: Some(keyboard.layout.clone()),
        variant: Some(keyboard.variant.clone()),
        options: Some(keyboard.options.clone()),
        keymap: None,
        x11_caps_lock_mismatches: Vec::new(),
    })
}

fn normalize_keyboard_name(name: &str) -> String {
    name.chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct KwinLayoutConfig {
    model: String,
    layouts: Vec<String>,
    variants: Vec<String>,
    options: Option<String>,
}

struct SharedSnapshot {
    value: Mutex<Option<KeyboardLayoutSnapshot>>,
    device_values: Mutex<HyprlandDeviceLayouts>,
    first_attempt: Mutex<bool>,
    ready: Condvar,
}

/// Tracks KDE's active keyboard group without blocking the capture reactor.
pub(crate) struct KwinKeyboardLayoutProvider {
    shared: Arc<SharedSnapshot>,
    stopping: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl KwinKeyboardLayoutProvider {
    pub(crate) fn new() -> Self {
        let shared = Arc::new(SharedSnapshot {
            value: Mutex::new(None),
            device_values: Mutex::new(HyprlandDeviceLayouts::default()),
            first_attempt: Mutex::new(false),
            ready: Condvar::new(),
        });
        let stopping = Arc::new(AtomicBool::new(false));
        let worker_shared = Arc::clone(&shared);
        let worker_stopping = Arc::clone(&stopping);
        let worker = thread::Builder::new()
            .name("wayexpand-kwin-layout".into())
            .spawn(move || layout_worker(worker_shared, worker_stopping))
            .ok();

        // Resolve the normal startup case before evdev starts receiving keys.
        // If KWin is not available, the bounded wait ends and matching remains
        // fail-closed until a later provider refresh succeeds.
        if let Ok(attempted) = shared.first_attempt.lock() {
            if !*attempted {
                let _ = shared.ready.wait_timeout_while(
                    attempted,
                    INITIAL_SNAPSHOT_WAIT,
                    |attempted| !*attempted,
                );
            }
        }
        Self {
            shared,
            stopping,
            worker,
        }
    }
}

impl KeyboardLayoutProvider for KwinKeyboardLayoutProvider {
    fn snapshot(&mut self) -> Option<KeyboardLayoutSnapshot> {
        self.shared
            .value
            .lock()
            .ok()
            .and_then(|snapshot| snapshot.clone())
    }
}

impl Drop for KwinKeyboardLayoutProvider {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn layout_worker(shared: Arc<SharedSnapshot>, stopping: Arc<AtomicBool>) {
    zbus::block_on(layout_worker_async(shared, stopping));
}

async fn layout_worker_async(shared: Arc<SharedSnapshot>, stopping: Arc<AtomicBool>) {
    while !stopping.load(Ordering::Acquire) {
        match connect_kwin_async().await {
            Ok(connection) => {
                let proxy = match zbus::Proxy::new(
                    &connection,
                    "org.kde.keyboard",
                    "/Layouts",
                    "org.kde.KeyboardLayouts",
                )
                .await
                {
                    Ok(proxy) => proxy,
                    Err(error) => {
                        tracing::debug!(%error, "KWin keyboard-layout interface unavailable");
                        publish_snapshot(&shared, None);
                        wait_or_stop(&stopping, UNAVAILABLE_RETRY_INTERVAL).await;
                        continue;
                    }
                };
                let config = match read_layout_config_async().await {
                    Ok(config) => config,
                    Err(error) => {
                        tracing::debug!(%error, "no trustworthy KDE keyboard layout configuration is available");
                        publish_snapshot(&shared, None);
                        wait_or_stop(&stopping, UNAVAILABLE_RETRY_INTERVAL).await;
                        continue;
                    }
                };
                let mut layout_changed = match proxy.receive_signal("layoutChanged").await {
                    Ok(stream) => Some(stream),
                    Err(error) => {
                        tracing::debug!(%error, "KWin layoutChanged notification unavailable; using fallback polling");
                        None
                    }
                };
                let mut layout_list_changed = match proxy.receive_signal("layoutListChanged").await
                {
                    Ok(stream) => Some(stream),
                    Err(error) => {
                        tracing::debug!(%error, "KWin layoutListChanged notification unavailable; using fallback polling");
                        None
                    }
                };
                let mut refresh_layout_list = true;
                loop {
                    if stopping.load(Ordering::Acquire) {
                        return;
                    }
                    match query_snapshot_async(&proxy, &config, refresh_layout_list).await {
                        Ok(snapshot) => {
                            publish_snapshot(&shared, Some(snapshot));
                        }
                        Err(error) => {
                            tracing::debug!(%error, "KWin keyboard layout is unavailable or inconsistent");
                            publish_snapshot(&shared, None);
                            break;
                        }
                    }
                    let next_fallback = std::time::Instant::now() + LAYOUT_FALLBACK_POLL_INTERVAL;
                    loop {
                        if stopping.load(Ordering::Acquire) {
                            return;
                        }
                        let left =
                            next_fallback.saturating_duration_since(std::time::Instant::now());
                        let wait = left.min(LAYOUT_STOP_CHECK_INTERVAL);
                        let outcome = match (layout_changed.as_mut(), layout_list_changed.as_mut())
                        {
                            (Some(layout), Some(list)) => {
                                futures_lite::future::race(
                                    async {
                                        layout
                                            .next()
                                            .await
                                            .map(|_| SignalResult::ActiveGroupChanged)
                                            .unwrap_or(SignalResult::LayoutClosed)
                                    },
                                    futures_lite::future::race(
                                        async {
                                            list.next()
                                                .await
                                                .map(|_| SignalResult::LayoutListChanged)
                                                .unwrap_or(SignalResult::ListClosed)
                                        },
                                        async {
                                            async_io::Timer::after(wait).await;
                                            SignalResult::Timeout
                                        },
                                    ),
                                )
                                .await
                            }
                            (Some(layout), None) => {
                                futures_lite::future::race(
                                    async {
                                        layout
                                            .next()
                                            .await
                                            .map(|_| SignalResult::ActiveGroupChanged)
                                            .unwrap_or(SignalResult::LayoutClosed)
                                    },
                                    async {
                                        async_io::Timer::after(wait).await;
                                        SignalResult::Timeout
                                    },
                                )
                                .await
                            }
                            (None, Some(list)) => {
                                futures_lite::future::race(
                                    async {
                                        list.next()
                                            .await
                                            .map(|_| SignalResult::LayoutListChanged)
                                            .unwrap_or(SignalResult::ListClosed)
                                    },
                                    async {
                                        async_io::Timer::after(wait).await;
                                        SignalResult::Timeout
                                    },
                                )
                                .await
                            }
                            (None, None) => {
                                async_io::Timer::after(wait).await;
                                SignalResult::Timeout
                            }
                        };
                        match outcome {
                            SignalResult::ActiveGroupChanged => {
                                refresh_layout_list = false;
                                break;
                            }
                            SignalResult::LayoutListChanged => {
                                refresh_layout_list = true;
                                break;
                            }
                            SignalResult::LayoutClosed => {
                                layout_changed = None;
                                tracing::debug!(
                                    "KWin layoutChanged stream closed; using fallback polling"
                                );
                            }
                            SignalResult::ListClosed => {
                                layout_list_changed = None;
                                tracing::debug!(
                                    "KWin layoutListChanged stream closed; using fallback polling"
                                );
                            }
                            SignalResult::Timeout if std::time::Instant::now() >= next_fallback => {
                                refresh_layout_list = true;
                                break;
                            }
                            SignalResult::Timeout => {}
                        }
                    }
                }
                wait_or_stop(&stopping, UNAVAILABLE_RETRY_INTERVAL).await;
            }
            Err(error) => {
                tracing::debug!(%error, "could not connect to KWin keyboard-layout service");
                publish_snapshot(&shared, None);
                wait_or_stop(&stopping, UNAVAILABLE_RETRY_INTERVAL).await;
            }
        }
    }
}

#[derive(Clone, Copy)]
enum SignalResult {
    ActiveGroupChanged,
    LayoutListChanged,
    LayoutClosed,
    ListClosed,
    Timeout,
}

async fn wait_or_stop(stopping: &AtomicBool, duration: Duration) {
    let deadline = std::time::Instant::now() + duration;
    while !stopping.load(Ordering::Acquire) {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return;
        }
        async_io::Timer::after(left.min(LAYOUT_STOP_CHECK_INTERVAL)).await;
    }
}

fn publish_snapshot(shared: &SharedSnapshot, value: Option<KeyboardLayoutSnapshot>) {
    if let Ok(mut current) = shared.value.lock() {
        if *current != value {
            *current = value;
        }
    }
    if let Ok(mut device_values) = shared.device_values.lock() {
        *device_values = HyprlandDeviceLayouts::default();
    }
    mark_snapshot_attempted(shared);
}

fn publish_hyprland_snapshots(shared: &SharedSnapshot, snapshots: HyprlandSnapshots) {
    if let Ok(mut current) = shared.value.lock() {
        *current = Some(snapshots.main);
    }
    if let Ok(mut device_values) = shared.device_values.lock() {
        *device_values = snapshots.devices;
    }
    mark_snapshot_attempted(shared);
}

fn mark_snapshot_attempted(shared: &SharedSnapshot) {
    if let Ok(mut attempted) = shared.first_attempt.lock() {
        *attempted = true;
        shared.ready.notify_all();
    }
}

#[cfg(test)]
fn connect_kwin() -> zbus::Result<Connection> {
    Builder::session()?.method_timeout(DBUS_TIMEOUT).build()
}

async fn connect_kwin_async() -> zbus::Result<zbus::Connection> {
    zbus::connection::Builder::session()?
        .method_timeout(DBUS_TIMEOUT)
        .build()
        .await
}

async fn read_layout_config_async() -> anyhow::Result<KwinLayoutConfig> {
    let config_path = kde_keyboard_config_path()?;
    match fs::read_to_string(&config_path) {
        Ok(contents) => parse_kwin_layout_config(&contents)
            .ok_or_else(|| anyhow::anyhow!("KWin layout config is incomplete or unsupported")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let connection = zbus::connection::Builder::system()?
                .method_timeout(DBUS_TIMEOUT)
                .build()
                .await?;
            let proxy = zbus::Proxy::new(
                &connection,
                "org.freedesktop.locale1",
                "/org/freedesktop/locale1",
                "org.freedesktop.locale1",
            )
            .await?;
            let model: String = proxy.get_property("X11Model").await?;
            let layouts: String = proxy.get_property("X11Layout").await?;
            let variants: String = proxy.get_property("X11Variant").await?;
            let options: String = proxy.get_property("X11Options").await?;
            locale1_layout_config_values(&model, &layouts, &variants, &options)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
fn connect_locale1() -> zbus::Result<Connection> {
    Builder::system()?.method_timeout(DBUS_TIMEOUT).build()
}

#[cfg(test)]
fn read_layout_config(locale_proxy: Option<&Proxy<'_>>) -> anyhow::Result<KwinLayoutConfig> {
    let config_path = kde_keyboard_config_path()?;
    match fs::read_to_string(&config_path) {
        Ok(contents) => parse_kwin_layout_config(&contents)
            .ok_or_else(|| anyhow::anyhow!("KWin layout config is incomplete or unsupported")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => locale_proxy
            .ok_or_else(|| {
                anyhow::anyhow!("KWin config is absent and systemd-localed is unavailable")
            })
            .and_then(locale1_layout_config),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
fn locale1_layout_config(proxy: &Proxy<'_>) -> anyhow::Result<KwinLayoutConfig> {
    let model: String = proxy.get_property("X11Model")?;
    let layout_list: String = proxy.get_property("X11Layout")?;
    let variant_list: String = proxy.get_property("X11Variant")?;
    let options_list: String = proxy.get_property("X11Options")?;
    locale1_layout_config_values(&model, &layout_list, &variant_list, &options_list)
}

fn locale1_layout_config_values(
    model: &str,
    layout_list: &str,
    variant_list: &str,
    options_list: &str,
) -> anyhow::Result<KwinLayoutConfig> {
    let layouts = layout_list
        .split(',')
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let variants = if variant_list.is_empty() {
        vec![String::new(); layouts.len()]
    } else {
        variant_list.split(',').map(str::to_owned).collect()
    };
    let model = if model.is_empty() { "pc105" } else { model }.to_owned();
    if layouts.is_empty()
        || variants.len() != layouts.len()
        || !valid_xkb_name(&model)
        || layouts.iter().any(|layout| !valid_xkb_name(layout))
        || variants.iter().any(|variant| !valid_variant(variant))
        || !valid_options(options_list)
    {
        anyhow::bail!("systemd-localed keyboard properties are incomplete or unsupported");
    }
    Ok(KwinLayoutConfig {
        model,
        layouts,
        variants,
        options: (!options_list.is_empty()).then_some(options_list.to_owned()),
    })
}

#[cfg(test)]
fn query_snapshot(
    proxy: &Proxy<'_>,
    config: &KwinLayoutConfig,
) -> anyhow::Result<KeyboardLayoutSnapshot> {
    let current_group: u32 = proxy.call("getLayout", &())?;
    let effective_layouts: Vec<(String, String, String)> = proxy.call("getLayoutsList", &())?;
    let effective_layouts = effective_layouts
        .into_iter()
        .map(|(layout, variant, _)| (layout, variant))
        .collect::<Vec<_>>();
    snapshot_for_config(
        config.clone(),
        effective_layouts,
        current_group,
        rules_from_environment(),
    )
}

async fn query_snapshot_async(
    proxy: &zbus::Proxy<'_>,
    config: &KwinLayoutConfig,
    refresh_layout_list: bool,
) -> anyhow::Result<KeyboardLayoutSnapshot> {
    let current_group: u32 = proxy.call("getLayout", &()).await?;
    let effective_layouts: Vec<(String, String)> = if refresh_layout_list {
        let layouts: Vec<(String, String, String)> = proxy.call("getLayoutsList", &()).await?;
        layouts
            .into_iter()
            .map(|(layout, variant, _)| (layout, variant))
            .collect()
    } else {
        config
            .layouts
            .iter()
            .cloned()
            .zip(config.variants.iter().cloned())
            .collect()
    };
    snapshot_for_config(
        config.clone(),
        effective_layouts,
        current_group,
        rules_from_environment(),
    )
}

fn rules_from_environment() -> Option<String> {
    env::var("XKB_DEFAULT_RULES").ok()
}

fn snapshot_for_config(
    config: KwinLayoutConfig,
    effective_layouts: Vec<(String, String)>,
    current_group: u32,
    rules: Option<String>,
) -> anyhow::Result<KeyboardLayoutSnapshot> {
    let configured_layouts = config
        .layouts
        .iter()
        .cloned()
        .zip(config.variants.iter().cloned())
        .collect::<Vec<_>>();
    if effective_layouts != configured_layouts || current_group as usize >= config.layouts.len() {
        anyhow::bail!("KWin's active layout list differs from the trusted keyboard configuration");
    }
    let generation =
        layout_generation(&config, &effective_layouts, current_group, rules.as_deref());
    Ok(KeyboardLayoutSnapshot {
        generation,
        group: current_group,
        rules,
        model: Some(config.model),
        layout: Some(config.layouts.join(",")),
        variant: Some(config.variants.join(",")),
        options: config.options,
        keymap: None,
        x11_caps_lock_mismatches: Vec::new(),
    })
}

fn layout_generation(
    config: &KwinLayoutConfig,
    layouts: &[(String, String)],
    active_group: u32,
    rules: Option<&str>,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    config.hash(&mut hasher);
    layouts.hash(&mut hasher);
    active_group.hash(&mut hasher);
    rules.hash(&mut hasher);
    hasher.finish()
}

fn kde_keyboard_config_path() -> anyhow::Result<PathBuf> {
    if let Some(config_home) = env::var_os("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(config_home).join("kxkbrc"));
    }
    let home = env::var_os("HOME").ok_or_else(|| anyhow::anyhow!("HOME is unavailable"))?;
    Ok(PathBuf::from(home).join(".config/kxkbrc"))
}

fn parse_kwin_layout_config(contents: &str) -> Option<KwinLayoutConfig> {
    let mut in_layout = false;
    let mut model = None;
    let mut layout_list = None;
    let mut variant_list = None;
    let mut options = None;
    let mut reset_old_options = false;
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_layout = &line[1..line.len() - 1] == "Layout";
            continue;
        }
        if !in_layout || line.is_empty() || line.starts_with('#') || line.starts_with('!') {
            continue;
        }
        let (key, value) = line.split_once('=')?;
        let value = decode_kconfig_value(value.trim())?;
        match key.trim() {
            "Model" => model = Some(value),
            "LayoutList" => layout_list = Some(value),
            "VariantList" => variant_list = Some(value),
            "Options" => options = Some(value),
            "ResetOldOptions" => reset_old_options = value.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    let model = model
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "pc104".into());
    if !valid_xkb_name(&model) {
        return None;
    }
    let layouts = layout_list?
        .split(',')
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if layouts.is_empty() || layouts.iter().any(|layout| !valid_xkb_name(layout)) {
        return None;
    }
    let variants = match variant_list.unwrap_or_default() {
        value if value.is_empty() => vec![String::new(); layouts.len()],
        value => value.split(',').map(str::to_owned).collect(),
    };
    if variants.len() != layouts.len() || variants.iter().any(|variant| !valid_variant(variant)) {
        return None;
    }
    let options = reset_old_options.then(|| options.unwrap_or_default());
    if options
        .as_deref()
        .is_some_and(|value| !valid_options(value))
    {
        return None;
    }
    Some(KwinLayoutConfig {
        model,
        layouts,
        variants,
        options,
    })
}

fn decode_kconfig_value(value: &str) -> Option<String> {
    let mut decoded = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(character) = chars.next() {
        if character != '\\' {
            decoded.push(character);
            continue;
        }
        decoded.push(match chars.next()? {
            's' => ' ',
            't' => '\t',
            'n' => '\n',
            'r' => '\r',
            '\\' => '\\',
            _ => return None,
        });
    }
    Some(decoded)
}

fn valid_xkb_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-+".contains(&byte))
}

fn valid_variant(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"_-+".contains(&byte))
}

fn valid_options(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"_+:-,".contains(&byte))
}

#[cfg(test)]
mod tests {
    /// XTEST output reads the X11 layout through the shared snapshot; the
    /// Caps Lock mismatches must survive both conversions (WX-1226B-02).
    #[test]
    fn x11_caps_lock_mismatches_survive_the_shared_snapshot() {
        let x11 = wayexpand_backend_x11::X11LayoutSnapshot {
            generation: 7,
            group: 1,
            layout: Some("us,fr".into()),
            caps_lock_mismatches: vec![wayexpand_backend_x11::CapsLockMismatch {
                keycode: 39,
                shift: false,
                level3: true,
            }],
            ..wayexpand_backend_x11::X11LayoutSnapshot::default()
        };
        assert_eq!(
            super::x11_from_shared(super::shared_from_x11(x11.clone())),
            x11
        );
    }

    use super::*;

    #[test]
    fn layout_provider_follows_detected_compositor_not_stale_socket_variables() {
        use wayexpand_backend_selection::Compositor;

        assert_eq!(
            layout_provider_kind(Compositor::Hyprland),
            LayoutProviderKind::Hyprland
        );
        assert_eq!(
            layout_provider_kind(Compositor::Sway),
            LayoutProviderKind::Sway
        );
        assert_eq!(
            layout_provider_kind(Compositor::KdePlasma),
            LayoutProviderKind::Kde
        );
        assert_eq!(
            layout_provider_kind(Compositor::Mir),
            LayoutProviderKind::Mir
        );
        assert_eq!(
            layout_provider_kind(Compositor::Unknown),
            LayoutProviderKind::StaticFallback
        );
        // This is intentionally pure: inherited HYPRLAND_INSTANCE_SIGNATURE
        // and SWAYSOCK values cannot override the already detected session.
        assert_eq!(
            layout_provider_kind(Compositor::Gnome),
            LayoutProviderKind::Gnome
        );
    }

    #[test]
    fn configured_xkb_fallback_is_explicit_and_single_group() {
        let snapshot = snapshot_for_configured_xkb("de", "nodeadkeys", "pc105", "").unwrap();
        assert_eq!(snapshot.layout.as_deref(), Some("de"));
        assert_eq!(snapshot.variant.as_deref(), Some("nodeadkeys"));
        assert_eq!(snapshot.group, 0);
        assert!(snapshot.generation != 0);

        assert!(snapshot_for_configured_xkb("us,de", "", "pc105", "").is_err());
        assert!(snapshot_for_configured_xkb("de", "", "pc105", "not an option").is_err());
    }

    #[test]
    fn mir_can_use_the_explicit_static_layout_without_enabling_imv2_passthrough() {
        let snapshot = snapshot_for_configured_xkb("de", "nodeadkeys", "pc105", "").unwrap();
        let mut provider = StaticLayoutProvider(Some(snapshot));
        assert!(provider.snapshot().is_some());
        assert!(
            !wayexpand_backend_selection::input_method_uses_virtual_keyboard_pass_through(
                wayexpand_backend_selection::Compositor::Mir,
                false,
            )
        );
    }

    #[test]
    fn gnome_layout_uses_live_xkb_source_and_option_generation() {
        let us = snapshot_for_gnome_source("xkb", "us", "us", "pc105", &[]).unwrap();
        let de = snapshot_for_gnome_source(
            "ibus",
            "wayexpand",
            "de+nodeadkeys",
            "pc105",
            &["grp:alt_shift_toggle".into()],
        )
        .unwrap();
        assert_eq!(us.layout.as_deref(), Some("us"));
        assert_eq!(de.layout.as_deref(), Some("de"));
        assert_eq!(de.variant.as_deref(), Some("nodeadkeys"));
        assert_eq!(de.options.as_deref(), Some("grp:alt_shift_toggle"));
        assert_ne!(us.generation, de.generation);
        let different_model = snapshot_for_gnome_source(
            "ibus",
            "wayexpand",
            "de+nodeadkeys",
            "pc104",
            &["grp:alt_shift_toggle".into()],
        )
        .unwrap();
        assert_ne!(de.generation, different_model.generation);
    }

    /// A GNOME layout provider over a fake reader that counts its reads and
    /// reports whatever layout `layout` holds.
    fn counting_gnome_provider(
        timings: GnomePollTimings,
        read_delay: Duration,
    ) -> (
        GnomeKeyboardLayoutProvider,
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<Mutex<&'static str>>,
    ) {
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let layout = Arc::new(Mutex::new("us"));
        let (counter, current) = (Arc::clone(&reads), Arc::clone(&layout));
        let provider = GnomeKeyboardLayoutProvider::with_reader(
            Box::new(move || {
                thread::sleep(read_delay);
                counter.fetch_add(1, Ordering::SeqCst);
                let layout = *current.lock().unwrap();
                Ok((
                    "xkb".into(),
                    layout.into(),
                    layout.into(),
                    "pc105".into(),
                    Vec::new(),
                ))
            }),
            timings,
        );
        (provider, reads, layout)
    }

    const FAST_POLL: GnomePollTimings = GnomePollTimings {
        poll: Duration::from_millis(10),
        idle_after: Duration::from_millis(80),
        fresh_wait: Duration::from_secs(2),
    };

    #[test]
    fn gnome_layout_poll_stops_while_nothing_asks_and_resumes_on_request() {
        let (mut provider, reads, layout) = counting_gnome_provider(FAST_POLL, Duration::ZERO);
        // The startup read, then nothing: no request has been made.
        thread::sleep(Duration::from_millis(200));
        assert_eq!(reads.load(Ordering::SeqCst), 1);

        // The layout changed while idle; the first request sees the change
        // because it waits for a fresh read.
        *layout.lock().unwrap() = "de";
        let snapshot = provider.snapshot().expect("a fresh layout");
        assert_eq!(snapshot.layout.as_deref(), Some("de"));
        assert_eq!(reads.load(Ordering::SeqCst), 2);

        // Requests keep it polling.
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(150) {
            assert!(provider.snapshot().is_some());
            thread::sleep(Duration::from_millis(5));
        }
        let hot = reads.load(Ordering::SeqCst);
        assert!(hot >= 6, "only {hot} reads while layouts were requested");

        // And it stops again once they stop.
        thread::sleep(Duration::from_millis(250));
        let idle = reads.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(200));
        assert_eq!(reads.load(Ordering::SeqCst), idle);
    }

    #[test]
    fn a_request_after_idle_reports_no_layout_rather_than_a_stale_one() {
        let timings = GnomePollTimings {
            fresh_wait: Duration::from_millis(50),
            ..FAST_POLL
        };
        // Reads take longer than the request is willing to wait.
        let (mut provider, _, _) = counting_gnome_provider(timings, Duration::from_millis(150));
        thread::sleep(Duration::from_millis(300));
        let started = Instant::now();
        assert!(provider.snapshot().is_none());
        assert!(started.elapsed() < Duration::from_millis(140));
    }

    #[test]
    fn no_request_gets_the_stale_layout_while_the_fresh_read_is_slow() {
        let timings = GnomePollTimings {
            idle_after: Duration::from_millis(400),
            fresh_wait: Duration::from_millis(40),
            ..FAST_POLL
        };
        let (mut provider, _, layout) =
            counting_gnome_provider(timings, Duration::from_millis(200));
        // Idle with US cached; the user switches to German.
        thread::sleep(Duration::from_millis(900));
        *layout.lock().unwrap() = "de";
        // The waking request gives up before the slow read finishes, and
        // so does the next one: neither may fall back to the cached US.
        assert!(provider.snapshot().is_none());
        assert!(provider.snapshot().is_none());
        // Once the fresh read lands, requests see German. Keep asking rather
        // than sleeping a fixed time, so a loaded runner that delays the read
        // cannot fail the test, and every answer before then must still be
        // "no layout", never the cached US.
        let deadline = Instant::now() + Duration::from_secs(5);
        let snapshot = loop {
            if let Some(snapshot) = provider.snapshot() {
                break snapshot;
            }
            assert!(Instant::now() < deadline, "the fresh read never landed");
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(snapshot.layout.as_deref(), Some("de"));
    }

    #[test]
    fn gnome_layout_refuses_ibus_and_malformed_source_ids() {
        assert!(snapshot_for_gnome_source("ibus", "wayexpand", "", "pc105", &[]).is_err());
        assert!(snapshot_for_gnome_source("other", "source", "us", "pc105", &[]).is_err());
        assert!(snapshot_for_gnome_source("xkb", "us", "us;rm", "pc105", &[]).is_err());
        assert!(
            snapshot_for_gnome_source("xkb", "us", "xkb:us:variant:lang:extra", "pc105", &[])
                .is_err()
        );
        assert!(snapshot_for_gnome_source("xkb", "us", "us", "", &[]).is_err());
    }

    fn hypr_keyboard(layout: &str, active_keymap: &str) -> HyprKeyboard {
        HyprKeyboard {
            name: "kbd".into(),
            main: true,
            rules: "evdev".into(),
            model: "pc105".into(),
            layout: layout.into(),
            variant: "".into(),
            options: "".into(),
            active_keymap: active_keymap.into(),
        }
    }

    #[test]
    fn hyprland_snapshot_matches_active_group_in_xkb_keymap() {
        let first = snapshot_for_hyprland_devices(HyprDevices {
            keyboards: vec![hypr_keyboard("us,de", "German")],
        })
        .unwrap();
        let second = snapshot_for_hyprland_devices(HyprDevices {
            keyboards: vec![hypr_keyboard("us,de", "English (US)")],
        })
        .unwrap();
        assert_eq!(first.group, 1);
        assert_eq!(second.group, 0);
        assert_ne!(first.generation, second.generation);
        assert_eq!(first.layout.as_deref(), Some("us,de"));
    }

    #[test]
    fn parses_hyprland_device_socket_shape() {
        let devices: HyprDevices = serde_json::from_str(
            r#"{"keyboards":[{"name":"kbd","rules":"evdev","model":"pc105","layout":"us","variant":"","options":"","active_keymap":"English (US)","main":true}]}"#,
        )
        .unwrap();
        let snapshot = snapshot_for_hyprland_devices(devices).unwrap();
        assert_eq!(snapshot.group, 0);
    }

    #[test]
    fn hyprland_layout_event_is_recognized_without_matching_other_events() {
        assert!(is_hyprland_active_layout_event(
            b"activelayout>>AT Translated Set 2 keyboard,English (US)\n"
        ));
        assert!(is_hyprland_active_layout_event(
            b"activelayout>>kbd,German\r\n"
        ));
        assert!(!is_hyprland_active_layout_event(
            b"activewindow>>0x1234,title\n"
        ));
        assert!(!is_hyprland_active_layout_event(
            b"windowtitle>>0x1234,title\n"
        ));
    }

    #[test]
    fn hyprland_snapshot_rejects_unknown_or_ambiguous_layouts() {
        assert!(snapshot_for_hyprland_devices(HyprDevices {
            keyboards: vec![hypr_keyboard("us,de", "Unknown layout")],
        })
        .is_err());
        assert!(snapshot_for_hyprland_devices(HyprDevices { keyboards: vec![] }).is_err());
    }

    #[test]
    fn hyprland_uses_the_main_keyboard_and_keeps_distinct_device_layouts() {
        let mut secondary = hypr_keyboard("us", "English (US)");
        secondary.name = "AT Translated Set 2 keyboard".into();
        secondary.main = false;
        let mut active = hypr_keyboard("de", "German");
        active.name = "usb-keyboard".into();
        let snapshots = snapshots_for_hyprland_devices(HyprDevices {
            keyboards: vec![secondary, active],
        })
        .unwrap();

        assert_eq!(snapshots.main.layout.as_deref(), Some("de"));
        assert_eq!(snapshots.main.group, 0);
        let physical_us = snapshots
            .devices
            .by_name
            .get(&normalize_keyboard_name("AT Translated Set 2 keyboard"))
            .unwrap();
        let physical_de = snapshots.devices.by_name.get("usbkeyboard").unwrap();
        assert_eq!(physical_us.layout.as_deref(), Some("us"));
        assert_eq!(physical_de.layout.as_deref(), Some("de"));
        assert_ne!(physical_us.generation, physical_de.generation);
    }

    #[test]
    fn identical_names_with_different_maps_are_refused_per_device() {
        let mut first = hypr_keyboard("us", "English (US)");
        first.main = false;
        let second = hypr_keyboard("de", "German");
        let snapshots = snapshots_for_hyprland_devices(HyprDevices {
            keyboards: vec![first, second],
        })
        .unwrap();
        assert!(snapshots.devices.ambiguous.contains("kbd"));
        assert!(!snapshots.devices.by_name.contains_key("kbd"));
    }

    #[test]
    fn parses_kde_layouts_and_parallel_variants() {
        let config = parse_kwin_layout_config(
            "[Other]\nModel=ignored\n[Layout]\nLayoutList=us,de\nVariantList=,nodeadkeys\nModel=pc105\nOptions=grp:alt_shift_toggle\nResetOldOptions=true\n",
        )
        .unwrap();
        assert_eq!(config.model, "pc105");
        assert_eq!(config.layouts, ["us", "de"]);
        assert_eq!(config.variants, ["", "nodeadkeys"]);
        assert_eq!(config.options.as_deref(), Some("grp:alt_shift_toggle"));
    }

    #[test]
    fn rejects_mismatched_layout_and_variant_lists() {
        assert!(
            parse_kwin_layout_config("[Layout]\nLayoutList=us,de\nVariantList=nodeadkeys\n")
                .is_none()
        );
    }

    #[test]
    fn ignores_saved_options_when_kwin_does_not_reset_them() {
        let config = parse_kwin_layout_config(
            "[Layout]\nLayoutList=us\nOptions=grp:alt_shift_toggle\nResetOldOptions=false\n",
        )
        .unwrap();
        assert_eq!(config.options, None);
    }

    #[test]
    fn snapshot_requires_a_matching_compositor_layout_list_and_valid_group() {
        let config = parse_kwin_layout_config(
            "[Layout]\nModel=pc105\nLayoutList=us,de\nVariantList=,nodeadkeys\n",
        )
        .unwrap();
        assert!(
            snapshot_for_config(config.clone(), vec![("us".into(), "".into())], 0, None).is_err()
        );
        assert!(snapshot_for_config(
            config.clone(),
            vec![("us".into(), "".into()), ("de".into(), "".into())],
            2,
            None
        )
        .is_err());
        assert!(snapshot_for_config(
            config,
            vec![("us".into(), "".into()), ("de".into(), "".into())],
            0,
            None
        )
        .is_err());
    }

    #[test]
    fn active_group_changes_snapshot_generation() {
        let config = parse_kwin_layout_config(
            "[Layout]\nModel=pc105\nLayoutList=us,de\nVariantList=,nodeadkeys\n",
        )
        .unwrap();
        let layouts = vec![("us".into(), "".into()), ("de".into(), "nodeadkeys".into())];
        let config = KwinLayoutConfig {
            variants: vec!["".into(), "nodeadkeys".into()],
            ..config
        };
        let first = snapshot_for_config(config.clone(), layouts.clone(), 0, None).unwrap();
        let second = snapshot_for_config(config, layouts, 1, None).unwrap();
        assert_ne!(first.generation, second.generation);
        assert_eq!(second.group, 1);
    }

    #[test]
    #[ignore = "requires a live KDE session and systemd-localed"]
    fn live_kwin_layout_agrees_with_trusted_keyboard_configuration() {
        let connection = connect_kwin().unwrap();
        let proxy = Proxy::new(
            &connection,
            "org.kde.keyboard",
            "/Layouts",
            "org.kde.KeyboardLayouts",
        )
        .unwrap();
        let locale_connection = connect_locale1().ok();
        let locale_proxy = locale_connection.as_ref().and_then(|connection| {
            Proxy::new(
                connection,
                "org.freedesktop.locale1",
                "/org/freedesktop/locale1",
                "org.freedesktop.locale1",
            )
            .ok()
        });
        let config = read_layout_config(locale_proxy.as_ref()).unwrap();
        let snapshot = query_snapshot(&proxy, &config).unwrap();
        assert_eq!(snapshot.group, 0);
        assert_eq!(snapshot.layout.as_deref(), Some("us"));
    }

    #[test]
    #[ignore = "manual five-second idle measurement; observe with dbus-monitor and pidstat"]
    fn live_kwin_layout_provider_idle_measurement() {
        let mut provider = KwinKeyboardLayoutProvider::new();
        assert!(provider.snapshot().is_some());
        thread::sleep(Duration::from_secs(5));
        assert!(provider.snapshot().is_some());
    }
}
