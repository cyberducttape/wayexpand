//! `wx-e2e-x11-focus wm` / `wx-e2e-x11-focus activate APP_ID` /
//! `wx-e2e-x11-focus none` / `wx-e2e-x11-focus mapped-unicode TEXT` /
//! `wx-e2e-x11-focus lock-group N` / `wx-e2e-x11-focus caps-lock on|off`
//!
//! Plays the EWMH window manager in the X11 end-to-end harness, which runs
//! on a bare Xvfb without one. `wm` announces `_NET_ACTIVE_WINDOW` in the
//! root window's `_NET_SUPPORTED` and then keeps running, focusing each
//! newly mapped window and clearing the active window when that window is
//! unmapped or destroyed, as a window manager does; `activate` gives the top-level window
//! whose `WM_CLASS` class is APP_ID the input focus and publishes it as
//! `_NET_ACTIVE_WINDOW`, as a window manager does on a click; `none` moves
//! focus to the root window and clears the active window. `mapped-unicode`
//! prints each character of TEXT that some keycode still maps, one per line:
//! after a daemon exits, the spare keycodes its XTEST output borrowed must be
//! restored. `lock-group`
//! locks XKB group N (0-3) on the core keyboard, as a layout switch does;
//! `caps-lock` locks or unlocks the Lock modifier, as the Caps Lock key does.

use anyhow::{bail, Context, Result};
use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{
            AtomEnum, ChangeWindowAttributesAux, ConnectionExt, EventMask, InputFocus, PropMode,
            Window,
        },
        Event,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    CURRENT_TIME,
};

fn atom(conn: &RustConnection, name: &str) -> Result<u32> {
    Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom)
}

fn find(conn: &RustConnection, root: Window, app_id: &str) -> Result<Window> {
    for window in conn.query_tree(root)?.reply()?.children {
        let class = conn
            .get_property(false, window, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)?
            .reply()?
            .value;
        if class.split(|&byte| byte == 0).nth(1) == Some(app_id.as_bytes()) {
            return Ok(window);
        }
    }
    bail!("no window with WM_CLASS class {app_id:?}")
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (conn, screen) = RustConnection::connect(None).context("connecting to the X server")?;
    let root = conn.setup().roots[screen].root;
    let active = atom(&conn, "_NET_ACTIVE_WINDOW")?;
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["wm"] => {
            let supported = atom(&conn, "_NET_SUPPORTED")?;
            conn.change_property32(
                PropMode::REPLACE,
                root,
                supported,
                AtomEnum::ATOM,
                &[active],
            )?;
            conn.change_property32(PropMode::REPLACE, root, active, AtomEnum::WINDOW, &[0])?;
            conn.change_window_attributes(
                root,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY),
            )?
            .check()?;
            println!("ready");
            loop {
                let gone = match conn.wait_for_event()? {
                    // A new top-level window gets the focus, as most window
                    // managers give it.
                    Event::MapNotify(event) if !event.override_redirect => {
                        conn.set_input_focus(InputFocus::POINTER_ROOT, event.window, CURRENT_TIME)?;
                        conn.change_property32(
                            PropMode::REPLACE,
                            root,
                            active,
                            AtomEnum::WINDOW,
                            &[event.window],
                        )?;
                        conn.flush()?;
                        continue;
                    }
                    Event::DestroyNotify(event) => event.window,
                    Event::UnmapNotify(event) => event.window,
                    _ => continue,
                };
                let current = conn
                    .get_property(false, root, active, AtomEnum::WINDOW, 0, 1)?
                    .reply()?
                    .value32()
                    .and_then(|mut values| values.next());
                if current == Some(gone) {
                    conn.change_property32(
                        PropMode::REPLACE,
                        root,
                        active,
                        AtomEnum::WINDOW,
                        &[0],
                    )?;
                    conn.flush()?;
                }
            }
        }
        ["activate", app_id] => {
            let window = find(&conn, root, app_id)?;
            conn.set_input_focus(InputFocus::POINTER_ROOT, window, CURRENT_TIME)?;
            conn.change_property32(PropMode::REPLACE, root, active, AtomEnum::WINDOW, &[window])?;
        }
        ["none"] => {
            conn.set_input_focus(InputFocus::POINTER_ROOT, root, CURRENT_TIME)?;
            conn.change_property32(PropMode::REPLACE, root, active, AtomEnum::WINDOW, &[0])?;
        }
        ["mapped-unicode", text] => {
            let setup = conn.setup();
            let (min, max) = (setup.min_keycode, setup.max_keycode);
            let mapping = conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
            for ch in text.chars() {
                let code = u32::from(ch);
                // Latin-1 keysyms equal the code point; the rest are
                // 0x01000000 + code point.
                let keysym = if code <= 0xff {
                    code
                } else {
                    0x0100_0000 + code
                };
                if mapping.keysyms.contains(&keysym) {
                    println!("{ch}");
                }
            }
            return Ok(());
        }
        ["lock-group", group] => {
            use x11rb::protocol::xkb::{self, ConnectionExt as _};
            let group: u8 = group.parse().context("N must be 0-3")?;
            let group = match group {
                0 => xkb::Group::M1,
                1 => xkb::Group::M2,
                2 => xkb::Group::M3,
                3 => xkb::Group::M4,
                _ => bail!("N must be 0-3"),
            };
            conn.xkb_use_extension(1, 0)?.reply()?;
            conn.xkb_latch_lock_state(
                xkb::ID::USE_CORE_KBD.into(),
                Default::default(),
                Default::default(),
                true,
                group,
                Default::default(),
                false,
                0,
            )?;
        }
        ["caps-lock", state] => {
            use x11rb::protocol::{
                xkb::{self, ConnectionExt as _},
                xproto::ModMask,
            };
            let locked = match state {
                "on" => ModMask::LOCK,
                "off" => ModMask::default(),
                _ => bail!("caps-lock takes on or off"),
            };
            conn.xkb_use_extension(1, 0)?.reply()?;
            conn.xkb_latch_lock_state(
                xkb::ID::USE_CORE_KBD.into(),
                ModMask::LOCK,
                locked,
                false,
                xkb::Group::M1,
                Default::default(),
                false,
                0,
            )?;
        }
        _ => bail!(
            "usage: wx-e2e-x11-focus wm | activate APP_ID | none | mapped-unicode TEXT | lock-group N | caps-lock on|off"
        ),
    }
    conn.sync()?;
    Ok(())
}
