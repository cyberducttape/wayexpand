use super::*;

/// Shared with `wayexpand-backend-evdev`; see `classify_keysym`.
pub fn key_chord(keyboard_state: &State, key: u32) -> Option<KeyChord> {
    let keycode = key.checked_add(8)?;
    let keysym = keyboard_state.key_get_one_sym(keycode)?;
    let key = chord_key_name(&keysym)?;
    let modifiers = active_modifiers(keyboard_state);
    let alternate_key = alternate_key_name(keyboard_state, keycode, keysym, modifiers.shift)
        .filter(|alternate| *alternate != key);
    Some(KeyChord {
        modifiers,
        key,
        alternate_key,
    })
}

/// Another name a configured chord may use for this key: its symbol in a
/// Latin layout of the keymap when the active layout's symbol is not Latin
/// (C on a Russian layout is Cyrillic_es), or else its unshifted symbol when
/// Shift is held (Shift+1 on a US layout is exclam).
fn alternate_key_name(
    keyboard_state: &State,
    keycode: u32,
    keysym: xkeysym::Keysym,
    shift: bool,
) -> Option<String> {
    let keymap = keyboard_state.get_keymap();
    let level_one = |layout| match keymap
        .key_get_syms_by_level(keycode, layout, 0)
        .ok()?
        .as_slice()
    {
        [only] => Some(*only),
        _ => None,
    };
    if !is_latin_keysym(keysym) {
        let latin = (0..keymap.num_layouts_for_key(keycode).unwrap_or(0))
            .filter_map(level_one)
            .find(|candidate| is_latin_keysym(*candidate));
        if let Some(latin) = latin {
            return chord_key_name(&latin);
        }
    }
    if shift {
        return chord_key_name(&level_one(keyboard_state.key_get_layout(keycode)?)?);
    }
    None
}

/// Latin-1 symbols and the function, cursor and keypad keys, which a
/// configured chord names directly.
fn is_latin_keysym(keysym: xkeysym::Keysym) -> bool {
    let raw = keysym.raw();
    raw < 0x100 || (0xff00..=0xffff).contains(&raw)
}

fn chord_key_name(keysym: &xkeysym::Keysym) -> Option<String> {
    let key_name = keysym_get_name(keysym)?;
    Some(match key_name.to_ascii_uppercase().as_str() {
        "RETURN" | "KP_ENTER" => "ENTER".to_string(),
        "BACKSPACE" => "BACKSPACE".to_string(),
        "ESCAPE" => "ESC".to_string(),
        "SPACE" => "SPACE".to_string(),
        "TAB" => "TAB".to_string(),
        name => name.to_string(),
    })
}

pub(super) fn active_modifiers(keyboard_state: &State) -> Modifiers {
    let effective = StateComponent::MODS_EFFECTIVE;
    let active = |names: &[&str]| {
        names.iter().any(|name| {
            keyboard_state
                .mod_name_is_active(*name, effective)
                .unwrap_or(false)
        })
    };
    Modifiers {
        ctrl: active(&["Control", "Ctrl"]),
        alt: active(&["Mod1", "Alt"]),
        shift: active(&["Shift"]),
        super_key: active(&["Mod4", "Super"]),
    }
}

/// Shared with `wayexpand-backend-evdev`; see `classify_keysym`.
pub fn is_modifier_keysym(raw_keysym: u32) -> bool {
    matches!(
        raw_keysym,
        xkeysym::key::Shift_L
            | xkeysym::key::Shift_R
            | xkeysym::key::Control_L
            | xkeysym::key::Control_R
            | xkeysym::key::Alt_L
            | xkeysym::key::Alt_R
            | xkeysym::key::Super_L
            | xkeysym::key::Super_R
            | xkeysym::key::Caps_Lock
            | xkeysym::key::Num_Lock
            // Level selectors (AltGr and friends) choose the character the
            // next key types, like Shift.
            | xkeysym::key::Shift_Lock
            | xkeysym::key::ISO_Level2_Latch
            | xkeysym::key::ISO_Level3_Shift
            | xkeysym::key::ISO_Level3_Latch
            | xkeysym::key::ISO_Level3_Lock
            | xkeysym::key::ISO_Level5_Shift
            | xkeysym::key::ISO_Level5_Latch
            | xkeysym::key::ISO_Level5_Lock
    )
}

/// Shared with `wayexpand-backend-evdev`, which calls this with raw evdev
/// keycodes and a `KeyState` it constructs from `EventSummary::Key`'s value
/// field (0 = released, 1 = pressed; repeats are not passed here).
pub fn key_action_and_update(
    keyboard_state: &mut State,
    key: u32,
    key_state: wl_keyboard::KeyState,
) -> Option<KeyAction> {
    let Some(keycode) = key.checked_add(8) else {
        return Some(KeyAction::Unsupported);
    };
    // XKB expects the keysym/text lookup before the key transition, then the
    // transition must be applied to keep modifiers, dead keys, and compose
    // state valid.
    let action = if key_state == wl_keyboard::KeyState::Pressed {
        key_action(keyboard_state, key)
    } else {
        None
    };
    let direction = match key_state {
        wl_keyboard::KeyState::Pressed => KeyDirection::Down,
        wl_keyboard::KeyState::Released => KeyDirection::Up,
        _ => return None,
    };
    keyboard_state.update_key(keycode, direction);
    action
}

/// Resolve a pressed key using the current XKB state without changing that
/// state. Evdev uses this for kernel repeat events, which repeat the text or
/// editing action of an already-held key without representing another key
/// transition.
pub fn key_action(keyboard_state: &State, key: u32) -> Option<KeyAction> {
    let keycode = key.checked_add(8)?;
    let symbol = keyboard_state.key_get_one_sym(keycode);
    let raw_keysym = symbol.as_ref().map(|keysym| keysym.raw());
    let modifiers = active_modifiers(keyboard_state);
    match raw_keysym {
        None => Some(KeyAction::Unsupported),
        Some(raw_keysym) if is_modifier_keysym(raw_keysym) => Some(KeyAction::Ignore),
        Some(_) if modifiers.ctrl || modifiers.alt || modifiers.super_key => {
            Some(KeyAction::Unsupported)
        }
        Some(raw_keysym) if matches!(classify_keysym(raw_keysym), Some(InputEvent::Backspace)) => {
            Some(KeyAction::Delete)
        }
        Some(raw_keysym)
            if matches!(classify_keysym(raw_keysym), Some(InputEvent::Delimiter(_))) =>
        {
            Some(KeyAction::Commit(if raw_keysym == xkeysym::key::Tab {
                "\t"
            } else {
                "\n"
            }))
        }
        // XKB gives Escape, Delete and Linefeed a control character, but the
        // application acts on the key; the character is not text.
        Some(_) => symbol
            .as_ref()
            .and_then(|keysym| keysym.key_char())
            .map(KeyAction::Character)
            .or_else(|| {
                keyboard_state
                    .key_get_utf8(keycode)
                    .filter(|text| !text.is_empty())
                    .and_then(|text| String::from_utf8(text).ok())
                    .map(KeyAction::Text)
            })
            .filter(|action| match action {
                KeyAction::Character(character) => !character.is_control(),
                KeyAction::Text(text) => !text.contains(char::is_control),
                _ => true,
            })
            .or(Some(KeyAction::Unsupported)),
    }
}

pub(super) fn key_is_modifier(keyboard_state: &State, key: u32) -> bool {
    key.checked_add(8)
        .and_then(|keycode| keyboard_state.key_get_one_sym(keycode))
        .is_some_and(|keysym| is_modifier_keysym(keysym.raw()))
}
