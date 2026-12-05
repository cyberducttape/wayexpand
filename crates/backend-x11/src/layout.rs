//! The X server's active keyboard layout, for raw evdev capture and XTest
//! output in an X11 session.
//!
//! The layout names come from the `_XKB_RULES_NAMES` root property, which
//! the X server and every layout tool (setxkbmap, desktop keyboard settings)
//! set when they load a keymap, and the active layout from the XKB state's
//! group. The names are only trusted after the keymap they compile to agrees
//! with the server's own key mapping for the main typing keys: a keymap
//! loaded some other way (xkbcomp, xmodmap) leaves stale names, and the
//! snapshot is then withheld so matching fails closed.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use x11rb::{
    connection::Connection as _,
    protocol::{
        xkb::{self, ConnectionExt as _},
        xproto::{AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, Window},
        Event,
    },
    rust_connection::RustConnection,
};
use xkbcommon_rs::{xkb_keymap::RuleNames, Context, Keymap};

use crate::{connect, intern, next_event, X11Error};

/// The main typing block (evdev KEY_1..KEY_GRAVE plus letters, offset by
/// 8): present in every keymap, and what a stale layout name gets wrong.
const VERIFIED_KEYCODES: std::ops::RangeInclusive<u32> = 10..=61;
const RECONNECT_INTERVAL: Duration = Duration::from_millis(500);
const STOP_CHECK_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct X11LayoutSnapshot {
    /// Changes whenever anything below changes.
    pub generation: u64,
    /// The active XKB group (layout index).
    pub group: u32,
    pub rules: Option<String>,
    pub model: Option<String>,
    pub layout: Option<String>,
    pub variant: Option<String>,
    pub options: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Names {
    rules: Option<String>,
    model: Option<String>,
    layout: Option<String>,
    variant: Option<String>,
    options: Option<String>,
}

#[derive(Default)]
struct Shared {
    snapshot: Mutex<Option<X11LayoutSnapshot>>,
}

/// Watches the X server's layout from a worker thread, so reading a
/// snapshot never waits on the server.
pub struct X11KeyboardLayout {
    shared: Arc<Shared>,
    stopping: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl X11KeyboardLayout {
    /// Read the current layout, then follow changes in the background. Fails
    /// only when the X server cannot be reached at all; an unverifiable
    /// layout is reported as no snapshot.
    pub fn start() -> Result<Self, X11Error> {
        let mut watcher = Watcher::connect()?;
        let shared = Arc::new(Shared::default());
        let mut generation = 0;
        publish(&shared, &mut generation, watcher.read());
        let stopping = Arc::new(AtomicBool::new(false));
        let worker = {
            let shared = Arc::clone(&shared);
            let stopping = Arc::clone(&stopping);
            thread::Builder::new()
                .name("wayexpand-x11-layout".into())
                .spawn(move || run(watcher, &shared, &stopping, generation))
                .map_err(|error| X11Error::Protocol(error.to_string()))?
        };
        // The watcher moved into the thread; the first snapshot is already
        // published.
        Ok(Self {
            shared,
            stopping,
            worker: Some(worker),
        })
    }

    pub fn snapshot(&self) -> Option<X11LayoutSnapshot> {
        self.shared.snapshot.lock().ok()?.clone()
    }
}

impl Drop for X11KeyboardLayout {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn publish(shared: &Shared, generation: &mut u64, next: Option<X11LayoutSnapshot>) {
    let Ok(mut current) = shared.snapshot.lock() else {
        return;
    };
    let unchanged = match (&*current, &next) {
        (Some(current), Some(next)) => {
            X11LayoutSnapshot {
                generation: 0,
                ..current.clone()
            } == X11LayoutSnapshot {
                generation: 0,
                ..next.clone()
            }
        }
        (None, None) => true,
        _ => false,
    };
    if unchanged {
        return;
    }
    *generation += 1;
    *current = next.map(|snapshot| X11LayoutSnapshot {
        generation: *generation,
        ..snapshot
    });
}

fn run(mut watcher: Watcher, shared: &Shared, stopping: &AtomicBool, mut generation: u64) {
    while !stopping.load(Ordering::Acquire) {
        match watcher.wait(STOP_CHECK_INTERVAL) {
            Ok(false) => {}
            Ok(true) => publish(shared, &mut generation, watcher.read()),
            Err(error) => {
                tracing::warn!(%error, "lost the X server; the keyboard layout is unknown until it is back");
                publish(shared, &mut generation, None);
                watcher = loop {
                    if stopping.load(Ordering::Acquire) {
                        return;
                    }
                    thread::sleep(RECONNECT_INTERVAL);
                    if let Ok(watcher) = Watcher::connect() {
                        break watcher;
                    }
                };
                publish(shared, &mut generation, watcher.read());
            }
        }
    }
}

struct Watcher {
    conn: RustConnection,
    root: Window,
    rules_names: u32,
    /// Names whose keymap last matched the server, and the result, so a
    /// group switch does not recompile it.
    verified: Option<(Names, bool)>,
}

impl Watcher {
    fn connect() -> Result<Self, X11Error> {
        let (conn, screen) = connect(None)?;
        let root = conn.setup().roots[screen].root;
        let rules_names = intern(&conn, "_XKB_RULES_NAMES")?;
        let reply = conn
            .xkb_use_extension(1, 0)
            .map_err(|_| X11Error::MissingExtension("XKEYBOARD"))?
            .reply()
            .map_err(|_| X11Error::MissingExtension("XKEYBOARD"))?;
        if !reply.supported {
            return Err(X11Error::MissingExtension("XKEYBOARD"));
        }
        let events = xkb::EventType::STATE_NOTIFY
            | xkb::EventType::NEW_KEYBOARD_NOTIFY
            | xkb::EventType::MAP_NOTIFY;
        conn.xkb_select_events(
            xkb::ID::USE_CORE_KBD.into(),
            xkb::EventType::from(0u16),
            events,
            xkb::MapPart::from(0u16),
            xkb::MapPart::from(0u16),
            &xkb::SelectEventsAux::default(),
        )?
        .check()?;
        conn.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?
        .check()?;
        Ok(Self {
            conn,
            root,
            rules_names,
            verified: None,
        })
    }

    /// Wait for a change that can affect the layout. `Ok(true)` when one
    /// arrived.
    fn wait(&mut self, timeout: Duration) -> Result<bool, X11Error> {
        let Some(event) = next_event(&self.conn, Instant::now() + timeout)? else {
            return Ok(false);
        };
        let mut relevant = self.relevant(&event);
        while let Some(event) = self.conn.poll_for_event()? {
            relevant |= self.relevant(&event);
        }
        Ok(relevant)
    }

    fn relevant(&mut self, event: &Event) -> bool {
        match event {
            Event::PropertyNotify(event) => {
                event.window == self.root && event.atom == self.rules_names
            }
            Event::XkbStateNotify(event) => event.changed.contains(xkb::StatePart::GROUP_STATE),
            Event::XkbNewKeyboardNotify(_) | Event::XkbMapNotify(_) | Event::MappingNotify(_) => {
                // The key mapping changed: check the names against it again.
                self.verified = None;
                true
            }
            _ => false,
        }
    }

    fn read(&mut self) -> Option<X11LayoutSnapshot> {
        match self.try_read() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::warn!(%error, "could not read the X server's keyboard layout");
                None
            }
        }
    }

    fn try_read(&mut self) -> Result<Option<X11LayoutSnapshot>, X11Error> {
        let reply = self
            .conn
            .get_property(
                false,
                self.root,
                self.rules_names,
                AtomEnum::STRING,
                0,
                1024,
            )?
            .reply()?;
        let Some(names) = parse_rules_names(&reply.value) else {
            tracing::info!(
                "the X server publishes no keyboard layout names; evdev matching is unavailable"
            );
            return Ok(None);
        };
        let group = u32::from(u8::from(
            self.conn
                .xkb_get_state(xkb::ID::USE_CORE_KBD.into())?
                .reply()?
                .group,
        ));
        let verified = match &self.verified {
            Some((verified_names, ok)) if *verified_names == names => *ok,
            _ => {
                let ok = self.names_match_server(&names, group)?;
                if !ok {
                    tracing::info!("the X server's keymap does not match its layout names; evdev matching is unavailable until they agree");
                }
                self.verified = Some((names.clone(), ok));
                ok
            }
        };
        if !verified {
            return Ok(None);
        }
        Ok(Some(X11LayoutSnapshot {
            generation: 0,
            group,
            rules: names.rules,
            model: names.model,
            layout: names.layout,
            variant: names.variant,
            options: names.options,
        }))
    }

    fn names_match_server(&self, names: &Names, group: u32) -> Result<bool, X11Error> {
        let Some(keymap) = compile(names) else {
            return Ok(false);
        };
        if group as usize >= keymap.num_layouts() {
            return Ok(false);
        }
        let setup = self.conn.setup();
        let (min, max) = (u32::from(setup.min_keycode), u32::from(setup.max_keycode));
        let first = (*VERIFIED_KEYCODES.start()).max(min);
        let last = (*VERIFIED_KEYCODES.end()).min(max);
        if first > last {
            return Ok(false);
        }
        let mapping = self
            .conn
            .get_keyboard_mapping(first as u8, (last - first + 1) as u8)?
            .reply()?;
        let per = usize::from(mapping.keysyms_per_keycode);
        if per == 0 {
            return Ok(false);
        }
        Ok(core_first_level_matches(
            &keymap,
            first,
            &mapping.keysyms,
            per,
        ))
    }
}

/// Whether the server's core mapping (column 0: first group, first level)
/// agrees with `keymap` for every key from `first` on.
fn core_first_level_matches(keymap: &Keymap, first: u32, keysyms: &[u32], per: usize) -> bool {
    keysyms.chunks(per).zip(first..).all(|(syms, keycode)| {
        let server = syms.first().copied().unwrap_or(0);
        let compiled = keymap
            .key_get_syms_by_level(keycode, 0, 0)
            .ok()
            .and_then(|syms| syms.first().map(|sym| sym.raw()))
            .unwrap_or(0);
        server == compiled
    })
}

fn compile(names: &Names) -> Option<Keymap> {
    Keymap::new_from_names(
        Context::new(0).ok()?,
        Some(RuleNames {
            rules: names.rules.clone(),
            model: names.model.clone(),
            layout: names.layout.clone(),
            variant: names.variant.clone(),
            options: names.options.clone(),
        }),
        0,
    )
    .ok()
}

impl From<&X11LayoutSnapshot> for Names {
    fn from(snapshot: &X11LayoutSnapshot) -> Self {
        Self {
            rules: snapshot.rules.clone(),
            model: snapshot.model.clone(),
            layout: snapshot.layout.clone(),
            variant: snapshot.variant.clone(),
            options: snapshot.options.clone(),
        }
    }
}

/// `_XKB_RULES_NAMES` holds five NUL-terminated strings: rules, model,
/// layout, variant, options. A missing layout makes the names useless.
fn parse_rules_names(value: &[u8]) -> Option<Names> {
    let mut fields = value
        .split(|&byte| byte == 0)
        .map(|field| String::from_utf8(field.to_vec()).ok());
    let mut next = || fields.next().flatten();
    let rules = next();
    let model = next();
    let layout = next();
    let variant = next();
    let options = next();
    let non_empty = |value: Option<String>| value.filter(|value| !value.is_empty());
    let layout = non_empty(layout)?;
    Some(Names {
        rules: non_empty(rules),
        model: non_empty(model),
        // Compiling with no variant and an empty variant list are the same;
        // RMLVO callers expect an explicit string for each layout's variant.
        variant: Some(variant.unwrap_or_default()),
        layout: Some(layout),
        options: non_empty(options),
    })
}

/// The keymap `snapshot` names.
pub(crate) fn compile_snapshot(snapshot: &X11LayoutSnapshot) -> Option<Keymap> {
    compile(&Names::from(snapshot))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_names_are_five_nul_terminated_fields() {
        let names = parse_rules_names(b"evdev\0pc105\0us,de\0,nodeadkeys\0grp:alt_shift_toggle\0")
            .expect("names");
        assert_eq!(names.rules.as_deref(), Some("evdev"));
        assert_eq!(names.model.as_deref(), Some("pc105"));
        assert_eq!(names.layout.as_deref(), Some("us,de"));
        assert_eq!(names.variant.as_deref(), Some(",nodeadkeys"));
        assert_eq!(names.options.as_deref(), Some("grp:alt_shift_toggle"));

        let plain = parse_rules_names(b"evdev\0pc105\0us\0\0\0").expect("names");
        assert_eq!(plain.variant.as_deref(), Some(""));
        assert_eq!(plain.options, None);

        assert_eq!(parse_rules_names(b"evdev\0pc105\0\0\0\0"), None);
        assert_eq!(parse_rules_names(b""), None);
    }

    #[test]
    fn a_keymap_is_checked_against_the_servers_first_level() {
        let names = parse_rules_names(b"evdev\0pc105\0us\0\0\0").unwrap();
        let Some(keymap) = compile(&names) else {
            // No XKB data on this machine; nothing to compare against.
            return;
        };
        // Keycodes 24..=26 are q, w, e on a US layout.
        let us = [0x71, 0x51, 0x77, 0x57, 0x65, 0x45];
        assert!(core_first_level_matches(&keymap, 24, &us, 2));
        // A German layout puts z where US has y (keycode 29).
        let de_y = [0x7a, 0x5a];
        assert!(!core_first_level_matches(&keymap, 29, &de_y, 2));
    }

    #[test]
    fn publishing_the_same_layout_keeps_its_generation() {
        let shared = Shared::default();
        let mut generation = 0;
        let us = X11LayoutSnapshot {
            group: 0,
            layout: Some("us".into()),
            ..X11LayoutSnapshot::default()
        };
        publish(&shared, &mut generation, Some(us.clone()));
        let first = shared.snapshot.lock().unwrap().clone().unwrap().generation;
        publish(&shared, &mut generation, Some(us.clone()));
        assert_eq!(
            shared.snapshot.lock().unwrap().clone().unwrap().generation,
            first
        );
        publish(
            &shared,
            &mut generation,
            Some(X11LayoutSnapshot { group: 1, ..us }),
        );
        assert!(shared.snapshot.lock().unwrap().clone().unwrap().generation > first);
        publish(&shared, &mut generation, None);
        assert!(shared.snapshot.lock().unwrap().is_none());
    }
}
