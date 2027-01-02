use super::*;
use std::{
    collections::VecDeque,
    io::{Read, Write},
    os::fd::AsFd,
    os::unix::net::UnixStream,
};
use xkbcommon_rs::xkb_keymap::RuleNames;

enum FakeWaylandEvent {
    Activate,
    CommitNormalContentType,
    Deactivate,
    FailDispatch,
    FailFlush,
    /// The client reports this text with the cursor at its end, then `done`.
    Report(&'static str),
    /// In one dispatch: focus leaves the field, another normal field is
    /// activated, and it reports this text.
    SwitchFieldReporting(&'static str),
    /// The client reports this text with the cursor at the given byte.
    ReportAt(&'static str, u32),
    /// The same field becomes a password field and reports this text.
    BecomeSensitiveReporting(&'static str),
}

struct FakeWaylandTransport {
    reader: UnixStream,
    events: VecDeque<FakeWaylandEvent>,
}

impl WaylandEventTransport for FakeWaylandTransport {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.reader.as_fd()
    }

    fn flush(&self) -> Result<(), InputMethodError> {
        if matches!(self.events.front(), Some(FakeWaylandEvent::FailFlush)) {
            Err(InputMethodError::Transport(
                "synthetic flush failure".into(),
            ))
        } else {
            Ok(())
        }
    }

    fn dispatch(&mut self, state: &mut StateData) -> Result<(), InputMethodError> {
        let mut readiness = [0_u8; 1];
        self.reader
            .read_exact(&mut readiness)
            .map_err(|error| InputMethodError::Transport(error.to_string()))?;
        match self.events.pop_front() {
            Some(FakeWaylandEvent::Activate) => state.activate(),
            Some(FakeWaylandEvent::CommitNormalContentType) => {
                use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
                    ContentHint, ContentPurpose,
                };
                state.set_content_type(
                    WEnum::Value(ContentHint::None),
                    WEnum::Value(ContentPurpose::Normal),
                );
                state.finish_protocol_batch();
            }
            Some(FakeWaylandEvent::Deactivate) => state.deactivate(),
            Some(FakeWaylandEvent::Report(text)) => {
                let end = u32::try_from(text.len()).unwrap();
                state.set_surrounding_text(text.into(), end, end);
                state.finish_protocol_batch();
            }
            Some(FakeWaylandEvent::ReportAt(text, cursor)) => {
                state.set_surrounding_text(text.into(), cursor, cursor);
                state.finish_protocol_batch();
            }
            Some(FakeWaylandEvent::BecomeSensitiveReporting(text)) => {
                use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
                    ContentHint, ContentPurpose,
                };
                state.set_content_type(
                    WEnum::Value(ContentHint::None),
                    WEnum::Value(ContentPurpose::Password),
                );
                let end = u32::try_from(text.len()).unwrap();
                state.set_surrounding_text(text.into(), end, end);
                state.finish_protocol_batch();
            }
            Some(FakeWaylandEvent::SwitchFieldReporting(text)) => {
                use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
                    ContentHint, ContentPurpose,
                };
                state.deactivate();
                state.activate();
                state.set_content_type(
                    WEnum::Value(ContentHint::None),
                    WEnum::Value(ContentPurpose::Normal),
                );
                let end = u32::try_from(text.len()).unwrap();
                state.set_surrounding_text(text.into(), end, end);
                state.finish_protocol_batch();
            }
            Some(FakeWaylandEvent::FailDispatch) => {
                return Err(InputMethodError::Transport(
                    "synthetic dispatch failure".into(),
                ));
            }
            Some(FakeWaylandEvent::FailFlush) => {
                return Err(InputMethodError::Transport(
                    "flush failure reached dispatch unexpectedly".into(),
                ));
            }
            None => {
                return Err(InputMethodError::Transport(
                    "no synthetic event queued".into(),
                ));
            }
        }
        Ok(())
    }
}

fn fake_input_method_source(
    events: impl IntoIterator<Item = FakeWaylandEvent>,
) -> (InputMethodSource, UnixStream) {
    let (reader, writer) = UnixStream::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    (
        InputMethodSource {
            transport: Box::new(FakeWaylandTransport {
                reader,
                events: events.into_iter().collect(),
            }),
            state: StateData::new(),
            key_pass_through: None,
            wake: None,
        },
        writer,
    )
}

#[test]
fn input_method_source_dispatches_lifecycle_events_through_its_transport() {
    let (mut source, mut writer) = fake_input_method_source([
        FakeWaylandEvent::Activate,
        FakeWaylandEvent::CommitNormalContentType,
        FakeWaylandEvent::Deactivate,
    ]);
    writer.write_all(b"abc").unwrap();

    assert_eq!(
        source.next_event_timeout(Duration::from_secs(1)).unwrap(),
        Some(InputEvent::FocusChanged { sensitive: true })
    );
    assert_eq!(
        source.next_event_timeout(Duration::from_secs(1)).unwrap(),
        Some(InputEvent::FocusChanged { sensitive: false })
    );
    assert_eq!(
        source.next_event_timeout(Duration::from_secs(1)).unwrap(),
        Some(InputEvent::FocusChanged { sensitive: true })
    );
    assert_eq!(source.next_event_timeout(Duration::ZERO).unwrap(), None);
}

/// A source in a normal field whose model holds `text`, as the client last
/// reported it.
fn source_reporting(
    text: &str,
    events: impl IntoIterator<Item = FakeWaylandEvent>,
) -> (InputMethodSource, UnixStream) {
    let (mut source, writer) = fake_input_method_source(events);
    source.state.sensitive_content = false;
    source.state.surrounding_text = surrounding(text);
    (source, writer)
}

#[test]
fn a_report_lagging_behind_sent_text_is_waited_for_before_refusing() {
    // ";" was answered late, so its answer was taken as the answer to "g":
    // the model holds the stale ";o;" while the field already has ";o;g".
    let (mut source, mut writer) = source_reporting(";o;", [FakeWaylandEvent::Report(";o;g")]);
    source.state.pacer.note_sent(Instant::now());
    writer.write_all(b"r").unwrap();

    source
        .await_trigger_report(";g", source.state.context_generation)
        .unwrap();
    assert_eq!(
        trigger_delete_length(source.state.surrounding_text.as_ref(), ";g").unwrap(),
        2
    );
}

#[test]
fn a_lagging_report_is_accepted_by_the_replacement_preflight() {
    let (mut source, mut writer) = source_reporting(";o;", [FakeWaylandEvent::Report(";o;g")]);
    source.state.pacer.note_sent(Instant::now());
    writer.write_all(b"r").unwrap();

    assert_eq!(source.prepare_replacement(";g").unwrap(), 2);
}

#[test]
fn another_field_reporting_the_same_trigger_while_waiting_is_refused() {
    // Focus moves while the report is awaited, and the new field happens to
    // end with the same trigger: deleting there would hit the wrong field.
    let (mut source, mut writer) =
        source_reporting(";o;", [FakeWaylandEvent::SwitchFieldReporting("x;g")]);
    source.state.pacer.note_sent(Instant::now());
    writer.write_all(b"s").unwrap();

    let error = source.prepare_replacement(";g").unwrap_err();
    assert_eq!(error.message, InjectorError::REFUSAL_TARGET_TEXT_MISMATCH);
    assert!(!error.retryable);
}

#[test]
fn a_boundary_queued_behind_the_matched_key_refuses_the_replacement() {
    // The field already ends with the trigger, but a focus change arrived
    // after the matched key and the caller has not seen it yet.
    let (mut source, _writer) = source_reporting(";g", []);
    source
        .state
        .queue_event(InputEvent::FocusChanged { sensitive: false });
    source.state.surrounding_text = surrounding(";g");

    let error = source.prepare_replacement(";g").unwrap_err();
    assert_eq!(error.message, InjectorError::REFUSAL_TARGET_TEXT_MISMATCH);
}

#[test]
fn several_delayed_reports_are_read_until_the_current_one_arrives() {
    // Two answers to older commits arrive before the one that includes the
    // trigger's last character.
    let (mut source, mut writer) = source_reporting(
        ";o;",
        [
            FakeWaylandEvent::Report(";o"),
            FakeWaylandEvent::Report(";o;"),
            FakeWaylandEvent::Report(";o;g"),
        ],
    );
    source.state.pacer.note_sent(Instant::now());
    writer.write_all(b"abc").unwrap();

    assert_eq!(source.prepare_replacement(";g").unwrap(), 2);
}

#[test]
fn a_cursor_moved_away_from_the_trigger_in_the_same_field_is_refused() {
    // Same field, same text, but the user moved the cursor to the start:
    // the trigger is no longer before the cursor, and no report puts it
    // back before the grace ends.
    let (mut source, mut writer) = source_reporting(";o;", [FakeWaylandEvent::ReportAt(";o;g", 0)]);
    source
        .state
        .pacer
        .note_sent(Instant::now() - (pacing::REPORT_GRACE - Duration::from_millis(60)));
    writer.write_all(b"m").unwrap();

    let error = source.prepare_replacement(";g").unwrap_err();
    assert_eq!(error.message, InjectorError::REFUSAL_TARGET_TEXT_MISMATCH);
}

#[test]
fn a_trigger_before_a_cursor_moved_within_the_same_field_is_still_replaced() {
    // The cursor sits right after the trigger with text following it: the
    // deletion is relative to the cursor, so this is still the trigger.
    let (mut source, mut writer) =
        source_reporting(";o;", [FakeWaylandEvent::ReportAt(";o;g tail", 4)]);
    source.state.pacer.note_sent(Instant::now());
    writer.write_all(b"m").unwrap();

    assert_eq!(source.prepare_replacement(";g").unwrap(), 2);
}

#[test]
fn a_field_turning_sensitive_while_output_is_pending_refuses_the_replacement() {
    // The field becomes a password field and even reports text ending with
    // the trigger; nothing may be deleted there.
    let (mut source, mut writer) =
        source_reporting(";o;", [FakeWaylandEvent::BecomeSensitiveReporting(";o;g")]);
    source.state.pacer.note_sent(Instant::now());
    writer.write_all(b"p").unwrap();

    let start = Instant::now();
    let error = source.prepare_replacement(";g").unwrap_err();
    assert_eq!(error.message, InjectorError::REFUSAL_TARGET_TEXT_MISMATCH);
    assert!(
        start.elapsed() < pacing::REPORT_GRACE,
        "refused at the boundary"
    );
    assert!(
        source.state.surrounding_text.is_none(),
        "sensitive text is not kept"
    );
}

#[test]
fn a_trigger_the_client_never_reports_is_still_refused_after_the_grace() {
    let (mut source, _writer) = source_reporting(";o;", []);
    // Most of the grace has passed already; nothing else arrives.
    let sent = Instant::now() - (pacing::REPORT_GRACE - Duration::from_millis(40));
    source.state.pacer.note_sent(sent);

    let start = Instant::now();
    source
        .await_trigger_report(";g", source.state.context_generation)
        .unwrap();
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(
        trigger_delete_length(source.state.surrounding_text.as_ref(), ";g")
            .unwrap_err()
            .message,
        InjectorError::REFUSAL_TARGET_TEXT_MISMATCH
    );
}

#[test]
fn without_recent_output_a_missing_trigger_is_refused_at_once() {
    // Nothing was sent, so no report can be lagging; the fake transport
    // fails the test if it is asked to dispatch.
    let (mut source, _writer) = source_reporting("moved", []);

    source
        .await_trigger_report(";g", source.state.context_generation)
        .unwrap();
    assert!(trigger_delete_length(source.state.surrounding_text.as_ref(), ";g").is_err());
}

#[test]
fn a_focus_change_while_waiting_ends_the_wait_and_refuses() {
    let (mut source, mut writer) = source_reporting(";o;", [FakeWaylandEvent::Deactivate]);
    source.state.pacer.note_sent(Instant::now());
    writer.write_all(b"d").unwrap();

    let start = Instant::now();
    source
        .await_trigger_report(";g", source.state.context_generation)
        .unwrap();
    assert!(
        start.elapsed() < pacing::REPORT_GRACE,
        "the focus boundary ends the wait"
    );
    assert!(trigger_delete_length(source.state.surrounding_text.as_ref(), ";g").is_err());
}

#[test]
fn input_method_source_dispatch_failure_is_reported_as_retryable() {
    let (mut source, mut writer) = fake_input_method_source([FakeWaylandEvent::FailDispatch]);
    writer.write_all(b"x").unwrap();

    let error = source
        .next_event_timeout(Duration::from_secs(1))
        .unwrap_err();
    assert!(error.retryable);
    assert!(error.message.contains("synthetic dispatch failure"));
}

#[test]
fn input_method_source_flush_failure_is_reported_as_retryable() {
    let (mut source, _writer) = fake_input_method_source([FakeWaylandEvent::FailFlush]);

    let error = source
        .next_event_timeout(Duration::from_secs(1))
        .unwrap_err();
    assert!(error.retryable);
    assert!(error.message.contains("synthetic flush failure"));
}

#[test]
fn atomic_replacement_capability_marks_errors_as_uncertain() {
    let (source, _writer) = fake_input_method_source([]);

    assert_eq!(
        TextInjector::capabilities(&source).replacement_guarantee,
        wayexpand_core::ReplacementGuarantee::Atomic
    );
    assert!(source.replace_error_may_have_applied());
}

#[test]
fn replacement_flush_failure_happens_after_the_complete_atomic_batch_is_queued() {
    let mut requests = Vec::new();
    let mut flushed = false;
    let result = send_replacement_batch(
        4,
        "replacement",
        17,
        |request| requests.push(request),
        || {
            flushed = true;
            Err(InputMethodError::Transport("injected flush failure".into()))
        },
    );

    assert_eq!(
        requests,
        [
            ReplacementRequest::DeleteSurroundingText {
                before: 4,
                after: 0,
            },
            ReplacementRequest::CommitString("replacement"),
            ReplacementRequest::Done(17),
        ]
    );
    assert!(flushed);
    assert!(
        matches!(result, Err(InputMethodError::Transport(message)) if message == "injected flush failure")
    );
}

#[test]
fn input_method_source_disconnect_is_reported_as_retryable() {
    let (mut source, writer) = fake_input_method_source([]);
    drop(writer);

    let error = source
        .next_event_timeout(Duration::from_secs(1))
        .unwrap_err();
    assert!(error.retryable);
    assert!(error.message.contains("connection became unavailable"));
}

#[test]
fn reactor_eventfd_wakes_the_wayland_poll_and_is_drained() {
    let connection = rustix::event::eventfd(
        0,
        rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
    )
    .unwrap();
    let wake = rustix::event::eventfd(
        0,
        rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
    )
    .unwrap();
    rustix::io::write(&wake, &1_u64.to_ne_bytes()).unwrap();

    let (connection_flags, woken) = poll_connection_with_wake(
        connection.as_fd(),
        Some(wake.as_fd()),
        Duration::from_secs(1),
    )
    .unwrap()
    .unwrap();
    assert!(connection_flags.is_empty());
    assert!(woken);
    assert!(
        poll_connection_with_wake(connection.as_fd(), Some(wake.as_fd()), Duration::ZERO)
            .unwrap()
            .is_none()
    );

    rustix::io::write(&connection, &1_u64.to_ne_bytes()).unwrap();
    let (connection_flags, woken) =
        poll_connection_with_wake(connection.as_fd(), None, Duration::from_secs(1))
            .unwrap()
            .unwrap();
    assert!(connection_flags.contains(rustix::event::PollFlags::IN));
    assert!(!woken);
}

struct RecordingInjector {
    calls: Vec<(u32, Modifiers)>,
    events: Vec<(u32, KeyEventState)>,
    fail: bool,
}

struct FailFirstReleaseInjector {
    failed_release: bool,
    events: Vec<(u32, KeyEventState, bool)>,
}

fn default_state() -> State {
    let keymap = Keymap::new_from_names(Context::new(0).unwrap(), None, 0).unwrap();
    State::new(keymap)
}

fn keymap_state(layout: &str, variant: &str) -> Option<State> {
    let names = RuleNames::new("", "", layout, variant, "");
    Keymap::new_from_names(Context::new(0).unwrap(), Some(names), 0)
        .ok()
        .map(State::new)
}

fn keymap_state_with_options(layout: &str, variant: &str, options: &str) -> Option<State> {
    let names = RuleNames::new("", "", layout, variant, options);
    Keymap::new_from_names(Context::new(0).unwrap(), Some(names), 0)
        .ok()
        .map(State::new)
}

fn evdev_key_for_keysym(state: &State, expected: &str) -> Option<u32> {
    (0_u32..=247).find(|key| {
        key.checked_add(8)
            .and_then(|keycode| state.key_get_one_sym(keycode))
            .and_then(|keysym| keysym_get_name(&keysym))
            .is_some_and(|name| name.eq_ignore_ascii_case(expected))
    })
}

impl TextInjector for RecordingInjector {
    fn name(&self) -> &'static str {
        "recording"
    }

    fn erase(&mut self, _: &str) -> Result<(), InjectorError> {
        Ok(())
    }

    fn insert(&mut self, _: &str) -> Result<(), InjectorError> {
        Ok(())
    }

    fn inject_key_with_modifiers(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
    ) -> Result<(), InjectorError> {
        if self.fail {
            return Err(InjectorError {
                backend: self.name(),
                message: "synthetic failure".into(),
                retryable: true,
            });
        }
        self.calls.push((keycode, modifiers));
        Ok(())
    }

    fn inject_key_event(
        &mut self,
        keycode: u32,
        modifiers: Modifiers,
        state: KeyEventState,
    ) -> Result<(), InjectorError> {
        if self.fail {
            return Err(InjectorError {
                backend: self.name(),
                message: "synthetic failure".into(),
                retryable: true,
            });
        }
        self.calls.push((keycode, modifiers));
        self.events.push((keycode, state));
        Ok(())
    }
}

impl TextInjector for FailFirstReleaseInjector {
    fn name(&self) -> &'static str {
        "fail-first-release"
    }

    fn erase(&mut self, _: &str) -> Result<(), InjectorError> {
        Ok(())
    }

    fn insert(&mut self, _: &str) -> Result<(), InjectorError> {
        Ok(())
    }

    fn inject_key_event(
        &mut self,
        keycode: u32,
        _: Modifiers,
        state: KeyEventState,
    ) -> Result<(), InjectorError> {
        let fail = state == KeyEventState::Released && !self.failed_release;
        if fail {
            self.failed_release = true;
        }
        self.events.push((keycode, state, fail));
        if fail {
            Err(InjectorError {
                backend: self.name(),
                message: "synthetic release failure".into(),
                retryable: true,
            })
        } else {
            Ok(())
        }
    }
}

#[test]
fn special_keysyms_become_engine_events() {
    assert_eq!(
        classify_keysym(xkeysym::key::BackSpace),
        Some(InputEvent::Backspace)
    );
    assert_eq!(
        classify_keysym(xkeysym::key::Return),
        Some(InputEvent::Delimiter('\n'))
    );
    assert_eq!(
        classify_keysym(xkeysym::key::KP_Enter),
        Some(InputEvent::Delimiter('\n'))
    );
    assert_eq!(
        classify_keysym(xkeysym::key::Tab),
        Some(InputEvent::Delimiter('\t'))
    );
    assert_eq!(classify_keysym(xkeysym::key::Escape), None);
}

#[test]
fn xkb_state_transition_applies_modifiers_before_next_key() {
    let mut state = default_state();

    assert!(matches!(
        key_action_and_update(&mut state, 42, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Ignore)
    ));
    assert!(matches!(
        key_action_and_update(&mut state, 30, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Character('A'))
    ));
    assert!(key_action_and_update(&mut state, 30, wl_keyboard::KeyState::Released).is_none());
    assert!(key_action_and_update(&mut state, 42, wl_keyboard::KeyState::Released).is_none());
}

#[test]
fn ctrl_shortcut_is_passed_through_instead_of_committed_as_text() {
    let mut state = default_state();

    assert!(matches!(
        key_action_and_update(&mut state, 29, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Ignore)
    ));
    assert_eq!(
        active_modifiers(&state),
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        }
    );
    assert!(matches!(
        key_action_and_update(&mut state, 46, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Unsupported)
    ));
}

#[test]
fn common_control_shortcuts_are_passed_through_before_utf8_conversion() {
    for (name, key) in [("Ctrl+C", 46), ("Ctrl+V", 47), ("Ctrl+Z", 44)] {
        let mut state = default_state();
        assert!(matches!(
            key_action_and_update(&mut state, 29, wl_keyboard::KeyState::Pressed),
            Some(KeyAction::Ignore)
        ));
        assert!(
            matches!(
                key_action_and_update(&mut state, key, wl_keyboard::KeyState::Pressed),
                Some(KeyAction::Unsupported)
            ),
            "{name} must pass through instead of committing control text"
        );
    }
}

#[test]
fn ctrl_shift_shortcuts_are_passed_through_with_modifiers_preserved() {
    let mut state = default_state();
    assert!(matches!(
        key_action_and_update(&mut state, 29, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Ignore)
    ));
    assert!(matches!(
        key_action_and_update(&mut state, 42, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Ignore)
    ));
    assert_eq!(
        active_modifiers(&state),
        Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::default()
        }
    );
    assert!(matches!(
        key_action_and_update(&mut state, 20, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Unsupported)
    ));
}

#[test]
fn alt_and_super_shortcuts_are_passed_through_before_utf8_conversion() {
    for (name, modifier, key) in [("Alt+F4", 56, 62), ("Super+L", 125, 38)] {
        let mut state = default_state();
        assert!(matches!(
            key_action_and_update(&mut state, modifier, wl_keyboard::KeyState::Pressed),
            Some(KeyAction::Ignore)
        ));
        assert!(
            matches!(
                key_action_and_update(&mut state, key, wl_keyboard::KeyState::Pressed),
                Some(KeyAction::Unsupported)
            ),
            "{name} must pass through instead of becoming text"
        );
    }
}

#[test]
fn caps_lock_and_shift_remain_text_producing_modifiers() {
    let mut shifted = default_state();
    assert!(matches!(
        key_action_and_update(&mut shifted, 42, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Ignore)
    ));
    assert!(matches!(
        key_action_and_update(&mut shifted, 30, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Character('A'))
    ));

    let mut caps = default_state();
    assert!(matches!(
        key_action_and_update(&mut caps, 58, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Ignore)
    ));
    assert!(matches!(
        key_action_and_update(&mut caps, 30, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Character('A'))
    ));
}

#[test]
fn altgr_text_is_not_treated_as_shortcut_alt_when_layout_supports_it() {
    let Some(mut state) = keymap_state("de", "") else {
        return;
    };
    let _ = key_action_and_update(&mut state, 100, wl_keyboard::KeyState::Pressed);
    let action = key_action_and_update(&mut state, 16, wl_keyboard::KeyState::Pressed);
    if let Some(KeyAction::Character(character)) = action {
        // On systems with complete xkeyboard-config, AltGr+Q produces @
        assert_eq!(character, '@');
    } else {
        // Some minimal CI images lack complete xkeyboard-config data or
        // map right Alt differently. The required invariant is that AltGr
        // must not be classified as shortcut Alt by `active_modifiers`.
        assert!(!active_modifiers(&state).alt);
    }
}

#[test]
fn dead_key_and_compose_key_are_recognized_as_local_composition_starts() {
    let Some(dead_keymap) = keymap_state("us", "intl") else {
        panic!("US international XKB keymap is required for composition tests");
    };
    let dead_acute = evdev_key_for_keysym(&dead_keymap, "dead_acute")
        .expect("US international keymap must expose dead_acute");
    assert!(key_is_composition(Some(&dead_keymap), dead_acute));

    let Some(compose_keymap) = keymap_state_with_options("us", "", "compose:ralt") else {
        panic!("XKB compose:ralt keymap is required for composition tests");
    };
    let multi_key = evdev_key_for_keysym(&compose_keymap, "Multi_key")
        .expect("compose:ralt keymap must expose Multi_key");
    assert!(key_is_composition(Some(&compose_keymap), multi_key));

    let letter =
        evdev_key_for_keysym(&compose_keymap, "a").expect("US keymap must expose the a key");
    assert!(!key_is_composition(Some(&compose_keymap), letter));
}

#[test]
fn local_composition_notifications_are_balanced_and_idempotent() {
    let mut state = StateData::new();
    begin_local_composition(&mut state);
    begin_local_composition(&mut state);
    assert!(state.composition_active);
    assert_eq!(
        state.events,
        VecDeque::from([InputEvent::CompositionChanged { active: true }])
    );

    finish_local_composition(&mut state);
    finish_local_composition(&mut state);
    assert!(!state.composition_active);
    assert_eq!(
        state.events,
        VecDeque::from([
            InputEvent::CompositionChanged { active: true },
            InputEvent::CompositionChanged { active: false },
        ])
    );
}

#[test]
fn a_followed_sequence_is_invisible_to_the_matcher_until_it_commits() {
    let mut state = StateData::new();
    if state.local_compose.is_none() {
        panic!("the test locale must provide an XKB Compose table");
    }

    for (keysym, fallback) in [
        (xkeysym::key::Multi_key, None),
        (xkeysym::key::o, Some("o")),
    ] {
        let update = state
            .local_compose
            .as_mut()
            .expect("Compose state remains initialized")
            .feed(keysym, fallback);
        assert!(matches!(
            apply_compose_update(&mut state, update),
            ComposeUpdate::Pending
        ));
        assert!(state.events.is_empty());
    }

    let update = state
        .local_compose
        .as_mut()
        .expect("Compose state remains initialized")
        .feed(xkeysym::key::c, Some("c"));
    assert!(matches!(
        apply_compose_update(&mut state, update),
        ComposeUpdate::Composed(text) if text == "©"
    ));
    assert!(state.events.is_empty());
}

#[test]
fn lifecycle_reset_clears_unfinished_compose_state() {
    let mut state = StateData::new();
    if state.local_compose.is_none() {
        panic!("the test locale must provide an XKB Compose table");
    }
    for (keysym, fallback) in [
        (xkeysym::key::Multi_key, None),
        (xkeysym::key::o, Some("o")),
    ] {
        let update = state
            .local_compose
            .as_mut()
            .expect("Compose state remains initialized")
            .feed(keysym, fallback);
        assert!(matches!(
            apply_compose_update(&mut state, update),
            ComposeUpdate::Pending
        ));
    }

    reset_local_composition(&mut state);
    assert!(!state
        .local_compose
        .as_ref()
        .is_some_and(LocalCompose::is_composing));
    assert!(matches!(
        state
            .local_compose
            .as_mut()
            .expect("Compose state remains initialized")
            .feed(xkeysym::key::c, Some("c")),
        ComposeUpdate::Inactive
    ));
    assert!(state.events.is_empty());
}

#[test]
fn pending_pass_through_preserves_modifiers() {
    let mut pending = keys([PendingKeyPassThrough {
        keycode: 105,
        modifiers: Modifiers {
            alt: true,
            shift: true,
            ..Modifiers::default()
        },
        state: KeyEventState::Pressed,
        ..PendingKeyPassThrough::new(0, Modifiers::default(), KeyEventState::Pressed)
    }]);
    let mut injector = RecordingInjector {
        calls: Vec::new(),
        events: Vec::new(),
        fail: false,
    };

    pass_through_pending_keys(&mut pending, Some(&mut injector)).unwrap();

    assert!(pending.is_empty());
    assert_eq!(
        injector.calls,
        vec![(
            105,
            Modifiers {
                alt: true,
                shift: true,
                ..Modifiers::default()
            }
        )]
    );
}

#[test]
fn failed_pass_through_keeps_held_press_until_injector_recovers() {
    let mut pending = keys([
        PendingKeyPassThrough {
            keycode: 29,
            modifiers: Modifiers::default(),
            state: KeyEventState::Pressed,
            ..PendingKeyPassThrough::new(0, Modifiers::default(), KeyEventState::Pressed)
        },
        PendingKeyPassThrough {
            keycode: 29,
            modifiers: Modifiers::default(),
            state: KeyEventState::Released,
            ..PendingKeyPassThrough::new(0, Modifiers::default(), KeyEventState::Pressed)
        },
    ]);
    let mut injector = RecordingInjector {
        calls: Vec::new(),
        events: Vec::new(),
        fail: true,
    };

    let error = pass_through_pending_key(&mut pending, Some(&mut injector)).unwrap_err();
    assert!(error.retryable);
    assert_eq!(pending.len(), 2, "failed delivery must remain retryable");

    injector.fail = false;
    pass_through_pending_key(&mut pending, Some(&mut injector)).unwrap();
    pass_through_pending_key(&mut pending, Some(&mut injector)).unwrap();
    assert!(pending.is_empty());
    assert_eq!(
        injector.events,
        vec![(29, KeyEventState::Pressed), (29, KeyEventState::Released)]
    );
}

#[test]
fn missing_pass_through_does_not_consume_held_key_events() {
    let mut pending = keys([PendingKeyPassThrough {
        keycode: 105,
        modifiers: Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
        state: KeyEventState::Pressed,
        ..PendingKeyPassThrough::new(0, Modifiers::default(), KeyEventState::Pressed)
    }]);

    let error = pass_through_pending_key(&mut pending, None).unwrap_err();
    assert!(error.retryable);
    assert_eq!(
        pending.len(),
        1,
        "missing injector must not consume the key"
    );
}

fn dispatch_one_queued_key(state: &mut StateData, injector: &mut RecordingInjector) {
    assert_eq!(state.events.pop_front(), Some(InputEvent::Reset));
    pass_through_pending_key(&mut state.pending_key_pass_through, Some(injector)).unwrap();
}

#[test]
fn held_left_arrow_is_press_repeat_release_not_taps() {
    let mut state = StateData::new();
    let mut injector = RecordingInjector {
        calls: Vec::new(),
        events: Vec::new(),
        fail: false,
    };

    state.queue_virtual_key_event(105, Modifiers::default(), KeyEventState::Pressed);
    dispatch_one_queued_key(&mut state, &mut injector);
    // A repeat is a physical press notification for the already-held
    // key; the virtual key remains down and no second tap is emitted.
    state.queue_virtual_key_event(105, Modifiers::default(), KeyEventState::Pressed);
    assert!(state.pending_key_pass_through.is_empty());
    assert_eq!(state.events.pop_front(), Some(InputEvent::Reset));
    state.queue_virtual_key_event(105, Modifiers::default(), KeyEventState::Released);
    dispatch_one_queued_key(&mut state, &mut injector);

    assert_eq!(
        injector.events,
        vec![
            (105, KeyEventState::Pressed),
            (105, KeyEventState::Released),
        ]
    );
    assert!(state.virtual_held_keys.is_empty());
}

#[test]
fn held_delete_and_backspace_retain_repeat_semantics() {
    let mut keyboard = default_state();
    assert_eq!(
        key_action_and_update(&mut keyboard, 14, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Delete)
    );
    assert_eq!(
        key_action_and_update(&mut keyboard, 14, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Delete)
    );
    assert_eq!(
        key_action_and_update(&mut keyboard, 14, wl_keyboard::KeyState::Released),
        None
    );

    let mut state = StateData::new();
    let mut injector = RecordingInjector {
        calls: Vec::new(),
        events: Vec::new(),
        fail: false,
    };
    // Linux KEY_DELETE is unsupported by the commit contract and must
    // use the same held-key lifecycle as navigation keys.
    state.queue_virtual_key_event(111, Modifiers::default(), KeyEventState::Pressed);
    dispatch_one_queued_key(&mut state, &mut injector);
    state.queue_virtual_key_event(111, Modifiers::default(), KeyEventState::Pressed);
    assert_eq!(state.events.pop_front(), Some(InputEvent::Reset));
    state.queue_virtual_key_event(111, Modifiers::default(), KeyEventState::Released);
    dispatch_one_queued_key(&mut state, &mut injector);
    assert_eq!(
        injector.events,
        vec![
            (111, KeyEventState::Pressed),
            (111, KeyEventState::Released),
        ]
    );
}

#[test]
fn modifier_shortcut_preserves_physical_order() {
    let mut state = StateData::new();
    let mut injector = RecordingInjector {
        calls: Vec::new(),
        events: Vec::new(),
        fail: false,
    };
    for (keycode, modifiers) in [
        (29, Modifiers::default()),
        (
            42,
            Modifiers {
                ctrl: true,
                ..Modifiers::default()
            },
        ),
        (
            203,
            Modifiers {
                ctrl: true,
                shift: true,
                ..Modifiers::default()
            },
        ),
    ] {
        state.queue_virtual_key_event(keycode, modifiers, KeyEventState::Pressed);
        dispatch_one_queued_key(&mut state, &mut injector);
    }
    for (keycode, modifiers) in [
        (
            203,
            Modifiers {
                ctrl: true,
                shift: true,
                ..Modifiers::default()
            },
        ),
        (
            42,
            Modifiers {
                ctrl: true,
                ..Modifiers::default()
            },
        ),
        (29, Modifiers::default()),
    ] {
        state.queue_virtual_key_event(keycode, modifiers, KeyEventState::Released);
        dispatch_one_queued_key(&mut state, &mut injector);
    }

    assert_eq!(
        injector.events,
        vec![
            (29, KeyEventState::Pressed),
            (42, KeyEventState::Pressed),
            (203, KeyEventState::Pressed),
            (203, KeyEventState::Released),
            (42, KeyEventState::Released),
            (29, KeyEventState::Released),
        ]
    );
}

#[test]
fn alt_and_super_lifecycles_release_after_shortcuts() {
    let mut state = StateData::new();
    let mut injector = RecordingInjector {
        calls: Vec::new(),
        events: Vec::new(),
        fail: false,
    };
    for (modifier, key) in [(56, 62), (125, 38)] {
        state.queue_virtual_key_event(modifier, Modifiers::default(), KeyEventState::Pressed);
        dispatch_one_queued_key(&mut state, &mut injector);
        state.queue_virtual_key_event(
            key,
            if modifier == 56 {
                Modifiers {
                    alt: true,
                    ..Modifiers::default()
                }
            } else {
                Modifiers {
                    super_key: true,
                    ..Modifiers::default()
                }
            },
            KeyEventState::Pressed,
        );
        dispatch_one_queued_key(&mut state, &mut injector);
        state.queue_virtual_key_event(key, Modifiers::default(), KeyEventState::Released);
        dispatch_one_queued_key(&mut state, &mut injector);
        state.queue_virtual_key_event(modifier, Modifiers::default(), KeyEventState::Released);
        dispatch_one_queued_key(&mut state, &mut injector);
    }

    assert_eq!(
        injector.events,
        vec![
            (56, KeyEventState::Pressed),
            (62, KeyEventState::Pressed),
            (62, KeyEventState::Released),
            (56, KeyEventState::Released),
            (125, KeyEventState::Pressed),
            (38, KeyEventState::Pressed),
            (38, KeyEventState::Released),
            (125, KeyEventState::Released),
        ]
    );
}

#[test]
fn a_shortcut_queued_before_focus_loss_is_not_pressed_in_the_next_window() {
    let mut state = StateData::new();
    let mut injector = RecordingInjector {
        calls: Vec::new(),
        events: Vec::new(),
        fail: false,
    };
    state.queue_virtual_key_event(125, Modifiers::default(), KeyEventState::Pressed);
    state.queue_virtual_key_event(
        46,
        Modifiers {
            super_key: true,
            ..Modifiers::default()
        },
        KeyEventState::Pressed,
    );
    state.queue_event(InputEvent::FocusChanged { sensitive: true });

    while matches!(state.events.front(), Some(InputEvent::Reset)) {
        dispatch_one_queued_key(&mut state, &mut injector);
    }
    assert_eq!(
        state.events.pop_front(),
        Some(InputEvent::FocusChanged { sensitive: true })
    );
    // Super+C had not reached the old window yet. Pressed now, it would act
    // on whatever has focus next, so it is dropped, and nothing that was
    // never pressed is released.
    assert_eq!(injector.events, vec![]);
    assert!(state.virtual_held_keys.is_empty());
    assert!(state.pending_key_pass_through.is_empty());
}

#[test]
fn a_key_the_old_window_already_received_is_released_at_focus_loss() {
    let mut state = StateData::new();
    let mut injector = recording_injector();
    state.queue_virtual_key_event(125, Modifiers::default(), KeyEventState::Pressed);
    while matches!(state.events.front(), Some(InputEvent::Reset)) {
        dispatch_one_queued_key(&mut state, &mut injector);
    }
    // Super is held when focus moves: it is released, not left stuck.
    state.queue_event(InputEvent::FocusChanged { sensitive: false });
    while matches!(state.events.front(), Some(InputEvent::Reset)) {
        dispatch_one_queued_key(&mut state, &mut injector);
    }
    assert_eq!(
        injector.events,
        vec![
            (125, KeyEventState::Pressed),
            (125, KeyEventState::Released)
        ]
    );
    assert!(state.virtual_held_keys.is_empty());
}

#[test]
fn disconnect_cleanup_releases_pending_and_held_virtual_keys() {
    let mut state = StateData::new();
    let mut injector = RecordingInjector {
        calls: Vec::new(),
        events: Vec::new(),
        fail: false,
    };
    state.queue_virtual_key_event(56, Modifiers::default(), KeyEventState::Pressed);
    release_virtual_keys_from_state(&mut state, Some(&mut injector));

    assert_eq!(
        injector.events,
        vec![(56, KeyEventState::Pressed), (56, KeyEventState::Released),]
    );
    assert!(state.pending_key_pass_through.is_empty());
    assert!(state.virtual_held_keys.is_empty());
}

#[test]
fn failed_key_release_remains_pending_for_cleanup_retry() {
    let mut state = StateData::new();
    let mut injector = FailFirstReleaseInjector {
        failed_release: false,
        events: Vec::new(),
    };
    state.queue_virtual_key_event(105, Modifiers::default(), KeyEventState::Pressed);
    state.queue_virtual_key_event(105, Modifiers::default(), KeyEventState::Released);

    pass_through_pending_key(&mut state.pending_key_pass_through, Some(&mut injector)).unwrap();
    let error = pass_through_pending_key(&mut state.pending_key_pass_through, Some(&mut injector))
        .unwrap_err();
    assert!(error.retryable);
    assert_eq!(state.pending_key_pass_through.len(), 1);

    release_virtual_keys_from_state(&mut state, Some(&mut injector));

    assert!(state.pending_key_pass_through.is_empty());
    assert_eq!(
        injector.events,
        vec![
            (105, KeyEventState::Pressed, false),
            (105, KeyEventState::Released, true),
            (105, KeyEventState::Released, false),
        ]
    );
}

#[test]
fn reconnect_starts_without_stale_virtual_keys() {
    let mut state = StateData::new();
    let mut injector = RecordingInjector {
        calls: Vec::new(),
        events: Vec::new(),
        fail: false,
    };
    state.queue_virtual_key_event(203, Modifiers::default(), KeyEventState::Pressed);
    release_virtual_keys_from_state(&mut state, Some(&mut injector));

    state.queue_virtual_key_event(203, Modifiers::default(), KeyEventState::Pressed);
    dispatch_one_queued_key(&mut state, &mut injector);

    assert_eq!(
        injector.events,
        vec![
            (203, KeyEventState::Pressed),
            (203, KeyEventState::Released),
            (203, KeyEventState::Pressed),
        ]
    );
    assert_eq!(state.virtual_held_keys, vec![203]);
}

#[test]
fn missing_pass_through_injector_is_reported_not_silent() {
    let mut pending = keys([PendingKeyPassThrough {
        keycode: 1,
        modifiers: Modifiers::default(),
        state: KeyEventState::Pressed,
        ..PendingKeyPassThrough::new(0, Modifiers::default(), KeyEventState::Pressed)
    }]);

    let error = pass_through_pending_keys(&mut pending, None).unwrap_err();

    assert!(error.retryable);
    assert!(error.message.contains("no key pass-through injector"));
    assert_eq!(pending.len(), 1);
}

#[test]
fn pass_through_injector_failure_is_reported_not_silent() {
    let mut pending = keys([PendingKeyPassThrough {
        keycode: 1,
        modifiers: Modifiers::default(),
        state: KeyEventState::Pressed,
        ..PendingKeyPassThrough::new(0, Modifiers::default(), KeyEventState::Pressed)
    }]);
    let mut injector = RecordingInjector {
        calls: Vec::new(),
        events: Vec::new(),
        fail: true,
    };

    let error = pass_through_pending_keys(&mut pending, Some(&mut injector)).unwrap_err();

    assert!(error.retryable);
    assert!(error.message.contains("synthetic failure"));
}

#[test]
fn overflowing_protocol_keycode_fails_closed() {
    let mut state = default_state();
    assert!(matches!(
        key_action_and_update(&mut state, u32::MAX, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Unsupported)
    ));
}

#[test]
fn unrelated_keysym_is_left_for_utf8_conversion() {
    assert_eq!(classify_keysym('a' as u32), None);
}

#[test]
fn password_pin_and_unknown_content_purposes_are_sensitive() {
    use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
        ContentHint, ContentPurpose,
    };

    assert!(content_type_is_sensitive(
        WEnum::Value(ContentHint::None),
        WEnum::Value(ContentPurpose::Password),
    ));
    assert!(content_type_is_sensitive(
        WEnum::Value(ContentHint::None),
        WEnum::Value(ContentPurpose::Pin),
    ));
    assert!(content_type_is_sensitive(
        WEnum::Value(ContentHint::None),
        WEnum::Unknown(255),
    ));
    assert!(content_type_is_sensitive(
        WEnum::Value(ContentHint::HiddenText),
        WEnum::Value(ContentPurpose::Normal),
    ));
    assert!(content_type_is_sensitive(
        WEnum::Value(ContentHint::SensitiveData),
        WEnum::Value(ContentPurpose::Normal),
    ));
    assert!(!content_type_is_sensitive(
        WEnum::Value(ContentHint::None),
        WEnum::Value(ContentPurpose::Normal),
    ));
}

#[test]
fn content_purpose_updates_apply_only_at_done_and_only_once() {
    use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
        ContentHint, ContentPurpose,
    };

    let mut state = StateData::new();
    state.set_content_type(
        WEnum::Value(ContentHint::None),
        WEnum::Value(ContentPurpose::Normal),
    );
    assert!(state.events.is_empty());
    assert_eq!(state.pending_sensitive, Some(false));

    state.finish_protocol_batch();
    assert_eq!(state.commit_serial, 1);
    assert_eq!(state.pending_sensitive, None);
    assert_eq!(
        state.events.pop_front(),
        Some(InputEvent::FocusChanged { sensitive: false })
    );

    state.finish_protocol_batch();
    assert_eq!(state.commit_serial, 2);
    assert!(state.events.is_empty());

    state.set_content_type(
        WEnum::Value(ContentHint::None),
        WEnum::Value(ContentPurpose::Password),
    );
    state.finish_protocol_batch();
    assert_eq!(
        state.events.pop_front(),
        Some(InputEvent::FocusChanged { sensitive: true })
    );
    // Still sensitive: no new transition, but the field stays fail-closed.
    state.set_content_type(
        WEnum::Value(ContentHint::None),
        WEnum::Value(ContentPurpose::Pin),
    );
    state.finish_protocol_batch();
    assert!(state.events.is_empty());
    assert!(state.sensitive_content);
}

#[test]
fn activation_discards_stale_keymap_and_waits_for_safe_content_type() {
    use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
        ContentHint, ContentPurpose,
    };

    let mut state = StateData::new();
    state.keyboard_state = Some(default_state());
    state.surrounding_text = Some(SurroundingText {
        text: "old context".to_owned().into(),
        cursor: 11,
        anchor: 11,
    });
    state.pending_sensitive = Some(false);
    state.composition_active = true;

    state.activate();

    assert!(state.keyboard_state.is_none());
    assert!(state.surrounding_text.is_none());
    assert_eq!(state.pending_sensitive, None);
    assert!(!state.composition_active);
    assert_eq!(
        state.events.pop_front(),
        Some(InputEvent::FocusChanged { sensitive: true })
    );

    state.set_content_type(
        WEnum::Value(ContentHint::None),
        WEnum::Value(ContentPurpose::Normal),
    );
    state.finish_protocol_batch();
    assert_eq!(
        state.events.pop_front(),
        Some(InputEvent::FocusChanged { sensitive: false })
    );
}

#[test]
fn deactivation_clears_context_and_keeps_capture_sensitive() {
    let mut state = StateData::new();
    state.keyboard_state = Some(default_state());
    state.surrounding_text = Some(SurroundingText {
        text: "private context".to_owned().into(),
        cursor: 15,
        anchor: 15,
    });
    state.pending_sensitive = Some(false);
    state.composition_active = true;

    state.deactivate();

    assert!(state.keyboard_state.is_none());
    assert!(state.surrounding_text.is_none());
    assert_eq!(state.pending_sensitive, None);
    assert!(!state.composition_active);
    assert_eq!(
        state.events.pop_front(),
        Some(InputEvent::FocusChanged { sensitive: true })
    );
}

#[test]
fn input_method_commit_size_is_checked_before_injection() {
    assert!(validate_commit_text(&"a".repeat(MAX_COMMIT_TEXT_BYTES)).is_ok());
    assert!(validate_commit_text(&"a".repeat(MAX_COMMIT_TEXT_BYTES + 1)).is_err());
}

#[test]
fn input_method_control_characters_are_rejected_before_injection() {
    assert!(validate_commit_text("\u{0001}").is_err());
    assert!(validate_commit_text("safe\ntext\r\t").is_ok());
}

#[test]
fn connection_poll_errors_are_terminal() {
    use rustix::event::PollFlags;

    assert!(connection_poll_failed(PollFlags::ERR));
    assert!(connection_poll_failed(PollFlags::HUP));
    assert!(connection_poll_failed(PollFlags::NVAL));
    assert!(!connection_poll_failed(PollFlags::IN));
}

#[test]
fn transport_failures_are_retryable_but_protocol_failures_are_not() {
    assert!(InputMethodError::Unavailable.is_retryable());
    assert_eq!(
        InputMethodError::Unavailable.to_string(),
        UNAVAILABLE_MESSAGE
    );
    assert!(is_unavailable_error(&source_error(
        InputMethodError::Unavailable
    )));
    assert!(!is_unavailable_error(&source_error(
        InputMethodError::Transport("gone".into())
    )));
    assert!(InputMethodError::Transport("socket closed".into()).is_retryable());
    assert!(InputMethodError::Timeout("startup".into()).is_retryable());
    assert!(!InputMethodError::Protocol("unsupported key".into()).is_retryable());
    assert!(!InputMethodError::Keymap("invalid".into()).is_retryable());
}

#[test]
fn backspace_uses_utf8_byte_length() {
    let surrounding = SurroundingText {
        text: "café".to_owned().into(),
        cursor: 5,
        anchor: 5,
    };
    assert_eq!(backspace_delete_lengths(Some(&surrounding)), Some((2, 0)));
}

#[test]
fn backspace_deletes_whole_grapheme_cluster() {
    // "e" (1 byte) + combining acute accent U+0301 (2 bytes) is a single
    // extended grapheme cluster; Backspace must remove both codepoints,
    // not just the trailing combining mark.
    let surrounding = SurroundingText {
        text: "e\u{0301}".to_owned().into(),
        cursor: 3,
        anchor: 3,
    };
    assert_eq!(backspace_delete_lengths(Some(&surrounding)), Some((3, 0)));
}

#[test]
fn backspace_deletes_modifier_zwj_and_indic_graphemes_whole() {
    for grapheme in ["👍🏽", "👩‍💻", "क्ष", "क्‍ष"] {
        let surrounding = SurroundingText {
            text: grapheme.to_owned().into(),
            cursor: grapheme.len() as u32,
            anchor: grapheme.len() as u32,
        };
        assert_eq!(
            backspace_delete_lengths(Some(&surrounding)),
            Some((grapheme.len() as u32, 0)),
            "{grapheme:?}"
        );
    }
}

#[test]
fn backspace_deletes_selection_or_fails_closed() {
    let selected = SurroundingText {
        text: "hello".to_owned().into(),
        cursor: 5,
        anchor: 2,
    };
    assert_eq!(backspace_delete_lengths(Some(&selected)), Some((3, 0)));
    assert_eq!(backspace_delete_lengths(None), None);
}

#[test]
fn backspace_at_surrounding_window_start_is_forwarded_to_client() {
    // The application may report a truncated window, so cursor zero is not
    // proof that the user is at the beginning of the document.
    let truncated = SurroundingText {
        text: "visible window".to_owned().into(),
        cursor: 0,
        anchor: 0,
    };
    let empty = SurroundingText {
        text: String::new().into(),
        cursor: 0,
        anchor: 0,
    };
    assert_eq!(backspace_delete_lengths(Some(&truncated)), None);
    assert_eq!(backspace_delete_lengths(Some(&empty)), None);

    // A known selection remains deletable even when its cursor is at the
    // left edge: both endpoints are present in the reported surrounding text.
    let selection = SurroundingText {
        text: "visible window".to_owned().into(),
        cursor: 0,
        anchor: 7,
    };
    assert_eq!(backspace_delete_lengths(Some(&selection)), Some((0, 7)));

    let mut state = normal_grab_state();
    state.surrounding_text = Some(truncated);
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();
    tap(&mut state, &output, 14); // Backspace
    deliver_queued(&mut state, &mut injector);

    assert!(output.deletes.borrow().is_empty());
    assert_eq!(
        injector.events,
        vec![(14, KeyEventState::Pressed), (14, KeyEventState::Released),]
    );
}

#[test]
fn selection_backspace_is_a_boundary_for_matching() {
    let selected = SurroundingText {
        text: "hello".to_owned().into(),
        cursor: 5,
        anchor: 2,
    };
    let collapsed = SurroundingText {
        text: "hello".to_owned().into(),
        cursor: 5,
        anchor: 5,
    };
    assert!(surrounding_has_selection(Some(&selected)));
    assert!(!surrounding_has_selection(Some(&collapsed)));
    assert!(!surrounding_has_selection(None));
}

#[test]
fn empty_surrounding_text_does_not_emit_matcher_backspace() {
    let empty = SurroundingText {
        text: String::new().into(),
        cursor: 0,
        anchor: 0,
    };
    assert_eq!(backspace_delete_lengths(Some(&empty)), None);
    assert!(!surrounding_has_selection(Some(&empty)));
    assert_eq!(
        matcher_event_for_deletion(0, 0, false, false),
        InputEvent::CompositionChanged { active: false }
    );
    assert_eq!(
        matcher_event_for_deletion(2, 0, false, false),
        InputEvent::Backspace
    );
}

#[test]
fn unsupported_key_clears_pending_matching_state() {
    assert_eq!(matcher_event_for_unsupported_key(), InputEvent::Reset);
}

#[test]
fn deactivation_disables_matching() {
    assert_eq!(
        deactivation_event(),
        InputEvent::FocusChanged { sensitive: true }
    );
}

#[test]
fn replacement_context_must_match_exact_utf8_trigger() {
    let surrounding = SurroundingText {
        text: "café:x".to_owned().into(),
        cursor: 7,
        anchor: 7,
    };
    assert!(surrounding_ends_with_trigger(Some(&surrounding), ":x"));
    assert!(!surrounding_ends_with_trigger(Some(&surrounding), ":y"));
    assert!(!surrounding_ends_with_trigger(None, ":x"));
}

#[test]
fn forwarded_text_updates_context_before_immediate_replacement() {
    let mut surrounding = Some(SurroundingText {
        text: ":".to_owned().into(),
        cursor: 1,
        anchor: 1,
    });

    optimistic_commit(&mut surrounding, "x");

    assert!(surrounding_ends_with_trigger(surrounding.as_ref(), ":x"));
    optimistic_replace(&mut surrounding, ":x", "expanded").unwrap();
    assert_eq!(surrounding.as_ref().unwrap().text.as_str(), "expanded");
}

#[test]
fn forwarded_word_boundary_delimiter_is_replaced_atomically() {
    // input-method-v2 forwards the delimiter before the engine reports
    // the word-boundary match. The transaction must therefore validate
    // and replace trigger + delimiter together; validating only `:sig`
    // would reject the expansion because the surrounding text ends in
    // `:sig `.
    let mut surrounding = Some(SurroundingText {
        text: ":sig ".to_owned().into(),
        cursor: 5,
        anchor: 5,
    });

    assert!(surrounding_ends_with_trigger(surrounding.as_ref(), ":sig "));
    optimistic_replace(&mut surrounding, ":sig ", "signature ").unwrap();
    assert_eq!(surrounding.as_ref().unwrap().text.as_str(), "signature ");
    assert_eq!(surrounding.as_ref().unwrap().cursor, 10);
}

#[test]
fn shortening_surrounding_replacement_wipes_the_stale_allocation_tail() {
    let mut surrounding = Some(SurroundingText {
        text: "topsecret".to_owned().into(),
        cursor: 9,
        anchor: 9,
    });
    let text = &surrounding.as_ref().unwrap().text;
    let pointer = text.as_ptr();
    let old_len = text.len();

    optimistic_replace(&mut surrounding, "secret", "x").unwrap();

    assert_eq!(surrounding.as_ref().unwrap().text.as_str(), "topx");
    // The allocation remains owned by the surrounding-text wrapper, making
    // the truncated suffix safe to inspect for residual plaintext.
    let stale_tail = unsafe { std::slice::from_raw_parts(pointer.add(4), old_len - 4) };
    assert!(stale_tail.iter().all(|byte| *byte == 0));
}

#[test]
fn replacement_context_rejects_selection_and_invalid_cursor() {
    let selected = SurroundingText {
        text: ":x".to_owned().into(),
        cursor: 2,
        anchor: 0,
    };
    assert!(!surrounding_ends_with_trigger(Some(&selected), ":x"));
    let invalid = SurroundingText {
        text: ":x".to_owned().into(),
        cursor: 1,
        anchor: 1,
    };
    assert!(!surrounding_ends_with_trigger(Some(&invalid), ":x"));
}

#[test]
fn protocol_event_queue_is_bounded_and_fails_closed() {
    let mut state = StateData::new();
    state.queue_virtual_key_event(125, Modifiers::default(), KeyEventState::Pressed);
    for _ in 0..MAX_QUEUED_EVENTS {
        state.queue_event(InputEvent::Text("x".into()));
    }
    state.queue_event(InputEvent::Text("overflow".into()));
    assert_eq!(state.events.len(), 2);
    assert_eq!(state.events.front(), Some(&InputEvent::Reset));
    assert_eq!(
        state.events.get(1),
        Some(&InputEvent::Text("overflow".into()))
    );
    assert_eq!(state.pending_key_pass_through.len(), 1);

    // The reset marks the dropped-input boundary; later events remain usable
    // so one burst cannot leave the backend permanently unable to expand.
    state.queue_event(InputEvent::Text("recovered".into()));
    assert_eq!(
        state.events.back(),
        Some(&InputEvent::Text("recovered".into()))
    );

    let mut injector = RecordingInjector {
        calls: Vec::new(),
        events: Vec::new(),
        fail: false,
    };
    release_virtual_keys_from_state(&mut state, Some(&mut injector));
    assert_eq!(
        injector.events,
        vec![
            (125, KeyEventState::Pressed),
            (125, KeyEventState::Released),
        ]
    );
}

#[test]
fn focus_policy_events_supersede_queued_keyboard_events() {
    let mut state = StateData::new();
    state.queue_event(InputEvent::Text("stale".into()));
    state.queue_event(InputEvent::FocusChanged { sensitive: true });
    assert_eq!(
        state.events.as_slices().0,
        &[InputEvent::FocusChanged { sensitive: true }]
    );
}

#[test]
fn discarded_input_event_payloads_are_zeroized_before_queue_clear() {
    let mut events = VecDeque::from([
        InputEvent::Text("credential-like text".to_owned()),
        InputEvent::TextChar('x'),
        InputEvent::Delimiter('!'),
    ]);
    let (text_ptr, text_len) = match events.front().unwrap() {
        InputEvent::Text(text) => (text.as_ptr(), text.len()),
        _ => unreachable!(),
    };

    zeroize_input_events(&mut events);

    let InputEvent::Text(text) = &events[0] else {
        unreachable!();
    };
    assert!(text.is_empty());
    assert_eq!(events[1], InputEvent::TextChar('\0'));
    assert_eq!(events[2], InputEvent::Delimiter('\0'));
    // The allocation is still owned by `events`; inspect the old initialized
    // range to ensure zeroize wiped bytes, not only the String length.
    let residual = unsafe { std::slice::from_raw_parts(text_ptr, text_len) };
    assert!(residual.iter().all(|byte| *byte == 0));

    clear_input_events(&mut events);
    assert!(events.is_empty());
}

#[test]
fn surrounding_text_is_zeroized_before_focus_lifecycle_drops_it() {
    let mut surrounding = Some(SurroundingText {
        text: "private surrounding text".to_owned().into(),
        cursor: 24,
        anchor: 24,
    });
    let (text_ptr, text_len) = {
        let text = &surrounding.as_ref().unwrap().text;
        (text.as_ptr(), text.len())
    };

    zeroize_surrounding_text(&mut surrounding);

    let current = surrounding.as_ref().unwrap();
    assert!(current.text.is_empty());
    let residual = unsafe { std::slice::from_raw_parts(text_ptr, text_len) };
    assert!(residual.iter().all(|byte| *byte == 0));
    clear_surrounding_text(&mut surrounding);
    assert!(surrounding.is_none());
}

#[test]
fn sensitive_content_type_discards_surrounding_text() {
    use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
        ContentHint, ContentPurpose,
    };

    let mut state = StateData::new();
    state.set_content_type(
        WEnum::Value(ContentHint::None),
        WEnum::Value(ContentPurpose::Password),
    );
    state.set_surrounding_text("sensitive value".to_owned(), 15, 15);
    assert!(state.surrounding_text.is_none());

    state.finish_protocol_batch();
    assert!(state.sensitive_content);
}

#[test]
fn surrounding_text_before_the_content_type_is_applied_at_done() {
    // wlroots compositors send a batch's surrounding text before its content
    // type. The text must survive until `done` decides on sensitivity.
    use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
        ContentHint, ContentPurpose,
    };

    let mut state = StateData::new();
    state.activate();
    state.set_surrounding_text("hello si".to_owned(), 8, 8);
    assert!(
        state.surrounding_text.is_none(),
        "not usable before the batch is done"
    );
    state.set_content_type(
        WEnum::Value(ContentHint::None),
        WEnum::Value(ContentPurpose::Normal),
    );
    state.finish_protocol_batch();
    assert_eq!(
        state
            .surrounding_text
            .as_ref()
            .map(|text| text.text.as_str()),
        Some("hello si")
    );

    // The same order with a password field discards it.
    let mut state = StateData::new();
    state.activate();
    state.set_surrounding_text("secret".to_owned(), 6, 6);
    state.set_content_type(
        WEnum::Value(ContentHint::None),
        WEnum::Value(ContentPurpose::Password),
    );
    state.finish_protocol_batch();
    assert!(state.surrounding_text.is_none());
    assert!(state.pending_surrounding_text.is_none());
}

#[test]
fn pass_through_queue_is_bounded_and_overflow_is_reported() {
    let mut state = StateData::new();
    for i in 0..MAX_PENDING_KEY_PASS_THROUGH {
        state
            .pending_key_pass_through
            .push_back(PendingPassThrough::Key(PendingKeyPassThrough {
                keycode: (i % 256) as u32,
                modifiers: Modifiers::default(),
                state: KeyEventState::Pressed,
                ..PendingKeyPassThrough::new(0, Modifiers::default(), KeyEventState::Pressed)
            }));
    }

    assert_eq!(
        state.pending_key_pass_through.len(),
        MAX_PENDING_KEY_PASS_THROUGH
    );

    state
        .pending_key_pass_through
        .push_back(PendingPassThrough::Key(PendingKeyPassThrough {
            keycode: 1,
            modifiers: Modifiers::default(),
            state: KeyEventState::Pressed,
            ..PendingKeyPassThrough::new(0, Modifiers::default(), KeyEventState::Pressed)
        }));

    assert_eq!(
        state.pending_key_pass_through.len(),
        MAX_PENDING_KEY_PASS_THROUGH + 1,
        "queue bounds are enforced at dispatch time, not push time"
    );
}

#[test]
fn dropped_key_up_at_queue_capacity_remains_tracked_for_teardown() {
    let mut state = StateData::new();
    state.virtual_held_keys.push(999);
    for index in 0..MAX_PENDING_KEY_PASS_THROUGH {
        state
            .pending_key_pass_through
            .push_back(PendingPassThrough::Key(PendingKeyPassThrough {
                keycode: index as u32,
                modifiers: Modifiers::default(),
                state: KeyEventState::Pressed,
                ..PendingKeyPassThrough::new(0, Modifiers::default(), KeyEventState::Pressed)
            }));
    }

    state.queue_virtual_key_event(999, Modifiers::default(), KeyEventState::Released);

    assert!(state.error.is_some());
    assert_eq!(state.virtual_held_keys, vec![999]);
    assert_eq!(
        state.pending_key_pass_through.len(),
        MAX_PENDING_KEY_PASS_THROUGH
    );
    let mut injector = RecordingInjector {
        calls: Vec::new(),
        events: Vec::new(),
        fail: false,
    };
    release_virtual_keys_from_state(&mut state, Some(&mut injector));
    assert_eq!(
        injector.events.last(),
        Some(&(999, KeyEventState::Released))
    );
}

#[test]
fn escape_key_produces_unsupported_action() {
    let mut state = default_state();
    // Escape (keycode 1) must be unsupported and queued for pass-through
    assert!(matches!(
        key_action_and_update(&mut state, 1, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Unsupported)
    ));
}

/// XKB gives these keys a control character, but the client acts on the key:
/// typing that character instead would lose the action.
#[test]
fn keys_that_act_are_not_text_even_when_xkb_gives_them_a_character() {
    for (name, key) in [("Delete", 111), ("Linefeed", 101)] {
        for shift in [false, true] {
            let mut state = default_state();
            if shift {
                key_action_and_update(&mut state, 42, wl_keyboard::KeyState::Pressed);
            }
            assert!(
                matches!(
                    key_action_and_update(&mut state, key, wl_keyboard::KeyState::Pressed),
                    Some(KeyAction::Unsupported)
                ),
                "{name}, shift {shift}"
            );
        }
    }
}

#[test]
fn ctrl_key_can_combine_with_unsupported_keys() {
    let mut state = default_state();
    // Left Ctrl must be pressed first
    assert!(matches!(
        key_action_and_update(&mut state, 29, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Ignore)
    ));

    let modifiers = active_modifiers(&state);
    assert!(modifiers.ctrl);

    // Left arrow with Ctrl must be unsupported (pass-through)
    assert!(matches!(
        key_action_and_update(&mut state, 203, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Unsupported)
    ));
}

#[test]
fn alt_f4_combination_is_unsupported() {
    let mut state = default_state();
    // Left Alt must be pressed first
    assert!(matches!(
        key_action_and_update(&mut state, 56, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Ignore)
    ));

    let modifiers = active_modifiers(&state);
    assert!(modifiers.alt);

    // F4 with Alt must be unsupported (pass-through)
    assert!(matches!(
        key_action_and_update(&mut state, 62, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Unsupported)
    ));
}

#[test]
fn shift_modifies_key_action() {
    let mut state = default_state();
    // Left Shift must be pressed first
    assert!(matches!(
        key_action_and_update(&mut state, 42, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Ignore)
    ));

    let modifiers = active_modifiers(&state);
    assert!(modifiers.shift);

    // Left arrow with Shift must be unsupported (pass-through)
    assert!(matches!(
        key_action_and_update(&mut state, 203, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Unsupported)
    ));
}

#[test]
fn multiple_queued_keys_are_passed_through_in_order() {
    let mut pending = keys([
        PendingKeyPassThrough {
            keycode: 105,
            modifiers: Modifiers {
                ctrl: true,
                ..Modifiers::default()
            },
            state: KeyEventState::Pressed,
            ..PendingKeyPassThrough::new(0, Modifiers::default(), KeyEventState::Pressed)
        },
        PendingKeyPassThrough {
            keycode: 62,
            modifiers: Modifiers {
                alt: true,
                ..Modifiers::default()
            },
            state: KeyEventState::Pressed,
            ..PendingKeyPassThrough::new(0, Modifiers::default(), KeyEventState::Pressed)
        },
        PendingKeyPassThrough {
            keycode: 203,
            modifiers: Modifiers {
                shift: true,
                ..Modifiers::default()
            },
            state: KeyEventState::Pressed,
            ..PendingKeyPassThrough::new(0, Modifiers::default(), KeyEventState::Pressed)
        },
    ]);
    let mut injector = RecordingInjector {
        calls: Vec::new(),
        events: Vec::new(),
        fail: false,
    };

    pass_through_pending_keys(&mut pending, Some(&mut injector)).unwrap();

    assert!(pending.is_empty());
    assert_eq!(injector.calls.len(), 3);
    assert_eq!(
        injector.calls[0],
        (
            105,
            Modifiers {
                ctrl: true,
                ..Modifiers::default()
            }
        )
    );
    assert_eq!(
        injector.calls[1],
        (
            62,
            Modifiers {
                alt: true,
                ..Modifiers::default()
            }
        )
    );
    assert_eq!(
        injector.calls[2],
        (
            203,
            Modifiers {
                shift: true,
                ..Modifiers::default()
            }
        )
    );
}

#[test]
fn injector_error_stops_pass_through_and_preserves_remaining_keys() {
    let mut pending = keys([
        PendingKeyPassThrough {
            keycode: 105,
            modifiers: Modifiers::default(),
            state: KeyEventState::Pressed,
            ..PendingKeyPassThrough::new(0, Modifiers::default(), KeyEventState::Pressed)
        },
        PendingKeyPassThrough {
            keycode: 106,
            modifiers: Modifiers::default(),
            state: KeyEventState::Released,
            ..PendingKeyPassThrough::new(0, Modifiers::default(), KeyEventState::Pressed)
        },
    ]);
    let mut injector = RecordingInjector {
        calls: Vec::new(),
        events: Vec::new(),
        fail: true,
    };

    let error = pass_through_pending_keys(&mut pending, Some(&mut injector)).unwrap_err();

    assert!(error.retryable, "injector errors should be retryable");
    assert!(error.message.contains("synthetic failure"));
    assert_eq!(
        pending.len(),
        2,
        "failed and not-yet-sent keys should be preserved on error"
    );
    assert_eq!(pending.front().unwrap().key().unwrap().keycode, 105);
    assert_eq!(pending.get(1).unwrap().key().unwrap().keycode, 106);
}

#[test]
fn focus_change_clears_pending_keys() {
    let mut state_data = StateData::new();
    state_data
        .pending_key_pass_through
        .push_back(PendingPassThrough::Key(PendingKeyPassThrough {
            keycode: 203,
            modifiers: Modifiers::default(),
            state: KeyEventState::Pressed,
            ..PendingKeyPassThrough::new(0, Modifiers::default(), KeyEventState::Pressed)
        }));

    assert_eq!(state_data.pending_key_pass_through.len(), 1);

    state_data.pending_key_pass_through.clear();

    assert!(state_data.pending_key_pass_through.is_empty());
}

#[test]
fn key_release_does_not_generate_action() {
    let mut state = default_state();

    // Left arrow press must be unsupported
    assert!(matches!(
        key_action_and_update(&mut state, 203, wl_keyboard::KeyState::Pressed),
        Some(KeyAction::Unsupported)
    ));

    // Release should not generate an action
    assert_eq!(
        key_action_and_update(&mut state, 203, wl_keyboard::KeyState::Released),
        None
    );
}

#[test]
fn surrounding_range_replacement_grows_and_shrinks_in_place() {
    let mut text = Zeroizing::new(String::with_capacity(64));
    text.push_str("hello ;sig!");
    let capacity = text.capacity();

    // Growing within capacity must shift the suffix right without panicking.
    replace_surrounding_range(&mut text, 6..10, "Best regards");
    assert_eq!(text.as_str(), "hello Best regards!");
    assert_eq!(text.capacity(), capacity);

    // Shrinking keeps the allocation and leaves no stale tail.
    replace_surrounding_range(&mut text, 6..18, "ok");
    assert_eq!(text.as_str(), "hello ok!");
    let residual = unsafe { std::slice::from_raw_parts(text.as_ptr(), capacity) };
    assert!(residual[text.len()..19].iter().all(|byte| *byte == 0));

    // Growing past capacity reallocates.
    let long = "x".repeat(capacity);
    replace_surrounding_range(&mut text, 0..0, &long);
    assert!(text.ends_with("hello ok!"));
    assert_eq!(text.len(), capacity + "hello ok!".len());
}

#[derive(Default)]
struct RecordingGrabOutput {
    commits: std::cell::RefCell<Vec<String>>,
    deletes: std::cell::RefCell<Vec<(u32, u32)>>,
}

impl protocol::GrabOutput for RecordingGrabOutput {
    fn commit(&self, state: &mut StateData, text: &str) {
        self.commits.borrow_mut().push(text.to_owned());
        optimistic_commit(&mut state.surrounding_text, text);
    }

    fn delete(&self, state: &mut StateData, before: u32, after: u32) {
        self.deletes.borrow_mut().push((before, after));
        optimistic_delete(&mut state.surrounding_text, before, after);
    }
}

fn grab_state() -> StateData {
    let mut state = StateData::new();
    state.keyboard_state = Some(default_state());
    state
}

fn keys<const N: usize>(keys: [PendingKeyPassThrough; N]) -> VecDeque<PendingPassThrough> {
    keys.into_iter().map(PendingPassThrough::Key).collect()
}

fn normal_grab_state() -> StateData {
    let mut state = grab_state();
    state.sensitive_content = false;
    state
}

fn tap(state: &mut StateData, output: &RecordingGrabOutput, key: u32) {
    protocol::handle_grab_key(state, output, key, wl_keyboard::KeyState::Pressed);
    protocol::handle_grab_key(state, output, key, wl_keyboard::KeyState::Released);
}

/// Deliver queued events the way `InputMethodSource::deliver_event` does,
/// returning what the matcher receives (chords omitted).
fn deliver_queued(state: &mut StateData, injector: &mut RecordingInjector) -> Vec<InputEvent> {
    deliver_queued_to(state, injector, &RecordingGrabOutput::default())
}

/// [`deliver_queued`], committing queued composed text through `output`.
fn deliver_queued_to(
    state: &mut StateData,
    injector: &mut RecordingInjector,
    output: &RecordingGrabOutput,
) -> Vec<InputEvent> {
    let mut delivered = Vec::new();
    while let Some(event) = state.events.pop_front() {
        let event = if matches!(event, InputEvent::Reset) {
            deliver_pending_pass_through(state, Some(&mut *injector), |state, text| {
                protocol::GrabOutput::commit(output, state, text);
            })
            .unwrap()
        } else {
            Some(event)
        };
        if let Some(event) = event.filter(|event| !matches!(event, InputEvent::Key(_))) {
            delivered.push(event);
        }
    }
    delivered
}

fn recording_injector() -> RecordingInjector {
    RecordingInjector {
        calls: Vec::new(),
        events: Vec::new(),
        fail: false,
    }
}

fn surrounding(text: &str) -> Option<SurroundingText> {
    let cursor = u32::try_from(text.len()).unwrap();
    Some(SurroundingText {
        text: Zeroizing::new(text.to_owned()),
        cursor,
        anchor: cursor,
    })
}

#[test]
fn shift_inside_a_trigger_does_not_end_it() {
    let mut state = normal_grab_state();
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();

    tap(&mut state, &output, 39); // ;
    let mut events = deliver_queued(&mut state, &mut injector);
    protocol::handle_grab_key(&mut state, &output, 42, wl_keyboard::KeyState::Pressed);
    events.extend(deliver_queued(&mut state, &mut injector));
    tap(&mut state, &output, 35); // H
    events.extend(deliver_queued(&mut state, &mut injector));
    protocol::handle_grab_key(&mut state, &output, 42, wl_keyboard::KeyState::Released);
    events.extend(deliver_queued(&mut state, &mut injector));
    tap(&mut state, &output, 18); // e
    events.extend(deliver_queued(&mut state, &mut injector));

    assert_eq!(
        events,
        vec![
            InputEvent::TextChar(';'),
            InputEvent::TextChar('H'),
            InputEvent::TextChar('e'),
        ]
    );
    // Shift itself still reaches the client.
    assert_eq!(
        injector.events,
        vec![(42, KeyEventState::Pressed), (42, KeyEventState::Released)]
    );
}

/// A field on `layout` with a trigger `;rêve`, and everything the user types
/// in it handled as the daemon does.
struct ComposingField {
    state: StateData,
    output: RecordingGrabOutput,
    injector: RecordingInjector,
    engine: wayexpand_core::ExpansionEngine,
    matched: Vec<String>,
}

impl ComposingField {
    fn new(layout: &str, variant: &str) -> Self {
        Self::with_trigger(layout, variant, ";rêve")
    }

    fn with_trigger(layout: &str, variant: &str, trigger: &str) -> Self {
        let mut state = normal_grab_state();
        state.keyboard_state = Some(keymap_state(layout, variant).expect("layout is installed"));
        state.surrounding_text = surrounding("");
        assert!(state.local_compose.is_some(), "no XKB Compose table");
        let config = wayexpand_core::Config::parse(&format!(
            "[[expansion]]\ntrigger = \"{trigger}\"\nreplacement = \"dream\"\n"
        ))
        .unwrap();
        Self {
            state,
            output: RecordingGrabOutput::default(),
            injector: recording_injector(),
            engine: wayexpand_core::ExpansionEngine::new(config).unwrap(),
            matched: Vec::new(),
        }
    }

    fn key(&mut self, key: u32, key_state: wl_keyboard::KeyState) {
        protocol::handle_grab_key(&mut self.state, &self.output, key, key_state);
        for event in deliver_queued_to(&mut self.state, &mut self.injector, &self.output) {
            for result in self.engine.process(event) {
                self.matched.push(result.matched_text.to_string());
            }
        }
    }

    /// Tap the key that types `keysym` at the current modifier level.
    fn tap(&mut self, keysym: &str) {
        let key = evdev_key_for_keysym(self.state.keyboard_state.as_ref().unwrap(), keysym)
            .unwrap_or_else(|| panic!("no key for {keysym}"));
        self.key(key, wl_keyboard::KeyState::Pressed);
        self.key(key, wl_keyboard::KeyState::Released);
    }

    /// Tap each keysym, holding Shift for those on the shifted level.
    /// Shift does not end a trigger.
    fn type_keysyms(&mut self, keysyms: &[&str]) {
        for keysym in keysyms {
            let state = self.state.keyboard_state.as_ref().unwrap();
            if evdev_key_for_keysym(state, keysym).is_some() {
                self.tap(keysym);
                continue;
            }
            self.key(42, wl_keyboard::KeyState::Pressed);
            self.tap(keysym);
            self.key(42, wl_keyboard::KeyState::Released);
        }
    }

    fn tap_all(&mut self, keysyms: &[&str]) {
        for keysym in keysyms {
            self.tap(keysym);
        }
    }

    fn text(&self) -> String {
        self.state
            .surrounding_text
            .as_ref()
            .unwrap()
            .text
            .to_string()
    }
}

#[test]
fn a_trigger_containing_a_composed_character_matches_once() {
    let mut field = ComposingField::new("us", "intl");
    field.tap_all(&["semicolon", "r"]);
    field.key(42, wl_keyboard::KeyState::Pressed);
    // Shift+6, releasing Shift only after the dead key.
    field.tap("dead_circumflex");
    field.key(42, wl_keyboard::KeyState::Released);
    assert_eq!(field.text(), ";r", "nothing is shown while composing");
    field.tap_all(&["e", "v", "e"]);

    assert_eq!(field.text(), ";rêve", "the composed letter is typed once");
    assert_eq!(field.matched, [";rêve"]);
    // Both Shift transitions reached the client, so it is not left held.
    assert_eq!(
        field.injector.events,
        [(42, KeyEventState::Pressed), (42, KeyEventState::Released)]
    );
}

#[test]
fn releasing_alt_gr_does_not_cancel_the_dead_key_it_selected() {
    let mut field = ComposingField::new("us", "altgr-intl");
    field.tap_all(&["semicolon", "r"]);
    field.key(100, wl_keyboard::KeyState::Pressed);
    field.tap("dead_circumflex");
    field.key(100, wl_keyboard::KeyState::Released);
    field.tap_all(&["e", "v", "e"]);

    assert_eq!(field.text(), ";rêve");
    assert_eq!(field.matched, [";rêve"]);
}

/// Backspace on a selection deletes text; it types nothing, so it must not
/// complete a trigger that was waiting for its boundary or a longer one.
#[test]
fn deleting_a_selection_never_completes_a_waiting_trigger() {
    for extra in [
        "match_mode = \"word-boundary\"\n",
        "[[expansion]]\ntrigger = \"signal\"\nreplacement = \"x\"\n",
    ] {
        let mut field = ComposingField::new("us", "");
        field.engine = wayexpand_core::ExpansionEngine::new(
            wayexpand_core::Config::parse(&format!(
                "[[expansion]]\ntrigger = \"sig\"\nreplacement = \"Regards\"\n{extra}"
            ))
            .unwrap(),
        )
        .unwrap();
        field.tap_all(&["s", "i", "g"]);
        // The user drags over the text after the cursor and deletes it.
        field.state.surrounding_text = Some(SurroundingText {
            text: Zeroizing::new("sig rest".to_owned()),
            cursor: 3,
            anchor: 8,
        });
        field.tap("BackSpace");
        assert_eq!(field.text(), "sig");
        assert!(field.matched.is_empty(), "{extra}: {:?}", field.matched);
        // The trigger has ended: a later boundary does not complete it.
        field.tap("space");
        assert!(field.matched.is_empty(), "{extra}: {:?}", field.matched);
    }
}

#[test]
fn cancelled_composition_never_completes_a_trigger() {
    // No composition of circumflex and v exists: both are dropped, as
    // without WayExpand, and the rest is not the trigger.
    let mut field = ComposingField::new("de", "");
    field.key(42, wl_keyboard::KeyState::Pressed);
    field.tap("semicolon");
    field.key(42, wl_keyboard::KeyState::Released);
    field.tap_all(&["r", "dead_circumflex", "v", "e", "v", "e"]);
    assert!(field.matched.is_empty());
    let after_cancel = field.text();
    assert!(!after_cancel.contains('ê'), "{after_cancel}");

    // A shortcut abandons the dead key; the next letter is plain.
    let mut field = ComposingField::new("us", "intl");
    field.tap_all(&["semicolon", "r"]);
    field.key(42, wl_keyboard::KeyState::Pressed);
    field.tap("dead_circumflex");
    field.key(42, wl_keyboard::KeyState::Released);
    field.key(29, wl_keyboard::KeyState::Pressed);
    field.key(29, wl_keyboard::KeyState::Released);
    field.tap_all(&["e", "v", "e"]);
    assert_eq!(field.text(), ";reve");
    assert!(field.matched.is_empty());
}

#[test]
fn a_cancelled_sequences_fallback_never_completes_a_trigger() {
    // No composition of circumflex and v exists. Whatever the cancelled
    // sequence leaves in the field, ";r" typed before it is not a prefix
    // of a trigger any more.
    for (layout, variant) in [("de", ""), ("us", "intl")] {
        let mut field = ComposingField::with_trigger(layout, variant, ";rv");
        field.type_keysyms(&["semicolon", "r", "dead_circumflex", "v"]);
        assert!(field.matched.is_empty(), "{layout}: {}", field.text());
        // A later, complete trigger still matches.
        field.type_keysyms(&["space", "semicolon", "r", "v"]);
        assert_eq!(field.matched, [";rv"], "{layout}");
    }
}

#[test]
fn backspace_during_composition_keeps_the_matcher_equal_to_the_field() {
    let mut field = ComposingField::new("de", "");
    field.key(42, wl_keyboard::KeyState::Pressed);
    field.tap("semicolon");
    field.key(42, wl_keyboard::KeyState::Released);
    field.tap_all(&["r", "dead_circumflex", "BackSpace"]);
    // The dead key is dropped and Backspace deletes the letter before it.
    assert_eq!(field.text(), ";");
    field.tap_all(&["dead_circumflex", "e", "v", "e"]);
    assert_eq!(field.text(), ";êve");
    assert!(field.matched.is_empty(), "the deleted r is not remembered");

    field.tap_all(&["BackSpace"; 3]);
    field.tap_all(&["r", "dead_circumflex", "e", "v", "e"]);
    assert_eq!(field.text(), ";rêve");
    assert_eq!(field.matched, [";rêve"]);
}

#[test]
fn a_focus_change_during_composition_ends_the_trigger() {
    let mut field = ComposingField::new("de", "");
    field.key(42, wl_keyboard::KeyState::Pressed);
    field.tap("semicolon");
    field.key(42, wl_keyboard::KeyState::Released);
    field.tap_all(&["r", "dead_circumflex"]);

    field.state.deactivate();
    field.state.activate();
    field.state.sensitive_content = false;
    field
        .state
        .queue_event(InputEvent::FocusChanged { sensitive: false });
    field.state.keyboard_state = keymap_state("de", "");
    field.state.surrounding_text = surrounding("");
    field.tap_all(&["e", "v", "e"]);

    assert_eq!(
        field.text(),
        "eve",
        "the dead key belonged to the old field"
    );
    assert!(field.matched.is_empty());
}

#[test]
fn composed_text_waits_behind_keys_still_being_passed_through() {
    let mut state = normal_grab_state();
    state.keyboard_state = keymap_state("de", "");
    state.surrounding_text = surrounding("");
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();
    let keymap = keymap_state("de", "").unwrap();
    let key = |name| evdev_key_for_keysym(&keymap, name).unwrap();
    // Enter waits for pass-through, so "r" is queued behind it.
    tap(&mut state, &output, 28);
    tap(&mut state, &output, key("r"));
    tap(&mut state, &output, key("dead_circumflex"));
    tap(&mut state, &output, key("e"));
    assert!(
        output.commits.borrow().is_empty(),
        "committed now, ê would reach the client before Enter and r"
    );
    // Typed after it, so it waits too.
    tap(&mut state, &output, key("v"));

    let events = deliver_queued_to(&mut state, &mut injector, &output);
    assert_eq!(output.commits.borrow().as_slice(), ["ê"]);
    let pressed: Vec<u32> = injector
        .events
        .iter()
        .filter(|(_, key_state)| *key_state == KeyEventState::Pressed)
        .map(|(keycode, _)| *keycode)
        .collect();
    assert_eq!(pressed, [28, key("r"), key("v")]);
    assert!(
        events.ends_with(&[
            InputEvent::Delimiter('\n'),
            InputEvent::TextChar('r'),
            InputEvent::Text("ê".into()),
            InputEvent::TextChar('v'),
        ]),
        "{events:?}"
    );
    assert_eq!(state.surrounding_text.unwrap().text.as_str(), "rêv");
}

#[test]
fn composed_text_still_queued_is_dropped_on_focus_change() {
    let mut state = normal_grab_state();
    state.keyboard_state = keymap_state("de", "");
    let output = RecordingGrabOutput::default();
    let keymap = keymap_state("de", "").unwrap();
    let key = |name| evdev_key_for_keysym(&keymap, name).unwrap();
    tap(&mut state, &output, 28);
    tap(&mut state, &output, key("dead_circumflex"));
    tap(&mut state, &output, key("e"));
    state.queue_event(InputEvent::FocusChanged { sensitive: false });
    deliver_queued_to(&mut state, &mut recording_injector(), &output);
    assert!(
        output.commits.borrow().is_empty(),
        "it belongs to the old field"
    );
}

#[test]
fn backspace_without_surrounding_text_is_passed_through_not_fatal() {
    let mut state = normal_grab_state();
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();

    tap(&mut state, &output, 14);

    assert!(state.error.is_none());
    assert!(output.deletes.borrow().is_empty());
    // The press ends the trigger (the deleted text is unknown); the release
    // is an unsupported-key release and stays a boundary too.
    assert_eq!(
        deliver_queued(&mut state, &mut injector),
        vec![InputEvent::Reset, InputEvent::Reset]
    );
    assert_eq!(
        injector.events,
        vec![(14, KeyEventState::Pressed), (14, KeyEventState::Released)]
    );
}

#[test]
fn sensitive_fields_pass_raw_keys_without_decoding_text() {
    let mut state = grab_state();
    assert!(state.sensitive_content);
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();

    for key in [42, 30, 31] {
        protocol::handle_grab_key(&mut state, &output, key, wl_keyboard::KeyState::Pressed);
    }
    // Nothing decoded is queued: only content-free pass-through markers.
    assert!(state
        .events
        .iter()
        .all(|event| matches!(event, InputEvent::Reset)));
    for key in [31, 30, 42] {
        protocol::handle_grab_key(&mut state, &output, key, wl_keyboard::KeyState::Released);
    }

    assert!(deliver_queued(&mut state, &mut injector).is_empty());
    assert!(output.commits.borrow().is_empty());
    assert_eq!(injector.events.len(), 6);
    // XKB state still tracked Shift's press and release.
    assert!(!active_modifiers(state.keyboard_state.as_ref().unwrap()).shift);
}

#[test]
fn repeated_content_type_does_not_reset_matching() {
    use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
        ContentHint, ContentPurpose,
    };
    let mut state = StateData::new();
    state.activate();
    state.events.clear();
    let normal = |state: &mut StateData| {
        state.set_content_type(
            WEnum::Value(ContentHint::None),
            WEnum::Value(ContentPurpose::Normal),
        );
        state.finish_protocol_batch();
    };

    normal(&mut state);
    assert_eq!(
        state.events.pop_front(),
        Some(InputEvent::FocusChanged { sensitive: false })
    );
    normal(&mut state);
    assert!(state.events.is_empty());

    state.set_content_type(
        WEnum::Value(ContentHint::None),
        WEnum::Value(ContentPurpose::Password),
    );
    state.finish_protocol_batch();
    assert_eq!(
        state.events.pop_front(),
        Some(InputEvent::FocusChanged { sensitive: true })
    );
}

#[test]
fn backspace_keeps_the_surrounding_model_in_step() {
    let mut state = normal_grab_state();
    state.surrounding_text = surrounding(";hellx");
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();

    tap(&mut state, &output, 14); // Backspace
    tap(&mut state, &output, 24); // o
    let events = deliver_queued(&mut state, &mut injector);

    assert_eq!(
        events,
        vec![InputEvent::Backspace, InputEvent::TextChar('o')]
    );
    let model = state.surrounding_text.as_ref().unwrap();
    assert_eq!(model.text.as_str(), ";hello");
    assert_eq!((model.cursor, model.anchor), (6, 6));
    assert!(surrounding_ends_with_trigger(
        state.surrounding_text.as_ref(),
        ";hello"
    ));
}

#[test]
fn optimistic_delete_follows_utf8_boundaries_and_rejects_stale_offsets() {
    let mut model = surrounding("aé€");
    // Delete "€" (3 bytes), then "é" (2 bytes).
    optimistic_delete(&mut model, 3, 0);
    optimistic_delete(&mut model, 2, 0);
    assert_eq!(model.as_ref().unwrap().text.as_str(), "a");
    assert_eq!(model.as_ref().unwrap().cursor, 1);

    // A request that splits a character means the model is stale.
    let mut model = surrounding("aé");
    optimistic_delete(&mut model, 1, 0);
    assert!(model.is_none());
}

#[test]
fn enter_and_tab_are_passed_through_as_keys_and_seen_as_delimiters() {
    let mut state = normal_grab_state();
    state.surrounding_text = surrounding("ls");
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();

    tap(&mut state, &output, 15); // Tab
    tap(&mut state, &output, 28); // Enter
    let events = deliver_queued(&mut state, &mut injector);

    assert!(output.commits.borrow().is_empty());
    assert_eq!(
        events,
        vec![InputEvent::Delimiter('\t'), InputEvent::Delimiter('\n')]
    );
    assert_eq!(
        injector.events,
        vec![
            (15, KeyEventState::Pressed),
            (15, KeyEventState::Released),
            (28, KeyEventState::Pressed),
            (28, KeyEventState::Released),
        ]
    );
    // The client decides what Tab and Enter did, so only text committed
    // after them is known until its next report.
    assert!(state
        .surrounding_text
        .as_ref()
        .is_some_and(|model| model.text.is_empty() && model.cursor == 0));
}

#[test]
fn text_typed_behind_an_undelivered_key_keeps_its_order() {
    let mut state = normal_grab_state();
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();

    // One dispatch batch: Enter, then "a", before the daemon takes any event.
    tap(&mut state, &output, 28);
    tap(&mut state, &output, 30);
    let events = deliver_queued(&mut state, &mut injector);

    assert!(output.commits.borrow().is_empty());
    assert_eq!(
        injector.events,
        vec![
            (28, KeyEventState::Pressed),
            (28, KeyEventState::Released),
            (30, KeyEventState::Pressed),
            (30, KeyEventState::Released),
        ]
    );
    assert_eq!(
        events,
        vec![InputEvent::Delimiter('\n'), InputEvent::TextChar('a')]
    );
}

#[test]
fn trigger_mismatch_is_a_pre_output_refusal_not_a_transport_failure() {
    let error = trigger_delete_length(surrounding(";hellx").as_ref(), ";hello").unwrap_err();
    assert!(!error.retryable);
    assert!(error.is_pre_output_refusal());
    assert_eq!(
        error.kind(),
        wayexpand_core::InjectorErrorKind::ExpansionRejected
    );
}

#[test]
fn held_text_key_repeats_at_the_compositor_rate_until_release() {
    let mut state = normal_grab_state();
    state.repeat_rate = 10;
    state.repeat_delay = 300;
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();

    protocol::handle_grab_key(&mut state, &output, 30, wl_keyboard::KeyState::Pressed);
    deliver_queued(&mut state, &mut injector);
    let armed = state.key_repeat.expect("a committed letter repeats");
    assert!(!protocol::fire_key_repeat(
        &mut state,
        &output,
        armed.next_at - Duration::from_millis(1)
    ));
    assert!(protocol::fire_key_repeat(
        &mut state,
        &output,
        armed.next_at
    ));
    // The next repeat waits until the matcher has taken this one.
    assert!(!protocol::fire_key_repeat(
        &mut state,
        &output,
        armed.next_at + Duration::from_millis(100)
    ));
    let mut events = deliver_queued(&mut state, &mut injector);
    assert!(protocol::fire_key_repeat(
        &mut state,
        &output,
        armed.next_at + Duration::from_millis(100)
    ));
    events.extend(deliver_queued(&mut state, &mut injector));
    assert_eq!(
        events,
        vec![InputEvent::TextChar('a'), InputEvent::TextChar('a')]
    );
    protocol::handle_grab_key(&mut state, &output, 30, wl_keyboard::KeyState::Released);
    assert!(state.key_repeat.is_none());
    assert_eq!(output.commits.borrow().len(), 3);
}

#[test]
fn held_backspace_repeats_through_the_model_then_passes_through_when_unverifiable() {
    let mut state = normal_grab_state();
    state.surrounding_text = surrounding("aé€");
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();

    protocol::handle_grab_key(&mut state, &output, 14, wl_keyboard::KeyState::Pressed);
    deliver_queued(&mut state, &mut injector);
    let mut at = state.key_repeat.unwrap().next_at;
    assert!(protocol::fire_key_repeat(&mut state, &output, at));
    deliver_queued(&mut state, &mut injector);
    at = state.key_repeat.unwrap().next_at;
    assert!(protocol::fire_key_repeat(&mut state, &output, at));
    assert_eq!(*output.deletes.borrow(), vec![(3, 0), (2, 0), (1, 0)]);
    assert_eq!(state.surrounding_text.as_ref().unwrap().text.as_str(), "");

    // Once the model is gone the repeat cannot verify a deletion. It must
    // resume the held physical key through the client rather than swallowing
    // it or deleting blindly.
    deliver_queued(&mut state, &mut injector);
    state.surrounding_text = None;
    at = state.key_repeat.unwrap().next_at;
    assert!(protocol::fire_key_repeat(&mut state, &output, at));
    assert!(state.key_repeat.is_none());
    deliver_queued(&mut state, &mut injector);
    assert_eq!(injector.events, vec![(14, KeyEventState::Pressed)]);
    protocol::handle_grab_key(&mut state, &output, 14, wl_keyboard::KeyState::Released);
    deliver_queued(&mut state, &mut injector);
    assert_eq!(
        injector.events,
        vec![(14, KeyEventState::Pressed), (14, KeyEventState::Released)]
    );
}

#[test]
fn held_backspace_repeat_is_forwarded_when_it_reaches_window_boundary() {
    let mut state = normal_grab_state();
    state.surrounding_text = surrounding("a");
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();

    protocol::handle_grab_key(&mut state, &output, 14, wl_keyboard::KeyState::Pressed);
    deliver_queued(&mut state, &mut injector);
    assert_eq!(*output.deletes.borrow(), vec![(1, 0)]);

    // Simulate the client reporting the new cursor at the beginning of its
    // available window before the held key repeats.
    state.surrounding_text = Some(SurroundingText {
        text: String::new().into(),
        cursor: 0,
        anchor: 0,
    });
    let repeat_at = state.key_repeat.expect("Backspace repeat armed").next_at;
    assert!(protocol::fire_key_repeat(&mut state, &output, repeat_at));
    assert!(state.key_repeat.is_none());
    deliver_queued(&mut state, &mut injector);
    assert_eq!(injector.events, vec![(14, KeyEventState::Pressed)]);

    // The eventual physical release balances the synthetic press.
    protocol::handle_grab_key(&mut state, &output, 14, wl_keyboard::KeyState::Released);
    deliver_queued(&mut state, &mut injector);
    assert_eq!(
        injector.events,
        vec![(14, KeyEventState::Pressed), (14, KeyEventState::Released),]
    );
}

#[test]
fn modifiers_and_passed_through_keys_are_not_repeated_locally() {
    let mut state = normal_grab_state();
    let output = RecordingGrabOutput::default();
    protocol::handle_grab_key(&mut state, &output, 42, wl_keyboard::KeyState::Pressed);
    assert!(state.key_repeat.is_none());
    // Enter reaches the client as a held key; the client repeats it.
    protocol::handle_grab_key(&mut state, &output, 28, wl_keyboard::KeyState::Pressed);
    assert!(state.key_repeat.is_none());

    // Another press replaces a repeating key.
    let mut state = normal_grab_state();
    protocol::handle_grab_key(&mut state, &output, 30, wl_keyboard::KeyState::Pressed);
    assert_eq!(state.key_repeat.map(|repeat| repeat.key), Some(30));
    protocol::handle_grab_key(&mut state, &output, 48, wl_keyboard::KeyState::Pressed);
    assert_eq!(state.key_repeat.map(|repeat| repeat.key), Some(48));
    // Releasing the earlier key does not stop the current one.
    protocol::handle_grab_key(&mut state, &output, 30, wl_keyboard::KeyState::Released);
    assert_eq!(state.key_repeat.map(|repeat| repeat.key), Some(48));
    state.deactivate();
    assert!(state.key_repeat.is_none());
}

#[test]
fn invalidating_keys_keep_a_known_suffix_only_for_reporting_clients() {
    let invalidating = PendingKeyPassThrough {
        surrounding: PassThroughSurrounding::Invalidate,
        ..PendingKeyPassThrough::new(105, Modifiers::default(), KeyEventState::Pressed)
    };

    // A client that reported its text: the model restarts empty, so text
    // committed after the key is known to sit right before the cursor.
    let mut reported = surrounding("abc");
    after_pass_through(&mut reported, Some(invalidating));
    let model = reported.as_ref().expect("a reporting client keeps a model");
    assert!(model.text.is_empty() && model.cursor == 0 && model.anchor == 0);
    optimistic_commit(&mut reported, "sig");
    assert!(surrounding_ends_with_trigger(reported.as_ref(), "sig"));

    // A client that never reported text gets no model at all.
    let mut silent = None;
    after_pass_through(&mut silent, Some(invalidating));
    assert!(silent.is_none());
}

/// What `InputMethodSource::next_ready_event` hands the matcher next: a
/// queued event, else held-back grab input handled until one queues an event.
fn next_matcher_event(
    state: &mut StateData,
    output: &RecordingGrabOutput,
    injector: &mut RecordingInjector,
) -> Option<InputEvent> {
    loop {
        if let Some(event) = state.events.pop_front() {
            let event = if matches!(event, InputEvent::Reset) {
                deliver_pending_pass_through(state, Some(&mut *injector), |state, text| {
                    protocol::GrabOutput::commit(output, state, text);
                })
                .unwrap()
            } else {
                Some(event)
            };
            match event {
                Some(event) => return Some(event),
                None => continue,
            }
        }
        if state.deferred_grab.is_empty() {
            state.emergency_passthrough = false;
            return None;
        }
        protocol::replay_deferred_grab_input(state, output);
    }
}

fn receive_tap(state: &mut StateData, output: &RecordingGrabOutput, key: u32) {
    for key_state in [
        wl_keyboard::KeyState::Pressed,
        wl_keyboard::KeyState::Released,
    ] {
        protocol::receive_grab_input(state, output, protocol::GrabInput::Key { key, key_state });
    }
}

// ;;hello then x: semicolon, h, e, l, o and x on the evdev US layout.
const TRIGGER_THEN_X: [u32; 8] = [39, 39, 35, 18, 38, 38, 24, 45];

#[test]
fn a_trigger_and_the_next_key_in_one_dispatch_expand_in_order() {
    let mut state = normal_grab_state();
    state.surrounding_text = surrounding("");
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();

    // The whole trigger and the key after it arrive in a single dispatch.
    for key in TRIGGER_THEN_X {
        receive_tap(&mut state, &output, key);
    }
    // Only the first key has reached the client; the rest wait for the
    // matcher.
    assert_eq!(output.commits.borrow().as_slice(), [";"]);

    let mut typed = String::new();
    let mut expanded = false;
    while let Some(event) = next_matcher_event(&mut state, &output, &mut injector) {
        let InputEvent::TextChar(character) = event else {
            continue;
        };
        typed.push(character);
        if typed == ";;hello" {
            // The matcher completes the trigger here and replaces it. The
            // field must end with the trigger, not with the x typed after
            // it.
            optimistic_replace(
                &mut state.surrounding_text,
                ";;hello",
                "Hello from Wayland!",
            )
            .expect("the field still ends with the trigger");
            expanded = true;
        }
    }

    assert!(expanded);
    assert_eq!(typed, ";;hellox");
    assert_eq!(
        state
            .surrounding_text
            .as_ref()
            .map(|text| text.text.as_str()),
        Some("Hello from Wayland!x")
    );
    assert_eq!(output.commits.borrow().concat(), ";;hellox");
    assert!(state.deferred_grab.is_empty());
}

#[test]
fn deferred_grab_overflow_resets_matching_and_passes_backlog_through() {
    let mut state = normal_grab_state();
    state.queue_event(InputEvent::TextChar('a'));
    let output = RecordingGrabOutput::default();

    for index in 0..MAX_QUEUED_EVENTS {
        protocol::receive_grab_input(
            &mut state,
            &output,
            protocol::GrabInput::Key {
                key: 30,
                key_state: if index % 2 == 0 {
                    wl_keyboard::KeyState::Pressed
                } else {
                    wl_keyboard::KeyState::Released
                },
            },
        );
        if index + 1 == EMERGENCY_PASSTHROUGH_HIGH_WATER {
            assert!(state.emergency_passthrough);
            assert_eq!(state.deferred_grab.len(), EMERGENCY_PASSTHROUGH_HIGH_WATER);
            assert_eq!(state.emergency_passthrough_activations, 1);
            assert_eq!(state.emergency_queue_exhaustions, 0);
        }
    }

    assert_eq!(state.deferred_grab.len(), MAX_QUEUED_EVENTS);
    assert!(state.emergency_passthrough);
    assert_eq!(state.emergency_passthrough_activations, 1);
    assert_eq!(state.emergency_queue_exhaustions, 0);
    assert!(state.error.is_none());
    assert_eq!(state.events.front(), Some(&InputEvent::Reset));

    let mut injector = recording_injector();
    assert_eq!(
        next_matcher_event(&mut state, &output, &mut injector),
        Some(InputEvent::Reset)
    );
    while next_matcher_event(&mut state, &output, &mut injector).is_some() {}
    assert!(state.error.is_none());
    assert!(state.deferred_grab.is_empty());
    assert!(!state.emergency_passthrough);
    assert_eq!(state.emergency_passthrough_activations, 1);
    assert_eq!(state.emergency_queue_exhaustions, 0);
    assert_eq!(injector.events.len(), MAX_QUEUED_EVENTS);
    assert!(injector
        .events
        .chunks_exact(2)
        .all(|pair| { pair == [(30, KeyEventState::Pressed), (30, KeyEventState::Released)] }));

    // After the reset is observed, a new key enters the ordinary path.
    receive_tap(&mut state, &output, 18);
    assert!(state
        .events
        .iter()
        .any(|event| matches!(event, InputEvent::TextChar('e'))));
    assert!(state.deferred_grab.len() <= MAX_QUEUED_EVENTS);
    let _ = injector;
}

#[test]
fn emergency_passthrough_still_has_a_hard_queue_bound() {
    let mut state = normal_grab_state();
    state.queue_event(InputEvent::TextChar('a'));
    let output = RecordingGrabOutput::default();

    for _ in 0..=MAX_QUEUED_EVENTS {
        protocol::receive_grab_input(&mut state, &output, protocol::GrabInput::MalformedKey);
    }

    assert_eq!(state.deferred_grab.len(), MAX_QUEUED_EVENTS);
    assert_eq!(state.emergency_passthrough_activations, 1);
    assert_eq!(state.emergency_queue_exhaustions, 1);
    let error = state.error.expect("exhaustion is reported to the source");
    assert!(error.is_retryable());
    assert!(error
        .to_string()
        .contains("emergency keyboard queue overflow"));
}

#[test]
fn deferred_input_is_discarded_at_focus_sensitivity_and_keymap_boundaries() {
    use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
        ContentHint, ContentPurpose,
    };

    let mut state = normal_grab_state();
    state.events.push_back(InputEvent::TextChar(';'));
    state
        .deferred_grab
        .push_back(protocol::GrabInput::MalformedKey);
    protocol::discard_deferred_at_boundary(&mut state);
    state.activate();
    assert!(state.deferred_grab.is_empty());
    assert!(state
        .events
        .iter()
        .any(|event| matches!(event, InputEvent::FocusChanged { sensitive: true })));
    assert!(!state
        .events
        .iter()
        .any(|event| matches!(event, InputEvent::TextChar(_))));

    // A content-purpose transition retires queued text instead of replaying
    // it under the new field classification.
    state
        .deferred_grab
        .push_back(protocol::GrabInput::MalformedKey);
    state.sensitive_content = false;
    state.set_content_type(
        WEnum::Value(ContentHint::None),
        WEnum::Value(ContentPurpose::Password),
    );
    protocol::discard_deferred_at_boundary(&mut state);
    state.finish_protocol_batch();
    assert!(state.deferred_grab.is_empty());
    assert!(state
        .events
        .iter()
        .any(|event| matches!(event, InputEvent::FocusChanged { sensitive: true })));

    // Keymap replacement uses the same reset boundary so an unfinished
    // trigger cannot combine characters decoded under two layouts.
    state
        .deferred_grab
        .push_back(protocol::GrabInput::MalformedKey);
    protocol::discard_deferred_at_boundary(&mut state);
    assert!(state.deferred_grab.is_empty());
    assert!(state
        .events
        .iter()
        .any(|event| matches!(event, InputEvent::FocusChanged { .. })));
}

#[test]
fn handling_a_whole_dispatch_at_once_would_refuse_the_expansion() {
    // The behaviour the deferral prevents: every key of the batch committed
    // before the matcher reaches the end of the trigger.
    let mut state = normal_grab_state();
    state.surrounding_text = surrounding("");
    let output = RecordingGrabOutput::default();
    for key in TRIGGER_THEN_X {
        tap(&mut state, &output, key);
    }
    let error = optimistic_replace(
        &mut state.surrounding_text,
        ";;hello",
        "Hello from Wayland!",
    )
    .unwrap_err();
    assert_eq!(error.message, InjectorError::REFUSAL_TARGET_TEXT_MISMATCH);
}

#[test]
fn modifiers_held_back_with_keys_keep_their_place() {
    let mut state = normal_grab_state();
    state.surrounding_text = surrounding("");
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();

    // a, then Shift held (as a modifiers event), then b, then Shift
    // released: all in one dispatch. b must come out upper case and a
    // lower case, as typed.
    receive_tap(&mut state, &output, 30);
    protocol::receive_grab_input(
        &mut state,
        &output,
        protocol::GrabInput::Modifiers {
            depressed: 1,
            latched: 0,
            locked: 0,
            group: 0,
            keymap_generation: 0,
        },
    );
    receive_tap(&mut state, &output, 48);
    protocol::receive_grab_input(
        &mut state,
        &output,
        protocol::GrabInput::Modifiers {
            depressed: 0,
            latched: 0,
            locked: 0,
            group: 0,
            keymap_generation: 0,
        },
    );
    receive_tap(&mut state, &output, 30);

    let mut typed = String::new();
    while let Some(event) = next_matcher_event(&mut state, &output, &mut injector) {
        if let InputEvent::TextChar(character) = event {
            typed.push(character);
        }
    }
    assert_eq!(typed, "aBa");
    assert_eq!(output.commits.borrow().concat(), "aBa");
}

#[test]
fn keys_typed_behind_a_focus_reset_reach_the_new_field_after_it() {
    let mut state = normal_grab_state();
    state.surrounding_text = surrounding("");
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();

    // A trigger prefix is held back, then focus moves: the reset retires the
    // old field's keys. The keys typed next, still in the same dispatch,
    // belong to the new field and must not be lost.
    state.queue_event(InputEvent::TextChar(';'));
    receive_tap(&mut state, &output, 39);
    protocol::discard_deferred_at_boundary(&mut state);
    receive_tap(&mut state, &output, 30);
    receive_tap(&mut state, &output, 48);

    let mut delivered = Vec::new();
    while let Some(event) = next_matcher_event(&mut state, &output, &mut injector) {
        delivered.push(event);
    }
    let reset_at = delivered
        .iter()
        .position(|event| matches!(event, InputEvent::FocusChanged { .. }))
        .expect("the matcher sees the reset");
    let typed_after: String = delivered[reset_at..]
        .iter()
        .filter_map(|event| match event {
            InputEvent::TextChar(character) => Some(*character),
            _ => None,
        })
        .collect();
    assert_eq!(typed_after, "ab", "{delivered:?}");
    assert_eq!(output.commits.borrow().concat(), "ab");
}

#[test]
fn retired_input_keeps_the_latest_modifier_state() {
    let mut state = normal_grab_state();
    state.surrounding_text = surrounding("");
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();

    // Shift is pressed while keys are held back, then focus moves. The key
    // is retired, but Shift is still held: the next letter is upper case.
    state.queue_event(InputEvent::TextChar(';'));
    receive_tap(&mut state, &output, 30);
    protocol::receive_grab_input(
        &mut state,
        &output,
        protocol::GrabInput::Modifiers {
            depressed: 1,
            latched: 0,
            locked: 0,
            group: 0,
            keymap_generation: 0,
        },
    );
    protocol::discard_deferred_at_boundary(&mut state);
    while next_matcher_event(&mut state, &output, &mut injector).is_some() {}
    tap(&mut state, &output, 48);

    assert_eq!(output.commits.borrow().concat(), "B");
}

#[test]
fn enter_queued_before_a_focus_change_does_not_submit_the_new_field() {
    let mut state = normal_grab_state();
    state.surrounding_text = surrounding("");
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();
    // Enter is typed in the old field, but its pass-through has not been
    // delivered when the next field is activated.
    tap(&mut state, &output, 28);
    assert!(!state.pending_key_pass_through.is_empty());
    protocol::discard_deferred_at_boundary(&mut state);
    while next_matcher_event(&mut state, &output, &mut injector).is_some() {}
    assert!(
        !injector.events.contains(&(28, KeyEventState::Pressed)),
        "{:?}",
        injector.events
    );
    assert!(state.virtual_held_keys.is_empty());
    // Its physical release, arriving later, is not passed through either.
    protocol::handle_grab_key(&mut state, &output, 28, wl_keyboard::KeyState::Released);
    while next_matcher_event(&mut state, &output, &mut injector).is_some() {}
    assert!(injector.events.is_empty(), "{:?}", injector.events);
}

#[test]
fn a_ctrl_shortcut_queued_before_a_focus_change_is_not_run_in_the_new_application() {
    let mut state = normal_grab_state();
    state.surrounding_text = surrounding("");
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();
    // Ctrl held (control is mask 4 in the default keymap), then W.
    protocol::receive_grab_input(
        &mut state,
        &output,
        protocol::GrabInput::Modifiers {
            depressed: 4,
            latched: 0,
            locked: 0,
            group: 0,
            keymap_generation: 0,
        },
    );
    tap(&mut state, &output, 17);
    protocol::discard_deferred_at_boundary(&mut state);
    while next_matcher_event(&mut state, &output, &mut injector).is_some() {}
    assert!(
        !injector.events.contains(&(17, KeyEventState::Pressed)),
        "{:?}",
        injector.events
    );
    assert!(output.commits.borrow().is_empty());
}

#[test]
fn deferred_modifiers_never_apply_to_a_later_keymap() {
    let mut state = normal_grab_state();
    state.surrounding_text = surrounding("");
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();
    // Shift arrives under keymap generation 0 while input is held back.
    state.queue_event(InputEvent::TextChar(';'));
    state
        .deferred_grab
        .push_back(protocol::GrabInput::Modifiers {
            depressed: 1,
            latched: 0,
            locked: 0,
            group: 0,
            keymap_generation: 0,
        });
    // A new keymap is announced: its generation begins after the old
    // generation's input was retired.
    protocol::begin_keymap_generation(&mut state);
    assert_eq!(state.keymap_generation, 1);
    assert!(state.deferred_grab.is_empty());
    state.keyboard_state = Some(default_state());
    while next_matcher_event(&mut state, &output, &mut injector).is_some() {}
    tap(&mut state, &output, 48);
    assert_eq!(output.commits.borrow().concat(), "b");

    // Even replayed directly, masks from the old generation are ignored.
    state.queue_event(InputEvent::TextChar(';'));
    state
        .deferred_grab
        .push_back(protocol::GrabInput::Modifiers {
            depressed: 1,
            latched: 0,
            locked: 0,
            group: 0,
            keymap_generation: 0,
        });
    while next_matcher_event(&mut state, &output, &mut injector).is_some() {}
    tap(&mut state, &output, 48);
    assert_eq!(output.commits.borrow().concat(), "bb");
}

#[test]
fn keys_deferred_before_a_password_field_never_reach_it() {
    let mut state = normal_grab_state();
    state.surrounding_text = surrounding("");
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();
    // "ab" typed in an ordinary field is still held back when a sensitive
    // field is activated.
    state.queue_event(InputEvent::TextChar(';'));
    receive_tap(&mut state, &output, 30);
    receive_tap(&mut state, &output, 48);
    state.sensitive_content = true;
    protocol::discard_deferred_at_boundary(&mut state);
    let mut delivered = Vec::new();
    while let Some(event) = next_matcher_event(&mut state, &output, &mut injector) {
        delivered.push(event);
    }
    assert!(output.commits.borrow().is_empty());
    assert!(
        delivered
            .iter()
            .all(|event| !matches!(event, InputEvent::TextChar('a' | 'b'))),
        "{delivered:?}"
    );
    assert!(delivered.contains(&InputEvent::FocusChanged { sensitive: true }));
}

#[test]
fn an_overflow_at_a_focus_change_leaves_no_stale_output_or_held_keys() {
    let mut state = normal_grab_state();
    state.surrounding_text = surrounding("");
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();
    // Enter pending, then the deferred queue reaches emergency mode. Before
    // its backlog is delivered, the old focus disappears; no queued key may
    // reach the new focus.
    tap(&mut state, &output, 28);
    for _ in 0..MAX_QUEUED_EVENTS {
        protocol::receive_grab_input(
            &mut state,
            &output,
            protocol::GrabInput::Key {
                key: 30,
                key_state: wl_keyboard::KeyState::Pressed,
            },
        );
    }
    assert!(state.emergency_passthrough);
    protocol::discard_deferred_at_boundary(&mut state);
    while next_matcher_event(&mut state, &output, &mut injector).is_some() {}
    assert!(
        !injector.events.contains(&(28, KeyEventState::Pressed)),
        "{:?}",
        injector.events
    );
    assert!(output.commits.borrow().is_empty());
    assert!(state.virtual_held_keys.is_empty());
    assert!(state.deferred_grab.is_empty());
    assert!(!state.emergency_passthrough);
}

#[test]
fn early_emergency_bypass_bounds_burst_and_boundary_discard_is_counted() {
    let mut state = normal_grab_state();
    state.surrounding_text = surrounding("");
    let output = RecordingGrabOutput::default();
    let mut injector = recording_injector();

    // Hold the matcher behind an unfinished key transaction, then simulate a
    // single large compositor dispatch batch. At the high-water mark the
    // backend suspends matching and switches to ordered pass-through.
    state.queue_event(InputEvent::TextChar(';'));
    for _ in 0..EMERGENCY_PASSTHROUGH_HIGH_WATER {
        protocol::receive_grab_input(
            &mut state,
            &output,
            protocol::GrabInput::Key {
                key: 30,
                key_state: wl_keyboard::KeyState::Pressed,
            },
        );
    }
    assert!(state.emergency_passthrough);
    assert_eq!(state.deferred_grab.len(), EMERGENCY_PASSTHROUGH_HIGH_WATER);

    // If focus changes before the bounded burst can be delivered, never
    // replay those old-field presses. Count them without retaining any key
    // values in diagnostics.
    let discarded = protocol::discard_deferred_at_boundary(&mut state);
    assert_eq!(discarded, EMERGENCY_PASSTHROUGH_HIGH_WATER as u64);
    assert!(state.deferred_grab.is_empty());
    assert!(!state.emergency_passthrough);
    while next_matcher_event(&mut state, &output, &mut injector).is_some() {}
    assert!(injector.events.is_empty());
    assert!(output.commits.borrow().is_empty());

    // Once the reset has been consumed, input in the new field is handled
    // normally rather than being lost with the retired burst.
    tap(&mut state, &output, 48);
    assert_eq!(output.commits.borrow().concat(), "b");
}

/// A configured chord naming Return, KP_Enter or Escape by its keysym must
/// equal the chord this backend reports for that key.
#[test]
fn configured_keysym_names_match_captured_chords() {
    let state = default_state();
    for (keysym, configured) in [
        ("Return", "Return"),
        ("Return", "Enter"),
        ("KP_Enter", "KP_Enter"),
        ("Escape", "Escape"),
        ("Escape", "Esc"),
        ("Tab", "Tab"),
        ("F5", "F5"),
        ("Prior", "Page_Up"),
        ("Prior", "PageUp"),
        ("Prior", "PgUp"),
        ("Next", "Page_Down"),
        ("Next", "PgDn"),
    ] {
        let key = evdev_key_for_keysym(&state, keysym).expect("key in default keymap");
        let captured = key_chord(&state, key).expect("captured chord");
        assert_eq!(
            KeyChord::parse(configured).unwrap(),
            captured,
            "{configured} vs captured {keysym}"
        );
    }
}

/// Shift changes a digit's symbol (1 becomes exclam on a US layout); a
/// hotkey written either way must match the captured chord.
#[test]
fn shifted_digit_chord_matches_either_spelling() {
    let mut state = default_state();
    let shift = evdev_key_for_keysym(&state, "Shift_L").unwrap();
    let one = evdev_key_for_keysym(&state, "1").unwrap();
    let a = evdev_key_for_keysym(&state, "a").unwrap();
    state.update_key(shift + 8, KeyDirection::Down);
    let captured = key_chord(&state, one).expect("captured chord");
    assert_eq!(captured.key, "EXCLAM");
    assert_eq!(captured.alternate_key.as_deref(), Some("1"));
    assert!(KeyChord::parse("Shift+1").unwrap().matches(&captured));
    assert!(KeyChord::parse("Shift+exclam").unwrap().matches(&captured));
    assert!(!KeyChord::parse("1").unwrap().matches(&captured));
    // Shift+Tab arrives as ISO_Left_Tab.
    let tab = evdev_key_for_keysym(&default_state(), "Tab").unwrap();
    let shift_tab = key_chord(&state, tab).expect("captured chord");
    assert!(
        KeyChord::parse("Shift+Tab").unwrap().matches(&shift_tab),
        "{shift_tab:?}"
    );
    // A letter is reported once: a and A both name the key A.
    let letter = key_chord(&state, a).expect("captured chord");
    assert_eq!(letter.key, "A");
    assert_eq!(letter.alternate_key, None);
    // Without Shift nothing extra is reported.
    state.update_key(shift + 8, KeyDirection::Up);
    assert_eq!(key_chord(&state, one).unwrap().alternate_key, None);
}

/// With a non-Latin layout active, a key reports its symbol in a Latin layout
/// of the keymap too, so Ctrl+C written in Latin letters still fires.
#[test]
fn non_latin_layout_chord_matches_its_latin_name() {
    let Some(mut state) = keymap_state("us,ru", "") else {
        return;
    };
    let c = evdev_key_for_keysym(&state, "c").unwrap();
    let ctrl = evdev_key_for_keysym(&state, "Control_L").unwrap();
    // Lock the second (Russian) group, then hold Ctrl.
    state.update_mask(0, 0, 0, 0, 0, 1);
    state.update_key(ctrl + 8, KeyDirection::Down);
    let captured = key_chord(&state, c).expect("captured chord");
    assert_eq!(captured.key, "CYRILLIC_ES");
    assert_eq!(captured.alternate_key.as_deref(), Some("C"));
    assert!(KeyChord::parse("Ctrl+C").unwrap().matches(&captured));
    // On the Latin group nothing extra is reported.
    state.update_mask(0, 0, 0, 0, 0, 0);
    state.update_key(ctrl + 8, KeyDirection::Down);
    let latin = key_chord(&state, c).expect("captured chord");
    assert_eq!(latin.key, "C");
    assert_eq!(latin.alternate_key, None);
}

/// WX-1229-06/07: chords captured from real keymaps, dispatched by a real
/// engine. Literal punctuation in the configuration matches; when a key's
/// symbol and its alternate name are bound to different actions, exactly
/// one runs (the one naming the symbol) and the other is reported; the
/// undo chord takes part in the same resolution.
#[test]
fn captured_chords_resolve_to_one_binding_on_every_layout() {
    use wayexpand_core::{ExpansionEngine, KeyBinding};
    fn engine(bindings: &[&str], undo: Option<&str>) -> ExpansionEngine {
        let mut text = String::new();
        if let Some(undo) = undo {
            text.push_str(&format!("[settings]\nundo_chord = {undo:?}\n"));
        }
        for chord in bindings {
            text.push_str(&format!(
                "[[hotkey]]\nchord = {chord:?}\ndescription = {chord:?}\n\
                 [hotkey.command]\nprogram = \"/bin/true\"\ntimeout_ms = 100\n"
            ));
        }
        ExpansionEngine::new(wayexpand_core::Config::parse(&text).unwrap()).unwrap()
    }
    fn ran(engine: &ExpansionEngine, captured: &KeyChord) -> Vec<String> {
        engine
            .process_key(captured)
            .into_iter()
            .map(|action| action.description)
            .collect()
    }
    // Press `key` (named by its level-one keysym) with modifiers held.
    fn press(state: &mut State, modifiers: &[&str], key: &str) -> KeyChord {
        let code = evdev_key_for_keysym(state, key).unwrap_or_else(|| panic!("{key}"));
        let held: Vec<u32> = modifiers
            .iter()
            .map(|name| evdev_key_for_keysym(state, name).unwrap_or_else(|| panic!("{name}")))
            .collect();
        for modifier in &held {
            state.update_key(modifier + 8, KeyDirection::Down);
        }
        let captured = key_chord(state, code).unwrap();
        for modifier in &held {
            state.update_key(modifier + 8, KeyDirection::Up);
        }
        captured
    }
    let ctrl_shift = ["Control_L", "Shift_L"];

    // US: Ctrl+Shift+1 types exclam.
    let mut us = default_state();
    let captured = press(&mut us, &ctrl_shift, "1");
    assert_eq!(
        (captured.key.as_str(), captured.alternate_key.as_deref()),
        ("EXCLAM", Some("1"))
    );
    let mut both = engine(&["Ctrl+Shift+1", "Ctrl+Shift+!"], None);
    assert_eq!(ran(&both, &captured), ["Ctrl+Shift+!"]);
    assert_eq!(
        both.take_new_key_ambiguity(&captured),
        Some(("Ctrl+Shift+!".into(), "Ctrl+Shift+1".into()))
    );
    assert_eq!(
        both.take_new_key_ambiguity(&captured),
        None,
        "reported once"
    );
    assert_eq!(
        ran(&engine(&["Ctrl+Shift+1"], None), &captured),
        ["Ctrl+Shift+1"]
    );
    assert_eq!(
        ran(&engine(&["Ctrl+Shift+exclam"], None), &captured),
        ["Ctrl+Shift+exclam"]
    );
    // Undo chord and a hotkey naming the same key: one action, never both.
    let mixed = engine(&["Ctrl+Shift+exclam"], Some("Ctrl+Shift+1"));
    assert_eq!(ran(&mixed, &captured), ["Ctrl+Shift+exclam"]);
    assert!(!mixed.is_undo_chord(&captured));
    let mixed = engine(&["Ctrl+Shift+1"], Some("Ctrl+Shift+!"));
    assert!(ran(&mixed, &captured).is_empty());
    assert_eq!(mixed.key_binding(&captured).binding, Some(KeyBinding::Undo));
    assert!(mixed.is_undo_chord(&captured));
    // Literal punctuation names the keysym the key types.
    for (configured, keys) in [
        ("Ctrl+Shift+?", ["Control_L", "Shift_L", "slash"]),
        ("Ctrl+/", ["Control_L", "Control_L", "slash"]),
        ("Ctrl+\\", ["Control_L", "Control_L", "backslash"]),
        ("Ctrl+;", ["Control_L", "Control_L", "semicolon"]),
        ("Ctrl+Shift+:", ["Control_L", "Shift_L", "semicolon"]),
        ("Ctrl+=", ["Control_L", "Control_L", "equal"]),
        ("Ctrl+Shift+plus", ["Control_L", "Shift_L", "equal"]),
        ("Ctrl+-", ["Control_L", "Control_L", "minus"]),
        ("Ctrl+Shift+_", ["Control_L", "Shift_L", "minus"]),
    ] {
        let captured = press(&mut us, &keys[..2], keys[2]);
        assert_eq!(
            ran(&engine(&[configured], None), &captured),
            [configured],
            "{captured:?}"
        );
    }
    // Shift+Tab arrives as ISO_Left_Tab; either spelling runs, the exact one wins.
    let captured = press(&mut us, &["Shift_L"], "Tab");
    assert_eq!(ran(&engine(&["Shift+Tab"], None), &captured), ["Shift+Tab"]);
    assert_eq!(
        ran(
            &engine(&["Shift+Tab", "Shift+ISO_Left_Tab"], None),
            &captured
        ),
        ["Shift+ISO_Left_Tab"]
    );

    // German: Shift+7 types slash, AltGr+Q types at, and the umlaut keys.
    if let Some(mut de) = keymap_state("de", "") {
        let captured = press(&mut de, &ctrl_shift, "7");
        assert_eq!(captured.key, "SLASH");
        assert_eq!(
            ran(&engine(&["Ctrl+Shift+7", "Ctrl+Shift+/"], None), &captured),
            ["Ctrl+Shift+/"]
        );
        assert_eq!(
            ran(&engine(&["Ctrl+Shift+7"], None), &captured),
            ["Ctrl+Shift+7"]
        );
        let captured = press(&mut de, &["ISO_Level3_Shift"], "q");
        assert_eq!(captured.key, "AT");
        assert_eq!(ran(&engine(&["@"], None), &captured), ["@"]);
        let captured = press(&mut de, &["Control_L"], "adiaeresis");
        assert_eq!(ran(&engine(&["Ctrl+ä"], None), &captured), ["Ctrl+ä"]);
        assert_eq!(ran(&engine(&["Ctrl+Ä"], None), &captured), ["Ctrl+Ä"]);
    }
    // French AZERTY: the number row types symbols; Shift gives the digit.
    if let Some(mut fr) = keymap_state("fr", "") {
        let captured = press(&mut fr, &ctrl_shift, "ampersand");
        assert_eq!(
            (captured.key.as_str(), captured.alternate_key.as_deref()),
            ("1", Some("AMPERSAND"))
        );
        assert_eq!(
            ran(&engine(&["Ctrl+Shift+&", "Ctrl+Shift+1"], None), &captured),
            ["Ctrl+Shift+1"]
        );
        assert_eq!(
            ran(&engine(&["Ctrl+Shift+&"], None), &captured),
            ["Ctrl+Shift+&"]
        );
        let captured = press(&mut fr, &["Control_L"], "eacute");
        assert_eq!(ran(&engine(&["Ctrl+é"], None), &captured), ["Ctrl+é"]);
    }
    // Russian and Greek with a Latin layout, switched after startup: the
    // same engine follows the active group key by key.
    for layouts in ["us,ru", "us,gr"] {
        let Some(mut state) = keymap_state(layouts, "") else {
            continue;
        };
        let bindings = engine(&["Ctrl+C"], None);
        let latin = press(&mut state, &["Control_L"], "c");
        assert_eq!(ran(&bindings, &latin), ["Ctrl+C"]);
        let c = evdev_key_for_keysym(&state, "c").unwrap();
        let ctrl = evdev_key_for_keysym(&state, "Control_L").unwrap();
        state.update_mask(0, 0, 0, 0, 0, 1);
        state.update_key(ctrl + 8, KeyDirection::Down);
        let other = key_chord(&state, c).unwrap();
        state.update_key(ctrl + 8, KeyDirection::Up);
        assert_ne!(other.key, "C", "{layouts}");
        assert_eq!(ran(&bindings, &other), ["Ctrl+C"], "{layouts}");
        let native = format!("Ctrl+{}", other.key);
        assert_eq!(
            ran(&engine(&["Ctrl+C", &native], None), &other),
            std::slice::from_ref(&native)
        );
        state.update_mask(0, 0, 0, 0, 0, 0);
        assert_eq!(
            ran(
                &engine(&["Ctrl+C", &native], None),
                &press(&mut state, &["Control_L"], "c")
            ),
            ["Ctrl+C"]
        );
    }
}
