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

struct State;

pub struct ParentKeyboard {
    queue: EventQueue<State>,
    keyboard: ZwpVirtualKeyboardV1,
    /// Character to evdev key code and whether it needs Shift.
    keys: HashMap<char, (u32, bool)>,
}

fn us_keymap() -> Result<xkb::Keymap> {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    xkb::Keymap::new_from_names(
        &context,
        "",
        "pc105",
        "us",
        "",
        None,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .context("compiling the US keymap")
}

/// The unshifted or shifted key for each ASCII character of `keymap`.
fn ascii_keys(keymap: &xkb::Keymap) -> HashMap<char, (u32, bool)> {
    let mut keys = HashMap::new();
    for shifted in [false, true] {
        for code in keymap.min_keycode().raw()..=keymap.max_keycode().raw() {
            let level = u32::from(shifted);
            for sym in keymap.key_get_syms_by_level(code.into(), 0, level) {
                let Some(character) = char::from_u32(xkb::keysym_to_utf32(*sym)) else {
                    continue;
                };
                // The keypad repeats digits and operators; the main block
                // has the lower codes and comes first.
                if (' '..='~').contains(&character) && code >= XKB_OFFSET {
                    keys.entry(character)
                        .or_insert((code - XKB_OFFSET, shifted));
                }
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

        let keymap = us_keymap()?;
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
        let keys = ascii_keys(&keymap);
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

    fn press(&mut self, code: u32, modifiers: Modifiers) -> Result<(), InjectorError> {
        use wl_keyboard::KeyState::{Pressed, Released};
        // A nested compositor tracks modifiers from the keys themselves.
        let held: Vec<u32> = [
            (modifiers.shift, LEFT_SHIFT),
            (modifiers.ctrl, 29),
            (modifiers.alt, 56),
            (modifiers.super_key, 125),
        ]
        .into_iter()
        .filter_map(|(held, code)| held.then_some(code))
        .collect();
        for modifier in &held {
            self.event(*modifier, Pressed)?;
        }
        self.keyboard.modifiers(modifier_mask(modifiers), 0, 0, 0);
        self.event(code, Pressed)?;
        self.event(code, Released)?;
        for modifier in held.iter().rev() {
            self.event(*modifier, Released)?;
        }
        self.keyboard.modifiers(0, 0, 0, 0);
        self.sync()
    }
}

/// XKB's real modifier bits, whose order every keymap shares.
fn modifier_mask(modifiers: Modifiers) -> u32 {
    u32::from(modifiers.shift)
        | u32::from(modifiers.ctrl) << 2
        | u32::from(modifiers.alt) << 3
        | u32::from(modifiers.super_key) << 6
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
            let (code, shift) = *self
                .keys
                .get(&character)
                .ok_or_else(|| refused(format!("no US key types {character:?}")))?;
            self.press(
                code,
                Modifiers {
                    shift,
                    ..Modifiers::default()
                },
            )?;
        }
        Ok(())
    }

    fn inject_key(&mut self, keycode: u32) -> Result<(), InjectorError> {
        self.press(keycode, Modifiers::default())
    }

    fn inject_key_with_modifiers(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
    ) -> Result<(), InjectorError> {
        self.press(keycode, modifiers)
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

    #[test]
    fn every_printable_ascii_character_has_a_main_block_key() {
        let keys = ascii_keys(&us_keymap().unwrap());
        for character in ' '..='~' {
            assert!(keys.contains_key(&character), "{character:?}");
        }
        assert_eq!(keys[&'s'], (31, false));
        assert_eq!(keys[&';'], (39, false));
        assert_eq!(keys[&':'], (39, true));
        assert_eq!(keys[&'1'], (2, false));
    }
}
