//! Sway keyboard layout for raw evdev capture.
//!
//! Sway's IPC reports, per input device, the XKB layout *names* and the
//! active layout index, but not the rules, model, variants or options that
//! produced the keymap. The compiled keymap itself is available over Wayland:
//! wlroots sends the seat keyboard's keymap to every `wl_keyboard`, and sends
//! it again whenever the seat switches keyboards. This provider keeps every
//! keymap it receives, keyed by its layout names, and pairs each physical
//! keyboard reported by IPC with the keymap whose names match.
//!
//! Layout names do not identify a keymap: two keyboards can share them while
//! their XKB options differ (Caps Lock as Escape, another AltGr, a Compose
//! key). When two different keymaps arrive under the same names, nothing
//! says which keyboard uses which, so every keyboard with those names fails
//! closed until Sway reports a keymap change (after which the most recent
//! keymap is trusted again) or the Wayland connection is re-established.
//! Until the second keymap has been seen, keyboards sharing layout names are
//! assumed to share the keymap.
//!
//! Only the Wayland seat chosen by the shared seat selection (honouring
//! `WAYEXPAND_SEAT`) is used, both for keymaps and for Sway's device list.
//! Without an identifiable seat there is no snapshot.
//!
//! Virtual keyboards (including WayExpand's own output keyboard) have no
//! `libinput` section in `GET_INPUTS` and upload generated keymaps whose
//! layouts are unnamed, so they never stand in for a physical keyboard.
//! A device whose keymap has not been seen yet, or whose name is shared by
//! devices that disagree, gets no snapshot: its keys fail closed.

use super::{normalize_keyboard_name, sleep_or_stop, INITIAL_SNAPSHOT_WAIT};
use std::collections::{hash_map::DefaultHasher, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wayexpand_core::{select_wayland_seat, WaylandSeatCandidate};

use serde_json::Value;
use wayexpand_backend_evdev::{KeyboardLayoutProvider, KeyboardLayoutSnapshot};
use wayexpand_backend_ipc_window::sway::{query_seats, SwayInputEvent, SwayInputEvents};
use wayland_client::{
    protocol::{wl_keyboard, wl_registry, wl_seat},
    Connection, Dispatch, QueueHandle, WEnum,
};
use xkbcommon_rs::{Context, Keymap, KeymapFormat};

const IPC_TIMEOUT: Duration = Duration::from_millis(500);
const RECONCILE_INTERVAL: Duration = Duration::from_secs(5);
const RECONNECT_INTERVAL: Duration = Duration::from_secs(2);
const WAYLAND_POLL_INTERVAL: Duration = Duration::from_millis(100);
const MAX_KEYMAP_BYTES: u32 = 4 * 1024 * 1024;
/// Distinct layout-name sets kept at once; a session normally has one or two.
const MAX_CACHED_KEYMAPS: usize = 16;

/// Keymaps received from the compositor, keyed by their layout names.
pub(super) struct KeymapCache {
    by_names: HashMap<Vec<String>, KeymapEntry>,
    /// Whether one keymap applies to every keyboard, so the most recent one
    /// for a set of names is authoritative. Otherwise keyboards can differ
    /// under the same names and a second, different keymap is a conflict.
    seat_wide: bool,
    /// `wl_seat.name` of the seat the keymaps came from, when it has one.
    pub(super) seat: Option<String>,
}

struct KeymapEntry {
    latest: Arc<str>,
    /// When `latest` arrived.
    received: Instant,
    /// Different keymaps arrived under these names: no keyboard with them
    /// can be translated.
    conflicting: bool,
    /// `latest` is what made the entry conflicting; an earlier
    /// disagreement did not. Only such a conflict can be explained by a
    /// keyboard's reported keymap change.
    conflict_from_latest: bool,
    /// The compositor reported that a keyboard with these names changed
    /// its keymap, and no keymap has arrived since: `latest` may be the
    /// old one, so it is not used, and the next keymap replaces it.
    awaiting_fresh: bool,
}

/// A keymap that arrived this shortly before the compositor reported the
/// change is taken as the changed keymap: the Wayland keymap event and the
/// IPC event travel separately and either can come first.
const FRESH_KEYMAP_WINDOW: Duration = Duration::from_secs(1);

impl KeymapCache {
    /// A cache for a compositor that applies one keymap to every keyboard.
    pub(super) fn seat_wide() -> Self {
        Self {
            by_names: HashMap::new(),
            seat_wide: true,
            seat: None,
        }
    }

    /// A cache for a compositor whose keyboards can each have a keymap.
    pub(super) fn per_device() -> Self {
        Self {
            seat_wide: false,
            ..Self::seat_wide()
        }
    }

    /// The keymap for these layout names, unless none was received or
    /// different ones were.
    pub(super) fn get(&self, names: &[String]) -> Option<&Arc<str>> {
        self.by_names
            .get(names)
            .filter(|entry| !entry.conflicting && !entry.awaiting_fresh)
            .map(|entry| &entry.latest)
    }

    pub(super) fn insert(&mut self, names: Vec<String>, text: Arc<str>) {
        self.insert_at(names, text, Instant::now());
    }

    fn insert_at(&mut self, names: Vec<String>, text: Arc<str>, now: Instant) {
        let seat_wide = self.seat_wide;
        if let Some(entry) = self.by_names.get_mut(&names) {
            if entry.awaiting_fresh {
                // The first keymap after a reported change is the changed
                // keyboard's: it replaces the one it had. (An entry is
                // only withheld this way while it has no conflict.)
                entry.awaiting_fresh = false;
            } else if entry.latest != text && !seat_wide {
                entry.conflict_from_latest = !entry.conflicting;
                entry.conflicting = true;
            } else if entry.latest != text {
                entry.conflict_from_latest = false;
            }
            entry.latest = text;
            entry.received = now;
            return;
        }
        if self.by_names.len() >= MAX_CACHED_KEYMAPS {
            return;
        }
        self.by_names.insert(
            names,
            KeymapEntry {
                latest: text,
                received: now,
                conflicting: false,
                conflict_from_latest: false,
                awaiting_fresh: false,
            },
        );
    }

    /// The compositor changed the keymap of a keyboard with each of these
    /// layout names, or of an unknown keyboard (`None`). Only those entries
    /// are reconsidered: a change elsewhere says nothing about keyboards
    /// that already disagree, so their conflicts stay.
    ///
    /// For an affected entry, a keymap that arrived just before the report
    /// is the changed keyboard's new one: a conflict it alone caused is
    /// cleared. A conflict that was already there stays, since the other
    /// keyboard may still differ. An entry without a conflict is withheld
    /// until the next keymap arrives, unless that keymap already did. An
    /// unknown change withholds every entry without a conflict.
    pub(super) fn keymap_changed(&mut self, layouts: Option<&[Vec<String>]>) {
        self.keymap_changed_at(layouts, Instant::now());
    }

    fn keymap_changed_at(&mut self, layouts: Option<&[Vec<String>]>, now: Instant) {
        for (names, entry) in &mut self.by_names {
            let affected = layouts.is_none_or(|layouts| layouts.contains(names));
            if !affected {
                continue;
            }
            let fresh = layouts.is_some()
                && now.saturating_duration_since(entry.received) <= FRESH_KEYMAP_WINDOW;
            if entry.conflicting {
                if fresh && entry.conflict_from_latest {
                    entry.conflicting = false;
                    entry.conflict_from_latest = false;
                }
            } else if !fresh {
                entry.awaiting_fresh = true;
            }
        }
    }

    pub(super) fn clear(&mut self) {
        self.by_names.clear();
        self.seat = None;
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.by_names.is_empty()
    }
}

#[derive(Default)]
struct Published {
    main: Option<KeyboardLayoutSnapshot>,
    by_name: HashMap<String, KeyboardLayoutSnapshot>,
    ambiguous: HashSet<String>,
}

struct Shared {
    keymaps: Mutex<KeymapCache>,
    published: Mutex<Published>,
    /// Serializes refreshes from the IPC and Wayland threads, and holds
    /// whether the IPC input subscription is live. Without it a layout
    /// switch could go unseen, so no snapshot is published; a refresh that
    /// started before a disconnect finishes before the disconnect withdraws
    /// its result.
    refresh: Mutex<bool>,
    first_attempt: Mutex<bool>,
    ready: Condvar,
}

pub(crate) struct SwayKeyboardLayoutProvider {
    shared: Arc<Shared>,
    stopping: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
}

impl SwayKeyboardLayoutProvider {
    pub(crate) fn new() -> Self {
        let shared = Arc::new(Shared {
            keymaps: Mutex::new(KeymapCache::per_device()),
            published: Mutex::new(Published::default()),
            refresh: Mutex::new(false),
            first_attempt: Mutex::new(false),
            ready: Condvar::new(),
        });
        let stopping = Arc::new(AtomicBool::new(false));
        let mut workers = Vec::new();
        for (name, worker) in [
            (
                "wayexpand-sway-keymap",
                keymap_worker as fn(Arc<Shared>, Arc<AtomicBool>),
            ),
            ("wayexpand-sway-layout", layout_worker),
        ] {
            let worker_shared = Arc::clone(&shared);
            let worker_stopping = Arc::clone(&stopping);
            if let Ok(handle) = thread::Builder::new()
                .name(name.into())
                .spawn(move || worker(worker_shared, worker_stopping))
            {
                workers.push(handle);
            }
        }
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
            workers,
        }
    }
}

impl KeyboardLayoutProvider for SwayKeyboardLayoutProvider {
    fn snapshot(&mut self) -> Option<KeyboardLayoutSnapshot> {
        self.shared.published.lock().ok()?.main.clone()
    }

    fn has_device_specific_snapshots(&self) -> bool {
        true
    }

    fn snapshot_for_device(&mut self, device_name: &str) -> Option<KeyboardLayoutSnapshot> {
        let name = normalize_keyboard_name(device_name);
        let published = self.shared.published.lock().ok()?;
        if published.ambiguous.contains(&name) {
            return None;
        }
        published.by_name.get(&name).cloned()
    }
}

impl Drop for SwayKeyboardLayoutProvider {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

fn mark_attempted(shared: &Shared) {
    if let Ok(mut attempted) = shared.first_attempt.lock() {
        *attempted = true;
        shared.ready.notify_all();
    }
}

fn store(shared: &Shared, published: Published) {
    if let Ok(mut current) = shared.published.lock() {
        *current = published;
    }
}

/// Re-read Sway's input devices and pair each physical keyboard with a
/// cached keymap.
fn refresh(shared: &Shared) {
    refresh_with(shared, &query_seats);
}

type SeatsQuery = dyn Fn(Duration) -> Result<Value, wayexpand_backend_ipc_window::IpcWindowError>;

fn refresh_with(shared: &Shared, query: &SeatsQuery) {
    if let Ok(subscribed) = shared.refresh.lock() {
        refresh_locked(shared, *subscribed, query);
    }
}

/// Record whether the IPC input subscription is live and republish
/// accordingly.
fn set_subscribed(shared: &Shared, live: bool) {
    set_subscribed_with(shared, live, &query_seats);
}

fn set_subscribed_with(shared: &Shared, live: bool, query: &SeatsQuery) {
    if let Ok(mut subscribed) = shared.refresh.lock() {
        *subscribed = live;
        refresh_locked(shared, live, query);
    }
    mark_attempted(shared);
}

/// Must be called with `shared.refresh` held.
fn refresh_locked(shared: &Shared, subscribed: bool, query: &SeatsQuery) {
    if !subscribed {
        store(shared, Published::default());
        return;
    }
    let published = match query(IPC_TIMEOUT) {
        Ok(seats) => match shared.keymaps.lock() {
            Ok(keymaps) => snapshots_for_seats(&seats, &keymaps),
            Err(_) => Published::default(),
        },
        Err(error) => {
            tracing::debug!(%error, "Sway seats could not be read");
            Published::default()
        }
    };
    store(shared, published);
}

/// The input devices of the seat the keymaps came from, from a `GET_SEATS`
/// reply. A seat without a name is accepted only when it is Sway's only one.
fn seat_devices<'a>(seats: &'a Value, keymaps: &KeymapCache) -> Option<&'a Value> {
    let seats = seats.as_array()?;
    let seat = match keymaps.seat.as_deref() {
        Some(name) => {
            let mut matching = seats
                .iter()
                .filter(|seat| seat.get("name").and_then(Value::as_str) == Some(name));
            let seat = matching.next()?;
            matching.next().is_none().then_some(seat)?
        }
        None if seats.len() == 1 => &seats[0],
        None => return None,
    };
    seat.get("devices")
}

fn snapshots_for_seats(seats: &Value, keymaps: &KeymapCache) -> Published {
    match seat_devices(seats, keymaps) {
        Some(devices) => snapshots_for_inputs(devices, keymaps),
        None => Published::default(),
    }
}

/// A physical keyboard as reported by `GET_INPUTS`.
#[derive(Debug, PartialEq, Eq)]
struct SwayKeyboard {
    name: String,
    layout_names: Vec<String>,
    active_index: u32,
}

/// Physical keyboards in a `GET_INPUTS` reply. Virtual keyboards lack the
/// `libinput` section, and entries with unusable layout data are skipped
/// (their keys fail closed).
fn physical_keyboards(inputs: &Value) -> Vec<SwayKeyboard> {
    let Some(devices) = inputs.as_array() else {
        return Vec::new();
    };
    devices
        .iter()
        .filter(|device| device.get("type").and_then(Value::as_str) == Some("keyboard"))
        .filter(|device| device.get("libinput").is_some_and(Value::is_object))
        .filter_map(|device| {
            let name = device.get("name")?.as_str()?.to_owned();
            let layout_names = device
                .get("xkb_layout_names")?
                .as_array()?
                .iter()
                .map(|name| name.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()?;
            let active_index =
                u32::try_from(device.get("xkb_active_layout_index")?.as_u64()?).ok()?;
            (!layout_names.is_empty()
                && layout_names.iter().all(|name| !name.is_empty())
                && (active_index as usize) < layout_names.len())
            .then_some(SwayKeyboard {
                name,
                layout_names,
                active_index,
            })
        })
        .collect()
}

fn snapshot_for(keyboard: &SwayKeyboard, keymap: &Arc<str>) -> KeyboardLayoutSnapshot {
    let mut hasher = DefaultHasher::new();
    keymap.hash(&mut hasher);
    keyboard.active_index.hash(&mut hasher);
    KeyboardLayoutSnapshot {
        generation: hasher.finish(),
        group: keyboard.active_index,
        rules: None,
        model: None,
        layout: None,
        variant: None,
        options: None,
        keymap: Some(Arc::clone(keymap)),
        x11_caps_lock_mismatches: Vec::new(),
    }
}

fn snapshots_for_inputs(inputs: &Value, keymaps: &KeymapCache) -> Published {
    let mut published = Published::default();
    let mut main: Option<Option<KeyboardLayoutSnapshot>> = None;
    for keyboard in physical_keyboards(inputs) {
        let name = normalize_keyboard_name(&keyboard.name);
        let snapshot = keymaps
            .get(&keyboard.layout_names)
            .map(|keymap| snapshot_for(&keyboard, keymap));
        // The seat-wide snapshot exists only while every physical keyboard
        // resolves to the same keymap and group.
        main = Some(match main {
            None => snapshot.clone(),
            Some(previous) if previous == snapshot => previous,
            Some(_) => None,
        });
        if name.is_empty() || published.ambiguous.contains(&name) {
            continue;
        }
        let Some(snapshot) = snapshot else {
            published.by_name.remove(&name);
            published.ambiguous.insert(name);
            continue;
        };
        match published.by_name.get(&name) {
            Some(previous) if previous.generation != snapshot.generation => {
                published.by_name.remove(&name);
                published.ambiguous.insert(name);
            }
            Some(_) => {}
            None => {
                published.by_name.insert(name, snapshot);
            }
        }
    }
    published.main = main.flatten();
    published
}

fn layout_worker(shared: Arc<Shared>, stopping: Arc<AtomicBool>) {
    while !stopping.load(Ordering::Acquire) {
        match SwayInputEvents::subscribe(IPC_TIMEOUT) {
            Ok(mut events) => {
                // Subscribe first so a change racing this query is delivered
                // as an event instead of being lost.
                set_subscribed(&shared, true);
                let mut reconcile_at = Instant::now() + RECONCILE_INTERVAL;
                while !stopping.load(Ordering::Acquire) {
                    let deadline =
                        reconcile_at.min(Instant::now() + super::LAYOUT_STOP_CHECK_INTERVAL);
                    match events.next(deadline) {
                        Ok(SwayInputEvent::KeymapChanged(layouts)) => {
                            if let Ok(mut keymaps) = shared.keymaps.lock() {
                                keymaps.keymap_changed(layouts.as_deref());
                            }
                            refresh(&shared);
                            reconcile_at = Instant::now() + RECONCILE_INTERVAL;
                        }
                        Ok(SwayInputEvent::Changed) => {
                            refresh(&shared);
                            reconcile_at = Instant::now() + RECONCILE_INTERVAL;
                        }
                        Ok(SwayInputEvent::Idle) => {
                            if Instant::now() >= reconcile_at {
                                refresh(&shared);
                                reconcile_at = Instant::now() + RECONCILE_INTERVAL;
                            }
                        }
                        Err(error) => {
                            tracing::debug!(%error, "Sway input event subscription ended");
                            set_subscribed(&shared, false);
                            break;
                        }
                    }
                }
            }
            Err(error) => {
                tracing::debug!(%error, "Sway input events are unavailable");
                set_subscribed(&shared, false);
            }
        }
        sleep_or_stop(&stopping, RECONNECT_INTERVAL);
    }
}

/// Decode a `wl_keyboard.keymap` payload and return it with its layout names.
/// Keymaps without named layouts (generated by virtual keyboards) are
/// rejected: they cannot be matched to a physical keyboard.
fn decode_keymap(fd: OwnedFd, size: u32) -> Option<(Vec<String>, Arc<str>)> {
    if size == 0 || size > MAX_KEYMAP_BYTES {
        return None;
    }
    let mut file = std::fs::File::from(fd);
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut bytes = vec![0; size as usize];
    file.read_exact(&mut bytes).ok()?;
    if bytes.last() == Some(&0) {
        bytes.pop();
    }
    let text = String::from_utf8(bytes).ok()?;
    let names = keymap_layout_names(&text)?;
    Some((names, Arc::from(text)))
}

pub(super) fn keymap_layout_names(text: &str) -> Option<Vec<String>> {
    let keymap =
        Keymap::new_from_string(Context::new(0).ok()?, text, KeymapFormat::TextV1, 0).ok()?;
    let names = (0..keymap.num_layouts())
        .map(|group| keymap.layout_get_name(group).map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    (!names.is_empty() && names.iter().all(|name| !name.is_empty())).then_some(names)
}

#[derive(Default)]
struct WaylandState {
    seats: Vec<SeatCandidate>,
    /// Global name of the selected seat, once chosen.
    selected: Option<u32>,
    selected_lost: bool,
    received: Vec<(Vec<String>, Arc<str>)>,
}

struct SeatCandidate {
    global_name: u32,
    proxy: wl_seat::WlSeat,
    name: Option<String>,
    has_keyboard: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for WaylandState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == "wl_seat" => {
                let proxy = registry.bind(name, version.min(7), queue, name);
                state.seats.push(SeatCandidate {
                    global_name: name,
                    proxy,
                    name: None,
                    has_keyboard: false,
                });
            }
            wl_registry::Event::GlobalRemove { name } => {
                if state.selected == Some(name) {
                    state.selected_lost = true;
                }
                state.seats.retain(|seat| seat.global_name != name);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, u32> for WaylandState {
    fn event(
        state: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        global_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(seat) = state
            .seats
            .iter_mut()
            .find(|seat| seat.global_name == *global_name)
        else {
            return;
        };
        match event {
            wl_seat::Event::Name { name } => seat.name = Some(name),
            wl_seat::Event::Capabilities { capabilities } => {
                seat.has_keyboard = matches!(
                    capabilities,
                    WEnum::Value(value) if value.contains(wl_seat::Capability::Keyboard)
                );
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // This client never has keyboard focus, so only keymap and
        // repeat-info events arrive; no key or text content is delivered.
        if let wl_keyboard::Event::Keymap { format, fd, size } = event {
            if format == WEnum::Value(wl_keyboard::KeymapFormat::XkbV1) {
                if let Some(keymap) = decode_keymap(fd, size) {
                    state.received.push(keymap);
                }
            }
        }
    }
}

fn keymap_worker(shared: Arc<Shared>, stopping: Arc<AtomicBool>) {
    let worker_shared = Arc::clone(&shared);
    keymap_loop(
        "Sway",
        &shared.keymaps,
        &move || refresh(&worker_shared),
        &stopping,
    );
}

/// Collect the compositor's named keymaps into `keymaps` until `stopping`,
/// reconnecting after errors, and call `changed` after each batch. Shared by
/// the compositors whose IPC names layouts but does not send the keymap.
pub(super) fn keymap_loop(
    compositor: &str,
    keymaps: &Mutex<KeymapCache>,
    changed: &dyn Fn(),
    stopping: &AtomicBool,
) {
    while !stopping.load(Ordering::Acquire) {
        if let Err(error) = run_keymap_connection(keymaps, changed, stopping) {
            tracing::debug!(%error, compositor, "keymap connection ended");
        }
        // Keymap changes are unseen until the next connection, which gets
        // the current keymap when it creates its keyboard. Until then no
        // cached keymap may be trusted, even under the same layout names:
        // XKB options can change without changing them.
        forget_keymaps(keymaps, changed);
        sleep_or_stop(stopping, RECONNECT_INTERVAL);
    }
}

pub(super) fn forget_keymaps(keymaps: &Mutex<KeymapCache>, changed: &dyn Fn()) {
    if let Ok(mut keymaps) = keymaps.lock() {
        keymaps.clear();
    }
    changed();
}

fn run_keymap_connection(
    cache: &Mutex<KeymapCache>,
    changed: &dyn Fn(),
    stopping: &AtomicBool,
) -> anyhow::Result<()> {
    let connection = Connection::connect_to_env()?;
    let mut queue = connection.new_event_queue();
    let handle = queue.handle();
    connection.display().get_registry(&handle, ());
    let mut state = WaylandState::default();
    // The first roundtrip announces the seats, the second their names and
    // capabilities.
    queue.roundtrip(&mut state)?;
    queue.roundtrip(&mut state)?;
    let candidates = state
        .seats
        .iter()
        .map(|seat| WaylandSeatCandidate {
            name: seat.name.as_deref(),
            has_keyboard: seat.has_keyboard,
        })
        .collect::<Vec<_>>();
    let preferred = std::env::var("WAYEXPAND_SEAT").ok();
    let selected = select_wayland_seat(&candidates, preferred.as_deref())?;
    let seat = &state.seats[selected];
    let (seat_proxy, seat_name) = (seat.proxy.clone(), seat.name.clone());
    state.selected = Some(seat.global_name);
    if let Ok(mut keymaps) = cache.lock() {
        keymaps.seat = seat_name;
    }
    let keyboard = seat_proxy.get_keyboard(&handle, ());
    queue.roundtrip(&mut state)?;
    while !stopping.load(Ordering::Acquire) {
        if state.selected_lost {
            anyhow::bail!("the selected Wayland seat was removed");
        }
        if !state.received.is_empty() {
            if let Ok(mut keymaps) = cache.lock() {
                for (names, text) in state.received.drain(..) {
                    keymaps.insert(names, text);
                }
            }
            changed();
        }
        queue.dispatch_pending(&mut state)?;
        connection.flush()?;
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let timeout = rustix::event::Timespec {
            tv_sec: 0,
            tv_nsec: WAYLAND_POLL_INTERVAL.as_nanos() as _,
        };
        let polled = {
            let fd = guard.connection_fd();
            let mut fds = [rustix::event::PollFd::new(
                &fd,
                rustix::event::PollFlags::IN,
            )];
            rustix::event::poll(&mut fds, Some(&timeout))
        };
        match polled {
            Ok(0) | Err(rustix::io::Errno::INTR) => drop(guard),
            Ok(_) => {
                guard.read()?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    keyboard.release();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn us_de_keymap() -> String {
        let keymap = Keymap::new_from_names(
            Context::new(0).unwrap(),
            Some(xkbcommon_rs::xkb_keymap::RuleNames {
                rules: Some("evdev".into()),
                model: Some("pc105".into()),
                layout: Some("us,de".into()),
                variant: Some(",".into()),
                options: None,
            }),
            0,
        )
        .unwrap();
        keymap.get_as_string(KeymapFormat::TextV1).unwrap()
    }

    fn keyboard(name: &str, names: &[&str], index: u64, physical: bool) -> Value {
        let mut device = json!({
            "identifier": format!("1:1:{name}"),
            "name": name,
            "type": "keyboard",
            "xkb_layout_names": names,
            "xkb_active_layout_index": index,
        });
        if physical {
            device["libinput"] = json!({"send_events": "enabled"});
        }
        device
    }

    #[test]
    fn compiled_keymap_reports_its_layout_names() {
        let names = keymap_layout_names(&us_de_keymap()).unwrap();
        assert_eq!(names.len(), 2);
        assert!(names.iter().all(|name| !name.is_empty()));
    }

    #[test]
    fn physical_keyboards_get_the_keymap_with_matching_names_and_group() {
        let text = us_de_keymap();
        let names = keymap_layout_names(&text).unwrap();
        let mut cache = KeymapCache::per_device();
        cache.insert(names.clone(), Arc::from(text));
        let name_refs = names.iter().map(String::as_str).collect::<Vec<_>>();
        let inputs = json!([
            keyboard("AT Translated Set 2 keyboard", &name_refs, 1, true),
            // WayExpand's own output keyboard and other virtual keyboards
            // are never matched.
            keyboard("virtual keyboard", &name_refs, 0, false),
            json!({"name": "Touchpad", "type": "pointer", "libinput": {}}),
        ]);

        let published = snapshots_for_inputs(&inputs, &cache);

        let snapshot = published
            .by_name
            .get(&normalize_keyboard_name("AT Translated Set 2 keyboard"))
            .expect("the physical keyboard resolves");
        assert_eq!(snapshot.group, 1);
        assert!(snapshot.keymap.is_some());
        assert_eq!(published.main.as_ref(), Some(snapshot));
        assert!(!published
            .by_name
            .contains_key(&normalize_keyboard_name("virtual keyboard")));
    }

    #[test]
    fn keyboards_without_a_seen_keymap_or_with_conflicts_fail_closed() {
        let text = us_de_keymap();
        let names = keymap_layout_names(&text).unwrap();
        let mut cache = KeymapCache::per_device();
        cache.insert(names.clone(), Arc::from(text));
        let name_refs = names.iter().map(String::as_str).collect::<Vec<_>>();
        let inputs = json!([
            keyboard("Main keyboard", &name_refs, 0, true),
            keyboard("Other keyboard", &["Unseen"], 0, true),
            // Two devices sharing a name but in different groups.
            keyboard("Twin", &name_refs, 0, true),
            keyboard("Twin", &name_refs, 1, true),
        ]);

        let published = snapshots_for_inputs(&inputs, &cache);

        assert!(published
            .by_name
            .contains_key(&normalize_keyboard_name("Main keyboard")));
        assert!(published
            .ambiguous
            .contains(&normalize_keyboard_name("Other keyboard")));
        assert!(published
            .ambiguous
            .contains(&normalize_keyboard_name("Twin")));
        // Keyboards disagree, so there is no seat-wide snapshot.
        assert!(published.main.is_none());
    }

    fn keymap_with_options(layout: &str, options: Option<&str>) -> String {
        Keymap::new_from_names(
            Context::new(0).unwrap(),
            Some(xkbcommon_rs::xkb_keymap::RuleNames {
                rules: Some("evdev".into()),
                model: Some("pc105".into()),
                layout: Some(layout.into()),
                variant: None,
                options: options.map(Into::into),
            }),
            0,
        )
        .unwrap()
        .get_as_string(KeymapFormat::TextV1)
        .unwrap()
    }

    #[test]
    fn keymaps_differing_only_in_options_under_the_same_names_fail_closed() {
        let plain = keymap_with_options("us", None);
        let caps_escape = keymap_with_options("us", Some("caps:escape"));
        assert_ne!(plain, caps_escape);
        let names = keymap_layout_names(&plain).unwrap();
        assert_eq!(keymap_layout_names(&caps_escape).unwrap(), names);
        let name_refs = names.iter().map(String::as_str).collect::<Vec<_>>();
        let inputs = json!([
            keyboard("Laptop keyboard", &name_refs, 0, true),
            keyboard("Desk keyboard", &name_refs, 0, true),
        ]);

        let mut cache = KeymapCache::per_device();
        cache.insert(names.clone(), Arc::from(plain.as_str()));
        // Typing on the other keyboard makes the compositor send its keymap.
        cache.insert(names.clone(), Arc::from(caps_escape.as_str()));
        assert!(cache.get(&names).is_none());
        // Switching back does not settle which keyboard has which keymap.
        cache.insert(names.clone(), Arc::from(plain.as_str()));
        let published = snapshots_for_inputs(&inputs, &cache);
        assert!(published.main.is_none());
        assert!(published.by_name.is_empty());
        for name in ["Laptop keyboard", "Desk keyboard"] {
            assert!(published.ambiguous.contains(&normalize_keyboard_name(name)));
        }

        // The same keymap sent again is no conflict.
        let mut repeated = KeymapCache::per_device();
        repeated.insert(names.clone(), Arc::from(plain.as_str()));
        repeated.insert(names.clone(), Arc::from(plain.as_str()));
        assert_eq!(
            repeated.get(&names).map(|text| &**text),
            Some(plain.as_str())
        );

        // niri applies one keymap to every keyboard: the latest one wins.
        let mut seat_wide = KeymapCache::seat_wide();
        seat_wide.insert(names.clone(), Arc::from(plain.as_str()));
        seat_wide.insert(names.clone(), Arc::from(caps_escape.as_str()));
        assert_eq!(
            seat_wide.get(&names).map(|text| &**text),
            Some(caps_escape.as_str())
        );
    }

    #[test]
    fn a_reported_keymap_change_lets_the_new_keymap_replace_the_old_once() {
        let plain = keymap_with_options("us", None);
        let caps_escape = keymap_with_options("us", Some("caps:escape"));
        let swapped = keymap_with_options("us", Some("ctrl:swapcaps"));
        let names = keymap_layout_names(&plain).unwrap();
        let changed = [names.clone()];
        let start = Instant::now();

        // The IPC event arrives well after the old keymap and before the
        // new one: nothing is used until the new keymap comes.
        let mut cache = KeymapCache::per_device();
        cache.insert_at(names.clone(), Arc::from(plain.as_str()), start);
        cache.keymap_changed_at(Some(&changed), start + Duration::from_secs(10));
        assert!(cache.get(&names).is_none());
        cache.insert_at(
            names.clone(),
            Arc::from(caps_escape.as_str()),
            start + Duration::from_secs(10),
        );
        assert_eq!(
            cache.get(&names).map(|text| &**text),
            Some(caps_escape.as_str())
        );
        // Only once: a further different keymap is a conflict again.
        cache.insert(names.clone(), Arc::from(swapped.as_str()));
        assert!(cache.get(&names).is_none());

        // The new keymap arrives just before the IPC event: the conflict
        // it caused is the change itself.
        let mut cache = KeymapCache::per_device();
        cache.insert_at(names.clone(), Arc::from(plain.as_str()), start);
        let new_at = start + Duration::from_secs(10);
        cache.insert_at(names.clone(), Arc::from(caps_escape.as_str()), new_at);
        assert!(cache.get(&names).is_none());
        cache.keymap_changed_at(Some(&changed), new_at + Duration::from_millis(20));
        assert_eq!(
            cache.get(&names).map(|text| &**text),
            Some(caps_escape.as_str())
        );
    }

    #[test]
    fn a_keymap_change_elsewhere_never_clears_an_existing_ambiguity() {
        // Two US keyboards with different XKB options disagree.
        let plain = keymap_with_options("us", None);
        let caps_escape = keymap_with_options("us", Some("caps:escape"));
        let us = keymap_layout_names(&plain).unwrap();
        let german = keymap_with_options("de", None);
        let de = keymap_layout_names(&german).unwrap();
        assert_ne!(us, de);
        let start = Instant::now();
        let mut cache = KeymapCache::per_device();
        cache.insert_at(us.clone(), Arc::from(plain.as_str()), start);
        cache.insert_at(us.clone(), Arc::from(caps_escape.as_str()), start);
        assert!(cache.get(&us).is_none());

        // A third keyboard changes to German, before or after its keymap.
        let later = start + Duration::from_secs(30);
        cache.keymap_changed_at(Some(std::slice::from_ref(&de)), later);
        cache.insert_at(de.clone(), Arc::from(german.as_str()), later);
        cache.keymap_changed_at(Some(std::slice::from_ref(&de)), later);
        assert!(cache.get(&us).is_none(), "the US keyboards still disagree");
        assert_eq!(cache.get(&de).map(|text| &**text), Some(german.as_str()));

        // A change reported for one of the US keyboards, long after the
        // disagreement arose, does not prove the other now agrees.
        cache.keymap_changed_at(Some(std::slice::from_ref(&us)), later);
        cache.insert_at(us.clone(), Arc::from(plain.as_str()), later);
        assert!(cache.get(&us).is_none());

        // An event naming no keyboard withholds every usable keymap until
        // a keymap arrives again.
        cache.keymap_changed_at(None, later);
        assert!(cache.get(&de).is_none());
        cache.insert_at(de.clone(), Arc::from(german.as_str()), later);
        assert_eq!(cache.get(&de).map(|text| &**text), Some(german.as_str()));
        assert!(cache.get(&us).is_none());
    }

    fn seat(name: &str, devices: Value) -> Value {
        json!({"name": name, "capabilities": 3, "devices": devices})
    }

    #[test]
    fn only_the_selected_seats_keyboards_are_paired_with_its_keymaps() {
        let text = us_de_keymap();
        let names = keymap_layout_names(&text).unwrap();
        let name_refs = names.iter().map(String::as_str).collect::<Vec<_>>();
        let seats = json!([
            seat(
                "seat0",
                json!([keyboard("Seat zero keyboard", &name_refs, 0, true)])
            ),
            seat(
                "desk",
                json!([keyboard("Desk keyboard", &name_refs, 1, true)])
            ),
        ]);
        let mut cache = KeymapCache::per_device();
        cache.insert(names.clone(), Arc::from(text));

        cache.seat = Some("desk".into());
        let published = snapshots_for_seats(&seats, &cache);
        assert!(published
            .by_name
            .contains_key(&normalize_keyboard_name("Desk keyboard")));
        assert!(!published
            .by_name
            .contains_key(&normalize_keyboard_name("Seat zero keyboard")));
        assert_eq!(
            published.main.as_ref().map(|snapshot| snapshot.group),
            Some(1)
        );

        // A seat Sway does not report, or no identifiable seat among several,
        // gives nothing.
        cache.seat = Some("elsewhere".into());
        assert_eq!(snapshots_for_seats(&seats, &cache).main, None);
        cache.seat = None;
        let published = snapshots_for_seats(&seats, &cache);
        assert!(published.main.is_none() && published.by_name.is_empty());

        // An unnamed seat is accepted when it is the only one.
        let only = json!([seat(
            "seat0",
            json!([keyboard("Solo", &name_refs, 0, true)])
        )]);
        assert!(snapshots_for_seats(&only, &cache).main.is_some());
    }

    fn shared_with(cache: KeymapCache) -> Shared {
        Shared {
            keymaps: Mutex::new(cache),
            published: Mutex::new(Published::default()),
            refresh: Mutex::new(false),
            first_attempt: Mutex::new(false),
            ready: Condvar::new(),
        }
    }

    #[test]
    fn a_lost_ipc_subscription_withdraws_the_snapshot_even_against_racing_refreshes() {
        let text = us_de_keymap();
        let names = keymap_layout_names(&text).unwrap();
        let name_refs = names.iter().map(String::as_str).collect::<Vec<_>>();
        let seats = json!([seat(
            "seat0",
            json!([keyboard("Main keyboard", &name_refs, 0, true)])
        )]);
        let query = move |_: Duration| Ok(seats.clone());
        for _ in 0..50 {
            let mut cache = KeymapCache::per_device();
            cache.insert(names.clone(), Arc::from(text.as_str()));
            cache.seat = Some("seat0".into());
            let shared = shared_with(cache);
            set_subscribed_with(&shared, true, &query);
            assert!(shared.published.lock().unwrap().main.is_some());

            let stop = AtomicBool::new(false);
            thread::scope(|scope| {
                // The keymap worker refreshing as keymaps arrive.
                scope.spawn(|| {
                    while !stop.load(Ordering::Acquire) {
                        refresh_with(&shared, &query);
                    }
                });
                set_subscribed_with(&shared, false, &query);
                assert!(shared.published.lock().unwrap().main.is_none());
                thread::sleep(Duration::from_millis(1));
                stop.store(true, Ordering::Release);
            });
            let published = shared.published.lock().unwrap();
            assert!(published.main.is_none() && published.by_name.is_empty());
        }
    }

    #[test]
    fn unnamed_generated_keymaps_are_not_cached() {
        // A keymap like the one WayExpand's virtual keyboard uploads.
        let generated = "xkb_keymap {\n xkb_keycodes \"(unnamed)\" { minimum = 8; maximum = 255; <K9> = 9; };\n xkb_types \"(unnamed)\" { include \"complete\" };\n xkb_compatibility \"(unnamed)\" { include \"complete\" };\n xkb_symbols \"(unnamed)\" { key <K9> { [ BackSpace ] }; };\n};\n";
        assert_eq!(keymap_layout_names(generated), None);
    }
}
