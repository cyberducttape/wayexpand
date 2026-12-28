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
        let (key_code, value) = match event.destructure() {
            evdev::EventSummary::Key(_, key_code, value) => (key_code, value),
            evdev::EventSummary::Led(_, led, value) => {
                self.record_lock_led(device_index, led, value != 0);
                return;
            }
            _ => return,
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
            // A repeat produces text like a press, so it is translated under
            // the same reconciled lock state.
            self.reconcile_lock_leds(device_index);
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
        if key_state == KeyState::Pressed {
            self.reconcile_lock_leds(device_index);
        }
        let locked_before = self.locked_mods(device_index);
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
            self.note_lock_change(device_index, locked_before, &event);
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
        self.note_lock_change(device_index, locked_before, &event);
        self.queue_action(action);
    }

    /// The locked modifiers of the state that translates `device_index`'s
    /// keys.
    fn locked_mods(&self, device_index: usize) -> Option<u32> {
        use xkbcommon_rs::xkb_state::StateComponent;
        let state = if self.layout_provider.has_device_specific_snapshots() {
            self.device_layout_states
                .get(device_index)
                .and_then(|layout| layout.state.as_ref())?
        } else {
            &self.state
        };
        Some(state.serialize_mods(StateComponent::MODS_LOCKED))
    }

    /// Remember which locks a key changed in the state that translated it,
    /// and when. An LED value recorded before that change is no longer
    /// evidence of anything (it described the state the key just changed),
    /// so it is discarded; and the compositor's LED write for the change
    /// itself is held back for [`LOCK_LED_SETTLE`] so it is not mistaken
    /// for an external change. Each lock is tracked on its own: Caps Lock
    /// never holds back Num Lock.
    fn note_lock_change(
        &mut self,
        device_index: usize,
        before: Option<u32>,
        _event: &evdev::InputEvent,
    ) {
        let after = self.locked_mods(device_index);
        let (Some(before), Some(after)) = (before, after) else {
            return;
        };
        let changed = before ^ after;
        if changed == 0 {
            return;
        }
        let bits = self.lock_bits(device_index);
        let now = (self.boottime_now)();
        if let Some(watch) = self.lock_watch_mut(device_index) {
            for (slot, bit) in bits.into_iter().enumerate() {
                if bit.is_some_and(|bit| changed & bit != 0) {
                    watch.leds[slot] = None;
                    // Without a clock, no LED is applied at all (see reconcile).
                    watch.last_change_ns[slot] = Some(now.unwrap_or(u64::MAX));
                }
            }
        }
    }

    /// The Lock and Mod2 modifier bits of the state translating
    /// `device_index`'s keys, in [`LockWatch`] slot order.
    fn lock_bits(&self, device_index: usize) -> [Option<u32>; 2] {
        let state = if self.layout_provider.has_device_specific_snapshots() {
            match self
                .device_layout_states
                .get(device_index)
                .and_then(|layout| layout.state.as_ref())
            {
                Some(state) => state,
                None => return [None, None],
            }
        } else {
            &self.state
        };
        LOCKS.map(|(_, modifier)| {
            state
                .get_keymap()
                .mod_get_index(modifier)
                .and_then(|index| 1u32.checked_shl(index as u32))
        })
    }

    /// The lock watch of the state that translates `device_index`'s keys.
    fn lock_watch_mut(&mut self, device_index: usize) -> Option<&mut LockWatch> {
        if self.layout_provider.has_device_specific_snapshots() {
            if self.device_layout_states.len() <= device_index {
                self.device_layout_states
                    .resize_with(device_index + 1, DeviceLayoutState::default);
            }
            self.device_layout_states
                .get_mut(device_index)
                .map(|layout| &mut layout.locks)
        } else {
            Some(&mut self.seeded_locks.watch)
        }
    }

    /// Record the compositor's write of a Caps Lock or Num Lock LED. It is
    /// applied, if it still disagrees, before the next key press: see
    /// [`Self::reconcile_lock_leds`].
    fn record_lock_led(&mut self, device_index: usize, led: evdev::LedCode, lit: bool) {
        let slot = match led {
            evdev::LedCode::LED_CAPSL => 0,
            evdev::LedCode::LED_NUML => 1,
            _ => return,
        };
        if let Some(watch) = self.lock_watch_mut(device_index) {
            watch.leds[slot] = Some(lit);
        }
    }

    /// Take Caps Lock and Num Lock from the keyboard LEDs the compositor
    /// wrote, before a key press is translated.
    ///
    /// The compositor owns the lock state and writes it to every keyboard's
    /// LEDs; the kernel passes those writes to this reader as `EV_LED`
    /// events. Key events alone can miss a lock change: a toggle lost in a
    /// `SYN_DROPPED` gap (the evdev crate resynchronizes held keys, not
    /// toggles), a lock the compositor set itself, or one changed from a
    /// device this source does not read. Once seeded, the tracked state
    /// would otherwise stay wrong until a layout change.
    ///
    /// * The latest LED value is recorded and compared here, at the next
    ///   press, when matching depends on it. So the order in which several
    ///   keyboards' events were read does not matter, and a change that
    ///   arrives while the comparison is held back is applied later, not
    ///   dropped.
    /// * The comparison is held back for [`LOCK_LED_SETTLE`] after this
    ///   state itself changed a lock, measured on the monotonic clock when
    ///   events are processed (never on event timestamps, which the evdev
    ///   crate's resynchronization stamps from another clock): the LED write
    ///   for that change may not have arrived yet, and applying a stale LED
    ///   would double-apply the toggle. Each per-device state has its own
    ///   hold-back, since another keyboard's lock key never changed it.
    /// * An LED is applied only if the keymap's indicator follows the
    ///   modifier: flipping only that modifier must make the indicator match
    ///   the LED. With `grp_led:caps` the Caps Lock LED shows the layout
    ///   group, and nothing is changed.
    /// * A correction sets the lock to the LED's state (never a toggle) and
    ///   ends any trigger typed under the wrong one.
    fn reconcile_lock_leds(&mut self, device_index: usize) {
        use xkbcommon_rs::xkb_state::StateComponent;
        let Some(now) = (self.boottime_now)() else {
            return;
        };
        let settle = LOCK_LED_SETTLE.as_nanos() as u64;
        let device_specific = self.layout_provider.has_device_specific_snapshots();
        let Some(watch) = self.lock_watch_mut(device_index).copied() else {
            return;
        };
        let settled = |slot: usize| {
            watch.last_change_ns[slot].is_none_or(|last| now >= last.saturating_add(settle))
        };
        let state = if device_specific {
            match self
                .device_layout_states
                .get_mut(device_index)
                .and_then(|layout| layout.state.as_mut())
            {
                Some(state) => state,
                None => return,
            }
        } else {
            &mut self.state
        };
        let mut corrected = false;
        for (slot, (indicator, modifier)) in LOCKS.into_iter().enumerate() {
            let Some(lit) = watch.leds[slot].filter(|_| settled(slot)) else {
                continue;
            };
            let Some(locked) = lock_matching_indicator(state, indicator, modifier, lit) else {
                continue;
            };
            let depressed = state.serialize_mods(StateComponent::MODS_DEPRESSED);
            let latched = state.serialize_mods(StateComponent::MODS_LATCHED);
            let base_group = state.serialize_layout(StateComponent::LAYOUT_DEPRESSED);
            let latched_group = state.serialize_layout(StateComponent::LAYOUT_LATCHED);
            let locked_group = state.serialize_layout(StateComponent::LAYOUT_LOCKED);
            state.update_mask(
                depressed,
                latched,
                locked,
                base_group,
                latched_group,
                locked_group,
            );
            tracing::info!(lock = modifier, lit, "lock state taken from keyboard LED");
            corrected = true;
        }
        if !device_specific && corrected {
            // The LEDs now decide; the one-time seeding must not override.
            self.seeded_locks.caps |= watch.leds[0].is_some();
            self.seeded_locks.num |= watch.leds[1].is_some();
        }
        if corrected {
            self.queue_event(InputEvent::Reset);
        }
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
    /// LED writes and lock changes of the shared state.
    watch: LockWatch,
}

/// The latest Caps Lock and Num Lock LED writes seen for one tracked state,
/// and when (monotonic ns) that state last changed a lock from a key; see
/// [`EvdevSource::reconcile_lock_leds`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LockWatch {
    /// The latest LED write per lock seen since this state last changed
    /// that lock itself; `None` when there is no such evidence.
    leds: [Option<bool>; 2],
    last_change_ns: [Option<u64>; 2],
}

/// The keymap indicator and modifier of each [`LockWatch`] slot.
const LOCKS: [(&str, &str); 2] = [("Caps Lock", "Lock"), ("Num Lock", "Mod2")];

/// The locked modifiers that make `indicator` show `lit`, if they differ
/// from the current ones only in `modifier`: the indicator must follow that
/// modifier, which it does not when, for example, the keymap drives the
/// Caps Lock LED from the layout group (`grp_led:caps`).
fn lock_matching_indicator(
    state: &State,
    indicator: &str,
    modifier: &str,
    lit: bool,
) -> Option<u32> {
    use xkbcommon_rs::xkb_state::StateComponent;
    if state.led_name_is_active(indicator).ok()? == lit {
        return None;
    }
    let bit = state
        .get_keymap()
        .mod_get_index(modifier)
        .and_then(|index| 1u32.checked_shl(index as u32))?;
    let locked = state.serialize_mods(StateComponent::MODS_LOCKED) ^ bit;
    let mut probe = state.clone();
    probe.update_mask(
        state.serialize_mods(StateComponent::MODS_DEPRESSED),
        state.serialize_mods(StateComponent::MODS_LATCHED),
        locked,
        state.serialize_layout(StateComponent::LAYOUT_DEPRESSED),
        state.serialize_layout(StateComponent::LAYOUT_LATCHED),
        state.serialize_layout(StateComponent::LAYOUT_LOCKED),
    );
    (probe.led_name_is_active(indicator).ok()? == lit).then_some(locked)
}

/// How long after a state changed a lock from a key its recorded LEDs are
/// not compared: the compositor's LED write for that change may still be on
/// its way. Compositors write LEDs within milliseconds; a longer hold-back
/// only delays (never drops) correcting a lock changed elsewhere right after
/// a local lock key.
pub(super) const LOCK_LED_SETTLE: std::time::Duration = std::time::Duration::from_millis(500);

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
