//! The X server's active keyboard layout, for raw evdev capture and XTest
//! output in an X11 session.
//!
//! The layout names come from the `_XKB_RULES_NAMES` root property, which
//! the X server and every layout tool (setxkbmap, desktop keyboard settings)
//! set when they load a keymap, and the active layout from the XKB state's
//! group. The names are only trusted after every server XKB symbol group and
//! level agrees with the compiled map. A keymap loaded some other way
//! (xkbcomp, xmodmap) leaves stale names, and the snapshot is withheld so
//! matching fails closed.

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
        xproto::{
            AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, EventMask, ModMask, Window,
        },
        Event,
    },
    rust_connection::RustConnection,
};
use xkbcommon_rs::{xkb_keymap::RuleNames, xkb_state::KeyDirection, Context, Keymap, State};

use crate::{connect, intern, next_event, X11Error};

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
    /// Keystrokes the X server resolves to a different character than the
    /// compiled keymap, but only while Caps Lock is on (for example French
    /// AltGr+s: `ß` compiled, `ẞ` on the server, whose automatic key type
    /// differs). Output must not use them under Caps Lock.
    pub caps_lock_mismatches: Vec<CapsLockMismatch>,
}

/// A key and level modifiers whose character differs under Caps Lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapsLockMismatch {
    pub keycode: u8,
    pub shift: bool,
    pub level3: bool,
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

pub(crate) fn probe_snapshot() -> Result<X11LayoutSnapshot, X11Error> {
    let mut watcher = Watcher::connect()?;
    watcher.try_read()?.ok_or_else(|| {
        X11Error::Protocol("the active X11 keyboard layout could not be verified".into())
    })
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

/// Verification results for one set of layout names, per XKB group.
struct VerifiedGroups<T>(Option<(Names, std::collections::BTreeMap<u32, T>)>);

impl<T> Default for VerifiedGroups<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T: Clone> VerifiedGroups<T> {
    /// The cached verdict for `names` in `group`, or `verify`'s result,
    /// which is then cached. New names discard every cached group.
    fn verdict(
        &mut self,
        names: &Names,
        group: u32,
        verify: impl FnOnce() -> Result<T, X11Error>,
    ) -> Result<T, X11Error> {
        if self.0.as_ref().is_none_or(|(cached, _)| cached != names) {
            self.0 = Some((names.clone(), std::collections::BTreeMap::new()));
        }
        let Some((_, groups)) = self.0.as_mut() else {
            unreachable!("set above");
        };
        if let Some(verdict) = groups.get(&group) {
            return Ok(verdict.clone());
        }
        let verdict = verify()?;
        groups.insert(group, verdict.clone());
        Ok(verdict)
    }
}

struct Watcher {
    conn: RustConnection,
    root: Window,
    rules_names: u32,
    /// Names whose keymap was last checked against the server, and the
    /// result for each group checked so far. Key types are verified per
    /// group, so a group switch must not reuse another group's verdict;
    /// switching back to a checked group does not recompile.
    /// `None` for a group that does not verify.
    verified: VerifiedGroups<Option<Vec<CapsLockMismatch>>>,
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
            verified: VerifiedGroups::default(),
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
                self.verified = VerifiedGroups::default();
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
        let mut cache = std::mem::take(&mut self.verified);
        let verified = cache.verdict(&names, group, || {
            let verdict = self.names_match_server(&names, group)?;
            match &verdict {
                None => tracing::info!(group, "the X server's keymap does not match its layout names for this group; evdev matching is unavailable until they agree"),
                Some(mismatches) if !mismatches.is_empty() => tracing::info!(
                    group,
                    keystrokes = mismatches.len(),
                    "some keystrokes give a different character on the X server under Caps Lock; XTEST output avoids them while Caps Lock is on"
                ),
                Some(_) => {}
            }
            Ok(verdict)
        });
        self.verified = cache;
        let Some(caps_lock_mismatches) = verified? else {
            return Ok(None);
        };
        Ok(Some(X11LayoutSnapshot {
            generation: 0,
            group,
            rules: names.rules,
            model: names.model,
            layout: names.layout,
            variant: names.variant,
            options: names.options,
            caps_lock_mismatches,
        }))
    }

    /// `Some` with the keystrokes that differ only under Caps Lock when
    /// `names` describe the server's keymap for `group`, `None` otherwise.
    fn names_match_server(
        &self,
        names: &Names,
        group: u32,
    ) -> Result<Option<Vec<CapsLockMismatch>>, X11Error> {
        let Some(keymap) = compile(names) else {
            return Ok(None);
        };
        if group as usize >= keymap.num_layouts() {
            return Ok(None);
        }
        let actual = self
            .conn
            .xkb_get_map(
                xkb::ID::USE_CORE_KBD.into(),
                xkb::MapPart::KEY_TYPES
                    | xkb::MapPart::KEY_SYMS
                    | xkb::MapPart::MODIFIER_MAP
                    // The virtual-to-real modifier table: without it the
                    // reply has no `vmods_rtrn` and no layout ever verifies.
                    | xkb::MapPart::VIRTUAL_MODS
                    | xkb::MapPart::VIRTUAL_MOD_MAP,
                xkb::MapPart::from(0u16),
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                0,
                xkb::VMod::from(0u16),
                0,
                0,
                0,
                0,
                0,
                0,
            )?
            .reply()?;
        let Some(server_symbols) = actual.map.syms_rtrn.as_deref() else {
            return Ok(None);
        };
        let (Some(modmap), Some(vmodmap), Some(vmods)) = (
            actual.map.modmap_rtrn.as_deref(),
            actual.map.vmodmap_rtrn.as_deref(),
            actual.map.vmods_rtrn.as_deref(),
        ) else {
            return Ok(None);
        };
        let Some(types) = actual.map.types_rtrn.as_deref() else {
            return Ok(None);
        };
        // The reply lists real masks only for the virtual modifiers present
        // in `virtual_mods`; every lookup resolves through this one table.
        let modifiers = ServerModifiers {
            real: modmap,
            virtual_map: vmodmap,
            virtual_to_real: VirtualToReal {
                present: u16::from(actual.virtual_mods),
                real: vmods,
            },
        };
        if !xkb_symbols_match(&keymap, actual.first_key_sym, server_symbols)
            || !modifier_maps_match(&keymap, &modifiers)
        {
            return Ok(None);
        }
        Ok(key_types_match(
            &keymap,
            group as usize,
            actual.first_key_sym,
            server_symbols,
            types,
            &modifiers,
        ))
    }
}

/// Compare every group and level from the server's XKB map. Unlike the core
/// GetKeyboardMapping reply, XKB preserves group/level boundaries needed to
/// verify shifted and Level3 symbols independently.
fn xkb_symbols_match(keymap: &Keymap, first: u8, server: &[xkb::KeySymMap]) -> bool {
    let min = u32::from(first);
    server.iter().enumerate().all(|(offset, mapping)| {
        let keycode = min + offset as u32;
        // Keys the layout leaves empty are where XTEST output maps
        // characters the layout cannot type (spare keycodes), and where
        // other tools add symbols. What they hold cannot change how the
        // layout's own keys type, so they say nothing about whether the
        // layout names are stale. Comparing them would make WayExpand's own
        // temporary mapping withhold the layout in the middle of an
        // expansion.
        if layout_leaves_key_empty(keymap, keycode) {
            return true;
        }
        let groups = usize::from(mapping.group_info & 0x0f);
        let width = usize::from(mapping.width);
        if groups == 0 || width == 0 {
            return false;
        }
        if mapping.syms.len() != groups * width {
            return false;
        }
        let Some(compiled_groups) = keymap.num_layouts_for_key(keycode) else {
            return false;
        };
        if compiled_groups != groups {
            return false;
        }
        for group in 0..groups {
            let compiled_width = keymap.num_levels_for_key(keycode, group);
            if compiled_width > width {
                return false;
            }
            for level in 0..width {
                let server_index = group * width + level;
                let expected = if level >= compiled_width {
                    0
                } else {
                    let Ok(compiled) = keymap.key_get_syms_by_level(keycode, group, level) else {
                        return false;
                    };
                    match compiled.as_slice() {
                        // An empty level is NoSymbol, which the server
                        // reports as 0.
                        [] => 0,
                        [only] => only.raw(),
                        // The server's map holds one keysym per level.
                        _ => return false,
                    }
                };
                let server_symbol = mapping.syms[server_index];
                if expected == 0 && !produces_character(server_symbol) {
                    // The compiled layout leaves this level empty and the
                    // server holds a key that types no character (a media
                    // or function key). It cannot change how any character
                    // types, and keymap compilers disagree on such keys:
                    // libxkbcommon leaves `<I217>` (KEY_BASSBOOST) empty in
                    // `inet(evdev)` where xkbcomp maps XF86AudioBassBoost.
                    continue;
                }
                if expected != server_symbol {
                    return false;
                }
            }
        }
        true
    })
}

/// Whether the layout gives a key no symbol at all: no group, or groups
/// whose levels are all NoSymbol. XTEST output borrows such keys as spares,
/// and restoring one through the core protocol leaves it with no group, so
/// both forms must count as the same empty key (Fedora's `evdev` keymap
/// defines keycode 248 with one empty level).
fn layout_leaves_key_empty(keymap: &Keymap, keycode: u32) -> bool {
    let groups = keymap.num_layouts_for_key(keycode).unwrap_or(0);
    (0..groups).all(|group| {
        (0..keymap.num_levels_for_key(keycode, group)).all(|level| {
            keymap
                .key_get_syms_by_level(keycode, group, level)
                .map_or(true, |symbols| symbols.is_empty())
        })
    })
}

/// Whether a keysym types a character (Return and Tab included), as the
/// injector judges the keys it uses.
fn produces_character(keysym: u32) -> bool {
    xkeysym::Keysym::new(keysym).key_char().is_some()
}

/// The keycode whose first-level symbol in `group` is `keysym`: the key the
/// injector holds for Shift and Level3, so verification checks those keys.
pub(crate) fn keycode_of(keymap: &Keymap, group: usize, keysym: u32) -> Option<u8> {
    keymap
        .iter_keycodes()
        .copied()
        .filter(|&keycode| keycode <= 255)
        .filter(|&keycode| {
            keymap
                .key_get_syms_by_level(keycode, group, 0)
                .is_ok_and(|syms| syms.iter().any(|sym| sym.raw() == keysym))
        })
        .min()
        .map(|keycode| keycode as u8)
}

/// The server's virtual-to-real modifier table: `real` holds one mask for
/// each bit set in `present`, in bit order.
struct VirtualToReal<'a> {
    present: u16,
    real: &'a [ModMask],
}

impl VirtualToReal<'_> {
    fn resolve(&self, virtual_mods: u16) -> u16 {
        let mut slot = 0;
        let mut mask = 0;
        for index in 0..16 {
            if self.present & (1 << index) == 0 {
                continue;
            }
            if virtual_mods & (1 << index) != 0 {
                mask |= self.real.get(slot).map_or(0, |real| u16::from(*real));
            }
            slot += 1;
        }
        mask
    }
}

struct ServerModifiers<'a> {
    real: &'a [xkb::KeyModMap],
    virtual_map: &'a [xkb::KeyVModMap],
    virtual_to_real: VirtualToReal<'a>,
}

impl ServerModifiers<'_> {
    /// Real modifiers the server sets while `keycode` is held.
    fn real_mask_of(&self, keycode: u8) -> u16 {
        let real = self
            .real
            .iter()
            .filter(|mapping| mapping.keycode == keycode)
            .fold(0, |mask, mapping| mask | u16::from(mapping.mods));
        let virtual_mods = self
            .virtual_map
            .iter()
            .filter(|mapping| mapping.keycode == keycode)
            .fold(0, |mask, mapping| mask | u16::from(mapping.vmods));
        real | self.virtual_to_real.resolve(virtual_mods)
    }
}

const REAL_SHIFT: u16 = 0x01;
const REAL_LOCK: u16 = 0x02;

/// The keysym the server's XKB map yields for a key in `group` with the
/// real modifiers `active`: the key's type for that group selects the level,
/// as XkbTranslateKeyCode does. NoSymbol (0) when there is none.
fn server_keysym(
    mapping: &xkb::KeySymMap,
    types: &[xkb::KeyType],
    group: usize,
    active: u16,
) -> u32 {
    let groups = usize::from(mapping.group_info & 0x0f);
    if groups == 0 {
        return 0;
    }
    let group = if group < groups {
        group
    } else {
        // Out-of-range group handling from the key's group info.
        match mapping.group_info & 0xc0 {
            0x40 => groups - 1,
            0x80 => {
                let redirect = usize::from((mapping.group_info >> 4) & 0x03);
                if redirect < groups {
                    redirect
                } else {
                    0
                }
            }
            _ => group % groups,
        }
    };
    let Some(key_type) = mapping
        .kt_index
        .get(group)
        .and_then(|&index| types.get(usize::from(index)))
    else {
        return 0;
    };
    let selecting = active & u16::from(key_type.mods_mask);
    let level = key_type
        .map
        .iter()
        .find(|entry| entry.active && u16::from(entry.mods_mask) == selecting)
        .map_or(0, |entry| usize::from(entry.level));
    let width = usize::from(mapping.width);
    if level >= width {
        return 0;
    }
    mapping
        .syms
        .get(group * width + level)
        .copied()
        .unwrap_or(0)
}

/// Check that the server's key types select the same symbols as the
/// compiled layout for every modifier combination the injector types with
/// (none, Shift, Level3, Shift+Level3), with Caps Lock off and on, in the
/// active group. Matching symbols per level is not enough: two keymaps with
/// the same symbols can differ in which modifiers select each level, and the
/// injector would then type a different character than it planned.
///
/// `None` when a keystroke differs without Caps Lock, or the injector's
/// modifier keys are unusable. Otherwise the keystrokes that differ only
/// under Caps Lock: automatic key types for letters with a third and fourth
/// level (French `ß`/`ẞ`) differ between xkbcomp and libxkbcommon, and
/// refusing the whole layout for them would stop X11 output for everyone
/// using it.
fn key_types_match(
    keymap: &Keymap,
    group: usize,
    first: u8,
    server: &[xkb::KeySymMap],
    types: &[xkb::KeyType],
    modifiers: &ServerModifiers<'_>,
) -> Option<Vec<CapsLockMismatch>> {
    let shift = keycode_of(keymap, group, 0xffe1)?;
    let level3 = keycode_of(keymap, group, 0xfe03);
    let level3_mask = level3.map(|keycode| modifiers.real_mask_of(keycode));
    if level3_mask == Some(0) {
        return None;
    }
    let mut caps_lock_mismatches = Vec::new();
    let min = u32::from(first);
    for caps_lock in [false, true] {
        for (with_shift, with_level3) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            if with_level3 && level3.is_none() {
                continue;
            }
            let mut state = State::new(keymap.clone());
            // xkbcommon's Lock is modifier index 1, bit 0x02 as in X.
            let locked = if caps_lock { u32::from(REAL_LOCK) } else { 0 };
            state.update_mask(0, 0, locked, 0, 0, group);
            let mut active = if caps_lock { REAL_LOCK } else { 0 };
            if with_shift {
                state.update_key(u32::from(shift), KeyDirection::Down);
                active |= REAL_SHIFT;
            }
            if let (true, Some(level3), Some(mask)) = (with_level3, level3, level3_mask) {
                state.update_key(u32::from(level3), KeyDirection::Down);
                active |= mask;
            }
            for (offset, mapping) in server.iter().enumerate() {
                let keycode = min + offset as u32;
                if layout_leaves_key_empty(keymap, keycode) {
                    continue;
                }
                let expected = state
                    .key_get_syms(keycode)
                    .first()
                    .map_or(0, |symbol| symbol.raw());
                let actual = server_keysym(mapping, types, group, active);
                if expected != actual
                    && (produces_character(expected) || produces_character(actual))
                {
                    if !caps_lock {
                        return None;
                    }
                    let mismatch = CapsLockMismatch {
                        keycode: keycode as u8,
                        shift: with_shift,
                        level3: with_level3,
                    };
                    if !caps_lock_mismatches.contains(&mismatch) {
                        caps_lock_mismatches.push(mismatch);
                    }
                }
            }
        }
    }
    Some(caps_lock_mismatches)
}

/// Verify that the modifier keycodes used by the injector are actually
/// attached to server modifiers. Matching symbol levels alone is not enough
/// if Shift or ISO_Level3_Shift was removed from the XKB modifier maps.
fn modifier_maps_match(keymap: &Keymap, modifiers: &ServerModifiers<'_>) -> bool {
    let keycode_for = |wanted: u32| {
        keymap
            .iter_keycodes()
            .copied()
            .filter(|&keycode| keycode <= 255)
            .filter(|&keycode| {
                (0..keymap.num_layouts_for_key(keycode).unwrap_or(0)).any(|group| {
                    (0..keymap.num_levels_for_key(keycode, group)).any(|level| {
                        keymap
                            .key_get_syms_by_level(keycode, group, level)
                            .is_ok_and(|symbols| {
                                symbols.iter().any(|symbol| symbol.raw() == wanted)
                            })
                    })
                })
            })
            .min()
            .map(|keycode| keycode as u8)
    };
    let Some(shift) = keycode_for(0xffe1) else {
        return false;
    };
    let shift_mask = u16::from(ModMask::SHIFT);
    if !modifiers
        .real
        .iter()
        .any(|mapping| mapping.keycode == shift && u16::from(mapping.mods) & shift_mask != 0)
    {
        return false;
    }

    let Some(level3) = keycode_for(0xfe03) else {
        // Layouts without a Level3 key need only the verified Shift mapping.
        return true;
    };
    // Real modifiers directly or through virtual ones; the reply's virtual
    // table is compact, so it is never indexed by virtual modifier bit.
    modifiers.real_mask_of(level3) != 0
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
    fn a_server_map_reporting_empty_levels_as_no_symbol_verifies() {
        let names = parse_rules_names(b"evdev\0pc105\0us\0\0\0").unwrap();
        let Some(keymap) = compile(&names) else {
            // No XKB data on this machine; nothing to compare against.
            return;
        };
        // Describe every key the way the X server's XKB map does: one
        // keysym per level, 0 where the level has no symbol.
        let mut empty_levels = 0;
        let server: Vec<xkb::KeySymMap> = (8u32..=255)
            .map(|keycode| {
                let groups = keymap.num_layouts_for_key(keycode).unwrap_or(0);
                let width = (0..groups)
                    .map(|group| keymap.num_levels_for_key(keycode, group))
                    .max()
                    .unwrap_or(0);
                let mut syms = Vec::new();
                for group in 0..groups {
                    for level in 0..width {
                        let compiled = keymap
                            .key_get_syms_by_level(keycode, group, level)
                            .unwrap_or_default();
                        if compiled.is_empty() {
                            empty_levels += 1;
                        }
                        syms.push(compiled.first().map_or(0, |sym| sym.raw()));
                    }
                }
                xkb::KeySymMap {
                    kt_index: [0; 4],
                    group_info: u8::try_from(groups).unwrap(),
                    width: u8::try_from(width).unwrap(),
                    syms,
                }
            })
            .collect();
        assert!(empty_levels > 0, "the US keymap has keys with empty levels");
        assert!(xkb_symbols_match(&keymap, 8, &server));

        // A character mapped onto a key the layout leaves empty, as XTEST
        // output does for a character the layout cannot type, still
        // verifies; changing one of the layout's own keys does not.
        let mut with_spare = server.clone();
        let spare = with_spare
            .iter()
            .position(|mapping| mapping.syms.is_empty())
            .expect("the US keymap leaves some keycodes empty");
        with_spare[spare] = xkb::KeySymMap {
            kt_index: [0; 4],
            group_info: 1,
            width: 2,
            syms: vec![0xe9, 0xe9],
        };
        assert!(xkb_symbols_match(&keymap, 8, &with_spare));
        let mut changed = server.clone();
        let letter = usize::try_from(24 - 8).unwrap();
        changed[letter].syms[0] = 0x52;
        assert!(!xkb_symbols_match(&keymap, 8, &changed));
    }

    /// Fedora 45's Xorg/Xvfb map XF86AudioBassBoost on `<I217>`, which
    /// libxkbcommon compiles as an empty level from the same names. A key
    /// that types no character must not make the layout unverifiable; a
    /// character (or Return) on an empty level still must.
    #[test]
    fn non_character_keysyms_on_empty_levels_do_not_fail_verification() {
        let names = parse_rules_names(b"evdev\0pc105\0us\0\0\0").unwrap();
        let Some(keymap) = compile(&names) else {
            return;
        };
        let server: Vec<xkb::KeySymMap> = (8u32..=255)
            .map(|keycode| {
                let groups = keymap.num_layouts_for_key(keycode).unwrap_or(0);
                let width = (0..groups)
                    .map(|group| keymap.num_levels_for_key(keycode, group))
                    .max()
                    .unwrap_or(0);
                let mut syms = Vec::new();
                for group in 0..groups {
                    for level in 0..width {
                        let compiled = keymap
                            .key_get_syms_by_level(keycode, group, level)
                            .unwrap_or_default();
                        syms.push(compiled.first().map_or(0, |sym| sym.raw()));
                    }
                }
                xkb::KeySymMap {
                    kt_index: [0; 4],
                    group_info: u8::try_from(groups).unwrap(),
                    width: u8::try_from(width).unwrap(),
                    syms,
                }
            })
            .collect();
        // A key the layout defines with an empty level.
        let (index, level) = server
            .iter()
            .enumerate()
            .find_map(|(index, mapping)| {
                (mapping.group_info & 0x0f != 0)
                    .then(|| mapping.syms.iter().position(|&sym| sym == 0))
                    .flatten()
                    .map(|level| (index, level))
            })
            .expect("the US keymap defines a key with an empty level");
        let with = |symbol: u32| {
            let mut map = server.clone();
            map[index].syms[level] = symbol;
            map
        };
        assert!(
            xkb_symbols_match(&keymap, 8, &with(0x1008_10d1)),
            "XF86AudioBassBoost"
        );
        assert!(
            xkb_symbols_match(&keymap, 8, &with(0x1008_ff14)),
            "XF86AudioPlay"
        );
        assert!(
            !xkb_symbols_match(&keymap, 8, &with(0xe9)),
            "eacute types a character"
        );
        assert!(
            !xkb_symbols_match(&keymap, 8, &with(0xff0d)),
            "Return types a character"
        );
    }

    /// XTEST output borrows keys the layout leaves without symbols, and the
    /// core-protocol restore leaves them with no group. A key the layout
    /// defines with only empty levels (keycode 248 in Fedora's `evdev` US
    /// keymap) must verify in that restored form too.
    #[test]
    fn a_restored_spare_with_only_empty_levels_still_verifies() {
        let names = parse_rules_names(b"evdev\0pc105\0us\0\0\0").unwrap();
        let Some(keymap) = compile(&names) else {
            return;
        };
        let restored = xkb::KeySymMap {
            kt_index: [0; 4],
            group_info: 0,
            width: 2,
            syms: Vec::new(),
        };
        let empty_levels_only = keymap.iter_keycodes().copied().find(|&keycode| {
            keycode <= 255
                && keymap.num_layouts_for_key(keycode).unwrap_or(0) > 0
                && layout_leaves_key_empty(&keymap, keycode)
        });
        if let Some(keycode) = empty_levels_only {
            assert!(xkb_symbols_match(
                &keymap,
                keycode as u8,
                std::slice::from_ref(&restored)
            ));
        }
        // A key with real symbols restored as empty is still a mismatch.
        let letter = 38; // <AC01>, `a` on US
        assert!(!layout_leaves_key_empty(&keymap, letter));
        assert!(!xkb_symbols_match(
            &keymap,
            letter as u8,
            std::slice::from_ref(&restored)
        ));
    }

    const TEST_LEVEL3_REAL: u16 = 0x80; // Mod5, as Xorg binds ISO_Level3_Shift

    /// The real modifier mask a combination sets on the server.
    fn combo_mask(shift: bool, lock: bool, level3: bool) -> u16 {
        (if shift { REAL_SHIFT } else { 0 })
            | (if lock { REAL_LOCK } else { 0 })
            | (if level3 { TEST_LEVEL3_REAL } else { 0 })
    }

    /// Describe `keymap` in `group` as an X server's XKB map would: per key,
    /// one keysym per level, and a key type whose entries say which level
    /// each Shift/Lock/Level3 combination selects (taken from xkbcommon's
    /// own state, so a faithful server verifies).
    fn server_description(
        keymap: &Keymap,
        group: usize,
    ) -> (Vec<xkb::KeySymMap>, Vec<xkb::KeyType>, Vec<xkb::KeyModMap>) {
        let shift = keycode_of(keymap, group, 0xffe1).unwrap();
        let level3 = keycode_of(keymap, group, 0xfe03);
        let mut types: Vec<xkb::KeyType> = Vec::new();
        let mut maps = Vec::new();
        for keycode in 8u32..=255 {
            let groups = keymap.num_layouts_for_key(keycode).unwrap_or(0);
            let width = (0..groups)
                .map(|g| keymap.num_levels_for_key(keycode, g))
                .max()
                .unwrap_or(0);
            let mut syms = Vec::new();
            let mut kt_index = [0u8; 4];
            for g in 0..groups {
                for level in 0..width {
                    let compiled = keymap
                        .key_get_syms_by_level(keycode, g, level)
                        .unwrap_or_default();
                    syms.push(compiled.first().map_or(0, |sym| sym.raw()));
                }
                let mut entries = Vec::new();
                for lock in [false, true] {
                    for with_shift in [false, true] {
                        for with_level3 in [false, true] {
                            if with_level3 && level3.is_none() {
                                continue;
                            }
                            let mut state = State::new(keymap.clone());
                            state.update_mask(0, 0, if lock { 2 } else { 0 }, 0, 0, g);
                            if with_shift {
                                state.update_key(u32::from(shift), KeyDirection::Down);
                            }
                            if with_level3 {
                                state.update_key(u32::from(level3.unwrap()), KeyDirection::Down);
                            }
                            let level = state.key_get_level(keycode, g).unwrap_or(0);
                            entries.push((combo_mask(with_shift, lock, with_level3), level as u8));
                        }
                    }
                }
                let key_type = test_key_type(&entries);
                let index = types
                    .iter()
                    .position(|existing| same_type(existing, &key_type))
                    .unwrap_or_else(|| {
                        types.push(key_type);
                        types.len() - 1
                    });
                if let Some(slot) = kt_index.get_mut(g) {
                    *slot = u8::try_from(index).unwrap();
                }
            }
            maps.push(xkb::KeySymMap {
                kt_index,
                group_info: u8::try_from(groups).unwrap(),
                width: u8::try_from(width).unwrap(),
                syms,
            });
        }
        let mut modmap = vec![xkb::KeyModMap {
            keycode: shift,
            mods: ModMask::from(REAL_SHIFT),
        }];
        if let Some(level3) = level3 {
            modmap.push(xkb::KeyModMap {
                keycode: level3,
                mods: ModMask::from(TEST_LEVEL3_REAL),
            });
        }
        (maps, types, modmap)
    }

    fn test_key_type(entries: &[(u16, u8)]) -> xkb::KeyType {
        xkb::KeyType {
            mods_mask: ModMask::from(REAL_SHIFT | REAL_LOCK | TEST_LEVEL3_REAL),
            mods_mods: ModMask::from(REAL_SHIFT | REAL_LOCK | TEST_LEVEL3_REAL),
            mods_vmods: xkb::VMod::from(0u16),
            num_levels: entries
                .iter()
                .map(|&(_, level)| level + 1)
                .max()
                .unwrap_or(1),
            has_preserve: false,
            map: entries
                .iter()
                .filter(|&&(_, level)| level != 0)
                .map(|&(mask, level)| xkb::KTMapEntry {
                    active: true,
                    mods_mask: ModMask::from(mask),
                    level,
                    mods_mods: ModMask::from(mask),
                    mods_vmods: xkb::VMod::from(0u16),
                })
                .collect(),
            preserve: Vec::new(),
        }
    }

    fn same_type(a: &xkb::KeyType, b: &xkb::KeyType) -> bool {
        a.map.len() == b.map.len()
            && a.map.iter().zip(&b.map).all(|(x, y)| {
                u16::from(x.mods_mask) == u16::from(y.mods_mask) && x.level == y.level
            })
    }

    /// Whether the server's key types agree in every Caps Lock state.
    fn types_verify(
        keymap: &Keymap,
        maps: &[xkb::KeySymMap],
        types: &[xkb::KeyType],
        modmap: &[xkb::KeyModMap],
    ) -> bool {
        group_types_verify(keymap, 0, maps, types, modmap)
    }

    fn group_types_verify(
        keymap: &Keymap,
        group: usize,
        maps: &[xkb::KeySymMap],
        types: &[xkb::KeyType],
        modmap: &[xkb::KeyModMap],
    ) -> bool {
        group_type_mismatches(keymap, group, maps, types, modmap)
            .is_some_and(|mismatches| mismatches.is_empty())
    }

    fn group_type_mismatches(
        keymap: &Keymap,
        group: usize,
        maps: &[xkb::KeySymMap],
        types: &[xkb::KeyType],
        modmap: &[xkb::KeyModMap],
    ) -> Option<Vec<CapsLockMismatch>> {
        key_types_match(
            keymap,
            group,
            8,
            maps,
            types,
            &ServerModifiers {
                real: modmap,
                virtual_map: &[],
                virtual_to_real: VirtualToReal {
                    present: 0,
                    real: &[],
                },
            },
        )
    }

    /// Give `keycode` its own copy of its type with `edit` applied, so the
    /// change reaches only that key.
    fn retype(
        maps: &mut [xkb::KeySymMap],
        types: &mut Vec<xkb::KeyType>,
        keycode: usize,
        edit: impl FnOnce(&mut xkb::KeyType),
    ) {
        retype_group(maps, types, keycode, 0, edit);
    }

    /// `retype` for one group of the key only.
    fn retype_group(
        maps: &mut [xkb::KeySymMap],
        types: &mut Vec<xkb::KeyType>,
        keycode: usize,
        group: usize,
        edit: impl FnOnce(&mut xkb::KeyType),
    ) {
        let mapping = &mut maps[keycode - 8];
        let mut key_type = types[usize::from(mapping.kt_index[group])].clone();
        edit(&mut key_type);
        types.push(key_type);
        mapping.kt_index[group] = u8::try_from(types.len() - 1).unwrap();
    }

    /// Key types are checked for the active group only, so the cached
    /// verdict must be per group: a switch to an unchecked group checks it,
    /// one group's failure does not disable another, and new names discard
    /// everything (WX-1226A-03).
    #[test]
    fn layout_verdicts_are_cached_per_group() {
        let us_de = parse_rules_names(b"evdev\0pc105\0us,de\0\0\0").unwrap();
        let de_us = parse_rules_names(b"evdev\0pc105\0de,us\0\0\0").unwrap();
        let mut cache = VerifiedGroups::<bool>::default();
        let mut checks = Vec::new();
        let mut verdict =
            |cache: &mut VerifiedGroups<bool>, names: &Names, group: u32, ok: bool| {
                cache
                    .verdict(names, group, || {
                        checks.push(group);
                        Ok(ok)
                    })
                    .unwrap()
            };
        // Group 0 is valid, group 1 deliberately broken.
        assert!(verdict(&mut cache, &us_de, 0, true));
        assert!(!verdict(&mut cache, &us_de, 1, false));
        // Switching back and forth reuses each group's own verdict.
        for _ in 0..3 {
            assert!(verdict(&mut cache, &us_de, 0, false));
            assert!(!verdict(&mut cache, &us_de, 1, true));
        }
        // Different names check again from scratch.
        assert!(verdict(&mut cache, &de_us, 1, true));
        assert!(verdict(&mut cache, &de_us, 0, true));
        assert_eq!(checks, [0, 1, 1, 0]);

        // A failed check is not cached.
        let mut cache = VerifiedGroups::<bool>::default();
        assert!(cache
            .verdict(&us_de, 0, || Err(X11Error::Protocol("gone".into())))
            .is_err());
        assert!(cache.verdict(&us_de, 0, || Ok(true)).unwrap());
    }

    /// Multi-layout keymaps: each group's key types are verified on their
    /// own, and AltGr characters of the German group (@, €, \\) need its
    /// Level3 selection (WX-1226A-03).
    #[test]
    fn each_group_of_a_two_layout_keymap_verifies_its_own_key_types() {
        // <AD01> q/@, <AD03> e/€, <AE11> ß/\\ on the German layout.
        let altgr_keys = [(24, 0x40), (26, 0x20ac), (20, 0x5c)];
        for (layout, de_group) in [
            (&b"evdev\0pc105\0us,de\0\0\0"[..], 1),
            (&b"evdev\0pc105\0de,us\0\0\0"[..], 0),
        ] {
            let names = parse_rules_names(layout).unwrap();
            let Some(keymap) = compile(&names) else {
                return;
            };
            assert_eq!(keymap.num_layouts(), 2);
            let us_group = 1 - de_group;
            let (maps, types, modmap) = server_description(&keymap, de_group);
            for group in [0, 1] {
                assert!(
                    group_types_verify(&keymap, group, &maps, &types, &modmap),
                    "a faithful server verifies group {group}"
                );
            }
            for (keycode, symbol) in altgr_keys {
                let mapping = &maps[keycode - 8];
                let width = usize::from(mapping.width);
                assert!(
                    mapping.syms[de_group * width..(de_group + 1) * width].contains(&symbol),
                    "de has {symbol:#x} on keycode {keycode}"
                );
                let (mut changed, mut changed_types) = (maps.clone(), types.clone());
                retype_group(
                    &mut changed,
                    &mut changed_types,
                    keycode,
                    de_group,
                    |key_type| {
                        key_type
                            .map
                            .retain(|entry| u16::from(entry.mods_mask) & TEST_LEVEL3_REAL == 0);
                    },
                );
                assert!(
                    !group_types_verify(&keymap, de_group, &changed, &changed_types, &modmap),
                    "Level3 selection of {symbol:#x} in the German group"
                );
                // Only the German group is broken: the US group still
                // verifies, so a switch to it may use the layout.
                assert!(
                    group_types_verify(&keymap, us_group, &changed, &changed_types, &modmap),
                    "the US group is unaffected by the German group's {symbol:#x}"
                );
            }
            // Caps Lock in the US group: <AC01> must give `A`.
            let (mut changed, mut changed_types) = (maps.clone(), types.clone());
            retype_group(&mut changed, &mut changed_types, 38, us_group, |key_type| {
                key_type
                    .map
                    .retain(|entry| u16::from(entry.mods_mask) != REAL_LOCK);
            });
            assert!(!group_types_verify(
                &keymap,
                us_group,
                &changed,
                &changed_types,
                &modmap
            ));
            assert!(group_types_verify(
                &keymap,
                de_group,
                &changed,
                &changed_types,
                &modmap
            ));
        }
    }

    /// The server's key types, not just its symbols, decide which character
    /// a synthetic Shift/AltGr/Caps Lock keystroke types (WX-1226-03).
    #[test]
    fn key_types_that_change_shift_level3_or_lock_selection_fail_verification() {
        for layout in [
            &b"evdev\0pc105\0us\0\0\0"[..],
            &b"evdev\0pc105\0de\0\0\0"[..],
            &b"evdev\0pc105\0fr\0\0\0"[..],
            &b"evdev\0pc105\0us\0intl\0\0"[..],
        ] {
            let names = parse_rules_names(layout).unwrap();
            let Some(keymap) = compile(&names) else {
                return;
            };
            let (maps, types, modmap) = server_description(&keymap, 0);
            assert!(
                types_verify(&keymap, &maps, &types, &modmap),
                "a faithful server verifies"
            );

            // <AC01> is `a` on both: Shift no longer selects `A`.
            let (mut changed, mut changed_types) = (maps.clone(), types.clone());
            retype(&mut changed, &mut changed_types, 38, |key_type| {
                key_type
                    .map
                    .retain(|entry| u16::from(entry.mods_mask) != REAL_SHIFT);
            });
            assert_eq!(
                group_type_mismatches(&keymap, 0, &changed, &changed_types, &modmap),
                None,
                "Shift selection fails the layout"
            );

            // Caps Lock no longer selects `A` for <AC01>: not a failure,
            // but that keystroke is listed for avoidance under Caps Lock.
            let (mut changed, mut changed_types) = (maps.clone(), types.clone());
            retype(&mut changed, &mut changed_types, 38, |key_type| {
                key_type
                    .map
                    .retain(|entry| u16::from(entry.mods_mask) != REAL_LOCK);
            });
            assert!(
                !types_verify(&keymap, &changed, &changed_types, &modmap),
                "Lock selection"
            );
            let mismatches = group_type_mismatches(&keymap, 0, &changed, &changed_types, &modmap)
                .expect("a Caps Lock-only difference keeps the layout usable");
            assert!(mismatches.contains(&CapsLockMismatch {
                keycode: 38,
                shift: false,
                level3: false,
            }));
            assert!(mismatches.iter().all(|mismatch| mismatch.keycode == 38));

            // F1 types no character on any level: its type may differ.
            let (mut changed, mut changed_types) = (maps.clone(), types.clone());
            retype(&mut changed, &mut changed_types, 67, |key_type| {
                key_type.map.clear()
            });
            assert!(
                types_verify(&keymap, &changed, &changed_types, &modmap),
                "F1 is harmless"
            );
        }

        // German: AltGr+q types `@`. A type where Level3 selects nothing
        // would make the injector's `@` arrive as `q`.
        let names = parse_rules_names(b"evdev\0pc105\0de\0\0\0").unwrap();
        let Some(keymap) = compile(&names) else {
            return;
        };
        let (maps, types, modmap) = server_description(&keymap, 0);
        let q = 24;
        assert!(maps[q - 8].syms.contains(&0x40), "de has @ on <AD01>");
        let (mut changed, mut changed_types) = (maps.clone(), types.clone());
        retype(&mut changed, &mut changed_types, q, |key_type| {
            key_type
                .map
                .retain(|entry| u16::from(entry.mods_mask) & TEST_LEVEL3_REAL == 0);
        });
        assert!(
            !types_verify(&keymap, &changed, &changed_types, &modmap),
            "Level3 selection"
        );
        // A Level3 key bound to no real modifier cannot type its level.
        assert!(!types_verify(&keymap, &maps, &types, &modmap[..1]));
    }

    #[test]
    fn server_keysym_follows_the_key_type_and_out_of_range_groups() {
        let key_type = test_key_type(&[(REAL_SHIFT, 1)]);
        let mapping = xkb::KeySymMap {
            kt_index: [0; 4],
            group_info: 1,
            width: 2,
            syms: vec![0x61, 0x41],
        };
        let types = [key_type];
        assert_eq!(server_keysym(&mapping, &types, 0, 0), 0x61);
        assert_eq!(server_keysym(&mapping, &types, 0, REAL_SHIFT), 0x41);
        // Modifiers outside the type's mask are ignored; unmapped
        // combinations fall back to level 0.
        assert_eq!(server_keysym(&mapping, &types, 0, REAL_SHIFT | 0x08), 0x41);
        assert_eq!(server_keysym(&mapping, &types, 0, REAL_LOCK), 0x61);
        // Group 1 on a one-group key wraps to group 0.
        assert_eq!(server_keysym(&mapping, &types, 1, REAL_SHIFT), 0x41);
        let no_groups = xkb::KeySymMap {
            group_info: 0,
            syms: Vec::new(),
            ..mapping
        };
        assert_eq!(server_keysym(&no_groups, &types, 0, 0), 0);
    }

    #[test]
    fn virtual_modifiers_resolve_through_the_reply_table() {
        // Only vmods 0 and 3 are present: their real masks are 0x08, 0x80.
        let real = [ModMask::from(0x08u16), ModMask::from(0x80u16)];
        let table = VirtualToReal {
            present: 0b1001,
            real: &real,
        };
        assert_eq!(table.resolve(0b1000), 0x80);
        assert_eq!(table.resolve(0b0001), 0x08);
        assert_eq!(table.resolve(0b0110), 0);
    }

    #[test]
    fn a_keymap_check_covers_shifted_levels() {
        let names = parse_rules_names(b"evdev\0pc105\0us\0\0\0").unwrap();
        let Some(keymap) = compile(&names) else {
            // No XKB data on this machine; nothing to compare against.
            return;
        };
        let keycode = 24u32;
        let symbols = keymap.key_get_syms_by_level(keycode, 0, 0).unwrap()[0];
        let shifted = keymap.key_get_syms_by_level(keycode, 0, 1).unwrap()[0];
        let map_for = |shifted_symbol| xkb::KeySymMap {
            kt_index: [0; 4],
            group_info: 1,
            width: 2,
            syms: vec![symbols.raw(), shifted_symbol],
        };
        assert!(xkb_symbols_match(
            &keymap,
            keycode as u8,
            &[map_for(shifted.raw())]
        ));
        assert!(!xkb_symbols_match(&keymap, keycode as u8, &[map_for(0x52)]));
    }

    #[test]
    fn modifier_verification_requires_shift_and_level3_bindings() {
        let us = compile(&parse_rules_names(b"evdev\0pc105\0us\0\0\0").unwrap()).unwrap();
        let shift = us
            .iter_keycodes()
            .copied()
            .find(|&keycode| {
                (0..us.num_layouts_for_key(keycode).unwrap_or(0)).any(|group| {
                    (0..us.num_levels_for_key(keycode, group)).any(|level| {
                        us.key_get_syms_by_level(keycode, group, level)
                            .is_ok_and(|syms| syms.iter().any(|sym| sym.raw() == 0xffe1))
                    })
                })
            })
            .unwrap() as u8;
        let shift_map = [xkb::KeyModMap {
            keycode: shift,
            mods: ModMask::SHIFT,
        }];
        let us_level3 = us.iter_keycodes().copied().find(|&keycode| {
            (0..us.num_layouts_for_key(keycode).unwrap_or(0)).any(|group| {
                (0..us.num_levels_for_key(keycode, group)).any(|level| {
                    us.key_get_syms_by_level(keycode, group, level)
                        .is_ok_and(|syms| syms.iter().any(|sym| sym.raw() == 0xfe03))
                })
            })
        });
        let mut us_modifiers = shift_map.to_vec();
        if let Some(level3) = us_level3 {
            us_modifiers.push(xkb::KeyModMap {
                keycode: level3 as u8,
                mods: ModMask::M5,
            });
        }
        assert!(modifier_maps_match(
            &us,
            &modifiers(&us_modifiers, &[], 0, &[])
        ));
        assert!(!modifier_maps_match(&us, &modifiers(&[], &[], 0, &[])));

        let Some(de) = compile(&parse_rules_names(b"evdev\0pc105\0de\0\0\0").unwrap()) else {
            return;
        };
        let Some(level3) = de.iter_keycodes().copied().find(|&keycode| {
            (0..de.num_layouts_for_key(keycode).unwrap_or(0)).any(|group| {
                (0..de.num_levels_for_key(keycode, group)).any(|level| {
                    de.key_get_syms_by_level(keycode, group, level)
                        .is_ok_and(|syms| syms.iter().any(|sym| sym.raw() == 0xfe03))
                })
            })
        }) else {
            return;
        };
        let level3_map = [xkb::KeyVModMap {
            keycode: level3 as u8,
            vmods: xkb::VMod::M0,
        }];
        assert!(modifier_maps_match(
            &de,
            &modifiers(&shift_map, &level3_map, 0b1, &[ModMask::M5])
        ));
        assert!(!modifier_maps_match(
            &de,
            &modifiers(&shift_map, &[], 0, &[])
        ));

        // The reply's virtual table is compact: with virtual modifiers 0
        // and 3 present it has two entries, and virtual modifier 3 (here
        // AltGr's LevelThree) is the second, not index 3 (WX-1226B-02).
        let sparse = |vmods: xkb::VMod, table: &[ModMask]| {
            let map = [xkb::KeyVModMap {
                keycode: level3 as u8,
                vmods,
            }];
            let present = 0b1001;
            modifier_maps_match(&de, &modifiers(&shift_map, &map, present, table))
        };
        assert!(sparse(xkb::VMod::M3, &[ModMask::from(0u16), ModMask::M5]));
        // Mapped through two virtual modifiers, one of them unbound.
        assert!(sparse(
            xkb::VMod::M0 | xkb::VMod::M3,
            &[ModMask::from(0u16), ModMask::M5]
        ));
        // Virtual modifier 3 bound to nothing: AltGr sets no real modifier.
        assert!(!sparse(xkb::VMod::M3, &[ModMask::M5, ModMask::from(0u16)]));
        // Virtual modifier 1 is absent from the reply and resolves to none.
        assert!(!sparse(xkb::VMod::M1, &[ModMask::M5, ModMask::M5]));
    }

    fn modifiers<'a>(
        real: &'a [xkb::KeyModMap],
        virtual_map: &'a [xkb::KeyVModMap],
        present: u16,
        table: &'a [ModMask],
    ) -> ServerModifiers<'a> {
        ServerModifiers {
            real,
            virtual_map,
            virtual_to_real: VirtualToReal {
                present,
                real: table,
            },
        }
    }

    /// Against a real X server: each group of a two-layout keymap set with
    /// setxkbmap verifies, symbols, modifier maps (through the compact
    /// virtual-modifier table) and key types alike (WX-1226B-02).
    #[test]
    #[ignore = "needs a disposable X server"]
    fn xvfb_each_group_of_a_two_layout_server_keymap_verifies() {
        struct RestoreUs;
        impl Drop for RestoreUs {
            fn drop(&mut self) {
                let _ = std::process::Command::new("setxkbmap")
                    .args(["-layout", "us", "-variant", "", "-option", ""])
                    .status();
            }
        }
        let _restore = RestoreUs;
        for layout in ["us,de", "de,us", "fr,us"] {
            let status = std::process::Command::new("setxkbmap")
                .args(["-layout", layout, "-variant", ",", "-option", ""])
                .status()
                .expect("setxkbmap (x11-xkb-utils) is needed for this check");
            assert!(status.success(), "setxkbmap -layout {layout}");
            let watcher = Watcher::connect().expect("XKB connection");
            let reply = watcher
                .conn
                .get_property(
                    false,
                    watcher.root,
                    watcher.rules_names,
                    AtomEnum::STRING,
                    0,
                    1024,
                )
                .unwrap()
                .reply()
                .unwrap();
            let names = parse_rules_names(&reply.value).expect("layout names");
            assert_eq!(names.layout.as_deref(), Some(layout));
            for group in 0..2 {
                let verdict = watcher.names_match_server(&names, group).unwrap();
                let Some(mismatches) = verdict else {
                    panic!("{layout} group {group} verifies against the server");
                };
                // Only French AltGr letters whose automatic type differs.
                assert!(
                    mismatches.iter().all(|mismatch| mismatch.level3),
                    "{layout} group {group}: {mismatches:?}"
                );
            }
        }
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
