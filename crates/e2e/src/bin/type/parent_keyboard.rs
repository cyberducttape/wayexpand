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
//! `WAYLAND_DISPLAY`. Where a virtual keyboard does go through the
//! input-method grab (wlroots), a layout run names the compositor under test
//! itself: the keymap of `WX_E2E_PARENT_LAYOUT` travels with the keyboard.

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

/// A key, the modifier keys held to reach one of its levels, and the XKB
/// modifier mask those produce.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Key {
    code: u32,
    held: Vec<u32>,
    mask: xkb::ModMask,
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

/// Evdev codes of every key in `keymap`.
fn key_codes(keymap: &xkb::Keymap) -> impl Iterator<Item = u32> {
    (keymap.min_keycode().raw()..=keymap.max_keycode().raw())
        .filter_map(|code| code.checked_sub(XKB_OFFSET))
}

/// The modifier keys of `keymap` and the mask each sets while held. Locks
/// and latches outlast the key, so they are left out.
fn modifier_keys(keymap: &xkb::Keymap) -> Vec<(u32, xkb::ModMask)> {
    key_codes(keymap)
        // xkeyboard-config's placeholder keys (<LVL3>, <LVL5>, <ALT>,
        // <META>, <SUPR>, <HYPR>); no keyboard has them.
        .filter(|code| !matches!(code, 84 | 195..=199))
        .filter_map(|code| {
            let mut state = xkb::State::new(keymap);
            state.update_key((code + XKB_OFFSET).into(), xkb::KeyDirection::Down);
            let mask = state.serialize_mods(xkb::STATE_MODS_DEPRESSED);
            state.update_key((code + XKB_OFFSET).into(), xkb::KeyDirection::Up);
            (mask != 0 && state.serialize_mods(xkb::STATE_MODS_EFFECTIVE) == 0)
                .then_some((code, mask))
        })
        .collect()
}

/// The fewest modifier keys that together set exactly `mask`.
fn keys_holding(modifiers: &[(u32, xkb::ModMask)], mask: xkb::ModMask) -> Option<Vec<u32>> {
    if mask == 0 {
        return Some(Vec::new());
    }
    if let Some((code, _)) = modifiers.iter().find(|(_, sets)| *sets == mask) {
        return Some(vec![*code]);
    }
    modifiers.iter().enumerate().find_map(|(index, first)| {
        modifiers[index + 1..]
            .iter()
            .find(|second| first.1 | second.1 == mask)
            .map(|second| vec![first.0, second.0])
    })
}

/// The first key sequence for each keysym `keymap` can type, fewest held
/// modifiers first. The keypad repeats digits and operators; the main block
/// has the lower codes and comes first.
fn symbol_keys(keymap: &xkb::Keymap) -> Vec<(xkb::Keysym, Key)> {
    let modifiers = modifier_keys(keymap);
    let mut symbols = Vec::new();
    for code in key_codes(keymap) {
        let xkb_code = (code + XKB_OFFSET).into();
        for level in 0..keymap.num_levels_for_key(xkb_code, 0) {
            let [symbol] = keymap.key_get_syms_by_level(xkb_code, 0, level) else {
                continue;
            };
            let mut masks = [0; 16];
            let count = keymap.key_get_mods_for_level(xkb_code, 0, level, &mut masks);
            if let Some((mask, held)) = masks[..count.min(masks.len())]
                .iter()
                .filter_map(|mask| Some((*mask, keys_holding(&modifiers, *mask)?)))
                .min_by_key(|(_, held)| held.len())
            {
                symbols.push((*symbol, Key { code, held, mask }));
            }
        }
    }
    symbols.sort_by_key(|(_, key)| key.held.len());
    symbols
}

/// The Compose table the daemon under test uses: the locale's.
fn compose_state() -> Result<xkb::compose::State> {
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .filter_map(std::env::var_os)
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| "C.UTF-8".into());
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let table =
        xkb::compose::Table::new_from_locale(&context, &locale, xkb::compose::COMPILE_NO_FLAGS)
            .map_err(|()| anyhow::anyhow!("no Compose table for locale {locale:?}"))?;
    Ok(xkb::compose::State::new(
        &table,
        xkb::compose::STATE_NO_FLAGS,
    ))
}

/// How to type every character `keymap` reaches with one key, or with a dead
/// key and one more. A direct key wins over a dead-key sequence.
fn character_keys(
    keymap: &xkb::Keymap,
    compose: &mut xkb::compose::State,
) -> HashMap<char, Vec<Key>> {
    let symbols = symbol_keys(keymap);
    let mut keys = HashMap::new();
    for (symbol, key) in &symbols {
        if let Some(character) = symbol.key_char().filter(|c| !c.is_control()) {
            keys.entry(character).or_insert_with(|| vec![key.clone()]);
        }
    }
    let dead = xkb::keysyms::KEY_dead_grave..=xkb::keysyms::KEY_dead_greek;
    for (dead_symbol, dead_key) in symbols.iter().filter(|(s, _)| dead.contains(&s.raw())) {
        for (symbol, key) in &symbols {
            compose.reset();
            compose.feed(*dead_symbol);
            compose.feed(*symbol);
            if compose.status() != xkb::compose::Status::Composed {
                continue;
            }
            let text = compose.utf8().unwrap_or_default();
            let mut characters = text.chars();
            if let (Some(character), None) = (characters.next(), characters.next()) {
                keys.entry(character)
                    .or_insert_with(|| vec![dead_key.clone(), key.clone()]);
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
        let keys = character_keys(&keymap, &mut compose_state()?);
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
                self.press(key.code, &key.held, key.mask)?;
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
        character_keys(
            &layout_keymap(layout).unwrap(),
            &mut compose_state().unwrap(),
        )
    }

    /// Each key's code and held modifier keys.
    fn typed(keys: &HashMap<char, Vec<Key>>, character: char) -> Vec<(u32, &[u32])> {
        keys[&character]
            .iter()
            .map(|key| (key.code, key.held.as_slice()))
            .collect()
    }

    #[test]
    fn every_printable_ascii_character_has_a_us_main_block_key() {
        let keys = keys("us");
        for character in ' '..='~' {
            assert!(keys.contains_key(&character), "{character:?}");
        }
        assert_eq!(typed(&keys, 's'), [(31, &[][..])]);
        assert_eq!(typed(&keys, ':'), [(39, &[LEFT_SHIFT][..])]);
        assert_eq!(typed(&keys, '1'), [(2, &[][..])]);
    }

    #[test]
    fn other_layouts_move_keys_and_use_alt_gr_and_dead_keys() {
        const ALT_GR: u32 = 100;
        let german = keys("de");
        assert_eq!(typed(&german, 'z'), [(21, &[][..])]);
        assert_eq!(typed(&german, '@'), [(16, &[ALT_GR][..])]);
        assert_eq!(typed(&german, 'ä'), [(40, &[][..])]);
        assert_eq!(typed(&german, 'ê'), [(41, &[][..]), (18, &[][..])]);
        let french = keys("fr");
        assert_eq!(typed(&french, 'a'), [(16, &[][..])]);
        assert_eq!(typed(&french, '1'), [(2, &[LEFT_SHIFT][..])]);
        // The dead key itself needs AltGr.
        let international = keys("us:altgr-intl");
        assert_eq!(typed(&international, 'ê')[0], (7, &[ALT_GR][..]));
        assert!(layout_keymap("us,de").is_err());
    }

    #[test]
    fn modifier_masks_come_from_the_keymap() {
        // Neo reaches its third level with Caps Lock's key and has no AltGr.
        let neo = keys("de:neo");
        let brace = &neo[&'{'][0];
        assert_eq!(brace.held.len(), 1);
        assert_ne!(brace.held, [LEFT_SHIFT]);
        assert_ne!(brace.mask, 0);
    }
}
