//! niri keyboard layout for raw evdev capture.
//!
//! niri's IPC reports the XKB layout *names* of its keymap and the active
//! layout index, but not the rules, model, variants or options behind them.
//! The compiled keymap is available over Wayland: niri sends it to every
//! `wl_keyboard` when the keyboard is created and again when its keyboard
//! configuration changes. As on Sway, this provider keeps every named keymap
//! it receives and uses the one whose layout names equal niri's.
//!
//! niri applies one keymap to every keyboard, so there is one seat-wide
//! snapshot and no per-device one. There is no snapshot, so keys fail
//! closed, while niri's layouts are unknown (before the first report, after
//! a malformed one, or while its IPC is disconnected) or no received keymap
//! has their names. Because the keymap is seat-wide, the most recent one
//! received under a set of names replaces the previous one. Keymaps are
//! forgotten when the Wayland connection ends and are trusted again only
//! once the next connection receives them. Keymaps without named layouts,
//! such as the ones virtual keyboards (including WayExpand's own) upload,
//! are never cached. The Wayland seat is chosen by the shared seat
//! selection, as for capture and output.

use super::sway_layout::{keymap_loop, KeymapCache};
use super::{sleep_or_stop, INITIAL_SNAPSHOT_WAIT};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use wayexpand_backend_evdev::{KeyboardLayoutProvider, KeyboardLayoutSnapshot};
use wayexpand_backend_ipc_window::{NiriKeyboardLayoutEvents, NiriKeyboardLayouts};

const IPC_TIMEOUT: Duration = Duration::from_millis(500);
const RECONNECT_INTERVAL: Duration = Duration::from_secs(2);

struct Shared {
    keymaps: Mutex<KeymapCache>,
    /// niri's layouts as last reported; `None` while unknown.
    layouts: Mutex<Option<NiriKeyboardLayouts>>,
    published: Mutex<Option<KeyboardLayoutSnapshot>>,
    first_attempt: Mutex<bool>,
    ready: Condvar,
}

pub(crate) struct NiriKeyboardLayoutProvider {
    shared: Arc<Shared>,
    stopping: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
}

impl NiriKeyboardLayoutProvider {
    pub(crate) fn new() -> Self {
        let shared = Arc::new(Shared {
            keymaps: Mutex::new(KeymapCache::seat_wide()),
            layouts: Mutex::new(None),
            published: Mutex::new(None),
            first_attempt: Mutex::new(false),
            ready: Condvar::new(),
        });
        let stopping = Arc::new(AtomicBool::new(false));
        let mut workers = Vec::new();
        for (name, worker) in [
            (
                "wayexpand-niri-keymap",
                keymap_worker as fn(Arc<Shared>, Arc<AtomicBool>),
            ),
            ("wayexpand-niri-layout", layout_worker),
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

impl KeyboardLayoutProvider for NiriKeyboardLayoutProvider {
    fn snapshot(&mut self) -> Option<KeyboardLayoutSnapshot> {
        self.shared.published.lock().ok()?.clone()
    }
}

impl Drop for NiriKeyboardLayoutProvider {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

/// The snapshot for niri's reported layouts: the cached keymap whose layout
/// names are exactly niri's, at niri's active group. Anything else is
/// `None`.
fn snapshot_for(
    layouts: Option<&NiriKeyboardLayouts>,
    keymaps: &KeymapCache,
) -> Option<KeyboardLayoutSnapshot> {
    let layouts = layouts?;
    if layouts.current_idx as usize >= layouts.names.len() {
        return None;
    }
    let keymap = keymaps.get(&layouts.names)?;
    let mut hasher = DefaultHasher::new();
    keymap.hash(&mut hasher);
    layouts.current_idx.hash(&mut hasher);
    Some(KeyboardLayoutSnapshot {
        generation: hasher.finish(),
        group: layouts.current_idx,
        rules: None,
        model: None,
        layout: None,
        variant: None,
        options: None,
        keymap: Some(Arc::clone(keymap)),
        x11_caps_lock_mismatches: Vec::new(),
    })
}

/// Recompute and publish the snapshot from the current inputs. The
/// `published` lock is held while the inputs are read, so republishes are
/// serialized and the last one always reflects the latest inputs: a keymap
/// update racing an IPC disconnect cannot publish a snapshot computed
/// before the disconnect after the disconnect withdrew it. Lock order is
/// `published`, then `layouts`, then `keymaps`; the input writers hold only
/// their own lock and release it before calling this.
fn republish(shared: &Shared) {
    let Ok(mut published) = shared.published.lock() else {
        return;
    };
    *published = match (shared.layouts.lock(), shared.keymaps.lock()) {
        (Ok(layouts), Ok(keymaps)) => snapshot_for(layouts.as_ref(), &keymaps),
        _ => None,
    };
}

fn set_layouts(shared: &Shared, layouts: Option<NiriKeyboardLayouts>) {
    if let Ok(mut current) = shared.layouts.lock() {
        *current = layouts;
    }
    republish(shared);
    if let Ok(mut attempted) = shared.first_attempt.lock() {
        *attempted = true;
        shared.ready.notify_all();
    }
}

fn keymap_worker(shared: Arc<Shared>, stopping: Arc<AtomicBool>) {
    let worker_shared = Arc::clone(&shared);
    keymap_loop(
        "niri",
        &shared.keymaps,
        &move || republish(&worker_shared),
        &stopping,
    );
}

fn layout_worker(shared: Arc<Shared>, stopping: Arc<AtomicBool>) {
    while !stopping.load(Ordering::Acquire) {
        match NiriKeyboardLayoutEvents::subscribe(IPC_TIMEOUT) {
            Ok(mut events) => {
                set_layouts(&shared, events.layouts().cloned());
                while !stopping.load(Ordering::Acquire) {
                    let deadline = Instant::now() + super::LAYOUT_STOP_CHECK_INTERVAL;
                    match events.next(deadline) {
                        Ok(true) => set_layouts(&shared, events.layouts().cloned()),
                        Ok(false) => {}
                        Err(error) => {
                            tracing::debug!(%error, "niri event stream ended");
                            break;
                        }
                    }
                }
            }
            Err(error) => tracing::debug!(%error, "niri keyboard layouts are unavailable"),
        }
        // Disconnected: the layout may change unseen, so require a fresh
        // report from the next subscription.
        set_layouts(&shared, None);
        sleep_or_stop(&stopping, RECONNECT_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::super::sway_layout::{forget_keymaps, keymap_layout_names};
    use super::*;
    use xkbcommon_rs::{Context, Keymap, KeymapFormat};

    fn keymap(layout: &str) -> String {
        Keymap::new_from_names(
            Context::new(0).unwrap(),
            Some(xkbcommon_rs::xkb_keymap::RuleNames {
                rules: Some("evdev".into()),
                model: Some("pc105".into()),
                layout: Some(layout.into()),
                variant: None,
                options: None,
            }),
            0,
        )
        .unwrap()
        .get_as_string(KeymapFormat::TextV1)
        .unwrap()
    }

    fn cache_with(text: &str) -> (KeymapCache, Vec<String>) {
        let names = keymap_layout_names(text).unwrap();
        let mut cache = KeymapCache::seat_wide();
        cache.insert(names.clone(), Arc::from(text));
        (cache, names)
    }

    #[test]
    fn the_keymap_with_niris_names_is_used_at_niris_group() {
        let text = keymap("us,de");
        let (cache, names) = cache_with(&text);
        let us = snapshot_for(
            Some(&NiriKeyboardLayouts {
                names: names.clone(),
                current_idx: 0,
            }),
            &cache,
        )
        .unwrap();
        assert_eq!(us.group, 0);
        assert_eq!(us.keymap.as_deref(), Some(text.as_str()));
        // Switching to German changes the group and the generation, so
        // matcher state from the old layout is discarded.
        let de = snapshot_for(
            Some(&NiriKeyboardLayouts {
                names,
                current_idx: 1,
            }),
            &cache,
        )
        .unwrap();
        assert_eq!(de.group, 1);
        assert_ne!(us.generation, de.generation);
    }

    #[test]
    fn unknown_mismatched_or_out_of_range_layouts_give_no_snapshot() {
        let (cache, names) = cache_with(&keymap("us,de"));
        // niri's layouts are unknown (not yet reported, or disconnected).
        assert!(snapshot_for(None, &cache).is_none());
        // niri names layouts no received keymap has.
        let french = keymap_layout_names(&keymap("fr")).unwrap();
        assert!(snapshot_for(
            Some(&NiriKeyboardLayouts {
                names: french,
                current_idx: 0
            }),
            &cache
        )
        .is_none());
        // Same layouts in another order are another keymap.
        let mut reversed = names.clone();
        reversed.reverse();
        assert!(snapshot_for(
            Some(&NiriKeyboardLayouts {
                names: reversed,
                current_idx: 0
            }),
            &cache
        )
        .is_none());
        // An active group outside the names.
        assert!(snapshot_for(
            Some(&NiriKeyboardLayouts {
                names,
                current_idx: 2
            }),
            &cache
        )
        .is_none());
    }

    #[test]
    fn a_lost_ipc_connection_withdraws_the_snapshot_until_niri_reports_again() {
        let text = keymap("us");
        let (cache, names) = cache_with(&text);
        let shared = Shared {
            keymaps: Mutex::new(cache),
            layouts: Mutex::new(None),
            published: Mutex::new(None),
            first_attempt: Mutex::new(false),
            ready: Condvar::new(),
        };
        set_layouts(
            &shared,
            Some(NiriKeyboardLayouts {
                names,
                current_idx: 0,
            }),
        );
        assert!(shared.published.lock().unwrap().is_some());
        set_layouts(&shared, None);
        assert!(shared.published.lock().unwrap().is_none());
    }

    fn shared_with_us_published() -> Shared {
        let (cache, names) = cache_with(&keymap("us"));
        let shared = Shared {
            keymaps: Mutex::new(cache),
            layouts: Mutex::new(None),
            published: Mutex::new(None),
            first_attempt: Mutex::new(false),
            ready: Condvar::new(),
        };
        set_layouts(
            &shared,
            Some(NiriKeyboardLayouts {
                names,
                current_idx: 0,
            }),
        );
        assert!(shared.published.lock().unwrap().is_some());
        shared
    }

    #[test]
    fn keymap_updates_racing_a_disconnect_never_revive_the_snapshot() {
        for _ in 0..50 {
            let shared = shared_with_us_published();
            let stop = AtomicBool::new(false);
            thread::scope(|scope| {
                // The keymap worker republishing as keymaps arrive.
                scope.spawn(|| {
                    while !stop.load(Ordering::Acquire) {
                        republish(&shared);
                    }
                });
                set_layouts(&shared, None);
                assert!(shared.published.lock().unwrap().is_none());
                thread::sleep(Duration::from_millis(1));
                stop.store(true, Ordering::Release);
            });
            assert!(shared.published.lock().unwrap().is_none());
        }
    }

    #[test]
    fn a_lost_wayland_connection_forgets_keymaps_and_withdraws_the_snapshot() {
        let shared = shared_with_us_published();
        forget_keymaps(&shared.keymaps, &|| republish(&shared));
        assert!(shared.keymaps.lock().unwrap().is_empty());
        assert!(shared.published.lock().unwrap().is_none());
    }
}
