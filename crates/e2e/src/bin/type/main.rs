//! `wx-e2e-type text TEXT` / `wx-e2e-type key NAME [COUNT]` /
//! `wx-e2e-type chord KEY [ctrl|alt|shift|super ...]`
//!
//! Plays the user in the headless end-to-end tests: types TEXT, or presses a
//! named key COUNT times, into the focused window through one of the
//! injectors WayExpand itself uses for output. `WX_E2E_TYPIST` picks it:
//! - `libei` (the default, for KWin) connects through `LIBEI_SOCKET` (the
//!   e2e EIS relay), never the RemoteDesktop portal;
//! - `wlroots` (for Sway) creates its own virtual keyboard on
//!   `WAYLAND_DISPLAY`, separate from the daemon's. It types `text` and
//!   `keys` the same way (each character as its own keysym, which an input
//!   method's keyboard grab decodes too) and supports only `key Left`, the
//!   one named key that injector can send;
//! - `xtest` (for X11) sends XTEST key events on `DISPLAY`, through the same
//!   injector the daemon's `--backend=xtest` uses;
//! - `parent` types the keys of `WX_E2E_PARENT_LAYOUT` (XKB
//!   `LAYOUT[:VARIANT]`, default `us`), with AltGr and dead keys, into the private compositor hosting a nested one
//!   (`WX_E2E_PARENT_DISPLAY`), so they arrive as its hardware input does.
//!
//! The `chord` operation sends a modifier shortcut through that same output
//! API, for example Ctrl+Shift+V in the KWin clipboard regression.
//!
//! With several layouts configured, the libei typist refuses (as the
//! product does) unless `WX_E2E_ACTIVE_LAYOUT=GROUP:LAYOUTS:VARIANTS`
//! names the active group, for example `1:us,de:,`. The harness reads it
//! from the compositor; this helper never guesses.

use std::io::BufRead;

mod parent_keyboard;

use anyhow::{bail, Context, Result};
use wayexpand_backend_libei::{ActiveKeyboardLayout, LibeiInjector, LibeiOptions};
use wayexpand_backend_wlroots::WlrootsInjector;
use wayexpand_core::{KeyEventState, Modifiers, TextInjector};

const TYPIST_LINGER: std::time::Duration = std::time::Duration::from_millis(300);

/// Linux evdev key codes for the keys the scenarios need.
fn key_code(name: &str) -> Option<u32> {
    Some(match name {
        "BackSpace" => 14,
        "Tab" => 15,
        "Return" => 28,
        "space" => 57,
        "Home" => 102,
        "Left" => 105,
        "Right" => 106,
        "End" => 107,
        "Delete" => 111,
        "Insert" => 110,
        "k" | "K" => 37,
        "v" | "V" => 47,
        _ => return None,
    })
}

fn ascii_key_code(character: char) -> Option<u32> {
    Some(match character {
        'a' => 30,
        'b' => 48,
        'c' => 46,
        'd' => 32,
        'e' => 18,
        'f' => 33,
        'g' => 34,
        'h' => 35,
        'i' => 23,
        'j' => 36,
        'k' => 37,
        'l' => 38,
        'm' => 50,
        'n' => 49,
        'o' => 24,
        'p' => 25,
        'q' => 16,
        'r' => 19,
        's' => 31,
        't' => 20,
        'u' => 22,
        'v' => 47,
        'w' => 17,
        'x' => 45,
        'y' => 21,
        'z' => 44,
        '0' => 11,
        '1' => 2,
        '2' => 3,
        '3' => 4,
        '4' => 5,
        '5' => 6,
        '6' => 7,
        '7' => 8,
        '8' => 9,
        '9' => 10,
        ' ' => 57,
        _ => return None,
    })
}

/// Parse `GROUP:LAYOUTS:VARIANTS` from `WX_E2E_ACTIVE_LAYOUT`.
fn active_layout_from_env() -> Result<Option<ActiveKeyboardLayout>> {
    let Ok(value) = std::env::var("WX_E2E_ACTIVE_LAYOUT") else {
        return Ok(None);
    };
    let mut parts = value.splitn(3, ':');
    let (Some(group), Some(layout), Some(variant)) = (parts.next(), parts.next(), parts.next())
    else {
        bail!("WX_E2E_ACTIVE_LAYOUT must be GROUP:LAYOUTS:VARIANTS");
    };
    Ok(Some(ActiveKeyboardLayout {
        generation: 1,
        group: group.parse().context("WX_E2E_ACTIVE_LAYOUT group")?,
        rules: None,
        // Only the ordered layout names are compared with the EIS keymap.
        model: Some("pc105".to_owned()),
        layout: Some(layout.to_owned()),
        variant: Some(variant.to_owned()),
        options: None,
    }))
}

fn connect() -> Result<Box<dyn TextInjector>> {
    match std::env::var("WX_E2E_TYPIST").as_deref() {
        Ok("libei") | Err(std::env::VarError::NotPresent) => Ok(Box::new(
            LibeiInjector::connect(LibeiOptions {
                persist_portal_token: false,
                fcitx5_direct_commit: false,
                portal_token_path: None,
                active_layout_provider: active_layout_from_env()?.map(|layout| {
                    Box::new(move || Some(layout.clone()))
                        as wayexpand_backend_libei::ActiveLayoutProvider
                }),
            })
            .context("connecting to EIS through LIBEI_SOCKET")?,
        )),
        Ok("wlroots") => Ok(Box::new(
            WlrootsInjector::connect().context("creating a wlroots virtual keyboard")?,
        )),
        Ok("xtest") => {
            let layout = wayexpand_backend_x11::X11KeyboardLayout::start()
                .context("reading the X server's keyboard layout")?;
            Ok(Box::new(
                wayexpand_backend_x11::XTestInjector::connect(Box::new(move || layout.snapshot()))
                    .context("connecting to the X server's XTEST extension")?,
            ))
        }
        Ok("parent") => Ok(Box::new(
            parent_keyboard::ParentKeyboard::connect()
                .context("creating a keyboard on the host compositor")?,
        )),
        _ => bail!("WX_E2E_TYPIST must be libei, wlroots, xtest or parent"),
    }
}

fn hold_key(injector: &mut dyn TextInjector, keycode: u32, duration_ms: u64) -> Result<()> {
    injector
        .inject_key_event(keycode, Modifiers::default(), KeyEventState::Pressed)
        .map_err(|error| anyhow::anyhow!("key press failed: {}", error.message))?;
    std::thread::sleep(std::time::Duration::from_millis(duration_ms));
    injector
        .inject_key_event(keycode, Modifiers::default(), KeyEventState::Released)
        .map_err(|error| anyhow::anyhow!("key release failed: {}", error.message))?;
    Ok(())
}

/// Keep one virtual keyboard connection alive while a scenario sends several
/// operations. This models a physical keyboard more closely than starting a
/// new virtual device for every phase of a held-key test.
fn run_session(injector: &mut dyn TextInjector) -> Result<()> {
    for (line_number, line) in std::io::stdin().lock().lines().enumerate() {
        let line = line.with_context(|| format!("reading typist command {}", line_number + 1))?;
        let mut parts = line.splitn(3, ' ');
        match (parts.next(), parts.next(), parts.next()) {
            (Some("keys"), Some(text), None) if !text.is_empty() => injector
                .insert(text)
                .map_err(|error| anyhow::anyhow!("typing failed: {}", error.message))?,
            (Some("key"), Some(name), None) => {
                let code = key_code(name).with_context(|| {
                    format!("unknown key {name:?} in typist command {}", line_number + 1)
                })?;
                injector
                    .inject_key(code)
                    .map_err(|error| anyhow::anyhow!("key injection failed: {}", error.message))?;
            }
            (Some("hold"), Some(name), Some(duration)) => {
                let code = key_code(name).with_context(|| {
                    format!("unknown key {name:?} in typist command {}", line_number + 1)
                })?;
                let duration_ms: u64 = duration.parse().with_context(|| {
                    format!("invalid duration in typist command {}", line_number + 1)
                })?;
                if !(100..=5_000).contains(&duration_ms) {
                    bail!("DURATION_MS must be between 100 and 5000");
                }
                hold_key(injector, code, duration_ms)?;
            }
            (None, _, _) | (Some(""), _, _) => {}
            _ => bail!(
                "invalid typist command {}; use `keys TEXT` or `hold KEY DURATION_MS`",
                line_number + 1
            ),
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let mut injector: Box<dyn TextInjector> = if arguments.as_slice() == ["session"]
        && std::env::var("WX_E2E_TYPIST").is_ok_and(|value| value == "wlroots")
    {
        let mut injector =
            WlrootsInjector::connect().context("creating a wlroots virtual keyboard")?;
        injector.prepare_stable_typist_keymap().map_err(|error| {
            anyhow::anyhow!("preparing stable typist keymap: {}", error.message)
        })?;
        Box::new(injector)
    } else {
        connect()?
    };
    let result: Result<(), String> = match arguments.as_slice() {
        [mode, text] if mode == "text" => injector.insert(text).map_err(|error| error.message),
        // Its per-output keymap already sends real key events, which an
        // input method's grab receives like a physical keyboard's.
        [mode, text]
            if mode == "keys"
                && matches!(
                    injector.name(),
                    "wlroots-virtual-keyboard" | parent_keyboard::NAME
                ) =>
        {
            injector.insert(text).map_err(|error| error.message)
        }
        [mode, name, rest @ ..]
            if mode == "key"
                && name == "Left"
                && rest.len() <= 1
                && injector.name() == "wlroots-virtual-keyboard" =>
        {
            let count: usize = match rest.first() {
                Some(count) => count
                    .parse()
                    .map_err(|_| anyhow::anyhow!("COUNT must be a number"))?,
                None => 1,
            };
            injector
                .move_cursor_left(count)
                .map_err(|error| error.message)
        }
        [mode, name, duration] if mode == "hold" => {
            let Some(code) = key_code(name) else {
                bail!("unknown key {name:?}");
            };
            let duration_ms: u64 = duration
                .parse()
                .map_err(|_| anyhow::anyhow!("DURATION_MS must be a number"))?;
            if !(100..=5_000).contains(&duration_ms) {
                bail!("DURATION_MS must be between 100 and 5000");
            }
            hold_key(&mut *injector, code, duration_ms).map_err(|error| error.to_string())
        }
        [mode] if mode == "session" => {
            run_session(&mut *injector).map_err(|error| error.to_string())
        }
        [mode, name, modifier_names @ ..] if mode == "chord" => {
            let Some(code) = key_code(name) else {
                bail!("unknown chord key {name:?}");
            };
            let mut modifiers = Modifiers::default();
            for modifier in modifier_names.iter().map(String::as_str) {
                match modifier {
                    "ctrl" => modifiers.ctrl = true,
                    "alt" => modifiers.alt = true,
                    "shift" => modifiers.shift = true,
                    "super" => modifiers.super_key = true,
                    _ => bail!("unknown chord modifier {modifier:?}"),
                }
            }
            injector
                .inject_key_with_modifiers(code, modifiers)
                .map_err(|error| error.message)
        }
        [mode, text] if mode == "keys" => text.chars().try_for_each(|character| {
            let code = ascii_key_code(character)
                .ok_or_else(|| format!("unsupported test key {character:?}"))?;
            injector.inject_key(code).map_err(|error| error.message)
        }),
        [mode, name, rest @ ..] if mode == "key" && rest.len() <= 1 => {
            let Some(code) = key_code(name) else {
                bail!("unknown key {name:?}");
            };
            let count: usize = match rest.first() {
                Some(count) => count
                    .parse()
                    .map_err(|_| anyhow::anyhow!("COUNT must be a number"))?,
                None => 1,
            };
            (0..count).try_for_each(|_| injector.inject_key(code).map_err(|error| error.message))
        }
        _ => bail!(
            "usage: wx-e2e-type text TEXT | keys ASCII | key NAME [COUNT] | hold NAME DURATION_MS | chord KEY [ctrl|alt|shift|super ...]"
        ),
    };
    let outcome = result.map_err(|message| anyhow::anyhow!("typing failed: {message}"));
    if matches!(
        injector.name(),
        "wlroots-virtual-keyboard" | parent_keyboard::NAME
    ) {
        // Sway 1.11 delivers none of a virtual keyboard's keys when its
        // client disconnects right after sending them. The daemon's keyboard
        // lives as long as the daemon; this one-shot typist must linger.
        std::thread::sleep(TYPIST_LINGER);
    }
    injector.shutdown();
    outcome
}
