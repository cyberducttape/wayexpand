//! XKB layout refresh and raw key to matcher-event translation.

use super::*;
use wayexpand_backend_input_method::{key_action, key_action_and_update, key_chord, KeyAction};
use wayland_client::protocol::wl_keyboard::KeyState;
use xkbcommon_rs::{xkb_keymap::RuleNames, Context, Keymap, KeymapFormat, State};

impl EvdevSource {
    /// Translates one raw evdev event into zero or more `InputEvent`s,
    /// pushed directly onto `self.pending`. A key press can yield both a
    /// hotkey chord and an ordinary matcher event (mirrors how
    /// `backend-input-method` reports both from the same key press).
    #[cfg(test)]
    pub(super) fn translate(&mut self, event: evdev::InputEvent) {
        self.translate_for_device(0, event);
    }

    pub(super) fn translate_for_device(&mut self, device_index: usize, event: evdev::InputEvent) {
        let evdev::EventSummary::Key(_, key_code, value) = event.destructure() else {
            return;
        };
        self.raw_key_events_total = self.raw_key_events_total.saturating_add(1);
        let stale = self.key_is_stale(device_index, &event);
        if stale {
            self.stale_key_events_total = self.stale_key_events_total.saturating_add(1);
        }
        let keycode = u32::from(key_code.code());
        let device_specific = self.layout_provider.has_device_specific_snapshots();
        if value == 2 {
            if stale {
                // The application still received the repeat, so the text
                // the matcher has seen is no longer what was typed.
                self.queue_event(InputEvent::Reset);
                return;
            }
            let layout_available = if device_specific {
                self.refresh_device_layout(device_index)
            } else {
                self.refresh_layout()
            };
            if !layout_available {
                self.layout_unavailable_key_events_total =
                    self.layout_unavailable_key_events_total.saturating_add(1);
                return;
            }
            let action = if device_specific {
                self.device_layout_states
                    .get(device_index)
                    .and_then(|layout| layout.state.as_ref())
                    .and_then(|state| key_action(state, keycode))
            } else {
                key_action(&self.state, keycode)
            };
            self.queue_action(action);
            return;
        }
        let key_state = match value {
            0 => KeyState::Released,
            1 => KeyState::Pressed,
            _ => return,
        };
        let layout_available = if device_specific {
            self.refresh_device_layout(device_index)
        } else {
            self.refresh_layout()
        };
        if self.pressed.len() <= device_index {
            self.pressed.resize_with(device_index + 1, HashSet::new);
        }
        match key_state {
            KeyState::Pressed => {
                self.pressed[device_index].insert(keycode);
            }
            _ => {
                self.pressed[device_index].remove(&keycode);
            }
        }
        // Keep physical key ownership for output-interruption safety even
        // when no trustworthy layout is available. Do not infer characters,
        // delimiters, or hotkeys from a startup-only keymap.
        if !layout_available {
            self.layout_unavailable_key_events_total =
                self.layout_unavailable_key_events_total.saturating_add(1);
            if key_state == KeyState::Pressed {
                self.queue_event(InputEvent::Reset);
            }
            return;
        }
        if stale {
            // Keep modifiers and dead keys in step with the keyboard, but
            // match nothing from the key, and end the trigger it interrupts.
            let _ = if device_specific {
                self.device_layout_states
                    .get_mut(device_index)
                    .and_then(|layout| layout.state.as_mut())
                    .and_then(|state| key_action_and_update(state, keycode, key_state))
            } else {
                key_action_and_update(&mut self.state, keycode, key_state)
            };
            if key_state == KeyState::Pressed {
                self.queue_event(InputEvent::Reset);
            }
            return;
        }
        if key_state == KeyState::Pressed {
            let chord = if device_specific {
                self.device_layout_states
                    .get(device_index)
                    .and_then(|layout| layout.state.as_ref())
                    .and_then(|state| key_chord(state, keycode))
            } else {
                key_chord(&self.state, keycode)
            };
            if let Some(chord) = chord {
                self.queue_event(InputEvent::Key(chord));
            }
        }
        let action = if device_specific {
            self.device_layout_states
                .get_mut(device_index)
                .and_then(|layout| layout.state.as_mut())
                .and_then(|state| key_action_and_update(state, keycode, key_state))
        } else {
            key_action_and_update(&mut self.state, keycode, key_state)
        };
        self.queue_action(action);
    }

    /// Whether `event` was pressed more than [`STALE_KEY_AFTER`] ago.
    fn key_is_stale(&self, device_index: usize, event: &evdev::InputEvent) -> bool {
        if !self
            .devices
            .get(device_index)
            .is_some_and(|device| device.boottime_timestamps())
        {
            return false;
        }
        let Some(now) = (self.boottime_now)() else {
            return false;
        };
        // The kernel's timeval, read back from evdev's epoch-based view.
        let Ok(stamp) = event.timestamp().duration_since(std::time::UNIX_EPOCH) else {
            return false;
        };
        u64::try_from(stamp.as_nanos()).is_ok_and(|stamp| stamp_is_stale(stamp, now))
    }

    pub(super) fn refresh_device_layout(&mut self, device_index: usize) -> bool {
        let Some(device_name) = self
            .devices
            .get(device_index)
            .and_then(|device| device.name())
            .map(str::to_owned)
        else {
            return self.mark_device_layout_unavailable(device_index, None);
        };
        let Some(snapshot) = self.layout_provider.snapshot_for_device(&device_name) else {
            return self.mark_device_layout_unavailable(device_index, None);
        };
        if let Some(layout) = self.device_layout_states.get(device_index) {
            if layout.generation == Some(snapshot.generation) {
                return layout.available;
            }
        }
        let snapshot_generation = snapshot.generation;
        if self.device_layout_states.len() <= device_index {
            self.device_layout_states
                .resize_with(device_index + 1, DeviceLayoutState::default);
        }

        let context = match Context::new(0) {
            Ok(context) => context,
            Err(error) => {
                tracing::warn!(%error, device = %device_name, "cannot initialize device-specific compositor keyboard layout");
                return self
                    .mark_device_layout_unavailable(device_index, Some(snapshot_generation));
            }
        };
        let keymap = match compile_snapshot_keymap(context, &snapshot) {
            Ok(keymap) => keymap,
            Err(error) => {
                tracing::warn!(%error, device = %device_name, "cannot load device-specific compositor keyboard layout");
                return self
                    .mark_device_layout_unavailable(device_index, Some(snapshot_generation));
            }
        };

        // A device's first state takes its locks from the device's own LEDs,
        // or for a lock it has no LED for (a laptop keyboard without Num
        // Lock, a keypad without Caps Lock) from the other keyboards'; later
        // states keep the locks tracked from its key events.
        let own = self
            .devices
            .get(device_index)
            .map(|device| device.lock_leds())
            .unwrap_or_default();
        let others = resolve_lock_leds(&self.devices);
        let leds = device::LockLeds {
            caps: own.caps.or(others.caps),
            num: own.num.or(others.num),
        };
        let layout = &mut self.device_layout_states[device_index];
        let locked_modifiers = match layout.state.as_ref() {
            Some(state) => {
                state.serialize_mods(xkbcommon_rs::xkb_state::StateComponent::MODS_LOCKED)
            }
            None => apply_lock_leds(&keymap, 0, leds, &mut SeededLocks::default(), false),
        };
        let mut state = State::new(keymap);
        state.update_mask(0, 0, locked_modifiers, 0, 0, snapshot.group as usize);
        if let Some(pressed) = self.pressed.get(device_index) {
            let mut held_keys = pressed.iter().copied().collect::<Vec<_>>();
            held_keys.sort_unstable();
            for keycode in held_keys {
                if let Some(xkb_keycode) = keycode.checked_add(8) {
                    state.update_key(xkb_keycode, KeyDirection::Down);
                }
            }
        }
        layout.generation = Some(snapshot.generation);
        layout.available = true;
        layout.state = Some(state);
        self.update_device_layout_availability();
        self.queue_event(InputEvent::Reset);
        true
    }

    fn mark_device_layout_unavailable(
        &mut self,
        device_index: usize,
        generation: Option<u64>,
    ) -> bool {
        if self.device_layout_states.len() <= device_index {
            self.device_layout_states
                .resize_with(device_index + 1, DeviceLayoutState::default);
        }
        let layout = &mut self.device_layout_states[device_index];
        let was_available = layout.available;
        layout.generation = generation;
        layout.available = false;
        self.update_device_layout_availability();
        if was_available {
            self.queue_event(InputEvent::Reset);
        }
        false
    }

    pub(super) fn update_device_layout_availability(&mut self) -> bool {
        self.layout_available = !self.device_layout_states.is_empty()
            && self
                .device_layout_states
                .iter()
                .all(|layout| layout.available);
        self.layout_available
    }

    /// After keyboards connect, take a lock the shared state does not know
    /// yet from a lit LED, for example when the keyboards present at startup
    /// had no lock LEDs or could not be read. Per-device states read their
    /// own keyboard's LEDs when first built.
    pub(super) fn seed_locks_from_connected_keyboards(&mut self) {
        use xkbcommon_rs::xkb_state::StateComponent;
        if self.layout_provider.has_device_specific_snapshots() || !self.layout_available {
            return;
        }
        let leds = resolve_lock_leds(&self.devices);
        let tracked = self.state.serialize_mods(StateComponent::MODS_LOCKED);
        let locked = apply_lock_leds(
            self.state.get_keymap(),
            tracked,
            leds,
            &mut self.seeded_locks,
            true,
        );
        if locked != tracked {
            let depressed = self.state.serialize_mods(StateComponent::MODS_DEPRESSED);
            let latched = self.state.serialize_mods(StateComponent::MODS_LATCHED);
            let base_group = self
                .state
                .serialize_layout(StateComponent::LAYOUT_DEPRESSED);
            let latched_group = self.state.serialize_layout(StateComponent::LAYOUT_LATCHED);
            let locked_group = self.state.serialize_layout(StateComponent::LAYOUT_LOCKED);
            self.state.update_mask(
                depressed,
                latched,
                locked,
                base_group,
                latched_group,
                locked_group,
            );
        }
    }

    pub(super) fn refresh_layout(&mut self) -> bool {
        let Some(snapshot) = self.layout_provider.snapshot() else {
            if self.layout_available {
                self.layout_available = false;
                self.layout_generation = None;
                self.queue_event(InputEvent::Reset);
            }
            return false;
        };
        if self.layout_generation == Some(snapshot.generation) {
            return true;
        }
        let context = match Context::new(0) {
            Ok(context) => context,
            Err(error) => {
                tracing::warn!(%error, "cannot initialize compositor keyboard layout; disabling evdev matching");
                self.layout_available = false;
                self.queue_event(InputEvent::Reset);
                return false;
            }
        };
        let keymap = match compile_snapshot_keymap(context, &snapshot) {
            Ok(keymap) => keymap,
            Err(error) => {
                tracing::warn!(%error, "cannot load compositor keyboard layout; disabling evdev matching");
                self.layout_available = false;
                self.queue_event(InputEvent::Reset);
                return false;
            }
        };
        // A Caps Lock or Num Lock already on produced no key event, so a
        // lock not yet known is taken from the LEDs; a known one keeps the
        // state tracked from key events.
        let tracked = self
            .state
            .serialize_mods(xkbcommon_rs::xkb_state::StateComponent::MODS_LOCKED);
        let leds = resolve_lock_leds(&self.devices);
        let locked_modifiers =
            apply_lock_leds(&keymap, tracked, leds, &mut self.seeded_locks, false);
        self.state = State::new(keymap);
        self.state
            .update_mask(0, 0, locked_modifiers, 0, 0, snapshot.group as usize);
        let mut held_keys = self
            .pressed
            .iter()
            .flat_map(|keys| keys.iter().copied())
            .collect::<Vec<_>>();
        held_keys.sort_unstable();
        for keycode in held_keys {
            if let Some(xkb_keycode) = keycode.checked_add(8) {
                self.state.update_key(xkb_keycode, KeyDirection::Down);
            }
        }
        self.layout_generation = Some(snapshot.generation);
        self.layout_available = true;
        // A layout switch invalidates partially composed characters and any
        // trigger assembled under the previous keymap.
        self.queue_event(InputEvent::Reset);
        true
    }

    fn queue_action(&mut self, action: Option<KeyAction>) {
        let translated = match action {
            Some(KeyAction::Delete) => Some(InputEvent::Backspace),
            // Commit carries "\n"/"\t" for the app, which already received
            // the real key natively; the matcher only needs the boundary.
            Some(KeyAction::Commit(text)) => text.chars().next().map(InputEvent::Delimiter),
            Some(KeyAction::Character(character)) => Some(InputEvent::TextChar(character)),
            Some(KeyAction::Text(text)) => Some(InputEvent::Text(text)),
            Some(KeyAction::Ignore) | None => None,
            Some(KeyAction::Unsupported) => Some(InputEvent::Reset),
        };
        if let Some(event) = translated {
            self.queue_event(event);
        }
    }
}

/// Which locks of the shared state have been taken from keyboard LEDs.
/// Each is read once: a later read could see an LED the compositor has not
/// yet updated for a lock key the user just pressed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SeededLocks {
    caps: bool,
    num: bool,
}

/// Each lock across the keyboards that report it. The compositor keeps
/// keyboard LEDs in step, so a disagreement means one has not been updated
/// yet, typically a keyboard just connected with its LEDs still off; a lit
/// LED is the compositor's own doing, so it wins.
pub(super) fn resolve_lock_leds(
    devices: &[Box<dyn device::KeyboardDeviceAccess>],
) -> device::LockLeds {
    fn merge(known: Option<bool>, read: Option<bool>) -> Option<bool> {
        match (known, read) {
            (Some(known), Some(read)) => Some(known || read),
            (known, read) => known.or(read),
        }
    }
    devices
        .iter()
        .fold(device::LockLeds::default(), |resolved, device| {
            let leds = device.lock_leds();
            device::LockLeds {
                caps: merge(resolved.caps, leds.caps),
                num: merge(resolved.num, leds.num),
            }
        })
}

/// `locked` with each not-yet-seeded lock that `leds` knows set from it,
/// marking it seeded: Caps Lock is the `Lock` modifier, Num Lock the `Mod2`
/// it is bound to in standard keymaps. A lock `leds` does not know keeps its
/// tracked state and stays unseeded, to be read at the next layout change
/// or keyboard connection. With `lit_only`, only a lit LED seeds: an unlit
/// one on a keyboard just connected may not have been synced yet.
pub(super) fn apply_lock_leds(
    keymap: &Keymap,
    mut locked: u32,
    leds: device::LockLeds,
    seeded: &mut SeededLocks,
    lit_only: bool,
) -> u32 {
    for (led, name, done) in [
        (leds.caps, "Lock", &mut seeded.caps),
        (leds.num, "Mod2", &mut seeded.num),
    ] {
        let Some(lit) = led.filter(|lit| !*done && (*lit || !lit_only)) else {
            continue;
        };
        *done = true;
        let Some(bit) = keymap
            .mod_get_index(name)
            .and_then(|index| 1u32.checked_shl(index as u32))
        else {
            continue;
        };
        if lit {
            locked |= bit;
        } else {
            locked &= !bit;
        }
    }
    locked
}

/// Compile a snapshot's keymap: the compositor's own keymap text when it
/// supplied one, otherwise its RMLVO names.
fn compile_snapshot_keymap(
    context: Context,
    snapshot: &KeyboardLayoutSnapshot,
) -> Result<Keymap, String> {
    match snapshot.keymap.as_deref() {
        Some(text) => Keymap::new_from_string(context, text, KeymapFormat::TextV1, 0),
        None => Keymap::new_from_names(
            context,
            Some(RuleNames {
                rules: snapshot.rules.clone(),
                model: snapshot.model.clone(),
                layout: snapshot.layout.clone(),
                variant: snapshot.variant.clone(),
                options: snapshot.options.clone(),
            }),
            0,
        ),
    }
    .map_err(|error| error.to_string())
}
