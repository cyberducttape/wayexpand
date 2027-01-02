use super::*;
use wayland_client::{Dispatch, QueueHandle};

pub(super) struct SeatCandidate {
    pub(super) global_name: u32,
    pub(super) proxy: WlSeat,
    pub(super) name: Option<String>,
    pub(super) has_keyboard: bool,
}

pub(super) fn discover_registry(
    connection: &Connection,
    event_queue: &mut EventQueue<StateData>,
    state: &mut StateData,
) -> Result<(), InputMethodError> {
    let registry = connection.display().get_registry(&event_queue.handle(), ());
    state.registry = Some(registry);
    // The first barrier collects registry globals and binds seats. A second
    // barrier receives each bound seat's name and capabilities before seat
    // selection is allowed.
    roundtrip_with_timeout(connection, event_queue, state, INITIAL_ROUNDTRIP_TIMEOUT)?;
    roundtrip_with_timeout(connection, event_queue, state, INITIAL_ROUNDTRIP_TIMEOUT)?;

    let candidates: Vec<_> = state
        .seats
        .iter()
        .map(|seat| WaylandSeatCandidate {
            name: seat.name.as_deref(),
            has_keyboard: seat.has_keyboard,
        })
        .collect();
    let preferred = std::env::var("WAYEXPAND_SEAT").ok();
    let selected = select_wayland_seat(&candidates, preferred.as_deref())?;
    let seat = state
        .seats
        .get(selected)
        .ok_or(InputMethodError::MissingGlobal("wl_seat"))?;
    state.seat_global_name = Some(seat.global_name);
    state.seat = Some(seat.proxy.clone());
    Ok(())
}

impl Dispatch<wl_registry::WlRegistry, ()> for StateData {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                if interface == "zwp_input_method_manager_v2" && state.manager.is_none() {
                    state.manager = Some(registry.bind(name, version.min(1), qh, ()));
                } else if interface == "wl_seat" {
                    let proxy = registry.bind(name, version.min(7), qh, name);
                    state.seats.push(SeatCandidate {
                        global_name: name,
                        proxy,
                        name: None,
                        has_keyboard: false,
                    });
                } else if interface == "zwp_virtual_keyboard_manager_v1"
                    && state.virtual_keyboard_manager.is_none()
                {
                    state.virtual_keyboard_manager =
                        Some(registry.bind(name, version.min(1), qh, ()));
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                if state.seat_global_name == Some(name) {
                    state.error = Some(InputMethodError::SeatRemoved);
                    state.seat_global_name = None;
                    state.seat = None;
                }
                state.seats.retain(|seat| seat.global_name != name);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for StateData {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            state.initial_roundtrip_done = true;
        }
    }
}

impl Dispatch<ZwpInputMethodManagerV2, ()> for StateData {
    fn event(
        _: &mut Self,
        _: &ZwpInputMethodManagerV2,
        _: wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_manager_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for StateData {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardManagerV1,
        _: wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, ()> for StateData {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardV1,
        _: wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, u32> for StateData {
    fn event(
        state: &mut Self,
        _: &WlSeat,
        event: wayland_client::protocol::wl_seat::Event,
        global_name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(seat) = state
            .seats
            .iter_mut()
            .find(|seat| seat.global_name == *global_name)
        else {
            return;
        };
        match event {
            wayland_client::protocol::wl_seat::Event::Name { name } => {
                seat.name = Some(name);
            }
            wayland_client::protocol::wl_seat::Event::Capabilities { capabilities } => {
                seat.has_keyboard = matches!(capabilities, wayland_client::WEnum::Value(value) if value.contains(wayland_client::protocol::wl_seat::Capability::Keyboard));
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpInputMethodV2, ()> for StateData {
    fn event(
        state: &mut Self,
        proxy: &ZwpInputMethodV2,
        event: wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::Event,
        _: &(),
        connection: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::Event::Activate => {
                // Deferred keys belong to the old focus transaction. Once
                // activation changes, submitting them could commit into the
                // new field. Reset the matcher and release virtual keys.
                discard_deferred_at_boundary(state);
                // The compositor may activate without an intervening
                // Deactivate; release the outgoing grab object so it does not
                // leak on the compositor side.
                if let Some(previous) = state.keyboard.take() {
                    previous.release();
                    let _ = connection.flush();
                }
                state.keyboard = Some(proxy.grab_keyboard(qh, ()));
                // Once the request reaches the compositor, keys from any
                // keyboard connected afterwards go to the grab, not the
                // focused client. Test harnesses wait for this line before
                // typing into a newly activated field. (A grab's keymap is
                // no such signal: a seat with no keyboard sends none until
                // one appears, which in a headless session is the typing
                // itself.)
                let _ = connection.flush();
                tracing::debug!(
                    code = "input_method_grab_requested",
                    "activation requested a keyboard grab"
                );
                state.activate();
            }
            wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::Event::Deactivate => {
                discard_deferred_at_boundary(state);
                if let Some(previous) = state.keyboard.take() {
                    previous.release();
                    let _ = connection.flush();
                }
                state.deactivate();
            }
            wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::Event::ContentType { hint, purpose } => {
                state.set_content_type(hint, purpose);
            }
            wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::Event::SurroundingText {
                text,
                cursor,
                anchor,
            } => {
                state.set_surrounding_text(text, cursor, anchor);
            }
            wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::Event::Done => {
                // Never carry held keys across a sensitivity change. They
                // may contain text typed into a newly sensitive field.
                if state
                    .pending_sensitive
                    .is_some_and(|sensitive| sensitive != state.sensitive_content)
                {
                    discard_deferred_at_boundary(state);
                }
                state.finish_protocol_batch();
            }
            wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::Event::Unavailable => {
                state.error = Some(InputMethodError::Unavailable);
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpInputMethodKeyboardGrabV2, ()> for StateData {
    fn event(
        state: &mut Self,
        grab: &ZwpInputMethodKeyboardGrabV2,
        event: wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_keyboard_grab_v2::Event,
        _: &(),
        connection: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Deactivation can race with events already queued by the compositor,
        // and a reactivation replaces the grab while the old one's events may
        // still be in flight. Only the current grab may install a keymap,
        // change modifiers or edit the focused field.
        if state.keyboard.as_ref() != Some(grab) {
            return;
        }
        use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_keyboard_grab_v2::Event;
        match event {
            Event::Keymap { format, fd, size } => {
                // Any keymap transition, including NoKeymap, ends the
                // translation context for deferred input.
                begin_keymap_generation(state);
                // A seat without a keyboard yet (headless sessions, or before
                // the first device appears) announces "no keymap"; a real one
                // follows when a keyboard becomes active. Until then no key
                // can be decoded or passed through.
                if format == WEnum::Value(wl_keyboard::KeymapFormat::NoKeymap) {
                    drop(fd);
                    reset_local_composition(state);
                    state.keyboard_state = None;
                    state
                        .virtual_keyboard_keymap_ready
                        .store(false, Ordering::Release);
                    return;
                }
                if format != WEnum::Value(wl_keyboard::KeymapFormat::XkbV1) {
                    state.error = Some(InputMethodError::Keymap(format!(
                        "unsupported keymap format {format:?}"
                    )));
                    return;
                }
                match decode_keymap(fd, size) {
                    Ok((keymap, text)) => {
                        state.key_repeat = None;
                        reset_local_composition(state);
                        state.keyboard_state = Some(State::new(keymap));
                        if let Some(keyboard) = state.virtual_keyboard.as_ref() {
                            match send_virtual_keyboard_keymap(keyboard, &text) {
                                Ok(()) => state
                                    .virtual_keyboard_keymap_ready
                                    .store(true, Ordering::Release),
                                Err(error) => state.error = Some(error),
                            }
                        }
                    }
                    Err(error) => state.error = Some(error),
                }
            }
            Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => receive_grab_input(
                state,
                connection,
                GrabInput::Modifiers {
                    depressed: mods_depressed,
                    latched: mods_latched,
                    locked: mods_locked,
                    group,
                    keymap_generation: state.keymap_generation,
                },
            ),
            Event::Key {
                key,
                state: WEnum::Value(key_state),
                ..
            } => receive_grab_input(state, connection, GrabInput::Key { key, key_state }),
            Event::RepeatInfo { rate, delay } => {
                state.repeat_rate = rate.max(0);
                state.repeat_delay = delay.max(0);
                if rate <= 0 {
                    state.key_repeat = None;
                }
            }
            Event::Key {
                state: WEnum::Unknown(_),
                ..
            } => {
                // An unrecognized key-state enum is a single malformed event,
                // not a reason to tear down the whole source: discard it the
                // same way an unsupported key is discarded.
                receive_grab_input(state, connection, GrabInput::MalformedKey);
            }
            _ => {}
        }
    }
}

/// Keyboard-grab input whose handling depends on what the matcher has seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GrabInput {
    Key {
        key: u32,
        key_state: wl_keyboard::KeyState,
    },
    Modifiers {
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
        /// The keymap these masks refer to (`StateData::keymap_generation`).
        keymap_generation: u64,
    },
    MalformedKey,
}

/// End the deferred input of the old keymap, then start a new keymap
/// generation. Modifier updates of the old keymap are applied (to the old
/// keymap's state) before the switch; none can be applied after it.
pub(super) fn begin_keymap_generation(state: &mut StateData) {
    discard_deferred_at_boundary(state);
    state.keymap_generation = state.keymap_generation.wrapping_add(1);
}

/// Take keyboard-grab input, or hold it back while the matcher has not yet
/// seen an earlier event.
///
/// One Wayland dispatch can carry several keys. A printable key is
/// committed to the client as it is handled, so handling the rest of a
/// batch at once would put text after a completed trigger before the
/// matcher saw the trigger; the replacement would then find the field
/// ending in that text and be refused. Holding later input back until the
/// queue is empty means each key reaches the client only after the
/// expansion its predecessor completed. Modifiers and malformed keys keep
/// their place in that order, since they change how later keys decode.
pub(super) fn receive_grab_input(
    state: &mut StateData,
    output: &impl GrabOutput,
    input: GrabInput,
) {
    // A prior error is being handled by the source; do not retain more input
    // while the current Wayland dispatch batch is delivered.
    if state.error.is_some() {
        return;
    }
    // Input behind a queued focus reset is held like any other: it is only
    // replayed once the event queue is empty, so after the matcher has
    // acknowledged the reset, and it then belongs to the new context.
    // Dropping it instead would lose what the user typed in the new field.
    if !state.events.is_empty() || !state.deferred_grab.is_empty() {
        if state.emergency_passthrough && state.deferred_grab.len() >= super::MAX_QUEUED_EVENTS {
            state.emergency_queue_exhaustions = state.emergency_queue_exhaustions.saturating_add(1);
            tracing::error!(
                code = "input_method_emergency_queue_overflow",
                limit = super::MAX_QUEUED_EVENTS,
                activations = state.emergency_passthrough_activations,
                exhaustions = state.emergency_queue_exhaustions,
                "emergency keyboard queue exhausted; input method is failing closed"
            );
            state.error = Some(InputMethodError::PassThrough {
                message: format!(
                    "emergency keyboard queue overflow (max {} events)",
                    super::MAX_QUEUED_EVENTS
                ),
                retryable: true,
            });
            return;
        }
        // Reserve a bounded slot for the current event. If this fills the
        // queue, stop matching the backlog and pass it to the client in order
        // after a matcher reset. It is discarded instead if a policy boundary
        // arrives first, so no old-field text can cross into a new field.
        state.deferred_grab.push_back(input);
        if !state.emergency_passthrough
            && state.deferred_grab.len() >= super::EMERGENCY_PASSTHROUGH_HIGH_WATER
        {
            state.emergency_passthrough = true;
            state.emergency_passthrough_activations =
                state.emergency_passthrough_activations.saturating_add(1);
            state.key_repeat = None;
            super::reset_local_composition(state);
            super::clear_input_events(&mut state.events);
            // Preserve already queued virtual-key transitions before the
            // deferred raw events. Reset the matcher first, then drain every
            // transition through the same bounded pass-through queue.
            state.events.push_back(crate::InputEvent::Reset);
            let pending = state.pending_key_pass_through.len();
            for _ in 0..pending {
                state.events.push_back(crate::InputEvent::Reset);
            }
            tracing::warn!(
                code = "input_method_emergency_passthrough",
                deferred_events = state.deferred_grab.len(),
                limit = super::MAX_QUEUED_EVENTS,
                high_water = super::EMERGENCY_PASSTHROUGH_HIGH_WATER,
                activations = state.emergency_passthrough_activations,
                exhaustions = state.emergency_queue_exhaustions,
                "matcher reset; forwarding deferred keyboard input without expansion"
            );
        }
        return;
    }
    apply_grab_input(state, output, input);
}

/// Handle held-back input, in order, until one item queues an event for the
/// matcher (or none is left).
pub(super) fn replay_deferred_grab_input(state: &mut StateData, output: &impl GrabOutput) {
    while state.events.is_empty() && state.error.is_none() {
        let Some(input) = state.deferred_grab.pop_front() else {
            state.emergency_passthrough = false;
            return;
        };
        if state.emergency_passthrough {
            pass_emergency_grab_input(state, input);
        } else {
            apply_grab_input(state, output, input);
        }
    }
}

/// Forward one deferred key without interpreting it as text. This mode is
/// entered only after resetting the matcher; any focus/sensitivity boundary
/// clears the deferred queue before this function can deliver it.
fn pass_emergency_grab_input(state: &mut StateData, input: GrabInput) {
    match input {
        GrabInput::Key { key, key_state } => {
            if !matches!(
                key_state,
                wl_keyboard::KeyState::Pressed | wl_keyboard::KeyState::Released
            ) {
                return;
            }
            let modifiers = state
                .keyboard_state
                .as_ref()
                .map(active_modifiers)
                .unwrap_or_default();
            if let Some(keyboard_state) = state.keyboard_state.as_mut() {
                let _ = key_action_and_update(keyboard_state, key, key_state);
            }
            state.queue_virtual_key_event_as(
                key,
                modifiers,
                match key_state {
                    wl_keyboard::KeyState::Pressed => KeyEventState::Pressed,
                    wl_keyboard::KeyState::Released => KeyEventState::Released,
                    _ => unreachable!(),
                },
                PassThroughMatcher::Quiet,
                PassThroughSurrounding::Invalidate,
            );
        }
        GrabInput::Modifiers {
            depressed,
            latched,
            locked,
            group,
            keymap_generation,
        } => apply_modifiers(state, depressed, latched, locked, group, keymap_generation),
        GrabInput::MalformedKey => {
            tracing::warn!(
                code = "input_method_malformed_emergency_key",
                "malformed grabbed key could not be passed through"
            );
        }
    }
}

/// Handle all held-back input now, before a focus, sensitivity or keymap
/// change that it predates.
/// Retire keyboard input buffered behind an unfinished matcher transaction
/// when the protocol changes focus, sensitivity, or keymap. Replaying at
/// these boundaries can send stale text to a different field; silently
/// retaining it can also leak sensitive text into later matching.
pub(super) fn discard_deferred_at_boundary(state: &mut StateData) -> u64 {
    if !state.deferred_grab.is_empty() {
        tracing::debug!(
            code = "input_method_protocol_boundary",
            deferred_events = state.deferred_grab.len(),
            "deferred keyboard input discarded at a focus, sensitivity, or keymap boundary"
        );
    }
    let discarded = retire_deferred_grab_input(state);
    state.queue_event(crate::InputEvent::FocusChanged {
        sensitive: state.sensitive_content,
    });
    discarded
}

/// Drop held-back keys, but keep the keyboard's modifier state. A modifier
/// update carries no text, only Shift, Ctrl, Caps Lock and the layout group
/// as absolute masks. Dropping one would leave the key decoder and the
/// pass-through keyboard with the wrong modifiers until the next change:
/// letters typed with Shift held across a focus change would come out
/// lowercase.
pub(super) fn retire_deferred_grab_input(state: &mut StateData) -> u64 {
    let mut latest = None;
    let mut discarded_key_presses = 0u64;
    for input in state.deferred_grab.drain(..) {
        match input {
            GrabInput::Modifiers {
                depressed,
                latched,
                locked,
                group,
                keymap_generation,
            } => latest = Some((depressed, latched, locked, group, keymap_generation)),
            GrabInput::Key {
                key_state: wl_keyboard::KeyState::Pressed,
                ..
            } => discarded_key_presses = discarded_key_presses.saturating_add(1),
            GrabInput::Key { .. } | GrabInput::MalformedKey => {}
        }
    }
    if discarded_key_presses > 0 {
        super::note_boundary_discarded_key_presses(discarded_key_presses);
        tracing::warn!(
            code = "input_method_boundary_discarded_key_presses",
            discarded_key_presses,
            total = super::boundary_discarded_key_presses_total(),
            "physical key presses were dropped because the input target changed before safe delivery"
        );
    }
    if let Some((depressed, latched, locked, group, keymap_generation)) = latest {
        apply_modifiers(state, depressed, latched, locked, group, keymap_generation);
    }
    discarded_key_presses
}

fn apply_modifiers(
    state: &mut StateData,
    depressed: u32,
    latched: u32,
    locked: u32,
    group: u32,
    keymap_generation: u64,
) {
    // Masks from another keymap would name other modifiers and groups. The
    // compositor sends a fresh modifiers event with every new keymap.
    if keymap_generation != state.keymap_generation {
        tracing::debug!(
            code = "input_method_stale_modifiers",
            "ignored modifier state that belongs to a replaced keymap"
        );
        return;
    }
    if let Some(keyboard_state) = state.keyboard_state.as_mut() {
        keyboard_state.update_mask(depressed, latched, locked, 0, 0, group as usize);
    }
    // Keep the pass-through keyboard's modifier and layout-group state equal
    // to the physical keyboard's.
    if let Some(keyboard) = state.virtual_keyboard.as_ref() {
        if state.virtual_keyboard_keymap_ready.load(Ordering::Acquire) {
            keyboard.modifiers(depressed, latched, locked, group);
        }
    }
}

fn apply_grab_input(state: &mut StateData, output: &impl GrabOutput, input: GrabInput) {
    match input {
        GrabInput::Key { key, key_state } => handle_grab_key(state, output, key, key_state),
        GrabInput::Modifiers {
            depressed,
            latched,
            locked,
            group,
            keymap_generation,
        } => apply_modifiers(state, depressed, latched, locked, group, keymap_generation),
        GrabInput::MalformedKey => state.queue_event(matcher_event_for_unsupported_key()),
    }
}

/// Where a grabbed key's text and deletions go. The live implementation
/// writes to the input method; tests record the requests.
pub(super) trait GrabOutput {
    fn commit(&self, state: &mut StateData, text: &str);
    fn delete(&self, state: &mut StateData, before: u32, after: u32);
}

impl GrabOutput for Connection {
    fn commit(&self, state: &mut StateData, text: &str) {
        forward_commit(state, self, text);
    }

    fn delete(&self, state: &mut StateData, before: u32, after: u32) {
        forward_delete(state, self, before, after);
    }
}

/// Route one key from the current keyboard grab: commit text, delete via
/// surrounding text, or pass the physical key through, and queue what the
/// matcher should see.
pub(super) fn handle_grab_key(
    state: &mut StateData,
    output: &impl GrabOutput,
    key: u32,
    key_state: wl_keyboard::KeyState,
) {
    // Any press replaces the repeating key; its release ends the repeat.
    if key_state == wl_keyboard::KeyState::Pressed
        || state.key_repeat.is_some_and(|repeat| repeat.key == key)
    {
        state.key_repeat = None;
    }
    if state.sensitive_content {
        pass_sensitive_key_through(state, key, key_state);
        return;
    }
    let composition_key = key_is_composition(state.keyboard_state.as_ref(), key);
    let raw_keysym = state
        .keyboard_state
        .as_ref()
        .and_then(|keyboard_state| {
            key.checked_add(8)
                .and_then(|code| keyboard_state.key_get_one_sym(code))
        })
        .map(|keysym| keysym.raw());
    let is_modifier = state
        .keyboard_state
        .as_ref()
        .is_some_and(|keyboard_state| key_is_modifier(keyboard_state, key));
    let modifiers = state
        .keyboard_state
        .as_ref()
        .map(active_modifiers)
        .unwrap_or_default();
    if key_state == wl_keyboard::KeyState::Pressed {
        if let Some(keyboard_state) = state.keyboard_state.as_ref() {
            if let Some(chord) = key_chord(keyboard_state, key) {
                state.queue_event(InputEvent::Key(chord));
            }
        }
    }
    let was_held = state.virtual_held_keys.contains(&key);
    let action = state
        .keyboard_state
        .as_mut()
        .map_or(Some(KeyAction::Unsupported), |keyboard_state| {
            key_action_and_update(keyboard_state, key, key_state)
        });
    let mut character_text = [0; 4];
    let fallback_text = match action.as_ref() {
        Some(KeyAction::Text(text)) => Some(text.as_str()),
        Some(KeyAction::Commit(text)) => Some(*text),
        Some(KeyAction::Character(character)) => Some(&*character.encode_utf8(&mut character_text)),
        _ => None,
    };
    // Only a shortcut abandons a dead key. Shift and AltGr select the next
    // character, and the dead key itself may need them: their release comes
    // after it.
    let shortcut_modifier_pressed = key_state == wl_keyboard::KeyState::Pressed
        && raw_keysym.is_some_and(|keysym| {
            matches!(
                keysym,
                xkeysym::key::Control_L
                    | xkeysym::key::Control_R
                    | xkeysym::key::Alt_L
                    | xkeysym::key::Alt_R
                    | xkeysym::key::Super_L
                    | xkeysym::key::Super_R
            )
        });
    let compose_active = state
        .local_compose
        .as_ref()
        .is_some_and(LocalCompose::is_composing);
    let compose_update = if key_state == wl_keyboard::KeyState::Pressed && !is_modifier {
        raw_keysym.and_then(|keysym| {
            state
                .local_compose
                .as_mut()
                .map(|compose| compose.feed(keysym, fallback_text))
        })
    } else {
        None
    };
    let compose_update = if shortcut_modifier_pressed && compose_active {
        state
            .local_compose
            .as_mut()
            .map(|compose| ComposeUpdate::Cancelled(compose.cancel()))
    } else {
        compose_update
    };
    match compose_update.map(|update| apply_compose_update(state, update)) {
        Some(ComposeUpdate::Pending) => {
            return;
        }
        Some(ComposeUpdate::Composed(text)) => {
            commit_composed_text(state, output, text);
            return;
        }
        Some(ComposeUpdate::Cancelled(fallback)) => {
            commit_cancelled_composition(state, output, fallback);
            if matches!(
                action,
                Some(KeyAction::Character(_) | KeyAction::Text(_) | KeyAction::Commit(_))
            ) {
                return;
            }
        }
        Some(ComposeUpdate::Inactive) | None => {
            if key_state == wl_keyboard::KeyState::Pressed && composition_key {
                begin_local_composition(state);
            }
        }
    }
    let event_state = match key_state {
        wl_keyboard::KeyState::Pressed => KeyEventState::Pressed,
        wl_keyboard::KeyState::Released => KeyEventState::Released,
        _ => unreachable!("unknown key state is handled by a separate arm"),
    };
    if is_modifier {
        // Shift, AltGr and the like only select what the next key
        // types; they must not end a trigger being typed.
        state.queue_virtual_key_event_as(
            key,
            modifiers,
            event_state,
            PassThroughMatcher::Quiet,
            PassThroughSurrounding::Keep,
        );
        return;
    }
    if matches!(action, Some(KeyAction::Unsupported))
        || (key_state == wl_keyboard::KeyState::Released && was_held)
    {
        state.queue_virtual_key_event_as(
            key,
            modifiers,
            event_state,
            PassThroughMatcher::Reset,
            // A navigation or shortcut key's effect is the
            // client's to decide.
            PassThroughSurrounding::Invalidate,
        );
        return;
    }
    // A pass-through key is delivered only when the daemon takes
    // its event. Keys typed before then follow it through the
    // same keyboard instead of being committed ahead of it.
    let behind_pass_through = !state.pending_key_pass_through.is_empty();
    let pass_through = |state: &mut StateData,
                        matcher: PassThroughMatcher,
                        surrounding: PassThroughSurrounding| {
        state.queue_virtual_key_event_as(key, modifiers, event_state, matcher, surrounding);
    };
    match action {
        Some(KeyAction::Delete) => {
            let selected = surrounding_has_selection(state.surrounding_text.as_ref());
            match backspace_delete_lengths(state.surrounding_text.as_ref()) {
                Some((before, after)) if !behind_pass_through => {
                    output.delete(state, before, after);
                    let composing = state.composition_active;
                    state.queue_event(matcher_event_for_deletion(
                        before, after, selected, composing,
                    ));
                    arm_key_repeat(state, key);
                }
                // Without a trustworthy view of the field, let
                // the client handle its own Backspace and end the
                // trigger: the deleted text is unknown.
                _ => pass_through(
                    state,
                    PassThroughMatcher::Reset,
                    PassThroughSurrounding::Invalidate,
                ),
            }
        }
        Some(KeyAction::Commit(text)) => {
            // Tab and Enter keep their meaning to the client
            // (focus changes, submission, completion,
            // indentation), so the key itself is passed through.
            finish_local_composition(state);
            pass_through(
                state,
                PassThroughMatcher::Delimiter(text.chars().next().unwrap_or('\n')),
                PassThroughSurrounding::Invalidate,
            );
        }
        Some(KeyAction::Text(_)) if behind_pass_through => {
            finish_local_composition(state);
            pass_through(
                state,
                PassThroughMatcher::Reset,
                PassThroughSurrounding::Invalidate,
            );
        }
        Some(KeyAction::Text(text)) => {
            finish_local_composition(state);
            output.commit(state, &text);
            state.queue_event(InputEvent::Text(text));
            arm_key_repeat(state, key);
        }
        Some(KeyAction::Character(character)) if behind_pass_through => {
            finish_local_composition(state);
            pass_through(
                state,
                PassThroughMatcher::Text(character),
                PassThroughSurrounding::Insert(character),
            );
        }
        Some(KeyAction::Character(character)) => {
            finish_local_composition(state);
            let mut encoded = [0; 4];
            let text = character.encode_utf8(&mut encoded);
            output.commit(state, text);
            state.queue_event(InputEvent::TextChar(character));
            arm_key_repeat(state, key);
        }
        Some(KeyAction::Ignore) => {}
        Some(KeyAction::Unsupported) => {
            unreachable!("unsupported keys are handled above")
        }
        None => {}
    }
}

/// In a sensitive (or not yet classified) field, keys are never decoded into
/// text, chords or composition state: the physical key goes to the client
/// unchanged, and only the XKB state advances so modifiers stay correct.
fn pass_sensitive_key_through(state: &mut StateData, key: u32, key_state: wl_keyboard::KeyState) {
    let (event_state, direction) = match key_state {
        wl_keyboard::KeyState::Pressed => (KeyEventState::Pressed, KeyDirection::Down),
        wl_keyboard::KeyState::Released => (KeyEventState::Released, KeyDirection::Up),
        _ => return,
    };
    reset_local_composition(state);
    let modifiers = state
        .keyboard_state
        .as_ref()
        .map(active_modifiers)
        .unwrap_or_default();
    if let (Some(keyboard_state), Some(keycode)) =
        (state.keyboard_state.as_mut(), key.checked_add(8))
    {
        keyboard_state.update_key(keycode, direction);
    }
    state.queue_virtual_key_event_as(
        key,
        modifiers,
        event_state,
        PassThroughMatcher::Quiet,
        PassThroughSurrounding::Keep,
    );
}

/// Start repeating a key this input method just committed or deleted
/// itself, if the keymap marks it as repeating and repeat is enabled.
fn arm_key_repeat(state: &mut StateData, key: u32) {
    let repeats = state.keyboard_state.as_ref().is_some_and(|keyboard_state| {
        key.checked_add(8)
            .is_some_and(|keycode| keyboard_state.get_keymap().key_repeats(keycode))
    });
    if repeats && state.repeat_rate > 0 {
        state.key_repeat = Some(KeyRepeat {
            key,
            next_at: Instant::now() + Duration::from_millis(state.repeat_delay as u64),
        });
    }
}

/// Repeat the held key if it is due. Returns whether anything was emitted.
/// A repeat waits while earlier events are queued, and stops when the key
/// no longer resolves to text or a verifiable deletion.
pub(super) fn fire_key_repeat(
    state: &mut StateData,
    output: &impl GrabOutput,
    now: Instant,
) -> bool {
    let Some(repeat) = state.key_repeat else {
        return false;
    };
    if now < repeat.next_at
        || !state.events.is_empty()
        || !state.deferred_grab.is_empty()
        || !state.pending_key_pass_through.is_empty()
    {
        return false;
    }
    if state.sensitive_content || state.repeat_rate <= 0 {
        state.key_repeat = None;
        return false;
    }
    let interval = Duration::from_millis((1000 / state.repeat_rate.max(1)) as u64);
    let next_at = (repeat.next_at + interval).max(now);
    let action = state
        .keyboard_state
        .as_ref()
        .and_then(|keyboard_state| key_action(keyboard_state, repeat.key));
    match action {
        Some(KeyAction::Character(character)) => {
            let mut encoded = [0; 4];
            output.commit(state, character.encode_utf8(&mut encoded));
            state.queue_event(InputEvent::TextChar(character));
        }
        Some(KeyAction::Text(text)) => {
            output.commit(state, &text);
            state.queue_event(InputEvent::Text(text));
        }
        Some(KeyAction::Delete) => {
            let selected = surrounding_has_selection(state.surrounding_text.as_ref());
            let Some((before, after)) = backspace_delete_lengths(state.surrounding_text.as_ref())
            else {
                state.key_repeat = None;
                // A repeated Backspace can reach the edge of the reported
                // surrounding-text window after earlier repeats were
                // consumed locally. Resume delivery to the client from this
                // point and let it decide what lies beyond that window.
                let modifiers = state
                    .keyboard_state
                    .as_ref()
                    .map(active_modifiers)
                    .unwrap_or_default();
                state.queue_virtual_key_event_as(
                    repeat.key,
                    modifiers,
                    KeyEventState::Pressed,
                    PassThroughMatcher::Reset,
                    PassThroughSurrounding::Invalidate,
                );
                return true;
            };
            output.delete(state, before, after);
            let composing = state.composition_active;
            state.queue_event(matcher_event_for_deletion(
                before, after, selected, composing,
            ));
        }
        _ => {
            state.key_repeat = None;
            return false;
        }
    }
    if let Some(repeat) = state.key_repeat.as_mut() {
        repeat.next_at = next_at;
    }
    true
}
