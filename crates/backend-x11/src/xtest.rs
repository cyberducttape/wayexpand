//! Text output through the XTEST extension.
//!
//! Characters on the active layout are typed with their own keys (and
//! Shift or the level-3 key), computed from the same keymap raw capture
//! uses, under the server's current Caps Lock state. Any other character is
//! typed by giving a spare keycode (one with no symbols in the server's
//! mapping) that character's keysym for a while, as xdotool does. X clients
//! read a changed mapping lazily, after the key event, so a spare is not
//! given a new character until [`SPARE_REUSE_DELAY`] after its last key
//! press; spares are cleared again when the injector is dropped.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use wayexpand_core::{InjectorCapabilities, InjectorError, OutputCheckpoint, TextInjector};
use x11rb::{
    connection::Connection as _,
    protocol::{
        xkb::{self, ConnectionExt as _},
        xproto::{self, ConnectionExt as _, ModMask, Window},
        xtest::ConnectionExt as _,
    },
    rust_connection::RustConnection,
};
use xkbcommon_rs::{xkb_state::KeyDirection, Keymap, State};

use crate::{connect, layout::compile_snapshot, X11Error, X11LayoutSnapshot};

pub const BACKEND_NAME: &str = "xtest";
const MAX_TEXT_CHARS: usize = 512;
/// How long a spare keycode keeps its character after its last use before
/// it may be given another one.
const SPARE_REUSE_DELAY: Duration = Duration::from_millis(250);
/// Wait for the server after this many keys, so output never runs far
/// ahead of what it has delivered.
const SYNC_EVERY: usize = 8;

const XK_BACKSPACE: u32 = 0xff08;
const XK_LEFT: u32 = 0xff51;
const XK_SHIFT_L: u32 = 0xffe1;
const XK_ISO_LEVEL3_SHIFT: u32 = 0xfe03;

pub type LayoutSource = Box<dyn FnMut() -> Option<X11LayoutSnapshot> + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stroke {
    keycode: u8,
    shift: bool,
    level3: bool,
}

/// Keys and characters of one layout under one Caps Lock state.
struct Layout {
    generation: u64,
    caps_lock: bool,
    chars: HashMap<char, Stroke>,
    shift: u8,
    level3: Option<u8>,
    backspace: u8,
    left: u8,
}

struct Spare {
    keycode: u8,
    ch: Option<char>,
    last_used: Option<Instant>,
}

pub struct XTestInjector {
    conn: RustConnection,
    root: Window,
    layout_source: LayoutSource,
    layout: Option<Layout>,
    spares: Vec<Spare>,
    checkpoint: Option<OutputCheckpoint>,
    progress: usize,
    unsynced: usize,
}

impl XTestInjector {
    pub fn connect(layout_source: LayoutSource) -> Result<Self, X11Error> {
        let (conn, screen) = connect(None)?;
        let root = conn.setup().roots[screen].root;
        conn.xtest_get_version(2, 2)
            .map_err(|_| X11Error::MissingExtension("XTEST"))?
            .reply()
            .map_err(|_| X11Error::MissingExtension("XTEST"))?;
        let reply = conn
            .xkb_use_extension(1, 0)
            .map_err(|_| X11Error::MissingExtension("XKEYBOARD"))?
            .reply()
            .map_err(|_| X11Error::MissingExtension("XKEYBOARD"))?;
        if !reply.supported {
            return Err(X11Error::MissingExtension("XKEYBOARD"));
        }
        let spares = spare_keycodes(&conn)?
            .into_iter()
            .map(|keycode| Spare {
                keycode,
                ch: None,
                last_used: None,
            })
            .collect();
        Ok(Self {
            conn,
            root,
            layout_source,
            layout: None,
            spares,
            checkpoint: None,
            progress: 0,
            unsynced: 0,
        })
    }

    /// Bring the character map up to date with the active layout and the
    /// server's Caps Lock state.
    fn ensure_layout(&mut self) -> Result<(), InjectorError> {
        let snapshot =
            (self.layout_source)().ok_or_else(|| error("the active keyboard layout is unknown"))?;
        let locked = self
            .conn
            .xkb_get_state(xkb::ID::USE_CORE_KBD.into())
            .map_err(protocol)?
            .reply()
            .map_err(protocol)?
            .locked_mods;
        let caps_lock = locked.contains(ModMask::LOCK);
        if self.layout.as_ref().is_some_and(|layout| {
            layout.generation == snapshot.generation && layout.caps_lock == caps_lock
        }) {
            return Ok(());
        }
        let keymap = compile_snapshot(&snapshot)
            .ok_or_else(|| error("could not compile the active keyboard layout"))?;
        let layout = build_layout(&keymap, &snapshot, caps_lock)?;
        self.layout = Some(layout);
        Ok(())
    }

    fn layout(&self) -> &Layout {
        self.layout.as_ref().expect("ensure_layout ran first")
    }

    fn check(&self) -> Result<(), InjectorError> {
        if let Some(checkpoint) = &self.checkpoint {
            checkpoint
                .check()
                .map_err(|message| error(format!("output interrupted: {message}")))?;
        }
        Ok(())
    }

    fn key(&self, keycode: u8, press: bool) -> Result<(), InjectorError> {
        let kind = if press {
            xproto::KEY_PRESS_EVENT
        } else {
            xproto::KEY_RELEASE_EVENT
        };
        self.conn
            .xtest_fake_input(kind, keycode, x11rb::CURRENT_TIME, self.root, 0, 0, 0)
            .map_err(protocol)?;
        Ok(())
    }

    /// Wait until the server has processed everything sent so far.
    fn sync(&mut self) -> Result<(), InjectorError> {
        self.conn
            .get_input_focus()
            .map_err(protocol)?
            .reply()
            .map_err(protocol)?;
        self.unsynced = 0;
        Ok(())
    }

    fn tap(
        &mut self,
        keycode: u8,
        shift: Option<u8>,
        level3: Option<u8>,
    ) -> Result<(), InjectorError> {
        let held: Vec<u8> = [shift, level3].into_iter().flatten().collect();
        let mut result = Ok(());
        for &modifier in &held {
            result = result.and_then(|()| self.key(modifier, true));
        }
        result = result
            .and_then(|()| self.key(keycode, true))
            .and_then(|()| self.key(keycode, false));
        // Release every modifier even after a failure, so none stays down.
        for &modifier in held.iter().rev() {
            let release = self.key(modifier, false);
            result = result.and(release);
        }
        result?;
        self.unsynced += 1;
        if self.unsynced >= SYNC_EVERY {
            self.sync()?;
        }
        Ok(())
    }

    /// A spare keycode typing `ch`, mapping one if needed.
    fn spare_for(&mut self, ch: char) -> Result<u8, InjectorError> {
        if let Some(spare) = self.spares.iter_mut().find(|spare| spare.ch == Some(ch)) {
            spare.last_used = Some(Instant::now());
            return Ok(spare.keycode);
        }
        if self.spares.is_empty() {
            return Err(error(format!(
                "the active layout cannot type U+{:04X} and the X server has no spare keycode",
                ch as u32
            )));
        }
        // The spare idle longest (or never used).
        let index = (0..self.spares.len())
            .min_by_key(|&index| self.spares[index].last_used)
            .expect("spares is not empty");
        if let Some(last_used) = self.spares[index].last_used {
            let free_at = last_used + SPARE_REUSE_DELAY;
            let now = Instant::now();
            if free_at > now {
                self.sync()?;
                std::thread::sleep(free_at - now);
            }
        }
        let keysym = keysym_for(ch);
        let keycode = self.spares[index].keycode;
        self.conn
            .change_keyboard_mapping(1, keycode, 2, &[keysym, keysym])
            .map_err(protocol)?;
        self.sync()?;
        let spare = &mut self.spares[index];
        spare.ch = Some(ch);
        spare.last_used = Some(Instant::now());
        Ok(keycode)
    }

    fn type_text(&mut self, text: &str) -> Result<(), InjectorError> {
        self.ensure_layout()?;
        if text.chars().count() > MAX_TEXT_CHARS {
            return Err(error("text exceeds the XTest output limit"));
        }
        let generation = self.layout().generation;
        for ch in text.chars() {
            self.check()?;
            if (self.layout_source)().map(|snapshot| snapshot.generation) != Some(generation) {
                return Err(error(
                    "keyboard layout changed during output; remaining text was stopped",
                ));
            }
            if ch.is_control() && ch != '\n' && ch != '\t' {
                return Err(error("control characters cannot be typed"));
            }
            let layout = self.layout();
            let (shift, level3) = (layout.shift, layout.level3);
            match layout.chars.get(&ch).copied() {
                Some(stroke) => self.tap(
                    stroke.keycode,
                    stroke.shift.then_some(shift),
                    if stroke.level3 { level3 } else { None },
                )?,
                None => {
                    let keycode = self.spare_for(ch)?;
                    self.tap(keycode, None, None)?;
                }
            }
            self.progress += 1;
            if let Some(checkpoint) = &self.checkpoint {
                checkpoint.record_insertion(1);
            }
        }
        self.sync()
    }

    fn clear_spares(&mut self) {
        let used: Vec<u8> = self
            .spares
            .iter_mut()
            .filter_map(|spare| spare.ch.take().map(|_| spare.keycode))
            .collect();
        for keycode in used {
            let _ = self.conn.change_keyboard_mapping(1, keycode, 2, &[0, 0]);
        }
        let _ = self.conn.flush();
    }
}

impl Drop for XTestInjector {
    fn drop(&mut self) {
        self.clear_spares();
    }
}

/// Keycodes with no symbol in the server's mapping.
fn spare_keycodes(conn: &RustConnection) -> Result<Vec<u8>, X11Error> {
    let setup = conn.setup();
    let (min, max) = (setup.min_keycode, setup.max_keycode);
    let mapping = conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
    let per = usize::from(mapping.keysyms_per_keycode).max(1);
    Ok(mapping
        .keysyms
        .chunks(per)
        .zip(min..=max)
        .filter(|(syms, _)| syms.iter().all(|&sym| sym == 0))
        .map(|(_, keycode)| keycode)
        // Keep a few for other tools (xdotool picks the same way).
        .take(8)
        .collect())
}

fn keysym_for(ch: char) -> u32 {
    xkeysym::Keysym::from_char(ch).raw()
}

/// The keycode whose first-level symbol in the active group is `keysym`.
fn keycode_of(keymap: &Keymap, group: usize, keysym: u32) -> Option<u8> {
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

fn build_layout(
    keymap: &Keymap,
    snapshot: &X11LayoutSnapshot,
    caps_lock: bool,
) -> Result<Layout, InjectorError> {
    let group = snapshot.group as usize;
    if group >= keymap.num_layouts() {
        return Err(error("the active XKB group is out of range"));
    }
    let shift = keycode_of(keymap, group, XK_SHIFT_L)
        .ok_or_else(|| error("the active layout has no Shift key"))?;
    let backspace = keycode_of(keymap, group, XK_BACKSPACE)
        .ok_or_else(|| error("the active layout has no BackSpace key"))?;
    let left = keycode_of(keymap, group, XK_LEFT)
        .ok_or_else(|| error("the active layout has no Left key"))?;
    let level3 = keycode_of(keymap, group, XK_ISO_LEVEL3_SHIFT);
    // X's Lock is real modifier 1, the same bit in xkbcommon's mask.
    let locked = if caps_lock { 1 << 1 } else { 0 };
    let mut chars = HashMap::new();
    for (with_shift, with_level3) in [(false, false), (true, false), (false, true), (true, true)] {
        if with_level3 && level3.is_none() {
            continue;
        }
        let mut state = State::new(keymap.clone());
        state.update_mask(0, 0, locked, 0, 0, group);
        if with_shift {
            state.update_key(u32::from(shift), KeyDirection::Down);
        }
        if let (true, Some(level3)) = (with_level3, level3) {
            state.update_key(u32::from(level3), KeyDirection::Down);
        }
        for &keycode in keymap.iter_keycodes() {
            if keycode > 255 {
                continue;
            }
            for sym in state.key_get_syms(keycode) {
                let Some(ch) = sym.key_char() else {
                    continue;
                };
                // Return and Tab produce '\r' and '\t'; a newline is typed
                // with Return.
                let ch = if ch == '\r' { '\n' } else { ch };
                chars.entry(ch).or_insert(Stroke {
                    keycode: keycode as u8,
                    shift: with_shift,
                    level3: with_level3,
                });
            }
        }
    }
    Ok(Layout {
        generation: snapshot.generation,
        caps_lock,
        chars,
        shift,
        level3,
        backspace,
        left,
    })
}

fn error(message: impl Into<String>) -> InjectorError {
    InjectorError {
        backend: BACKEND_NAME,
        message: message.into(),
        retryable: false,
    }
}

fn protocol(error: impl std::fmt::Display) -> InjectorError {
    InjectorError {
        backend: BACKEND_NAME,
        message: format!("X server: {error}"),
        retryable: false,
    }
}

impl TextInjector for XTestInjector {
    fn name(&self) -> &'static str {
        BACKEND_NAME
    }

    fn capabilities(&self) -> InjectorCapabilities {
        InjectorCapabilities {
            insertion_mode: "layout-aware-xtest-key-events",
            max_text_chars: MAX_TEXT_CHARS,
            atomic_replace: false,
            // Backspaces are sent without seeing the target's text.
            replacement_guarantee: wayexpand_core::ReplacementGuarantee::BestEffort,
            // A character not on the layout is typed through a spare keycode.
            full_unicode: !self.spares.is_empty(),
            layout_checked_text: true,
            cursor_reposition: true,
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
        self.ensure_layout()?;
        if text.chars().count() > MAX_TEXT_CHARS {
            return Err(error("text exceeds the XTest output limit"));
        }
        if text
            .chars()
            .any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
        {
            return Err(error("text contains a control character"));
        }
        let layout = self.layout();
        if self.spares.is_empty() && text.chars().any(|ch| !layout.chars.contains_key(&ch)) {
            return Err(error(
                "text contains a character unavailable on the active layout",
            ));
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
        self.ensure_layout()?;
        let backspace = self.layout().backspace;
        let count = unicode_segmentation::UnicodeSegmentation::graphemes(trigger, true).count();
        for _ in 0..count {
            self.check()?;
            self.tap(backspace, None, None)?;
            self.progress += 1;
            if let Some(checkpoint) = &self.checkpoint {
                checkpoint.record_erasure(1);
            }
        }
        self.sync()
    }

    fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
        self.type_text(text)
    }

    /// One tap of a key by Linux evdev code (X keycodes are evdev + 8).
    fn inject_key(&mut self, keycode: u32) -> Result<(), InjectorError> {
        let keycode = u8::try_from(keycode + 8).map_err(|_| error("the key has no X keycode"))?;
        self.tap(keycode, None, None)?;
        self.sync()
    }

    fn move_cursor_left(&mut self, count: usize) -> Result<(), InjectorError> {
        self.ensure_layout()?;
        let left = self.layout().left;
        for _ in 0..count {
            self.tap(left, None, None)?;
        }
        self.sync()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn us() -> Option<(Keymap, X11LayoutSnapshot)> {
        let snapshot = X11LayoutSnapshot {
            generation: 1,
            group: 0,
            rules: Some("evdev".into()),
            model: Some("pc105".into()),
            layout: Some("us".into()),
            variant: Some(String::new()),
            options: None,
        };
        Some((compile_snapshot(&snapshot)?, snapshot))
    }

    #[test]
    fn layout_characters_use_their_own_keys() {
        let Some((keymap, snapshot)) = us() else {
            return; // no XKB data on this machine
        };
        let layout = build_layout(&keymap, &snapshot, false).unwrap();
        assert_eq!(layout.shift, 50);
        assert_eq!(layout.backspace, 22);
        assert_eq!(layout.left, 113);
        let a = layout.chars[&'a'];
        assert_eq!((a.keycode, a.shift), (38, false));
        let upper = layout.chars[&'A'];
        assert_eq!((upper.keycode, upper.shift), (38, true));
        assert_eq!(layout.chars[&'\n'].keycode, 36);
        assert!(!layout.chars.contains_key(&'é'), "typed through a spare");
    }

    #[test]
    fn caps_lock_inverts_the_shift_level_of_letters() {
        let Some((keymap, snapshot)) = us() else {
            return;
        };
        let layout = build_layout(&keymap, &snapshot, true).unwrap();
        assert!(layout.chars[&'a'].shift);
        assert!(!layout.chars[&'A'].shift);
        assert!(!layout.chars[&'1'].shift, "Caps Lock leaves digits alone");
    }

    #[test]
    fn keysyms_for_characters() {
        assert_eq!(keysym_for('a'), 0x61);
        assert_eq!(keysym_for('é'), 0xe9);
        assert_eq!(keysym_for('東'), 0x0100_6771);
    }
}
