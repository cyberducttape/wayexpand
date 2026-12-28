use super::*;

/// Shared with `wayexpand-backend-evdev`; see `classify_keysym`.
pub fn key_chord(keyboard_state: &State, key: u32) -> Option<KeyChord> {
    let keycode = key.checked_add(8)?;
    let keysym = keyboard_state.key_get_one_sym(keycode)?;
    let key = chord_key_name(&keysym)?;
    let modifiers = active_modifiers(keyboard_state);
    // Shift turns 1 into exclam on a US layout; report the unshifted symbol
    // too, so a hotkey written Ctrl+Shift+1 matches.
    let unshifted_key = modifiers
        .shift
        .then(|| {
            let layout = keyboard_state.key_get_layout(keycode)?;
            let base = keyboard_state
                .get_keymap()
                .key_get_syms_by_level(keycode, layout, 0)
                .ok()?;
            match base.as_slice() {
                [only] => chord_key_name(only),
                _ => None,
            }
        })
        .flatten()
        .filter(|unshifted| *unshifted != key);
    Some(KeyChord {
        modifiers,
        key,
        unshifted_key,
    })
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
        Some(raw_keysym) if raw_keysym == xkeysym::key::Escape => Some(KeyAction::Unsupported),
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
            .or(Some(KeyAction::Unsupported)),
    }
}

pub(super) fn key_is_modifier(keyboard_state: &State, key: u32) -> bool {
    key.checked_add(8)
        .and_then(|keycode| keyboard_state.key_get_one_sym(keycode))
        .is_some_and(|keysym| is_modifier_keysym(keysym.raw()))
}
