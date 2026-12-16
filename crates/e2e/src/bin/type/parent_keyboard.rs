//! A keyboard on the compositor that *hosts* a nested compositor under test.
//!
//! smithay releases before its virtual-keyboard rework (2026-10-07; niri
//! 26.04 is one) write a virtual keyboard's keys straight to the focused
//! client and skip the input-method grab, so a virtual keyboard inside such
//! a compositor cannot exercise capture at all. Keys sent to the host
//! compositor instead reach the nested one through its own input backend,
//! the path hardware keys take.
//!
//! Keys go to whatever window the host has focused. The host is therefore
//! named explicitly with `WX_E2E_PARENT_DISPLAY`, which only harnesses that
//! started a private host compositor set; there is no fallback to
//! `WAYLAND_DISPLAY`.

use std::collections::HashMap;
use std::io::Write as _;
use std::os::fd::AsFd as _;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context as _, Result};
use wayexpand_core::{InjectorError, KeyEventState, Modifiers, TextInjector};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_keyboard, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::{self, ZwpVirtualKeyboardManagerV1},
    zwp_virtual_keyboard_v1::{self, ZwpVirtualKeyboardV1},
};
use xkbcommon::xkb;

pub const NAME: &str = "parent-keyboard";
/// Between key events: a fast typist, but never one batched write.
const KEY_INTERVAL: Duration = Duration::from_millis(8);
/// The host announces a newly added keyboard's keymap to the nested
/// compositor, which loses a key pressed while that is in progress.
const PLUG_IN_DELAY: Duration = Duration::from_millis(250);
/// XKB keycodes are evdev codes plus this offset.
const XKB_OFFSET: u32 = 8;
const LEFT_SHIFT: u32 = 42;
const ALT_GR: u32 = 100;

/// A key and the modifiers that select one of its levels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    code: u32,
    shift: bool,
    alt_gr: bool,
}

struct State;

pub struct ParentKeyboard {
    queue: EventQueue<State>,
    keyboard: ZwpVirtualKeyboardV1,
    /// The keys that type each character, in order: one, or a dead key
    /// and its base letter.
    keys: HashMap<char, Vec<Key>>,
}

/// The keymap of one XKB `LAYOUT[:VARIANT]`.
fn layout_keymap(layout: &str) -> Result<xkb::Keymap> {
    let (layout, variant) = layout.split_once(':').unwrap_or((layout, ""));
    if layout.is_empty() || layout.contains(',') {
        bail!("WX_E2E_PARENT_LAYOUT must name one layout, the one that is active");
    }
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    xkb::Keymap::new_from_names(
        &context,
        "",
        "pc105",
        layout,
        variant,
        None,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .with_context(|| format!("compiling the {layout} keymap"))
}

/// Dead keys and the letters they compose, per the standard Compose table.
const DEAD_KEYS: &[(u32, &str, &str)] = &[
    (
        xkb::keysyms::KEY_dead_circumflex,
        "aeiouAEIOU",
        "âêîôûÂÊÎÔÛ",
    ),
    (xkb::keysyms::KEY_dead_acute, "aeiouAEIOU", "áéíóúÁÉÍÓÚ"),
    (xkb::keysyms::KEY_dead_grave, "aeiouAEIOU", "àèìòùÀÈÌÒÙ"),
    (xkb::keysyms::KEY_dead_diaeresis, "aeiouAEIOU", "äëïöüÄËÏÖÜ"),
    (xkb::keysyms::KEY_dead_tilde, "anoANO", "ãñõÃÑÕ"),
];

/// How to type every character `keymap` reaches through Shift, AltGr or a
/// dead key. A direct key wins over a dead-key sequence.
fn character_keys(keymap: &xkb::Keymap) -> HashMap<char, Vec<Key>> {
    let mut keys = HashMap::new();
    let mut dead = HashMap::new();
    for level in 0..4 {
        for xkb_code in keymap.min_keycode().raw()..=keymap.max_keycode().raw() {
            // The keypad repeats digits and operators; the main block has
            // the lower codes and comes first.
            let Some(code) = xkb_code.checked_sub(XKB_OFFSET) else {
                continue;
            };
            let key = Key {
                code,
                shift: level % 2 == 1,
                alt_gr: level >= 2,
            };
            for sym in keymap.key_get_syms_by_level(xkb_code.into(), 0, level) {
                dead.entry(sym.raw()).or_insert(key);
                if let Some(character) =
                    char::from_u32(xkb::keysym_to_utf32(*sym)).filter(|c| !c.is_control())
                {
                    keys.entry(character).or_insert_with(|| vec![key]);
                }
            }
        }
    }
    for (sym, bases, composed) in DEAD_KEYS {
        let Some(dead_key) = dead.get(sym) else {
            continue;
        };
        for (base, composed) in bases.chars().zip(composed.chars()) {
            if let Some([base_key]) = keys.get(&base).map(Vec::as_slice) {
                let sequence = vec![*dead_key, *base_key];
                keys.entry(composed).or_insert(sequence);
            }
        }
    }
    keys
}

impl ParentKeyboard {
    pub fn connect() -> Result<Self> {
        let socket = std::env::var_os("WX_E2E_PARENT_DISPLAY")
            .context("WX_E2E_PARENT_DISPLAY must name the private host compositor's socket")?;
        if !Path::new(&socket).is_absolute() {
            bail!("WX_E2E_PARENT_DISPLAY must be an absolute socket path");
        }
        let stream = UnixStream::connect(&socket).context("connecting to the host compositor")?;
        let connection = Connection::from_socket(stream)?;
        let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
        let handle = queue.handle();
        let seat: wl_seat::WlSeat = globals.bind(&handle, 1..=1, ())?;
        let manager: ZwpVirtualKeyboardManagerV1 = globals
            .bind(&handle, 1..=1, ())
            .context("the host compositor has no virtual-keyboard protocol")?;
        let keyboard = manager.create_virtual_keyboard(&seat, &handle, ());

        let layout = std::env::var("WX_E2E_PARENT_LAYOUT").unwrap_or_else(|_| "us".into());
        let keymap = layout_keymap(&layout)?;
        let mut text = keymap
            .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
            .into_bytes();
        text.push(0);
        let mut file = std::fs::File::from(rustix::fs::memfd_create(
            "wx-e2e-keymap",
            rustix::fs::MemfdFlags::CLOEXEC,
        )?);
        file.write_all(&text)?;
        keyboard.keymap(
            wl_keyboard::KeymapFormat::XkbV1.into(),
            file.as_fd(),
            text.len() as u32,
        );
        queue.roundtrip(&mut State)?;
        std::thread::sleep(PLUG_IN_DELAY);
        let keys = character_keys(&keymap);
        Ok(Self {
            queue,
            keyboard,
            keys,
        })
    }

    fn sync(&mut self) -> Result<(), InjectorError> {
        self.queue
            .roundtrip(&mut State)
            .map(drop)
            .map_err(|error| refused(error.to_string()))?;
        std::thread::sleep(KEY_INTERVAL);
        Ok(())
    }

    fn event(&mut self, code: u32, state: wl_keyboard::KeyState) -> Result<(), InjectorError> {
        self.keyboard.key(0, code, state.into());
        self.sync()
    }

    /// Press and release `code` while holding the `held` modifier keys. A
    /// nested compositor tracks modifiers from those keys; `mask` keeps the
    /// host's view consistent.
    fn press(&mut self, code: u32, held: &[u32], mask: u32) -> Result<(), InjectorError> {
        use wl_keyboard::KeyState::{Pressed, Released};
        for modifier in held {
            self.event(*modifier, Pressed)?;
        }
        self.keyboard.modifiers(mask, 0, 0, 0);
        self.event(code, Pressed)?;
        self.event(code, Released)?;
        for modifier in held.iter().rev() {
            self.event(*modifier, Released)?;
        }
        self.keyboard.modifiers(0, 0, 0, 0);
        self.sync()
    }
}

fn refused(message: String) -> InjectorError {
    InjectorError {
        backend: NAME,
        message,
        retryable: false,
    }
}

impl TextInjector for ParentKeyboard {
    fn name(&self) -> &'static str {
        NAME
    }

    fn erase(&mut self, _trigger: &str) -> Result<(), InjectorError> {
        Err(refused("the parent keyboard only types".into()))
    }

    fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
        for character in text.chars() {
            let sequence = self
                .keys
                .get(&character)
                .cloned()
                .ok_or_else(|| refused(format!("no key of this layout types {character:?}")))?;
            for key in sequence {
                // XKB's real modifier bits: Shift, and Mod5 for AltGr.
                let (held, mask): (&[u32], u32) = match (key.shift, key.alt_gr) {
                    (false, false) => (&[], 0),
                    (true, false) => (&[LEFT_SHIFT], 1),
                    (false, true) => (&[ALT_GR], 1 << 7),
                    (true, true) => (&[LEFT_SHIFT, ALT_GR], 1 | 1 << 7),
                };
                self.press(key.code, held, mask)?;
            }
        }
        Ok(())
    }

    fn inject_key(&mut self, keycode: u32) -> Result<(), InjectorError> {
        self.press(keycode, &[], 0)
    }

    fn inject_key_with_modifiers(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
    ) -> Result<(), InjectorError> {
        let mut held = Vec::new();
        let mut mask = 0;
        for (wanted, code, bit) in [
            (modifiers.shift, LEFT_SHIFT, 0),
            (modifiers.ctrl, 29, 2),
            (modifiers.alt, 56, 3),
            (modifiers.super_key, 125, 6),
        ] {
            if wanted {
                held.push(code);
                mask |= 1 << bit;
            }
        }
        self.press(keycode, &held, mask)
    }

    fn inject_key_event(
        &mut self,
        keycode: u32,
        _modifiers: Modifiers,
        state: KeyEventState,
    ) -> Result<(), InjectorError> {
        let state = match state {
            KeyEventState::Released => wl_keyboard::KeyState::Released,
            // The compositors repeat a held key themselves.
            _ => wl_keyboard::KeyState::Pressed,
        };
        self.event(keycode, state)
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

macro_rules! ignore_events {
    ($($proxy:ty => $event:ty),* $(,)?) => {$(
        impl Dispatch<$proxy, ()> for State {
            fn event(
                _: &mut Self,
                _: &$proxy,
                _: $event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    )*};
}
ignore_events!(
    wl_seat::WlSeat => wl_seat::Event,
    ZwpVirtualKeyboardManagerV1 => zwp_virtual_keyboard_manager_v1::Event,
    ZwpVirtualKeyboardV1 => zwp_virtual_keyboard_v1::Event,
);

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(layout: &str) -> HashMap<char, Vec<Key>> {
        character_keys(&layout_keymap(layout).unwrap())
    }

    fn key(code: u32, shift: bool, alt_gr: bool) -> Key {
        Key {
            code,
            shift,
            alt_gr,
        }
    }

    #[test]
    fn every_printable_ascii_character_has_a_us_main_block_key() {
        let keys = keys("us");
        for character in ' '..='~' {
            assert!(keys.contains_key(&character), "{character:?}");
        }
        assert_eq!(keys[&'s'], [key(31, false, false)]);
        assert_eq!(keys[&':'], [key(39, true, false)]);
        assert_eq!(keys[&'1'], [key(2, false, false)]);
    }

    #[test]
    fn other_layouts_move_keys_and_use_alt_gr_and_dead_keys() {
        let german = keys("de");
        assert_eq!(german[&'z'], [key(21, false, false)]);
        assert_eq!(german[&'@'], [key(16, false, true)]);
        assert_eq!(german[&'ä'], [key(40, false, false)]);
        assert_eq!(german[&'ê'], [key(41, false, false), key(18, false, false)]);
        let french = keys("fr");
        assert_eq!(french[&'a'], [key(16, false, false)]);
        assert_eq!(french[&'1'], [key(2, true, false)]);
        assert!(layout_keymap("us,de").is_err());
    }
}
