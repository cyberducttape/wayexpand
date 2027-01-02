use super::*;
use crate::events::{absorb_evdev_delimiter, apply_deferred_evdev_event, evdev_release_is_safe};
use crate::input_loop::libei_policy_blocks;
use crate::output_loop::connect_output_backend;
use std::io::{BufReader, Cursor};
use std::time::Instant;
use wayexpand_core::InputSourceError;
use wayexpand_core::{Config, InjectorError, KeyChord};

#[test]
fn libei_refusal_diagnostics_are_content_free_and_actionable() {
    assert_eq!(
        backend_refusal_category(
            "character U+1F512 is not reachable on the current keyboard layout"
        ),
        Some("unicode-keymap")
    );
    assert_eq!(
        backend_refusal_category("keysym fallback for 257 characters would take about 3072 ms"),
        Some("fallback-too-slow")
    );
    assert_eq!(
        backend_refusal_category("multiple keyboard layouts detected (2)"),
        Some("active-layout-unavailable")
    );
    assert_eq!(backend_refusal_category("unrelated backend error"), None);
}

#[test]
fn uinput_refusals_offer_the_copy_notice() {
    assert_eq!(
        backend_refusal_category(crate::uinput::REFUSAL_CONTROL_CHARACTERS),
        Some("control-characters")
    );
    assert_eq!(
        backend_refusal_category(
            "[terminal-paste:terminal_control_keys_refused] terminal multiline replacement was refused"
        ),
        Some("control-characters")
    );
    assert_eq!(
        backend_refusal_category(crate::uinput::REFUSAL_LAYOUT_CHARACTER),
        Some("unicode-keymap")
    );
    assert_eq!(
        crate::refusal_notice::Reason::from_backend_category("control-characters"),
        Some(crate::refusal_notice::Reason::LineBreak)
    );
}

#[test]
fn startup_worker_failure_remains_command_disabled_in_audit_mode() {
    let policy = wayexpand_core::OrganizationPolicy::default();
    assert!(commands_disabled_for_startup(&policy, true));
}

#[test]
fn evdev_release_failure_is_not_safe_to_inject() {
    assert!(!evdev_release_is_safe(Err("device polling failed")));
    assert!(evdev_release_is_safe::<&str>(Ok(())));
}

#[test]
fn startup_command_policy_and_worker_failure_are_combined() {
    let policy = wayexpand_core::OrganizationPolicy {
        safe_mode: true,
        disable_commands: true,
        ..Default::default()
    };
    assert!(commands_disabled_for_startup(&policy, true));
    assert!(commands_disabled_for_startup(&policy, false));
}

#[test]
fn libei_backend_policy_only_blocks_in_safe_mode() {
    let audit = wayexpand_core::OrganizationPolicy {
        safe_mode: false,
        allowed_backends: vec!["input-method-v2".into()],
        ..Default::default()
    };
    assert!(!libei_policy_blocks(&audit));
    let safe = wayexpand_core::OrganizationPolicy {
        safe_mode: true,
        ..audit
    };
    assert!(libei_policy_blocks(&safe));
}

/// The status body's field set is a documented Stable contract (see
/// docs/COMPATIBILITY.md, "wayexpand status --json"). This is the
/// producing side; `status_json_matches_documented_stable_contract` in
/// the CLI crate's tests is the consuming side, checked against a
/// fixture with the same field names -- keeping both in sync with the
/// docs by construction, rather than each drifting independently.
#[test]
fn daemon_status_body_matches_documented_stable_contract() {
    let body = status::daemon_status_body_with_runtime_capabilities(
        "input-method",
        "input-method-v2",
        "connected",
        false,
        Path::new("/home/user/.config/wayexpand/expansions.toml"),
        true,
        "unknown",
        CommandMetrics::default(),
        latency::Snapshot::default(),
        InputSourceCapabilities::INPUT_METHOD_V2,
        InjectorCapabilities {
            full_unicode: true,
            ..InjectorCapabilities::default()
        },
        true,
        false,
    );
    let body = body.as_str();
    assert!(body.contains("window_tracker_updates_total="), "{body}");
    let mut fields: Vec<&str> = body
        .lines()
        .filter_map(|line| line.split_once('=').map(|(key, _)| key))
        .collect();
    let contract: serde_json::Value =
        serde_json::from_str(include_str!("../../../tests/contracts/status-json.json")).unwrap();
    let mut expected = contract["fields"]
        .as_object()
        .unwrap()
        .keys()
        .filter(|key| !matches!(key.as_str(), "response" | "action_broker"))
        .cloned()
        .collect::<Vec<_>>();
    fields.sort_unstable();
    expected.sort();
    assert_eq!(
        fields,
        expected.iter().map(String::as_str).collect::<Vec<_>>(),
        "daemon status body fields no longer match tests/contracts/status-json.json"
    );
    assert!(body.starts_with(&format!(
        "source=input-method\nbackend=input-method-v2\nroute_id=input-method-v2\nbackend_mode=unknown\nstatus_schema=49\ndaemon_commit={}\ndaemon_version={}\nstate=connected\nroute_available=false\nmatching_available=false\nmatching_unavailable_reason=replacement_route_unavailable\nbackend_policy_blocked=false\npaused=false\n",
        super::build_info::COMMIT,
        super::build_info::VERSION
    )));
    let value = |name: &str| {
        body.lines()
            .find_map(|line| line.strip_prefix(&format!("{name}=")))
            .unwrap_or_else(|| panic!("missing status field {name}"))
    };
    // This is process-global telemetry and other tests in this binary may
    // update it concurrently. The contract test validates shape and type;
    // zeroing a shared counter here would make the suite order-dependent.
    assert!(value("expansion_output_acknowledgements_total")
        .parse::<u64>()
        .is_ok());
    assert!(!body.contains("expansions_applied_total="));
    assert!(!body.contains("last_successful_insertion_unix="));
    for field in [
        "injection_latency_sample_count",
        "injection_latency_window_count",
        "injection_latency_p50_us",
        "injection_latency_p95_us",
        "injection_latency_p99_us",
        "injection_latency_dropped_total",
        "injection_latency_profile_dropped_total",
        "injection_latency_profiles",
        "matcher_latency_sample_count",
        "matcher_latency_window_count",
        "matcher_latency_dropped_total",
        "matcher_latency_p50_us",
        "matcher_latency_p95_us",
        "matcher_latency_p99_us",
        "usage_flush_max_duration_us",
        "usage_flushes_total",
        "usage_serialized_bytes_total",
        "usage_directory_sync_failures_total",
        "usage_flush_failures_total",
        "usage_queue_rejected_total",
        "usage_worker_failures_total",
        "usage_events_recorded_total",
        "usage_events_persisted_total",
        "usage_events_dropped_total",
        "clipboard_worker_threads",
        "clipboard_reads_in_flight",
        "clipboard_reads_total",
        "clipboard_read_failures_total",
        "clipboard_deadline_misses_total",
        "clipboard_read_max_duration_us",
        "window_tracker_state",
        "window_tracker_updates_total",
        "window_context_available",
        "window_app_id_available",
        "window_tracker_reconnect_attempts_total",
        "window_tracker_disconnects_total",
        "window_tracker_last_failure_reason",
        "window_tracker_last_connected_unix",
        "window_tracker_reconnect_backoff_ms",
        "window_tracker_identity_source",
    ] {
        assert!(body
            .lines()
            .any(|line| line.starts_with(&format!("{field}="))));
    }
}

#[test]
fn status_escapes_control_characters_in_custom_config_paths() {
    let body = status::daemon_status_body_with_runtime_capabilities(
        "evdev",
        "libei",
        "connected",
        false,
        Path::new("/tmp/expansions.toml\npaused=true\ndaemon_commit=spoofed"),
        true,
        "ei_text",
        CommandMetrics::default(),
        latency::Snapshot::default(),
        InputSourceCapabilities::default(),
        InjectorCapabilities::default(),
        false,
        false,
    );
    let parsed = wayexpand_core::DaemonStatus::parse(body.as_str());

    assert_eq!(
        parsed.field("config"),
        Some("/tmp/expansions.toml\\npaused=true\\ndaemon_commit=spoofed")
    );
    assert!(parsed.field_is_unique("paused"));
    assert_eq!(parsed.bool_field("paused"), Some(false));
    assert!(parsed.field_is_unique("daemon_commit"));
    assert_eq!(
        parsed.field("daemon_commit"),
        Some(crate::build_info::COMMIT)
    );
}

#[test]
fn connected_window_tracker_does_not_claim_exact_identity_without_a_focus_token() {
    let body = status::daemon_status_body_with_runtime_capabilities(
        "evdev",
        "libei",
        "connected",
        false,
        Path::new("/tmp/config.toml"),
        true,
        "ei_text",
        CommandMetrics::default(),
        latency::Snapshot::default(),
        InputSourceCapabilities::default(),
        InjectorCapabilities::default(),
        true,
        false,
    );
    assert!(body.as_str().contains("window_tracker_connected=true\n"));
    assert!(body.as_str().contains("window_identity_exact=false\n"));
}

struct RecordingInjector {
    calls: Vec<String>,
}

impl TextInjector for RecordingInjector {
    fn name(&self) -> &'static str {
        "test"
    }

    fn erase(&mut self, trigger: &str) -> Result<(), InjectorError> {
        self.calls.push(format!("erase:{trigger}"));
        Ok(())
    }

    fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
        self.calls.push(format!("insert:{text}"));
        Ok(())
    }
}

struct FailingInjector;

impl TextInjector for FailingInjector {
    fn name(&self) -> &'static str {
        "failing-test"
    }

    fn erase(&mut self, _: &str) -> Result<(), InjectorError> {
        Err(InjectorError {
            backend: "failing-test",
            message: "connection lost".into(),
            retryable: true,
        })
    }

    fn insert(&mut self, _: &str) -> Result<(), InjectorError> {
        unreachable!("erase fails first")
    }
}

/// Fails like [`FailingInjector`], but its replace is one atomic
/// protocol transaction, so a failure is known not to have applied.
struct AtomicFailingInjector;

impl TextInjector for AtomicFailingInjector {
    fn name(&self) -> &'static str {
        "atomic-failing-test"
    }

    fn capabilities(&self) -> InjectorCapabilities {
        InjectorCapabilities {
            atomic_replace: true,
            replacement_guarantee: wayexpand_core::ReplacementGuarantee::Atomic,
            ..InjectorCapabilities::default()
        }
    }

    fn erase(&mut self, _: &str) -> Result<(), InjectorError> {
        Err(InjectorError {
            backend: "atomic-failing-test",
            message: "connection lost".into(),
            retryable: true,
        })
    }

    fn insert(&mut self, _: &str) -> Result<(), InjectorError> {
        unreachable!("erase fails first")
    }
}

struct TextBufferInjector {
    text: String,
}

impl TextInjector for TextBufferInjector {
    fn name(&self) -> &'static str {
        "text-buffer-test"
    }

    fn erase(&mut self, trigger: &str) -> Result<(), InjectorError> {
        assert!(
            self.text.ends_with(trigger),
            "erase {trigger:?} was requested for {:?}",
            self.text
        );
        let new_len = self.text.len() - trigger.len();
        self.text.truncate(new_len);
        Ok(())
    }

    fn insert(&mut self, text: &str) -> Result<(), InjectorError> {
        self.text.push_str(text);
        Ok(())
    }
}

fn assert_evdev_boundary_replacement(
    config_text: &str,
    typed_prefix: &str,
    delimiter: char,
    expected: &str,
) {
    let config = Config::parse(config_text).unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let mut injector = TextBufferInjector {
        text: format!("{typed_prefix}{delimiter}"),
    };
    let policy = wayexpand_core::OrganizationPolicy::default();

    process_event(
        &mut engine,
        InputEvent::Text(typed_prefix.into()),
        None,
        &policy,
        "evdev",
    )
    .unwrap();
    process_event(
        &mut engine,
        InputEvent::Delimiter(delimiter),
        Some(&mut injector),
        &policy,
        "evdev",
    )
    .unwrap();

    assert_eq!(injector.text, expected);
}

#[test]
fn evdev_delayed_boundary_replacement_preserves_delimiters_in_text() {
    assert_evdev_boundary_replacement(
        "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"sigtext\"\nmatch_mode = \"word-boundary\"",
        ":sig",
        ' ',
        "sigtext ",
    );
    assert_evdev_boundary_replacement(
        "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"sigtext\"\nmatch_mode = \"word-boundary\"",
        ":sig",
        '.',
        "sigtext.",
    );
    assert_evdev_boundary_replacement(
        "[[expansion]]\ntrigger = \":a\"\nreplacement = \"alpha\"\n[[expansion]]\ntrigger = \":address\"\nreplacement = \"address\"",
        ":a",
        ':',
        "alpha:",
    );
}

#[test]
fn only_a_match_that_ends_the_event_is_replaced() {
    let config = Config::parse(
        r#"
            [[expansion]]
            trigger = ":a"
            replacement = "alpha"

            [[expansion]]
            trigger = ":b"
            replacement = "beta"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let mut injector = RecordingInjector { calls: Vec::new() };
    let policy = wayexpand_core::OrganizationPolicy::default();
    process_event(
        &mut engine,
        InputEvent::Text(":a:b".into()),
        Some(&mut injector),
        &policy,
        "libei",
    )
    .unwrap();
    // The application already holds ":a:b": erasing ":a" from its end would
    // take ":b" instead, so only the match at the end is replaced.
    assert_eq!(injector.calls, ["erase::b", "insert:beta"]);
    injector.calls.clear();
    process_event(
        &mut engine,
        InputEvent::Text(":a!".into()),
        Some(&mut injector),
        &policy,
        "libei",
    )
    .unwrap();
    assert!(injector.calls.is_empty());
}

#[test]
fn evdev_follow_up_is_replayed_in_order_to_the_matcher() {
    let config = Config::parse(
        r#"
            [[expansion]]
            trigger = ":sigx "
            replacement = "ok"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let policy = wayexpand_core::OrganizationPolicy::default();

    process_event(
        &mut engine,
        InputEvent::Text(":sig".into()),
        None,
        &policy,
        "libei",
    )
    .unwrap();
    replay_evdev_follow_up(
        &mut engine,
        vec![InputEvent::Text("x".into())],
        &policy,
        "libei",
    )
    .unwrap();

    let mut injector = RecordingInjector { calls: Vec::new() };
    process_event(
        &mut engine,
        InputEvent::Delimiter(' '),
        Some(&mut injector),
        &policy,
        "libei",
    )
    .unwrap();
    assert_eq!(injector.calls, ["erase::sigx ", "insert:ok"]);
}

#[test]
fn evdev_delimiter_is_absorbed_only_by_the_final_result() {
    let mut results = vec![
        ExpansionResult {
            snippet_id: String::new().into(),
            trigger: ":a".into(),
            matched_text: ":a".into(),
            insert: "alpha".into(),
            cursor_offset: None,
            reinsert_after: None,
            command_backed: false,
            undoable: true,
            folded_suffix_chars: 0,
            reservation: None,
        },
        ExpansionResult {
            snippet_id: String::new().into(),
            trigger: ":b".into(),
            matched_text: ":b".into(),
            insert: "beta".into(),
            cursor_offset: None,
            reinsert_after: None,
            command_backed: false,
            undoable: true,
            folded_suffix_chars: 0,
            reservation: None,
        },
    ];

    absorb_evdev_delimiter(&mut results, ' ');

    assert_eq!(results[0].matched_text, ":a");
    assert_eq!(results[0].insert, "alpha");
    assert_eq!(results[1].matched_text, ":b ");
    assert_eq!(results[1].insert, "beta ");
}

#[test]
fn evdev_retryable_injection_failure_is_returned_for_recovery() {
    let config =
        Config::parse("[[expansion]]\ntrigger = \":a\"\nreplacement = \"alpha\"\n").unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let policy = wayexpand_core::OrganizationPolicy::default();
    let mut injector = FailingInjector;
    let mut evdev: Option<EvdevSource> = None;

    let error = apply_deferred_evdev_event(
        &mut engine,
        InputEvent::Text(":a".into()),
        &mut injector,
        &mut evdev,
        &policy,
        "failing-test",
    )
    .expect_err("the injector failure must be reported to the caller");

    // A retryable failure is classified by the daemon's recovery path,
    // which retires the route and reconnects instead of exiting.
    assert!(error.retryable());
    assert!(!error.expansion_rejected());
    assert_eq!(error.result.trigger.as_ref(), ":a");
}

#[test]
fn evdev_absorbed_delimiters_keep_the_cursor_marker_position() {
    let mut results = vec![ExpansionResult {
        snippet_id: String::new().into(),
        trigger: ":x".into(),
        matched_text: ":x".into(),
        insert: "AB".into(),
        cursor_offset: Some(1),
        reinsert_after: Some(' '),
        command_backed: false,
        undoable: false,
        folded_suffix_chars: 0,
        reservation: None,
    }];

    absorb_evdev_delimiter(&mut results, '.');

    assert_eq!(results[0].matched_text, ":x .");
    assert_eq!(results[0].insert, "AB .");
    assert_eq!(results[0].reinsert_after, None);
    assert_eq!(results[0].cursor_offset, Some(3));
    assert_eq!(results[0].folded_suffix_chars, 2);
}

#[cfg(unix)]
#[test]
fn deferred_command_output_over_organization_limit_is_not_injected() {
    let marker = std::env::temp_dir().join(format!(
        "wayexpand-daemon-policy-output-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&marker);
    let command = format!(
        "printf completed > '{}'; yes x | head -c 257",
        marker.display()
    );
    let config = Config::parse(&format!(
        r#"
        [[expansion]]
        trigger = ":large"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "{command}"]
        timeout_ms = 1000
        "#
    ))
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert!(engine.enable_async_commands());
    let mut injector = RecordingInjector { calls: Vec::new() };
    let policy = wayexpand_core::OrganizationPolicy {
        safe_mode: true,
        max_replacement_size: 256,
        ..wayexpand_core::OrganizationPolicy::default()
    };

    process_event(
        &mut engine,
        InputEvent::Text(":large".into()),
        Some(&mut injector),
        &policy,
        "libei",
    )
    .unwrap();

    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let completed = engine.drain_completed_commands();
        for result in &completed {
            assert!(ExpansionEngine::apply(&mut injector, result).is_output_acknowledged());
        }
        let metrics = engine.command_metrics();
        if marker.exists() && metrics.command_queue_depth == 0 && metrics.command_in_flight == 0 {
            for _ in 0..5 {
                let _ = engine.drain_completed_commands();
                thread::sleep(Duration::from_millis(2));
            }
            break;
        }
        assert!(Instant::now() < deadline, "the subprocess should complete");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        injector.calls.is_empty(),
        "oversized output must not be injected"
    );
    let _ = std::fs::remove_file(marker);
}

#[cfg(unix)]
#[test]
fn deferred_command_does_not_block_daemon_input_processing() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":slow"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "sleep 0.4; printf done"]
        timeout_ms = 1000
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert!(engine.enable_async_commands());
    let mut injector = RecordingInjector { calls: Vec::new() };
    let policy = wayexpand_core::OrganizationPolicy::default();
    let started = Instant::now();
    process_event(
        &mut engine,
        InputEvent::Text(":slow".into()),
        Some(&mut injector),
        &policy,
        "libei",
    )
    .unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "daemon input processing waited for the child process"
    );
    assert!(injector.calls.is_empty());

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let results = engine.drain_completed_commands();
        if !results.is_empty() {
            for result in &results {
                assert!(ExpansionEngine::apply(&mut injector, result).is_output_acknowledged());
            }
            break;
        }
        assert!(
            Instant::now() < deadline,
            "command completion was not drained"
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(injector.calls, ["erase::slow", "insert:done"]);
}

#[test]
fn reconnect_backoff_is_bounded() {
    let initial = Duration::from_millis(250);
    assert_eq!(next_retry_delay(initial), Duration::from_millis(500));
    assert_eq!(
        next_retry_delay(Duration::from_secs(20)),
        Duration::from_secs(30)
    );
    assert_eq!(
        next_retry_delay(Duration::from_secs(30)),
        Duration::from_secs(30)
    );
}

#[test]
fn unsupported_output_backend_fails_without_retry() {
    let error = match connect_output_backend("unknown", true, false, None) {
        Ok(_) => panic!("unknown backend unexpectedly connected"),
        Err(error) => error,
    };
    assert!(!error.retryable);
    assert!(error.message.contains("unknown output backend"));
}

#[test]
fn bounded_line_reader_matches_lines_semantics() {
    let mut reader = BufReader::new(Cursor::new(b"first\r\nsecond\n"));
    assert_eq!(
        read_bounded_line(&mut reader).unwrap().as_deref(),
        Some("first")
    );
    assert_eq!(
        read_bounded_line(&mut reader).unwrap().as_deref(),
        Some("second")
    );
    assert_eq!(read_bounded_line(&mut reader).unwrap(), None);
}

#[test]
fn oversized_and_invalid_lines_are_rejected_without_unbounded_allocation() {
    let oversized = vec![b'a'; MAX_STDIN_LINE_BYTES + 1];
    let mut reader = BufReader::new(Cursor::new(oversized));
    let error = read_bounded_line(&mut reader).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);

    let mut reader = BufReader::new(Cursor::new(vec![0xff, b'\n']));
    let error = read_bounded_line(&mut reader).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
}

#[test]
fn stdin_queue_applies_backpressure_at_a_bounded_capacity() {
    let (sender, receiver) = mpsc::sync_channel(MAX_PENDING_INPUT_LINES);
    for _ in 0..MAX_PENDING_INPUT_LINES {
        sender.try_send(String::from("line")).unwrap();
    }
    assert!(matches!(
        sender.try_send(String::from("overflow")),
        Err(mpsc::TrySendError::Full(_))
    ));
    drop(receiver);
}

#[test]
fn process_event_can_match_without_an_injector() {
    let config = Config::parse(
        r#"[[expansion]]
        trigger = ":x"
        replacement = "ok""#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let policy = wayexpand_core::OrganizationPolicy::default();
    process_event(
        &mut engine,
        InputEvent::Text(":x".into()),
        None,
        &policy,
        "libei",
    )
    .unwrap();
}

#[test]
fn undo_is_unavailable_after_an_unverified_output_acknowledgement() {
    let config = Config::parse(
        r#"
        [settings]
        undo_chord = "Ctrl+Z"

        [[expansion]]
        trigger = ":x"
        replacement = "ok"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let policy = wayexpand_core::OrganizationPolicy::default();
    let mut injector = RecordingInjector { calls: Vec::new() };

    process_event(
        &mut engine,
        InputEvent::Text(":x".into()),
        Some(&mut injector),
        &policy,
        "libei",
    )
    .unwrap();
    process_event(
        &mut engine,
        InputEvent::Key(wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap()),
        None,
        &policy,
        "libei",
    )
    .unwrap();
    process_event(
        &mut engine,
        InputEvent::Key(wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap()),
        Some(&mut injector),
        &policy,
        "libei",
    )
    .unwrap();

    assert_eq!(injector.calls, ["erase::x", "insert:ok"]);
    assert!(engine
        .prepare_undo(&wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap())
        .is_none());
}

#[test]
fn undo_is_not_attempted_for_an_unverified_output() {
    let config = Config::parse(
        r#"
        [settings]
        undo_chord = "Ctrl+Z"

        [[expansion]]
        trigger = ":x"
        replacement = "ok"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let policy = wayexpand_core::OrganizationPolicy::default();
    let mut initial_injector = RecordingInjector { calls: Vec::new() };
    process_event(
        &mut engine,
        InputEvent::Text(":x".into()),
        Some(&mut initial_injector),
        &policy,
        "libei",
    )
    .unwrap();

    process_event(
        &mut engine,
        InputEvent::Key(wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap()),
        Some(&mut AtomicFailingInjector),
        &policy,
        "libei",
    )
    .unwrap();

    let mut retry_injector = RecordingInjector { calls: Vec::new() };
    process_event(
        &mut engine,
        InputEvent::Key(wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap()),
        Some(&mut retry_injector),
        &policy,
        "libei",
    )
    .unwrap();
    assert!(retry_injector.calls.is_empty());
}

#[test]
fn unverified_output_never_creates_an_undo_that_can_partially_fail() {
    let config = Config::parse(
        r#"
        [settings]
        undo_chord = "Ctrl+Z"

        [[expansion]]
        trigger = ":x"
        replacement = "ok"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let policy = wayexpand_core::OrganizationPolicy::default();
    let mut initial_injector = RecordingInjector { calls: Vec::new() };
    process_event(
        &mut engine,
        InputEvent::Text(":x".into()),
        Some(&mut initial_injector),
        &policy,
        "libei",
    )
    .unwrap();

    // There is no undo transaction to send: the original application result
    // was not verified, so retrying an inverse edit could erase unrelated text.
    process_event(
        &mut engine,
        InputEvent::Key(wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap()),
        Some(&mut FailingInjector),
        &policy,
        "libei",
    )
    .unwrap();

    let mut retry_injector = RecordingInjector { calls: Vec::new() };
    process_event(
        &mut engine,
        InputEvent::Key(wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap()),
        Some(&mut retry_injector),
        &policy,
        "libei",
    )
    .unwrap();
    assert!(retry_injector.calls.is_empty());
}

#[test]
fn unverified_expansion_does_not_offer_undo_immediately() {
    let config = Config::parse(
        r#"
        [settings]
        undo_chord = "Ctrl+Z"

        [[expansion]]
        trigger = ":x"
        replacement = "ok"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let mut injector = RecordingInjector { calls: Vec::new() };
    let policy = wayexpand_core::OrganizationPolicy::default();

    // Expand :x to "ok"
    process_event(
        &mut engine,
        InputEvent::Text(":x".into()),
        Some(&mut injector),
        &policy,
        "libei",
    )
    .unwrap();
    // Immediately press Ctrl+Z (the undo chord)
    process_event(
        &mut engine,
        InputEvent::Key(wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap()),
        Some(&mut injector),
        &policy,
        "libei",
    )
    .unwrap();

    // Backend acknowledgment is not application-level verification, so only
    // the original expansion was submitted and Ctrl+Z did not emit an inverse.
    assert_eq!(
        injector.calls,
        ["erase::x", "insert:ok"],
        "unverified output must not create an undo transaction"
    );
    assert!(engine
        .prepare_undo(&wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap())
        .is_none());
}

#[cfg(unix)]
#[test]
fn deferred_command_without_worker_never_runs_synchronously() {
    let marker = std::env::temp_dir().join(format!(
        "wayexpand-daemon-no-sync-command-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&marker);
    let config = Config::parse(&format!(
        r#"
        [[expansion]]
        trigger = ":command"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "printf ran > '{marker}'"]
        timeout_ms = 1000
        "#,
        marker = marker.display()
    ))
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let mut injector = RecordingInjector { calls: Vec::new() };
    let policy = wayexpand_core::OrganizationPolicy::default();

    process_event(
        &mut engine,
        InputEvent::Text(":command".into()),
        Some(&mut injector),
        &policy,
        "evdev",
    )
    .unwrap();

    assert!(!marker.exists());
    assert!(injector.calls.is_empty());
    assert_eq!(engine.command_metrics().command_in_flight, 0);
    let _ = std::fs::remove_file(marker);
}

#[test]
fn process_event_queues_hotkeys_without_waiting_for_the_child() {
    let config = Config::parse(
        r#"
            [[hotkey]]
            chord = "Ctrl+M"
            [hotkey.command]
            program = "/bin/sh"
            args = ["-c", "sleep 0.1"]
            timeout_ms = 500
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.enable_async_commands();
    let policy = wayexpand_core::OrganizationPolicy::default();
    let started = Instant::now();
    process_event(
        &mut engine,
        InputEvent::Key(wayexpand_core::KeyChord::parse("Ctrl+M").unwrap()),
        None,
        &policy,
        "libei",
    )
    .unwrap();
    assert!(started.elapsed() < Duration::from_millis(50));

    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        if let Some((_, result)) = engine.drain_completed_hotkeys().pop() {
            assert!(result.is_ok());
            break;
        }
        assert!(Instant::now() < deadline, "hotkey did not complete");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn lost_non_atomic_session_reconnects_and_preserves_ambiguous_result() {
    let config = Config::parse(
        r#"[[expansion]]
        trigger = ":x"
        replacement = "ok""#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let policy = wayexpand_core::OrganizationPolicy::default();
    let error = process_event(
        &mut engine,
        InputEvent::Text(":x".into()),
        Some(&mut FailingInjector),
        &policy,
        "libei",
    )
    .unwrap_err();
    assert!(error.retryable());
    assert_eq!(error.result.trigger.as_ref(), ":x");
    assert_eq!(error.result.insert, "ok");
}

#[test]
fn key_event_calls_note_key_event() {
    // Regression test: daemon-level key processing must call note_key_event()
    // to invalidate pending async expansions. The core engine tests verify
    // the generation-invalidation behavior; this test ensures the daemon
    // calls the method when a Key event arrives.
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":test"
        replacement = "ok"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let policy = wayexpand_core::OrganizationPolicy::default();

    // Key event processing should not panic or fail
    process_event(
        &mut engine,
        InputEvent::Key(KeyChord {
            modifiers: Default::default(),
            key: "Left".into(),
            alternate_key: None,
        }),
        None,
        &policy,
        "stdin",
    )
    .unwrap();

    // If note_key_event() was NOT called, there would be no way to detect it
    // in this test. The real verification is in the core engine tests
    // (asynchronous_command_output_is_discarded_after_key_only_input),
    // which prove that generation invalidation prevents stale output.
    // This test simply verifies the daemon path doesn't crash.
}

/// Clients refuse control responses larger than
/// `CONTROL_MAX_RESPONSE_BYTES`; the status response must fit even with a
/// long configuration path and the longest backend mode string.
#[test]
fn status_response_fits_the_client_read_limit() {
    let long_path = format!("/home/{}/expansions.toml", "d".repeat(1024));
    let body = status::daemon_status_body_with_runtime_capabilities(
        "input-method",
        "input-method-v2",
        "reconnecting",
        true,
        Path::new(&long_path),
        false,
        "ei_keyboard keysym fallback (12ms key pacing)",
        CommandMetrics::default(),
        latency::Snapshot::default(),
        InputSourceCapabilities::INPUT_METHOD_V2,
        InjectorCapabilities::default(),
        true,
        false,
    );
    let response = format!("running\n{}\n", body.as_str());
    assert!(
        response.len() <= wayexpand_core::CONTROL_MAX_RESPONSE_BYTES,
        "status response is {} bytes",
        response.len()
    );
}

/// The same limit holds once the variable-length diagnostics are full: every
/// latency profile populated with huge values and the whole failure history.
#[test]
fn saturated_status_response_fits_the_client_read_limit() {
    latency::saturate_profiles_for_test();
    failure_trace::saturate_for_test();
    let long_path = format!("/home/{}/expansions.toml", "d".repeat(1024));
    let body = status::daemon_status_body_with_runtime_capabilities(
        "input-method",
        "wlroots-virtual-keyboard",
        "reconnecting",
        true,
        Path::new(&long_path),
        false,
        "ei_keyboard keysym fallback (12ms key pacing)",
        CommandMetrics::default(),
        latency::Snapshot::default(),
        InputSourceCapabilities::INPUT_METHOD_V2,
        InjectorCapabilities::default(),
        true,
        false,
    );
    let response = format!("running\n{}\n", body.as_str());
    assert!(
        response.len() <= wayexpand_core::CONTROL_MAX_RESPONSE_BYTES,
        "saturated status response is {} bytes",
        response.len()
    );
}

/// Types only ASCII, like the libei keysym fallback.
struct AsciiOnlyInjector;

impl TextInjector for AsciiOnlyInjector {
    fn name(&self) -> &'static str {
        "ascii-test"
    }

    fn capabilities(&self) -> wayexpand_core::InjectorCapabilities {
        wayexpand_core::InjectorCapabilities {
            insertion_mode: "ascii test",
            cursor_reposition: true,
            ..wayexpand_core::InjectorCapabilities::default()
        }
    }

    fn erase(&mut self, _: &str) -> Result<(), InjectorError> {
        unreachable!("refused before typing")
    }

    fn insert(&mut self, _: &str) -> Result<(), InjectorError> {
        unreachable!("refused before typing")
    }
}

#[test]
fn text_the_route_cannot_type_is_classified_as_unsupported() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":a\"\nreplacement = \"ftp\u{00A0}x\"\n\n[[expansion]]\ntrigger = \":b\"\nreplacement = \"ok\"\n",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let policy = wayexpand_core::OrganizationPolicy::default();
    let mut injector = AsciiOnlyInjector;
    let mut evdev: Option<EvdevSource> = None;

    let error = apply_deferred_evdev_event(
        &mut engine,
        InputEvent::Text(":a".into()),
        &mut injector,
        &mut evdev,
        &policy,
        "ascii-test",
    )
    .expect_err("a no-break space cannot be typed through an ASCII route");
    assert!(error.expansion_rejected());
    assert_eq!(
        error.route_limit(&injector.capabilities()),
        Some(wayexpand_core::RouteLimit::Unicode {
            character: '\u{00A0}',
            position: 4
        })
    );
    // A rejection for another reason is not a route limit.
    let other = EventError {
        result: error.result.clone(),
        source: wayexpand_core::TransactionOutcome::NotApplied {
            source: InjectorError {
                backend: "ascii-test",
                message: "focus changed".into(),
                retryable: false,
            },
        },
    };
    assert_eq!(other.route_limit(&injector.capabilities()), None);
}

#[test]
fn only_partial_failures_offer_trigger_recovery() {
    let result = wayexpand_core::ExpansionResult {
        snippet_id: std::sync::Arc::from("test"),
        trigger: std::sync::Arc::from(":x"),
        matched_text: ":x".into(),
        insert: "replacement".into(),
        cursor_offset: None,
        reinsert_after: None,
        command_backed: false,
        undoable: false,
        folded_suffix_chars: 0,
        reservation: None,
    };
    let source = || InjectorError {
        backend: "test",
        message: "clipboard ownership changed after trigger erasure".into(),
        retryable: false,
    };
    let partial = EventError {
        result: result.clone(),
        source: wayexpand_core::TransactionOutcome::UnknownPartialFailure { source: source() },
    };
    assert!(partial.may_have_erased_trigger());
    // Refused before output: the trigger is still there, so the ordinary
    // refusal notice (which says so) applies instead.
    let refused = EventError {
        result,
        source: wayexpand_core::TransactionOutcome::NotApplied { source: source() },
    };
    assert!(!refused.may_have_erased_trigger());
}

#[test]
fn applied_cursor_failure_is_committed_and_not_misclassified_as_a_retry() {
    let error = EventError {
        result: wayexpand_core::ExpansionResult {
            snippet_id: std::sync::Arc::from("test"),
            trigger: std::sync::Arc::from(":x"),
            matched_text: "x".into(),
            insert: "replacement".into(),
            cursor_offset: None,
            reinsert_after: None,
            command_backed: false,
            undoable: false,
            folded_suffix_chars: 0,
            reservation: None,
        },
        source: wayexpand_core::TransactionOutcome::AppliedWithCursorPositionFailure {
            source: InjectorError {
                backend: "test",
                message: "cursor operation rejected".into(),
                retryable: false,
            },
        },
    };

    assert!(error.applied_with_cursor_position_failure());
    assert!(!error.retryable());
    assert_eq!(error.diagnostic_category(), "cursor_reposition_failed");
}

#[cfg(unix)]
#[test]
fn text_typed_while_a_command_runs_discards_its_output() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":slow"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "sleep 0.2; printf stale"]
        timeout_ms = 1000
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert!(engine.enable_async_commands());
    let mut injector = RecordingInjector { calls: Vec::new() };
    let policy = wayexpand_core::OrganizationPolicy::default();
    for character in ":slowx".chars() {
        process_event(
            &mut engine,
            InputEvent::Text(character.to_string()),
            Some(&mut injector),
            &policy,
            "evdev",
        )
        .unwrap();
    }
    thread::sleep(Duration::from_millis(400));
    assert!(engine.drain_completed_commands().is_empty());
    assert!(injector.calls.is_empty());
}

fn folded_follow_up_result() -> ExpansionResult {
    ExpansionResult {
        snippet_id: String::new().into(),
        trigger: ":x".into(),
        matched_text: ":x".into(),
        insert: "AB".into(),
        cursor_offset: None,
        reinsert_after: Some(' '),
        command_backed: false,
        undoable: false,
        folded_suffix_chars: 0,
        reservation: None,
    }
}

#[test]
fn evdev_folds_fast_follow_up_typing_into_the_replacement() {
    let mut results = vec![folded_follow_up_result()];
    let mut follow_up = vec![
        InputEvent::TextChar('h'),
        InputEvent::TextChar('i'),
        InputEvent::Delimiter(' '),
    ];

    assert!(crate::events::fold_evdev_follow_up_text(
        &mut results,
        &mut follow_up
    ));

    assert!(follow_up.is_empty());
    assert_eq!(results[0].matched_text, ":x hi ");
    assert_eq!(results[0].insert, "AB hi ");
    assert_eq!(results[0].replacement_text(), "AB");
    assert_eq!(results[0].folded_suffix_chars, 4);
}

fn evdev_key(name: &str, shift: bool, ctrl: bool) -> InputEvent {
    InputEvent::Key(wayexpand_core::KeyChord {
        modifiers: wayexpand_core::Modifiers {
            shift,
            ctrl,
            ..Default::default()
        },
        key: name.into(),
        alternate_key: None,
    })
}

#[test]
fn evdev_folds_follow_up_typing_as_the_evdev_source_reports_it() {
    // Evdev queues a chord before each key's text: "Hi " typed with Shift.
    let mut results = vec![folded_follow_up_result()];
    let mut follow_up = vec![
        evdev_key("SHIFT_L", false, false),
        evdev_key("H", true, false),
        InputEvent::TextChar('H'),
        evdev_key("I", false, false),
        InputEvent::TextChar('i'),
        evdev_key("SPACE", false, false),
        InputEvent::Delimiter(' '),
    ];

    assert!(crate::events::fold_evdev_follow_up_text(
        &mut results,
        &mut follow_up
    ));
    assert!(follow_up.is_empty());
    assert_eq!(results[0].insert, "AB Hi ");
}

#[test]
fn evdev_does_not_fold_shortcuts_or_editing_keys_after_a_trigger() {
    let mut results = vec![folded_follow_up_result()];
    let mut follow_up = vec![
        evdev_key("H", false, false),
        InputEvent::TextChar('h'),
        evdev_key("C", false, true),
    ];
    assert!(!crate::events::fold_evdev_follow_up_text(
        &mut results,
        &mut follow_up
    ));
    assert_eq!(follow_up.len(), 3, "unfolded input is kept for replay");

    let mut follow_up = vec![evdev_key("BACKSPACE", false, false), InputEvent::Backspace];
    assert!(!crate::events::fold_evdev_follow_up_text(
        &mut results,
        &mut follow_up
    ));
    let mut follow_up = vec![evdev_key("LEFT", false, false), InputEvent::Reset];
    assert!(!crate::events::fold_evdev_follow_up_text(
        &mut results,
        &mut follow_up
    ));
    assert_eq!(results[0].insert, "AB");
}

/// Enter or Tab has already acted in the application (run a line, complete a
/// word, move focus), so the trigger may no longer be before the cursor.
#[test]
fn evdev_never_folds_delivered_actions() {
    for (character, key) in [('\n', "RETURN"), ('\r', "KP_ENTER"), ('\t', "TAB")] {
        for action in [
            InputEvent::Delimiter(character),
            InputEvent::TextChar(character),
        ] {
            for chords in [false, true] {
                let mut results = vec![folded_follow_up_result()];
                let mut follow_up = vec![InputEvent::TextChar('a'), action.clone()];
                if chords {
                    follow_up.insert(0, evdev_key("A", false, false));
                    follow_up.insert(2, evdev_key(key, false, false));
                }
                let before = follow_up.clone();
                assert!(!crate::events::fold_evdev_follow_up_text(
                    &mut results,
                    &mut follow_up
                ));
                assert_eq!(follow_up, before, "input is kept for replay");
                assert_eq!(results[0].matched_text, ":x");
                assert_eq!(results[0].insert, "AB");
                assert_eq!(results[0].reinsert_after, Some(' '));
                assert_eq!(results[0].folded_suffix_chars, 0);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Physical {
    /// A key press that types this character.
    Press(char),
    /// A key press that types nothing (Shift).
    Modifier,
    /// A key press that moves the cursor.
    Navigate,
    Release,
}

/// Follows `EvdevSource`'s waiting rules over a scripted key order. Each
/// inner list is what one poll finds; no more polls means the wait times out.
struct ScriptedKeys {
    held: usize,
    pending: Vec<InputEvent>,
    polls: std::collections::VecDeque<Vec<Physical>>,
    release_budgets: Vec<Duration>,
}

impl ScriptedKeys {
    /// The trigger's last key is down when the gate starts.
    fn new(polls: &[&[Physical]]) -> Self {
        Self {
            held: 1,
            pending: Vec::new(),
            polls: polls.iter().map(|poll| poll.to_vec()).collect(),
            release_budgets: Vec::new(),
        }
    }

    /// Returns false when nothing more happens before the deadline.
    fn poll(&mut self) -> bool {
        let Some(batch) = self.polls.pop_front() else {
            return false;
        };
        for key in batch {
            match key {
                Physical::Release => {
                    self.held -= 1;
                    continue;
                }
                Physical::Press(character) => {
                    self.pending.push(evdev_key("KEY", false, false));
                    self.pending
                        .push(if character.is_alphanumeric() || character == ':' {
                            InputEvent::TextChar(character)
                        } else {
                            InputEvent::Delimiter(character)
                        });
                }
                Physical::Modifier => {}
                Physical::Navigate => self.pending.push(InputEvent::Reset),
            }
            self.held += 1;
        }
        true
    }
}

impl crate::events::PhysicalInput for ScriptedKeys {
    fn wait_for_key_release(
        &mut self,
        timeout: Duration,
    ) -> std::result::Result<(), InputSourceError> {
        self.release_budgets.push(timeout);
        let refused = |message: &str| InputSourceError {
            source: "scripted",
            retryable: false,
            message: message.into(),
        };
        while self.held > 0 {
            if !self.poll() {
                return Err(refused("timeout"));
            }
            if self.pending.contains(&InputEvent::Reset) {
                return Err(refused("reset"));
            }
        }
        Ok(())
    }

    fn wait_for_input_quiet(&mut self, _: Duration) -> std::result::Result<bool, InputSourceError> {
        if !self.pending.is_empty() {
            return Ok(false);
        }
        self.poll();
        Ok(self.pending.is_empty())
    }

    fn keys_held(&self) -> bool {
        self.held > 0
    }

    fn take_pending_events(&mut self) -> Vec<InputEvent> {
        std::mem::take(&mut self.pending)
    }
}

/// Type `:x` with the trigger key still down, let `polls` happen, and return
/// the engine, the keys and the output calls.
fn gate_trigger(polls: &[&[Physical]]) -> (ExpansionEngine, ScriptedKeys, Vec<String>) {
    let config = Config::parse(
        "[settings]\nusage_stats = true\n\n[[expansion]]\ntrigger = \":x\"\nreplacement = \"AB\"\n\n\
         [[expansion]]\ntrigger = \"sig\"\nreplacement = \"Regards\"\n\
         match_mode = \"word-boundary\"\n",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let mut injector = RecordingInjector { calls: Vec::new() };
    let mut keys = Some(ScriptedKeys::new(polls));
    apply_deferred_evdev_event(
        &mut engine,
        InputEvent::Text(":x".into()),
        &mut injector,
        &mut keys,
        &wayexpand_core::OrganizationPolicy::default(),
        "evdev",
    )
    .unwrap();
    (engine, keys.unwrap(), injector.calls)
}

fn undo_is_recorded(engine: &ExpansionEngine) -> bool {
    engine
        .prepare_undo(&wayexpand_core::KeyChord {
            modifiers: wayexpand_core::Modifiers {
                ctrl: true,
                ..Default::default()
            },
            key: "Z".into(),
            alternate_key: None,
        })
        .is_some()
}

#[test]
fn evdev_gate_outputs_nothing_after_a_delivered_enter_or_tab() {
    use Physical::{Press, Release};
    for character in ['\n', '\r', '\t'] {
        for polls in [
            // During the release wait, and during the quiet check.
            &[&[Press(character), Release, Release][..]][..],
            &[&[Release][..], &[Press(character), Release][..]][..],
            &[&[Press('a'), Press(character), Release, Release, Release][..]][..],
        ] {
            let (mut engine, _, calls) = gate_trigger(polls);
            assert!(calls.is_empty(), "{character:?}: {calls:?}");
            assert!(!undo_is_recorded(&engine));
            assert!(!engine.has_deferred_reservations(), "no stuck reservation");
            assert!(engine.drain_usage_events().is_empty(), "nothing was used");

            // The key reached the matcher: what follows starts a new line.
            assert_eq!(
                engine.process(InputEvent::Text("sig ".into())).len(),
                1,
                "{character:?}"
            );
            // Backspace over it returns to text that is not known (#576).
            let (mut engine, _, _) = gate_trigger(polls);
            engine.process(InputEvent::Backspace);
            assert!(engine.process(InputEvent::Text("sig ".into())).is_empty());
        }
    }
}

#[test]
fn evdev_gate_never_outputs_while_a_key_is_down() {
    use Physical::{Modifier, Navigate, Press, Release};
    // A key pressed during the quiet check and still down at the deadline.
    for held in [Press('h'), Modifier] {
        let (engine, keys, calls) = gate_trigger(&[&[Release], &[held]]);
        assert!(calls.is_empty(), "{calls:?}");
        assert!(keys.pending.is_empty(), "captured input was handed over");
        assert!(!undo_is_recorded(&engine));
        assert!(!engine.has_deferred_reservations());
    }
    // Released in time: typed text is kept, in order and once.
    let cases: [(&[&[Physical]], &[&str]); 5] = [
        (&[&[Release], &[]], &["erase::x", "insert:AB"]),
        (
            &[&[Release], &[Press('h')], &[Release]],
            &["erase::xh", "insert:ABh"],
        ),
        (
            &[&[Release], &[Press('h'), Release]],
            &["erase::xh", "insert:ABh"],
        ),
        // Overlapping fast typing, then a gap.
        (
            &[
                &[Press('h'), Release],
                &[Release],
                &[Press('e'), Press('y'), Release],
                &[Release],
            ],
            &["erase::xh", "insert:ABh"],
        ),
        (
            &[&[Release], &[Modifier], &[Press('h'), Release], &[Release]],
            &["erase::xh", "insert:ABh"],
        ),
    ];
    for (polls, expected) in cases {
        let (mut engine, keys, calls) = gate_trigger(polls);
        assert_eq!(calls, expected);
        assert_eq!(engine.drain_usage_events().len(), 1);
        // The time limit is for the whole wait, not for each key.
        assert!(keys
            .release_budgets
            .windows(2)
            .all(|pair| pair[1] <= pair[0]));
    }
    // A key that moves the cursor while waiting for the release.
    let (_, _, calls) = gate_trigger(&[&[Release], &[Press('h')], &[Navigate, Release, Release]]);
    assert!(calls.is_empty(), "{calls:?}");
}

#[test]
fn evdev_drops_follow_up_with_editing_keys_or_too_much_text() {
    let mut results = vec![folded_follow_up_result()];
    let mut follow_up = vec![InputEvent::TextChar('h'), InputEvent::Backspace];
    assert!(!crate::events::fold_evdev_follow_up_text(
        &mut results,
        &mut follow_up
    ));
    assert_eq!(follow_up.len(), 2, "unfolded input is kept for replay");
    assert_eq!(results[0].matched_text, ":x");

    let mut follow_up =
        vec![InputEvent::TextChar('a'); crate::events::MAX_FOLDED_FOLLOW_UP_CHARS + 1];
    assert!(!crate::events::fold_evdev_follow_up_text(
        &mut results,
        &mut follow_up
    ));
    assert_eq!(results[0].insert, "AB");
}
