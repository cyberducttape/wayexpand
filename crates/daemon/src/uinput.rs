//! Explicit, layout-aware Linux uinput output. This is output only; it does
//! not capture keys and therefore must be paired with an explicitly selected
//! input source (normally evdev on GNOME).
//!
//! A character the layout cannot type directly may be typed as a dead key
//! followed by one more key (`ê` as dead circumflex then `e` on German).
//! Only a sequence the session locale's Compose table resolves to exactly
//! that character is used, and only when the character is what the dead
//! key means: the base letter with the dead key's accent, or the accent on
//! its own. Output never stops between a dead key and the key after it, so
//! no dead key is left pending in the application.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use evdev::{uinput::VirtualDevice, AttributeSet, InputEvent, KeyCode, LedCode};
use wayexpand_backend_evdev::KeyboardLayoutProvider;
use wayexpand_core::{
    InjectorCapabilities, InjectorError, OutputCheckpoint, PreflightFailure, PreflightRefusal,
    TextInjector,
};
use xkbcommon_rs::{
    xkb_keymap::RuleNames, xkb_state::KeyDirection, Context, Keymap, KeymapFormat, State,
};

const NAME: &str = "uinput";
const MAX_TEXT_CHARS: usize = 512;
const XKB_OFFSET: u32 = 8;
const LEFT: u32 = KeyCode::KEY_LEFT.0 as u32;
const BACKSPACE: u32 = KeyCode::KEY_BACKSPACE.0 as u32;
const UINPUT_DEVICE_PREFIX: &str = "WayExpand virtual keyboard";
/// Stable refusal messages; `backend_refusal_category` maps them to the
/// content-free categories that drive the "Copy snippet" notice.
pub(crate) const REFUSAL_CONTROL_CHARACTERS: &str =
    "uinput does not synthesize newline or tab; use an authorized clipboard-paste route for this application";
pub(crate) const REFUSAL_LAYOUT_CHARACTER: &str =
    "text contains a character unavailable on the active layout";

const COMMON_MODIFIER_KEYS: &[u32] = &[
    KeyCode::KEY_LEFTSHIFT.0 as u32,
    KeyCode::KEY_RIGHTSHIFT.0 as u32,
    KeyCode::KEY_LEFTCTRL.0 as u32,
    KeyCode::KEY_RIGHTCTRL.0 as u32,
    KeyCode::KEY_LEFTALT.0 as u32,
    KeyCode::KEY_RIGHTALT.0 as u32,
    KeyCode::KEY_LEFTMETA.0 as u32,
    KeyCode::KEY_RIGHTMETA.0 as u32,
];

/// Whether `pressed` (a pressed-key or supported-key set) contains any of `keys`.
fn held_modifier(pressed: &evdev::AttributeSetRef<KeyCode>, keys: &HashSet<u32>) -> bool {
    keys.iter().any(|code| {
        u16::try_from(*code)
            .ok()
            .is_some_and(|code| pressed.contains(KeyCode(code)))
    })
}

/// Why a selected-seat input device matters to uinput output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceRole {
    /// Cannot hold a modifier, toggle a lock, or show the lock state.
    Irrelevant,
    /// Has a modifier or lock key (a foot pedal, a macro pad, a Shift-only
    /// accessibility switch) or a Caps Lock indicator, but is no keyboard.
    ModifierOrLock,
    /// A full keyboard.
    Keyboard,
}

fn device_role(
    supported: &evdev::AttributeSetRef<KeyCode>,
    has_caps_led: bool,
    modifier_keys: &HashSet<u32>,
    lock_keys: &HashSet<u32>,
) -> DeviceRole {
    if supported.contains(KeyCode::KEY_A) && supported.contains(KeyCode::KEY_SPACE) {
        DeviceRole::Keyboard
    } else if has_caps_led
        || held_modifier(supported, modifier_keys)
        || held_modifier(supported, lock_keys)
    {
        DeviceRole::ModifierOrLock
    } else {
        DeviceRole::Irrelevant
    }
}

fn active_text_lock(leds: &evdev::AttributeSetRef<LedCode>) -> bool {
    // Caps Lock changes alphabetic output on ordinary keycodes. Num Lock is
    // handled by never selecting numeric-keypad keycodes for text output.
    leds.contains(LedCode::LED_CAPSL)
}

fn is_numeric_keypad_key(key: u32) -> bool {
    // Linux input-event-codes: KP Asterisk, KP 0-9 and decimal/operators.
    matches!(key, 55 | 71..=83 | 96 | 98 | 117 | 121)
}

fn move_cursor_checked(
    count: usize,
    checkpoint: Option<&OutputCheckpoint>,
    mut tap_left: impl FnMut() -> Result<(), InjectorError>,
) -> Result<(), InjectorError> {
    for _ in 0..count {
        if let Some(checkpoint) = checkpoint {
            checkpoint
                .check()
                .map_err(|message| error(format!("cursor movement interrupted: {message}")))?;
        }
        tap_left()?;
    }
    Ok(())
}

fn discover_modifier_keys(
    keymap: &Keymap,
    group: usize,
) -> Result<(u32, Option<u32>, HashSet<u32>), InjectorError> {
    let mut modifiers: HashSet<u32> = COMMON_MODIFIER_KEYS.iter().copied().collect();
    let mut shift = None;
    let mut level3 = None;
    let mut state = State::new(keymap.clone());
    state.update_mask(0, 0, 0, 0, 0, group);
    for &xkb_code in keymap.iter_keycodes() {
        let Some(key) = xkb_code.checked_sub(XKB_OFFSET) else {
            continue;
        };
        for sym in state.key_get_syms(xkb_code) {
            match xkbcommon_rs::keysym::keysym_get_name(&sym).as_deref() {
                Some("Shift_L" | "Shift_R") => {
                    modifiers.insert(key);
                    shift.get_or_insert(key);
                }
                Some("ISO_Level3_Shift" | "ISO_Level3_Latch" | "ISO_Level3_Lock") => {
                    modifiers.insert(key);
                    level3.get_or_insert(key);
                }
                Some(
                    "Control_L" | "Control_R" | "Alt_L" | "Alt_R" | "Meta_L" | "Meta_R" | "Super_L"
                    | "Super_R" | "Hyper_L" | "Hyper_R" | "Caps_Lock" | "Num_Lock" | "Scroll_Lock",
                ) => {
                    modifiers.insert(key);
                }
                _ => {}
            }
        }
    }
    shift
        .map(|shift| (shift, level3, modifiers))
        .ok_or_else(|| error("active XKB map has no Shift key"))
}

/// Keycodes that can toggle a lock on alphabetic output in the active group,
/// at any shift level (`shift:both_capslock` puts Caps_Lock on level 2).
fn discover_lock_keys(keymap: &Keymap, group: usize) -> HashSet<u32> {
    let mut keys = HashSet::new();
    for &xkb_code in keymap.iter_keycodes() {
        let Some(key) = xkb_code.checked_sub(XKB_OFFSET) else {
            continue;
        };
        for level in 0..keymap.num_levels_for_key(xkb_code, group) {
            let Ok(syms) = keymap.key_get_syms_by_level(xkb_code, group, level) else {
                continue;
            };
            if syms.iter().any(|sym| {
                matches!(
                    xkbcommon_rs::keysym::keysym_get_name(sym).as_deref(),
                    Some("Caps_Lock" | "Shift_Lock")
                )
            }) {
                keys.insert(key);
            }
        }
    }
    keys
}

/// Compositors known to keep one keyboard state per seat and mirror its LEDs
/// onto every keyboard. Source evidence, checked 2026-12-09:
/// - KWin: one `Xkb` owned by `KeyboardInputRedirection` and bound to the
///   seat; `Xkb::updateModifiers` derives LEDs from that state, and
///   `Device::setLeds` hands the new value to `libinput_device_led_update`.
///   `InputRedirection::updateLeds` fans out to every device and
///   `addInputDevice` applies the current LEDs to a new one (read from a
///   summary of `input.cpp`, not verbatim).
/// - Mutter: one `seat_impl->xkb`; `meta_seat_impl_sync_leds_in_impl`
///   updates every seat device (verbatim); it also runs when a device is
///   added (summary only).
///
/// wlroots-based compositors keep state per keyboard group, so they are not
/// listed. LEDs that disagree still pause output everywhere.
pub(crate) fn seat_global_lock_state(compositor: wayexpand_backend_selection::Compositor) -> bool {
    matches!(
        compositor,
        wayexpand_backend_selection::Compositor::KdePlasma
            | wayexpand_backend_selection::Compositor::Gnome
    )
}

/// What one selected-seat keyboard tells us about Caps Lock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CapsLockObservation {
    /// The device has a Caps Lock LED; this is its state.
    Led(bool),
    /// No Caps Lock LED, but the device can send a key the keymap maps to a
    /// lock, so it may have changed a lock state we cannot see.
    UnobservableLockCapable,
    /// No Caps Lock LED and no lock key: it cannot change the lock state.
    Irrelevant,
}

/// Decide the effective Caps Lock state, or refuse when it is ambiguous.
///
/// `seat_global_lock_state` is true where the compositor keeps one keyboard
/// state per seat and mirrors its LEDs onto every keyboard (KWin, Mutter);
/// there any LED is authoritative for the whole seat, including the uinput
/// device. Elsewhere (wlroots groups keyboards per keymap), a lock-capable
/// device without an LED may carry its own lock state, so output refuses.
fn effective_caps_lock(
    observations: &[CapsLockObservation],
    keymap_has_lock_key: bool,
    seat_global_lock_state: bool,
) -> Result<bool, &'static str> {
    let mut active = None;
    let mut ambiguous = false;
    for observation in observations {
        match *observation {
            CapsLockObservation::Led(state) => {
                if active.is_some_and(|previous| previous != state) {
                    return Err(
                        "selected-seat keyboards disagree about Caps Lock; uinput replacement is paused",
                    );
                }
                active = Some(state);
            }
            CapsLockObservation::UnobservableLockCapable => ambiguous = true,
            CapsLockObservation::Irrelevant => {}
        }
    }
    if !keymap_has_lock_key {
        // No key in the active layout can toggle the lock. An LED that is
        // already lit (set before a layout change) is still honoured.
        return Ok(active.unwrap_or(false));
    }
    match active {
        None => Err("Caps Lock state cannot be verified; uinput replacement is paused"),
        Some(state) if seat_global_lock_state || !ambiguous => Ok(state),
        Some(_) => Err(
            "a keyboard without a Caps Lock indicator can change Caps Lock on this compositor; uinput replacement is paused",
        ),
    }
}

/// Call `visit` with each key, modifier combination and keysym the layout
/// offers for typing, lowest modifier combination first.
fn for_each_typing_symbol(
    keymap: &Keymap,
    group: usize,
    shift_key: u32,
    level3_key: Option<u32>,
    modifier_keys: &HashSet<u32>,
    locked_modifiers: u32,
    mut visit: impl FnMut(Stroke, xkbcommon::xkb::Keysym),
) {
    let masks: &[u8] = if level3_key.is_some() {
        &[0, 1, 2, 3]
    } else {
        &[0, 1]
    };
    for &mask in masks {
        let mut state = State::new(keymap.clone());
        state.update_mask(0, 0, locked_modifiers, 0, 0, group);
        if mask & 1 != 0 {
            state.update_key(shift_key + XKB_OFFSET, KeyDirection::Down);
        }
        if mask & 2 != 0 {
            state.update_key(
                level3_key.expect("level-three masks require a level-three key") + XKB_OFFSET,
                KeyDirection::Down,
            );
        }
        for &xkb_code in keymap.iter_keycodes() {
            let Some(key) = xkb_code.checked_sub(XKB_OFFSET) else {
                continue;
            };
            if modifier_keys.contains(&key)
                || key == LEFT
                || key == BACKSPACE
                || is_numeric_keypad_key(key)
            {
                continue;
            }
            for sym in state.key_get_syms(xkb_code) {
                visit(
                    Stroke {
                        key,
                        modifiers: mask,
                    },
                    sym,
                );
            }
        }
    }
}

fn character_map(
    keymap: &Keymap,
    group: usize,
    shift_key: u32,
    level3_key: Option<u32>,
    modifier_keys: &HashSet<u32>,
    locked_modifiers: u32,
) -> HashMap<char, Stroke> {
    let mut map = HashMap::new();
    for_each_typing_symbol(
        keymap,
        group,
        shift_key,
        level3_key,
        modifier_keys,
        locked_modifiers,
        |stroke, sym| {
            if let Some(ch) = sym.key_char() {
                map.entry(ch).or_insert(stroke);
            }
        },
    );
    map
}

/// The dead keys on the layout, each with the first stroke that types it.
fn dead_key_strokes(
    keymap: &Keymap,
    group: usize,
    shift_key: u32,
    level3_key: Option<u32>,
    modifier_keys: &HashSet<u32>,
    locked_modifiers: u32,
) -> Vec<(u32, Stroke)> {
    let mut dead = Vec::<(u32, Stroke)>::new();
    for_each_typing_symbol(
        keymap,
        group,
        shift_key,
        level3_key,
        modifier_keys,
        locked_modifiers,
        |stroke, sym| {
            let raw = sym.raw();
            if DEAD_KEYS.iter().any(|(dead_sym, ..)| *dead_sym == raw)
                && !dead.iter().any(|(seen, _)| *seen == raw)
            {
                dead.push((raw, stroke));
            }
        },
    );
    dead
}

/// Dead keys WayExpand types (keysym), the combining accent each adds to a
/// base letter, and the spacing accent it stands for on its own.
const DEAD_KEYS: &[(u32, char, char)] = &[
    (0xfe50, '\u{300}', '`'),       // dead_grave
    (0xfe51, '\u{301}', '\u{b4}'),  // dead_acute: ´
    (0xfe52, '\u{302}', '^'),       // dead_circumflex
    (0xfe53, '\u{303}', '~'),       // dead_tilde
    (0xfe54, '\u{304}', '\u{af}'),  // dead_macron: ¯
    (0xfe55, '\u{306}', '\u{2d8}'), // dead_breve: ˘
    (0xfe56, '\u{307}', '\u{2d9}'), // dead_abovedot: ˙
    (0xfe57, '\u{308}', '\u{a8}'),  // dead_diaeresis: ¨
    (0xfe58, '\u{30a}', '\u{2da}'), // dead_abovering: ˚
    (0xfe59, '\u{30b}', '\u{2dd}'), // dead_doubleacute: ˝
    (0xfe5a, '\u{30c}', '\u{2c7}'), // dead_caron: ˇ
    (0xfe5b, '\u{327}', '\u{b8}'),  // dead_cedilla: ¸
    (0xfe5c, '\u{328}', '\u{2db}'), // dead_ogonek: ˛
];
const SPACE_KEYSYM: u32 = 0x20;

/// Characters the layout cannot type directly but can as a dead key and
/// one more key. `compose` resolves two keysyms through the Compose table.
/// A sequence is used only when the table gives exactly the character the
/// dead key means: a base letter (typed directly) with the dead key's
/// accent, or the spacing accent itself, after Space or the dead key again.
/// Unicode alone never decides: the application composes by the table.
fn dead_key_sequences(
    direct: &HashMap<char, Stroke>,
    dead_keys: &[(u32, Stroke)],
    compose: &dyn Fn(u32, u32) -> Option<String>,
) -> HashMap<char, (Stroke, Stroke)> {
    use unicode_normalization::UnicodeNormalization;
    let single = |text: &str| {
        let mut chars = text.chars();
        chars.next().filter(|_| chars.next().is_none())
    };
    let mut sequences = HashMap::new();
    for &(dead_sym, dead) in dead_keys {
        let Some(&(_, accent, spacing)) = DEAD_KEYS.iter().find(|(sym, ..)| *sym == dead_sym)
        else {
            continue;
        };
        if !direct.contains_key(&spacing) {
            let followers = direct
                .get(&' ')
                .map(|space| (SPACE_KEYSYM, *space))
                .into_iter()
                .chain([(dead_sym, dead)]);
            for (follower_sym, follower) in followers {
                if compose(dead_sym, follower_sym).as_deref().and_then(single) == Some(spacing) {
                    sequences.entry(spacing).or_insert((dead, follower));
                    break;
                }
            }
        }
        let mut bases: Vec<_> = direct
            .iter()
            .filter(|(base, _)| base.is_alphabetic())
            .collect();
        // Deterministic choice when two bases compose to one character.
        bases.sort_by_key(|(base, _)| **base);
        for (&base, &stroke) in bases {
            let Some(composed) = single(&[base, accent].into_iter().nfc().collect::<String>())
            else {
                continue;
            };
            if composed == base
                || direct.contains_key(&composed)
                || sequences.contains_key(&composed)
            {
                continue;
            }
            let base_sym = xkbcommon::xkb::Keysym::from_char(base).raw();
            if compose(dead_sym, base_sym).as_deref().and_then(single) == Some(composed) {
                sequences.insert(composed, (dead, stroke));
            }
        }
    }
    sequences
}

/// Resolve two keysyms through the session locale's Compose table, as the
/// applications receiving the keys do. `None` when the table cannot load:
/// then no dead-key sequence is used.
fn locale_compose() -> Option<impl Fn(u32, u32) -> Option<String>> {
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .find_map(|name| std::env::var_os(name).filter(|value| !value.is_empty()))
        .unwrap_or_else(|| "C.UTF-8".into());
    compose_for_locale(&locale)
}

fn compose_for_locale(locale: &std::ffi::OsStr) -> Option<impl Fn(u32, u32) -> Option<String>> {
    use xkbcommon::xkb::compose;
    let context = xkbcommon::xkb::Context::new(xkbcommon::xkb::CONTEXT_NO_FLAGS);
    let table =
        compose::Table::new_from_locale(&context, locale, compose::COMPILE_NO_FLAGS).ok()?;
    let state = std::cell::RefCell::new(compose::State::new(&table, compose::STATE_NO_FLAGS));
    Some(move |first: u32, second: u32| {
        let _context = &context;
        let mut state = state.borrow_mut();
        state.reset();
        state.feed(xkbcommon::xkb::Keysym::new(first));
        state.feed(xkbcommon::xkb::Keysym::new(second));
        (state.status() == compose::Status::Composed)
            .then(|| state.utf8())
            .flatten()
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stroke {
    key: u32,
    modifiers: u8,
}

/// How one character is typed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Typed {
    Key(Stroke),
    /// A dead key, then the key it composes with.
    DeadKey(Stroke, Stroke),
}

/// Every character the layout can type, directly or through a dead key.
fn typing_map(
    direct: HashMap<char, Stroke>,
    dead_keys: &[(u32, Stroke)],
    compose: Option<&dyn Fn(u32, u32) -> Option<String>>,
) -> HashMap<char, Typed> {
    let sequences = compose.map_or_else(HashMap::new, |compose| {
        dead_key_sequences(&direct, dead_keys, compose)
    });
    direct
        .into_iter()
        .map(|(ch, stroke)| (ch, Typed::Key(stroke)))
        .chain(
            sequences
                .into_iter()
                .map(|(ch, (dead, then))| (ch, Typed::DeadKey(dead, then))),
        )
        .collect()
}

pub(crate) struct UinputInjector {
    device: VirtualDevice,
    layout: Box<dyn KeyboardLayoutProvider>,
    generation: Option<u64>,
    chars: HashMap<char, Typed>,
    caps_lock_chars: HashMap<char, Typed>,
    caps_lock_active: bool,
    shift_key: Option<u32>,
    level3_key: Option<u32>,
    modifier_keys: HashSet<u32>,
    lock_keys: HashSet<u32>,
    seat_global_lock_state: bool,
    checkpoint: Option<OutputCheckpoint>,
    progress: usize,
}

impl UinputInjector {
    pub(crate) fn connect(
        layout: Box<dyn KeyboardLayoutProvider>,
        seat_global_lock_state: bool,
    ) -> Result<Self, InjectorError> {
        let seat = wayexpand_backend_evdev::selected_seat_name();
        if !wayexpand_backend_evdev::uinput_output_seat_supported() {
            return Err(error(format!(
                "uinput cannot verify that its virtual keyboard belongs to selected seat {seat:?}; use seat0 or another output route"
            )));
        }
        let mut keys = AttributeSet::<KeyCode>::new();
        for code in 1..=0x2ff {
            keys.insert(KeyCode(code));
        }
        let device = VirtualDevice::builder()
            .map_err(|e| error(format!("opening /dev/uinput: {e}")))?
            .name("WayExpand virtual keyboard")
            .with_keys(&keys)
            .and_then(|builder| builder.build())
            .map_err(|e| error(format!("creating uinput keyboard: {e}")))?;
        let mut injector = Self {
            device,
            layout,
            generation: None,
            chars: HashMap::new(),
            caps_lock_chars: HashMap::new(),
            caps_lock_active: false,
            shift_key: None,
            level3_key: None,
            modifier_keys: COMMON_MODIFIER_KEYS.iter().copied().collect(),
            lock_keys: HashSet::new(),
            seat_global_lock_state,
            checkpoint: None,
            progress: 0,
        };
        // Do not report the route connected until it has a real active
        // layout snapshot. This keeps route readiness aligned with the map
        // used for the first output transaction.
        injector.ensure_layout()?;
        Ok(injector)
    }

    fn ensure_layout(&mut self) -> Result<(), InjectorError> {
        let snapshot = self
            .layout
            .snapshot()
            .ok_or_else(|| error("active keyboard layout is unavailable"))?;
        if self.generation == Some(snapshot.generation) {
            return Ok(());
        }
        let keymap = if let Some(compiled) = snapshot.keymap.as_deref() {
            Keymap::new_from_string(
                Context::new(0).map_err(|e| error(e.to_string()))?,
                compiled,
                KeymapFormat::TextV1,
                0,
            )
        } else {
            let (Some(layout), Some(model), Some(variant)) =
                (snapshot.layout, snapshot.model, snapshot.variant)
            else {
                return Err(error("compositor did not provide a complete XKB layout"));
            };
            Keymap::new_from_names(
                Context::new(0).map_err(|e| error(e.to_string()))?,
                Some(RuleNames {
                    rules: snapshot.rules,
                    model: Some(model),
                    layout: Some(layout),
                    variant: Some(variant),
                    options: snapshot.options,
                }),
                0,
            )
        }
        .map_err(|_| error("could not compile the current XKB keymap"))?;
        if snapshot.group as usize >= keymap.num_layouts() {
            return Err(error("active XKB group is out of range"));
        }
        let (shift_key, level3_key, modifier_keys) =
            discover_modifier_keys(&keymap, snapshot.group as usize)?;
        let compose = locale_compose();
        let compose = compose
            .as_ref()
            .map(|compose| compose as &dyn Fn(u32, u32) -> Option<String>);
        let maps_for = |locked: u32| {
            let group = snapshot.group as usize;
            typing_map(
                character_map(
                    &keymap,
                    group,
                    shift_key,
                    level3_key,
                    &modifier_keys,
                    locked,
                ),
                &dead_key_strokes(
                    &keymap,
                    group,
                    shift_key,
                    level3_key,
                    &modifier_keys,
                    locked,
                ),
                compose,
            )
        };
        self.chars = maps_for(0);
        let caps_mask = keymap
            .mod_get_index("Lock")
            .and_then(|index| 1u32.checked_shl(index as u32))
            .ok_or_else(|| error("active XKB map has no usable Caps Lock modifier"))?;
        self.caps_lock_chars = maps_for(caps_mask);
        self.shift_key = Some(shift_key);
        self.level3_key = level3_key;
        self.modifier_keys = modifier_keys;
        self.lock_keys = discover_lock_keys(&keymap, snapshot.group as usize);
        self.generation = Some(snapshot.generation);
        Ok(())
    }

    /// A press of a physical modifier would combine with the synthetic key.
    /// Lock LEDs are checked as well: an ordinary modifier-release wait does
    /// not clear Caps Lock or Num Lock. Refuse before erasing the trigger.
    fn physical_caps_lock_state(&self) -> Result<bool, PreflightFailure> {
        let refuse = |error| PreflightFailure::new(PreflightRefusal::Refuse, error);
        let mut keyboards = 0usize;
        let mut observations = Vec::new();
        for (path, device) in evdev::enumerate() {
            if !wayexpand_backend_evdev::device_belongs_to_selected_seat(&path) {
                continue;
            }
            if device
                .name()
                .is_some_and(|name| name.starts_with(UINPUT_DEVICE_PREFIX))
            {
                continue;
            }
            let Some(supported) = device.supported_keys() else {
                continue;
            };
            let caps_led = device.supported_leds().is_some_and(active_text_lock);
            // Every device that can hold a modifier or change a lock counts,
            // not just full keyboards: a held pedal Shift corrupts output
            // just as a keyboard's does.
            match device_role(supported, caps_led, &self.modifier_keys, &self.lock_keys) {
                DeviceRole::Irrelevant => continue,
                DeviceRole::Keyboard => keyboards += 1,
                DeviceRole::ModifierOrLock => {}
            }
            let pressed = device
                .get_key_state()
                .map_err(|e| refuse(error(format!("reading physical keyboard state: {e}"))))?;
            if held_modifier(&pressed, &self.modifier_keys) {
                return Err(PreflightFailure::new(
                    PreflightRefusal::ModifierHeld,
                    error("a physical modifier is held; release it before uinput replacement"),
                ));
            }
            observations.push(if caps_led {
                let state = device.get_led_state().map_err(|e| {
                    refuse(error(format!("reading physical keyboard lock state: {e}")))
                })?;
                CapsLockObservation::Led(state.contains(LedCode::LED_CAPSL))
            } else if held_modifier(supported, &self.lock_keys) {
                CapsLockObservation::UnobservableLockCapable
            } else {
                CapsLockObservation::Irrelevant
            });
        }
        if keyboards == 0 {
            return Err(refuse(error(
                "no readable physical keyboard is available to verify modifier state",
            )));
        }
        effective_caps_lock(
            &observations,
            !self.lock_keys.is_empty(),
            self.seat_global_lock_state,
        )
        .map_err(|message| refuse(error(message)))
    }

    /// The character map for the Caps Lock state last read. Preflight and
    /// typing must use the same one: a layout can make different characters
    /// typable while Caps Lock is on.
    fn active_chars(&self) -> &HashMap<char, Typed> {
        active_character_map(self.caps_lock_active, &self.chars, &self.caps_lock_chars)
    }

    fn ensure_physical_modifiers_clear(&mut self) -> Result<(), PreflightFailure> {
        self.caps_lock_active = self.physical_caps_lock_state()?;
        Ok(())
    }

    fn key(&mut self, key: u32, value: i32) -> Result<(), InjectorError> {
        self.device
            .emit(&[InputEvent::new(evdev::EventType::KEY.0, key as u16, value)])
            .map_err(|e| error(format!("uinput key delivery failed: {e}")))
    }

    fn tap_key(&mut self, key: u32) -> Result<(), InjectorError> {
        checked_key_tap(key, |key, value| self.key(key, value))
    }

    /// Type one character. Between a dead key and the key after it the
    /// layout and the output checkpoint (focus, cancellation) are checked
    /// again, so the second key never reaches a different application or
    /// layout; a stop there can leave the dead key pending (see
    /// [`type_dead_key`]).
    fn type_char(&mut self, typed: Typed, generation: Option<u64>) -> Result<(), InjectorError> {
        match typed {
            Typed::Key(stroke) => self.tap(stroke, true),
            Typed::DeadKey(dead, then) => type_dead_key(
                &mut PlanTarget {
                    injector: self,
                    generation,
                },
                dead,
                then,
            ),
        }
    }

    /// Press one stroke. `inserts` says whether it completes a character,
    /// for the output progress record.
    fn tap(&mut self, stroke: Stroke, inserts: bool) -> Result<(), InjectorError> {
        let mut held = Vec::new();
        let mut press_error = None;
        let shift = self.shift_key.expect("layout initialized before typing");
        let level3 = self.level3_key;
        for (bit, code) in [(1, shift), (2, level3.unwrap_or(shift))] {
            if stroke.modifiers & bit != 0 {
                held.push(code);
                if let Err(error) = self.key(code, 1) {
                    press_error = Some(error);
                    break;
                }
            }
        }
        let result = if press_error.is_none() {
            self.tap_key(stroke.key)
        } else {
            Err(press_error.take().expect("error was set"))
        };
        let cleanup = release_modifier_keys(held, |code| self.key(code, 0));
        combine_modifier_cleanup(result, cleanup)?;
        std::thread::sleep(Duration::from_micros(800));
        if inserts {
            self.progress = self.progress.saturating_add(1);
            if let Some(checkpoint) = &self.checkpoint {
                checkpoint.record_insertion(1);
            }
        }
        Ok(())
    }

    /// Read the layout and Caps Lock now and turn `text` into the exact
    /// keystrokes for them, or refuse before anything is typed.
    fn plan_text(&mut self, text: &str) -> Result<TextPlan, InjectorError> {
        self.ensure_layout()?;
        self.ensure_physical_modifiers_clear()?;
        self.plan_for_state_read(text)
    }

    /// `plan_text` for the layout and Caps Lock state read last.
    fn plan_for_state_read(&self, text: &str) -> Result<TextPlan, InjectorError> {
        if text.chars().count() > MAX_TEXT_CHARS {
            return Err(error("text exceeds the uinput output limit"));
        }
        let map = self.active_chars();
        let strokes = text
            .chars()
            .map(|ch| {
                if ch.is_control() {
                    return Err(error(
                        "control characters are not supported by uinput typing",
                    ));
                }
                map.get(&ch)
                    .copied()
                    .ok_or_else(|| error(format!("current layout cannot type U+{:04X}", ch as u32)))
            })
            .collect::<Result<_, _>>()?;
        Ok(TextPlan {
            generation: self.generation,
            caps_lock_active: self.caps_lock_active,
            strokes,
        })
    }

    /// Type a plan, stopping as soon as the layout or Caps Lock is no longer
    /// the one it was made for. Raw key events cannot be atomic: a stop
    /// leaves whatever was already typed (and, in a replacement, the erased
    /// trigger) as it is, and the checkpoint records how far output got.
    fn type_plan(&mut self, plan: &TextPlan, after_erase: bool) -> Result<(), InjectorError> {
        let stopped = |what: &str| {
            let erased = if after_erase {
                "; the trigger was already erased"
            } else {
                ""
            };
            error(format!(
                "{what} changed during output; remaining text was stopped{erased}"
            ))
        };
        for (index, typed) in plan.strokes.iter().enumerate() {
            let current_generation = self.layout.snapshot().map(|snapshot| snapshot.generation);
            if current_generation != plan.generation {
                return Err(stopped("keyboard layout"));
            }
            if caps_lock_recheck_due(index) {
                let caps = self
                    .physical_caps_lock_state()
                    .map_err(InjectorError::from)?;
                if caps != plan.caps_lock_active {
                    return Err(stopped("Caps Lock"));
                }
            }
            if let Some(checkpoint) = &self.checkpoint {
                checkpoint
                    .check()
                    .map_err(|message| error(format!("output interrupted: {message}")))?;
            }
            self.type_char(*typed, plan.generation)?;
        }
        Ok(())
    }

    fn type_text(&mut self, text: &str) -> Result<(), InjectorError> {
        let plan = self.plan_text(text)?;
        self.type_plan(&plan, false)
    }
}

/// Keystrokes prepared for one layout generation and Caps Lock state, one
/// entry per character.
struct TextPlan {
    generation: Option<u64>,
    caps_lock_active: bool,
    strokes: Vec<Typed>,
}

/// Caps Lock is read from every input device, so it is re-read before the
/// first keystroke and then every few rather than before each one.
const CAPS_LOCK_RECHECK_EVERY: usize = 8;

fn caps_lock_recheck_due(index: usize) -> bool {
    index.is_multiple_of(CAPS_LOCK_RECHECK_EVERY)
}

fn active_character_map<'a, T>(
    caps_lock_active: bool,
    chars: &'a HashMap<char, T>,
    caps_lock_chars: &'a HashMap<char, T>,
) -> &'a HashMap<char, T> {
    if caps_lock_active {
        caps_lock_chars
    } else {
        chars
    }
}

fn first_unrepresentable<T>(text: &str, map: &HashMap<char, T>) -> Option<char> {
    text.chars().find(|ch| !map.contains_key(ch))
}

fn error(message: impl Into<String>) -> InjectorError {
    InjectorError {
        backend: NAME,
        message: message.into(),
        retryable: false,
    }
}

/// Emit one synthetic key tap while always making a best-effort release.
/// evdev write errors do not prove that the kernel ignored a preceding event,
/// so even a failed press must be followed by key-up.
fn checked_key_tap(
    key: u32,
    mut emit: impl FnMut(u32, i32) -> Result<(), InjectorError>,
) -> Result<(), InjectorError> {
    if let Err(press_error) = emit(key, 1) {
        let _ = emit(key, 0);
        return Err(press_error);
    }
    if let Err(release_error) = emit(key, 0) {
        let _ = emit(key, 0);
        return Err(release_error);
    }
    Ok(())
}

/// Release every modifier that may have been pressed, retrying failed
/// releases even when another part of the output transaction already failed.
#[derive(Default)]
struct ModifierCleanup {
    first_error: Option<InjectorError>,
    unreleased: Vec<u32>,
}

fn release_modifier_keys(
    held: Vec<u32>,
    mut release: impl FnMut(u32) -> Result<(), InjectorError>,
) -> ModifierCleanup {
    let mut cleanup = ModifierCleanup::default();
    for key in held.into_iter().rev() {
        if let Err(error) = release(key) {
            // A failed write may still have reached the kernel. Always retry
            // the key-up, while retaining whether the retry also failed.
            if cleanup.first_error.is_none() {
                cleanup.first_error = Some(error);
            }
            if release(key).is_err() {
                cleanup.unreleased.push(key);
            }
        }
    }
    cleanup
}

/// Keep the output failure as the primary cause while retaining cleanup
/// failure details. A failed modifier release must never hide that the key
/// being inserted failed first.
fn combine_modifier_cleanup(
    output: Result<(), InjectorError>,
    cleanup: ModifierCleanup,
) -> Result<(), InjectorError> {
    match (output, cleanup.first_error) {
        (Err(mut output), Some(cleanup_error)) => {
            output.message.push_str(&format!(
                "; modifier cleanup also failed: {}",
                cleanup_error.message
            ));
            if !cleanup.unreleased.is_empty() {
                output.retryable = true;
                output.message.push_str(&format!(
                    "; modifier key release failed twice for keycodes {:?}; the uinput device must be recreated before more output",
                    cleanup.unreleased
                ));
            }
            Err(output)
        }
        (Err(output), None) => Err(output),
        (Ok(()), Some(mut cleanup_error)) => {
            if !cleanup.unreleased.is_empty() {
                cleanup_error.retryable = true;
                cleanup_error.message.push_str(&format!(
                    "; modifier key release failed twice for keycodes {:?}; the uinput device must be recreated before more output",
                    cleanup.unreleased
                ));
            } else {
                cleanup_error
                    .message
                    .push_str("; modifier release was retried successfully");
            }
            Err(cleanup_error)
        }
        (Ok(()), None) => Ok(()),
    }
}

impl TextInjector for UinputInjector {
    fn name(&self) -> &'static str {
        NAME
    }
    fn capabilities(&self) -> InjectorCapabilities {
        InjectorCapabilities {
            insertion_mode: "layout-aware-uinput-key-events",
            max_text_chars: MAX_TEXT_CHARS,
            expected_throughput_chars_per_sec: Some(800),
            layout_checked_text: true,
            ..Default::default()
        }
    }
    fn uses_paced_synthetic_output(&self) -> bool {
        true
    }
    fn replace_error_may_have_applied(&self) -> bool {
        true
    }
    fn preflight_text(&mut self, text: &str) -> Result<(), InjectorError> {
        self.preflight_route(text).map_err(InjectorError::from)
    }
    fn preflight_route(&mut self, text: &str) -> Result<(), PreflightFailure> {
        // An unavailable layout is no property of the text: another route
        // would not make output safe, so it is refused, not rerouted.
        self.ensure_layout()
            .map_err(|error| PreflightFailure::new(PreflightRefusal::Refuse, error))?;
        self.ensure_physical_modifiers_clear()?;
        let solvable =
            |message| PreflightFailure::new(PreflightRefusal::RouteSolvable, error(message));
        if text.chars().count() > MAX_TEXT_CHARS {
            return Err(solvable("text exceeds the uinput output limit"));
        }
        if text.chars().any(char::is_control) {
            return Err(solvable(REFUSAL_CONTROL_CHARACTERS));
        }
        if first_unrepresentable(text, self.active_chars()).is_some() {
            return Err(solvable(REFUSAL_LAYOUT_CHARACTER));
        }
        Ok(())
    }
    fn set_output_checkpoint(&mut self, checkpoint: OutputCheckpoint) {
        self.checkpoint = Some(checkpoint);
    }
    fn reset_output_progress(&mut self) {
        self.progress = 0;
    }
    fn output_progress(&self) -> wayexpand_core::OutputProgress {
        self.checkpoint.as_ref().map_or_else(
            wayexpand_core::OutputProgress::default,
            OutputCheckpoint::progress,
        )
    }
    fn erase(&mut self, trigger: &str) -> Result<(), InjectorError> {
        let count = unicode_segmentation::UnicodeSegmentation::graphemes(trigger, true).count();
        for _ in 0..count {
            if let Some(checkpoint) = &self.checkpoint {
                checkpoint
                    .check()
                    .map_err(|message| error(format!("output interrupted: {message}")))?;
            }
            self.tap_key(BACKSPACE)?;
            self.progress += 1;
            if let Some(c) = &self.checkpoint {
                c.record_erasure(1);
            }
        }
        Ok(())
    }
    fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
        self.type_text(text)
    }
    fn replace(&mut self, trigger: &str, text: &str) -> Result<(), InjectorError> {
        // Re-read the layout and Caps Lock and check every character
        // immediately before the first destructive keystroke: the state may
        // have changed since the transaction's preflight.
        self.preflight_route(text).map_err(InjectorError::from)?;
        let plan = self.plan_for_state_read(text)?;
        self.erase(trigger)?;
        // The plan's layout and Caps Lock are checked again before the
        // first keystroke, so a change during the erase stops output here.
        self.type_plan(&plan, true)
    }
    fn move_cursor_left(&mut self, count: usize) -> Result<(), InjectorError> {
        let checkpoint = self.checkpoint.clone();
        move_cursor_checked(count, checkpoint.as_ref(), || self.tap_key(LEFT))
    }
    /// A shortcut such as the paste chord. Like libei, `keycode` is a
    /// physical evdev code. Physical modifiers must be clear first, or the
    /// user's held key would combine with the chord.
    fn inject_key_with_modifiers(
        &mut self,
        keycode: u32,
        modifiers: wayexpand_core::Modifiers,
    ) -> Result<(), InjectorError> {
        self.ensure_physical_modifiers_clear()?;
        if let Some(checkpoint) = &self.checkpoint {
            checkpoint
                .check()
                .map_err(|message| error(format!("output interrupted: {message}")))?;
        }
        let chord = shortcut_modifier_keys(modifiers);
        let mut held = Vec::new();
        let mut press_error = None;
        for code in chord {
            held.push(code);
            if let Err(error) = self.key(code, 1) {
                press_error = Some(error);
                break;
            }
        }
        let result = match press_error {
            Some(error) => Err(error),
            None => self.tap_key(keycode),
        };
        let cleanup = release_modifier_keys(held, |code| self.key(code, 0));
        combine_modifier_cleanup(result, cleanup)
    }
}

/// Physical left-hand modifier keys for a shortcut, in press order.
fn shortcut_modifier_keys(modifiers: wayexpand_core::Modifiers) -> Vec<u32> {
    [
        (modifiers.ctrl, KeyCode::KEY_LEFTCTRL),
        (modifiers.shift, KeyCode::KEY_LEFTSHIFT),
        (modifiers.alt, KeyCode::KEY_LEFTALT),
        (modifiers.super_key, KeyCode::KEY_LEFTMETA),
    ]
    .into_iter()
    .filter(|(active, _)| *active)
    .map(|(_, key)| key.0 as u32)
    .collect()
}

/// Where a dead-key sequence is typed: strokes, and the checks that must
/// still pass before the second one.
trait StrokeTarget {
    fn tap(&mut self, stroke: Stroke, inserts: bool) -> Result<(), InjectorError>;
    fn still_safe(&mut self) -> Result<(), String>;
}

/// A plan being typed by the uinput injector.
struct PlanTarget<'a> {
    injector: &'a mut UinputInjector,
    generation: Option<u64>,
}

impl StrokeTarget for PlanTarget<'_> {
    fn tap(&mut self, stroke: Stroke, inserts: bool) -> Result<(), InjectorError> {
        self.injector.tap(stroke, inserts)
    }

    fn still_safe(&mut self) -> Result<(), String> {
        let current = self
            .injector
            .layout
            .snapshot()
            .map(|snapshot| snapshot.generation);
        if current != self.generation {
            return Err("the keyboard layout changed".to_owned());
        }
        match &self.injector.checkpoint {
            Some(checkpoint) => checkpoint.check(),
            None => Ok(()),
        }
    }
}

/// Type a dead key and the key it composes with. The second key is sent
/// only if the target's checks pass after the first, so it cannot reach
/// another application or layout. A stop or failure after the first is
/// reported as possibly leaving the dead key pending in the application:
/// raw key output cannot take it back, and the receiving application's
/// own Compose rules decide what it does with it.
fn type_dead_key(
    target: &mut impl StrokeTarget,
    dead: Stroke,
    then: Stroke,
) -> Result<(), InjectorError> {
    target.tap(dead, false)?;
    let pending = |reason: String| {
        error(format!(
            "output stopped after a dead key ({reason}); the dead key may still be pending in the application"
        ))
    };
    target.still_safe().map_err(pending)?;
    target
        .tap(then, true)
        .map_err(|failure| pending(failure.message))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RecordingTarget {
        taps: Vec<(u32, bool)>,
        fail_tap: Option<usize>,
        safe: Result<(), String>,
    }

    impl StrokeTarget for RecordingTarget {
        fn tap(&mut self, stroke: Stroke, inserts: bool) -> Result<(), InjectorError> {
            if self.fail_tap == Some(self.taps.len()) {
                return Err(error("uinput key delivery failed: test".to_owned()));
            }
            self.taps.push((stroke.key, inserts));
            Ok(())
        }

        fn still_safe(&mut self) -> Result<(), String> {
            self.safe.clone()
        }
    }

    #[test]
    fn a_dead_key_sequence_rechecks_before_its_second_key_and_reports_a_pending_dead_key() {
        let dead = Stroke {
            key: 13,
            modifiers: 0,
        };
        let then = Stroke {
            key: 18,
            modifiers: 0,
        };
        let target = |fail_tap, safe| RecordingTarget {
            taps: Vec::new(),
            fail_tap,
            safe,
        };
        // Both keys when everything holds; only the second inserts.
        let mut ok = target(None, Ok(()));
        type_dead_key(&mut ok, dead, then).unwrap();
        assert_eq!(ok.taps, [(13, false), (18, true)]);

        // Focus or layout changed after the dead key: the second key is
        // not sent, and the error says the dead key may be pending.
        for reason in ["focus changed", "the keyboard layout changed"] {
            let mut moved = target(None, Err(reason.to_owned()));
            let failure = type_dead_key(&mut moved, dead, then).unwrap_err();
            assert_eq!(moved.taps, [(13, false)]);
            assert!(failure.message.contains(reason), "{}", failure.message);
            assert!(failure.message.contains("may still be pending"));
        }

        // The second key fails: reported the same way.
        let mut broken = target(Some(1), Ok(()));
        let failure = type_dead_key(&mut broken, dead, then).unwrap_err();
        assert_eq!(broken.taps, [(13, false)]);
        assert!(failure.message.contains("may still be pending"));

        // The dead key itself fails: nothing is pending, plain failure.
        let mut first = target(Some(0), Ok(()));
        let failure = type_dead_key(&mut first, dead, then).unwrap_err();
        assert!(first.taps.is_empty());
        assert!(!failure.message.contains("pending"));
    }

    fn layout_map(
        layout: &str,
        variant: &str,
        compose: Option<&dyn Fn(u32, u32) -> Option<String>>,
    ) -> HashMap<char, Typed> {
        let keymap = Keymap::new_from_names(
            Context::new(0).unwrap(),
            Some(RuleNames {
                rules: Some("evdev".into()),
                model: Some("pc105".into()),
                layout: Some(layout.into()),
                variant: Some(variant.into()),
                options: None,
            }),
            0,
        )
        .unwrap();
        let (shift, level3, modifiers) = discover_modifier_keys(&keymap, 0).unwrap();
        typing_map(
            character_map(&keymap, 0, shift, level3, &modifiers, 0),
            &dead_key_strokes(&keymap, 0, shift, level3, &modifiers, 0),
            compose,
        )
    }

    fn en_us_compose() -> Option<impl Fn(u32, u32) -> Option<String>> {
        let compose = compose_for_locale(std::ffi::OsStr::new("en_US.UTF-8"));
        if compose.is_none() {
            eprintln!("skipping: the en_US.UTF-8 Compose table is not installed");
        }
        compose
    }

    fn is_dead(map: &HashMap<char, Typed>, ch: char) -> bool {
        matches!(map.get(&ch), Some(Typed::DeadKey(..)))
    }

    #[test]
    fn european_layouts_type_dead_key_characters_through_the_compose_table() {
        let Some(compose) = en_us_compose() else {
            return;
        };
        let compose: &dyn Fn(u32, u32) -> Option<String> = &compose;
        let german = layout_map("de", "", Some(compose));
        // Direct on German, and still typed directly.
        for ch in ['ä', 'ß', '€', 'Ü'] {
            assert!(matches!(german.get(&ch), Some(Typed::Key(_))), "{ch}");
        }
        // Only through a dead key.
        for ch in ['^', '´', '`', 'ê', 'é', 'è', 'Ê', 'á', 'ô'] {
            assert!(is_dead(&german, ch), "German {ch}");
        }
        // Circumflex then Space gives the accent itself.
        let Some(Typed::DeadKey(dead, then)) = german.get(&'^') else {
            unreachable!()
        };
        assert_eq!(german.get(&' '), Some(&Typed::Key(*then)));
        assert_ne!(dead, then);

        let french = layout_map("fr", "", Some(compose));
        for ch in ['é', 'è', 'à', 'ç'] {
            assert!(
                matches!(french.get(&ch), Some(Typed::Key(_))),
                "French {ch}"
            );
        }
        for ch in ['ê', 'â', 'î', 'ë'] {
            assert!(is_dead(&french, ch), "French {ch}");
        }

        let international = layout_map("us", "intl", Some(compose));
        for ch in ['ñ', 'ö', 'ã'] {
            assert!(international.contains_key(&ch), "US international {ch}");
        }
        let portuguese = layout_map("pt", "", Some(compose));
        for ch in ['ã', 'õ', 'ç', 'â'] {
            assert!(portuguese.contains_key(&ch), "Portuguese {ch}");
        }
        let spanish = layout_map("es", "", Some(compose));
        for ch in ['ñ', 'á', 'ü'] {
            assert!(spanish.contains_key(&ch), "Spanish {ch}");
        }
    }

    #[test]
    fn without_a_compose_table_dead_key_characters_stay_refused() {
        let german = layout_map("de", "", None);
        assert!(german.contains_key(&'ä'));
        for ch in ['^', 'ê', '´'] {
            assert!(!german.contains_key(&ch), "{ch}");
        }
    }

    #[test]
    fn only_a_table_result_that_is_what_the_dead_key_means_is_used() {
        let space = Stroke {
            key: 57,
            modifiers: 0,
        };
        let e = Stroke {
            key: 18,
            modifiers: 0,
        };
        let circumflex = Stroke {
            key: 41,
            modifiers: 0,
        };
        let acute = Stroke {
            key: 13,
            modifiers: 0,
        };
        let direct = HashMap::from([(' ', space), ('e', e)]);
        let dead = [(0xfe52, circumflex), (0xfe51, acute)];
        let e_sym = xkbcommon::xkb::Keysym::from_char('e').raw();
        // A table like en_US: acute then Space is an apostrophe, so the
        // acute accent needs acute twice; circumflex then e is ê.
        let table = |first: u32, second: u32| match (first, second) {
            (0xfe52, SPACE_KEYSYM) => Some("^".to_owned()),
            (0xfe51, SPACE_KEYSYM) => Some("'".to_owned()),
            (0xfe51, 0xfe51) => Some("\u{b4}".to_owned()),
            (0xfe52, sym) if sym == e_sym => Some("ê".to_owned()),
            (0xfe51, sym) if sym == e_sym => Some("x".to_owned()),
            _ => None,
        };
        let sequences = dead_key_sequences(&direct, &dead, &table);
        assert_eq!(sequences.get(&'^'), Some(&(circumflex, space)));
        assert_eq!(sequences.get(&'\u{b4}'), Some(&(acute, acute)));
        assert_eq!(sequences.get(&'ê'), Some(&(circumflex, e)));
        // The table says acute then e is "x", not é: neither is typed.
        assert!(!sequences.contains_key(&'é'));
        assert!(!sequences.contains_key(&'x'));
        // The apostrophe is not what the dead key means.
        assert!(!sequences.contains_key(&'\''));
    }

    #[test]
    fn preflight_and_typing_judge_text_by_the_map_for_the_current_lock_state() {
        let stroke = Stroke {
            key: 30,
            modifiers: 0,
        };
        let normal = HashMap::from([('a', stroke), ('x', stroke)]);
        let caps = HashMap::from([('A', stroke)]);
        // Caps Lock off: the normal map decides.
        let map = active_character_map(false, &normal, &caps);
        assert_eq!(first_unrepresentable("ax", map), None);
        assert_eq!(first_unrepresentable("A", map), Some('A'));
        // Caps Lock on: a character only the normal map has is refused
        // before anything is erased, and one only the Caps Lock map has is
        // admitted.
        let map = active_character_map(true, &normal, &caps);
        assert_eq!(first_unrepresentable("ax", map), Some('a'));
        assert_eq!(first_unrepresentable("A", map), None);
    }

    #[test]
    fn caps_lock_is_rechecked_before_the_first_keystroke_and_periodically() {
        assert!(caps_lock_recheck_due(0));
        assert!(!caps_lock_recheck_due(1));
        assert!(caps_lock_recheck_due(CAPS_LOCK_RECHECK_EVERY));
        let checks = (0..100).filter(|&i| caps_lock_recheck_due(i)).count();
        assert_eq!(checks, 100usize.div_ceil(CAPS_LOCK_RECHECK_EVERY));
    }

    #[test]
    fn paste_chords_press_physical_modifiers_in_order() {
        let terminal = wayexpand_core::Modifiers {
            ctrl: true,
            shift: true,
            alt: false,
            super_key: false,
        };
        assert_eq!(
            shortcut_modifier_keys(terminal),
            [
                KeyCode::KEY_LEFTCTRL.0 as u32,
                KeyCode::KEY_LEFTSHIFT.0 as u32
            ]
        );
        assert!(shortcut_modifier_keys(wayexpand_core::Modifiers::default()).is_empty());
    }

    #[test]
    fn text_mapping_never_uses_numlock_sensitive_keypad_keys() {
        for key in [55, 71, 82, 83, 96, 98, 117, 121] {
            assert!(is_numeric_keypad_key(key), "keycode {key}");
        }
        for key in [2, 9, 30, 57] {
            assert!(!is_numeric_keypad_key(key), "ordinary keycode {key}");
        }
    }

    #[test]
    fn key_tap_retries_release_after_press_error() {
        let mut events = Vec::new();
        let mut failed_press = false;
        let result = checked_key_tap(30, |key, value| {
            events.push((key, value));
            if value == 1 && !failed_press {
                failed_press = true;
                Err(error("injected press failure"))
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        assert_eq!(events, [(30, 1), (30, 0)]);
    }

    #[test]
    fn key_tap_retries_release_after_release_error() {
        let mut events = Vec::new();
        let mut failed_release = false;
        let result = checked_key_tap(30, |key, value| {
            events.push((key, value));
            if value == 0 && !failed_release {
                failed_release = true;
                Err(error("injected release failure"))
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        assert_eq!(events, [(30, 1), (30, 0), (30, 0)]);
    }

    #[test]
    fn modifier_cleanup_does_not_mask_the_original_output_failure() {
        let result = combine_modifier_cleanup(
            Err(error("injected key insertion failure")),
            ModifierCleanup {
                first_error: Some(error("injected modifier release failure")),
                unreleased: vec![42],
            },
        );
        let failure = result.expect_err("both output and cleanup failed");
        assert!(failure.message.contains("injected key insertion failure"));
        assert!(failure
            .message
            .contains("modifier cleanup also failed: injected modifier release failure"));
        assert!(failure.retryable);
        assert!(failure.message.contains("must be recreated"));
    }

    #[test]
    fn modifier_cleanup_retries_each_release_after_an_earlier_failure() {
        let mut events = Vec::new();
        let mut failed_shift_release = false;
        let cleanup_error = release_modifier_keys(vec![42, 100], |key| {
            events.push(key);
            if key == 100 && !failed_shift_release {
                failed_shift_release = true;
                Err(error("injected prior modifier cleanup failure"))
            } else {
                Ok(())
            }
        });

        assert!(cleanup_error.first_error.is_some());
        assert!(cleanup_error.unreleased.is_empty());
        assert_eq!(events, [100, 100, 42]);
    }

    #[test]
    fn modifier_cleanup_records_every_key_that_fails_both_release_attempts() {
        let mut events = Vec::new();
        let cleanup = release_modifier_keys(vec![42, 100], |key| {
            events.push(key);
            Err(error("injected persistent release failure"))
        });

        assert!(cleanup.first_error.is_some());
        assert_eq!(cleanup.unreleased, [100, 42]);
        assert_eq!(events, [100, 100, 42, 42]);
    }

    #[test]
    fn modifier_state_detection_includes_layout_specific_keys_and_locks() {
        let mut keys = AttributeSet::<KeyCode>::new();
        keys.insert(KeyCode::KEY_CAPSLOCK);
        let mut modifiers = COMMON_MODIFIER_KEYS.iter().copied().collect::<HashSet<_>>();
        modifiers.insert(KeyCode::KEY_CAPSLOCK.0 as u32);
        assert!(held_modifier(&keys, &modifiers));

        let mut leds = AttributeSet::<LedCode>::new();
        leds.insert(LedCode::LED_CAPSL);
        assert!(active_text_lock(&leds));
        assert!(!active_text_lock(&AttributeSet::<LedCode>::new()));
    }

    #[test]
    fn level_three_key_is_discovered_from_the_active_keymap() {
        let keymap = Keymap::new_from_names(
            Context::new(0).unwrap(),
            Some(RuleNames {
                rules: None,
                model: None,
                layout: Some("us".into()),
                variant: None,
                options: Some("lv3:caps_switch".into()),
            }),
            0,
        )
        .expect("test keymap should compile");
        let (_, level3_key, modifiers) = discover_modifier_keys(&keymap, 0).unwrap();
        assert_eq!(level3_key, Some(KeyCode::KEY_CAPSLOCK.0 as u32));
        assert!(modifiers.contains(&(KeyCode::KEY_CAPSLOCK.0 as u32)));
    }

    #[test]
    fn mixed_keyboards_do_not_block_output_when_the_seat_state_is_authoritative() {
        use CapsLockObservation::*;
        // Laptop keyboard with an LED next to a macro pad without one that can
        // still send Caps Lock: KWin/Mutter mirror one seat-wide state.
        let mixed = [Led(false), UnobservableLockCapable];
        assert_eq!(effective_caps_lock(&mixed, true, true), Ok(false));
        assert_eq!(
            effective_caps_lock(&[Led(true), UnobservableLockCapable], true, true),
            Ok(true)
        );
        // wlroots may give that device its own lock state: still refuse.
        assert!(effective_caps_lock(&mixed, true, false).is_err());
        // A keyboard-like device that cannot send a lock key is irrelevant
        // everywhere.
        assert_eq!(
            effective_caps_lock(&[Led(false), Irrelevant], true, false),
            Ok(false)
        );
    }

    #[test]
    fn caps_lock_refuses_when_genuinely_ambiguous() {
        use CapsLockObservation::*;
        assert!(effective_caps_lock(&[UnobservableLockCapable], true, true).is_err());
        assert!(effective_caps_lock(&[Irrelevant], true, true).is_err());
        assert!(effective_caps_lock(&[Led(true), Led(false)], true, true).is_err());
        // No key in the layout can toggle Caps Lock (caps:escape).
        assert_eq!(effective_caps_lock(&[Irrelevant], false, false), Ok(false));
        assert_eq!(effective_caps_lock(&[Led(true)], false, false), Ok(true));
    }

    #[test]
    fn modifier_only_and_lock_devices_are_checked() {
        let modifiers: HashSet<u32> = [u32::from(KeyCode::KEY_LEFTSHIFT.0)].into();
        let locks: HashSet<u32> = [u32::from(KeyCode::KEY_CAPSLOCK.0)].into();
        let keys = |codes: &[KeyCode]| codes.iter().copied().collect::<evdev::AttributeSet<_>>();
        assert_eq!(
            device_role(
                &keys(&[KeyCode::KEY_A, KeyCode::KEY_SPACE]),
                false,
                &modifiers,
                &locks
            ),
            DeviceRole::Keyboard
        );
        // A Shift pedal or a Caps Lock macro key is no keyboard, but it can
        // still corrupt output.
        assert_eq!(
            device_role(&keys(&[KeyCode::KEY_LEFTSHIFT]), false, &modifiers, &locks),
            DeviceRole::ModifierOrLock
        );
        assert_eq!(
            device_role(&keys(&[KeyCode::KEY_CAPSLOCK]), false, &modifiers, &locks),
            DeviceRole::ModifierOrLock
        );
        assert_eq!(
            device_role(&keys(&[KeyCode::KEY_VOLUMEUP]), true, &modifiers, &locks),
            DeviceRole::ModifierOrLock,
            "a Caps Lock indicator is an observation even without a lock key"
        );
        assert_eq!(
            device_role(
                &keys(&[KeyCode::KEY_VOLUMEUP, KeyCode::KEY_POWER]),
                false,
                &modifiers,
                &locks
            ),
            DeviceRole::Irrelevant
        );
    }

    #[test]
    fn lock_keys_follow_the_active_keymap() {
        let keymap = |options: Option<&str>| {
            Keymap::new_from_names(
                Context::new(0).unwrap(),
                Some(RuleNames {
                    rules: None,
                    model: None,
                    layout: Some("us".into()),
                    variant: None,
                    options: options.map(Into::into),
                }),
                0,
            )
            .expect("test keymap should compile")
        };
        let caps = KeyCode::KEY_CAPSLOCK.0 as u32;
        assert!(discover_lock_keys(&keymap(None), 0).contains(&caps));
        assert!(!discover_lock_keys(&keymap(Some("caps:escape")), 0).contains(&caps));
        let both = discover_lock_keys(&keymap(Some("shift:both_capslock")), 0);
        assert!(both.contains(&(KeyCode::KEY_LEFTSHIFT.0 as u32)));
        assert!(seat_global_lock_state(
            wayexpand_backend_selection::Compositor::KdePlasma
        ));
        assert!(!seat_global_lock_state(
            wayexpand_backend_selection::Compositor::Sway
        ));
    }

    #[test]
    fn caps_lock_uses_a_compensating_layout_map_instead_of_refusing_output() {
        let keymap = Keymap::new_from_names(
            Context::new(0).unwrap(),
            Some(RuleNames {
                rules: None,
                model: None,
                layout: Some("us".into()),
                variant: None,
                options: None,
            }),
            0,
        )
        .expect("test keymap should compile");
        let (shift, level3, modifiers) = discover_modifier_keys(&keymap, 0).unwrap();
        let normal = character_map(&keymap, 0, shift, level3, &modifiers, 0);
        let caps_mask = 1u32 << keymap.mod_get_index("Lock").unwrap();
        let caps = character_map(&keymap, 0, shift, level3, &modifiers, caps_mask);
        assert_eq!(normal[&'a'].modifiers & 1, 0);
        assert_eq!(normal[&'A'].modifiers & 1, 1);
        assert_eq!(caps[&'a'].modifiers & 1, 1);
        assert_eq!(caps[&'A'].modifiers & 1, 0);
        assert_eq!(caps[&';'].key, normal[&';'].key);
        assert_eq!(caps[&';'].modifiers, normal[&';'].modifiers);
    }

    #[test]
    fn cursor_steps_check_cancellation_before_each_key() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let checks = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&checks);
        let checkpoint = OutputCheckpoint::new(move || {
            if observed.fetch_add(1, Ordering::Relaxed) == 1 {
                Err("cancelled".into())
            } else {
                Ok(())
            }
        });
        let mut taps = 0;
        let result = move_cursor_checked(3, Some(&checkpoint), || {
            taps += 1;
            Ok(())
        });
        assert!(result
            .unwrap_err()
            .message
            .contains("cursor movement interrupted"));
        assert_eq!(taps, 1);
        assert_eq!(checks.load(Ordering::Relaxed), 2);
    }
}
