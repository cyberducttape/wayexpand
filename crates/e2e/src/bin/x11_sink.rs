//! `wx-e2e-x11-sink APP_ID STATE_FILE`
//!
//! The X11 counterpart of `wx-e2e-sink`: a plain X window whose `WM_CLASS`
//! is APP_ID and which records exactly the key events the X server
//! delivered while it had input focus. Keys are decoded the way an
//! XKB-aware Xlib client decodes them: through the server's key mapping
//! (groups, the AltGr level and Caps Lock included; the sink enables XKB,
//! so the server reports the group in the event state, as it does to GTK,
//! Qt and Xlib),
//! fetched again only when the next key arrives after a MappingNotify, so a
//! mapping changed too soon after a key press shows up as a wrong
//! character here as it would in a real application. After every change it
//! atomically rewrites STATE_FILE as JSON:
//! `{"app_id", "focused", "text", "cursor", "keys"}`.

use std::{fs::File, io::Write, path::PathBuf};

use anyhow::{bail, Context, Result};
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{
            AtomEnum, ConnectionExt, CreateWindowAux, EventMask, KeyButMask, NotifyMode, PropMode,
            WindowClass,
        },
        Event,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

struct Sink {
    app_id: String,
    state_path: PathBuf,
    focused: bool,
    text: Vec<char>,
    cursor: usize,
    keys: u64,
    /// The server's XKB key symbols as last fetched (first keycode and one
    /// entry per key), or None when stale.
    mapping: Option<(u8, Vec<xkb::KeySymMap>)>,
}

impl Sink {
    fn write_state(&self) {
        let state = serde_json::json!({
            "app_id": self.app_id,
            "focused": self.focused,
            "text_input_active": false,
            "content_purpose": "normal",
            "text": self.text.iter().collect::<String>(),
            "cursor": self.cursor,
            "keys": self.keys,
        });
        let temporary = self.state_path.with_extension("tmp");
        let written = File::create(&temporary)
            .and_then(|mut file| file.write_all(state.to_string().as_bytes()))
            .and_then(|()| std::fs::rename(&temporary, &self.state_path));
        if let Err(error) = written {
            eprintln!("wx-e2e-x11-sink: could not write state: {error}");
        }
    }

    fn keysym(&mut self, conn: &RustConnection, keycode: u8, state: KeyButMask) -> Result<u32> {
        if self.mapping.is_none() {
            let reply = conn
                .xkb_get_map(
                    xkb::ID::USE_CORE_KBD.into(),
                    xkb::MapPart::KEY_SYMS,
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
            let keys = reply.map.syms_rtrn.unwrap_or_default();
            self.mapping = Some((reply.first_key_sym, keys));
        }
        let (min, keys) = self.mapping.as_ref().expect("fetched above");
        let Some(key) = keycode
            .checked_sub(*min)
            .and_then(|index| keys.get(usize::from(index)))
        else {
            return Ok(0);
        };
        // The XKB map lists each group's levels in turn, `width` per group.
        // The event state carries the group in bits 13-14 (the sink enabled
        // XKB); a group past the key's own wraps, as XKB's default does.
        // Level 3 (AltGr) is Mod5 in the standard keymaps.
        let groups = usize::from(key.group_info & 0x0f);
        let width = usize::from(key.width);
        if groups == 0 || width == 0 {
            return Ok(0);
        }
        let group = usize::from((u16::from(state) >> 13) & 0x03) % groups;
        let level3 = state.contains(KeyButMask::MOD5);
        let base = if level3 { 2 } else { 0 };
        let level = |offset: usize| {
            if base + offset < width {
                key.syms
                    .get(group * width + base + offset)
                    .copied()
                    .unwrap_or(0)
            } else {
                0
            }
        };
        let first = level(0);
        let second = level(1);
        let shifted = state.contains(KeyButMask::SHIFT);
        let caps_lock = state.contains(KeyButMask::LOCK);
        // A lower/upper letter pair has an alphabetic key type, where Caps
        // Lock selects the other level as Shift does and Shift with Caps
        // Lock gives the first. On any other key Caps Lock is not consumed,
        // and the client upper-cases a lowercase symbol.
        let alphabetic = upper(first) != first && (second == 0 || second == upper(first));
        let level_two = if alphabetic {
            shifted != caps_lock
        } else {
            shifted
        };
        let keysym = match (level_two, second) {
            (false, _) => first,
            (true, 0) => upper(first),
            (true, second) => second,
        };
        Ok(if caps_lock && !alphabetic {
            upper(keysym)
        } else {
            keysym
        })
    }

    fn press(&mut self, conn: &RustConnection, keycode: u8, state: KeyButMask) -> Result<()> {
        let keysym = self.keysym(conn, keycode, state)?;
        let ch = xkeysym::Keysym::new(keysym).key_char();
        eprintln!(
            "wx-e2e-x11-sink: key {keycode} state {:#06x} sym {keysym:#x} text {ch:?}",
            u16::from(state)
        );
        match keysym {
            0xff08 => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                    self.text.remove(self.cursor);
                }
            }
            0xffff => {
                if self.cursor < self.text.len() {
                    self.text.remove(self.cursor);
                }
            }
            0xff51 => self.cursor = self.cursor.saturating_sub(1),
            0xff53 => self.cursor = (self.cursor + 1).min(self.text.len()),
            0xff50 => self.cursor = 0,
            0xff57 => self.cursor = self.text.len(),
            0xff0d | 0xff8d => self.insert('\n'),
            _ => {
                if let Some(ch) = ch.filter(|ch| !ch.is_control()) {
                    self.insert(ch);
                }
            }
        }
        self.keys += 1;
        Ok(())
    }

    fn insert(&mut self, ch: char) {
        self.text.insert(self.cursor, ch);
        self.cursor += 1;
    }
}

fn upper(keysym: u32) -> u32 {
    match xkeysym::Keysym::new(keysym).key_char() {
        Some(ch) if ch.is_lowercase() => {
            let mut upper = ch.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(upper), None) => xkeysym::Keysym::from_char(upper).raw(),
                _ => keysym,
            }
        }
        _ => keysym,
    }
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (Some(app_id), Some(state_path)) = (args.next(), args.next()) else {
        bail!("usage: wx-e2e-x11-sink APP_ID STATE_FILE");
    };
    let (conn, screen) = RustConnection::connect(None).context("connecting to the X server")?;
    conn.xkb_use_extension(1, 0)?
        .reply()
        .context("the X server has no XKB extension")?;
    // An XKB client learns of a changed map from XKB's own events, as Xlib
    // does; the core MappingNotify is kept too.
    conn.xkb_select_events(
        xkb::ID::USE_CORE_KBD.into(),
        xkb::EventType::from(0u16),
        xkb::EventType::NEW_KEYBOARD_NOTIFY | xkb::EventType::MAP_NOTIFY,
        // MapNotify is delivered only for the map parts named here.
        xkb::MapPart::KEY_TYPES | xkb::MapPart::KEY_SYMS,
        xkb::MapPart::KEY_TYPES | xkb::MapPart::KEY_SYMS,
        &xkb::SelectEventsAux::default(),
    )?
    .check()?;
    let root = conn.setup().roots[screen].root;
    let window = conn.generate_id()?;
    conn.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        window,
        root,
        0,
        0,
        320,
        200,
        0,
        WindowClass::INPUT_OUTPUT,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new()
            .background_pixel(conn.setup().roots[screen].white_pixel)
            .event_mask(EventMask::KEY_PRESS | EventMask::FOCUS_CHANGE),
    )?;
    let class = format!("{app_id}\0{app_id}\0");
    conn.change_property8(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_CLASS,
        AtomEnum::STRING,
        class.as_bytes(),
    )?;
    let title = format!("wx-e2e-x11-sink {app_id}");
    conn.change_property8(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        title.as_bytes(),
    )?;
    conn.map_window(window)?;
    conn.flush()?;

    let mut sink = Sink {
        app_id,
        state_path: PathBuf::from(state_path),
        focused: false,
        text: Vec::new(),
        cursor: 0,
        keys: 0,
        mapping: None,
    };
    sink.write_state();
    loop {
        match conn.wait_for_event()? {
            Event::KeyPress(event) if event.event == window => {
                sink.press(&conn, event.detail, event.state)?;
            }
            // Fetched again at the next key, as Xlib does.
            event @ (Event::MappingNotify(_)
            | Event::XkbMapNotify(_)
            | Event::XkbNewKeyboardNotify(_)) => {
                eprintln!(
                    "wx-e2e-x11-sink: mapping changed: {}",
                    match event {
                        Event::MappingNotify(_) => "core",
                        Event::XkbMapNotify(_) => "xkb map",
                        _ => "xkb keyboard",
                    }
                );
                sink.mapping = None;
                continue;
            }
            Event::FocusIn(event) if event.mode != NotifyMode::GRAB => sink.focused = true,
            Event::FocusOut(event) if event.mode != NotifyMode::GRAB => sink.focused = false,
            _ => continue,
        }
        sink.write_state();
    }
}
