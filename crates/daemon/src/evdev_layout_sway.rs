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

use serde_json::Value;
use wayexpand_backend_evdev::{KeyboardLayoutProvider, KeyboardLayoutSnapshot};
use wayexpand_backend_ipc_window::sway::{query_inputs, SwayInputEvent, SwayInputEvents};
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
#[derive(Default)]
pub(super) struct KeymapCache {
    pub(super) by_names: HashMap<Vec<String>, Arc<str>>,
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
    /// Serializes refreshes from the IPC and Wayland threads.
    refresh: Mutex<()>,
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
            keymaps: Mutex::new(KeymapCache::default()),
            published: Mutex::new(Published::default()),
            refresh: Mutex::new(()),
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

fn publish(shared: &Shared, published: Published) {
    if let Ok(mut current) = shared.published.lock() {
        *current = published;
    }
    mark_attempted(shared);
}

/// Re-read Sway's input devices and pair each physical keyboard with a
/// cached keymap.
fn refresh(shared: &Shared) {
    let Ok(_serialized) = shared.refresh.lock() else {
        return;
    };
    let published = match query_inputs(IPC_TIMEOUT) {
        Ok(inputs) => match shared.keymaps.lock() {
            Ok(keymaps) => snapshots_for_inputs(&inputs, &keymaps),
            Err(_) => Published::default(),
        },
        Err(error) => {
            tracing::debug!(%error, "Sway input devices could not be read");
            Published::default()
        }
    };
    publish(shared, published);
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
    }
}

fn snapshots_for_inputs(inputs: &Value, keymaps: &KeymapCache) -> Published {
    let mut published = Published::default();
    let mut main: Option<Option<KeyboardLayoutSnapshot>> = None;
    for keyboard in physical_keyboards(inputs) {
        let name = normalize_keyboard_name(&keyboard.name);
        let snapshot = keymaps
            .by_names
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
                refresh(&shared);
                let mut reconcile_at = Instant::now() + RECONCILE_INTERVAL;
                while !stopping.load(Ordering::Acquire) {
                    let deadline =
                        reconcile_at.min(Instant::now() + super::LAYOUT_STOP_CHECK_INTERVAL);
                    match events.next(deadline) {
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
                            break;
                        }
                    }
                }
            }
            Err(error) => {
                tracing::debug!(%error, "Sway input events are unavailable");
                publish(&shared, Published::default());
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
    seat: Option<wl_seat::WlSeat>,
    received: Vec<(Vec<String>, Arc<str>)>,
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
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "wl_seat" && state.seat.is_none() {
                state.seat = Some(registry.bind(name, version.min(7), queue, ()));
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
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
        keymaps.by_names.clear();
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
    queue.roundtrip(&mut state)?;
    let seat = state
        .seat
        .clone()
        .ok_or_else(|| anyhow::anyhow!("the compositor offers no wl_seat"))?;
    let keyboard = seat.get_keyboard(&handle, ());
    queue.roundtrip(&mut state)?;
    while !stopping.load(Ordering::Acquire) {
        if !state.received.is_empty() {
            if let Ok(mut keymaps) = cache.lock() {
                for (names, text) in state.received.drain(..) {
                    if !keymaps.by_names.contains_key(&names)
                        && keymaps.by_names.len() >= MAX_CACHED_KEYMAPS
                    {
                        continue;
                    }
                    // The most recent keymap for a set of names wins: it is
                    // what the compositor applies to that keyboard now.
                    keymaps.by_names.insert(names, text);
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
        let mut cache = KeymapCache::default();
        cache.by_names.insert(names.clone(), Arc::from(text));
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
        let mut cache = KeymapCache::default();
        cache.by_names.insert(names.clone(), Arc::from(text));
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

    #[test]
    fn unnamed_generated_keymaps_are_not_cached() {
        // A keymap like the one WayExpand's virtual keyboard uploads.
        let generated = "xkb_keymap {\n xkb_keycodes \"(unnamed)\" { minimum = 8; maximum = 255; <K9> = 9; };\n xkb_types \"(unnamed)\" { include \"complete\" };\n xkb_compatibility \"(unnamed)\" { include \"complete\" };\n xkb_symbols \"(unnamed)\" { key <K9> { [ BackSpace ] }; };\n};\n";
        assert_eq!(keymap_layout_names(generated), None);
    }
}
