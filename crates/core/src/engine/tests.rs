use std::os::unix::fs::PermissionsExt;
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc,
    },
    thread,
};
use unicode_segmentation::UnicodeSegmentation;

use super::async_runtime::send_completion_or_shutdown;
use super::command_runtime::run_command_with_shutdown;
use super::*;
use super::{pop_back_zeroized, pop_front_zeroized};
use crate::MatchMode;

fn engine() -> ExpansionEngine {
    ExpansionEngine::new(
        Config::parse(
            r#"
        [[expansion]]
        trigger = ":hello"
        replacement = "Hello from Wayland!"

        [[expansion]]
        trigger = ":cafe"
        replacement = "café ☕"
    "#,
        )
        .unwrap(),
    )
    .unwrap()
}

fn test_async_runtime(engine: &ExpansionEngine, command_queue_slots: usize) -> AsyncCommandRuntime {
    super::async_runtime::AsyncCommandRuntime::for_test(engine, command_queue_slots)
        .expect("shared pool starts")
}

#[test]
fn async_runtimes_share_one_bounded_process_pool() {
    let mut first = engine();
    let mut second = engine();
    assert!(first.enable_async_commands());
    assert!(second.enable_async_commands());
    let first_runtime = first.async_commands.as_ref().unwrap();
    let second_runtime = second.async_commands.as_ref().unwrap();
    assert!(first_runtime.shares_pool_with(second_runtime));
    assert_eq!(
        first.command_metrics().command_worker_threads,
        ASYNC_COMMAND_WORKER_COUNT
    );
    assert_eq!(
        second.command_metrics().command_worker_threads,
        ASYNC_COMMAND_WORKER_COUNT
    );
    assert_eq!(
        first.command_metrics().hotkey_worker_threads,
        ASYNC_HOTKEY_WORKER_COUNT
    );
    assert_eq!(
        second.command_metrics().hotkey_worker_threads,
        ASYNC_HOTKEY_WORKER_COUNT
    );
}

#[test]
fn completions_keep_per_context_slots_until_the_consumer_drains_them() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":run"
        replacement = ""
        [expansion.command]
        program = "/bin/true"
        timeout_ms = 500
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config.clone()).unwrap();
    let mut other_engine = ExpansionEngine::new(config).unwrap();
    assert!(engine.enable_async_commands());
    assert!(other_engine.enable_async_commands());
    let runtime = engine.async_commands.as_ref().unwrap();
    let other_runtime = other_engine.async_commands.as_ref().unwrap();
    let command = Arc::new(engine.config.expansion[0].command.clone().unwrap());
    let make_job = || AsyncCommandJob::Expansion {
        config_index: 0,
        generation: 0,
        additional_max_size: 0,
        command: Arc::clone(&command),
        result: ExpansionResult {
            snippet_id: Arc::from("test"),
            trigger: Arc::from(":run"),
            matched_text: ":run".into(),
            insert: String::new().into(),
            cursor_offset: None,
            reinsert_after: None,
            command_backed: true,
            undoable: true,
            folded_suffix_chars: 0,
            reservation: None,
        },
    };

    for _ in 0..ASYNC_COMMAND_QUEUE_CAPACITY {
        assert!(runtime.try_send_command(make_job()).is_ok());
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while engine.command_metrics().command_in_flight > 0
        || engine.command_metrics().expansion_command_queue_depth > 0
    {
        assert!(Instant::now() < deadline, "command pool did not drain");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        matches!(
            runtime.try_send_command(make_job()),
            Err(QueueSendError::Full)
        ),
        "a full completion channel must not allow new jobs to block shared workers"
    );

    let other_command = Arc::new(other_engine.config.expansion[0].command.clone().unwrap());
    let other_job = AsyncCommandJob::Expansion {
        config_index: 0,
        generation: 0,
        additional_max_size: 0,
        command: other_command,
        result: ExpansionResult {
            snippet_id: Arc::from("other-context"),
            trigger: Arc::from(":run"),
            matched_text: ":run".into(),
            insert: String::new().into(),
            cursor_offset: None,
            reinsert_after: None,
            command_backed: true,
            undoable: true,
            folded_suffix_chars: 0,
            reservation: None,
        },
    };
    assert!(other_runtime.try_send_command(other_job).is_ok());
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match other_runtime.receiver.try_recv() {
            Ok(completion) => {
                assert!(completion.output.is_ok());
                drop(completion);
                break;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                panic!("other context's worker disconnected")
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                assert!(
                    Instant::now() < deadline,
                    "full completion channel in one context starved another context"
                );
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    while let Ok(completion) = runtime.receiver.try_recv() {
        drop(completion);
    }
    assert!(
        runtime.try_send_command(make_job()).is_ok(),
        "draining a completion releases its admission slot"
    );
}

#[test]
fn generate_only_scripts_are_not_keyboard_expansions() {
    let config = Config::parse(
        r##"
        [[expansion]]
        trigger = ";deploy"
        replacement = "#!/bin/sh\necho reviewed"
        delivery = "generate_only"
        output_file = "deploy.sh"
        "##,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let mut results = engine.process(InputEvent::Text(";deploy".into()));
    results.extend(engine.process(InputEvent::EndOfInput));
    assert!(
        results.is_empty(),
        "generate-only script must remain literal"
    );
    assert_eq!(
        engine.config.expansion[0].delivery,
        crate::ExpansionDelivery::GenerateOnly
    );
}

#[test]
fn engine_uses_the_parsed_filters_and_chords_from_validation() {
    let config = Config::parse(
        r#"
        [settings]
        undo_chord = "Ctrl+Z"

        [[expansion]]
        trigger = ":mail"
        replacement = "person@example.com"
        app_filter = ["app_id_exact:Org.Example.Editor", "app_id_glob:*WRITER*"]

        [[hotkey]]
        chord = "control + option + m"
        [hotkey.command]
        program = "/bin/true"
        timeout_ms = 100
        "#,
    )
    .unwrap();

    let engine = ExpansionEngine::new(config).unwrap();

    assert_eq!(
        engine.validated.app_filters[0],
        [
            AppFilter::AppIdExact("org.example.editor".into()),
            AppFilter::AppIdGlob("*writer*".into()),
        ]
    );
    assert_eq!(engine.validated.undo_chord, KeyChord::parse("Ctrl+Z").ok());
    assert_eq!(
        engine.validated.hotkeys,
        std::collections::HashMap::from([(KeyChord::parse("Ctrl+Alt+M").unwrap(), 0)])
    );
}

#[test]
fn window_titles_are_required_only_for_explicit_title_filters() {
    let ordinary = ExpansionEngine::new(
        Config::parse(
            r#"[[expansion]]
trigger = ":mail"
replacement = "person@example.com"
app_filter = ["app_id_exact:org.example.editor"]"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert!(!ordinary.requires_window_titles());

    let title_filter = ExpansionEngine::new(
        Config::parse(
            r#"[[expansion]]
trigger = ":mail"
replacement = "person@example.com"
app_filter = ["title_contains:mail"]"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert!(title_filter.requires_window_titles());

    let disabled_title_filter = ExpansionEngine::new(
        Config::parse(
            r#"[[expansion]]
trigger = ":mail"
replacement = "person@example.com"
app_filter = ["title_contains:mail"]
enabled = false"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert!(!disabled_title_filter.requires_window_titles());

    let mut policy_disabled = title_filter;
    policy_disabled.set_title_matching_disabled(true);
    assert!(!policy_disabled.requires_window_titles());
}

#[test]
fn process_identity_is_resolved_for_explicit_paths_and_scoped_terminal_diagnostics() {
    let ordinary = ExpansionEngine::new(Config::parse("").unwrap()).unwrap();
    assert!(!ordinary.requires_process_executable_identity());

    let app_filtered = ExpansionEngine::new(
        Config::parse(
            r#"[[expansion]]
trigger = ":mail"
replacement = "person@example.com"
app_filter = ["process_executable_exact:/usr/bin/example"]"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert!(app_filtered.requires_process_executable_identity());

    let process_name_filtered = ExpansionEngine::new(
        Config::parse(
            r#"[[expansion]]
trigger = ":mail"
replacement = "person@example.com"
app_filter = ["process_name_exact:konsole"]"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert!(process_name_filtered.requires_process_executable_identity());

    let terminal_scoped = ExpansionEngine::new(
        Config::parse(
            r#"[settings]
terminal_apps = ["process_executable_exact:/usr/bin/konsole"]"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert!(terminal_scoped.requires_process_executable_identity());

    let terminal_only_with_app_ids = ExpansionEngine::new(
        Config::parse(
            r#"[settings]
terminal_apps = ["org.kde.konsole"]"#,
        )
        .unwrap(),
    )
    .unwrap();
    assert!(!terminal_only_with_app_ids.requires_process_executable_identity());
    let mut terminal_only_with_app_ids = terminal_only_with_app_ids;
    terminal_only_with_app_ids.set_terminal_apps_only(true);
    assert!(terminal_only_with_app_ids.requires_process_executable_identity());
}

#[test]
fn process_name_filter_requires_explicit_operator_and_matches_reserved_identity_only() {
    let config = Config::parse(
        r#"[[expansion]]
trigger = ":terminal"
replacement = "terminal"
app_filter = ["process_name_exact:konsole"]"#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();

    engine.set_current_window(Some(WindowContext {
        app_id: Some("org.kde.konsole".into()),
        title: None,
        instance_id: Some("window-1".into()),
    }));
    assert!(engine
        .process(InputEvent::Text(":terminal".into()))
        .is_empty());

    engine.set_current_window(Some(WindowContext {
        app_id: Some("process-name:konsole".into()),
        title: None,
        instance_id: Some("window-1".into()),
    }));
    let result = engine.process(InputEvent::Text(":terminal".into()));
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].insert, "terminal");
}

#[test]
fn match_plans_share_identity_and_command_metadata_from_validated_snapshot() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":cmd"
        replacement = "unused command placeholder"
        [expansion.command]
        program = "/bin/true"
        timeout_ms = 100
        "#,
    )
    .unwrap();
    let engine = ExpansionEngine::new(config).unwrap();
    let plan = engine.take_match_plan(0, 4, None).unwrap();
    let compiled = &engine.validated.compiled_expansions[0];

    assert!(Arc::ptr_eq(&plan.snippet_id, &compiled.id));
    assert!(Arc::ptr_eq(&plan.trigger_config, &compiled.trigger));
    assert!(Arc::ptr_eq(
        plan.command.as_ref().unwrap(),
        compiled.command.as_ref().unwrap()
    ));
    assert!(plan.replacement_text.is_empty());
}

fn dispatch_and_wait(
    engine: &mut ExpansionEngine,
    pending: PendingExpansionResult,
) -> ExpansionResult {
    let result = match engine.dispatch_pending_with_policy(pending, 0).unwrap() {
        PendingExpansionDispatch::Ready(result) => result,
        PendingExpansionDispatch::Queued => {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(result) = engine.drain_completed_commands().pop() {
                    break result;
                }
                assert!(Instant::now() < deadline, "command did not complete");
                thread::sleep(Duration::from_millis(5));
            }
        }
    };
    // The test helper models a successful injector. Production callers
    // commit only after their own safety and injection checks pass.
    engine.commit_applied_expansion(&result);
    result
}

/// The immediate and deferred processors are two entry points onto one
/// matching policy: `process` is what the settings frontends preview with, and
/// `process_deferred` is what the daemon actually runs. They used to carry
/// separate copies of that policy, so a fix applied to one could silently miss
/// the other. This pins the property those copies were supposed to maintain --
/// for the same input, both must match the same triggers, consume the same
/// text, and reinsert the same terminator.
#[test]
fn the_immediate_and_deferred_processors_agree_on_what_matches() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":a"
        replacement = "alpha"

        [[expansion]]
        trigger = ":address"
        replacement = "1 Example Street"

        [[expansion]]
        trigger = "btw"
        replacement = "by the way"
        match_mode = "word-boundary"

        [[expansion]]
        trigger = ":cafe"
        replacement = "café"
    "#,
    )
    .unwrap();

    let mut total_matches = 0usize;
    // Prefix families, a word-boundary trigger with and without a preceding
    // word character, a non-matching tail, and multi-scalar text.
    for input in [
        ":a ",
        ":address ",
        ":addr",
        "say :a then :address.",
        "btw ",
        "abtw ",
        " btw,",
        "btw",
        ":cafe",
        "nothing here",
        "::a",
    ] {
        let mut immediate = ExpansionEngine::new(config.clone()).unwrap();
        let mut deferred = ExpansionEngine::new(config.clone()).unwrap();

        let immediate_matches: Vec<(String, String, Option<char>)> = immediate
            .process(InputEvent::Text(input.into()))
            .into_iter()
            .map(|result| {
                (
                    result.trigger.to_string(),
                    result.matched_text.to_string(),
                    result.reinsert_after,
                )
            })
            .collect();
        let deferred_matches: Vec<(String, String, Option<char>)> = deferred
            .process_deferred(InputEvent::Text(input.into()))
            .into_iter()
            .map(|pending| {
                (
                    pending.trigger.to_string(),
                    pending.matched_text.to_string(),
                    pending.reinsert_after,
                )
            })
            .collect();

        assert_eq!(
            immediate_matches, deferred_matches,
            "immediate and deferred processing disagreed on {input:?}"
        );
        total_matches += immediate_matches.len();
    }
    // Guards against the comparison above passing because both paths matched
    // nothing at all.
    assert!(
        total_matches >= 6,
        "expected the sample inputs to exercise real matches, saw {total_matches}"
    );
}

#[test]
fn expands_unicode_replacement() {
    let mut engine = engine();
    let result = engine
        .process(InputEvent::Text(":cafe".into()))
        .pop()
        .unwrap();
    assert_eq!(result.matched_text, ":cafe");
    assert_eq!(result.insert, "café ☕");
}

#[test]
fn expands_arabic_and_chinese_committed_text_without_corruption() {
    for (trigger, replacement) in [("مَرْحَبًا", "أهلًا وسهلًا"), ("；中", "你好，世界")]
    {
        let config = Config::parse(&format!(
            "[[expansion]]\ntrigger = '{trigger}'\nreplacement = '{replacement}'"
        ))
        .unwrap();
        let mut engine = ExpansionEngine::new(config).unwrap();
        let results = engine.process(InputEvent::Text(trigger.to_owned()));
        assert_eq!(results.len(), 1, "trigger {trigger:?}");
        assert_eq!(results[0].matched_text, trigger);
        assert_eq!(results[0].insert, replacement);
    }
}

#[test]
fn arabic_combining_marks_and_han_characters_continue_words() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \";sig\"\nreplacement = \"signature\"\nmatch_mode = \"word-boundary\"",
    )
    .unwrap();

    // Arabic vowel marks are combining marks, while Han ideographs are
    // letters. Neither should be mistaken for a boundary before a trigger.
    for prefix in ["مَرْحَبًا", "中文"] {
        let mut engine = ExpansionEngine::new(config.clone()).unwrap();
        assert!(
            engine
                .process(InputEvent::Text(format!("{prefix};sig ")))
                .is_empty(),
            "word boundary incorrectly accepted after {prefix:?}"
        );
    }
}

#[test]
fn app_filtered_expansion_fails_closed_without_window_tracking() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":sig"
        replacement = "Regards"
        app_filter = ["app_id_exact:org.mozilla.thunderbird"]
    "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let mut results = engine.process(InputEvent::Text(":sig".into()));
    results.extend(engine.process(InputEvent::EndOfInput));
    assert!(
        results.is_empty(),
        "app-restricted expansion must not fire without a known focused window"
    );
}

#[test]
fn app_filtered_expansion_matches_by_app_id_case_insensitively() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":sig"
        replacement = "Regards"
        app_filter = ["app_id_exact:Org.Mozilla.Thunderbird"]
    "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.process(InputEvent::WindowChanged(Some(WindowContext {
        app_id: Some("org.mozilla.thunderbird".into()),
        title: None,
        instance_id: None,
    })));
    let mut results = engine.process(InputEvent::Text(":sig".into()));
    results.extend(engine.process(InputEvent::EndOfInput));
    assert_eq!(results.pop().unwrap().insert, "Regards");
}

#[test]
fn current_window_can_be_carried_across_a_replacement_engine() {
    // Simulates what a config reload must do: a fresh `ExpansionEngine`
    // starts with no window context, which would otherwise wrongly
    // fail-close every `app_filter`-scoped expansion until the next
    // real focus change even though the user's window never changed.
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":sig"
        replacement = "Regards"
        app_filter = ["app_id_exact:org.mozilla.thunderbird"]
    "#,
    )
    .unwrap();
    let mut old_engine = ExpansionEngine::new(config.clone()).unwrap();
    old_engine.process(InputEvent::WindowChanged(Some(WindowContext {
        app_id: Some("org.mozilla.thunderbird".into()),
        title: None,
        instance_id: None,
    })));

    let mut new_engine = ExpansionEngine::new(config).unwrap();
    assert!(new_engine.current_window().is_none());
    new_engine.set_current_window(old_engine.current_window().cloned());

    let mut results = new_engine.process(InputEvent::Text(":sig".into()));
    results.extend(new_engine.process(InputEvent::EndOfInput));
    assert_eq!(results.pop().unwrap().insert, "Regards");
}

#[test]
fn app_filtered_expansion_ignores_other_windows() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":sig"
        replacement = "Regards"
        app_filter = ["app_id_exact:org.mozilla.thunderbird"]
    "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.process(InputEvent::WindowChanged(Some(WindowContext {
        app_id: Some("org.kde.konsole".into()),
        title: Some("konsole".into()),
        instance_id: None,
    })));
    let mut results = engine.process(InputEvent::Text(":sig".into()));
    results.extend(engine.process(InputEvent::EndOfInput));
    assert!(results.is_empty());
}

#[test]
fn unfiltered_expansion_matches_regardless_of_window_tracking() {
    let mut engine = engine();
    let mut results = engine.process(InputEvent::Text(":hello".into()));
    results.extend(engine.process(InputEvent::EndOfInput));
    assert_eq!(results.pop().unwrap().insert, "Hello from Wayland!");
}

#[test]
fn window_changed_clears_buffer_to_prevent_cross_window_matches() {
    // Text expansion state must be scoped to the focused window, not the
    // desktop session. The buffer contains characters typed in the previous
    // application, so clearing on window change prevents cross-window
    // trigger matches that could erase unrelated text.
    let mut engine = engine();
    engine.process(InputEvent::Text(":hel".into()));
    engine.process(InputEvent::WindowChanged(Some(WindowContext {
        app_id: Some("org.kde.kate".into()),
        title: None,
        instance_id: None,
    })));
    let mut results = engine.process(InputEvent::Text("lo".into()));
    results.extend(engine.process(InputEvent::EndOfInput));
    // The buffer was cleared on window change, so ":hello" was never formed
    assert!(
        results.is_empty(),
        "cross-window partial triggers must not continue matching"
    );
}

#[test]
fn window_identity_transition_matrix_never_joins_trigger_text_across_targets() {
    let trigger = ":hello";
    let transitions = [
        // A title refresh on the exact same app/window must preserve input.
        ("org.example.editor", Some("window-a"), true),
        // Same application, different toplevel: a distinct document target.
        ("org.example.editor", Some("window-b"), false),
        // Different application, even if a tracker reuses an instance label.
        ("org.example.terminal", Some("window-a"), false),
        // Application-only identity cannot prove continuity.
        ("org.example.editor", None, false),
    ];

    for split in 1..trigger.len() {
        for (app_id, instance_id, same_target) in transitions {
            let mut engine = engine();
            engine.process(InputEvent::WindowChanged(Some(WindowContext {
                app_id: Some("org.example.editor".into()),
                title: Some("before".into()),
                instance_id: Some("window-a".into()),
            })));
            engine.process(InputEvent::Text(trigger[..split].into()));
            engine.process(InputEvent::WindowChanged(Some(WindowContext {
                app_id: Some(app_id.into()),
                title: Some("after".into()),
                instance_id: instance_id.map(str::to_owned),
            })));

            let mut results = engine.process(InputEvent::Text(trigger[split..].into()));
            results.extend(engine.process(InputEvent::EndOfInput));
            assert_eq!(
                results.len(),
                usize::from(same_target),
                "split {split}, app {app_id:?}, instance {instance_id:?}"
            );
        }
    }
}

#[test]
fn cross_window_trigger_does_not_delete_wrong_text() {
    // Regression test for P0 bug: Alt-Tab mid-trigger.
    // Type ":he" in App A, switch to App B, type "llo". Should NOT match.
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":hello"
        replacement = "expansion result"
    "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();

    // Type partial trigger in first window
    engine.process(InputEvent::Text(":he".into()));

    // Switch windows
    engine.process(InputEvent::WindowChanged(Some(WindowContext {
        app_id: Some("org.kde.konsole".into()),
        title: None,
        instance_id: None,
    })));

    // Complete what looks like the trigger in the new window
    let mut results = engine.process(InputEvent::Text("llo".into()));
    results.extend(engine.process(InputEvent::EndOfInput));

    assert!(
        results.is_empty(),
        "expansion must not fire for cross-window text sequences"
    );
}

#[test]
fn unfiltered_expansion_after_window_change() {
    // Verify that unfiltered expansions still work after a window change,
    // just with a fresh buffer (no cross-window text combination).
    let mut engine = engine();
    engine.process(InputEvent::WindowChanged(Some(WindowContext {
        app_id: Some("org.kde.kate".into()),
        title: None,
        instance_id: None,
    })));
    let mut results = engine.process(InputEvent::Text(":hello".into()));
    results.extend(engine.process(InputEvent::EndOfInput));
    assert_eq!(results.pop().unwrap().insert, "Hello from Wayland!");
}

#[test]
fn pause_changed_disables_capture_and_clears_buffer() {
    let mut engine = engine();
    engine.process(InputEvent::Text(":hel".into()));
    engine.process(InputEvent::PauseChanged(true));
    // Capture disabled, buffer cleared
    let results = engine.process(InputEvent::Text("lo".into()));
    assert!(
        results.is_empty(),
        "paused engine must not produce expansions"
    );
}

#[test]
fn pause_changed_resume_re_enables_capture() {
    let mut engine = engine();
    // Pause
    engine.process(InputEvent::PauseChanged(true));
    let results = engine.process(InputEvent::Text(":hello".into()));
    assert!(results.is_empty(), "paused engine must not expand");

    // Resume
    engine.process(InputEvent::PauseChanged(false));
    let mut results = engine.process(InputEvent::Text(":hello".into()));
    results.extend(engine.process(InputEvent::EndOfInput));
    assert_eq!(
        results.pop().unwrap().insert,
        "Hello from Wayland!",
        "resumed engine must expand"
    );
}

#[test]
fn sensitive_focus_and_pause_are_independent() {
    // P0 security fix: resume must not re-enable capture if in sensitive field
    let mut engine = engine();

    // 1. Enter sensitive field (password input)
    engine.process(InputEvent::FocusChanged { sensitive: true });
    assert!(
        engine.process(InputEvent::Text(":hello".into())).is_empty(),
        "must not expand in sensitive field"
    );

    // 2. User pauses (independently)
    engine.process(InputEvent::PauseChanged(true));

    // 3. User resumes (independently)
    engine.process(InputEvent::PauseChanged(false));

    // 4. Should still be disabled because sensitive field is still active!
    let results = engine.process(InputEvent::Text(":hello".into()));
    assert!(
        results.is_empty(),
        "resume must not re-enable capture while still in sensitive field"
    );

    // 5. Leave sensitive field
    engine.process(InputEvent::FocusChanged { sensitive: false });

    // 6. Now expansion works
    let mut results = engine.process(InputEvent::Text(":hello".into()));
    results.extend(engine.process(InputEvent::EndOfInput));
    assert_eq!(results.pop().unwrap().insert, "Hello from Wayland!");
}

#[test]
fn active_composition_suspends_matching_until_commit() {
    let mut engine = engine();

    // A preedit must not be able to join with text typed before composition
    // started. Composition transitions are a transaction boundary, so a
    // partially typed trigger is discarded in both directions.
    engine.process(InputEvent::Text(":hel".into()));
    engine.process(InputEvent::CompositionChanged { active: true });
    assert!(engine.is_composition_active());
    assert!(engine.process(InputEvent::Text(":hello".into())).is_empty());

    // A committed composition ends the guard. The trigger starts cleanly and
    // cannot combine with either the old partial trigger or preedit text.
    engine.process(InputEvent::CompositionChanged { active: false });
    assert!(!engine.is_composition_active());
    let mut results = engine.process(InputEvent::Text("llo".into()));
    results.extend(engine.process(InputEvent::EndOfInput));
    assert!(results.is_empty());

    let mut results = engine.process(InputEvent::Text(":hello".into()));
    results.extend(engine.process(InputEvent::EndOfInput));
    assert_eq!(results.pop().unwrap().insert, "Hello from Wayland!");
}

/// WX-1229-06/07: spellings that name the same key are one binding, so two
/// of them are a duplicate; validation notes unknown keys and digit/symbol
/// pairs that some layouts put on one key.
#[test]
fn equivalent_key_spellings_are_duplicates_and_doubtful_bindings_are_noted() {
    let hotkeys = |chords: &[&str]| {
        chords
            .iter()
            .map(|chord| {
                format!(
                    "[[hotkey]]\nchord = {chord:?}\n[hotkey.command]\nprogram = \"/bin/true\"\n"
                )
            })
            .collect::<String>()
    };
    for pair in [
        ["Ctrl+Return", "Ctrl+KP_Enter"],
        ["Ctrl+Page_Up", "Ctrl+Prior"],
        ["Ctrl+PgDn", "Ctrl+Next"],
        ["Ctrl+Shift+!", "Ctrl+Shift+exclam"],
        ["Ctrl+ä", "Ctrl+adiaeresis"],
    ] {
        assert!(
            matches!(
                Config::parse(&hotkeys(&pair)),
                Err(crate::ConfigError::DuplicateHotkey { .. })
            ),
            "{pair:?}"
        );
    }
    let undo = format!(
        "[settings]\nundo_chord = \"Ctrl+Shift+!\"\n{}",
        hotkeys(&["Ctrl+Shift+exclam"])
    );
    assert!(matches!(
        Config::parse(&undo),
        Err(crate::ConfigError::UndoHotkeyCollision { .. })
    ));

    let config = Config::parse(&format!(
        "[settings]\nundo_chord = \"Ctrl+Shift+1\"\n{}",
        hotkeys(&[
            "Ctrl+Shift+&",
            "Ctrl+PrintScreen",
            "Ctrl+Shift+A",
            "Ctrl+Shift+2"
        ])
    ))
    .unwrap();
    let notes = crate::hotkey_notes(&config);
    let chords: Vec<&str> = notes.iter().map(|note| note.chord.as_str()).collect();
    assert_eq!(
        chords,
        // Which digit `&` shares a key with depends on the layout (7 on a
        // US one, 1 on a French one), so each pair is noted; letters are not.
        [
            "Ctrl+PrintScreen",
            "Ctrl+Shift+& / Ctrl+Shift+2",
            "Ctrl+Shift+& / Ctrl+Shift+1"
        ],
        "{notes:?}"
    );
}

#[test]
fn a_shifted_hotkey_fires_by_its_alternate_key_name() {
    let config = Config::parse(
        r#"
        [[hotkey]]
        chord = "Ctrl+Shift+1"
        description = "one"
        [hotkey.command]
        program = "/bin/true"
        timeout_ms = 100
        "#,
    )
    .unwrap();
    let engine = ExpansionEngine::new(config).unwrap();
    // What a US layout reports for Ctrl+Shift+1.
    let mut captured = KeyChord::parse("Ctrl+Shift+exclam").unwrap();
    captured.alternate_key = Some("1".into());
    assert_eq!(engine.process_key(&captured).len(), 1);
    captured.alternate_key = None;
    assert!(engine.process_key(&captured).is_empty());
}

#[test]
fn dispatches_enabled_hotkey_actions_without_side_effects() {
    let config = Config::parse(
        r#"
        [[hotkey]]
        chord = "Ctrl+Alt+M"
        description = "Open meeting helper"
        [hotkey.command]
        program = "/bin/true"
        timeout_ms = 100
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let chord = KeyChord::parse("control+option+m").unwrap();
    let result = engine.process_key(&chord);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].chord.to_string(), "Ctrl+Alt+M");
    assert_eq!(result[0].description, "Open meeting helper");
    assert_eq!(result[0].command.program, "/bin/true");

    engine.process(InputEvent::FocusChanged { sensitive: true });
    assert!(engine.process_key(&chord).is_empty());

    engine.process(InputEvent::FocusChanged { sensitive: false });
    assert!(engine.process_key(&chord).len() == 1);

    engine.process(InputEvent::PauseChanged(true));
    assert!(engine.process_key(&chord).is_empty());

    engine.process(InputEvent::PauseChanged(false));
    assert!(engine.process_key(&chord).len() == 1);
}

#[test]
fn keyed_hotkey_lookup_selects_the_configured_action() {
    let config = Config::parse(
        r#"
        [[hotkey]]
        chord = "Ctrl+Shift+P"
        description = "first action"
        [hotkey.command]
        program = "/bin/true"

        [[hotkey]]
        chord = "Ctrl+Shift+Q"
        description = "second action"
        [hotkey.command]
        program = "/bin/false"
        "#,
    )
    .unwrap();
    let engine = ExpansionEngine::new(config).unwrap();

    let first = engine.process_key(&KeyChord::parse("Ctrl+Shift+P").unwrap());
    let second = engine.process_key(&KeyChord::parse("Ctrl+Shift+Q").unwrap());
    let missing = engine.process_key(&KeyChord::parse("Ctrl+Shift+R").unwrap());
    assert_eq!(first[0].description, "first action");
    assert_eq!(second[0].description, "second action");
    assert!(missing.is_empty());
}

#[test]
fn hotkey_actions_use_direct_execution_and_timeout() {
    let config = Config::parse(
        r#"
        [[hotkey]]
        chord = "Ctrl+M"
        [hotkey.command]
        program = "/bin/true"
        timeout_ms = 100
        "#,
    )
    .unwrap();
    let engine = ExpansionEngine::new(config).unwrap();
    let action = engine
        .process_key(&KeyChord::parse("Ctrl+M").unwrap())
        .pop()
        .unwrap();
    engine.execute_hotkey(&action).unwrap();
}

#[test]
fn asynchronous_hotkey_execution_does_not_block_input_processing() {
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
    let completion_wakes = Arc::new(AtomicUsize::new(0));
    let notifier_wakes = Arc::clone(&completion_wakes);
    engine.set_completion_notifier(Some(Arc::new(move || {
        notifier_wakes.fetch_add(1, Ordering::Relaxed);
    })));
    let action = engine
        .process_key(&KeyChord::parse("Ctrl+M").unwrap())
        .pop()
        .unwrap();

    let started = Instant::now();
    engine.queue_hotkey(&action).unwrap();
    assert!(started.elapsed() < Duration::from_millis(50));

    let deadline = Instant::now() + Duration::from_secs(1);
    let mut observed_hotkey_work = false;
    let (completed_action, result) = loop {
        let metrics = engine.command_metrics();
        observed_hotkey_work |= metrics.hotkey_queue_depth > 0 || metrics.hotkey_in_flight > 0;
        assert_eq!(metrics.expansion_command_queue_depth, 0);
        assert_eq!(metrics.expansion_command_in_flight, 0);
        if let Some(completion) = engine.drain_completed_hotkeys().pop() {
            break completion;
        }
        assert!(Instant::now() < deadline, "hotkey did not complete");
        thread::sleep(Duration::from_millis(5));
    };
    assert!(
        observed_hotkey_work,
        "hotkey work was never visible in its counters"
    );
    assert_eq!(completed_action.chord, action.chord);
    assert!(result.is_ok());
    assert!(
        completion_wakes.load(Ordering::Relaxed) > 0,
        "hotkey completion must wake the reactor that drains it"
    );
}

#[test]
fn rejected_command_job_does_not_consume_the_trigger() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":slow"
        replacement = ""
        [expansion.command]
        program = "/bin/true"
        timeout_ms = 500
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();

    // A saturated per-context slot count makes dispatch reject deterministically.
    engine.async_commands = Some(test_async_runtime(
        &engine,
        super::ASYNC_COMMAND_QUEUE_CAPACITY,
    ));
    for character in ":slow".chars() {
        engine.push_buffered(character);
    }
    let before = engine.buffer.clone();

    assert!(engine
        .take_match(0, ":slow".chars().count(), None)
        .is_none());
    assert_eq!(engine.buffer, before);
    assert_eq!(engine.command_metrics().command_queue_depth, 0);
    assert_eq!(engine.command_metrics().command_queue_rejected_total, 1);
}

#[test]
fn deferred_dispatch_rejects_a_saturated_queue_without_running_command() {
    let marker = crate::short_temp_dir().join(format!(
        "wayexpand-deferred-queue-full-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&marker);
    let config = Config::parse(&format!(
        r#"
        [[expansion]]
        trigger = ":full"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "printf ran > '{}'"]
        timeout_ms = 500
        "#,
        marker.display()
    ))
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();

    engine.async_commands = Some(test_async_runtime(
        &engine,
        super::ASYNC_COMMAND_QUEUE_CAPACITY,
    ));

    let pending = engine
        .process_deferred(InputEvent::Text(":full".into()))
        .pop()
        .unwrap();
    assert_eq!(
        engine.dispatch_pending_with_policy(pending, 0),
        Err(CommandError::QueueFull)
    );
    assert_eq!(engine.command_metrics().command_queue_depth, 0);
    assert_eq!(engine.command_metrics().command_queue_rejected_total, 1);
    assert!(!marker.exists(), "saturated dispatch must not run command");
}

#[test]
fn command_metrics_count_timeouts_and_failures() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":timeout"
        replacement = ""
        [expansion.command]
        program = "/bin/sleep"
        args = ["1"]
        timeout_ms = 10

        [[expansion]]
        trigger = ":failure"
        replacement = ""
        [expansion.command]
        program = "/bin/false"
        timeout_ms = 500

        [[expansion]]
        trigger = ":cancel"
        replacement = ""
        [expansion.command]
        program = "/bin/sleep"
        args = ["1"]
        timeout_ms = 1500
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.enable_async_commands();
    assert!(engine
        .process(InputEvent::Text(":timeout".into()))
        .is_empty());
    // Ensure the timeout job has crossed the worker's pre-spawn generation
    // check before the next input makes its result stale. This test covers
    // metrics for a command that actually started; queued stale jobs are
    // covered separately and must never spawn.
    let deadline = Instant::now() + Duration::from_secs(1);
    while engine.command_metrics().command_in_flight == 0
        && engine.command_metrics().command_timeout_total == 0
    {
        assert!(Instant::now() < deadline, "timeout command did not start");
        thread::sleep(Duration::from_millis(1));
    }
    let mut failures = Vec::new();
    loop {
        engine.drain_completed_commands();
        failures.extend(engine.drain_command_failures());
        let metrics = engine.command_metrics();
        if metrics.command_timeout_total == 1 && failures.contains(&CommandErrorKind::Timeout) {
            break;
        }
        assert!(Instant::now() < deadline, "timeout metrics did not update");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(failures.contains(&CommandErrorKind::Timeout));

    // Keep this failure-accounting case separate from stale-input cancellation:
    // a new trigger now terminates any still-running command by design.
    assert!(engine
        .process(InputEvent::Text(":failure".into()))
        .is_empty());
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        engine.drain_completed_commands();
        failures.extend(engine.drain_command_failures());
        let metrics = engine.command_metrics();
        if metrics.command_failure_total == 1 && failures.contains(&CommandErrorKind::NonZeroExit) {
            break;
        }
        assert!(Instant::now() < deadline, "failure metrics did not update");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(failures.contains(&CommandErrorKind::NonZeroExit));

    assert!(engine
        .process(InputEvent::Text(":cancel".into()))
        .is_empty());
    let deadline = Instant::now() + Duration::from_secs(1);
    while engine.command_metrics().command_in_flight == 0 {
        assert!(
            Instant::now() < deadline,
            "cancellable command did not start"
        );
        thread::sleep(Duration::from_millis(1));
    }
    engine.note_key_event();
    loop {
        engine.drain_completed_commands();
        failures.extend(engine.drain_command_failures());
        let metrics = engine.command_metrics();
        if metrics.command_cancelled_total == 1 {
            assert_eq!(metrics.command_failure_total, 1);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "cancellation metrics did not update"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn command_result_discarded_after_sensitive_focus_is_classified_as_unsafe_context() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":sensitive"
        replacement = ""
        [expansion.command]
        program = "/bin/sleep"
        args = ["1"]
        timeout_ms = 3000
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert!(engine.enable_async_commands());
    assert!(engine
        .process(InputEvent::Text(":sensitive".into()))
        .is_empty());

    let deadline = Instant::now() + Duration::from_secs(4);
    while engine.command_metrics().command_in_flight == 0 {
        assert!(Instant::now() < deadline, "command did not start");
        thread::sleep(Duration::from_millis(1));
    }
    engine.set_sensitive_focus(true);

    loop {
        engine.drain_completed_commands();
        if engine
            .drain_command_failures()
            .contains(&CommandErrorKind::UnsafeContext)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "unsafe-context result was not reported"
        );
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn command_wait_failures_are_not_reported_as_timeouts() {
    let error = CommandError::WaitFailed {
        operation: super::ProcessWaitOperation::Observe,
        reason: super::ProcessWaitFailure::Io {
            detail: "child status unavailable".into(),
        },
    };

    assert_ne!(error, CommandError::Timeout);
    assert_eq!(
        error.to_string(),
        "failed while observing process status: I/O error: child status unavailable"
    );
}

#[test]
fn command_expansion_uses_direct_program_output() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":kernel"
        replacement = ""
        [expansion.command]
        program = "/bin/printf"
        args = ["kernel-6.1"]
        timeout_ms = 500
    "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let result = engine
        .process(InputEvent::Text(":kernel".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "kernel-6.1");
}

#[test]
fn asynchronous_command_expansion_does_not_block_input_processing() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":slow"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "sleep 0.1; printf finished"]
        timeout_ms = 500
    "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.enable_async_commands();
    let started = Instant::now();
    assert!(engine.process(InputEvent::Text(":slow".into())).is_empty());
    assert!(started.elapsed() < Duration::from_millis(50));

    let deadline = Instant::now() + Duration::from_secs(1);
    let result = loop {
        if let Some(result) = engine.drain_completed_commands().pop() {
            break result;
        }
        assert!(Instant::now() < deadline, "command did not complete");
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(result.insert, "finished");
    assert_eq!(result.matched_text, ":slow");
}

#[test]
fn asynchronous_command_output_is_discarded_after_more_input() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":slow"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "sleep 0.05; printf stale"]
        timeout_ms = 500
    "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.enable_async_commands();
    assert!(engine.process(InputEvent::Text(":slow".into())).is_empty());
    assert!(engine.process(InputEvent::Text("x".into())).is_empty());
    thread::sleep(Duration::from_millis(100));
    assert!(engine.drain_completed_commands().is_empty());
}

#[test]
fn asynchronous_command_output_is_discarded_after_key_only_input() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":slow"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "sleep 0.05; printf stale"]
        timeout_ms = 500
    "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.enable_async_commands();
    assert!(engine.process(InputEvent::Text(":slow".into())).is_empty());
    let chord = KeyChord::parse("Left").unwrap();
    assert!(engine.process(InputEvent::Key(chord)).is_empty());
    thread::sleep(Duration::from_millis(100));
    assert!(engine.drain_completed_commands().is_empty());
}

#[test]
fn borrowed_key_state_matches_owned_key_event_without_cloning_the_chord() {
    let config =
        Config::parse("[[expansion]]\ntrigger = \":x\"\nreplacement = \"replacement\"\n").unwrap();
    let mut owned_path = ExpansionEngine::new(config.clone()).unwrap();
    let mut borrowed_path = ExpansionEngine::new(config).unwrap();
    for engine in [&mut owned_path, &mut borrowed_path] {
        let result = engine
            .process(InputEvent::Text(":x".into()))
            .pop()
            .expect("fixture trigger should match");
        engine.commit_applied_expansion(&result);
    }

    let chord = KeyChord::parse("Left").unwrap();
    assert!(owned_path
        .process(InputEvent::Key(chord.clone()))
        .is_empty());
    borrowed_path.process_key_state(&chord);

    assert_eq!(owned_path.input_generation, borrowed_path.input_generation);
    assert_eq!(
        owned_path.last_expansion.is_none(),
        borrowed_path.last_expansion.is_none()
    );
    assert_eq!(owned_path.buffer, borrowed_path.buffer);
    assert!(owned_path.prepare_undo(&chord).is_none());
    assert!(borrowed_path.prepare_undo(&chord).is_none());
}

#[test]
fn command_expansion_times_out_without_blocking_forever() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":slow"
        replacement = ""
        [expansion.command]
        program = "/bin/sleep"
        args = ["1"]
        timeout_ms = 10
    "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert!(engine.process(InputEvent::Text(":slow".into())).is_empty());
}

#[test]
fn command_expansion_cache_reuses_recent_output() {
    let counter =
        crate::short_temp_dir().join(format!("wayexpand-command-cache-{}", std::process::id()));
    std::fs::write(&counter, "0").unwrap();
    let script = format!(
        "n=$(cat '{}'); n=$((n+1)); printf '%s' \"$n\" > '{}'; printf '%s' \"$n\"",
        counter.display(),
        counter.display()
    );
    let config = format!(
        "[[expansion]]\ntrigger = \":count\"\nreplacement = \"\"\n[expansion.command]\nprogram = \"/bin/sh\"\nargs = [\"-c\", {script:?}]\ncache_ms = 1000\n"
    );
    let mut engine = ExpansionEngine::new(Config::parse(&config).unwrap()).unwrap();
    let results = engine.process(InputEvent::Text(":count:count".into()));
    let _ = std::fs::remove_file(&counter);
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].insert, "1");
    assert_eq!(results[1].insert, "1");
}

#[test]
fn expired_command_output_is_removed_and_expiry_index_stays_bounded() {
    let mut engine = engine();
    engine.cache_command_output(0, 2, "temporary command secret".into());
    assert_eq!(
        engine
            .cached_command_output(0)
            .as_ref()
            .map(|text| text.as_str()),
        Some("temporary command secret")
    );
    std::thread::sleep(Duration::from_millis(10));
    engine.expire_command_cache();
    assert!(engine.command_cache[0].is_none());
    assert_eq!(engine.command_cache_bytes, 0);

    for index in 0..256 {
        engine.cache_command_output(0, 60_000, format!("replacement-{index}").into());
    }
    assert!(engine.command_cache_expirations.len() <= 64);
}

#[test]
fn command_output_cache_enforces_a_byte_budget_with_lru_and_expiry_accounting() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":a"
        replacement = "a"
        [[expansion]]
        trigger = ":b"
        replacement = "b"
        [[expansion]]
        trigger = ":c"
        replacement = "c"
    "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let item_bytes = 3 * 1024 * 1024;
    engine.cache_command_output(0, 60_000, "a".repeat(item_bytes).into());
    engine.cache_command_output(1, 60_000, "b".repeat(item_bytes).into());
    assert_eq!(engine.command_cache_bytes, 6 * 1024 * 1024);

    // A cache hit makes slot 0 newer, so inserting a third 3 MiB value evicts
    // slot 1, the least recently used entry, to stay below the 8 MiB budget.
    assert!(engine.cached_command_output(0).is_some());
    engine.cache_command_output(2, 60_000, "c".repeat(item_bytes).into());
    assert!(engine.command_cache[0].is_some());
    assert!(engine.command_cache[1].is_none());
    assert!(engine.command_cache[2].is_some());
    assert_eq!(engine.command_cache_bytes, 6 * 1024 * 1024);

    // Replacing a value and expiring another both subtract their old sizes.
    engine.cache_command_output(2, 60_000, "d".repeat(2 * 1024 * 1024).into());
    assert_eq!(engine.command_cache_bytes, 5 * 1024 * 1024);
}

#[test]
fn command_cache_budget_is_shared_and_released_when_engines_drop() {
    let shared = Arc::new(CommandCacheBudget::new(8));
    let mut first = engine();
    let mut second = engine();
    first.set_command_cache_budget(Arc::clone(&shared), 8);
    second.set_command_cache_budget(Arc::clone(&shared), 8);

    first.cache_command_output(0, 60_000, "123456".into());
    second.cache_command_output(0, 60_000, "abcdef".into());
    assert_eq!(first.command_cache_bytes, 6);
    assert_eq!(second.command_cache_bytes, 0);
    assert_eq!(shared.used_bytes(), 6);

    drop(first);
    assert_eq!(shared.used_bytes(), 0);
    second.cache_command_output(0, 60_000, "abcdef".into());
    assert_eq!(second.command_cache_bytes, 6);
    assert_eq!(shared.used_bytes(), 6);
}

#[test]
fn synchronous_command_cache_keeps_raw_output_before_case_propagation() {
    let marker = crate::short_temp_dir().join(format!(
        "wayexpand-command-case-cache-{}",
        std::process::id()
    ));
    std::fs::write(&marker, "").unwrap();
    let script = format!("printf 'Hello World'; printf x >> '{}'", marker.display());
    let config = Config::parse(&format!(
        r#"
        [[expansion]]
        trigger = ":word"
        replacement = ""
        propagate_case = true
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", {script:?}]
        cache_ms = 1000
        timeout_ms = 500
        "#
    ))
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();

    let results = engine.process(InputEvent::Text(":WORD:word".into()));

    assert_eq!(results.len(), 2);
    assert_eq!(results[0].insert, "HELLO WORLD");
    assert_eq!(results[1].insert, "Hello World");
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "x");
    std::fs::remove_file(marker).unwrap();
}

#[test]
fn command_expansion_limits_are_validated_before_activation() {
    let config = r#"
        [[expansion]]
        trigger = ":bad-command"
        replacement = ""
        [expansion.command]
        program = "printf"
        timeout_ms = 5001
    "#;
    assert!(matches!(
        Config::parse(config),
        Err(ConfigError::InvalidCommand { .. })
    ));
}

#[test]
fn malformed_config_is_an_error() {
    assert!(Config::parse("[[expansion]]\ntrigger = \":x\"\n").is_err());
}

#[test]
fn engine_rejects_manually_constructed_invalid_config() {
    let config = Config {
        expansion: vec![crate::ExpansionConfig {
            group: String::new(),
            id: crate::ExpansionConfig::new_id(),
            trigger: String::new(),
            replacement: "value".into(),
            html: None,
            delivery: crate::ExpansionDelivery::Insert,
            description: String::new(),
            tags: Vec::new(),
            category: String::new(),
            app_filter: Vec::new(),
            match_mode: MatchMode::Immediate,
            command: None,
            enabled: true,
            propagate_case: false,
            aliases: Vec::new(),
            output_file: None,
        }],
        hotkey: Vec::new(),
        settings: crate::Settings::default(),
        organization: crate::config::OrganizationPolicy::default(),
    };
    assert!(matches!(
        ExpansionEngine::new(config),
        Err(crate::ConfigError::EmptyTrigger { index: 0 })
    ));
}

#[test]
fn nul_characters_are_rejected() {
    let trigger = r#"[[expansion]]
trigger = "a\u0000b"
replacement = "ok""#;
    assert!(matches!(
        Config::parse(trigger),
        Err(crate::ConfigError::NulCharacter {
            field: "trigger",
            ..
        })
    ));
    let replacement = r#"[[expansion]]
trigger = ":x"
replacement = "bad\u0000value""#;
    assert!(matches!(
        Config::parse(replacement),
        Err(crate::ConfigError::NulCharacter {
            field: "replacement",
            ..
        })
    ));
}

#[test]
fn processes_each_character_in_a_chunk() {
    let mut engine = engine();
    let results = engine.process(InputEvent::Text("prefix :hello suffix".into()));
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].trigger.as_ref(), ":hello");
}

#[test]
fn reusable_text_results_match_owned_processing_and_keep_capacity() {
    let config =
        Config::parse("[[expansion]]\ntrigger = \":x\"\nreplacement = \"expanded\"").unwrap();
    let mut reusable_engine = ExpansionEngine::new(config.clone()).unwrap();
    let mut owned_engine = ExpansionEngine::new(config).unwrap();
    let mut reusable = Vec::with_capacity(4);
    let allocation = reusable.as_ptr();

    reusable_engine.process_text_into(":x", &mut reusable);
    let owned = owned_engine.process(InputEvent::Text(":x".into()));
    assert_eq!(reusable, owned);
    assert_eq!(reusable.len(), 1);
    assert_eq!(reusable.as_ptr(), allocation);

    reusable_engine.process_text_into("ordinary text", &mut reusable);
    assert!(reusable.is_empty());
    assert_eq!(reusable.capacity(), 4);
    assert_eq!(reusable.as_ptr(), allocation);

    reusable_engine.process_text_into(":x", &mut reusable);
    assert_eq!(reusable, owned);
    assert_eq!(reusable.as_ptr(), allocation);
}

#[test]
fn reusable_deferred_results_are_cleared_and_reused() {
    let config =
        Config::parse("[[expansion]]\ntrigger = \":x\"\nreplacement = \"expanded\"").unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let mut pending = Vec::with_capacity(2);
    let allocation = pending.as_ptr();

    engine.process_deferred_into(InputEvent::Text(":x".into()), &mut pending);
    assert_eq!(pending.len(), 1);
    let first = pending[0].clone();
    assert_eq!(pending.as_ptr(), allocation);

    engine.process_deferred_into(
        InputEvent::Key(KeyChord::parse("Ctrl+K").unwrap()),
        &mut pending,
    );
    assert!(pending.is_empty());
    assert_eq!(pending.capacity(), 2);
    assert_eq!(pending.as_ptr(), allocation);

    engine.process_deferred_into(InputEvent::Text(":x".into()), &mut pending);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].matched_text, first.matched_text);
    assert_eq!(pending.as_ptr(), allocation);
}

#[test]
fn deferred_character_processing_matches_single_character_text_events() {
    let config = Config::parse(
        r#"[[expansion]]
trigger = ":x"
replacement = "expanded""#,
    )
    .unwrap();
    let mut char_engine = ExpansionEngine::new(config.clone()).unwrap();
    let mut text_engine = ExpansionEngine::new(config).unwrap();
    let mut reusable = Vec::with_capacity(2);
    let allocation = reusable.as_ptr();

    char_engine.process_deferred_char_into(':', &mut reusable);
    let mut first = text_engine.process_deferred(InputEvent::Text(":".into()));
    assert_eq!(reusable.len(), first.len());
    assert!(reusable.is_empty());
    assert_eq!(reusable.as_ptr(), allocation);

    char_engine.process_deferred_char_into('x', &mut reusable);
    first = text_engine.process_deferred(InputEvent::Text("x".into()));
    assert_eq!(reusable.len(), first.len());
    assert_eq!(reusable.len(), 1);
    assert_eq!(reusable[0].matched_text, ":x");
    assert_eq!(reusable[0].trigger, first[0].trigger);
    assert_eq!(reusable.as_ptr(), allocation);
}

#[test]
fn delimiter_event_matches_the_borrowed_text_path() {
    let config = Config::parse(
        r#"[[expansion]]
trigger = ":sig "
replacement = "regards"
match_mode = "word-boundary""#,
    )
    .unwrap();
    let mut delimiter_engine = ExpansionEngine::new(config.clone()).unwrap();
    let mut text_engine = ExpansionEngine::new(config).unwrap();

    assert!(delimiter_engine
        .process(InputEvent::Text(":sig".into()))
        .is_empty());
    assert!(text_engine
        .process(InputEvent::Text(":sig".into()))
        .is_empty());

    let delimiter_results = delimiter_engine.process(InputEvent::Delimiter(' '));
    let text_results = text_engine.process(InputEvent::Text(" ".into()));
    assert_eq!(delimiter_results, text_results);
    assert_eq!(delimiter_engine.buffer, text_engine.buffer);
}

#[test]
fn scalar_text_event_matches_owned_text_without_a_temporary_string() {
    let config = Config::parse(
        r#"[[expansion]]
trigger = ":x"
replacement = "expanded""#,
    )
    .unwrap();
    let mut scalar_engine = ExpansionEngine::new(config.clone()).unwrap();
    let mut owned_engine = ExpansionEngine::new(config.clone()).unwrap();

    let scalar_prefix = scalar_engine.process(InputEvent::TextChar(':'));
    let owned_prefix = owned_engine.process(InputEvent::Text(":".into()));
    assert_eq!(scalar_prefix, owned_prefix);
    assert_eq!(scalar_engine.buffer, owned_engine.buffer);

    let scalar_result = scalar_engine.process(InputEvent::TextChar('x'));
    let owned_result = owned_engine.process(InputEvent::Text("x".into()));
    assert_eq!(scalar_result, owned_result);
    assert_eq!(scalar_result.len(), 1);
    assert_eq!(scalar_engine.buffer, owned_engine.buffer);

    let mut scalar_deferred = ExpansionEngine::new(config.clone()).unwrap();
    let mut owned_deferred = ExpansionEngine::new(config).unwrap();
    let mut scalar_pending = Vec::new();
    let mut owned_pending = Vec::new();
    scalar_deferred.process_deferred_into(InputEvent::TextChar(':'), &mut scalar_pending);
    owned_deferred.process_deferred_into(InputEvent::Text(":".into()), &mut owned_pending);
    assert!(scalar_pending.is_empty() && owned_pending.is_empty());
    scalar_deferred.process_deferred_into(InputEvent::TextChar('x'), &mut scalar_pending);
    owned_deferred.process_deferred_into(InputEvent::Text("x".into()), &mut owned_pending);
    assert_eq!(scalar_pending.len(), 1);
    assert_eq!(owned_pending.len(), 1);
    assert_eq!(scalar_pending[0].trigger, owned_pending[0].trigger);
    assert_eq!(
        scalar_pending[0].matched_text,
        owned_pending[0].matched_text
    );
    assert_eq!(
        scalar_pending[0].template_text,
        owned_pending[0].template_text
    );
    assert_eq!(scalar_pending[0].generation, owned_pending[0].generation);
}

#[test]
fn expansion_results_are_bounded_per_text_event() {
    let config = Config::parse("[[expansion]]\ntrigger = \":x\"\nreplacement = \"ok\"").unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let results = engine.process(InputEvent::Text(":x".repeat(MAX_RESULTS_PER_EVENT + 1)));
    assert_eq!(results.len(), MAX_RESULTS_PER_EVENT);

    // Hitting the budget must not leave a partial trigger in the matcher.
    assert_eq!(engine.process(InputEvent::Text(":x".into())).len(), 1);
}

#[test]
fn result_budget_treats_skipped_text_as_unknown_context() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":x\"\nreplacement = \"ok\"\n\
         [[expansion]]\ntrigger = \":sig\"\nreplacement = \"signature\"\nmatch_mode = \"word-boundary\"",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let mut text = ":x".repeat(MAX_RESULTS_PER_EVENT + 1);
    text.push_str("word");
    assert_eq!(
        engine.process(InputEvent::Text(text)).len(),
        MAX_RESULTS_PER_EVENT
    );

    // "word" is in the document even though the event stopped matching, so
    // ":sig" typed next may be embedded in a word and must not expand.
    assert!(engine.process(InputEvent::Text(":sig ".into())).is_empty());
}

#[test]
fn duplicate_triggers_are_rejected() {
    let config = "[[expansion]]\ntrigger = \":x\"\nreplacement = \"a\"\n[[expansion]]\ntrigger = \":x\"\nreplacement = \"b\"";
    assert!(matches!(
        Config::parse(config),
        Err(crate::ConfigError::DuplicateTrigger { .. })
    ));
}

#[test]
fn prefix_triggers_use_the_longest_match() {
    let config = "[[expansion]]\ntrigger = \":h\"\nreplacement = \"a\"\n[[expansion]]\ntrigger = \":hello\"\nreplacement = \"b\"";
    let mut engine = ExpansionEngine::new(Config::parse(config).unwrap()).unwrap();
    let result = engine.process(InputEvent::Text(":hello".into()));
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].insert, "b");
}

#[test]
fn short_prefix_waits_for_more_input_or_a_boundary() {
    let config = "[[expansion]]\ntrigger = \":h\"\nreplacement = \"short\"\n[[expansion]]\ntrigger = \":hello\"\nreplacement = \"long\"";
    let mut engine = ExpansionEngine::new(Config::parse(config).unwrap()).unwrap();
    assert!(engine.process(InputEvent::Text(":h".into())).is_empty());
    let result = engine.process(InputEvent::Text("x".into()));
    assert_eq!(result[0].insert, "short");

    assert!(engine.process(InputEvent::Text(":h".into())).is_empty());
    let result = engine.process(InputEvent::EndOfInput);
    assert_eq!(result[0].insert, "short");
}

#[test]
fn word_boundary_mode_rejects_embedded_trigger() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"signature\"\nmatch_mode = \"word-boundary\"",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert!(engine.process(InputEvent::Text("x:sig".into())).is_empty());
    assert_eq!(
        engine.process(InputEvent::Text(" :sig ".into()))[0].insert,
        "signature"
    );
}

/// Regression test: when `max_buffer_chars` is small enough that the
/// character preceding a word-boundary trigger gets evicted from the
/// buffer before the trigger finishes matching, the engine must fail
/// closed (reject the match) rather than treat the evicted, unknown
/// character as "no boundary violation".
#[test]
fn word_boundary_mode_fails_closed_when_buffer_truncates_preceding_context() {
    let config = || {
        Config::parse(
            "[settings]\nmax_buffer_chars = 4\n[[expansion]]\ntrigger = \":sig\"\nreplacement = \"signature\"\nmatch_mode = \"word-boundary\"",
        )
        .unwrap()
    };
    // "hello:sig" typed one character at a time: by the time ":sig" (4
    // chars) fills the 4-char buffer, the "o" that should block a
    // word-boundary match has already been evicted. Must still reject
    // rather than treat the unknown evicted character as a non-issue.
    let mut engine = ExpansionEngine::new(config()).unwrap();
    assert!(engine
        .process(InputEvent::Text("hello:sig".into()))
        .is_empty());
    // A real word boundary (nothing precedes the trigger at all) must
    // still match even with the same small buffer: this is the case
    // truncation must not be confused with. The trailing space is the
    // terminating character word-boundary mode needs to resolve the
    // match at all.
    let mut engine = ExpansionEngine::new(config()).unwrap();
    assert_eq!(
        engine.process(InputEvent::Text(":sig ".into()))[0].insert,
        "signature"
    );
}

#[test]
fn word_boundary_mode_is_unicode_aware() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"signature\"\nmatch_mode = \"word-boundary\"",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert!(engine.process(InputEvent::Text("é:sig".into())).is_empty());
    assert_eq!(
        engine.process(InputEvent::Text(" :sig ".into()))[0].insert,
        "signature"
    );
}

#[test]
fn word_boundary_mode_keeps_grapheme_continuations_together() {
    let config = || {
        Config::parse(
            "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"signature\"\nmatch_mode = \"word-boundary\"",
        )
        .unwrap()
    };

    // NFC, decomposed Latin, Indic marks, a ZWJ sequence, and a non-Latin
    // script must all count as word continuations before the trigger.
    for prefix in [
        "é",
        "e\u{301}",
        "क\u{094d}",
        "का",
        "👩\u{200d}💻",
        "مَرْحَبًا",
        "rock’",
    ] {
        let mut engine = ExpansionEngine::new(config()).unwrap();
        assert!(
            engine
                .process(InputEvent::Text(format!("{prefix}:sig")))
                .is_empty(),
            "word boundary incorrectly accepted after {prefix:?}"
        );
    }

    // Combining marks and apostrophes also continue the word after a trigger,
    // so they must not prematurely resolve a word-boundary match.
    for suffix in ["\u{301}", "\u{094d}", "\u{200d}", "’"] {
        let mut engine = ExpansionEngine::new(config()).unwrap();
        assert!(
            engine
                .process(InputEvent::Text(format!(":sig{suffix}")))
                .is_empty(),
            "word boundary incorrectly resolved before suffix {suffix:?}"
        );
    }
}

#[test]
fn word_boundary_mode_waits_for_a_trailing_boundary() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"signature\"\nmatch_mode = \"word-boundary\"",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert!(engine.process(InputEvent::Text(":sig".into())).is_empty());
    assert!(engine.process(InputEvent::Text("X".into())).is_empty());
    assert!(engine.process(InputEvent::Text(" :sig".into())).is_empty());
    assert_eq!(
        engine.process(InputEvent::EndOfInput)[0].insert,
        "signature"
    );
}

struct RecordingInjector {
    calls: Vec<String>,
}

impl crate::TextInjector for RecordingInjector {
    fn name(&self) -> &'static str {
        "test"
    }

    fn capabilities(&self) -> crate::InjectorCapabilities {
        crate::InjectorCapabilities {
            insertion_mode: "test",
            cursor_reposition: true,
            full_unicode: true,
            ..crate::InjectorCapabilities::default()
        }
    }

    fn erase(&mut self, trigger: &str) -> Result<(), crate::InjectorError> {
        self.calls.push(format!("erase:{trigger}"));
        Ok(())
    }

    fn insert(&mut self, text: &str) -> Result<(), crate::InjectorError> {
        self.calls.push(format!("insert:{text}"));
        Ok(())
    }

    fn move_cursor_left(&mut self, count: usize) -> Result<(), crate::InjectorError> {
        self.calls.push(format!("left:{count}"));
        Ok(())
    }
}

struct CapabilityInjector {
    calls: Vec<String>,
    capabilities: crate::InjectorCapabilities,
}

impl crate::TextInjector for CapabilityInjector {
    fn name(&self) -> &'static str {
        "capability-test"
    }

    fn capabilities(&self) -> crate::InjectorCapabilities {
        self.capabilities
    }

    fn preflight_text(&mut self, text: &str) -> Result<(), crate::InjectorError> {
        if text == "refuse!" {
            return Err(crate::InjectorError {
                backend: self.name(),
                message: "test preflight refusal".into(),
                retryable: false,
            });
        }
        Ok(())
    }

    fn erase(&mut self, trigger: &str) -> Result<(), crate::InjectorError> {
        self.calls.push(format!("erase:{trigger}"));
        Ok(())
    }

    fn insert(&mut self, text: &str) -> Result<(), crate::InjectorError> {
        self.calls.push(format!("insert:{text}"));
        Ok(())
    }

    fn move_cursor_left(&mut self, count: usize) -> Result<(), crate::InjectorError> {
        self.calls.push(format!("left:{count}"));
        Ok(())
    }
}

#[test]
fn apply_preflights_backend_capabilities_before_destructive_output() {
    let result = ExpansionResult {
        snippet_id: Arc::from(""),
        trigger: ":x".into(),
        matched_text: ":x".into(),
        insert: "x".repeat(251).into(),
        cursor_offset: None,
        reinsert_after: None,
        command_backed: false,
        undoable: true,
        folded_suffix_chars: 0,
        reservation: None,
    };
    let mut injector = CapabilityInjector {
        calls: Vec::new(),
        capabilities: crate::InjectorCapabilities {
            insertion_mode: "bounded atomic test route",
            max_text_chars: 250,
            atomic_replace: true,
            replacement_guarantee: crate::ReplacementGuarantee::Atomic,
            ..crate::InjectorCapabilities::default()
        },
    };
    let outcome = ExpansionEngine::apply(&mut injector, &result);
    assert!(matches!(
        outcome,
        crate::TransactionOutcome::NotApplied { ref source }
            if source.message.contains("supports at most 250")
    ));
    assert!(injector.calls.is_empty());
}

#[test]
fn non_atomic_replacement_obeys_the_explicit_configured_limit() {
    crate::set_keystroke_max_chars(1_000);
    let result = ExpansionResult {
        snippet_id: Arc::from(""),
        trigger: ":x".into(),
        matched_text: ":x".into(),
        insert: "r".repeat(250).into(),
        cursor_offset: None,
        reinsert_after: Some(' '),
        command_backed: false,
        undoable: true,
        folded_suffix_chars: 0,
        reservation: None,
    };
    let mut injector = CapabilityInjector {
        calls: Vec::new(),
        capabilities: crate::InjectorCapabilities {
            insertion_mode: "libei keysym fallback",
            max_text_chars: 250,
            expected_throughput_chars_per_sec: Some(83),
            cursor_reposition: true,
            ..crate::InjectorCapabilities::default()
        },
    };
    let mut over_route_limit = result.clone();
    over_route_limit.insert = "r".repeat(251).into();
    assert!(matches!(
        ExpansionEngine::apply(&mut injector, &over_route_limit),
        crate::TransactionOutcome::NotApplied { ref source }
            if source.message.contains("configured 250 characters")
    ));
    assert!(injector.calls.is_empty());
    let mut too_long = result.clone();
    too_long.insert = "r".repeat(8).into();
    too_long.reinsert_after = Some(' ');
    assert!(ExpansionEngine::apply(&mut injector, &too_long).is_output_acknowledged());
    assert_eq!(injector.calls.len(), 2);
    injector.calls.clear();
    let mut fits = result;
    fits.insert = "r".repeat(7).into();
    fits.reinsert_after = Some(' ');
    assert!(ExpansionEngine::apply(&mut injector, &fits).is_output_acknowledged());
    assert_eq!(injector.calls.len(), 2);
    crate::set_keystroke_max_chars(crate::DEFAULT_KEYSTROKE_MAX_CHARS);
}

struct UnknownRatePacedInjector {
    calls: Vec<String>,
}

impl crate::TextInjector for UnknownRatePacedInjector {
    fn name(&self) -> &'static str {
        "unknown-rate-paced-test"
    }

    fn capabilities(&self) -> crate::InjectorCapabilities {
        crate::InjectorCapabilities {
            insertion_mode: "paced synthetic test keys",
            replacement_guarantee: crate::ReplacementGuarantee::BestEffort,
            ..crate::InjectorCapabilities::default()
        }
    }

    fn uses_paced_synthetic_output(&self) -> bool {
        true
    }

    fn erase(&mut self, trigger: &str) -> Result<(), crate::InjectorError> {
        self.calls.push(format!("erase:{trigger}"));
        Ok(())
    }

    fn insert(&mut self, text: &str) -> Result<(), crate::InjectorError> {
        self.calls.push(format!("insert:{text}"));
        Ok(())
    }
}

#[test]
fn paced_output_without_a_declared_rate_is_still_typed() {
    // Routes such as the wlroots virtual keyboard type key by key but do not
    // declare a throughput. They must not be refused for lacking one.
    let result = ExpansionResult {
        snippet_id: Arc::from(""),
        trigger: ":sig".into(),
        matched_text: ":sig".into(),
        insert: "replace".into(),
        cursor_offset: None,
        reinsert_after: None,
        command_backed: false,
        undoable: true,
        folded_suffix_chars: 0,
        reservation: None,
    };
    let mut injector = UnknownRatePacedInjector { calls: Vec::new() };

    let outcome = ExpansionEngine::apply(&mut injector, &result);

    assert!(outcome.is_output_acknowledged(), "{outcome}");
    assert_eq!(injector.calls, ["erase::sig", "insert:replace"]);
}

#[test]
fn apply_reports_backend_text_preflight_refusal_as_not_applied() {
    let result = ExpansionResult {
        snippet_id: Arc::from(""),
        trigger: ":x".into(),
        matched_text: ":x".into(),
        insert: "refuse".into(),
        cursor_offset: None,
        reinsert_after: Some('!'),
        command_backed: false,
        undoable: true,
        folded_suffix_chars: 0,
        reservation: None,
    };
    let mut injector = CapabilityInjector {
        calls: Vec::new(),
        capabilities: crate::InjectorCapabilities::default(),
    };
    let outcome = ExpansionEngine::apply(&mut injector, &result);
    assert!(matches!(
        outcome,
        crate::TransactionOutcome::NotApplied { ref source }
            if source.message == "test preflight refusal"
    ));
    assert!(
        injector.calls.is_empty(),
        "preflight refusal must send no output"
    );
}

#[test]
fn apply_preflight_counts_reinserted_delimiter_as_one_character() {
    // A multi-byte delimiter is still one character toward the limit.
    let result = ExpansionResult {
        snippet_id: Arc::from(""),
        trigger: ":x".into(),
        matched_text: ":x".into(),
        insert: "x".repeat(249).into(),
        cursor_offset: None,
        reinsert_after: Some('—'),
        command_backed: false,
        undoable: true,
        folded_suffix_chars: 0,
        reservation: None,
    };
    let mut injector = CapabilityInjector {
        calls: Vec::new(),
        capabilities: crate::InjectorCapabilities {
            insertion_mode: "atomic capability limit test",
            max_text_chars: 250,
            atomic_replace: true,
            replacement_guarantee: crate::ReplacementGuarantee::Atomic,
            full_unicode: true,
            ..crate::InjectorCapabilities::default()
        },
    };
    let outcome = ExpansionEngine::apply(&mut injector, &result);
    assert!(outcome.is_output_acknowledged(), "{outcome:?}");
}

#[test]
fn apply_allows_zero_cursor_offset_without_cursor_support() {
    let result = ExpansionResult {
        snippet_id: Arc::from(""),
        trigger: ":x".into(),
        matched_text: ":x".into(),
        insert: "x".into(),
        cursor_offset: Some(0),
        reinsert_after: None,
        command_backed: false,
        undoable: true,
        folded_suffix_chars: 0,
        reservation: None,
    };
    let mut injector = CapabilityInjector {
        calls: Vec::new(),
        capabilities: crate::InjectorCapabilities {
            insertion_mode: "no cursor",
            ..crate::InjectorCapabilities::default()
        },
    };
    let outcome = ExpansionEngine::apply(&mut injector, &result);
    assert!(outcome.is_output_acknowledged(), "{outcome:?}");
}

#[test]
fn apply_rejects_unrepresentable_unicode_before_output() {
    let result = ExpansionResult {
        snippet_id: Arc::from(""),
        trigger: ":x".into(),
        matched_text: ":x".into(),
        insert: "café".into(),
        cursor_offset: None,
        reinsert_after: None,
        command_backed: false,
        undoable: true,
        folded_suffix_chars: 0,
        reservation: None,
    };
    let mut injector = CapabilityInjector {
        calls: Vec::new(),
        capabilities: crate::InjectorCapabilities {
            insertion_mode: "keysym fallback",
            ..crate::InjectorCapabilities::default()
        },
    };
    let outcome = ExpansionEngine::apply(&mut injector, &result);
    assert!(matches!(
        outcome,
        crate::TransactionOutcome::NotApplied { ref source }
            if source.message.contains("cannot guarantee")
    ));
    assert!(injector.calls.is_empty());
}

#[test]
fn apply_erases_before_inserting() {
    let result = ExpansionResult {
        snippet_id: Arc::from(""),
        trigger: ":x".into(),
        matched_text: ":x".into(),
        insert: "value".into(),
        cursor_offset: None,
        reinsert_after: None,
        command_backed: false,
        undoable: true,
        folded_suffix_chars: 0,
        reservation: None,
    };
    let mut injector = RecordingInjector { calls: Vec::new() };
    assert!(ExpansionEngine::apply(&mut injector, &result).is_output_acknowledged());
    assert_eq!(injector.calls, ["erase::x", "insert:value"]);
}

struct FailingNonAtomicInjector {
    fail_on_erase: bool,
    fail_on_insert: bool,
    calls: Vec<String>,
}

impl crate::TextInjector for FailingNonAtomicInjector {
    fn name(&self) -> &'static str {
        "failing-non-atomic-test"
    }

    fn erase(&mut self, trigger: &str) -> Result<(), crate::InjectorError> {
        self.calls.push(format!("erase:{trigger}"));
        if self.fail_on_erase {
            return Err(crate::InjectorError {
                backend: self.name(),
                message: "injected erase failure".into(),
                retryable: true,
            });
        }
        Ok(())
    }

    fn insert(&mut self, text: &str) -> Result<(), crate::InjectorError> {
        self.calls.push(format!("insert:{text}"));
        if self.fail_on_insert {
            return Err(crate::InjectorError {
                backend: self.name(),
                message: "injected insert failure after partial output".into(),
                retryable: true,
            });
        }
        Ok(())
    }
}

fn failure_injection_result() -> ExpansionResult {
    ExpansionResult {
        snippet_id: Arc::from(""),
        trigger: ":x".into(),
        matched_text: ":x".into(),
        insert: "replace".into(),
        cursor_offset: None,
        reinsert_after: None,
        command_backed: false,
        undoable: true,
        folded_suffix_chars: 0,
        reservation: None,
    }
}

#[test]
fn non_atomic_failure_during_erase_is_unknown_and_never_applied() {
    let mut injector = FailingNonAtomicInjector {
        fail_on_erase: true,
        fail_on_insert: false,
        calls: Vec::new(),
    };
    let outcome = ExpansionEngine::apply(&mut injector, &failure_injection_result());
    assert!(matches!(
        outcome,
        crate::TransactionOutcome::UnknownPartialFailure { .. }
    ));
    assert_eq!(injector.calls, ["erase::x"]);
}

#[test]
fn non_atomic_failure_during_insert_is_unknown_and_not_replayed() {
    let mut injector = FailingNonAtomicInjector {
        fail_on_erase: false,
        fail_on_insert: true,
        calls: Vec::new(),
    };
    let outcome = ExpansionEngine::apply(&mut injector, &failure_injection_result());
    assert!(matches!(
        outcome,
        crate::TransactionOutcome::UnknownPartialFailure { .. }
    ));
    assert_eq!(injector.calls, ["erase::x", "insert:replace"]);
}

#[test]
fn non_atomic_failures_with_delimiter_reinsertion_are_unknown_and_not_replayed() {
    let result = ExpansionResult {
        reinsert_after: Some(' '),
        ..failure_injection_result()
    };
    for (fail_on_erase, expected_calls) in [
        (true, vec!["erase::x "]),
        (false, vec!["erase::x ", "insert:replace "]),
    ] {
        let mut injector = FailingNonAtomicInjector {
            fail_on_erase,
            fail_on_insert: !fail_on_erase,
            calls: Vec::new(),
        };
        let outcome = ExpansionEngine::apply(&mut injector, &result);
        assert!(
            matches!(
                outcome,
                crate::TransactionOutcome::UnknownPartialFailure { .. }
            ),
            "fail_on_erase={fail_on_erase}: {outcome:?}"
        );
        // The delimiter travels with the erase and insert; nothing is retried.
        assert_eq!(injector.calls, expected_calls);
    }
}

#[test]
fn cursor_failure_after_delimiter_reinsertion_is_reported_as_applied() {
    let result = ExpansionResult {
        cursor_offset: Some(1),
        reinsert_after: Some(' '),
        ..failure_injection_result()
    };
    let outcome = ExpansionEngine::apply(&mut CursorFailingInjector, &result);
    assert!(matches!(
        &outcome,
        crate::TransactionOutcome::AppliedWithCursorPositionFailure { .. }
    ));
    assert!(outcome.is_output_acknowledged());
}

struct AtomicInjector {
    calls: Vec<String>,
}

struct UncertainAtomicFailureInjector {
    atomic_contract: bool,
}

impl crate::TextInjector for UncertainAtomicFailureInjector {
    fn name(&self) -> &'static str {
        "uncertain-atomic-test"
    }

    fn capabilities(&self) -> crate::InjectorCapabilities {
        crate::InjectorCapabilities {
            atomic_replace: true,
            replacement_guarantee: if self.atomic_contract {
                crate::ReplacementGuarantee::Atomic
            } else {
                crate::ReplacementGuarantee::VerifiedSurroundingText
            },
            ..crate::InjectorCapabilities::default()
        }
    }

    fn replace_error_may_have_applied(&self) -> bool {
        true
    }

    fn erase(&mut self, _: &str) -> Result<(), crate::InjectorError> {
        unreachable!("atomic replacement uses replace")
    }

    fn insert(&mut self, _: &str) -> Result<(), crate::InjectorError> {
        unreachable!("atomic replacement uses replace")
    }

    fn replace(&mut self, _: &str, _: &str) -> Result<(), crate::InjectorError> {
        Err(crate::InjectorError {
            backend: self.name(),
            message: "flush acknowledgement lost".into(),
            retryable: true,
        })
    }
}

#[test]
fn atomic_replace_error_with_lost_acknowledgement_is_non_replayable() {
    let outcome = ExpansionEngine::apply(
        &mut UncertainAtomicFailureInjector {
            atomic_contract: true,
        },
        &failure_injection_result(),
    );

    assert!(matches!(
        outcome,
        crate::TransactionOutcome::UnknownApplicationOutcome { ref source }
            if source.message == "flush acknowledgement lost"
    ));
}

#[test]
fn inconsistent_atomic_claim_is_classified_as_partial_uncertainty() {
    let outcome = ExpansionEngine::apply(
        &mut UncertainAtomicFailureInjector {
            atomic_contract: false,
        },
        &failure_injection_result(),
    );

    assert!(matches!(
        outcome,
        crate::TransactionOutcome::UnknownPartialFailure { ref source }
            if source.message == "flush acknowledgement lost"
    ));
}

#[test]
fn uncertain_deferred_result_is_discarded_before_the_next_input_event() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":x"
        replacement = "replacement"
    "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let pending = engine
        .process_deferred(InputEvent::Text(":x".into()))
        .pop()
        .expect("trigger should be reserved");
    let result = match engine.dispatch_pending_with_policy(pending, 0).unwrap() {
        PendingExpansionDispatch::Ready(result) => result,
        PendingExpansionDispatch::Queued => panic!("static replacement must be ready"),
    };

    engine.discard_deferred_result(&result);
    let next = engine.process_deferred(InputEvent::Text(" ".into()));

    assert!(next.is_empty(), "uncertain trigger must not be replayed");
}

impl crate::TextInjector for AtomicInjector {
    fn name(&self) -> &'static str {
        "atomic-test"
    }

    fn erase(&mut self, _: &str) -> Result<(), crate::InjectorError> {
        panic!("atomic backend should not use the default erase path")
    }

    fn insert(&mut self, _: &str) -> Result<(), crate::InjectorError> {
        panic!("atomic backend should not use the default insert path")
    }

    fn replace(&mut self, trigger: &str, text: &str) -> Result<(), crate::InjectorError> {
        self.calls.push(format!("replace:{trigger}:{text}"));
        Ok(())
    }
}

#[test]
fn apply_uses_atomic_backend_operation_when_available() {
    let result = ExpansionResult {
        snippet_id: Arc::from(""),
        trigger: ":x".into(),
        matched_text: ":x".into(),
        insert: "value".into(),
        cursor_offset: None,
        reinsert_after: None,
        command_backed: false,
        undoable: true,
        folded_suffix_chars: 0,
        reservation: None,
    };
    let mut injector = AtomicInjector { calls: Vec::new() };
    assert!(ExpansionEngine::apply(&mut injector, &result).is_output_acknowledged());
    assert_eq!(injector.calls, ["replace::x:value"]);
}

#[test]
fn apply_replaces_typed_trigger_and_commits_terminator() {
    let result = ExpansionResult {
        snippet_id: Arc::from(""),
        trigger: ":sig".into(),
        matched_text: ":SIG".into(),
        insert: "Regards".into(),
        cursor_offset: Some(2),
        reinsert_after: Some(' '),
        command_backed: false,
        undoable: true,
        folded_suffix_chars: 0,
        reservation: None,
    };
    let mut injector = RecordingInjector { calls: Vec::new() };
    assert!(ExpansionEngine::apply(&mut injector, &result).is_output_acknowledged());
    assert_eq!(injector.calls, ["erase::SIG ", "insert:Regards ", "left:3"]);
}

struct CursorFailingInjector;

impl crate::TextInjector for CursorFailingInjector {
    fn name(&self) -> &'static str {
        "cursor-failing-test"
    }

    fn capabilities(&self) -> crate::InjectorCapabilities {
        crate::InjectorCapabilities {
            insertion_mode: "cursor-failing-test",
            cursor_reposition: true,
            ..crate::InjectorCapabilities::default()
        }
    }

    fn erase(&mut self, _: &str) -> Result<(), crate::InjectorError> {
        Ok(())
    }

    fn insert(&mut self, _: &str) -> Result<(), crate::InjectorError> {
        Ok(())
    }

    fn move_cursor_left(&mut self, _: usize) -> Result<(), crate::InjectorError> {
        Err(crate::InjectorError {
            backend: "cursor-failing-test",
            message: "cursor movement failed".into(),
            retryable: false,
        })
    }
}

#[test]
fn cursor_failure_is_reported_after_output_acknowledgement() {
    let result = ExpansionResult {
        snippet_id: Arc::from(""),
        trigger: ":x".into(),
        matched_text: ":x".into(),
        insert: "value".into(),
        cursor_offset: Some(1),
        reinsert_after: None,
        command_backed: false,
        undoable: true,
        folded_suffix_chars: 0,
        reservation: None,
    };
    let outcome = ExpansionEngine::apply(&mut CursorFailingInjector, &result);
    assert!(matches!(
        &outcome,
        crate::TransactionOutcome::AppliedWithCursorPositionFailure { .. }
    ));
    assert!(outcome.is_output_acknowledged());
}

#[test]
fn sensitive_focus_disables_matching_and_clears_buffer() {
    let mut engine = engine();
    assert!(engine.process(InputEvent::Text(":hel".into())).is_empty());
    engine.process(InputEvent::FocusChanged { sensitive: true });
    assert!(engine.process(InputEvent::Text("lo".into())).is_empty());
    engine.process(InputEvent::FocusChanged { sensitive: false });
    assert!(engine.process(InputEvent::Text(":hello".into())).len() == 1);
}

#[test]
fn disabled_expansions_do_not_match() {
    let config = "[[expansion]]\ntrigger = \":off\"\nreplacement = \"secret\"\nenabled = false";
    let mut engine = ExpansionEngine::new(Config::parse(config).unwrap()).unwrap();
    assert!(engine.process(InputEvent::Text(":off".into())).is_empty());
}

#[test]
fn disabled_prefix_does_not_block_enabled_expansion() {
    let config = r#"
        [[expansion]]
        trigger = ":x"
        replacement = "disabled"
        enabled = false

        [[expansion]]
        trigger = ":xyz"
        replacement = "enabled"
    "#;
    let mut engine = ExpansionEngine::new(Config::parse(config).unwrap()).unwrap();
    let result = engine.process(InputEvent::Text(":xyz".into()));
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].insert, "enabled");
}

#[test]
fn disabled_duplicate_does_not_block_enabled_expansion() {
    let config = r#"
        [[expansion]]
        trigger = ":x"
        replacement = "disabled"
        enabled = false

        [[expansion]]
        trigger = ":x"
        replacement = "enabled"
    "#;
    let mut engine = ExpansionEngine::new(Config::parse(config).unwrap()).unwrap();
    let result = engine.process(InputEvent::Text(":x".into()));
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].insert, "enabled");
}

#[test]
fn unknown_config_fields_are_rejected() {
    let config = "[[expansion]]\ntrigger = \":x\"\nreplacement = \"ok\"\nwat = true";
    assert!(Config::parse(config).is_err());
}

#[test]
fn invalid_template_is_rejected_before_activation() {
    let config = "[[expansion]]\ntrigger = \":x\"\nreplacement = \"{{unknown}}\"";
    assert!(matches!(
        Config::parse(config),
        Err(crate::ConfigError::InvalidTemplate { .. })
    ));
}

#[test]
fn oversized_replacements_are_rejected() {
    let config = format!(
        "[[expansion]]\ntrigger = \":x\"\nreplacement = \"{}\"",
        "a".repeat(1024 * 1024 + 1)
    );
    assert!(matches!(
        Config::parse(&config),
        Err(crate::ConfigError::ReplacementTooLarge { .. })
    ));
}

#[test]
fn excessive_expansion_count_is_rejected() {
    let mut config = String::new();
    for index in 0..10_001 {
        config.push_str(&format!(
            "[[expansion]]\ntrigger = \":{index}\"\nreplacement = \"x\"\n"
        ));
    }
    assert!(matches!(
        Config::parse(&config),
        Err(crate::ConfigError::TooManyExpansions { .. })
    ));
}

#[test]
fn oversized_configuration_is_rejected_before_parsing() {
    let config = "x".repeat(16 * 1024 * 1024 + 1);
    assert!(matches!(
        Config::parse(&config),
        Err(crate::ConfigError::ConfigTooLarge { .. })
    ));
}

#[test]
fn non_regular_configuration_path_is_rejected() {
    let path =
        crate::short_temp_dir().join(format!("wayexpand-config-directory-{}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    assert!(matches!(
        Config::load(&path),
        Err(crate::ConfigError::NotRegular { .. })
    ));
    std::fs::remove_dir(path).unwrap();
}

#[test]
fn symlinked_configuration_validates_the_resolved_parent() {
    let root =
        crate::short_temp_dir().join(format!("wayexpand-config-symlink-{}", std::process::id()));
    let target = root.join("target.toml");
    let link = root.join("link.toml");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        &target,
        "[[expansion]]\ntrigger = \":x\"\nreplacement = \"ok\"\n",
    )
    .unwrap();
    // Set both modes explicitly rather than inheriting the umask: a
    // default of 002 (Debian/Ubuntu user-private-group setups) yields a
    // group-writable 0775 directory and 0664 file, which `Config::load`
    // correctly rejects, failing this test for the wrong reason.
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(Config::load(&link).is_ok());
    std::fs::remove_file(link).unwrap();
    std::fs::remove_file(target).unwrap();
    std::fs::remove_file(root.join(".target.toml.wayexpand.lock")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[test]
fn fifo_configuration_path_is_rejected_without_blocking() {
    let path =
        crate::short_temp_dir().join(format!("wayexpand-config-fifo-{}", std::process::id()));
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        &path,
        rustix::fs::Mode::from_raw_mode(0o600),
    )
    .unwrap();
    assert!(matches!(
        Config::load(&path),
        Err(crate::ConfigError::NotRegular { .. })
    ));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn group_writable_configuration_is_rejected() {
    let path = crate::short_temp_dir().join(format!(
        "wayexpand-config-permissions-{}",
        std::process::id()
    ));
    std::fs::write(
        &path,
        "[[expansion]]\ntrigger = \":x\"\nreplacement = \"ok\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(matches!(
        Config::load(&path),
        Err(crate::ConfigError::InsecurePermissions { .. })
    ));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn user_owned_configuration_requires_private_mode() {
    let path = crate::short_temp_dir().join(format!(
        "wayexpand-config-user-private-{}",
        std::process::id()
    ));
    std::fs::write(
        &path,
        "[[expansion]]\ntrigger = \":x\"\nreplacement = \"ok\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        Config::load(&path),
        Err(crate::ConfigError::InsecurePermissions { mode: 0o644, .. })
    ));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn writable_non_sticky_configuration_parent_is_rejected() {
    let parent = crate::short_temp_dir().join(format!(
        "wayexpand-config-parent-permissions-{}",
        std::process::id()
    ));
    let path = parent.join("expansions.toml");
    std::fs::create_dir(&parent).unwrap();
    std::fs::write(
        &path,
        "[[expansion]]\ntrigger = \":x\"\nreplacement = \"ok\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o777)).unwrap();
    assert!(matches!(
        Config::load(&path),
        Err(crate::ConfigError::InsecureParent { .. })
    ));
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(parent).unwrap();
}

#[test]
fn excessive_enabled_trigger_data_is_rejected() {
    let mut config = String::new();
    for index in 0..=crate::config::MAX_TOTAL_TRIGGER_CHARS / 128 {
        config.push_str(&format!(
            "[[expansion]]\ntrigger = \":{index:08x}{}\"\nreplacement = \"x\"\n",
            "a".repeat(119)
        ));
    }
    assert!(matches!(
        Config::parse(&config),
        Err(crate::ConfigError::TriggerDataTooLarge { .. })
    ));
}

#[test]
fn buffer_limit_is_bounded() {
    let config = "[settings]\nmax_buffer_chars = 0";
    assert!(matches!(
        Config::parse(config),
        Err(crate::ConfigError::InvalidBufferLimit)
    ));
}

#[test]
fn buffer_limit_can_be_configured() {
    let config =
        "[settings]\nmax_buffer_chars = 2\n[[expansion]]\ntrigger = \":x\"\nreplacement = \"ok\"";
    let mut engine = ExpansionEngine::new(Config::parse(config).unwrap()).unwrap();
    assert_eq!(engine.process(InputEvent::Text("abc:x".into())).len(), 1);
}

#[test]
fn propagate_case_leaves_replacement_unchanged_for_lowercase_trigger() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"regards\"\npropagate_case = true",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert_eq!(
        engine.process(InputEvent::Text(":sig".into()))[0].insert,
        "regards"
    );
}

#[test]
fn propagate_case_uppercases_replacement_for_uppercase_trigger() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"regards\"\npropagate_case = true",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert_eq!(
        engine.process(InputEvent::Text(":SIG".into()))[0].insert,
        "REGARDS"
    );
}

#[test]
fn propagate_case_tracks_unicode_matched_text_for_deletion() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \"ß\"\nreplacement = \"grüße\"\npropagate_case = true",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let result = engine.process(InputEvent::Text("SS".into())).pop().unwrap();

    assert_eq!(result.trigger.as_ref(), "ß");
    assert_eq!(result.matched_text, "SS");
    assert_eq!(result.insert, "GRÜSSE");

    let mut injector = RecordingInjector { calls: Vec::new() };
    assert!(ExpansionEngine::apply(&mut injector, &result).is_output_acknowledged());
    assert_eq!(injector.calls, ["erase:SS", "insert:GRÜSSE"]);
}

#[test]
fn propagate_case_capitalizes_replacement_for_capitalized_trigger() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"regards\"\npropagate_case = true",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert_eq!(
        engine.process(InputEvent::Text(":Sig".into()))[0].insert,
        "Regards"
    );
}

#[test]
fn propagate_case_prefix_matching_uses_the_typed_variant() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":a\"\nreplacement = \"alpha\"\npropagate_case = true\n[[expansion]]\ntrigger = \":ab\"\nreplacement = \"alphabet\"",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();

    let results = engine.process(InputEvent::Text(":Ab".into()));

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].matched_text, ":A");
    assert_eq!(results[0].insert, "Alpha");
}

#[test]
fn propagate_case_works_with_word_boundary_mode() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"regards\"\nmatch_mode = \"word-boundary\"\npropagate_case = true",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert_eq!(
        engine.process(InputEvent::Text(" :SIG ".into()))[0].insert,
        "REGARDS"
    );
}

#[test]
fn propagate_case_is_opt_in_and_does_not_affect_ordinary_triggers() {
    // Without `propagate_case`, matching stays strictly literal:
    // typing the trigger in a different case must not match at all.
    let config =
        Config::parse("[[expansion]]\ntrigger = \":sig\"\nreplacement = \"regards\"").unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert!(engine.process(InputEvent::Text(":SIG".into())).is_empty());
    assert_eq!(
        engine.process(InputEvent::Text(":sig".into()))[0].insert,
        "regards"
    );
}

#[test]
fn cursor_marker_splits_replacement_and_reports_trailing_length() {
    let config =
        Config::parse("[[expansion]]\ntrigger = \":paren\"\nreplacement = \"(){{cursor}}!\"")
            .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let result = engine.process(InputEvent::Text(":paren".into()))[0].clone();
    assert_eq!(result.insert, "()!");
    // "!" is the one character after the marker, so the cursor should
    // land between "(" and ")": one character back from the end.
    assert_eq!(result.cursor_offset, Some(1));
}

#[test]
fn cursor_marker_is_optional_and_defaults_to_end_of_text() {
    let config =
        Config::parse("[[expansion]]\ntrigger = \":sig\"\nreplacement = \"regards\"").unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let result = engine.process(InputEvent::Text(":sig".into()))[0].clone();
    assert_eq!(result.insert, "regards");
    assert_eq!(result.cursor_offset, None);
}

#[test]
fn cursor_marker_works_alongside_other_template_variables() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":hi\"\nreplacement = \"Hi {{cursor}}, {{username}}!\"",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let result = engine.process(InputEvent::Text(":hi".into()))[0].clone();
    let expected_tail = format!(", {}!", crate::TemplateContext::system().username);
    assert_eq!(result.insert, format!("Hi {expected_tail}"));
    assert_eq!(
        result.cursor_offset,
        Some(expected_tail.graphemes(true).count())
    );
}

#[test]
fn cursor_marker_is_not_recognized_in_command_output() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":cmd\"\nreplacement = \"fallback\"\n[expansion.command]\nprogram = \"printf\"\nargs = [\"literal {{cursor}} text\"]",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let result = engine.process(InputEvent::Text(":cmd".into()))[0].clone();
    assert_eq!(result.insert, "literal {{cursor}} text");
    assert_eq!(result.cursor_offset, None);
}

#[test]
fn undo_reverts_the_expansion_immediately_following_it() {
    let config = Config::parse(
        "[settings]\nundo_chord = \"Ctrl+Z\"\n[[expansion]]\ntrigger = \":sig\"\nreplacement = \"regards\"",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let expansion = engine.process(InputEvent::Text(":sig".into()))[0].clone();
    assert_eq!(expansion.insert, "regards");
    let undo = engine
        .try_undo(&KeyChord::parse("Ctrl+Z").unwrap())
        .expect("an expansion is pending to undo");
    // Erases the full inserted replacement and types the original
    // trigger back.
    assert_eq!(undo.matched_text, "regards");
    assert_eq!(undo.insert, ":sig");
}

#[test]
fn unverified_emission_clears_stale_undo_without_creating_new_undo() {
    let config = Config::parse(
        "[settings]\nundo_chord = \"Ctrl+Z\"\n[[expansion]]\ntrigger = \":sig\"\nreplacement = \"regards\"",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let chord = KeyChord::parse("Ctrl+Z").unwrap();
    let previously_applied = ExpansionResult {
        snippet_id: Arc::from("old"),
        trigger: Arc::from(":old"),
        matched_text: ":old".into(),
        insert: "old replacement".into(),
        cursor_offset: None,
        reinsert_after: None,
        command_backed: false,
        undoable: true,
        folded_suffix_chars: 0,
        reservation: None,
    };
    engine.commit_applied_expansion(&previously_applied);
    assert!(engine.prepare_undo(&chord).is_some());

    let unverified = ExpansionResult {
        snippet_id: Arc::from("new"),
        trigger: Arc::from(":sig"),
        matched_text: ":sig".into(),
        insert: "regards".into(),
        cursor_offset: None,
        reinsert_after: None,
        command_backed: false,
        undoable: true,
        folded_suffix_chars: 0,
        reservation: None,
    };
    engine.commit_emitted_unverified_expansion(&unverified);

    assert!(
        engine.prepare_undo(&chord).is_none(),
        "unverified output must not create undo or leave a stale undo transaction"
    );
}

#[test]
fn restoring_or_discarding_a_deferred_result_clears_only_its_provisional_undo() {
    let config = Config::parse(
        "[settings]\nundo_chord = \"Ctrl+Z\"\n[[expansion]]\ntrigger = \":sig\"\nreplacement = \"regards\"",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let pending = engine
        .process_deferred(InputEvent::Text(":sig".into()))
        .pop()
        .expect("trigger should be reserved");
    let result = match engine.dispatch_pending_with_policy(pending, 0).unwrap() {
        PendingExpansionDispatch::Ready(result) => result,
        PendingExpansionDispatch::Queued => panic!("static expansion should be ready"),
    };
    let undo_chord = KeyChord::parse("Ctrl+Z").unwrap();

    engine.restore_deferred_result(&result);
    assert!(
        engine.prepare_undo(&undo_chord).is_none(),
        "restoring a matched trigger must clear its not-yet-emitted undo record"
    );

    let newer_applied = ExpansionResult {
        snippet_id: Arc::from("newer"),
        trigger: Arc::from(":new"),
        matched_text: ":new".into(),
        insert: "new replacement".into(),
        cursor_offset: None,
        reinsert_after: None,
        command_backed: false,
        undoable: true,
        folded_suffix_chars: 0,
        reservation: None,
    };
    engine.commit_applied_expansion(&newer_applied);
    // A stale duplicate for the already restored result has no reservation
    // and must not erase undo state belonging to a later acknowledged result.
    engine.discard_deferred_result(&result);
    assert_eq!(
        engine
            .prepare_undo(&undo_chord)
            .expect("newer undo state should remain")
            .matched_text,
        "new replacement"
    );
}

#[test]
fn undo_applies_by_erasing_the_inserted_text() {
    let config = Config::parse(
        "[settings]\nundo_chord = \"Ctrl+Z\"\n[[expansion]]\ntrigger = \":sig\"\nreplacement = \"regards\"",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let expansion = engine.process(InputEvent::Text(":sig".into()))[0].clone();
    let mut injector = RecordingInjector { calls: Vec::new() };
    assert!(ExpansionEngine::apply(&mut injector, &expansion).is_output_acknowledged());

    let undo = engine
        .try_undo(&KeyChord::parse("Ctrl+Z").unwrap())
        .expect("an expansion is pending to undo");
    assert!(ExpansionEngine::apply(&mut injector, &undo).is_output_acknowledged());

    assert_eq!(
        injector.calls,
        [
            "erase::sig",
            "insert:regards",
            "erase:regards",
            "insert::sig"
        ]
    );
}

#[test]
fn undo_round_trip_includes_reinserted_word_boundary() {
    let config = Config::parse(
        "[settings]\nundo_chord = \"Ctrl+Z\"\n[[expansion]]\ntrigger = \":sig\"\nreplacement = \"Regards\"\nmatch_mode = \"word-boundary\"",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let expansion = engine
        .process(InputEvent::Text(":sig ".into()))
        .pop()
        .unwrap();
    let mut injector = RecordingInjector { calls: Vec::new() };
    assert!(ExpansionEngine::apply(&mut injector, &expansion).is_output_acknowledged());

    let undo = engine
        .try_undo(&KeyChord::parse("Ctrl+Z").unwrap())
        .expect("a boundary expansion should be undoable");
    assert_eq!(undo.matched_text, "Regards ");
    assert_eq!(undo.insert, ":sig ");
    assert!(ExpansionEngine::apply(&mut injector, &undo).is_output_acknowledged());

    assert_eq!(
        injector.calls,
        [
            "erase::sig ",
            "insert:Regards ",
            "erase:Regards ",
            "insert::sig ",
        ]
    );
}

#[cfg(unix)]
#[test]
fn async_command_undo_round_trip_includes_reinserted_word_boundary() {
    let config = Config::parse(
        r#"[settings]
undo_chord = "Ctrl+Z"

[[expansion]]
trigger = ":sig"
replacement = ""
match_mode = "word-boundary"
[expansion.command]
program = "/bin/sh"
args = ["-c", "printf Regards"]
timeout_ms = 500
"#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert!(engine.enable_async_commands());
    let pending = engine
        .process_deferred(InputEvent::Text(":sig ".into()))
        .pop()
        .unwrap();
    let expansion = dispatch_and_wait(&mut engine, pending);
    let mut injector = RecordingInjector { calls: Vec::new() };
    assert!(ExpansionEngine::apply(&mut injector, &expansion).is_output_acknowledged());

    let undo = engine
        .try_undo(&KeyChord::parse("Ctrl+Z").unwrap())
        .expect("an async boundary expansion should be undoable");
    assert_eq!(undo.matched_text, "Regards ");
    assert_eq!(undo.insert, ":sig ");
    assert!(ExpansionEngine::apply(&mut injector, &undo).is_output_acknowledged());
}

#[test]
fn undo_is_a_one_shot_and_does_nothing_without_a_pending_expansion() {
    let config = Config::parse(
        "[settings]\nundo_chord = \"Ctrl+Z\"\n[[expansion]]\ntrigger = \":sig\"\nreplacement = \"regards\"",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.process(InputEvent::Text(":sig".into()));
    let chord = KeyChord::parse("Ctrl+Z").unwrap();
    assert!(engine.try_undo(&chord).is_some());
    // A second press right after has nothing left to undo.
    assert!(engine.try_undo(&chord).is_none());
}

#[test]
fn undo_is_invalidated_by_any_typing_in_between() {
    let config = Config::parse(
        "[settings]\nundo_chord = \"Ctrl+Z\"\n[[expansion]]\ntrigger = \":sig\"\nreplacement = \"regards\"",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.process(InputEvent::Text(":sig".into()));
    engine.process(InputEvent::Text("x".into()));
    assert!(engine
        .try_undo(&KeyChord::parse("Ctrl+Z").unwrap())
        .is_none());
}

#[test]
fn undo_is_disabled_when_not_configured() {
    let config =
        Config::parse("[[expansion]]\ntrigger = \":sig\"\nreplacement = \"regards\"").unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.process(InputEvent::Text(":sig".into()));
    assert!(engine
        .try_undo(&KeyChord::parse("Ctrl+Z").unwrap())
        .is_none());
}

#[test]
fn undo_does_not_apply_to_a_cursor_marker_expansion() {
    let config = Config::parse(
        "[settings]\nundo_chord = \"Ctrl+Z\"\n[[expansion]]\ntrigger = \":paren\"\nreplacement = \"(){{cursor}}\"",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.process(InputEvent::Text(":paren".into()));
    assert!(engine
        .try_undo(&KeyChord::parse("Ctrl+Z").unwrap())
        .is_none());
}

#[test]
fn undo_restores_the_case_variant_actually_typed() {
    let config = Config::parse(
        "[settings]\nundo_chord = \"Ctrl+Z\"\n[[expansion]]\ntrigger = \":sig\"\nreplacement = \"regards\"\npropagate_case = true",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.process(InputEvent::Text(":SIG".into()));
    let undo = engine
        .try_undo(&KeyChord::parse("Ctrl+Z").unwrap())
        .unwrap();
    assert_eq!(undo.insert, ":SIG");
}

#[test]
fn app_filter_matches_on_app_id_when_available() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":email\"\nreplacement = \"contact@example.com\"\napp_filter = [\"app_id_exact:org.mozilla.thunderbird\"]",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_current_window(Some(WindowContext {
        app_id: Some("org.mozilla.Thunderbird".into()),
        title: Some("Some Mail".into()),
        instance_id: None,
    }));
    let results = engine.process(InputEvent::Text(":email".into()));
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].insert, "contact@example.com");
}

#[test]
fn app_id_exact_does_not_match_a_similar_app_id() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = ':email'\nreplacement = 'contact@example.com'\napp_filter = ['app_id_exact:org.mozilla.thunderbird']",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_current_window(Some(WindowContext {
        app_id: Some("org.mozilla.thunderbird-helper".into()),
        title: Some("Thunderbird Mail".into()),
        instance_id: None,
    }));
    assert!(engine.process(InputEvent::Text(":email".into())).is_empty());
}

#[test]
fn app_id_glob_is_explicit_and_title_contains_is_explicit() {
    let glob = Config::parse(
        "[[expansion]]\ntrigger = ':glob'\nreplacement = 'glob'\napp_filter = ['app_id_glob:*thunderbird*']",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(glob).unwrap();
    engine.set_current_window(Some(WindowContext {
        app_id: Some("org.mozilla.thunderbird-helper".into()),
        title: None,
        instance_id: None,
    }));
    assert_eq!(engine.process(InputEvent::Text(":glob".into())).len(), 1);
}

#[test]
fn app_filter_uses_title_only_when_app_id_unavailable() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":email\"\nreplacement = \"contact@example.com\"\napp_filter = [\"title_contains:thunderbird\"]",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_current_window(Some(WindowContext {
        app_id: None,
        title: Some("Thunderbird Mail Client".into()),
        instance_id: None,
    }));
    let results = engine.process(InputEvent::Text(":email".into()));
    assert_eq!(
        results.len(),
        1,
        "should match title as fallback when app_id is unavailable"
    );
}

#[test]
fn app_filter_rejects_title_match_when_app_id_is_available_but_different() {
    // Security test: window title should NOT override app_id mismatch.
    // Example: Konsole titled "Thunderbird troubleshooting" should NOT match
    // app_filter=["thunderbird"] meant for the actual Thunderbird application.
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":email\"\nreplacement = \"contact@example.com\"\napp_filter = [\"app_id_exact:org.mozilla.thunderbird\"]",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_current_window(Some(WindowContext {
        app_id: Some("org.kde.konsole".into()),
        title: Some("Thunderbird troubleshooting".into()),
        instance_id: None,
    }));
    let results = engine.process(InputEvent::Text(":email".into()));
    assert_eq!(
        results.len(),
        0,
        "title should NOT override app_id mismatch"
    );
}

#[test]
fn app_filter_with_no_window_fails_closed() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":email\"\nreplacement = \"contact@example.com\"\napp_filter = [\"app_id_exact:org.mozilla.thunderbird\"]",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_current_window(None);
    let results = engine.process(InputEvent::Text(":email".into()));
    assert_eq!(
        results.len(),
        0,
        "expansion without window context should not match"
    );
}

#[test]
fn app_filter_empty_matches_everywhere() {
    let config =
        Config::parse("[[expansion]]\ntrigger = \":email\"\nreplacement = \"contact@example.com\"")
            .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_current_window(Some(WindowContext {
        app_id: Some("org.example.AnyApp".into()),
        title: Some("Some Window".into()),
        instance_id: None,
    }));
    let results = engine.process(InputEvent::Text(":email".into()));
    assert_eq!(
        results.len(),
        1,
        "expansion with empty app_filter should match anywhere"
    );
}

#[test]
fn disable_title_matching_policy_fails_closed_without_app_id() {
    // Regression test: disable_title_matching must NOT disable app filtering.
    // It should only disable the title-based fallback.
    // When app_id is unavailable and disable_title_matching=true, must fail closed.
    let mut config = Config::parse(
        "[[expansion]]\ntrigger = \":email\"\nreplacement = \"contact@example.com\"\napp_filter = [\"app_id_exact:org.mozilla.thunderbird\"]",
    )
    .unwrap();
    config.organization.disable_title_matching = true;

    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_current_window(Some(WindowContext {
        app_id: None, // Only title available
        title: Some("Thunderbird Mail Client".into()),
        instance_id: None,
    }));
    let results = engine.process(InputEvent::Text(":email".into()));
    assert_eq!(
        results.len(),
        0,
        "disable_title_matching=true should prevent title fallback, fail closed"
    );
}

#[test]
fn disable_title_matching_allows_app_id_match() {
    // When app_id IS available and matches, disable_title_matching should NOT block it.
    let mut config = Config::parse(
        "[[expansion]]\ntrigger = \":email\"\nreplacement = \"contact@example.com\"\napp_filter = [\"app_id_exact:org.thunderbird.thunderbird\"]",
    )
    .unwrap();
    config.organization.disable_title_matching = true;

    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_current_window(Some(WindowContext {
        app_id: Some("org.thunderbird.Thunderbird".into()),
        title: Some("Some Email".into()),
        instance_id: None,
    }));
    let results = engine.process(InputEvent::Text(":email".into()));
    assert_eq!(
        results.len(),
        1,
        "disable_title_matching should not affect app_id matching"
    );
}

#[test]
fn runtime_title_matching_policy_is_applied() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":email\"\nreplacement = \"contact@example.com\"\napp_filter = [\"title_contains:thunderbird\"]",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_title_matching_disabled(true);
    engine.set_current_window(Some(WindowContext {
        app_id: None,
        title: Some("Thunderbird Mail Client".into()),
        instance_id: None,
    }));

    assert!(engine.process(InputEvent::Text(":email".into())).is_empty());
}

#[test]
fn word_boundary_triggers_reinsert_terminating_character() {
    // Evdev capture is non-exclusive: the space that ends a word-boundary
    // trigger has already reached the app. The engine must report that
    // the terminating character should be re-inserted after the replacement.
    // The backend will erase trigger + terminator, insert replacement, then
    // re-insert the terminator.
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"signature\"\nmatch_mode = \"word-boundary\"",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let result = engine
        .process(InputEvent::Text(":sig ".into()))
        .pop()
        .unwrap();
    assert_eq!(result.trigger.as_ref(), ":sig");
    assert_eq!(result.insert, "signature");
    assert_eq!(result.reinsert_after, Some(' '));
}

#[test]
fn terminator_reinsertion_can_be_disabled_explicitly() {
    let config = Config::parse(
        r#"[[expansion]]
trigger = ":sig"
replacement = "signature"
match_mode = "word-boundary""#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_reinsert_terminators(false);

    let result = engine
        .process(InputEvent::Text(":sig.".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "signature");
    assert_eq!(result.reinsert_after, None);
}

#[test]
fn delayed_triggers_preserve_the_character_that_completed_them() {
    // The character that breaks a longer continuation has already reached
    // the application. Preserve it in the replacement while also allowing
    // it to participate in matching a following trigger.
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":a\"\nreplacement = \"alpha\"\n[[expansion]]\ntrigger = \":ab\"\nreplacement = \"alphabet\"\n[[expansion]]\ntrigger = \":b\"\nreplacement = \"beta\"",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    // Typing `:a:b` should produce matches for `:a` (broken by `:`) and `:b`.
    let results = engine.process(InputEvent::Text(":a:b".into()));
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].trigger.as_ref(), ":a");
    assert_eq!(results[0].reinsert_after, Some(':'));
    assert_eq!(results[1].trigger.as_ref(), ":b");
    assert_eq!(results[1].reinsert_after, None);
}

#[test]
fn disable_commands_policy_blocks_command_execution() {
    // Regression test: disable_commands policy must prevent command execution
    // in the engine, BEFORE the subprocess runs. Verify by checking that a
    // side effect (file creation) never occurs—not just absence of result.
    use std::fs;
    use std::path::PathBuf;

    let test_file = PathBuf::from(format!(
        "/tmp/wayexpand-policy-test-{}.txt",
        std::process::id()
    ));

    // Clean up if it exists from a prior run
    let _ = fs::remove_file(&test_file);

    let cmd = format!(
        "[[expansion]]\ntrigger = \":cmd\"\nreplacement = \"dummy\"\ncommand = {{ program = \"touch\", args = [\"{}\"] }}\n",
        test_file.display()
    );

    let mut config = Config::parse(&cmd).unwrap();
    config.organization.disable_commands = true;

    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.enable_async_commands();

    // Typing the trigger should not produce results when commands are disabled
    let results = engine.process(InputEvent::Text(":cmd".into()));
    assert!(
        results.is_empty(),
        "command-backed expansion should not return result when disable_commands=true"
    );

    // Prove the actual security property: the subprocess was never spawned
    // If the subprocess had run, the file would exist
    assert!(
        !test_file.exists(),
        "command was executed despite disable_commands=true; {} exists when it should not",
        test_file.display()
    );

    // Clean up
    let _ = fs::remove_file(&test_file);
}

#[test]
fn broker_only_runtime_policy_blocks_direct_expansion_after_validation_bypass() {
    use std::{fs, path::PathBuf};

    let marker = PathBuf::from(format!(
        "/tmp/wayexpand-broker-only-expansion-{}",
        std::process::id()
    ));
    let _ = fs::remove_file(&marker);
    let config = Config::parse(&format!(
        r#"
        [[expansion]]
        trigger = ":cmd"
        replacement = "unused"
        command = {{ program = "/usr/bin/touch", args = ["{}"], environment = "inherit" }}
        "#,
        marker.display()
    ))
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    // Simulate a caller that activated a configuration without passing the
    // current administrator-policy validator. Runtime policy must still win.
    engine.runtime_policy.safe_mode = true;
    engine.runtime_policy.require_broker_actions = true;
    engine.enable_async_commands();

    assert!(engine.process(InputEvent::Text(":cmd".into())).is_empty());
    thread::sleep(Duration::from_millis(30));
    assert!(
        !marker.exists(),
        "direct command ran despite broker-only policy"
    );
}

#[test]
fn broker_only_runtime_policy_blocks_direct_hotkeys_but_allows_broker_actions() {
    use crate::HotkeyError;

    let config = Config::parse(
        r#"
        [[hotkey]]
        chord = "Ctrl+Alt+T"
        command = { program = "/usr/bin/true" }
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.runtime_policy.safe_mode = true;
    engine.runtime_policy.require_broker_actions = true;

    let chord = KeyChord::parse("Ctrl+Alt+T").unwrap();
    let direct = engine.process_key(&chord).pop().unwrap();
    assert!(matches!(
        engine.queue_hotkey(&direct),
        Err(HotkeyError::PolicyBlocked)
    ));
    assert!(matches!(
        engine.execute_hotkey(&direct),
        Err(HotkeyError::PolicyBlocked)
    ));

    let mut approved = direct;
    approved.command.action = Some("approved-status".into());
    approved.command.program.clear();
    // The runtime policy permits named actions; normal broker authorization
    // and broker availability checks still apply in production.
    assert!(matches!(
        engine.queue_hotkey(&approved),
        Err(HotkeyError::WorkerUnavailable)
    ));
}

#[test]
fn commands_execute_when_not_disabled() {
    // Positive control: verify that commands DO run when policy allows them.
    // This ensures the test infrastructure works and command execution isn't broken.
    use std::fs;
    use std::path::PathBuf;
    use std::thread;
    use std::time::Duration;

    let test_file = PathBuf::from(format!(
        "/tmp/wayexpand-cmd-enabled-{}.txt",
        std::process::id()
    ));

    // Clean up if it exists from a prior run
    let _ = fs::remove_file(&test_file);

    let cmd = format!(
        "[[expansion]]\ntrigger = \":cmd\"\nreplacement = \"dummy\"\ncommand = {{ program = \"touch\", args = [\"{}\"] }}\n",
        test_file.display()
    );

    let config = Config::parse(&cmd).unwrap();
    // disable_commands is false by default, so commands will execute

    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.enable_async_commands();

    // Type the trigger to queue the command job
    let _ = engine.process(InputEvent::Text(":cmd".into()));

    // Commands are async; drain the completed results with a small timeout
    thread::sleep(Duration::from_millis(100));
    let _ = engine.drain_completed_commands();

    // File should exist, proving the command ran
    assert!(
        test_file.exists(),
        "command did not execute when commands are enabled; {} does not exist",
        test_file.display()
    );

    // Clean up
    let _ = fs::remove_file(&test_file);
}

#[test]
fn disable_commands_policy_blocks_sync_fallback() {
    // Regression test: when async infrastructure is unavailable and commands
    // fall back to synchronous execution, the disable_commands policy must still
    // be enforced. This prevents the policy from being silently bypassed when
    // async workers fail to start.
    use std::fs;
    use std::path::PathBuf;

    let test_file = PathBuf::from(format!(
        "/tmp/wayexpand-async-fallback-{}.txt",
        std::process::id()
    ));

    // Clean up if it exists from a prior run
    let _ = fs::remove_file(&test_file);

    let cmd = format!(
        "[[expansion]]\ntrigger = \":cmd\"\nreplacement = \"dummy\"\ncommand = {{ program = \"touch\", args = [\"{}\"] }}\n",
        test_file.display()
    );

    let mut config = Config::parse(&cmd).unwrap();
    config.organization.disable_commands = true;

    let mut engine = ExpansionEngine::new(config).unwrap();

    // Deliberately do NOT call enable_async_commands(). This simulates async
    // infrastructure failure (e.g., thread creation failure on startup).
    // The disable_commands policy should still block execution via sync fallback.

    // Typing the trigger should not produce results when commands are disabled
    let results = engine.process(InputEvent::Text(":cmd".into()));
    assert!(
        results.is_empty(),
        "disable_commands policy should block sync fallback when async infrastructure is unavailable"
    );

    // Prove the security property: the subprocess was never spawned.
    // This test would fail without the policy enforcement in the sync path.
    assert!(
        !test_file.exists(),
        "command was executed via sync fallback despite disable_commands policy; {} exists when it should not",
        test_file.display()
    );

    // Clean up
    let _ = fs::remove_file(&test_file);
}

#[test]
fn static_expansions_work_with_disable_commands_policy() {
    // Regression test: disable_commands should ONLY block command-backed expansions,
    // not static snippets. This tests the IBus safe_mode bug where pre_flight_check()
    // was blocking ALL snippets when both safe_mode and disable_commands were true.
    let config = Config::parse(
        r#"[[expansion]]
trigger = ":sig"
replacement = "signature""#,
    )
    .unwrap();

    let mut config = config;
    config.organization.disable_commands = true;

    let mut engine = ExpansionEngine::new(config).unwrap();

    // Static expansion (no command) should work even with disable_commands policy
    let results = engine.process(InputEvent::Text(":sig".into()));
    assert!(
        !results.is_empty(),
        "static expansions must work even when disable_commands policy is set"
    );
    assert_eq!(
        results[0].insert, "signature",
        "static expansion should produce correct output"
    );
    assert!(
        !results[0].command_backed,
        "static expansion should have command_backed=false"
    );
}

#[test]
fn process_descendants_cleaned_up_on_successful_exit() {
    // Regression test: spawned descendants should not survive after the
    // command-backed expansion completes, even when the direct child exits
    // successfully. The descendant waits before writing its marker so the
    // test observes continued execution, rather than shell redirection
    // creating the file before the descendant is killed.
    use std::path::PathBuf;
    use std::thread;
    use std::time::Duration;

    // Create a temporary helper script that spawns a descendant and exits
    let script_path = PathBuf::from(format!(
        "/tmp/wayexpand-descendant-test-{}.sh",
        std::process::id()
    ));
    let output_file = PathBuf::from(format!(
        "/tmp/wayexpand-descendant-marker-{}.txt",
        std::process::id()
    ));

    // Script that spawns a descendant and exits successfully. A surviving
    // descendant writes the marker after the command has completed.
    let script_content = format!(
        "#!/bin/bash\n\
        (sleep 1; printf survived > {}) &\n\
        exit 0\n",
        output_file.display()
    );

    let _ = std::fs::remove_file(&script_path);
    let _ = std::fs::remove_file(&output_file);

    write_test_executable(&script_path, &script_content, 0o755);

    let cmd = format!(
        "[[expansion]]\ntrigger = \":spawn\"\nreplacement = \"x\"\ncommand = {{ program = \"{}\", timeout_ms = 5000 }}\n",
        script_path.display()
    );

    let config = Config::parse(&cmd).unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.enable_async_commands();

    // Execute the command that spawns a descendant
    let _ = engine.process(InputEvent::Text(":spawn".into()));

    // Wait for async command to complete
    thread::sleep(Duration::from_millis(500));
    let _ = engine.drain_completed_commands();

    // Give any surviving descendant enough time to write the marker.
    thread::sleep(Duration::from_millis(1500));

    // This ordinary descendant should have been killed with the process group.
    let survived = output_file.exists();

    // Clean up before asserting so a failure cannot leave test processes or
    // temporary files behind.
    let _ = std::fs::remove_file(&script_path);
    let _ = std::fs::remove_file(&output_file);

    assert!(
        !survived,
        "descendant process survived after command-backed expansion completed"
    );
}

#[cfg(unix)]
#[test]
fn hotkey_descendants_are_cleaned_up_on_successful_exit() {
    use std::path::PathBuf;
    use std::thread;
    use std::time::Duration;

    let script_path = PathBuf::from(format!(
        "/tmp/wayexpand-hotkey-descendant-test-{}.sh",
        std::process::id()
    ));
    let output_file = PathBuf::from(format!(
        "/tmp/wayexpand-hotkey-descendant-marker-{}.txt",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&script_path);
    let _ = std::fs::remove_file(&output_file);

    let script_content = format!(
        "#!/bin/bash\n(sleep 1; printf survived > {}) &\nexit 0\n",
        output_file.display()
    );
    write_test_executable(&script_path, &script_content, 0o755);

    let action = HotkeyResult {
        chord: KeyChord::parse("Ctrl+Alt+H").unwrap(),
        description: "descendant cleanup test".into(),
        command: CommandConfig {
            action: None,
            program: script_path.display().to_string(),
            args: Vec::new(),
            timeout_ms: 5000,
            cache_ms: 0,
            environment: CommandEnvironment::Minimal,
            pass_env: Vec::new(),
        },
    };

    let engine = ExpansionEngine::new(Config::parse("").unwrap()).unwrap();
    let result = engine.execute_hotkey(&action);
    thread::sleep(Duration::from_millis(1500));
    let survived = output_file.exists();
    let _ = std::fs::remove_file(&script_path);
    let _ = std::fs::remove_file(&output_file);

    assert!(result.is_ok());
    assert!(
        !survived,
        "hotkey descendant survived process-group cleanup"
    );
}

#[cfg(unix)]
#[test]
fn detached_stdout_holder_returns_incomplete_output_without_blocking() {
    let script_path = format!(
        "/tmp/wayexpand-detached-stdout-test-{}.sh",
        std::process::id()
    );
    let escaped_marker = format!(
        "/tmp/wayexpand-detached-stdout-marker-{}.txt",
        std::process::id()
    );
    let _ = std::fs::remove_file(&script_path);
    let _ = std::fs::remove_file(&escaped_marker);

    let script_content = format!(
        "#!/bin/sh\n(setsid sh -c 'sleep 1; printf escaped > \"{}\"' >&1 2>/dev/null </dev/null &)\nprintf 'ready\\n'\n",
        escaped_marker
    );
    write_test_executable(std::path::Path::new(&script_path), &script_content, 0o755);

    let command = CommandConfig {
        action: None,
        program: script_path.clone(),
        args: Vec::new(),
        timeout_ms: 5000,
        cache_ms: 0,
        environment: CommandEnvironment::Minimal,
        pass_env: Vec::new(),
    };

    let started = Instant::now();
    let output = run_command(&command);
    let elapsed = started.elapsed();

    // An unset variable means cgroup containment is required (fail closed).
    let cgroup_required = wayexpand_process_supervisor::containment_mode() == "cgroup";
    thread::sleep(Duration::from_millis(1200));
    let escaped_work_ran = std::path::Path::new(&escaped_marker).exists();
    let _ = std::fs::remove_file(&script_path);
    let _ = std::fs::remove_file(&escaped_marker);

    if cgroup_required {
        assert_eq!(output, Ok("ready".to_string()));
        assert!(
            !escaped_work_ran,
            "setsid descendant outlived command cleanup"
        );
    } else {
        assert_eq!(output, Err(CommandError::IncompleteOutput));
    }
    assert!(
        elapsed < Duration::from_millis(1000),
        "detached stdout holder delayed command output for {elapsed:?}"
    );
}

#[test]
fn trigger_deletion_failure_must_not_double_insert() {
    // CRITICAL: If the backend fails to delete the trigger after expansion,
    // the user would see both the trigger AND the replacement (double-insert).
    // This test documents the expected behavior: the matched_text field
    // tells the backend exactly what was typed and must be deleted.
    // If backend doesn't delete exactly that length, we have data loss.
    //
    // The engine provides complete instructions:
    // - matched_text: exactly what to delete from the buffer
    // - insert: what to put in its place
    // - reinsert_after: optional character to append (for word-boundary matches)
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":test"
        replacement = "success"
        [[expansion]]
        trigger = ":word"
        match_mode = "word-boundary"
        replacement = "word"
        "#,
    )
    .unwrap();

    let mut engine = ExpansionEngine::new(config).unwrap();

    // Test 1: Regular trigger completes without trailing key
    // When ":test" fully matches, reinsert_after is None (the space comes later)
    let result = engine.process(InputEvent::Text(":test ".into()));
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].matched_text, ":test");
    assert_eq!(result[0].trigger.as_ref(), ":test");
    assert_eq!(result[0].insert, "success");
    assert_eq!(result[0].reinsert_after, None);
    // Backend MUST:
    // 1. Delete exactly 5 characters (":test", using matched_text.len())
    // 2. Insert "success"
    // Result: "success " (NOT ":testsuccess " or "success :test")

    // Test 2: Word boundary trigger - space is the terminating char
    // Type ":word" then space - the space breaks the word and triggers the match
    let result = engine.process(InputEvent::Text(":word ".into()));
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].matched_text, ":word");
    assert_eq!(result[0].insert, "word");
    // With word-boundary, reinsert_after contains the terminating character
    assert_eq!(result[0].reinsert_after, Some(' '));
    // Backend MUST delete exactly ":word" (5 chars), then insert "word" then reinsert ' '
    // Result: "word " (NOT ":word word" if deletion fails)
}

#[test]
fn rapid_successive_triggers_dont_corrupt_state() {
    // CRITICAL: Type multiple triggers in quick succession.
    // Each expansion must correctly:
    // 1. Clear the buffer after match (prevent re-match)
    // 2. Not interfere with subsequent triggers
    // 3. Provide independent deletion/insertion instructions
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":a"
        replacement = "A"
        [[expansion]]
        trigger = ":b"
        replacement = "B"
        [[expansion]]
        trigger = ":c"
        replacement = "C"
        "#,
    )
    .unwrap();

    let mut engine = ExpansionEngine::new(config).unwrap();

    // Type: ":a :b :c"
    let r1 = engine.process(InputEvent::Text(":a ".into()));
    assert_eq!(r1.len(), 1);
    assert_eq!(r1[0].trigger.as_ref(), ":a");

    let r2 = engine.process(InputEvent::Text(":b ".into()));
    assert_eq!(r2.len(), 1);
    assert_eq!(r2[0].trigger.as_ref(), ":b");

    let r3 = engine.process(InputEvent::Text(":c".into()));
    assert_eq!(r3.len(), 1);
    assert_eq!(r3[0].trigger.as_ref(), ":c");

    // Each expansion should be independent - no cross-contamination
    assert_eq!(r1[0].matched_text, ":a");
    assert_eq!(r2[0].matched_text, ":b");
    assert_eq!(r3[0].matched_text, ":c");
}

#[test]
fn sensitive_focus_prevents_expansion_in_password_fields() {
    // CRITICAL: If a backend reports FocusChanged{sensitive: true},
    // NO expansion should occur until FocusChanged{sensitive: false}.
    // This is the password field protection.
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":email"
        replacement = "user@example.com"
        "#,
    )
    .unwrap();

    let mut engine = ExpansionEngine::new(config).unwrap();

    // Type normally - expansion should work
    let result = engine.process(InputEvent::Text(":email ".into()));
    assert_eq!(result.len(), 1, "expansion should work in normal fields");

    // Switch to sensitive field
    let _ = engine.process(InputEvent::FocusChanged { sensitive: true });

    // Type trigger in sensitive field - should NOT expand
    let result = engine.process(InputEvent::Text(":email ".into()));
    assert_eq!(
        result.len(),
        0,
        "expansion must be blocked in sensitive fields"
    );

    // Switch back to normal
    let _ = engine.process(InputEvent::FocusChanged { sensitive: false });

    // Now expansion should work again
    let result = engine.process(InputEvent::Text(":email ".into()));
    assert_eq!(
        result.len(),
        1,
        "expansion should resume after leaving sensitive field"
    );
}

#[test]
fn buffer_truncation_fails_closed_for_unknown_preceding_context() {
    // CRITICAL: When the rolling buffer is full and wraps, old characters
    // are evicted. If a trigger depends on context that was evicted, it
    // must NOT match (fail closed). This prevents partial-context matches.
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = "complete"
        match_mode = "word-boundary"
        replacement = "done"
        "#,
    )
    .unwrap();

    let mut engine = ExpansionEngine::new(config).unwrap();
    let max_buffer = engine.max_buffer_chars;

    // Fill buffer beyond capacity with non-trigger text
    let filler = "x".repeat(max_buffer + 10);
    let _ = engine.process(InputEvent::Text(filler));

    assert!(engine.buffer_truncated);

    // Now type a trigger that requires a word boundary. The retained
    // preceding filler is not a boundary, and any evicted context must not
    // be treated as proof that a boundary existed.

    let result = engine.process(InputEvent::Text("complete ".into()));
    assert_eq!(
        result.len(),
        0,
        "truncated context must fail closed rather than expand"
    );
}

#[test]
fn app_filter_prevents_cross_window_expansion() {
    // CRITICAL: app_filter is a security boundary. If we have an app-filtered
    // expansion and switch windows, that expansion must NOT match in the new
    // window. This prevents leaking sensitive snippets into wrong applications.
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":pass"
        replacement = "secret123"
        app_filter = ["app_id_exact:slack"]
        "#,
    )
    .unwrap();

    let mut engine = ExpansionEngine::new(config).unwrap();

    // Set window to Slack - expansion should work
    let slack_ctx = WindowContext {
        app_id: Some("slack".to_string()),
        title: None,
        instance_id: None,
    };
    engine.process(InputEvent::WindowChanged(Some(slack_ctx.clone())));

    let result = engine.process(InputEvent::Text(":pass ".into()));
    assert_eq!(result.len(), 1, "expansion should work in Slack");
    assert_eq!(result[0].insert, "secret123");

    // Switch to a different window (e.g., Firefox)
    let firefox_ctx = WindowContext {
        app_id: Some("firefox".to_string()),
        title: None,
        instance_id: None,
    };
    engine.process(InputEvent::WindowChanged(Some(firefox_ctx)));

    // Type the same trigger in Firefox - must NOT expand
    let result = engine.process(InputEvent::Text(":pass ".into()));
    assert_eq!(
        result.len(),
        0,
        "app_filter must prevent expansion in non-matching apps"
    );

    // Switch back to Slack - should work again
    engine.process(InputEvent::WindowChanged(Some(slack_ctx)));
    let result = engine.process(InputEvent::Text(":pass ".into()));
    assert_eq!(result.len(), 1, "expansion should resume in matching app");
}

#[test]
fn undo_is_disabled_when_intervening_input_occurs() {
    // CRITICAL: Undo is only safe if pressed immediately after expansion.
    // If ANY other event occurs, last_expansion is cleared to prevent
    // accidentally undoing the wrong expansion or undoing when deletion failed.
    //
    // The engine tracks last_expansion and requires immediate follow-up
    // (no other events between expansion and undo) to prevent data loss.
    // This test verifies the safety invariant.
    let config = Config::parse(
        r#"
        [settings]
        undo_chord = "Ctrl+Z"

        [[expansion]]
        trigger = ":date"
        replacement = "2024-01-15"
        match_mode = "word-boundary"
        "#,
    )
    .unwrap();

    let mut engine = ExpansionEngine::new(config).unwrap();

    // Expand
    let result = engine.process(InputEvent::Text(":date ".into()));
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].insert, "2024-01-15");
    assert!(
        engine.last_expansion.is_some(),
        "expansion should be tracked for potential undo"
    );

    // If ANY other event happens (Text, Key, Backspace, etc),
    // last_expansion is cleared to prevent unsafe undo
    let _ = engine.process(InputEvent::Text("x".into()));
    assert!(
        engine.last_expansion.is_none(),
        "last_expansion cleared by intervening input - prevents unsafe undo"
    );

    // Verify that subsequent Text events also clear it
    let _ = engine.process(InputEvent::Text(":date ".into()));
    let _ = engine.process(InputEvent::Text("y".into()));
    // After typing 'y', last_expansion should be cleared
    assert!(
        engine.last_expansion.is_none(),
        "any intervening event clears undo state"
    );
}

#[test]
fn expansion_does_not_retain_undo_text_when_undo_is_disabled() {
    let mut engine = engine();
    let result = engine.process(InputEvent::Text(":hello".into()));
    assert_eq!(result.len(), 1);
    assert!(engine.validated.undo_chord.is_none());
    assert!(engine.last_expansion.is_none());
}

#[test]
#[cfg(unix)]
fn cancelling_a_running_command_returns_without_waiting_for_timeout() {
    let command = CommandConfig {
        action: None,
        program: "/bin/sh".to_string(),
        args: vec![
            "-c".to_string(),
            "printf 'synthetic-cancel-secret'; sleep 60".to_string(),
        ],
        timeout_ms: 60_000,
        cache_ms: 0,
        environment: CommandEnvironment::Minimal,
        pass_env: vec![],
    };
    let shutdown = Arc::new(AtomicBool::new(false));
    let worker_shutdown = Arc::clone(&shutdown);
    let started = Instant::now();
    let worker = thread::spawn(move || run_command_with_shutdown(&command, Some(&worker_shutdown)));

    thread::sleep(Duration::from_millis(100));
    shutdown.store(true, Ordering::Release);
    let result = worker.join().unwrap();

    assert_eq!(result, Err(CommandError::StaleInput));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cancellation waited for the command timeout"
    );
}

#[test]
#[cfg(unix)]
fn continuously_readable_stdout_still_observes_the_command_deadline() {
    let command = CommandConfig {
        action: None,
        program: "/bin/sh".to_string(),
        args: vec![
            "-c".to_string(),
            "printf 'synthetic-timeout-secret'; while :; do printf x; sleep 0.01; done".to_string(),
        ],
        timeout_ms: 50,
        cache_ms: 0,
        environment: CommandEnvironment::Minimal,
        pass_env: vec![],
    };
    let started = Instant::now();
    let result = run_command(&command);

    assert_eq!(result, Err(CommandError::Timeout));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "continuously readable stdout bypassed the command deadline"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn waiting_on_a_command_that_closed_its_output_does_not_spin() {
    fn thread_cpu_time() -> Duration {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
        assert_eq!(
            unsafe { libc::getrusage(libc::RUSAGE_THREAD, usage.as_mut_ptr()) },
            0
        );
        let usage = unsafe { usage.assume_init() };
        let micros = |time: libc::timeval| {
            Duration::from_secs(time.tv_sec as u64) + Duration::from_micros(time.tv_usec as u64)
        };
        micros(usage.ru_utime) + micros(usage.ru_stime)
    }
    // Both pipes hang up while the command keeps running. A hung-up pipe is
    // always readable, so polling it again would busy-wait for the whole run.
    let command = CommandConfig {
        action: None,
        program: "/bin/sh".to_string(),
        args: vec![
            "-c".to_string(),
            "exec >&- 2>&-; /bin/sleep 0.5".to_string(),
        ],
        timeout_ms: 5_000,
        cache_ms: 0,
        environment: CommandEnvironment::Minimal,
        pass_env: vec![],
    };
    let before = thread_cpu_time();
    let result = run_command(&command);
    let spent = thread_cpu_time() - before;

    assert_eq!(result, Ok(String::new()));
    assert!(
        spent < Duration::from_millis(150),
        "waiting for the command used {spent:?} of CPU"
    );
}

#[test]
#[cfg(unix)]
fn command_rejects_output_when_descendant_keeps_stdout_open() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock is after the Unix epoch")
        .as_nanos();
    let pid_file = format!(
        "/tmp/wayexpand-incomplete-output-{}-{nonce}.pid",
        std::process::id(),
    );
    let _ = std::fs::remove_file(&pid_file);
    let command = CommandConfig {
        action: None,
        program: "/bin/sh".to_string(),
        args: vec![
            "-c".to_string(),
            format!(
                "/usr/bin/setsid /bin/sh -c '/bin/sleep 10 & echo $! > {pid_file}; wait' & while [ ! -s {pid_file} ]; do /bin/sleep 0.01; done; printf complete"
            ),
        ],
        timeout_ms: 5_000,
        cache_ms: 0,
        environment: CommandEnvironment::Minimal,
        pass_env: vec![],
    };

    let result = run_command(&command);
    // An unset variable means cgroup containment is required (fail closed).
    let cgroup_required = wayexpand_process_supervisor::containment_mode() == "cgroup";
    let descendant_pid = std::fs::read_to_string(&pid_file).and_then(|text| {
        text.trim()
            .parse::<libc::pid_t>()
            .map_err(std::io::Error::other)
    });
    if cgroup_required {
        let pid = descendant_pid.expect("test command should report its detached child");
        let exited = |pid: libc::pid_t| {
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                return true;
            };
            stat.rsplit_once(')')
                .and_then(|(_, fields)| fields.split_whitespace().next())
                .is_some_and(|state| state == "Z")
        };
        let deadline = Instant::now() + Duration::from_secs(1);
        while !exited(pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            exited(pid),
            "setsid descendant {pid} survived command cleanup"
        );
    } else if let Ok(pid) = descendant_pid {
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
    let _ = std::fs::remove_file(pid_file);
    if cgroup_required {
        assert_eq!(result, Ok("complete".to_string()));
    } else {
        assert_eq!(result, Err(CommandError::IncompleteOutput));
    }
}

#[test]
#[cfg(unix)]
fn child_process_is_cleaned_up_when_output_exceeds_limit() {
    // CRITICAL: Ensure that when a child process writes oversized output,
    // the process is actually killed and reaped, not left running.
    // This prevents resource leaks where a misbehaving command continues
    // consuming CPU/memory even though WayExpand reported the error.
    use std::fs;

    let temp_dir = crate::short_temp_dir().join("wayexpand-tests");
    let _ = fs::create_dir_all(&temp_dir);
    let pid_file = temp_dir.join(format!("child-cleanup-test-{}.pid", std::process::id()));

    let shell_command = format!(
        r#"{{ echo "pid: $$" > '{}'; printf 'synthetic-oversize-secret'; head -c 1048577 /dev/zero | tr '\0' x; sleep 60; }}"#,
        pid_file.display()
    );

    let command = CommandConfig {
        action: None,
        program: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), shell_command],
        timeout_ms: 5000,
        cache_ms: 0,
        environment: CommandEnvironment::Minimal,
        pass_env: vec![],
    };

    let result = run_command(&command);

    assert!(
        matches!(result, Err(CommandError::OutputTooLarge)),
        "oversized output should return OutputTooLarge, got: {:?}",
        result
    );

    thread::sleep(Duration::from_millis(500));

    if pid_file.exists() {
        if let Ok(contents) = fs::read_to_string(&pid_file) {
            if let Some(pid_str) = contents
                .strip_prefix("pid: ")
                .and_then(|s| s.trim().parse::<i32>().ok())
            {
                let is_alive = unsafe { libc::kill(pid_str, 0) };
                assert_eq!(
                    is_alive, -1,
                    "child process {} must be killed after OutputTooLarge, but is still alive",
                    pid_str
                );
                let errno = unsafe { *libc::__errno_location() };
                assert_eq!(
                    errno,
                    libc::ESRCH,
                    "child process should be reaped with ESRCH"
                );
            }
        }
        let _ = fs::remove_file(pid_file);
    }
}

#[test]
fn output_size_policy_must_be_checked_post_execution() {
    // Command output is checked after execution as well as the empty
    // template placeholder used during preflight.
    let marker = crate::short_temp_dir().join(format!(
        "wayexpand-command-completed-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&marker);
    let command = format!(
        "printf completed > '{}'; yes x | head -c 100000",
        marker.display()
    );
    let config_text = format!(
        r#"
        [[expansion]]
        trigger = ":big"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "{command}"]
        timeout_ms = 500

        [organization]
        max_replacement_size = 1000
        "#
    );
    let config = Config::parse(&config_text).unwrap();

    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.enable_async_commands();

    // The empty template passes preflight, but the completed command output
    // must still be rejected by postflight validation.
    let results = engine.process(InputEvent::Text(":big".into()));
    assert!(results.is_empty(), "async command should be pending");

    // The command is allowed to complete, but its output must be rejected
    // after execution because the organization limit applies to output,
    // not just the empty template placeholder.
    for _ in 0..50 {
        if marker.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(marker.exists(), "the oversized command should complete");
    assert!(engine.drain_completed_commands().is_empty());

    let completed = engine.process(InputEvent::EndOfInput);
    assert!(
        completed.is_empty(),
        "oversized output must never be injected"
    );
    let _ = std::fs::remove_file(marker);
}

#[test]
fn sync_and_deferred_paths_have_matching_snippet_semantics() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":sig"
        replacement = "Regards, {{cursor}} team"
        propagate_case = true

        [[expansion]]
        trigger = ":cmd"
        replacement = ""
        propagate_case = true
        [expansion.command]
        program = "printf"
        args = ["generated"]
        cache_ms = 1000
        timeout_ms = 500
        "#,
    )
    .unwrap();

    let mut synchronous = ExpansionEngine::new(config.clone()).unwrap();
    let static_sync = synchronous
        .process(InputEvent::Text(":SIG".into()))
        .pop()
        .unwrap();
    assert_eq!(static_sync.insert, "REGARDS,  TEAM");

    let mut deferred = ExpansionEngine::new(config).unwrap();
    let static_pending = deferred
        .process_deferred(InputEvent::Text(":SIG".into()))
        .pop()
        .unwrap();
    let static_deferred = deferred
        .dispatch_pending_with_policy(static_pending, 0)
        .unwrap();
    let static_deferred = match static_deferred {
        PendingExpansionDispatch::Ready(result) => result,
        PendingExpansionDispatch::Queued => panic!("static expansion was queued"),
    };
    assert_eq!(static_sync.trigger, static_deferred.trigger);
    assert_eq!(static_sync.matched_text, static_deferred.matched_text);
    assert_eq!(static_sync.insert, static_deferred.insert);
    assert_eq!(
        static_sync.insert.clipboard_content_class(),
        static_deferred.insert.clipboard_content_class()
    );
    assert_eq!(static_sync.cursor_offset, static_deferred.cursor_offset);

    let command_sync = deferred
        .process(InputEvent::Text(":CMD".into()))
        .pop()
        .unwrap();
    assert_eq!(command_sync.insert, "GENERATED");
    let mut command_deferred_engine = ExpansionEngine::new(
        Config::parse(
            r#"
            [[expansion]]
            trigger = ":cmd"
            replacement = ""
            propagate_case = true
            [expansion.command]
            program = "printf"
            args = ["generated"]
            cache_ms = 1000
            timeout_ms = 500
            "#,
        )
        .unwrap(),
    )
    .unwrap();
    let command_pending = command_deferred_engine
        .process_deferred(InputEvent::Text(":CMD".into()))
        .pop()
        .unwrap();
    assert!(command_deferred_engine.enable_async_commands());
    let command_deferred = dispatch_and_wait(&mut command_deferred_engine, command_pending);
    assert_eq!(command_sync.trigger, command_deferred.trigger);
    assert_eq!(command_sync.matched_text, command_deferred.matched_text);
    assert_eq!(command_sync.insert, command_deferred.insert);
    assert!(command_sync.command_backed && command_deferred.command_backed);
}

#[test]
fn deferred_rollback_restores_an_absorbed_delimiter_with_the_trigger() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":sig "
        replacement = "regards"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let pending = engine
        .process_deferred(InputEvent::Text(":sig".into()))
        .pop();
    assert!(pending.is_none(), "the delimiter completes this trigger");

    // Model the evdev gate having absorbed the physical delimiter into
    // the result before policy or injection rejected it.
    let pending = engine
        .process_deferred(InputEvent::Delimiter(' '))
        .pop()
        .unwrap();
    assert_eq!(pending.matched_text, ":sig ");
    engine.restore_deferred_match(pending.reservation());

    let restored = engine
        .process_deferred(InputEvent::EndOfInput)
        .pop()
        .unwrap();
    assert_eq!(restored.matched_text, ":sig ");
}

fn ready_deferred_result(engine: &mut ExpansionEngine, text: &str) -> ExpansionResult {
    let pending = engine
        .process_deferred(InputEvent::Text(text.into()))
        .pop()
        .unwrap();
    match engine.dispatch_pending_with_policy(pending, 0).unwrap() {
        PendingExpansionDispatch::Ready(result) => result,
        PendingExpansionDispatch::Queued => panic!("plain snippets are ready immediately"),
    }
}

#[test]
fn folding_typed_delimiters_keeps_the_cursor_inside_the_replacement() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":x"
        replacement = "A{{cursor}}B"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let mut result = ready_deferred_result(&mut engine, ":x");
    assert_eq!(result.cursor_offset, Some(1));
    result.fold_typed_suffix(' ');
    result.fold_typed_suffix('.');
    assert_eq!(result.matched_text, ":x .");
    assert_eq!(result.insert, "AB .");
    // Still between A and B: three characters left of the end.
    assert_eq!(result.cursor_offset, Some(3));
    // The snippet's own text leaves out what the user typed after it.
    assert_eq!(result.replacement_text(), "AB");
}

#[test]
fn applying_a_result_with_two_folded_delimiters_releases_its_reservation() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":x"
        replacement = "done"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let mut result = ready_deferred_result(&mut engine, ":x");
    result.fold_typed_suffix(' ');
    result.fold_typed_suffix('.');
    engine.commit_applied_expansion(&result);
    assert!(!engine.has_deferred_reservations());
    engine.process_deferred(InputEvent::Text("q".into()));
    // The folded delimiters precede the caret, the replaced trigger does not.
    assert_eq!(engine.buffer.iter().collect::<String>(), " .q");
}

#[test]
fn restoring_a_result_with_folded_delimiters_restores_the_typed_text() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":x"
        replacement = "done"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let mut result = ready_deferred_result(&mut engine, ":x");
    result.fold_typed_suffix(' ');
    result.fold_typed_suffix('.');
    engine.restore_deferred_result(&result);
    assert_eq!(engine.buffer_len_for_checks(), 4);
}

#[test]
fn deferred_restoration_never_exceeds_the_configured_buffer_bound() {
    let config = Config::parse(
        r#"
        [settings]
        max_buffer_chars = 4

        [[expansion]]
        trigger = ":abc"
        replacement = "first"

        [[expansion]]
        trigger = ":def"
        replacement = "second"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let assert_bounded = |engine: &ExpansionEngine| {
        assert!(engine.buffer.len() <= engine.max_buffer_chars);
    };

    let first = engine.process_deferred(InputEvent::Text(":abc".into()));
    assert_eq!(first.len(), 1);
    assert_bounded(&engine);
    // The unreleased ":abc" is restored as context only; it is not
    // produced again when ":def" follows it.
    let second = engine.process_deferred(InputEvent::Text(":def".into()));
    assert_eq!(second.len(), 1);
    assert_bounded(&engine);

    engine.restore_deferred_match(first[0].reservation());
    assert_bounded(&engine);
    engine.restore_deferred_match(second[0].reservation());
    assert_bounded(&engine);
    assert_eq!(engine.buffer.iter().collect::<String>(), ":def");
    assert!(engine.buffer_truncated);

    let mut bulk_engine = ExpansionEngine::new(
        Config::parse(
            r#"
            [settings]
            max_buffer_chars = 4

            [[expansion]]
            trigger = ":abc"
            replacement = "first"

            [[expansion]]
            trigger = ":def"
            replacement = "second"
            "#,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        bulk_engine
            .process_deferred(InputEvent::Text(":abc".into()))
            .len(),
        1
    );
    assert_bounded(&bulk_engine);
    assert_eq!(
        bulk_engine
            .process_deferred(InputEvent::Text(":def".into()))
            .len(),
        1
    );
    assert_bounded(&bulk_engine);
    bulk_engine.process_deferred(InputEvent::Key(KeyChord::parse("Ctrl+K").unwrap()));
    assert_bounded(&bulk_engine);
    assert_eq!(bulk_engine.buffer.iter().collect::<String>(), ":def");
    assert!(bulk_engine.buffer_truncated);
}

#[test]
fn stale_command_in_multichar_text_is_restored_in_order_and_not_retried() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":slow"
        replacement = ""
        [expansion.command]
        program = "/bin/true"
        timeout_ms = 100
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();

    let pending = engine.process_deferred(InputEvent::Text(":slowx".into()));
    assert_eq!(pending.len(), 1);
    assert_eq!(engine.buffer.iter().collect::<String>(), ":slowx");

    assert!(matches!(
        engine.dispatch_pending_with_policy(pending.into_iter().next().unwrap(), 0),
        Err(CommandError::StaleInput)
    ));
    assert_eq!(engine.buffer.iter().collect::<String>(), ":slowx");
    assert!(engine
        .process_deferred(InputEvent::Text("y".into()))
        .is_empty());
    assert_eq!(engine.buffer.iter().collect::<String>(), ":slowxy");
}

#[test]
fn non_ascii_buffer_count_tracks_edits_eviction_restoration_and_clear() {
    let config = Config::parse(
        r#"
        [settings]
        max_buffer_chars = 3

        [[expansion]]
        trigger = ":x"
        replacement = "done"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();

    engine.process(InputEvent::Text("éab".into()));
    assert_eq!(engine.non_ascii_buffer_chars, 1);

    // The fourth scalar evicts the leading non-ASCII scalar.
    engine.process(InputEvent::Text("c".into()));
    assert_eq!(engine.non_ascii_buffer_chars, 0);

    engine.process(InputEvent::Text("é".into()));
    assert_eq!(engine.non_ascii_buffer_chars, 1);
    engine.process(InputEvent::Backspace);
    assert_eq!(engine.non_ascii_buffer_chars, 0);

    // Backspace removes both scalars in a decomposed grapheme, while only
    // the combining mark contributes to the non-ASCII count.
    engine.process(InputEvent::Text("e\u{301}".into()));
    assert_eq!(engine.non_ascii_buffer_chars, 1);
    engine.process(InputEvent::Backspace);
    assert_eq!(engine.non_ascii_buffer_chars, 0);

    engine.process(InputEvent::Text("界".into()));
    assert_eq!(engine.non_ascii_buffer_chars, 1);
    engine.process(InputEvent::Reset);
    assert_eq!(engine.non_ascii_buffer_chars, 0);
    assert!(engine.buffer.is_empty());

    engine.restore_buffered("éa");
    assert_eq!(engine.non_ascii_buffer_chars, 1);
    engine.restore_buffered("bc");
    assert_eq!(engine.non_ascii_buffer_chars, 0);
    assert_eq!(engine.buffer.iter().collect::<String>(), "abc");
}

#[test]
fn engine_wipes_typed_text_unicode_scratch_and_undo_copies() {
    let mut engine = engine();

    engine.process(InputEvent::Text("sensitive typed text".into()));
    assert!(!engine.buffer.is_empty());
    engine.zeroize_buffer_contents();
    assert!(engine.buffer.iter().all(|character| *character == '\0'));
    engine.clear_buffer();
    assert!(engine.buffer.is_empty());

    // Decomposed Unicode takes the reusable raw/normalized path.
    engine.process(InputEvent::Reset);
    engine.process(InputEvent::Text("secret e\u{301}".into()));
    assert!(!engine.match_scratch.contents_are_zeroized());
    engine.match_scratch.zeroize_contents();
    assert!(engine.match_scratch.contents_are_zeroized());

    engine.last_expansion = Some(("secret trigger".into(), "secret replacement".into()));
    let (restore_ptr, restore_len, erase_ptr, erase_len) = {
        let (restore, erase) = engine.last_expansion.as_ref().unwrap();
        (restore.as_ptr(), restore.len(), erase.as_ptr(), erase.len())
    };
    engine.zeroize_undo_contents();
    let (restore, erase) = engine.last_expansion.as_ref().unwrap();
    assert!(restore.is_empty());
    assert!(erase.is_empty());
    // String::zeroize retains the allocations while overwriting their bytes.
    // SAFETY: the pointers refer to initialized string bytes in allocations
    // retained by the empty strings until `clear_undo_state` below.
    for index in 0..restore_len {
        assert_eq!(unsafe { restore_ptr.add(index).read_volatile() }, 0);
    }
    for index in 0..erase_len {
        assert_eq!(unsafe { erase_ptr.add(index).read_volatile() }, 0);
    }
    engine.clear_undo_state();
    assert!(engine.last_expansion.is_none());

    // Sensitive-focus transitions use the same wiping clear path.
    engine.process(InputEvent::Text("password".into()));
    let (first, second) = engine.buffer.as_slices();
    let first_ptr = first.as_ptr();
    let first_len = first.len();
    let second_ptr = second.as_ptr();
    let second_len = second.len();
    engine.process(InputEvent::FocusChanged { sensitive: true });
    assert!(engine.buffer.is_empty());
    assert!(engine.is_sensitive_focus());
    // clear() retains the deque allocation; verify both active slices were
    // overwritten before their logical lengths became zero.
    // SAFETY: these pointers refer to initialized chars in the retained deque
    // allocation. The focus event clears but does not deallocate that storage.
    for index in 0..first_len {
        assert_eq!(unsafe { first_ptr.add(index).read_volatile() }, '\0');
    }
    for index in 0..second_len {
        assert_eq!(unsafe { second_ptr.add(index).read_volatile() }, '\0');
    }
}

#[test]
fn shutdown_cleanup_wipes_engine_owned_sensitive_state() {
    let mut engine = engine();
    engine.process(InputEvent::Text("typed secret".into()));
    engine.last_expansion = Some(("secret trigger".into(), "secret output".into()));
    engine.deferred_matches.push(DeferredMatchReservation {
        id: ReservationId::next(),
        matched_text: "reserved secret".into(),
        command_backed: true,
        buffer_epoch: 0,
    });
    engine.cache_command_output(0, 5_000, "cached secret output".into());

    engine.clear_sensitive_runtime_state();
    assert!(engine.buffer.is_empty());
    assert!(engine.match_scratch.contents_are_zeroized());
    assert!(engine.last_expansion.is_none());
    assert!(engine.deferred_matches.is_empty());
    assert!(engine.command_cache.iter().all(Option::is_none));
}

#[test]
fn front_and_back_buffer_evictions_overwrite_the_removed_scalar() {
    use zeroize::Zeroize;

    for pop in [
        pop_front_zeroized as fn(&mut std::collections::VecDeque<char>) -> Option<char>,
        pop_back_zeroized,
    ] {
        let mut buffer = std::collections::VecDeque::with_capacity(4);
        buffer.push_back('S');
        let address = buffer.as_slices().0.as_ptr();
        let mut removed = pop(&mut buffer).unwrap();
        assert_eq!(removed, 'S');
        removed.zeroize();
        assert!(buffer.is_empty());

        // The deque retains its allocation after pop. Inspect the slot while
        // it is still allocated to assert the secret scalar was overwritten.
        // SAFETY: `address` points to the initialized first char in the deque's
        // retained allocation; pop does not deallocate or reallocate it.
        assert_eq!(unsafe { address.read_volatile() }, '\0');
    }
}

#[test]
fn deferred_dispatch_commits_undo_only_after_injection() {
    let config = Config::parse(
        r#"
        [settings]
        undo_chord = "Ctrl+Z"

        [[expansion]]
        trigger = ":sig"
        replacement = "regards"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let pending = engine
        .process_deferred(InputEvent::Text(":sig".into()))
        .pop()
        .unwrap();
    let result = match engine.dispatch_pending_with_policy(pending, 0).unwrap() {
        PendingExpansionDispatch::Ready(result) => result,
        PendingExpansionDispatch::Queued => panic!("static expansion was queued"),
    };
    let chord = KeyChord::parse("Ctrl+Z").unwrap();

    assert!(
        engine.try_undo(&chord).is_none(),
        "pre-injection results must not create undo state"
    );
    engine.commit_applied_expansion(&result);
    assert!(engine.try_undo(&chord).is_some());
}

#[test]
fn multi_scalar_text_invalidates_undo_after_a_mid_event_match() {
    let config = Config::parse(
        r#"
        [settings]
        undo_chord = "Ctrl+Z"

        [[expansion]]
        trigger = ":sig"
        replacement = "regards"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let results = engine.process(InputEvent::Text(":sigx".into()));

    assert_eq!(results.len(), 1);
    assert!(engine
        .try_undo(&KeyChord::parse("Ctrl+Z").unwrap())
        .is_none());
}

#[test]
fn deferred_generation_is_captured_at_match_time() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":sig"
        replacement = "regards"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let pending = engine
        .process_deferred(InputEvent::Text(":sigx".into()))
        .pop()
        .unwrap();

    assert!(pending.generation < engine.input_generation);
}

#[test]
fn deferred_multi_scalar_text_invalidates_undo_after_a_mid_event_match() {
    let config = Config::parse(
        r#"
        [settings]
        undo_chord = "Ctrl+Z"

        [[expansion]]
        trigger = ":sig"
        replacement = "regards"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let pending = engine
        .process_deferred(InputEvent::Text(":sigx".into()))
        .pop()
        .unwrap();
    let result = match engine.dispatch_pending_with_policy(pending, 0).unwrap() {
        PendingExpansionDispatch::Ready(result) => result,
        PendingExpansionDispatch::Queued => panic!("static expansion was queued"),
    };

    engine.commit_applied_expansion(&result);

    assert!(
        engine
            .try_undo(&KeyChord::parse("Ctrl+Z").unwrap())
            .is_none(),
        "a later scalar in the same text event must invalidate deferred undo"
    );
}

#[test]
fn deferred_command_output_over_policy_limit_is_rejected_after_completion() {
    let marker = crate::short_temp_dir().join(format!(
        "wayexpand-deferred-policy-output-{}",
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
        timeout_ms = 500

        [organization]
        max_replacement_size = 0
        "#
    ))
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let pending = engine
        .process_deferred(InputEvent::Text(":large".into()))
        .pop()
        .unwrap();

    assert!(matches!(
        engine.execute_pending_inline(pending, 256),
        Err(CommandError::PolicyOutputTooLarge {
            size: 257,
            limit: 256
        })
    ));
    assert!(
        marker.exists(),
        "the subprocess should complete before rejection"
    );
    let _ = std::fs::remove_file(marker);
}

#[test]
fn deferred_command_preserves_case_cache_and_undo_semantics() {
    let sync_marker =
        crate::short_temp_dir().join(format!("wayexpand-sync-cache-{}", std::process::id()));
    let deferred_marker =
        crate::short_temp_dir().join(format!("wayexpand-deferred-cache-{}", std::process::id()));
    let _ = std::fs::remove_file(&sync_marker);
    let _ = std::fs::remove_file(&deferred_marker);
    let config_for = |marker: &std::path::Path| {
        let command = format!("printf x >> '{}'; printf Regards", marker.display());
        Config::parse(&format!(
            r#"
        [settings]
        undo_chord = "Ctrl+Z"

        [[expansion]]
        trigger = ":sig"
        replacement = ""
        propagate_case = true
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "{command}"]
        cache_ms = 5000
        timeout_ms = 500
        "#
        ))
        .unwrap()
    };

    let mut synchronous = ExpansionEngine::new(config_for(&sync_marker)).unwrap();
    let upper_sync = synchronous
        .process(InputEvent::Text(":SIG".into()))
        .pop()
        .unwrap();
    let lower_sync = synchronous
        .process(InputEvent::Text(":sig".into()))
        .pop()
        .unwrap();
    let undo_sync = synchronous
        .try_undo(&KeyChord::parse("Ctrl+Z").unwrap())
        .unwrap();

    let mut deferred = ExpansionEngine::new(config_for(&deferred_marker)).unwrap();
    assert!(deferred.enable_async_commands());
    let upper_pending = deferred
        .process_deferred(InputEvent::Text(":SIG".into()))
        .pop()
        .unwrap();
    let upper_deferred = dispatch_and_wait(&mut deferred, upper_pending);
    let lower_pending = deferred
        .process_deferred(InputEvent::Text(":sig".into()))
        .pop()
        .unwrap();
    let lower_deferred = dispatch_and_wait(&mut deferred, lower_pending);
    let undo_deferred = deferred
        .try_undo(&KeyChord::parse("Ctrl+Z").unwrap())
        .unwrap();

    assert_eq!(upper_sync.insert, "REGARDS");
    assert_eq!(upper_sync.insert, upper_deferred.insert);
    assert_eq!(lower_sync.insert, "Regards");
    assert_eq!(lower_sync.insert, lower_deferred.insert);
    assert_eq!(undo_sync.matched_text, undo_deferred.matched_text);
    assert_eq!(undo_sync.insert, undo_deferred.insert);
    assert_eq!(std::fs::read_to_string(&sync_marker).unwrap(), "x");
    assert_eq!(std::fs::read_to_string(&deferred_marker).unwrap(), "x");
    let _ = std::fs::remove_file(sync_marker);
    let _ = std::fs::remove_file(deferred_marker);
}

#[cfg(unix)]
#[test]
fn deferred_command_without_workers_fails_closed_without_running() {
    let marker = crate::short_temp_dir().join(format!(
        "wayexpand-deferred-no-workers-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&marker);
    let config = Config::parse(&format!(
        r#"
        [[expansion]]
        trigger = ":cmd"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "printf ran > '{}'"]
        timeout_ms = 1000
        "#,
        marker.display()
    ))
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let pending = engine
        .process_deferred(InputEvent::Text(":cmd".into()))
        .pop()
        .unwrap();

    assert_eq!(
        engine.dispatch_pending_with_policy(pending, 0),
        Err(CommandError::WorkerUnavailable)
    );
    assert!(
        !marker.exists(),
        "worker failure must not run commands inline"
    );
}

#[test]
fn deferred_command_is_not_run_after_input_generation_changes() {
    let marker =
        crate::short_temp_dir().join(format!("wayexpand-deferred-stale-{}", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let config = Config::parse(&format!(
        r#"
        [[expansion]]
        trigger = ":cmd"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "printf ran > '{}'"]
        timeout_ms = 500
        "#,
        marker.display()
    ))
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let pending = engine
        .process_deferred(InputEvent::Text(":cmd".into()))
        .pop()
        .unwrap();
    engine.process_deferred(InputEvent::Text("x".into()));

    assert!(matches!(
        engine.execute_pending_inline(pending, 0),
        Err(CommandError::StaleInput)
    ));
    assert!(!marker.exists(), "stale deferred commands must not run");
}

#[test]
fn deferred_command_is_not_run_after_focus_changes_without_input() {
    let marker =
        crate::short_temp_dir().join(format!("wayexpand-deferred-focus-{}", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let config = Config::parse(&format!(
        r#"
        [[expansion]]
        trigger = ":cmd"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "printf ran > '{}'"]
        timeout_ms = 500
        "#,
        marker.display()
    ))
    .unwrap();
    let window = |app_id: &str| crate::WindowContext {
        app_id: Some(app_id.into()),
        title: None,
        instance_id: None,
    };
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_current_window(Some(window("editor")));
    let pending = engine
        .process_deferred(InputEvent::Text(":cmd".into()))
        .pop()
        .unwrap();
    // A restored window context (e.g. across reload) does not bump the
    // input generation, so only the captured focus can catch it.
    engine.set_current_window(Some(window("terminal")));

    assert!(matches!(
        engine.execute_pending_inline(pending, 0),
        Err(CommandError::StaleInput)
    ));
    assert!(
        !marker.exists(),
        "deferred commands must not run in a new focus"
    );
}

#[cfg(unix)]
#[test]
fn queued_async_command_that_becomes_stale_is_discarded_before_spawn() {
    let suffix = format!(
        "{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    );
    let starts: Vec<_> = (0..ASYNC_COMMAND_WORKER_COUNT)
        .map(|index| crate::short_temp_dir().join(format!("wayexpand-worker-{suffix}-{index}")))
        .collect();
    let stale_marker = crate::short_temp_dir().join(format!("wayexpand-worker-{suffix}-stale"));
    for path in starts.iter().chain(std::iter::once(&stale_marker)) {
        let _ = std::fs::remove_file(path);
    }

    let mut expansions = String::new();
    for marker in starts.iter().chain(std::iter::once(&stale_marker)) {
        expansions.push_str(&format!(
            "\n[[expansion]]\ntrigger = \":job{}\"\nreplacement = \"\"\n[expansion.command]\nprogram = \"/bin/sh\"\nargs = [\"-c\", \"touch '{}'; sleep 10\"]\ntimeout_ms = 5000\n",
            expansions.matches("[[expansion]]").count(),
            marker.display()
        ));
    }
    let config = Config::parse(&expansions).unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert!(engine.enable_async_commands());

    for index in 0..ASYNC_COMMAND_WORKER_COUNT {
        let result = ExpansionResult {
            snippet_id: Arc::from(""),
            trigger: format!(":job{index}").into(),
            matched_text: format!(":job{index}").into(),
            insert: String::new().into(),
            cursor_offset: None,
            reinsert_after: None,
            command_backed: true,
            undoable: true,
            folded_suffix_chars: 0,
            reservation: None,
        };
        assert!(engine
            .async_commands
            .as_ref()
            .unwrap()
            .try_send_command(AsyncCommandJob::Expansion {
                config_index: index,
                generation: engine.input_generation,
                additional_max_size: 0,
                command: Arc::new(engine.config.expansion[index].command.clone().unwrap()),
                result,
            })
            .is_ok());
    }

    let deadline = Instant::now() + Duration::from_secs(2);
    while starts.iter().any(|path| !path.exists()) {
        assert!(
            Instant::now() < deadline,
            "workers did not start the blocking jobs: metrics={:?}, generation={}",
            engine.command_metrics(),
            engine.shared_input_generation.load(Ordering::Acquire)
        );
        thread::sleep(Duration::from_millis(5));
    }

    let stale_result = ExpansionResult {
        snippet_id: Arc::from(""),
        trigger: ":stale".into(),
        matched_text: ":stale".into(),
        insert: String::new().into(),
        cursor_offset: None,
        reinsert_after: None,
        command_backed: true,
        undoable: true,
        folded_suffix_chars: 0,
        reservation: None,
    };
    assert!(engine
        .async_commands
        .as_ref()
        .unwrap()
        .try_send_command(AsyncCommandJob::Expansion {
            config_index: ASYNC_COMMAND_WORKER_COUNT,
            generation: engine.input_generation,
            additional_max_size: 0,
            command: Arc::new(
                engine.config.expansion[ASYNC_COMMAND_WORKER_COUNT]
                    .command
                    .clone()
                    .unwrap(),
            ),
            result: stale_result,
        })
        .is_ok());
    engine.note_key_event();

    let deadline = Instant::now() + Duration::from_secs(3);
    while engine.command_metrics().command_queue_depth > 0 {
        engine.drain_completed_commands();
        assert!(
            Instant::now() < deadline,
            "stale queued command was not drained"
        );
        thread::sleep(Duration::from_millis(5));
    }
    while engine.command_metrics().command_in_flight > 0 {
        engine.drain_completed_commands();
        assert!(
            Instant::now() < deadline,
            "cancelled commands did not finish"
        );
        thread::sleep(Duration::from_millis(5));
    }
    engine.drain_completed_commands();
    assert!(
        !stale_marker.exists(),
        "queued command that became stale must not spawn or cause side effects"
    );
    let metrics = engine.command_metrics();
    assert_eq!(
        metrics.command_cancelled_total,
        (ASYNC_COMMAND_WORKER_COUNT + 1) as u64
    );
    assert_eq!(metrics.command_failure_total, 0);
    for path in starts {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(unix)]
#[test]
fn dropping_async_runtime_discards_queued_commands() {
    let first_marker =
        crate::short_temp_dir().join(format!("wayexpand-shutdown-first-{}", std::process::id()));
    let second_marker =
        crate::short_temp_dir().join(format!("wayexpand-shutdown-second-{}", std::process::id()));
    let release =
        crate::short_temp_dir().join(format!("wayexpand-shutdown-release-{}", std::process::id()));
    let _ = std::fs::remove_file(&first_marker);
    let _ = std::fs::remove_file(&second_marker);
    let _ = std::fs::remove_file(&release);
    let config = Config::parse(&format!(
        r#"
        [[expansion]]
        trigger = ":one"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "while [ ! -e '{}' ]; do sleep 0.01; done; printf first > '{}'"]
        timeout_ms = 2000

        [[expansion]]
        trigger = ":two"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "while [ ! -e '{}' ]; do sleep 0.01; done; printf second > '{}'"]
        timeout_ms = 2000
        "#,
        release.display(),
        first_marker.display(),
        release.display(),
        second_marker.display()
    ))
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.async_commands = Some(test_async_runtime(&engine, 0));

    // Fill every command worker so the next job is deterministically queued.
    // A single in-flight command is insufficient because the runtime owns a
    // small worker pool; under concurrent test execution the old test could
    // let the supposedly queued command start before shutdown.
    let first = engine
        .process_deferred(InputEvent::Text(":one".into()))
        .pop()
        .unwrap();
    for _ in 0..ASYNC_COMMAND_WORKER_COUNT {
        assert_eq!(
            engine.dispatch_pending_with_policy(first.clone(), 0),
            Ok(PendingExpansionDispatch::Queued)
        );
    }

    let deadline = Instant::now() + Duration::from_secs(1);
    while engine.command_metrics().command_in_flight < ASYNC_COMMAND_WORKER_COUNT {
        assert!(Instant::now() < deadline, "first command did not start");
        thread::sleep(Duration::from_millis(5));
    }
    let metrics = engine.command_metrics();
    assert_eq!(metrics.expansion_command_queue_depth, 0);
    assert_eq!(
        metrics.expansion_command_in_flight,
        ASYNC_COMMAND_WORKER_COUNT
    );
    assert_eq!(metrics.hotkey_queue_depth, 0);
    assert_eq!(metrics.hotkey_in_flight, 0);

    // Clear the logical reservation before queuing a second command. The
    // first command remains in flight while the second is buffered.
    engine.process_deferred(InputEvent::Reset);
    let second = engine
        .process_deferred(InputEvent::Text(":two".into()))
        .pop()
        .unwrap();
    assert_eq!(
        engine.dispatch_pending_with_policy(second, 0),
        Ok(PendingExpansionDispatch::Queued)
    );

    drop(engine);
    // Release a command that escaped cancellation only after shutdown returns.
    // This makes the assertion independent of scheduler timing.
    std::fs::write(&release, b"release").unwrap();
    thread::sleep(Duration::from_millis(50));
    assert!(
        !first_marker.exists(),
        "in-flight command must be cancelled during shutdown"
    );
    assert!(
        !second_marker.exists(),
        "queued command must be discarded during shutdown"
    );
    let _ = std::fs::remove_file(first_marker);
    let _ = std::fs::remove_file(second_marker);
    let _ = std::fs::remove_file(release);
}

#[test]
fn completion_backpressure_yields_to_shutdown() {
    let (sender, receiver) = mpsc::sync_channel(1);
    sender.send(1_u8).unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let worker_shutdown = Arc::clone(&shutdown);
    let worker =
        thread::spawn(move || !send_completion_or_shutdown(&sender, 2_u8, &worker_shutdown));

    thread::sleep(Duration::from_millis(20));
    shutdown.store(true, Ordering::Release);
    assert!(worker.join().unwrap(), "completion helper should stop");
    assert_eq!(receiver.try_recv().unwrap(), 1);
}

#[test]
fn deferred_command_respects_engine_disable_commands_policy() {
    let marker = crate::short_temp_dir().join(format!(
        "wayexpand-deferred-disabled-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&marker);
    let config = Config::parse(&format!(
        r#"
        [[expansion]]
        trigger = ":cmd"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "printf ran > '{}'"]
        timeout_ms = 500

        [organization]
        disable_commands = true
        "#,
        marker.display()
    ))
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let pending = engine
        .process_deferred(InputEvent::Text(":cmd".into()))
        .pop()
        .unwrap();

    assert!(matches!(
        engine.execute_pending_inline(pending, 0),
        Err(CommandError::PolicyBlocked)
    ));
    assert!(!marker.exists(), "policy-disabled commands must not run");
}

#[test]
fn async_worker_failure_must_block_commands_not_fallback_to_sync() {
    // REGRESSION: When async infrastructure is unavailable (runtime is None),
    // disable_commands policy check was skipped, allowing sync fallback.
    // FIXED: Policy enforcement now applies to sync fallback path too.
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":sync"
        replacement = ""
        [expansion.command]
        program = "echo"
        args = ["sync-command-executed"]
        timeout_ms = 500

        [organization]
        disable_commands = true
        "#,
    )
    .unwrap();

    let mut engine = ExpansionEngine::new(config).unwrap();
    // Deliberately do NOT call enable_async_commands(). This keeps async_commands = None,
    // which forces take_match() to use the sync fallback path.
    // The disable_commands policy must still block execution in this path.

    let results = engine.process(InputEvent::Text(":sync".into()));

    // With the fix, disable_commands now applies to both async and sync paths
    assert!(
        results.is_empty(),
        "disable_commands policy must block commands even in sync fallback path. Got: {:?}",
        results
    );
}

#[test]
fn command_backed_flag_must_reflect_actual_execution() {
    // BUG: When async worker fallback executes synchronously,
    // command_backed is set to false, misleading policy checks
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":fallback"
        replacement = ""
        [expansion.command]
        program = "echo"
        args = ["fallback-executed"]
        timeout_ms = 500
        "#,
    )
    .unwrap();

    let mut engine = ExpansionEngine::new(config).unwrap();
    // Deliberately do NOT call enable_async_commands() to simulate async unavailability.
    // This means engine.async_commands will be None, forcing sync path in take_match().

    let results = engine.process(InputEvent::Text(":fallback".into()));

    // When commands execute via sync fallback (because async_commands is None),
    // the command_backed flag should still reflect that a command actually executed.
    // Previously this was a bug: command_backed was false for sync fallback, misleading
    // policy checks about output provenance.
    if !results.is_empty() {
        // With the fix, synchronous fallback now properly sets command_backed=true
        // This test verifies the fix works.
        assert!(
            results[0].command_backed,
            "Synchronous command fallback must set command_backed=true to reflect actual execution"
        );
    }
}

#[test]
fn explicit_insert_by_trigger_follows_the_typed_expansion_safety_rules() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ";sig"
        replacement = "Best {{cursor}}regards"

        [[expansion]]
        trigger = ";term"
        replacement = "only in a terminal"
        app_filter = ["app_id_exact:org.kde.konsole"]

        [[expansion]]
        trigger = ";cmd"
        replacement = ""
        [expansion.command]
        program = "/bin/echo"

        [[expansion]]
        trigger = ";off"
        replacement = "disabled"
        enabled = false

        [[expansion]]
        trigger = ";work"
        replacement = "in a switched-off group"
        group = "work"

        [settings]
        disabled_groups = ["work"]
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let sig = ";sig";

    let result = engine.prepare_insert(sig).unwrap();
    assert_eq!(result.matched_text, "", "an explicit insert erases nothing");
    assert_eq!(result.insert, "Best regards");
    assert_eq!(result.cursor_offset, Some("regards".len()));
    assert!(!result.undoable && !result.command_backed);

    assert_eq!(engine.prepare_insert(";off"), Err(InsertError::NotFound));
    assert_eq!(engine.prepare_insert(";work"), Err(InsertError::NotFound));
    assert_eq!(engine.prepare_insert("missing"), Err(InsertError::NotFound));
    assert_eq!(
        engine.prepare_insert(";cmd"),
        Err(InsertError::CommandBacked)
    );

    // App filters fail closed without a known window, as typed triggers do.
    let term = ";term";
    assert_eq!(engine.prepare_insert(term), Err(InsertError::NotForThisApp));
    engine.set_current_window(Some(WindowContext {
        app_id: Some("org.kde.konsole".into()),
        title: None,
        instance_id: None,
    }));
    assert!(engine.prepare_insert(term).is_ok());

    engine.process(InputEvent::FocusChanged { sensitive: true });
    assert_eq!(engine.prepare_insert(sig), Err(InsertError::SensitiveField));
    engine.process(InputEvent::FocusChanged { sensitive: false });
    engine.process(InputEvent::PauseChanged(true));
    assert_eq!(engine.prepare_insert(sig), Err(InsertError::Paused));
}

fn typed_results(trigger: &str, typed: &str) -> Vec<ExpansionResult> {
    let config = crate::Config::parse(&format!(
        "[[expansion]]\ntrigger = \"{trigger}\"\nreplacement = \"coffee\"\n"
    ))
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let mut results = Vec::new();
    for character in typed.chars() {
        results.extend(engine.process(InputEvent::TextChar(character)));
    }
    results
}

#[test]
fn canonically_equivalent_input_matches_and_deletes_what_was_typed() {
    const NFC: &str = ":caf\u{e9}";
    const NFD: &str = ":cafe\u{301}";
    for (trigger, typed) in [(NFC, NFC), (NFC, NFD), (NFD, NFC), (NFD, NFD)] {
        let results = typed_results(trigger, typed);
        assert_eq!(results.len(), 1, "trigger {trigger:?} typed {typed:?}");
        // The deletion covers the scalars in the document, not the
        // configured spelling.
        assert_eq!(results[0].matched_text, typed);
        assert_eq!(results[0].insert, "coffee");
    }
}

#[test]
fn grapheme_heavy_triggers_preserve_exact_input_for_deletion() {
    let cases = [
        (":café", ":cafe\u{301}"),
        (":über", ":u\u{308}ber"),
        // Mixed normalization is common when a line contains accents from
        // several sources or input methods.
        (":élève", ":e\u{301}lève"),
        (":👍🏽", ":👍🏽"),
        (":👩‍💻", ":👩‍💻"),
        (":क्ष", ":क्ष"),
    ];

    for (trigger, typed) in cases {
        let results = typed_results(trigger, typed);
        assert_eq!(results.len(), 1, "trigger {trigger:?} typed {typed:?}");
        assert_eq!(results[0].matched_text, typed);

        // The engine passes the exact committed input to the backend. The
        // backend then interprets it in grapheme units for backspace counts.
        let mut injector = RecordingInjector { calls: Vec::new() };
        assert!(ExpansionEngine::apply(&mut injector, &results[0]).is_output_acknowledged());
        assert_eq!(injector.calls[0], format!("erase:{typed}"));
    }
}

#[test]
fn backspace_removes_the_same_grapheme_from_the_matcher_buffer() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \"e:x\"\nreplacement = \"wrong\"\n\
         [[expansion]]\ntrigger = \":x\"\nreplacement = \"right\"\n",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();

    engine.process(InputEvent::Text("e\u{301}".into()));
    engine.process(InputEvent::Backspace);
    let results = engine.process(InputEvent::Text(":x".into()));

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].trigger.as_ref(), ":x");
    assert_eq!(results[0].insert, "right");
}

#[test]
fn scalar_events_preserve_combining_graphemes_and_backspace_behavior() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":café\"\nreplacement = \"matched\"\n\
         [[expansion]]\ntrigger = \"e:x\"\nreplacement = \"wrong\"\n\
         [[expansion]]\ntrigger = \":x\"\nreplacement = \"after-backspace\"\n",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();

    let mut normalized_match = Vec::new();
    for character in ":cafe\u{301}".chars() {
        normalized_match.extend(engine.process(InputEvent::TextChar(character)));
    }
    assert_eq!(normalized_match.len(), 1);
    assert_eq!(normalized_match[0].trigger.as_ref(), ":café");
    assert_eq!(normalized_match[0].matched_text, ":cafe\u{301}");

    // A backspace after scalar-by-scalar committed input removes the full
    // decomposed grapheme, keeping the matcher buffer aligned with the client.
    engine.process(InputEvent::Reset);
    for character in "e\u{301}".chars() {
        engine.process(InputEvent::TextChar(character));
    }
    engine.process(InputEvent::Backspace);
    for character in ":x".chars() {
        let results = engine.process(InputEvent::TextChar(character));
        if character == 'x' {
            assert_eq!(results.len(), 1);
            assert_eq!(results[0].trigger.as_ref(), ":x");
            assert_eq!(results[0].insert, "after-backspace");
        } else {
            assert!(results.is_empty());
        }
    }
}

#[test]
fn decomposed_matching_reuses_normalization_scratch_and_keeps_raw_offsets() {
    let config =
        Config::parse("[[expansion]]\ntrigger = \":café\"\nreplacement = \"matched\"\n").unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let typed = ":cafe\u{301}";
    let mut capacities = None;

    for _ in 0..2 {
        let results = engine.process(InputEvent::Text(typed.into()));
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].matched_text, typed);
        assert_eq!(results[0].insert, "matched");

        let current = engine.match_scratch.capacities();
        if let Some(previous) = capacities {
            assert_eq!(current, previous, "normalization buffers should be reused");
        } else {
            capacities = Some(current);
        }
        engine.process(InputEvent::Reset);
    }
}

#[test]
fn backspace_walks_beyond_the_unicode_suffix_window_without_losing_context() {
    let mut engine =
        ExpansionEngine::new(Config::parse("[settings]\nmax_buffer_chars = 4096\n").unwrap())
            .unwrap();
    let combining_cluster = format!("a{}", "\u{301}".repeat(130));
    engine.process(InputEvent::Text(combining_cluster));
    engine.process(InputEvent::Backspace);
    assert!(
        engine.buffer.is_empty(),
        "the whole combining cluster is one grapheme"
    );

    // Regional-indicator pairing depends on the parity of the entire run.
    // A suffix-only segmenter would pair the wrong final symbols if the run
    // starts before its bounded initial window.
    let flags = "🇦".repeat(130);
    engine.process(InputEvent::Text(flags.clone()));
    engine.process(InputEvent::Backspace);
    assert_eq!(
        engine.buffer.iter().collect::<String>(),
        flags[..flags.len() - 8]
    );
}

#[test]
fn mixed_normalization_mapping_is_preserved_for_word_boundary_deletion() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \"élève\"\nreplacement = \"student\"\n\
         match_mode = \"word-boundary\"\n",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let typed = "e\u{301}lève ";
    let results = engine.process(InputEvent::Text(typed.into()));

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].matched_text, "e\u{301}lève");
    assert_eq!(results[0].reinsert_after, Some(' '));
}

#[test]
fn canonically_equivalent_triggers_in_two_snippets_are_duplicates() {
    let config = crate::Config::parse(
        "[[expansion]]\ntrigger = \":caf\u{e9}\"\nreplacement = \"a\"\n\
         [[expansion]]\ntrigger = \":cafe\u{301}\"\nreplacement = \"b\"\n",
    );
    assert!(matches!(
        config.and_then(|config| config.validate().map(|()| config)),
        Err(crate::ConfigError::DuplicateTrigger { .. })
    ));
}

const ALIAS_CONFIG: &str = "[[expansion]]\ntrigger = \":addr\"\naliases = [\":address\", \":office\"]\nreplacement = \"1 Main St\"\npropagate_case = true\n";

#[test]
fn every_alias_expands_to_the_shared_replacement() {
    for typed in [":addr", ":address", ":office"] {
        let mut engine = ExpansionEngine::new(Config::parse(ALIAS_CONFIG).unwrap()).unwrap();
        let mut results = Vec::new();
        for character in typed.chars() {
            results.extend(engine.process(InputEvent::Text(character.to_string())));
        }
        // `:addr` is a prefix of `:address`, so it resolves when input ends.
        results.extend(engine.process(InputEvent::EndOfInput));
        assert_eq!(results.len(), 1, "{typed}");
        assert_eq!(results[0].matched_text, typed);
        assert_eq!(results[0].insert, "1 Main St");
    }
}

#[test]
fn aliases_follow_case_propagation() {
    let mut engine = ExpansionEngine::new(Config::parse(ALIAS_CONFIG).unwrap()).unwrap();
    let results = engine.process(InputEvent::Text(":OFFICE".into()));
    assert_eq!(results.last().unwrap().insert, "1 MAIN ST");
}

#[test]
fn an_alias_colliding_with_another_trigger_is_a_duplicate() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":a\"\naliases = [\":b\"]\nreplacement = \"x\"\n\
         [[expansion]]\ntrigger = \":b\"\nreplacement = \"y\"\n",
    );
    assert!(matches!(
        config,
        Err(crate::ConfigError::DuplicateTrigger { .. })
    ));
}

#[test]
fn aliases_are_validated_like_triggers() {
    let empty =
        Config::parse("[[expansion]]\ntrigger = \":a\"\naliases = [\"\"]\nreplacement = \"x\"\n");
    assert!(matches!(
        empty,
        Err(crate::ConfigError::EmptyTrigger { .. })
    ));
    let many = format!(
        "[[expansion]]\ntrigger = \":a\"\naliases = [{}]\nreplacement = \"x\"\n",
        (0..33)
            .map(|index| format!("\":a{index}\""))
            .collect::<Vec<_>>()
            .join(", ")
    );
    assert!(matches!(
        Config::parse(&many),
        Err(crate::ConfigError::TooManyAliases { .. })
    ));
}

#[test]
fn quick_insert_accepts_an_alias() {
    let engine = ExpansionEngine::new(Config::parse(ALIAS_CONFIG).unwrap()).unwrap();
    assert_eq!(
        engine.prepare_insert(":office").unwrap().insert,
        "1 Main St"
    );
}

#[test]
fn aliases_are_omitted_from_saved_toml_when_empty() {
    let config = Config::parse("[[expansion]]\ntrigger = \":a\"\nreplacement = \"x\"\n").unwrap();
    let text = toml::to_string(&config).unwrap();
    assert!(!text.contains("aliases"), "{text}");
}

#[test]
fn verified_insert_policy_is_omitted_from_saved_toml_unless_set() {
    let config = Config::parse("[[expansion]]\ntrigger = \":a\"\nreplacement = \"x\"\n").unwrap();
    let text = toml::to_string(&config).unwrap();
    assert!(!text.contains("require_verified_insert_target"), "{text}");

    let required =
        Config::parse("[organization]\nrequire_verified_insert_target = true\n").unwrap();
    let text = toml::to_string(&required).unwrap();
    assert!(
        Config::parse(&text)
            .unwrap()
            .organization
            .require_verified_insert_target
    );
    assert!(required.organization.is_active());
    assert!(
        !required
            .organization
            .effective_enforcement_policy()
            .require_verified_insert_target,
        "audit mode must not enforce"
    );
}

#[test]
fn control_socket_mutation_restriction_is_enforced_even_in_audit_mode() {
    let config = Config::parse("[[expansion]]\ntrigger = \":a\"\nreplacement = \"x\"\n").unwrap();
    let text = toml::to_string(&config).unwrap();
    assert!(!text.contains("disable_control_socket_mutations"), "{text}");

    let restricted = Config::parse(
        "[organization]\nsafe_mode = true\ndisable_control_socket_mutations = true\n",
    )
    .unwrap();
    let round_trip = Config::parse(&toml::to_string(&restricted).unwrap()).unwrap();
    assert!(round_trip.organization.disable_control_socket_mutations);
    assert!(round_trip.organization.is_active());
    assert!(
        round_trip
            .organization
            .effective_enforcement_policy()
            .disable_control_socket_mutations
    );

    let audit = Config::parse(
        "[organization]\nsafe_mode = false\ndisable_control_socket_mutations = true\n",
    )
    .unwrap();
    assert!(audit.organization.disable_control_socket_mutations);
    assert!(
        audit
            .organization
            .effective_enforcement_policy()
            .disable_control_socket_mutations
    );
}

#[test]
fn exclusive_capture_policy_is_omitted_from_saved_toml_unless_set() {
    let config = Config::parse("[[expansion]]\ntrigger = \":a\"\nreplacement = \"x\"\n").unwrap();
    let text = toml::to_string(&config).unwrap();
    assert!(!text.contains("require_exclusive_capture"), "{text}");

    let required = Config::parse("[organization]\nrequire_exclusive_capture = true\n").unwrap();
    let text = toml::to_string(&required).unwrap();
    let round_trip = Config::parse(&text).unwrap();
    assert!(round_trip.organization.require_exclusive_capture);
    assert!(required.organization.is_active());
    assert!(
        !required
            .organization
            .effective_enforcement_policy()
            .require_exclusive_capture,
        "audit mode must not enforce"
    );
}

#[test]
fn default_clipboard_mode_is_omitted_from_saved_toml() {
    let config = Config::parse("[[expansion]]\ntrigger = \":a\"\nreplacement = \"x\"\n").unwrap();
    let text = toml::to_string(&config).unwrap();
    assert!(!text.contains("clipboard_mode"), "{text}");

    let fresh = Config::parse("[settings]\nclipboard_mode = \"fresh\"\n").unwrap();
    let text = toml::to_string(&fresh).unwrap();
    assert_eq!(
        Config::parse(&text).unwrap().settings.clipboard_mode,
        crate::ClipboardMode::Fresh
    );
}

#[test]
fn disabled_clipboard_mode_rejects_the_clipboard_variable() {
    let config = "[settings]\nallow_clipboard = true\nclipboard_mode = \"disabled\"\n\
                  [[expansion]]\ntrigger = \":c\"\nreplacement = \"{{clipboard}}\"\n";
    assert!(matches!(
        Config::parse(config),
        Err(crate::ConfigError::InvalidTemplate {
            source: crate::TemplateError::ClipboardDisabled,
            ..
        })
    ));
}

fn explain_engine(config: &str) -> ExpansionEngine {
    ExpansionEngine::new(Config::parse(config).unwrap()).unwrap()
}

#[test]
fn explain_reports_an_app_filter_mismatch() {
    let mut engine = explain_engine(
        "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"Best\"\nmatch_mode = \"word-boundary\"\napp_filter = [\"com.slack.Slack\"]\n",
    );
    engine.process(InputEvent::WindowChanged(Some(crate::WindowContext {
        app_id: Some("org.kde.konsole".into()),
        title: None,
        instance_id: None,
    })));
    let explanation = engine.explain(":sig", "libei");
    let failed = explanation.suppressed_by().unwrap();
    assert_eq!(failed.name, "app filter");
    assert!(
        failed.detail.contains("org.kde.konsole"),
        "{}",
        failed.detail
    );
    assert!(failed.detail.contains("com.slack.Slack"));
    let text = explanation.render_text();
    assert!(text.contains("✓ trigger: recognized as :sig"), "{text}");
    assert!(text.contains("Result: suppressed by app filter."), "{text}");
    // Replacement content never appears in an explanation.
    assert!(!text.contains("Best"));
}

#[test]
fn explain_reports_runtime_state_that_blocks_matching() {
    let config = "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"x\"\n";
    let mut engine = explain_engine(config);
    assert!(engine.explain(":sig", "libei").would_expand());

    engine.set_user_paused(true);
    assert_eq!(
        engine
            .explain(":sig", "libei")
            .suppressed_by()
            .unwrap()
            .name,
        "paused"
    );
    engine.set_user_paused(false);

    engine.process(InputEvent::FocusChanged { sensitive: true });
    assert_eq!(
        engine
            .explain(":sig", "libei")
            .suppressed_by()
            .unwrap()
            .name,
        "sensitive field"
    );
    engine.process(InputEvent::FocusChanged { sensitive: false });

    engine.process(InputEvent::CompositionChanged { active: true });
    assert_eq!(
        engine
            .explain(":sig", "libei")
            .suppressed_by()
            .unwrap()
            .name,
        "composition"
    );
}

#[test]
fn explain_does_not_claim_field_is_safe_without_a_sensitive_signal() {
    let engine = explain_engine("[[expansion]]\ntrigger = \":sig\"\nreplacement = \"x\"\n");

    let explanation = engine.explain(":sig", "libei");
    let check = explanation
        .checks
        .iter()
        .find(|check| check.name == "sensitive field")
        .expect("explanation includes sensitive-field status");

    assert_eq!(check.status, crate::CheckStatus::Info);
    assert!(check.detail.contains("not verified"));
    assert!(explanation.would_expand());
}

#[test]
fn explain_gives_hints_for_unrecognized_triggers() {
    let engine = explain_engine(
        "[[expansion]]\ntrigger = \":Sig\"\nreplacement = \"x\"\n\
         [[expansion]]\ntrigger = \":address\"\nreplacement = \"y\"\n",
    );
    let case = engine.explain(":sig", "libei");
    assert!(
        case.checks[0].detail.contains("differs only in case"),
        "{:?}",
        case.checks
    );
    let prefix = engine.explain(":addr", "libei");
    assert!(prefix.checks[0]
        .detail
        .contains("only the start of :address"));
    let none = engine.explain(":nothing", "libei");
    assert_eq!(none.suppressed_by().unwrap().name, "trigger");
}

#[test]
fn explain_names_aliases_disabled_snippets_and_prefix_waits() {
    let engine = explain_engine(
        "[[expansion]]\ntrigger = \":addr\"\naliases = [\":office\"]\nreplacement = \"x\"\n\
         [[expansion]]\ntrigger = \":address\"\nreplacement = \"y\"\n\
         [[expansion]]\ntrigger = \":off\"\nreplacement = \"z\"\nenabled = false\n",
    );
    let alias = engine.explain(":office", "libei");
    assert!(alias.checks[0].detail.contains("alias of :addr"));
    assert!(alias.would_expand());
    let waits = engine.explain(":addr", "libei");
    assert!(
        waits
            .checks
            .iter()
            .any(|check| check.status == crate::CheckStatus::Warn
                && check.detail.contains(":address"))
    );
    assert_eq!(
        engine
            .explain(":off", "libei")
            .suppressed_by()
            .unwrap()
            .name,
        "enabled"
    );
}

#[test]
fn explain_applies_safe_mode_backend_policy() {
    let engine = explain_engine(
        "[organization]\nsafe_mode = true\nallowed_backends = [\"input-method-v2\"]\n\
         [[expansion]]\ntrigger = \":sig\"\nreplacement = \"x\"\n",
    );
    assert_eq!(
        engine
            .explain(":sig", "libei")
            .suppressed_by()
            .unwrap()
            .name,
        "policy"
    );
    assert!(engine.explain(":sig", "input-method-v2").would_expand());
}

fn render_first(
    config: &str,
    typed: &str,
    clipboard: Option<&'static str>,
) -> Vec<ExpansionResult> {
    let mut engine = ExpansionEngine::new(Config::parse(config).unwrap()).unwrap();
    if let Some(text) = clipboard {
        engine.set_clipboard_reader(Some(crate::ClipboardReader(std::sync::Arc::new(
            move || Some(text.to_owned()),
        ))));
    }
    let mut results = engine.process(InputEvent::Text(typed.into()));
    results.extend(engine.process(InputEvent::EndOfInput));
    results
}

#[test]
fn env_variables_read_only_allowlisted_names() {
    std::env::set_var("WAYEXPAND_TEST_TICKET_PREFIX", "OPS-");
    let config = "[settings]\ntemplate_env = [\"WAYEXPAND_TEST_TICKET_PREFIX\"]\n\
                  [[expansion]]\ntrigger = \":t\"\nreplacement = \"{{env:WAYEXPAND_TEST_TICKET_PREFIX}}42\"\n";
    assert_eq!(render_first(config, ":t", None)[0].insert, "OPS-42");

    let unlisted = "[[expansion]]\ntrigger = \":t\"\nreplacement = \"{{env:HOME}}\"\n";
    assert!(matches!(
        Config::parse(unlisted),
        Err(crate::ConfigError::InvalidTemplate {
            source: crate::TemplateError::EnvNotAllowed { .. },
            ..
        })
    ));
    let bad_name = "[settings]\ntemplate_env = [\"1BAD\"]\n";
    assert!(matches!(
        Config::parse(bad_name),
        Err(crate::ConfigError::InvalidTemplateEnv { .. })
    ));
}

#[test]
fn safe_mode_policy_can_disable_env_and_clipboard_variables() {
    let config =
        "[organization]\nsafe_mode = true\ndisable_template_env = true\ndisable_clipboard = true\n\
                  [settings]\ntemplate_env = [\"USER\"]\nallow_clipboard = true\n\
                  [[expansion]]\ntrigger = \":e\"\nreplacement = \"{{env:USER}}\"\n\
                  [[expansion]]\ntrigger = \":c\"\nreplacement = \"{{clipboard}}\"\n";
    // Blocked variables fail closed: the snippet does not expand.
    assert!(render_first(config, ":e", None).is_empty());
    assert!(render_first(config, ":c", Some("secret")).is_empty());
}

#[test]
fn snippet_includes_render_static_snippets_and_reject_cycles() {
    let config = "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"Best, Sam\"\n\
                  [[expansion]]\ntrigger = \":reply\"\nreplacement = \"Thanks!{{newline}}{{snippet::sig}}\"\n";
    assert_eq!(
        render_first(config, ":reply", None)[0].insert,
        "Thanks!\nBest, Sam"
    );

    let cycle = "[[expansion]]\ntrigger = \":a\"\nreplacement = \"{{snippet::b}}\"\n\
                 [[expansion]]\ntrigger = \":b\"\nreplacement = \"{{snippet::a}}\"\n";
    assert!(matches!(
        Config::parse(cycle),
        Err(crate::ConfigError::InvalidTemplate {
            source: crate::TemplateError::IncludeTooDeep,
            ..
        })
    ));
    let command = "[[expansion]]\ntrigger = \":cmd\"\nreplacement = \"\"\n[expansion.command]\nprogram = \"/bin/true\"\n\
                   [[expansion]]\ntrigger = \":x\"\nreplacement = \"{{snippet::cmd}}\"\n";
    assert!(matches!(
        Config::parse(command),
        Err(crate::ConfigError::InvalidTemplate {
            source: crate::TemplateError::UnknownSnippet,
            ..
        })
    ));
    let cursor = "[[expansion]]\ntrigger = \":a\"\nreplacement = \"x{{cursor}}\"\n\
                  [[expansion]]\ntrigger = \":b\"\nreplacement = \"{{snippet::a}}\"\n";
    assert!(matches!(
        Config::parse(cursor),
        Err(crate::ConfigError::InvalidTemplate {
            source: crate::TemplateError::CursorInInclude,
            ..
        })
    ));
}

#[test]
fn clipboard_requires_opt_in_and_fails_closed() {
    let disabled = "[[expansion]]\ntrigger = \":c\"\nreplacement = \"{{clipboard}}\"\n";
    assert!(matches!(
        Config::parse(disabled),
        Err(crate::ConfigError::InvalidTemplate {
            source: crate::TemplateError::ClipboardDisabled,
            ..
        })
    ));
    let enabled = "[settings]\nallow_clipboard = true\n[[expansion]]\ntrigger = \":c\"\nreplacement = \"> {{clipboard}}\"\n";
    assert_eq!(
        render_first(enabled, ":c", Some("quoted"))[0].insert,
        "> quoted"
    );
    // No reader (or an unreadable clipboard) means no expansion.
    assert!(render_first(enabled, ":c", None).is_empty());
}

#[test]
fn applied_expansions_produce_usage_events_by_snippet_id() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":sig\"\naliases = [\":s\"]\nreplacement = \"Best regards\"\n",
    )
    .unwrap();
    let id = config.expansion[0].id.clone();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let mut results = engine.process(InputEvent::Text(":sig".into()));
    results.extend(engine.process(InputEvent::EndOfInput));
    engine.commit_applied_expansion(&results[0]);
    let events = engine.drain_usage_events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].snippet_id, id);
    assert_eq!(events[0].typed_chars, 4);
    assert_eq!(events[0].inserted_chars, 12);
    assert!(engine.drain_usage_events().is_empty());
}

#[test]
fn bounded_usage_event_buffer_reports_evictions() {
    let config =
        Config::parse("[[expansion]]\ntrigger = \":sig\"\nreplacement = \"Best regards\"\n")
            .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let result = ExpansionResult {
        snippet_id: "usage-buffer-test".into(),
        trigger: ":sig".into(),
        matched_text: ":sig".into(),
        insert: "Best regards".into(),
        reinsert_after: None,
        cursor_offset: None,
        command_backed: false,
        undoable: false,
        folded_suffix_chars: 0,
        reservation: None,
    };
    for _ in 0..=1024 {
        engine.commit_applied_expansion(&result);
    }
    assert_eq!(engine.drain_usage_events().len(), 1024);
    assert_eq!(engine.take_dropped_usage_event_count(), 1);
    assert_eq!(engine.take_dropped_usage_event_count(), 0);
}

#[test]
fn usage_attribution_follows_the_matched_enabled_snippet() {
    let config = Config::parse(
        "[[expansion]]\nid = \"00000000-0000-4000-8000-00000000000a\"\ntrigger = \";test\"\nenabled = false\nreplacement = \"old\"\n\n[[expansion]]\nid = \"00000000-0000-4000-8000-00000000000b\"\ntrigger = \";test\"\nenabled = true\nreplacement = \"new\"\n",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let results = engine.process(InputEvent::Text(";test".into()));
    assert_eq!(results.len(), 1);
    engine.commit_applied_expansion(&results[0]);

    let events = engine.drain_usage_events();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].snippet_id, "00000000-0000-4000-8000-00000000000b");
}

#[test]
fn usage_recording_can_be_turned_off() {
    let config = Config::parse(
        "[settings]\nusage_stats = false\n[[expansion]]\ntrigger = \":sig\"\nreplacement = \"x\"\n",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let results = engine.process(InputEvent::Text(":sig".into()));
    engine.commit_applied_expansion(&results[0]);
    assert!(engine.drain_usage_events().is_empty());
}

#[test]
fn usage_report_counts_savings_unused_snippets_and_risky_triggers() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"Best regards\"\n\
         [[expansion]]\ntrigger = \":old\"\nreplacement = \"x\"\n\
         [[expansion]]\ntrigger = \"btw\"\nreplacement = \"by the way\"\n",
    )
    .unwrap();
    let now = 1_700_000_000;
    let mut stats = crate::UsageStats::default();
    for _ in 0..3 {
        stats.record(&crate::UsageEvent {
            snippet_id: config.expansion[0].id.clone(),
            typed_chars: 4,
            inserted_chars: 12,
            unix_timestamp: now,
        });
    }
    stats.record(&crate::UsageEvent {
        snippet_id: config.expansion[1].id.clone(),
        typed_chars: 4,
        inserted_chars: 1,
        unix_timestamp: now - 200 * 86_400,
    });
    let report = stats.report(&config, now, 30);
    assert_eq!(report.expansions, 3);
    // 3 × (12 − 4); the old snippet saved nothing.
    assert_eq!(report.keystrokes_avoided, 24);
    assert_eq!(report.top[0].trigger, ":sig");
    assert_eq!(report.top[0].count, 3);
    assert!(report.unused_90_days.contains(&":old".to_owned()));
    assert!(report.unused_90_days.contains(&"btw".to_owned()));
    assert!(report
        .trigger_risks
        .iter()
        .any(|risk| risk.trigger == "btw" && risk.reason.contains("immediate mode")));
    assert!(!report
        .trigger_risks
        .iter()
        .any(|risk| risk.trigger == ":sig"));
}

#[test]
fn usage_report_saturates_daily_expansion_totals() {
    let config =
        Config::parse("[[expansion]]\ntrigger = \":sig\"\nreplacement = \"Best regards\"\n")
            .unwrap();
    let mut stats = crate::UsageStats::default();
    // A valid statistics file may contain saturated counters. Reporting must
    // remain safe even when several recent daily buckets exceed u64 together.
    stats.daily.insert("2023-11-13".into(), u64::MAX);
    stats.daily.insert("2023-11-14".into(), 1);

    let report = stats.report(&config, 1_700_000_000, 30);

    assert_eq!(report.expansions, u64::MAX);
}

#[test]
fn usage_stats_round_trip_through_a_private_file() {
    use std::os::unix::fs::PermissionsExt;
    let directory = crate::short_temp_dir().join(format!("wayexpand-usage-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let path = crate::usage_stats_path(&directory.join("expansions.toml"));
    let mut stats = crate::UsageStats::default();
    stats.record(&crate::UsageEvent {
        snippet_id: "id".into(),
        typed_chars: 1,
        inserted_chars: 2,
        unix_timestamp: 86_400,
    });
    stats.save(&path).unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(crate::UsageStats::load(&path).unwrap(), stats);
    assert_eq!(stats.daily["1970-01-02"], 1);
    let _ = std::fs::remove_dir_all(directory);
}

/// Write an executable script without the test process ever holding a
/// writable descriptor on it. Exec fails with ETXTBSY ("Text file busy")
/// while any process has the file open for writing, and a child that
/// another test thread forks inherits every open descriptor until its own
/// exec closes them (close-on-exec acts only at exec). With a descriptor
/// held here, a concurrent spawn anywhere in the test binary could keep the
/// script busy at the moment it is run. A short-lived shell writes it
/// instead; it exits before the script is run, and no other child of this
/// process ever had the file open.
fn write_test_executable(path: &std::path::Path, contents: &str, mode: u32) {
    use std::io::Write as _;
    let mut writer = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("umask 077 && cat >\"$1\" && chmod \"$2\" \"$1\"")
        .arg("write-test-executable")
        .arg(path)
        .arg(format!("{mode:o}"))
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("spawn the script writer");
    writer
        .stdin
        .take()
        .expect("script writer stdin")
        .write_all(contents.as_bytes())
        .expect("write the script");
    let status = writer.wait().expect("wait for the script writer");
    assert!(status.success(), "script writer failed: {status}");
}

static FORM_HELPER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Point the engine at a fake form helper script for the life of the guard.
struct FakeFormHelper {
    _guard: std::sync::MutexGuard<'static, ()>,
    path: std::path::PathBuf,
}

impl FakeFormHelper {
    fn new(name: &str, script: &str) -> Self {
        let guard = FORM_HELPER_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let path = crate::short_temp_dir().join(format!(
            "wayexpand-form-helper-{name}-{}",
            std::process::id()
        ));
        write_test_executable(&path, &format!("#!/bin/sh\n{script}\n"), 0o700);
        std::env::set_var("WAYEXPAND_FORM_HELPER", &path);
        Self {
            _guard: guard,
            path,
        }
    }
}

impl Drop for FakeFormHelper {
    fn drop(&mut self) {
        std::env::remove_var("WAYEXPAND_FORM_HELPER");
        let _ = std::fs::remove_file(&self.path);
    }
}

const FORM_CONFIG: &str = r#"
[[expansion]]
trigger = ":tk"
replacement = "Hi {{field:name}}, ticket {{field:id=OPS-1}} is {{choice:Open|Resolved}}. {{field:name}}{{cursor}}!"
"#;

fn queue_form(engine: &mut ExpansionEngine) {
    engine.set_form_replacement_guarantee(crate::ReplacementGuarantee::VerifiedSurroundingText);
    engine.set_current_window(Some(crate::WindowContext {
        app_id: Some("org.example.Mail".into()),
        title: Some("Inbox".into()),
        instance_id: Some("toplevel-mail-1".into()),
    }));
    let pending = engine.process_deferred(InputEvent::Text(":tk".into()));
    assert_eq!(pending.len(), 1);
    let dispatch = engine
        .dispatch_pending_with_policy(pending.into_iter().next().unwrap(), 0)
        .unwrap();
    assert_eq!(dispatch, PendingExpansionDispatch::Queued);
}

fn wait_for_completion(engine: &mut ExpansionEngine) -> Vec<ExpansionResult> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while engine.is_form_open() {
        let results = engine.drain_completed_commands();
        if !results.is_empty() || !engine.is_form_open() {
            return results;
        }
        assert!(Instant::now() < deadline, "form did not complete");
        thread::sleep(Duration::from_millis(10));
    }
    Vec::new()
}

#[cfg(unix)]
struct FakeFormActionEnvironment {
    _guard: std::sync::MutexGuard<'static, ()>,
    directory: std::path::PathBuf,
    previous_helper: Option<std::ffi::OsString>,
    previous_socket: Option<std::ffi::OsString>,
}

#[cfg(unix)]
impl FakeFormActionEnvironment {
    fn new(directory: std::path::PathBuf, socket: &std::path::Path) -> Self {
        let guard = FORM_HELPER_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let helper = directory.join("form-helper");
        write_test_executable(
            &helper,
            "#!/bin/sh\nprintf '%s' '{\"choice:environment\":\"staging\",\"field:namespace\":\"default\"}'\n",
            0o700,
        );
        let previous_helper = std::env::var_os("WAYEXPAND_FORM_HELPER");
        let previous_socket = std::env::var_os("WAYEXPAND_ACTION_BROKER_SOCKET");
        std::env::set_var("WAYEXPAND_FORM_HELPER", &helper);
        std::env::set_var("WAYEXPAND_ACTION_BROKER_SOCKET", socket);
        Self {
            _guard: guard,
            directory,
            previous_helper,
            previous_socket,
        }
    }
}

#[cfg(unix)]
impl Drop for FakeFormActionEnvironment {
    fn drop(&mut self) {
        match self.previous_helper.take() {
            Some(value) => std::env::set_var("WAYEXPAND_FORM_HELPER", value),
            None => std::env::remove_var("WAYEXPAND_FORM_HELPER"),
        }
        match self.previous_socket.take() {
            Some(value) => std::env::set_var("WAYEXPAND_ACTION_BROKER_SOCKET", value),
            None => std::env::remove_var("WAYEXPAND_ACTION_BROKER_SOCKET"),
        }
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

#[test]
fn a_submitted_form_renders_its_values_and_suspends_capture_meanwhile() {
    let _helper = FakeFormHelper::new(
        "submit",
        r#"sleep 0.2; printf '{"field:name":"Ada","field:id":"OPS-7","choice:Open|Resolved":"Resolved"}'"#,
    );
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    assert!(engine.enable_async_commands());
    queue_form(&mut engine);
    assert!(engine.is_form_open());
    // Typing in the form window must not expand anything.
    assert!(engine.process(InputEvent::Text(":tk".into())).is_empty());
    let results = wait_for_completion(&mut engine);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].insert, "Hi Ada, ticket OPS-7 is Resolved. Ada!");
    assert_eq!(results[0].matched_text, ":tk");
    assert_eq!(results[0].cursor_offset, Some(1));
    assert!(!engine.is_form_open());
}

/// The host's bounded wait for a form's window starts only once the
/// form's own result arrived: while the user is still filling it in, the
/// form is open but its result is not ready.
#[test]
fn a_forms_result_is_ready_only_after_it_arrives() {
    let _helper = FakeFormHelper::new(
        "result-ready",
        r#"sleep 0.4; printf '{"field:name":"Ada","field:id":"OPS-7","choice:Open|Resolved":"Resolved"}'"#,
    );
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    assert!(engine.enable_async_commands());
    queue_form(&mut engine);
    assert!(engine.is_form_open());
    assert!(!engine.form_result_ready(), "still being filled in");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !engine.form_result_ready() {
        assert!(Instant::now() < deadline, "form result never arrived");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(engine.is_form_open(), "not drained yet");
    assert_eq!(wait_for_completion(&mut engine).len(), 1);
    assert!(!engine.form_result_ready(), "drained");
}

/// WX-1231G-10 stress: forms opened one after another on one engine,
/// each submitted, cancelled, killed or answered with no or malformed
/// output. Every
/// outcome must wake the host (no lost wakeup: a context parked behind the
/// form relies on it), be marked ready before it is drained, and leave the
/// engine with no form open and nothing ready, so the next form opens and
/// nothing stays parked.
#[test]
fn every_form_outcome_wakes_the_host_and_resets() {
    // Removed even when an assertion fails.
    struct Directory(std::path::PathBuf);
    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let directory = Directory(crate::short_temp_dir().join(format!(
        "wayexpand-form-stress-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )));
    std::fs::create_dir(&directory.0).unwrap();
    let mode = directory.0.join("mode");
    let _helper = FakeFormHelper::new(
        "stress",
        &format!(
            r#"sleep 0.02; case "$(cat '{}')" in
submit) printf '{{"field:name":"Ada","field:id":"OPS-7","choice:Open|Resolved":"Open"}}' ;;
cancel) exit 1 ;;
killed) kill -9 $$ ;;
empty) ;;
*) printf 'not json' ;;
esac"#,
            mode.display()
        ),
    );
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    assert!(engine.enable_async_commands());
    let wakeups = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&wakeups);
    engine.set_completion_notifier(Some(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    })));
    for cycle in 0..30 {
        let outcome = ["submit", "cancel", "malformed", "killed", "empty"][cycle % 5];
        std::fs::write(&mode, outcome).unwrap();
        let before = wakeups.load(Ordering::SeqCst);
        queue_form(&mut engine);
        assert!(engine.is_form_open(), "{cycle}");
        let deadline = Instant::now() + Duration::from_secs(5);
        while wakeups.load(Ordering::SeqCst) == before {
            assert!(Instant::now() < deadline, "{cycle} {outcome}: no wakeup");
            thread::sleep(Duration::from_millis(2));
        }
        assert!(
            engine.form_result_ready(),
            "{cycle} {outcome}: woken before ready"
        );
        let results = engine.drain_completed_commands();
        assert_eq!(
            results.len(),
            usize::from(outcome == "submit"),
            "{cycle} {outcome}"
        );
        assert!(!engine.is_form_open(), "{cycle} {outcome}: form left open");
        assert!(
            !engine.form_result_ready(),
            "{cycle} {outcome}: ready left set"
        );
    }
}

#[test]
fn a_cancelled_form_leaves_the_trigger_alone() {
    let _helper = FakeFormHelper::new("cancel", "exit 1");
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    assert!(engine.enable_async_commands());
    queue_form(&mut engine);
    assert!(wait_for_completion(&mut engine).is_empty());
    assert!(!engine.is_form_open());
}

#[test]
fn cancelling_a_form_does_not_wait_for_a_descendant_holding_stdout() {
    let _helper = FakeFormHelper::new(
        "descendant-stdout",
        r#"sleep 30 & while :; do sleep 1; done"#,
    );
    let fields = crate::form_fields("{{field:name}}").unwrap();
    let shutdown = std::sync::Arc::new(AtomicBool::new(false));
    let worker_shutdown = std::sync::Arc::clone(&shutdown);
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || {
        let result =
            super::command_runtime::run_form_helper("Test", &fields, worker_shutdown.as_ref());
        sender.send(result).unwrap();
    });

    thread::sleep(Duration::from_millis(100));
    shutdown.store(true, Ordering::Release);
    let result = receiver
        .recv_timeout(Duration::from_secs(2))
        .expect("form cancellation should not wait for inherited stdout");
    assert!(matches!(result, Err(CommandError::StaleInput)));
    worker.join().unwrap();
}

#[test]
fn malformed_form_output_is_reported_as_invalid() {
    let _helper = FakeFormHelper::new("malformed-json", r#"printf '{'"#);
    let fields = crate::form_fields("{{field:name}}").unwrap();
    let shutdown = AtomicBool::new(false);
    let result = super::command_runtime::run_form_helper("Test", &fields, &shutdown);
    assert!(
        matches!(result, Err(CommandError::InvalidFormOutput)),
        "unexpected form helper result: {result:?}"
    );
}

#[test]
fn form_helper_reports_incomplete_output_when_detached_descendant_holds_pipe() {
    // `setsid` escapes the helper's process group, so its inherited stdout
    // stays open after the helper exits. Wait for the detached process to
    // signal that it started before letting the helper exit; otherwise a
    // heavily scheduled runner can finish the helper before `setsid` starts,
    // turning this into a malformed-JSON test instead of a pipe-lifetime test.
    let marker = crate::short_temp_dir().join(format!(
        "wayexpand-form-pipe-holder-started-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&marker);
    let marker = marker.display().to_string();
    let _helper = FakeFormHelper::new(
        "detached-pipe-holder",
        &format!(
            "printf '{{'; setsid sh -c 'touch {marker}; exec sleep 0.5' & \
             i=0; while [ ! -e {marker} ] && [ $i -lt 100 ]; do \
             sleep 0.01; i=$((i + 1)); done"
        ),
    );
    let fields = crate::form_fields("{{field:name}}").unwrap();
    let shutdown = AtomicBool::new(false);
    let started = Instant::now();
    let result = super::command_runtime::run_form_helper("Test", &fields, &shutdown);
    assert!(
        matches!(result, Err(CommandError::IncompleteFormOutput)),
        "unexpected form helper result: {result:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "form helper waited too long for a detached stdout holder"
    );
    let _ = std::fs::remove_file(marker);
}

#[test]
fn a_form_result_is_dropped_when_focus_moved_to_another_app() {
    let _helper = FakeFormHelper::new(
        "moved",
        r#"sleep 0.2; printf '{"field:name":"Ada","field:id":"x","choice:Open|Resolved":"Open"}'"#,
    );
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    assert!(engine.enable_async_commands());
    engine.process(InputEvent::WindowChanged(Some(crate::WindowContext {
        app_id: Some("org.example.Mail".into()),
        title: None,
        instance_id: Some("toplevel-mail-1".into()),
    })));
    queue_form(&mut engine);
    engine.process(InputEvent::WindowChanged(Some(crate::WindowContext {
        app_id: Some("org.example.Chat".into()),
        title: None,
        instance_id: Some("toplevel-chat-1".into()),
    })));
    assert!(wait_for_completion(&mut engine).is_empty());
}

#[test]
fn a_form_result_is_dropped_when_focus_moves_to_another_window_of_the_same_app() {
    let _helper = FakeFormHelper::new(
        "same-app-different-window",
        r#"sleep 0.2; printf '{"field:name":"Ada","field:id":"x","choice:Open|Resolved":"Open"}'"#,
    );
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    assert!(engine.enable_async_commands());
    queue_form(&mut engine);
    engine.process(InputEvent::WindowChanged(Some(crate::WindowContext {
        app_id: Some("org.example.Mail".into()),
        title: Some("Another mailbox window".into()),
        instance_id: Some("toplevel-mail-2".into()),
    })));
    assert!(wait_for_completion(&mut engine).is_empty());
}

/// A form helper that blocks until the test creates `release`, so a test
/// can change engine state while the form is provably still open.
fn barrier_form_helper(name: &str, output: &str) -> (FakeFormHelper, std::path::PathBuf) {
    let release = crate::short_temp_dir().join(format!(
        "wayexpand-form-release-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&release);
    let helper = FakeFormHelper::new(
        name,
        &format!(
            "i=0; while [ ! -e '{}' ] && [ $i -lt 500 ]; do sleep 0.01; i=$((i + 1)); done; \
             printf '%s' '{output}'",
            release.display()
        ),
    );
    (helper, release)
}

const FORM_VALUES: &str = r#"{"field:name":"Ada","field:id":"x","choice:Open|Resolved":"Open"}"#;

fn mail_window(instance: &str) -> Option<crate::WindowContext> {
    Some(crate::WindowContext {
        app_id: Some("org.example.Mail".into()),
        title: Some("Inbox".into()),
        instance_id: Some(instance.into()),
    })
}

#[test]
fn a_form_survives_its_own_focus_excursion_and_returns_to_its_window() {
    let (_helper, release) = barrier_form_helper("excursion", FORM_VALUES);
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    assert!(engine.enable_async_commands());
    queue_form(&mut engine);
    engine.process(InputEvent::WindowChanged(Some(crate::WindowContext {
        app_id: Some("io.github.wayexpand.Form".into()),
        title: Some(":tk".into()),
        instance_id: Some("form-window".into()),
    })));
    engine.process(InputEvent::WindowChanged(mail_window("toplevel-mail-1")));
    std::fs::write(&release, b"").unwrap();
    let results = wait_for_completion(&mut engine);
    let _ = std::fs::remove_file(&release);
    assert_eq!(
        results.len(),
        1,
        "the expected form excursion must still insert"
    );
}

/// An internal pause (profile routing during the form's own focus
/// excursion) does not revoke the form; only the user's pause does.
#[test]
fn a_routing_pause_during_a_form_excursion_keeps_the_form() {
    let (_helper, release) = barrier_form_helper("routing-pause", FORM_VALUES);
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    assert!(engine.enable_async_commands());
    queue_form(&mut engine);
    engine.process(InputEvent::WindowChanged(Some(crate::WindowContext {
        app_id: None,
        title: None,
        instance_id: Some("form-window".into()),
    })));
    engine.process(InputEvent::PauseChanged(true));
    engine.process(InputEvent::PauseChanged(false));
    engine.process(InputEvent::WindowChanged(mail_window("toplevel-mail-1")));
    std::fs::write(&release, b"").unwrap();
    let results = wait_for_completion(&mut engine);
    let _ = std::fs::remove_file(&release);
    assert_eq!(results.len(), 1, "a routing pause revoked the form");
}

#[test]
fn a_pause_and_resume_while_a_form_is_open_revokes_it() {
    // WX-1230E-01: resuming, returning to the exact window and then
    // submitting must not make a form opened before the pause valid again.
    for pause_between_window_events in [false, true] {
        let (_helper, release) = barrier_form_helper("pause-resume", FORM_VALUES);
        let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
        assert!(engine.enable_async_commands());
        queue_form(&mut engine);
        if pause_between_window_events {
            engine.process(InputEvent::WindowChanged(Some(crate::WindowContext {
                app_id: Some("io.github.wayexpand.Form".into()),
                title: None,
                instance_id: Some("form-window".into()),
            })));
        }
        engine.revoke_open_forms();
        engine.process(InputEvent::PauseChanged(true));
        engine.process(InputEvent::PauseChanged(false));
        engine.process(InputEvent::WindowChanged(mail_window("toplevel-mail-1")));
        assert!(engine.is_form_open(), "the form itself is still open");
        std::fs::write(&release, b"").unwrap();
        let results = wait_for_completion(&mut engine);
        let _ = std::fs::remove_file(&release);
        assert!(
            results.is_empty(),
            "a revoked form inserted (pause between window events: {pause_between_window_events})"
        );
        assert!(!engine.is_form_open());
        // The matcher recovers: a new form opens and completes normally.
        let (_helper, release) = {
            drop(_helper);
            barrier_form_helper("after-revoke", FORM_VALUES)
        };
        queue_form(&mut engine);
        std::fs::write(&release, b"").unwrap();
        let results = wait_for_completion(&mut engine);
        let _ = std::fs::remove_file(&release);
        assert_eq!(results.len(), 1, "a form opened after resuming inserts");
    }
}

#[cfg(unix)]
#[test]
fn a_revoked_form_never_sends_its_broker_action() {
    // WX-1230E-01: a pause (with or without a resume) while the form is open
    // stops the named action before the broker is contacted.
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::time::{SystemTime, UNIX_EPOCH};

    for resume in [false, true] {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = crate::short_temp_dir().join(format!(
            "wayexpand-form-revoked-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        let socket = directory.join("broker.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let release = directory.join("release");
        let environment = FakeFormActionEnvironment::new(directory.clone(), &socket);
        write_test_executable(
            &directory.join("form-helper"),
            &format!(
                "#!/bin/sh\ni=0; while [ ! -e '{}' ] && [ $i -lt 500 ]; do sleep 0.01; \
                 i=$((i + 1)); done\nprintf '%s' \
                 '{{\"choice:environment\":\"staging\",\"field:namespace\":\"default\"}}'\n",
                release.display()
            ),
            0o700,
        );
        let config = Config::parse(
            r#"
            [[expansion]]
            trigger = ":pods"
            replacement = "{{choice:environment=staging|production;required}} {{field:namespace=default|required|max=63}}"
            [expansion.command]
            action = "list-pods"
            timeout_ms = 3000
            "#,
        )
        .unwrap();
        let mut engine = ExpansionEngine::new(config).unwrap();
        assert!(engine.enable_async_commands());
        engine.set_form_replacement_guarantee(crate::ReplacementGuarantee::VerifiedSurroundingText);
        engine.set_current_window(Some(WindowContext {
            app_id: Some("org.example.Terminal".into()),
            title: Some("shell".into()),
            instance_id: Some("terminal-window-1".into()),
        }));
        let pending = engine.process_deferred(InputEvent::Text(":pods".into()));
        assert_eq!(
            engine.dispatch_pending_with_policy(pending.into_iter().next().unwrap(), 0),
            Ok(PendingExpansionDispatch::Queued)
        );
        engine.revoke_open_forms();
        engine.process(InputEvent::PauseChanged(true));
        if resume {
            engine.process(InputEvent::PauseChanged(false));
        }
        std::fs::write(&release, b"").unwrap();
        assert!(wait_for_completion(&mut engine).is_empty());
        assert!(
            matches!(listener.accept(), Err(error) if error.kind() == std::io::ErrorKind::WouldBlock),
            "a revoked form contacted the broker (resumed: {resume})"
        );
        drop(environment);
    }
}

#[test]
fn a_form_is_not_opened_when_the_backend_cannot_identify_the_exact_window() {
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    assert!(engine.enable_async_commands());
    engine.set_current_window(Some(crate::WindowContext {
        app_id: Some("org.example.Mail".into()),
        title: Some("Inbox".into()),
        instance_id: None,
    }));
    let pending = engine.process_deferred(InputEvent::Text(":tk".into()));
    assert_eq!(pending.len(), 1);
    let result = engine.dispatch_pending_with_policy(pending.into_iter().next().unwrap(), 0);
    assert_eq!(result, Err(CommandError::WindowIdentityUnavailable));
    assert!(!engine.is_form_open());
}

#[test]
fn a_form_is_not_opened_when_the_route_cannot_verify_the_trigger_at_the_cursor() {
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    assert!(engine.enable_async_commands());
    engine.set_form_replacement_guarantee(crate::ReplacementGuarantee::BestEffort);
    engine.set_current_window(Some(crate::WindowContext {
        app_id: Some("org.example.Mail".into()),
        title: Some("Inbox".into()),
        instance_id: Some("toplevel-mail-1".into()),
    }));
    let pending = engine.process_deferred(InputEvent::Text(":tk".into()));
    assert_eq!(pending.len(), 1);
    let result = engine.dispatch_pending_with_policy(pending.into_iter().next().unwrap(), 0);
    assert_eq!(result, Err(CommandError::FormTargetUnverifiable));
    assert!(!engine.is_form_open());
}

#[test]
fn form_explanation_matches_the_route_gate_used_by_dispatch() {
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    engine.set_current_window(Some(crate::WindowContext {
        app_id: Some("org.example.Mail".into()),
        title: Some("Inbox".into()),
        instance_id: Some("toplevel-mail-1".into()),
    }));

    let unknown = engine.explain(":tk", "libei");
    assert_eq!(
        unknown.suppressed_by().map(|check| check.name),
        Some("replacement assurance"),
        "{}",
        unknown.render_text()
    );
    assert!(unknown
        .suppressed_by()
        .unwrap()
        .detail
        .contains("no connected route"));

    engine.set_form_replacement_guarantee(crate::ReplacementGuarantee::BestEffort);
    let blocked = engine.explain(":tk", "libei");
    assert_eq!(
        blocked.suppressed_by().map(|check| check.name),
        Some("replacement assurance"),
        "{}",
        blocked.render_text()
    );
    assert!(blocked
        .suppressed_by()
        .unwrap()
        .detail
        .contains("form will not open"));

    engine.set_form_replacement_guarantee(crate::ReplacementGuarantee::VerifiedSurroundingText);
    let allowed = engine.explain(":tk", "input-method-v2");
    assert!(allowed.would_expand(), "{}", allowed.render_text());
}

#[test]
fn a_form_result_is_dropped_when_the_route_loses_cursor_verification() {
    let _helper = FakeFormHelper::new(
        "route-downgraded",
        r#"sleep 0.2; printf '{"field:name":"Ada","field:id":"x","choice:Open|Resolved":"Open"}'"#,
    );
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    assert!(engine.enable_async_commands());
    queue_form(&mut engine);
    // Focus returns to the exact origin window, but the caret may have been
    // moved there; a best-effort route would erase at the new position.
    engine.set_form_replacement_guarantee(crate::ReplacementGuarantee::BestEffort);
    assert!(wait_for_completion(&mut engine).is_empty());
    assert!(!engine.is_form_open());
}

#[test]
fn a_form_is_not_opened_with_an_unbounded_window_identity() {
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    assert!(engine.enable_async_commands());
    engine.set_current_window(Some(crate::WindowContext {
        app_id: Some("org.example.Mail".into()),
        title: Some("Inbox".into()),
        instance_id: Some("x".repeat(MAX_WINDOW_INSTANCE_ID_BYTES + 1)),
    }));
    let pending = engine.process_deferred(InputEvent::Text(":tk".into()));
    assert_eq!(pending.len(), 1);
    let result = engine.dispatch_pending_with_policy(pending.into_iter().next().unwrap(), 0);
    assert_eq!(result, Err(CommandError::WindowIdentityUnavailable));
    assert!(!engine.is_form_open());
}

#[test]
fn form_values_outside_a_choice_are_rejected() {
    let _helper = FakeFormHelper::new(
        "bad-choice",
        r#"printf '{"field:name":"Ada","field:id":"x","choice:Open|Resolved":"Deleted"}'"#,
    );
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    assert!(engine.enable_async_commands());
    queue_form(&mut engine);
    assert!(wait_for_completion(&mut engine).is_empty());
    assert!(engine
        .drain_command_failures()
        .contains(&CommandErrorKind::InvalidFormOutput));
}

#[test]
fn form_fields_are_parsed_and_validated() {
    let fields =
        crate::form_fields("{{field:name}} {{prompt:name}} {{field:id=OPS-1}} {{choice:A|B}}")
            .unwrap();
    assert_eq!(fields.len(), 3, "{fields:?}");
    assert!(matches!(
        &fields[1].kind,
        crate::FormFieldKind::Text { default } if default == "OPS-1"
    ));
    assert!(crate::form_fields("{{choice:only}}").is_err());
    // A synchronous match never types raw field markers.
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    assert!(engine.process(InputEvent::Text(":tk".into())).is_empty());
    // Arbitrary direct commands cannot receive form values.
    assert!(Config::parse(
        "[[expansion]]\ntrigger = \":x\"\nreplacement = \"{{field:a}}\"\n[expansion.command]\nprogram = \"/bin/true\"\n"
    )
    .is_err());
    // Named broker actions may receive values after form validation. The
    // broker's independent parameter schema remains authoritative.
    assert!(Config::parse(
        r#"[[expansion]]
trigger = ":lookup"
replacement = "{{field:namespace=default|required|max=63}}"
[expansion.command]
action = "pod-list"
"#
    )
    .is_ok());
}

#[test]
fn matched_forms_reuse_the_validated_field_definitions() {
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    let validated_template = Arc::clone(&engine.validated.compiled_expansions[0].replacement);
    let validated_fields = engine.validated.form_fields[0]
        .as_ref()
        .expect("the validated snippet contains form fields")
        .clone();
    assert_eq!(validated_fields.len(), 3);

    let pending = engine.process_deferred(InputEvent::Text(":tk".into()));
    assert_eq!(pending.len(), 1);
    assert!(pending[0].template_text.is_empty());
    assert!(Arc::ptr_eq(
        pending[0].form_template.as_ref().unwrap(),
        &validated_template
    ));
    let matched_fields = pending[0]
        .form
        .as_ref()
        .expect("the trigger match retains its form definition");
    assert!(Arc::ptr_eq(&validated_fields, matched_fields));
}

#[test]
fn expansions_render_from_templates_compiled_at_validation() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ";hi"
        replacement = "Hello {{username}}<{{cursor}}>"
        [[expansion]]
        trigger = ";cmd"
        replacement = ""
        [expansion.command]
        program = "/bin/true"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let compiled = &engine.validated.compiled_templates;
    assert!(
        compiled[0].is_some(),
        "a plain replacement is compiled once"
    );
    assert!(
        compiled[1].is_none(),
        "a command's replacement is not a template"
    );
    let expected = compiled[0]
        .as_ref()
        .unwrap()
        .render_with_cursor(&engine.template_context())
        .unwrap();

    let results = engine.process(InputEvent::Text(";hi".into()));
    assert_eq!(results.len(), 1);
    assert_eq!(
        (results[0].insert.to_string(), results[0].cursor_offset),
        expected
    );
    assert_eq!(results[0].cursor_offset, Some(1));
    let (rendered, cursor_offset) = engine.render_replacement(0).unwrap();
    assert_eq!(
        (rendered.as_str(), cursor_offset),
        (expected.0.as_str(), expected.1)
    );
}

#[cfg(unix)]
#[test]
fn form_values_are_sent_to_the_named_broker_action_and_its_result_inserts() {
    use std::io::{BufRead, Write};
    use std::os::unix::net::UnixListener;
    use std::time::{SystemTime, UNIX_EPOCH};

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = crate::short_temp_dir().join(format!(
        "wayexpand-form-action-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir(&directory).unwrap();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.join("broker.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let broker = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request_line = String::new();
        std::io::BufReader::new(&stream)
            .read_line(&mut request_line)
            .unwrap();
        let request: wayexpand_broker_client::ActionRequest =
            serde_json::from_str(&request_line).unwrap();
        let response = wayexpand_broker_client::ActionResponse::Success(
            wayexpand_broker_client::ActionOutput {
                exit_code: 0,
                stdout: "pod-a\npod-b".into(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                duration_ms: 2,
            },
        );
        stream
            .write_all(&serde_json::to_vec(&response).unwrap())
            .unwrap();
        stream.write_all(b"\n").unwrap();
        request
    });
    let _environment = FakeFormActionEnvironment::new(directory.clone(), &socket);
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":pods"
        replacement = "{{choice:environment=staging|production;required}} {{field:namespace=default|required|max=63}}"
        [expansion.command]
        action = "list-pods"
        timeout_ms = 3000
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert!(engine.enable_async_commands());
    engine.set_form_replacement_guarantee(crate::ReplacementGuarantee::VerifiedSurroundingText);
    engine.set_current_window(Some(WindowContext {
        app_id: Some("org.example.Terminal".into()),
        title: Some("shell".into()),
        instance_id: Some("terminal-window-1".into()),
    }));
    let pending = engine.process_deferred(InputEvent::Text(":pods".into()));
    assert_eq!(pending.len(), 1);
    assert_eq!(
        engine.dispatch_pending_with_policy(pending.into_iter().next().unwrap(), 0),
        Ok(PendingExpansionDispatch::Queued)
    );
    let output = wait_for_completion(&mut engine);
    assert_eq!(output.len(), 1);
    assert_eq!(output[0].insert, "pod-a\npod-b");
    let request = broker.join().unwrap();
    assert_eq!(request.action_id, "list-pods");
    assert_eq!(request.parameters.get("environment").unwrap(), "staging");
    assert_eq!(request.parameters.get("namespace").unwrap(), "default");
    drop(_environment);
}

#[cfg(unix)]
#[test]
fn named_hotkey_action_is_sent_to_broker_without_capturing_output() {
    use std::io::{BufRead, Write};
    use std::os::unix::net::UnixListener;
    use std::time::{SystemTime, UNIX_EPOCH};

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = crate::short_temp_dir().join(format!(
        "wayexpand-hotkey-action-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir(&directory).unwrap();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.join("broker.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let broker = thread::spawn(move || {
        (0..2)
            .map(|_| {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request_line = String::new();
                std::io::BufReader::new(&stream)
                    .read_line(&mut request_line)
                    .unwrap();
                let request: wayexpand_broker_client::ActionRequest =
                    serde_json::from_str(&request_line).unwrap();
                let response = wayexpand_broker_client::ActionResponse::Success(
                    wayexpand_broker_client::ActionOutput {
                        exit_code: 0,
                        stdout: "must not be captured".into(),
                        stderr: String::new(),
                        stdout_truncated: false,
                        stderr_truncated: false,
                        duration_ms: 1,
                    },
                );
                stream
                    .write_all(&serde_json::to_vec(&response).unwrap())
                    .unwrap();
                stream.write_all(b"\n").unwrap();
                request
            })
            .collect::<Vec<_>>()
    });
    let _environment = FakeFormActionEnvironment::new(directory, &socket);
    let config = Config::parse(
        r#"
        [[hotkey]]
        chord = "Ctrl+Alt+L"
        command = { action = "approved-list", timeout_ms = 1000 }
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert!(engine.enable_async_commands());
    let action = engine
        .process_key(&KeyChord::parse("Ctrl+Alt+L").unwrap())
        .pop()
        .unwrap();

    engine.execute_hotkey(&action).unwrap();
    engine.queue_hotkey(&action).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some((_, result)) = engine.drain_completed_hotkeys().pop() {
            assert!(result.is_ok());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "broker-backed hotkey did not finish"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let requests = broker.join().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert_eq!(request.action_id, "approved-list");
        assert!(!request.stdout_capture);
        assert!(!request.inherit_env);
        assert!(request.parameters.is_empty());
    }
    drop(_environment);
}

#[test]
fn conflicting_repeated_form_field_rules_fail_configuration_validation() {
    let config = r#"
        [[expansion]]
        trigger = ":ambiguous"
        replacement = "{{field:name|min=2}} {{field:name|min=3}}"
    "#;
    let error = Config::parse(config).expect_err("conflicting field rules must fail validation");
    assert!(error.to_string().contains("template"));
}

#[test]
fn explain_describes_form_snippets_instead_of_failing_to_render() {
    let mut engine = ExpansionEngine::new(Config::parse(FORM_CONFIG).unwrap()).unwrap();
    engine.set_form_replacement_guarantee(crate::ReplacementGuarantee::VerifiedSurroundingText);
    let explanation = engine.explain(":tk", "libei");
    assert!(!explanation.would_expand(), "{}", explanation.render_text());
    assert!(explanation
        .checks
        .iter()
        .any(|check| check.detail.contains("opens a form for name, id, Choice")));
    assert!(explanation.checks.iter().any(|check| {
        check.name == "target identity"
            && check.status == CheckStatus::Fail
            && check.detail.contains("form will not open")
    }));
    assert!(explanation
        .checks
        .iter()
        .any(|check| check.name == "policy"));

    engine.set_current_window(Some(WindowContext {
        app_id: Some("org.example.mail".into()),
        title: Some("Inbox".into()),
        instance_id: Some("toplevel-1".into()),
    }));
    let explanation = engine.explain(":tk", "libei");
    assert!(explanation.would_expand(), "{}", explanation.render_text());
    assert!(explanation.checks.iter().any(|check| {
        check.name == "target identity"
            && check.status == CheckStatus::Pass
            && check.detail.contains("exact original input target")
    }));
}

#[test]
fn snippet_library_shares_one_replacement_across_aliases() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":sig\"\naliases = [\":s1\", \":s2\"]\nreplacement = \"Best, Sam\"\n",
    )
    .unwrap();
    let library = config.includable_snippets();
    assert_eq!(library.len(), 3);
    let canonical = &library[":sig"];
    assert_eq!(&**canonical, "Best, Sam");
    for alias in [":s1", ":s2"] {
        assert!(std::sync::Arc::ptr_eq(canonical, &library[alias]));
    }
}

#[test]
fn engine_renders_with_the_library_it_validated() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":sig\"\naliases = [\":s\"]\nreplacement = \"Best, Sam\"\n\
         [[expansion]]\ntrigger = \":reply\"\nreplacement = \"Thanks!{{snippet::s}}\"\n",
    )
    .unwrap();
    let engine = ExpansionEngine::new(config).unwrap();
    assert_eq!(&*engine.template_base.snippets[":s"], "Best, Sam");
    assert!(std::sync::Arc::ptr_eq(
        &engine.template_base.snippets[":sig"],
        &engine.template_base.snippets[":s"]
    ));
}

#[test]
fn control_explanation_never_resolves_a_slow_clipboard_variable() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    let mut engine = ExpansionEngine::new(
        Config::parse(
            "[settings]\nallow_clipboard = true\n\
             [[expansion]]\ntrigger = ':clip'\nreplacement = '{{clipboard}}'\n",
        )
        .unwrap(),
    )
    .unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let reader_calls = Arc::clone(&reads);
    engine.set_clipboard_reader(Some(crate::ClipboardReader(Arc::new(move || {
        reader_calls.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(250));
        Some("clipboard payload".to_owned())
    }))));

    let started = std::time::Instant::now();
    let explanation = engine.explain_diagnostic(":clip", "test");
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    assert!(started.elapsed() < std::time::Duration::from_millis(100));
    assert!(explanation
        .checks
        .iter()
        .any(|check| check.name == "replacement" && check.detail.contains("not rendered")));
}

fn prefetch_engine(
    config: &str,
) -> (
    ExpansionEngine,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    let mut engine = ExpansionEngine::new(Config::parse(config).unwrap()).unwrap();
    engine.set_clipboard_reader(Some(crate::ClipboardReader(std::sync::Arc::new(|| {
        Some("pasted".into())
    }))));
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&calls);
    engine.set_clipboard_prefetch(Some(crate::ClipboardPrefetch(std::sync::Arc::new(
        move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        },
    ))));
    (engine, calls)
}

fn type_text(engine: &mut ExpansionEngine, text: &str) -> Vec<ExpansionResult> {
    text.chars()
        .flat_map(|character| engine.process(InputEvent::Text(character.to_string())))
        .collect()
}

#[test]
fn engines_from_one_generation_share_immutable_clipboard_trigger_matchers() {
    let config = Config::parse(
        "[settings]\nallow_clipboard = true\n\
         [[expansion]]\ntrigger = \";clip\"\nreplacement = \"{{clipboard}}\"\n",
    )
    .unwrap();
    let validated = Arc::new(config.validate_snapshot().unwrap());
    let first = ExpansionEngine::from_validated(Arc::clone(&validated));
    let second = ExpansionEngine::from_validated(validated);

    assert!(Arc::ptr_eq(
        first.clipboard_triggers.as_ref().unwrap(),
        second.clipboard_triggers.as_ref().unwrap(),
    ));
}

#[test]
fn clipboard_prefetch_fires_once_when_only_a_clipboard_trigger_can_follow() {
    let (mut engine, calls) = prefetch_engine(
        "[settings]\nallow_clipboard = true\n\
         [[expansion]]\ntrigger = \":clip\"\nreplacement = \"> {{clipboard}}\"\n\
         [[expansion]]\ntrigger = \":cat\"\nreplacement = \"meow\"\n",
    );
    let seen =
        |calls: &std::sync::atomic::AtomicUsize| calls.load(std::sync::atomic::Ordering::SeqCst);
    type_text(&mut engine, ":c");
    assert_eq!(seen(&calls), 0, "':c' could still become ':cat'");
    type_text(&mut engine, "l");
    assert_eq!(seen(&calls), 1, "':cl' can only become ':clip'");
    let results = type_text(&mut engine, "ip");
    assert_eq!(seen(&calls), 1, "one prefetch per typed prefix");
    assert_eq!(results.last().unwrap().insert, "> pasted");

    // Typing an unrelated word or another trigger never prefetches.
    type_text(&mut engine, " hello :cat");
    assert_eq!(seen(&calls), 1);
}

#[test]
fn clipboard_prefetch_includes_transitive_snippet_dependencies() {
    let (mut engine, calls) = prefetch_engine(
        r#"
        [settings]
        allow_clipboard = true
        [[expansion]]
        trigger = ";clip"
        replacement = "{{clipboard}}"
        [[expansion]]
        trigger = ";quoted"
        replacement = "\"{{snippet:;clip}}\""
        "#,
    );
    type_text(&mut engine, ";qu");
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "a trigger whose included snippet reads the clipboard should prefetch"
    );
}

#[test]
fn clipboard_prefetch_needs_a_reader_and_policy_permission() {
    let enabled = "[settings]\nallow_clipboard = true\n\
                   [[expansion]]\ntrigger = \":clip\"\nreplacement = \"{{clipboard}}\"\n";
    let (mut engine, calls) = prefetch_engine(enabled);
    engine.set_clipboard_reader(None);
    type_text(&mut engine, ":cli");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);

    let blocked = "[organization]\nsafe_mode = true\ndisable_clipboard = true\n\
                   [settings]\nallow_clipboard = true\n\
                   [[expansion]]\ntrigger = \":clip\"\nreplacement = \"{{clipboard}}\"\n";
    let (mut engine, calls) = prefetch_engine(blocked);
    type_text(&mut engine, ":cli");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);

    let fresh = "[settings]\nallow_clipboard = true\nclipboard_mode = \"fresh\"\n\
                 [[expansion]]\ntrigger = \":clip\"\nreplacement = \"{{clipboard}}\"\n";
    let (mut engine, calls) = prefetch_engine(fresh);
    type_text(&mut engine, ":cli");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[test]
fn backspacing_into_a_replacement_cannot_resurface_text_typed_before_the_trigger() {
    // Found by the matcher fuzzer. The replacement is not in the matcher
    // buffer, so after "btwtw:btw:" expanded, four Backspaces (deleting
    // "way:" from the document) used to leave the buffer ending in an old
    // "btw", and the next boundary character expanded it, erasing "he ".
    let config = Config::parse(
        "[[expansion]]\ntrigger = \"btw\"\nreplacement = \"by the way\"\nmatch_mode = \"word-boundary\"\n",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    for text in ["b", "t", "w", "t", "w", ":", "b", "t", "w"] {
        assert!(engine.process(InputEvent::Text(text.into())).is_empty());
    }
    assert_eq!(engine.process(InputEvent::Text(":".into())).len(), 1);
    for _ in 0..4 {
        assert!(engine.process(InputEvent::Backspace).is_empty());
    }
    assert!(engine.process(InputEvent::Text("🏽".into())).is_empty());
}

#[test]
fn a_word_boundary_trigger_typed_against_a_replacement_does_not_match() {
    // The document reads "signaturebtw": the trigger is inside a word.
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"signature\"\n\n[[expansion]]\ntrigger = \"btw\"\nreplacement = \"by the way\"\nmatch_mode = \"word-boundary\"\n",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let mut results = Vec::new();
    for character in ":sigbtw ".chars() {
        results.extend(engine.process(InputEvent::Text(character.to_string())));
    }
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].matched_text, ":sig");
    // After a typed boundary (the space above) it matches as usual.
    let results = ["b", "t", "w", " "]
        .into_iter()
        .flat_map(|text| engine.process(InputEvent::Text(text.into())))
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].matched_text, "btw");
}

#[test]
fn explain_reports_text_the_output_route_cannot_type() {
    let keysym = crate::InjectorCapabilities {
        insertion_mode: "libei keysym fallback",
        max_text_chars: 1000,
        cursor_reposition: true,
        ..crate::InjectorCapabilities::default()
    };
    // A no-break space pasted into a command: matches, but keystroke
    // typing cannot produce it.
    let engine = explain_engine(
        "[[expansion]]\ntrigger = \";lftp\"\nreplacement = \"lftp -u secretuser\u{00A0}host\"\n",
    );
    let mut explanation = engine.explain(";lftp", "libei");
    assert!(explanation.would_expand());
    engine.explain_output_route(&mut explanation, &keysym);
    let failed = explanation.suppressed_by().unwrap();
    assert_eq!(failed.name, "output route");
    assert!(
        failed
            .detail
            .contains("a no-break space (U+00A0) at character 19"),
        "{}",
        failed.detail
    );
    assert!(!explanation.render_text().contains("secretuser"));

    // Other non-ASCII text is reported without naming the character.
    let engine = explain_engine("[[expansion]]\ntrigger = \";x\"\nreplacement = \"Grüße\"\n");
    let mut explanation = engine.explain(";x", "libei");
    engine.explain_output_route(&mut explanation, &keysym);
    let detail = &explanation.suppressed_by().unwrap().detail;
    assert!(
        detail.contains("a non-ASCII character at character 3"),
        "{detail}"
    );
    assert!(!detail.contains('ü'));

    // A layout-checked route does not refuse it here: whether the active
    // layout reaches each character is decided when the expansion fires.
    let checked = InjectorCapabilities {
        layout_checked_text: true,
        ..keysym
    };
    let mut explanation = engine.explain(";x", "libei");
    engine.explain_output_route(&mut explanation, &checked);
    assert!(explanation.suppressed_by().is_none());
    let route = explanation
        .checks
        .iter()
        .find(|check| check.name == "output route")
        .unwrap();
    assert_eq!(route.status, CheckStatus::Info);
    assert!(
        route.detail.contains("active keyboard layout"),
        "{}",
        route.detail
    );
    assert!(!route.detail.contains('ü'));

    // ASCII passes; a full-Unicode route passes anything; too long fails.
    let engine = explain_engine("[[expansion]]\ntrigger = \";a\"\nreplacement = \"plain\"\n");
    let mut explanation = engine.explain(";a", "libei");
    engine.explain_output_route(&mut explanation, &keysym);
    assert!(explanation.would_expand());
    let short = crate::InjectorCapabilities {
        max_text_chars: 3,
        ..keysym
    };
    let mut explanation = engine.explain(";a", "libei");
    engine.explain_output_route(&mut explanation, &short);
    assert!(explanation
        .suppressed_by()
        .unwrap()
        .detail
        .contains("requires 5 characters"));
    let unicode = crate::InjectorCapabilities {
        full_unicode: true,
        ..keysym
    };
    let engine = explain_engine("[[expansion]]\ntrigger = \";x\"\nreplacement = \"Grüße\"\n");
    let mut explanation = engine.explain(";x", "libei");
    engine.explain_output_route(&mut explanation, &unicode);
    assert!(explanation.would_expand());
}

#[test]
fn each_expansion_renders_new_random_values() {
    let mut engine = explain_engine(
        "[[expansion]]\ntrigger = \":id\"\nreplacement = \"{{uuid}} {{random:hex:8}}\"\n",
    );
    let first = engine
        .process(InputEvent::Text(":id".into()))
        .pop()
        .unwrap();
    let second = engine
        .process(InputEvent::Text(":id".into()))
        .pop()
        .unwrap();
    assert_eq!(first.insert.len(), 36 + 1 + 8);
    assert_ne!(first.insert, second.insert);
}

fn exact_window(app: &str, instance: Option<&str>, title: &str) -> WindowContext {
    WindowContext {
        app_id: Some(app.into()),
        title: Some(title.into()),
        instance_id: instance.map(Into::into),
    }
}

#[test]
fn republished_focus_keeps_a_partly_typed_trigger() {
    // A tracker that cannot connect republishes "no window" on every retry,
    // and an exactly identified window is retitled while the user types.
    // Neither is a focus change, so the trigger typed across it must match.
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":sig"
        replacement = "Regards"
    "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert!(engine.process(InputEvent::Text(":si".into())).is_empty());
    engine.process(InputEvent::WindowChanged(None));
    assert_eq!(
        engine.process(InputEvent::Text("g".into())).len(),
        1,
        "a repeated \"no window\" update reset the trigger"
    );

    let mut engine = ExpansionEngine::new(
        Config::parse(
            r#"
            [[expansion]]
            trigger = ":sig"
            replacement = "Regards"
            app_filter = ["title_contains:draft"]
        "#,
        )
        .unwrap(),
    )
    .unwrap();
    engine.process(InputEvent::WindowChanged(Some(exact_window(
        "org.example.Mail",
        Some("toplevel-1"),
        "Inbox",
    ))));
    assert!(engine.process(InputEvent::Text(":si".into())).is_empty());
    engine.process(InputEvent::WindowChanged(Some(exact_window(
        "org.example.Mail",
        Some("toplevel-1"),
        "Draft - Mail",
    ))));
    assert_eq!(
        engine
            .current_window()
            .and_then(|window| window.title.as_deref()),
        Some("Draft - Mail"),
        "a title-only update must still refresh the title"
    );
    assert_eq!(engine.process(InputEvent::Text("g".into())).len(), 1);
}

#[test]
fn a_same_app_update_without_an_instance_id_still_resets_the_trigger() {
    // Without an instance ID, two windows of one app are indistinguishable,
    // so the update must be treated as a possible focus change.
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":sig"
        replacement = "Regards"
    "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.process(InputEvent::WindowChanged(Some(exact_window(
        "org.example.Mail",
        None,
        "Inbox",
    ))));
    assert!(engine.process(InputEvent::Text(":si".into())).is_empty());
    engine.process(InputEvent::WindowChanged(Some(exact_window(
        "org.example.Mail",
        None,
        "Inbox",
    ))));
    assert!(engine.process(InputEvent::Text("g".into())).is_empty());
}

#[test]
fn a_command_result_survives_a_repeated_no_window_update() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":slow"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "sleep 0.2; printf done"]
        timeout_ms = 5000
    "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.enable_async_commands();
    assert!(engine.process(InputEvent::Text(":slow".into())).is_empty());
    engine.process(InputEvent::WindowChanged(None));
    let deadline = Instant::now() + Duration::from_secs(5);
    let completed = loop {
        let completed = engine.drain_completed_commands();
        if !completed.is_empty() {
            break completed;
        }
        assert!(
            Instant::now() < deadline,
            "the command result was discarded"
        );
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(completed[0].insert, "done");
}

#[test]
fn deferred_command_trigger_is_not_matched_again_by_following_input() {
    // The next event restores a running command's trigger into the buffer
    // as context. Completing it again would start a second command at the
    // new generation whose output erases text the user typed after it.
    let config = r#"
        [[expansion]]
        trigger = ":slow"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "sleep 0.05; printf stale"]
        timeout_ms = 500
    "#;
    for following in [InputEvent::Text("x".into()), InputEvent::EndOfInput] {
        let mut engine = ExpansionEngine::new(Config::parse(config).unwrap()).unwrap();
        engine.enable_async_commands();
        let pending = engine.process_deferred(InputEvent::Text(":slow".into()));
        assert_eq!(pending.len(), 1);
        for result in pending {
            assert!(matches!(
                engine.dispatch_pending_with_policy(result, 0),
                Ok(PendingExpansionDispatch::Queued)
            ));
        }
        assert!(engine.has_deferred_reservations());
        assert!(engine.process_deferred(following).is_empty());
        thread::sleep(Duration::from_millis(150));
        assert!(engine.drain_completed_commands().is_empty());
    }
}

#[test]
fn unreleased_deferred_result_is_not_matched_again_by_following_input() {
    // A static result still being typed by an output worker when the next
    // key arrives must not be produced a second time.
    let config =
        Config::parse("[[expansion]]\ntrigger = \":sig\"\nreplacement = \"signature\"").unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert_eq!(
        engine
            .process_deferred(InputEvent::Text(":sig".into()))
            .len(),
        1
    );
    assert!(engine
        .process_deferred(InputEvent::Text("x".into()))
        .is_empty());
    // The restored trigger stays context: retyping it later still matches.
    assert_eq!(
        engine
            .process_deferred(InputEvent::Text(" :sig".into()))
            .len(),
        1
    );
}

#[test]
fn adjacent_static_triggers_do_not_repeat_while_output_is_pending() {
    // Reproduce the reported sequence: two static snippets are typed back to
    // back, then the delimiter arrives while the second replacement is still
    // being injected. The first trigger must not be replayed as context, and
    // the second one must not fire a second time on the delimiter.
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ".ssl"
        replacement = "Apache rewrite configuration"

        [[expansion]]
        trigger = ".clarity"
        replacement = "ran updates, sent welcome email, setup"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();

    let first = engine.process_deferred(InputEvent::Text(".ssl".into()));
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].trigger.as_ref(), ".ssl");

    let second = engine.process_deferred(InputEvent::Text(".clarity".into()));
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].trigger.as_ref(), ".clarity");

    // The output worker has not released the pending reservation yet.
    // Typing the space must not schedule `.clarity` again.
    assert!(engine
        .process_deferred(InputEvent::Text(" ".into()))
        .is_empty());
}

#[test]
fn failed_command_trigger_is_not_matched_again_by_following_input() {
    // A timed-out command restores its trigger; the next trigger's first
    // character must not complete it again and rerun the command.
    let config = r#"
        [[expansion]]
        trigger = ";hang"
        replacement = ""
        [expansion.command]
        program = "/bin/sh"
        args = ["-c", "sleep 2; printf late"]
        timeout_ms = 50

        [[expansion]]
        trigger = ";zq"
        replacement = "zany quiz"
    "#;
    let mut engine = ExpansionEngine::new(Config::parse(config).unwrap()).unwrap();
    engine.enable_async_commands();
    for result in engine.process_deferred(InputEvent::Text(";hang".into())) {
        assert!(engine.dispatch_pending_with_policy(result, 0).is_ok());
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while engine.has_deferred_reservations() {
        assert!(engine.drain_completed_commands().is_empty());
        assert!(Instant::now() < deadline, "timeout was not reported");
        thread::sleep(Duration::from_millis(10));
    }
    let after = engine.process_deferred(InputEvent::Text(";zq".into()));
    assert_eq!(
        after
            .iter()
            .map(|result| result.trigger.as_ref())
            .collect::<Vec<_>>(),
        [";zq"]
    );
}

fn terminal_scoped_engine() -> ExpansionEngine {
    let config = Config::parse(
        r#"
        [settings]
        terminal_apps = ["Org.KDE.Konsole", "app_id_glob:*kitty*"]

        [[expansion]]
        trigger = ":ty"
        replacement = "Thank you"
    "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_terminal_apps_only(true);
    engine
}

fn focus(engine: &mut ExpansionEngine, app_id: Option<&str>) {
    engine.process(InputEvent::WindowChanged(app_id.map(|app_id| {
        WindowContext {
            app_id: Some(app_id.into()),
            title: Some("org.kde.konsole".into()),
            instance_id: None,
        }
    })));
}

#[test]
fn terminal_apps_only_expands_in_listed_terminals_and_fails_closed_elsewhere() {
    let mut engine = terminal_scoped_engine();
    assert_eq!(engine.terminal_app_count(), 2);
    // No focused window: fail closed.
    assert!(type_text(&mut engine, ":ty").is_empty());
    // Another app, even one whose (editable) title names a terminal.
    focus(&mut engine, Some("org.kde.kate"));
    assert!(type_text(&mut engine, ":ty").is_empty());
    // Exact (case-normalized) and glob matches expand.
    focus(&mut engine, Some("org.kde.konsole"));
    assert_eq!(
        type_text(&mut engine, ":ty").pop().unwrap().insert,
        "Thank you"
    );
    focus(&mut engine, Some("net.kovidgoyal.kitty"));
    assert_eq!(
        type_text(&mut engine, ":ty").pop().unwrap().insert,
        "Thank you"
    );
}

#[test]
fn executable_path_identity_matches_only_explicit_exact_filters() {
    let config = Config::parse(
        r#"[settings]
terminal_apps = ["process_executable_exact:/usr/bin/konsole"]

[[expansion]]
trigger = ":go"
replacement = "runbook"
app_filter = ["process_executable_exact:/usr/bin/konsole"]
"#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_terminal_apps_only(true);

    engine.process(InputEvent::WindowChanged(Some(WindowContext {
        app_id: Some(format!(
            "{}{}",
            crate::PROCESS_EXECUTABLE_APP_ID_PREFIX,
            "/usr/bin/konsole"
        )),
        title: None,
        instance_id: Some("kwin-window-1".into()),
    })));
    assert_eq!(
        type_text(&mut engine, ":go").pop().unwrap().insert,
        "runbook"
    );

    engine.process(InputEvent::WindowChanged(Some(WindowContext {
        app_id: Some(format!(
            "{}{}",
            crate::PROCESS_EXECUTABLE_APP_ID_PREFIX,
            "/usr/bin/other"
        )),
        title: None,
        instance_id: Some("kwin-window-2".into()),
    })));
    assert!(type_text(&mut engine, ":go").is_empty());

    let config = Config::parse(
        r#"[[expansion]]
trigger = ":go"
replacement = "must not match path identity"
app_filter = ["app_id_exact:usr.bin.konsole", "app_id_glob:*"]
"#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.process(InputEvent::WindowChanged(Some(WindowContext {
        app_id: Some(format!(
            "{}{}",
            crate::PROCESS_EXECUTABLE_APP_ID_PREFIX,
            "/usr/bin/konsole"
        )),
        title: None,
        instance_id: Some("kwin-window-3".into()),
    })));
    assert!(type_text(&mut engine, ":go").is_empty());
}

#[test]
fn terminal_scope_accepts_konsole_wm_class_alias() {
    let config = Config::parse(
        r#"[settings]
terminal_apps = ["konsole"]

[[expansion]]
trigger = ":ty"
replacement = "Thank you"
"#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_terminal_apps_only(true);

    // KWin can report the WM_CLASS rather than the desktop-file ID.
    focus(&mut engine, Some("Konsole"));
    assert_eq!(
        type_text(&mut engine, ":ty").pop().unwrap().insert,
        "Thank you"
    );
}

#[test]
fn evdev_app_scope_is_shared_with_the_terminal_companion_route() {
    let config = Config::parse(
        r#"[settings]
raw_capture_apps = ["app_id_exact:org.mozilla.firefox", "app_id_glob:com.google.*"]
raw_capture_fallback_enabled = true

[[expansion]]
trigger = ";;browser"
replacement = "browser fallback"
"#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_terminal_apps_only(true);
    assert_eq!(engine.terminal_app_count(), 2);
    assert!(engine.raw_capture_fallback_enabled());
    assert_eq!(engine.raw_capture_app_count(), 2);

    focus(&mut engine, Some("org.mozilla.firefox"));
    assert_eq!(
        type_text(&mut engine, ";;browser").pop().unwrap().insert,
        "browser fallback"
    );
    focus(&mut engine, Some("com.google.Chrome"));
    assert_eq!(
        type_text(&mut engine, ";;browser").pop().unwrap().insert,
        "browser fallback"
    );
    focus(&mut engine, Some("org.gnome.TextEditor"));
    assert!(type_text(&mut engine, ";;browser").is_empty());
    assert!(!engine.raw_capture_app_owns_focus());
    focus(&mut engine, Some("org.mozilla.firefox"));
    assert!(engine.raw_capture_app_owns_focus());
    assert!(engine.evdev_fallback_owns_focus());
}

#[test]
fn terminal_handoff_is_active_only_when_the_evdev_companion_is_enabled() {
    let enabled = Config::parse(
        r#"[settings]
terminal_apps = ["app_id_exact:org.kde.konsole"]
raw_capture_fallback_enabled = true
"#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(enabled).unwrap();
    focus(&mut engine, Some("org.kde.konsole"));
    assert!(engine.evdev_fallback_owns_focus());

    let disabled = Config::parse(
        r#"[settings]
terminal_apps = ["app_id_exact:org.kde.konsole"]
raw_capture_fallback_enabled = false
"#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(disabled).unwrap();
    focus(&mut engine, Some("org.kde.konsole"));
    assert!(!engine.evdev_fallback_owns_focus());
}

#[test]
fn process_name_scope_is_explicit_and_works_for_terminal_handoff_only() {
    let config = Config::parse(
        r#"[settings]
terminal_apps = ["process_name_exact:konsole"]
raw_capture_apps = ["process_name_exact:konsole"]
raw_capture_fallback_enabled = true
"#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    focus(&mut engine, Some("process-name:konsole"));
    assert!(engine.evdev_fallback_owns_focus());
    assert!(engine.raw_capture_app_owns_focus());

    // The same string under an ordinary app ID cannot match a process-name
    // rule; no fallback identity is inferred from titles or desktop IDs.
    focus(&mut engine, Some("org.kde.konsole"));
    assert!(!engine.evdev_fallback_owns_focus());
    assert!(!engine.raw_capture_app_owns_focus());
}

#[test]
fn disabled_raw_capture_scope_is_not_reported_as_effective() {
    let config = Config::parse(
        r#"[settings]
raw_capture_apps = ["app_id_exact:org.mozilla.firefox"]
raw_capture_fallback_enabled = false
"#,
    )
    .unwrap();
    let engine = ExpansionEngine::new(config).unwrap();

    assert!(!engine.raw_capture_fallback_enabled());
    assert_eq!(engine.raw_capture_app_count(), 0);
}

#[test]
fn terminal_apps_list_alone_does_not_restrict_matching() {
    let mut engine = terminal_scoped_engine();
    engine.set_terminal_apps_only(false);
    focus(&mut engine, Some("org.kde.kate"));
    assert_eq!(
        type_text(&mut engine, ":ty").pop().unwrap().insert,
        "Thank you"
    );
}

#[test]
fn terminal_apps_only_survives_a_configuration_reload() {
    let old_engine = terminal_scoped_engine();
    let mut reloaded = ExpansionEngine::new(
        Config::parse("[[expansion]]\ntrigger = \":ty\"\nreplacement = \"x\"\n").unwrap(),
    )
    .unwrap();
    reloaded.inherit_runtime_state(&old_engine);
    assert!(reloaded.terminal_apps_only());
    // The reloaded config lists no terminals, so nothing expands anywhere.
    focus(&mut reloaded, Some("org.kde.konsole"));
    assert!(type_text(&mut reloaded, ":ty").is_empty());
}

#[test]
fn terminal_apps_must_be_app_ids() {
    for bad in [
        "terminal_apps = [\"title_contains:konsole\"]",
        "terminal_apps = [\"\"]",
        "terminal_apps = [\"unknown_op:konsole\"]",
    ] {
        let error = Config::parse(&format!("[settings]\n{bad}\n")).unwrap_err();
        assert!(
            matches!(error, ConfigError::InvalidTerminalApp { index: 0, .. }),
            "{bad}: {error:?}"
        );
    }
    let too_many = (0..=crate::config::MAX_TERMINAL_APPS)
        .map(|index| format!("\"app{index}\""))
        .collect::<Vec<_>>()
        .join(", ");
    assert!(matches!(
        Config::parse(&format!("[settings]\nterminal_apps = [{too_many}]\n")).unwrap_err(),
        ConfigError::InvalidTerminalApp { .. }
    ));
    assert!(Config::parse("[settings]\nterminal_apps = [\"org.kde.konsole\"]\n").is_ok());
}

#[test]
fn raw_capture_apps_must_be_bounded_app_ids() {
    for bad in [
        "raw_capture_apps = [\"title_contains:Firefox\"]",
        "raw_capture_apps = [\"\"]",
        "raw_capture_apps = [\"unknown_op:Firefox\"]",
    ] {
        let error = Config::parse(&format!("[settings]\n{bad}\n")).unwrap_err();
        assert!(
            matches!(error, ConfigError::InvalidRawCaptureApp { index: 0, .. }),
            "{bad}: {error:?}"
        );
    }
    let too_many = (0..=crate::config::MAX_RAW_CAPTURE_APPS)
        .map(|index| format!("\"app{index}\""))
        .collect::<Vec<_>>()
        .join(", ");
    assert!(matches!(
        Config::parse(&format!("[settings]\nraw_capture_apps = [{too_many}]\n")).unwrap_err(),
        ConfigError::InvalidRawCaptureApp { .. }
    ));
    assert!(Config::parse(
        "[settings]\nraw_capture_apps = [\"app_id_exact:org.mozilla.firefox\"]\n"
    )
    .is_ok());
}

#[test]
fn engines_from_one_validated_generation_share_matcher_but_not_input_state() {
    let config =
        Config::parse("[[expansion]]\ntrigger = ':hello'\nreplacement = 'hello'\n").unwrap();
    let validated = Arc::new(config.validate_snapshot().unwrap());
    let mut first = ExpansionEngine::from_validated(Arc::clone(&validated));
    let second = ExpansionEngine::from_validated(Arc::clone(&validated));

    assert!(Arc::ptr_eq(&first.matcher, &second.matcher));
    assert!(Arc::ptr_eq(
        first.validated_config(),
        second.validated_config()
    ));
    first.process(InputEvent::TextChar('x'));
    assert!(first.buffer.iter().copied().eq(['x']));
    assert!(second.buffer.is_empty());
}

#[test]
fn switched_off_groups_do_not_expand_and_switch_back_on() {
    let library = |disabled: &str| {
        Config::parse(&format!(
            r#"
        [settings]
        disabled_groups = [{disabled}]

        [[expansion]]
        trigger = ";addr"
        replacement = "Work address"
        group = "work"

        [[expansion]]
        trigger = ";x"
        replacement = "ungrouped"
    "#
        ))
        .unwrap()
    };
    let config = library("\"work\"");
    assert!(!config.group_enabled("work"));
    assert!(config.group_enabled(""));
    assert_eq!(config.groups(), vec![("work".to_owned(), 1)]);
    // Not includable while off, either.
    assert!(!config.includable_snippets().contains_key(";addr"));
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert!(type_text(&mut engine, ";addr").is_empty());
    assert_eq!(type_text(&mut engine, " ;x")[0].insert, "ungrouped");
    let explanation = engine.explain(";addr", "unknown");
    assert!(explanation
        .checks
        .iter()
        .any(|check| check.name == "group" && check.status == CheckStatus::Fail));

    let mut engine = ExpansionEngine::new(library("")).unwrap();
    assert_eq!(type_text(&mut engine, ";addr")[0].insert, "Work address");
}

#[test]
fn triggers_stay_unique_across_groups() {
    // Switching a group on must never be able to make a library invalid.
    let error = Config::parse(
        r#"
        [settings]
        disabled_groups = ["home"]
        [[expansion]]
        trigger = ";addr"
        replacement = "Work"
        group = "work"
        [[expansion]]
        trigger = ";addr"
        replacement = "Home"
        group = "home"
    "#,
    )
    .unwrap_err();
    assert!(matches!(error, ConfigError::DuplicateTrigger { .. }));
}

#[test]
fn group_names_are_validated() {
    for (body, expect_group_error) in [
        (
            "[[expansion]]\ntrigger = ';a'\nreplacement = 'x'\ngroup = ' work'\n",
            true,
        ),
        (
            "[[expansion]]\ntrigger = ';a'\nreplacement = 'x'\ngroup = \"a\\tb\"\n",
            true,
        ),
        (
            &format!(
                "[[expansion]]\ntrigger = ';a'\nreplacement = 'x'\ngroup = '{}'\n",
                "g".repeat(crate::limits::MAX_GROUP_CHARS + 1)
            ),
            true,
        ),
        ("[settings]\ndisabled_groups = ['']\n", false),
        ("[settings]\ndisabled_groups = [\"a\\nb\"]\n", false),
    ] {
        let error = Config::parse(body).unwrap_err();
        if expect_group_error {
            assert!(
                matches!(error, ConfigError::InvalidGroup { .. }),
                "{body}: {error:?}"
            );
        } else {
            assert!(
                matches!(error, ConfigError::InvalidDisabledGroups),
                "{body}: {error:?}"
            );
        }
    }
    let too_many: Vec<String> = (0..=crate::limits::MAX_DISABLED_GROUPS)
        .map(|index| format!("'g{index}'"))
        .collect();
    assert!(matches!(
        Config::parse(&format!(
            "[settings]\ndisabled_groups = [{}]\n",
            too_many.join(",")
        )),
        Err(ConfigError::InvalidDisabledGroups)
    ));
}

fn regex_engine(extra: &str) -> ExpansionEngine {
    ExpansionEngine::new(
        Config::parse(&format!(
            r#"
        {extra}
        [[expansion]]
        trigger = ':add(?P<a>\d+)\+(?P<b>\d+)='
        match_mode = "regex"
        replacement = "{{{{capture:a}}}} plus {{{{capture:b}}}}"
    "#
        ))
        .unwrap(),
    )
    .unwrap()
}

#[test]
fn regex_triggers_fire_on_match_with_their_captures() {
    let mut engine = regex_engine("");
    let results = type_text(&mut engine, "see :add12+30=");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].matched_text, ":add12+30=");
    assert_eq!(results[0].insert, "12 plus 30");
    // Captured text is wiped once the replacement has rendered, and the
    // buffer is consumed so the trigger cannot fire twice.
    assert!(engine.regex_captures.is_empty());
    assert!(type_text(&mut engine, "x").is_empty());
}

#[test]
fn regex_triggers_render_captures_on_the_deferred_path() {
    let mut engine = regex_engine("");
    let pending: Vec<_> = ":add1+2="
        .chars()
        .flat_map(|character| engine.process_deferred_char(character))
        .collect();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].matched_text, ":add1+2=");
    assert_eq!(pending[0].template_text, "1 plus 2");
    assert!(engine.regex_captures.is_empty());
}

#[test]
fn literal_triggers_win_and_a_waiting_literal_does_not_block_a_regex() {
    let mut engine = regex_engine(
        r#"
        [[expansion]]
        trigger = ":add1+2="
        replacement = "literal"

        [[expansion]]
        trigger = "+3="
        replacement = "pending literal"
        match_mode = "word-boundary"
    "#,
    );
    assert_eq!(type_text(&mut engine, ":add1+2=")[0].insert, "literal");
    // `+3=` waits for a word boundary; the regex matches now and fires.
    assert_eq!(type_text(&mut engine, " :add1+3=")[0].insert, "1 plus 3");
}

#[test]
fn regex_matches_that_may_begin_in_evicted_text_fail_closed() {
    let mut engine = ExpansionEngine::new(
        Config::parse(
            r#"
        [settings]
        max_buffer_chars = 4
        [[expansion]]
        trigger = 'x+y'
        match_mode = "regex"
        replacement = "matched"
    "#,
        )
        .unwrap(),
    )
    .unwrap();
    // The buffer holds "xxxy", but more x's were typed before it.
    assert!(type_text(&mut engine, "xxxxxy").is_empty());
    // A match that starts inside the buffer is fine.
    assert_eq!(type_text(&mut engine, " xy")[0].matched_text, "xy");
}

#[test]
fn regex_triggers_respect_app_filters_and_fail_closed_without_a_window() {
    let mut engine = ExpansionEngine::new(
        Config::parse(
            r##"
        [[expansion]]
        trigger = ':n(?P<n>\d)'
        match_mode = "regex"
        replacement = "#{{capture:n}}"
        app_filter = ["org.example.editor"]
    "##,
        )
        .unwrap(),
    )
    .unwrap();
    assert!(type_text(&mut engine, ":n1").is_empty());
    engine.process(InputEvent::WindowChanged(Some(WindowContext {
        app_id: Some("org.example.editor".into()),
        title: None,
        instance_id: None,
    })));
    assert_eq!(type_text(&mut engine, ":n2")[0].insert, "#2");
}

#[test]
fn regex_trigger_configurations_are_validated() {
    let invalid = |body: &str| {
        Config::parse(&format!("[[expansion]]\nmatch_mode = \"regex\"\n{body}\n")).unwrap_err()
    };
    for (body, reason) in [
        (
            "trigger = ':a\\d'\nreplacement = 'x'\naliases = [':b']",
            "regex triggers take no aliases",
        ),
        (
            "trigger = ':a\\d'\nreplacement = 'x'\npropagate_case = true",
            "regex triggers do not support propagate_case",
        ),
        (
            "trigger = ':a\\d'\nreplacement = 'x'\n[expansion.command]\nprogram = '/bin/true'",
            "regex triggers cannot run commands",
        ),
        (
            "trigger = ':a\\d'\nreplacement = '{{field:Name}}'",
            "regex triggers cannot open forms",
        ),
        (
            "trigger = 'a*'\nreplacement = 'x'",
            "pattern can match empty text",
        ),
        (
            "trigger = ':a('\nreplacement = 'x'",
            "pattern is not a valid regular expression",
        ),
    ] {
        match invalid(body) {
            ConfigError::InvalidRegexTrigger { reason: got, .. } => assert_eq!(got, reason),
            other => panic!("{body}: {other:?}"),
        }
    }
    assert!(matches!(
        invalid("trigger = ':a(?P<n>\\d)'\nreplacement = '{{capture:m}}'"),
        ConfigError::InvalidTemplate {
            source: crate::TemplateError::UnknownCapture { .. },
            ..
        }
    ));
    // Captures exist only for regex triggers.
    assert!(matches!(
        Config::parse("[[expansion]]\ntrigger = ':a'\nreplacement = '{{capture:n}}'\n")
            .unwrap_err(),
        ConfigError::InvalidTemplate {
            source: crate::TemplateError::UnknownCapture { .. },
            ..
        }
    ));
    // A safe summary never echoes the pattern.
    let error = invalid("trigger = 'secret-pattern('\nreplacement = 'x'");
    assert!(!error.safe_summary().contains("secret-pattern"));

    let too_many: String = (0..=crate::limits::MAX_REGEX_TRIGGERS)
        .map(|index| {
            format!(
                "[[expansion]]\ntrigger = ':r{index}\\d'\nmatch_mode = \"regex\"\nreplacement = 'x'\n"
            )
        })
        .collect();
    assert!(matches!(
        Config::parse(&too_many).unwrap_err(),
        ConfigError::TooManyRegexTriggers { .. }
    ));
}

#[test]
fn regex_triggers_are_not_includable_or_literal() {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ':x\d'
        match_mode = "regex"
        replacement = "regex"
    "#,
    )
    .unwrap();
    assert!(config.includable_snippets().is_empty());
    let mut engine = ExpansionEngine::new(config).unwrap();
    // The pattern's own text is not a literal trigger.
    assert!(type_text(&mut engine, ":x\\d ").is_empty());
}

#[test]
fn regex_matches_shared_by_two_triggers_fail_closed() {
    let mut engine = regex_engine(
        r#"
        [[expansion]]
        trigger = ':add\d+\+3='
        match_mode = "regex"
        replacement = "rival"
    "#,
    );
    assert!(type_text(&mut engine, ":add1+3=").is_empty());
    assert!(engine.regex_captures.is_empty());
    assert_eq!(type_text(&mut engine, " :add1+4=")[0].insert, "1 plus 4");
}

#[test]
fn regex_triggers_in_switched_off_groups_do_not_expand() {
    let library = |disabled: &str| {
        Config::parse(&format!(
            r##"
        [settings]
        disabled_groups = [{disabled}]
        [[expansion]]
        trigger = ':n(?P<n>\d)'
        match_mode = "regex"
        replacement = "#{{{{capture:n}}}}"
        group = "work"
    "##
        ))
        .unwrap()
    };
    let mut engine = ExpansionEngine::new(library("\"work\"")).unwrap();
    assert!(type_text(&mut engine, ":n1").is_empty());
    let mut engine = ExpansionEngine::new(library("")).unwrap();
    assert_eq!(type_text(&mut engine, ":n2")[0].insert, "#2");
}

struct RichInjector {
    calls: Vec<String>,
    pastes: bool,
}

impl crate::TextInjector for RichInjector {
    fn name(&self) -> &'static str {
        "rich-test"
    }

    fn capabilities(&self) -> crate::InjectorCapabilities {
        crate::InjectorCapabilities {
            insertion_mode: "test",
            full_unicode: true,
            max_text_chars: 8,
            ..crate::InjectorCapabilities::default()
        }
    }

    fn preflight_rich(&mut self, text: &str, html: &str) -> Result<bool, crate::InjectorError> {
        self.calls.push(format!("preflight_rich:{text}|{html}"));
        Ok(self.pastes)
    }

    fn replace_rich(
        &mut self,
        trigger: &str,
        text: &str,
        html: &str,
        _class: crate::ClipboardContentClass,
    ) -> Result<(), crate::InjectorError> {
        self.calls.push(format!("rich:{trigger}|{text}|{html}"));
        Ok(())
    }

    fn erase(&mut self, trigger: &str) -> Result<(), crate::InjectorError> {
        self.calls.push(format!("erase:{trigger}"));
        Ok(())
    }

    fn insert(&mut self, text: &str) -> Result<(), crate::InjectorError> {
        self.calls.push(format!("insert:{text}"));
        Ok(())
    }
}

const RICH_CONFIG: &str = r#"[[expansion]]
trigger = ";sig"
replacement = "Best regards, Sam"
html = "<p>Best <b>regards</b>, Sam</p>"
match_mode = "word-boundary"
"#;

#[test]
fn formatted_snippets_hand_both_versions_to_the_injector() {
    let mut engine = ExpansionEngine::new(Config::parse(RICH_CONFIG).unwrap()).unwrap();
    let result = engine
        .process(InputEvent::Text(";sig.".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert.as_str(), "Best regards, Sam");
    assert_eq!(
        result.insert.html(),
        Some("<p>Best <b>regards</b>, Sam</p>")
    );
    // The paste route takes it whole: longer than the typing limit of 8,
    // and the carried terminator follows in both versions.
    let mut injector = RichInjector {
        calls: Vec::new(),
        pastes: true,
    };
    assert!(ExpansionEngine::apply(&mut injector, &result).is_output_acknowledged());
    assert_eq!(
        injector.calls,
        [
            "preflight_rich:Best regards, Sam.|<p>Best <b>regards</b>, Sam</p>",
            "rich:;sig.|Best regards, Sam.|<p>Best <b>regards</b>, Sam</p>.",
        ]
    );
    // An injector that will not paste is held to its typing limits.
    let mut injector = RichInjector {
        calls: Vec::new(),
        pastes: false,
    };
    assert!(!ExpansionEngine::apply(&mut injector, &result).is_output_acknowledged());
    // One that knows nothing of formatting delivers the plain text, under
    // the same limits as a plain snippet (8 characters by default).
    let mut injector = RecordingInjector { calls: Vec::new() };
    assert!(!ExpansionEngine::apply(&mut injector, &result).is_output_acknowledged());
    assert!(injector.calls.is_empty());
    let short = "[[expansion]]\ntrigger = \";b\"\nreplacement = \"bold\"\nhtml = \"<b>bold</b>\"\n";
    let mut engine = ExpansionEngine::new(Config::parse(short).unwrap()).unwrap();
    let result = engine.process(InputEvent::Text(";b".into())).pop().unwrap();
    let mut injector = RecordingInjector { calls: Vec::new() };
    let outcome = ExpansionEngine::apply(&mut injector, &result);
    assert!(outcome.is_output_acknowledged(), "{outcome:?}");
    assert_eq!(injector.calls, ["erase:;b", "insert:bold"]);
}

#[test]
fn characters_after_a_formatted_snippet_are_escaped_into_its_html() {
    let mut engine = ExpansionEngine::new(Config::parse(RICH_CONFIG).unwrap()).unwrap();
    let mut result = engine.process(InputEvent::Text(";sig\n".into())).pop();
    // Enter never completes a trigger on main after #412; use '<' instead
    // when it is not returned.
    if result.is_none() {
        result = engine.process(InputEvent::Text(";sig<".into())).pop();
    }
    let mut result = result.unwrap();
    result.fold_typed_suffix('&');
    let mut injector = RichInjector {
        calls: Vec::new(),
        pastes: true,
    };
    assert!(ExpansionEngine::apply(&mut injector, &result).is_output_acknowledged());
    let rich = injector.calls.last().unwrap();
    let html = rich.rsplit('|').next().unwrap();
    assert!(
        html == "<p>Best <b>regards</b>, Sam</p>&amp;<br>"
            || html == "<p>Best <b>regards</b>, Sam</p>&amp;&lt;",
        "{html}"
    );
}

#[test]
fn formatted_snippets_must_be_static() {
    for (extra, reason) in [
        ("html = \"\"", "it is empty"),
        (
            "html = \"<b>{{date}}</b>\"",
            "formatted snippets cannot use templates in html or replacement",
        ),
        (
            "html = \"<b>x</b>\"\npropagate_case = true",
            "formatted snippets do not support propagate_case",
        ),
        (
            "html = \"<b>x</b>\"\n[expansion.command]\nprogram = \"/bin/true\"",
            "formatted snippets cannot run commands",
        ),
    ] {
        let source = format!("[[expansion]]\ntrigger = \";x\"\nreplacement = \"x\"\n{extra}\n");
        match Config::parse(&source).and_then(|config| config.validate()) {
            Err(ConfigError::InvalidHtml { reason: got, .. }) => {
                assert_eq!(got, reason, "{source}")
            }
            other => panic!("{source}: {other:?}"),
        }
    }
    let templated =
        "[[expansion]]\ntrigger = \";x\"\nreplacement = \"{{date}}\"\nhtml = \"<b>x</b>\"\n";
    assert!(matches!(
        Config::parse(templated).and_then(|config| config.validate()),
        Err(ConfigError::InvalidHtml { .. })
    ));
}

#[test]
fn delivered_enter_and_tab_never_complete_a_trigger() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = \":sig\"\nreplacement = \"signature\"\nmatch_mode = \"word-boundary\"\n\
         [[expansion]]\ntrigger = \":a\"\nreplacement = \"alpha\"\n[[expansion]]\ntrigger = \":ab\"\nreplacement = \"alphabet\"",
    )
    .unwrap();
    // Every live source has already delivered the key: a terminal ran the
    // line or Tab moved on, so the trigger stays as typed.
    for key in ['\n', '\r', '\t'] {
        let mut engine = ExpansionEngine::new(config.clone()).unwrap();
        assert!(engine.process(InputEvent::Text(":sig".into())).is_empty());
        assert!(
            engine.process(InputEvent::Delimiter(key)).is_empty(),
            "{key:?} completed a word-boundary trigger"
        );
        // An immediate trigger waiting for a longer one is not completed
        // by it either.
        assert!(engine.process(InputEvent::Text(":a".into())).is_empty());
        assert!(
            engine.process(InputEvent::Delimiter(key)).is_empty(),
            "{key:?} completed a waiting trigger"
        );
        // Typing goes on normally afterwards.
        let result = engine
            .process(InputEvent::Text(":sig ".into()))
            .pop()
            .unwrap();
        assert_eq!(result.insert, "signature");
    }
    // Space and punctuation still complete it and are typed again.
    let mut engine = ExpansionEngine::new(config.clone()).unwrap();
    let result = engine
        .process(InputEvent::Text(":sig.".into()))
        .pop()
        .unwrap();
    assert_eq!(result.reinsert_after, Some('.'));
    // A source that withholds the key from the application may let it
    // complete the trigger.
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_reinsert_terminators(false);
    let result = engine
        .process(InputEvent::Text(":sig\n".into()))
        .pop()
        .unwrap();
    assert_eq!(result.insert, "signature");
}

#[test]
fn delivered_enter_and_tab_complete_no_trigger_in_any_match_mode() {
    let config = Config::parse(
        r#"[[expansion]]
trigger = ':test\s'
match_mode = "regex"
replacement = "expanded"

[[expansion]]
trigger = ':nl\n'
match_mode = "regex"
replacement = "newline"

[[expansion]]
trigger = ":sig"
replacement = "signature"
match_mode = "word-boundary"
"#,
    )
    .unwrap();
    for key in ['\n', '\r', '\t'] {
        // Immediate processing.
        let mut engine = ExpansionEngine::new(config.clone()).unwrap();
        for typed in [":test", ":nl", ":sig"] {
            assert!(engine.process(InputEvent::Text(typed.into())).is_empty());
            assert!(
                engine.process(InputEvent::Delimiter(key)).is_empty(),
                "{key:?} completed {typed}"
            );
        }
        // Deferred processing, and the key inside a longer text event.
        let mut engine = ExpansionEngine::new(config.clone()).unwrap();
        for typed in [":test", ":nl", ":sig"] {
            assert!(engine
                .process_deferred(InputEvent::Text(format!("{typed}{key}")))
                .is_empty());
        }
        // A space still completes the regex, and typing continues.
        let result = engine
            .process(InputEvent::Text(":test ".into()))
            .pop()
            .unwrap();
        assert_eq!(result.insert, "expanded");
        // A source that withholds the key lets the same regex fire, so the
        // refusals above are the delivery rule, not a pattern mismatch.
        let mut engine = ExpansionEngine::new(config.clone()).unwrap();
        engine.set_reinsert_terminators(false);
        let fired = engine.process(InputEvent::Text(format!(":test{key}")));
        assert_eq!(fired.len(), 1, "{key:?}");
        assert_eq!(fired[0].insert, "expanded");
    }
}

/// Snippets in a disabled group never match, so they must not ask the host
/// for window titles, process identities or command workers either.
#[test]
fn disabled_groups_request_no_window_metadata_or_workers() {
    let engine = |disabled: &str| {
        ExpansionEngine::new(
            Config::parse(&format!(
                r#"[settings]
disabled_groups = [{disabled}]

[[expansion]]
trigger = ":title"
replacement = "x"
app_filter = ["title_contains:mail"]
group = "work"

[[expansion]]
trigger = ":proc"
replacement = "x"
app_filter = ["process_executable_exact:/usr/bin/example"]
group = "work"

[[expansion]]
trigger = ":cmd"
replacement = "{{{{output}}}}"
command = {{ program = "/usr/bin/printf", args = ["x"] }}
group = "work"
"#
            ))
            .unwrap(),
        )
        .unwrap()
    };
    let off = engine("\"work\"");
    assert!(!off.requires_window_titles());
    assert!(!off.requires_process_executable_identity());
    assert!(!off.requires_async_workers());
    let on = engine("");
    assert!(on.requires_window_titles());
    assert!(on.requires_process_executable_identity());
    assert!(on.requires_async_workers());
}

/// WE-003: a trigger limited to another application neither makes a global
/// trigger wait for it nor hides a shorter eligible one as the longest match.
#[test]
fn triggers_limited_to_other_applications_do_not_hold_back_global_ones() {
    let source = r#"[[expansion]]
trigger = ";addr"
replacement = "Home address"

[[expansion]]
trigger = ";address"
replacement = "Work address"
app_filter = ["org.kde.kate"]
"#;
    let typed = |app: Option<&str>, text: &str| -> Vec<String> {
        let mut engine = ExpansionEngine::new(Config::parse(source).unwrap()).unwrap();
        engine.process(InputEvent::WindowChanged(app.map(|app| WindowContext {
            app_id: Some(app.into()),
            title: None,
            instance_id: None,
        })));
        let mut inserted = Vec::new();
        for character in text.chars() {
            for result in engine.process(InputEvent::TextChar(character)) {
                inserted.push(result.replacement_text().to_owned());
            }
        }
        inserted
    };
    // Firefox: ;addr expands at once; ;address is not Kate's to complete.
    assert_eq!(typed(Some("firefox"), ";addr"), ["Home address"]);
    assert!(!typed(Some("firefox"), ";address")
        .iter()
        .any(|text| text == "Work address"));
    // Kate: ;addr waits for ;address, which then wins.
    assert!(typed(Some("org.kde.kate"), ";addr").is_empty());
    assert_eq!(typed(Some("org.kde.kate"), ";address"), ["Work address"]);
    // Unknown focus: the global snippet stays available.
    assert_eq!(typed(None, ";addr"), ["Home address"]);

    // A longer trigger for another application does not hide a shorter
    // eligible suffix: "x;addr" style overlap through the reversed trie.
    let overlap = r#"[[expansion]]
trigger = "dr"
replacement = "Doctor"

[[expansion]]
trigger = ";addr"
replacement = "Kate only"
app_filter = ["org.kde.kate"]
"#;
    let mut engine = ExpansionEngine::new(Config::parse(overlap).unwrap()).unwrap();
    engine.process(InputEvent::WindowChanged(Some(WindowContext {
        app_id: Some("firefox".into()),
        title: None,
        instance_id: None,
    })));
    let mut inserted = Vec::new();
    for character in ";addr".chars() {
        for result in engine.process(InputEvent::TextChar(character)) {
            inserted.push(result.replacement_text().to_owned());
        }
    }
    assert_eq!(inserted, ["Doctor"]);
}

/// Moving between applications recomputes which triggers may match.
#[test]
fn trigger_eligibility_follows_focus_changes() {
    let mut engine = ExpansionEngine::new(
        Config::parse(
            r#"[[expansion]]
trigger = ";addr"
replacement = "Home address"

[[expansion]]
trigger = ";address"
replacement = "Work address"
app_filter = ["org.kde.kate"]
"#,
        )
        .unwrap(),
    )
    .unwrap();
    let window = |app: &str| {
        InputEvent::WindowChanged(Some(WindowContext {
            app_id: Some(app.into()),
            title: None,
            instance_id: None,
        }))
    };
    let type_text = |engine: &mut ExpansionEngine, text: &str| {
        let mut inserted = Vec::new();
        for character in text.chars() {
            for result in engine.process(InputEvent::TextChar(character)) {
                inserted.push(result.replacement_text().to_owned());
            }
        }
        inserted
    };
    engine.process(window("org.kde.kate"));
    assert!(type_text(&mut engine, ";addr").is_empty());
    engine.process(InputEvent::Reset);
    engine.process(window("firefox"));
    assert_eq!(type_text(&mut engine, ";addr"), ["Home address"]);
    engine.process(window("org.kde.kate"));
    assert!(type_text(&mut engine, ";addr").is_empty());
}

fn typed_in(engine: &mut ExpansionEngine, text: &str) -> Vec<String> {
    let mut inserted = Vec::new();
    for character in text.chars() {
        for result in engine.process(InputEvent::TextChar(character)) {
            inserted.push(result.replacement_text().to_owned());
        }
    }
    inserted
}

fn focus_window(engine: &mut ExpansionEngine, app: &str, title: Option<&str>) {
    engine.process(InputEvent::WindowChanged(Some(WindowContext {
        app_id: Some(app.into()),
        title: title.map(Into::into),
        instance_id: Some("window-1".into()),
    })));
}

/// WE-010: a trigger the window does not allow, ending partway through a
/// global trigger, must not throw away what was typed of the global one.
#[test]
fn restricted_suffix_does_not_destroy_global_prefix() {
    let mut engine = ExpansionEngine::new(
        Config::parse(
            r#"[[expansion]]
trigger = ";hello"
replacement = "Hello!"

[[expansion]]
trigger = "he"
replacement = "Kate only"
app_filter = ["org.kde.kate"]
"#,
        )
        .unwrap(),
    )
    .unwrap();
    focus_window(&mut engine, "firefox", None);
    assert_eq!(typed_in(&mut engine, ";hello"), ["Hello!"]);
}

/// A trigger completed while the window did not allow it must not expand on
/// the next keystroke once a retitle makes a `title_contains:` filter allow
/// it. (A trigger only partly typed before the retitle still matches; see
/// `republished_focus_keeps_a_partly_typed_trigger`.)
#[test]
fn a_retitle_that_allows_a_trigger_does_not_revive_one_typed_before() {
    let mut engine = ExpansionEngine::new(
        Config::parse(
            r#"[[expansion]]
trigger = ";sig"
replacement = "Mail signature"
app_filter = ["title_contains:inbox"]
"#,
        )
        .unwrap(),
    )
    .unwrap();
    focus_window(&mut engine, "mail", Some("Drafts"));
    assert!(typed_in(&mut engine, ";sig").is_empty());
    focus_window(&mut engine, "mail", Some("Inbox"));
    assert!(typed_in(&mut engine, " ").is_empty());
    assert_eq!(typed_in(&mut engine, ";sig"), ["Mail signature"]);
}

/// WE-012: a retitle that no filter reads keeps eligibility and typed
/// context as they were.
#[test]
fn a_retitle_no_filter_reads_keeps_typed_context() {
    let mut engine = ExpansionEngine::new(
        Config::parse(
            r#"[[expansion]]
trigger = ";addr"
replacement = "Home address"

[[expansion]]
trigger = ";address"
replacement = "Work address"
app_filter = ["org.kde.kate"]
"#,
        )
        .unwrap(),
    )
    .unwrap();
    focus_window(&mut engine, "firefox", Some("Page one"));
    let inputs = engine.eligibility_inputs.clone();
    assert!(typed_in(&mut engine, ";ad").is_empty());
    focus_window(&mut engine, "firefox", Some("Page two"));
    assert_eq!(engine.eligibility_inputs, inputs);
    assert_eq!(typed_in(&mut engine, "dr"), ["Home address"]);
}

/// WE-011: diagnostics report what the matcher does in the focused window.
#[test]
fn diagnostics_follow_the_focused_windows_trigger_eligibility() {
    let source = r#"[[expansion]]
trigger = ";addr"
replacement = "Home address"

[[expansion]]
trigger = ";address"
replacement = "Work address"
app_filter = ["org.kde.kate"]
"#;
    let explain = |app: &str, typed: &str| {
        let mut engine = ExpansionEngine::new(Config::parse(source).unwrap()).unwrap();
        focus_window(&mut engine, app, None);
        engine.explain(typed, "libei")
    };
    let mode = |explanation: &Explanation| {
        explanation
            .checks
            .iter()
            .find(|check| check.name == "match mode")
            .map(|check| check.status)
    };
    let firefox = explain("firefox", ";addr");
    assert_eq!(mode(&firefox), Some(CheckStatus::Info), "{firefox:?}");
    let kate = explain("org.kde.kate", ";addr");
    assert_eq!(mode(&kate), Some(CheckStatus::Warn), "{kate:?}");

    // The longer Kate-only trigger is not offered as the match in Firefox.
    let overlap = r#"[[expansion]]
trigger = "dr"
replacement = "Doctor"

[[expansion]]
trigger = ";addr"
replacement = "Kate only"
app_filter = ["org.kde.kate"]
"#;
    let mut engine = ExpansionEngine::new(Config::parse(overlap).unwrap()).unwrap();
    focus_window(&mut engine, "firefox", None);
    assert_eq!(
        engine.explain(";addr", "libei").snippet.as_deref(),
        Some("dr")
    );
}

fn explained_engine(config: &str) -> ExpansionEngine {
    ExpansionEngine::new(Config::parse(config).unwrap()).unwrap()
}

fn check_status(explanation: &Explanation, name: &str) -> Option<CheckStatus> {
    explanation
        .checks
        .iter()
        .find(|check| check.name == name)
        .map(|check| check.status)
}

/// WE-AUDIT-005 A: a longer trigger in a disabled group does not take the
/// diagnosis from the shorter active snippet the engine expands.
#[test]
fn diagnostics_prefer_what_expands_over_a_disabled_group() {
    let engine = explained_engine(
        "[settings]\ndisabled_groups = [\"work\"]\n\n\
         [[expansion]]\ntrigger = \";sig\"\nreplacement = \"personal\"\n\n\
         [[expansion]]\ntrigger = \";;sig\"\nreplacement = \"corporate\"\ngroup = \"work\"\n",
    );
    let explanation = engine.explain(";;sig", "libei");
    assert_eq!(
        explanation.snippet.as_deref(),
        Some(";sig"),
        "{explanation:?}"
    );
    assert!(explanation.would_expand(), "{explanation:?}");
    // Typed alone, the disabled snippet is still diagnosed as switched off.
    let engine = explained_engine(
        "[settings]\ndisabled_groups = [\"work\"]\n\n\
         [[expansion]]\ntrigger = \";;corp\"\nreplacement = \"corporate\"\ngroup = \"work\"\n",
    );
    let explanation = engine.explain(";;corp", "libei");
    assert_eq!(explanation.snippet.as_deref(), Some(";;corp"));
    assert_eq!(check_status(&explanation, "group"), Some(CheckStatus::Fail));
}

/// WE-AUDIT-005 B: regex triggers are diagnosed by what they match, not by
/// comparing their pattern as text.
#[test]
fn diagnostics_recognize_regex_triggers_by_matching() {
    let engine = explained_engine(
        "[[expansion]]\ntrigger = 'ticket[0-9]+'\nmatch_mode = \"regex\"\nreplacement = \"Ticket\"\n",
    );
    let explanation = engine.explain("ticket1", "libei");
    assert_eq!(
        explanation.snippet.as_deref(),
        Some("ticket[0-9]+"),
        "{explanation:?}"
    );
    assert!(explanation.would_expand(), "{explanation:?}");
    // The pattern's source text is not a trigger, nor the start of one.
    let explanation = engine.explain("ticket[0-9]+", "libei");
    assert_ne!(explanation.snippet.as_deref(), Some("ticket[0-9]+"));
    assert!(!engine
        .explain("ticket[", "libei")
        .render_text()
        .contains("only the start of"));
}

/// WE-AUDIT-005 C: a snippet that fires before the text is complete is
/// reported, and the text is not shown as expanding.
#[test]
fn diagnostics_report_an_earlier_expansion() {
    let engine = explained_engine(
        "[[expansion]]\ntrigger = \"abc\"\nreplacement = \"first\"\n\n\
         [[expansion]]\ntrigger = \"xabc123\"\nreplacement = \"second\"\n",
    );
    let explanation = engine.explain("xabc123", "libei");
    assert_eq!(explanation.snippet.as_deref(), Some("xabc123"));
    assert_eq!(
        check_status(&explanation, "interrupted"),
        Some(CheckStatus::Fail),
        "{explanation:?}"
    );
    assert!(!explanation.would_expand());
    assert!(explanation.suppressed_by().is_some_and(|check| check
        .detail
        .contains("abc expands first, after 4 characters")));
}

/// WE-AUDIT-005 D: the boundary character that completes a word-boundary
/// trigger is kept, so punctuation after the trigger is diagnosed.
#[test]
fn diagnostics_keep_the_completing_boundary_character() {
    let engine = explained_engine(
        "[[expansion]]\ntrigger = \";sig\"\nreplacement = \"signature\"\nmatch_mode = \"word-boundary\"\n",
    );
    for typed in [";sig.", ";sig ", ";sig"] {
        let explanation = engine.explain(typed, "libei");
        assert_eq!(
            explanation.snippet.as_deref(),
            Some(";sig"),
            "{typed:?}: {explanation:?}"
        );
    }
}

fn engine_for(config: &str) -> ExpansionEngine {
    ExpansionEngine::new(Config::parse(config).unwrap()).unwrap()
}

/// The text each expansion typed while `text` was entered would replace.
fn replaced_while_typing(engine: &mut ExpansionEngine, text: &str) -> Vec<String> {
    let mut replaced = Vec::new();
    for character in text.chars() {
        for result in engine.process(InputEvent::TextChar(character)) {
            replaced.push(result.matched_text.as_str().to_owned());
        }
    }
    replaced
}

/// WE-AUDIT-001: composed and decomposed forms of an accented trigger both
/// expand, replacing exactly what was typed.
#[test]
fn accented_triggers_expand_in_either_normal_form() {
    let config = "[[expansion]]\ntrigger = \":caf\u{e9}\"\nreplacement = \"coffee\"\n";
    let mut engine = engine_for(config);
    assert_eq!(
        replaced_while_typing(&mut engine, ":caf\u{e9}"),
        [":caf\u{e9}"]
    );
    let mut engine = engine_for(config);
    assert_eq!(
        replaced_while_typing(&mut engine, ":cafe\u{301}"),
        [":cafe\u{301}"]
    );
}

/// WE-AUDIT-001: a trigger matching only the end of a larger grapheme
/// cluster never fires, whichever matching path the earlier text selects,
/// so no expansion erases part of a cluster or the text before it.
#[test]
fn triggers_never_match_inside_a_grapheme_cluster() {
    let cases: &[(&str, &str)] = &[
        // Zero-width-joiner emoji, on the NFC path and, after a decomposed
        // accent, the normalized path.
        ("\u{1f4bb}", "\u{1f469}\u{200d}\u{1f4bb}"),
        ("\u{1f4bb}", "e\u{301}\u{1f469}\u{200d}\u{1f4bb}"),
        // A skin-tone modifier after its emoji.
        ("\u{1f3fd}", "\u{1f44d}\u{1f3fd}"),
        ("\u{1f3fd}", "e\u{301}\u{1f44d}\u{1f3fd}"),
        // A regional-indicator pair straddling two flags: DE then FR.
        ("\u{1f1ea}\u{1f1eb}", "\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}"),
        // A Devanagari vowel sign after its consonant.
        ("\u{93f}", "\u{915}\u{93f}"),
        ("\u{93f}", "e\u{301}\u{915}\u{93f}"),
    ];
    for (trigger, typed) in cases {
        let mut engine = engine_for(&format!(
            "[[expansion]]\ntrigger = \"{trigger}\"\nreplacement = \"x\"\n"
        ));
        assert!(
            replaced_while_typing(&mut engine, typed).is_empty(),
            "{trigger:?} matched inside {typed:?}"
        );
    }
}

/// WE-AUDIT-001: whole clusters still match, and a shorter trigger that
/// starts on a boundary wins over a longer one that starts inside a cluster.
#[test]
fn grapheme_aligned_triggers_still_match() {
    let mut engine =
        engine_for("[[expansion]]\ntrigger = \"\u{1f1eb}\u{1f1f7}\"\nreplacement = \"France\"\n");
    assert_eq!(
        replaced_while_typing(&mut engine, "\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}"),
        ["\u{1f1eb}\u{1f1f7}"]
    );

    for prefix in ["", "e\u{301}"] {
        let mut engine = engine_for(
            "[[expansion]]\ntrigger = \"\u{1f4bb}ab\"\nreplacement = \"long\"\n\n\
             [[expansion]]\ntrigger = \"ab\"\nreplacement = \"short\"\n",
        );
        assert_eq!(
            typed_in(
                &mut engine,
                &format!("{prefix}\u{1f469}\u{200d}\u{1f4bb}ab")
            ),
            ["short"],
            "after {prefix:?}"
        );
    }
}

const OVERLAPPING_SIGNATURES: &str = r#"[[expansion]]
trigger = ";sig"
replacement = "personal"
match_mode = "word-boundary"

[[expansion]]
trigger = ";;sig"
replacement = "corporate"
app_filter = ["title_contains:inbox"]
"#;

/// WE-AUDIT-002: a retitle that allows a longer trigger does not let it
/// take over from the shorter one that was pending when it was typed.
#[test]
fn retitle_does_not_promote_a_restricted_longer_suffix() {
    let mut engine = engine_for(OVERLAPPING_SIGNATURES);
    focus_window(&mut engine, "mail", Some("Drafts"));
    assert!(typed_in(&mut engine, ";;sig").is_empty());
    focus_window(&mut engine, "mail", Some("Inbox"));
    assert_eq!(typed_in(&mut engine, " "), ["personal"]);
    // Typed while allowed, the longer trigger expands as usual.
    assert_eq!(typed_in(&mut engine, ";;sig"), ["corporate"]);
}

/// WE-AUDIT-002, through the deferred path the daemon uses.
#[test]
fn retitle_does_not_promote_a_restricted_longer_suffix_when_deferred() {
    let mut engine = engine_for(OVERLAPPING_SIGNATURES);
    focus_window(&mut engine, "mail", Some("Drafts"));
    let mut triggers = Vec::new();
    for character in ";;sig".chars() {
        assert!(engine.process_deferred_char(character).is_empty());
    }
    focus_window(&mut engine, "mail", Some("Inbox"));
    for pending in engine.process_deferred_char(' ') {
        triggers.push(pending.trigger.to_string());
    }
    assert_eq!(triggers, [";sig"]);
}

/// WE-AUDIT-002: the protection lasts until the next typed character, and
/// survives a Backspace (the remaining text was still typed before).
#[test]
fn retitle_protection_survives_backspace() {
    let mut engine = engine_for(OVERLAPPING_SIGNATURES);
    focus_window(&mut engine, "mail", Some("Drafts"));
    assert!(typed_in(&mut engine, ";;sigx").is_empty());
    focus_window(&mut engine, "mail", Some("Inbox"));
    engine.process(InputEvent::Backspace);
    assert_eq!(typed_in(&mut engine, " "), ["personal"]);
}

/// WE-AUDIT-004: terminal preedit holds back only what could still become a
/// trigger the focused window allows.
#[test]
fn held_prefix_ignores_triggers_the_window_does_not_allow() {
    let mut engine = engine_for(
        "[[expansion]]\ntrigger = \"gitstatus\"\nreplacement = \"x\"\n\
         app_filter = [\"org.mozilla.firefox\"]\n",
    );
    focus_window(&mut engine, "org.gnome.Ptyxis", None);
    assert!(typed_in(&mut engine, "git").is_empty());
    assert_eq!(engine.held_trigger_prefix_chars(), 0);

    focus_window(&mut engine, "org.mozilla.firefox", None);
    assert!(typed_in(&mut engine, "git").is_empty());
    assert_eq!(engine.held_trigger_prefix_chars(), 3);
}

/// WE-PR-431-01: regex triggers never match inside a grapheme cluster
/// either, on the same cases as literal triggers.
#[test]
fn regex_triggers_never_match_inside_a_grapheme_cluster() {
    let cases: &[(&str, &str)] = &[
        ("\u{1f4bb}", "\u{1f469}\u{200d}\u{1f4bb}"),
        ("\u{1f4bb}", "e\u{301}\u{1f469}\u{200d}\u{1f4bb}"),
        ("\u{1f3fd}", "\u{1f44d}\u{1f3fd}"),
        ("\u{1f1ea}\u{1f1eb}", "\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}"),
        ("\u{93f}", "\u{915}\u{93f}"),
        ("\u{301}", "e\u{301}"),
    ];
    for (trigger, typed) in cases {
        let mut engine = engine_for(&format!(
            "[[expansion]]\ntrigger = \"{trigger}\"\nmatch_mode = \"regex\"\nreplacement = \"x\"\n"
        ));
        assert!(
            replaced_while_typing(&mut engine, typed).is_empty(),
            "regex {trigger:?} matched inside {typed:?}"
        );
    }
    // A whole flag still matches.
    let mut engine = engine_for(
        "[[expansion]]\ntrigger = \"\u{1f1eb}\u{1f1f7}\"\nmatch_mode = \"regex\"\nreplacement = \"France\"\n",
    );
    assert_eq!(
        replaced_while_typing(&mut engine, "\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}"),
        ["\u{1f1eb}\u{1f1f7}"]
    );
}

/// WE-PR-431-02: when eviction cuts a cluster, its retained tail is not a
/// boundary; a cut between clusters still lets an exact-length trigger fire.
#[test]
fn eviction_inside_a_cluster_is_not_a_boundary() {
    let mut engine = engine_for(
        "[settings]\nmax_buffer_chars = 1\n\n\
         [[expansion]]\ntrigger = \"\u{1f4bb}\"\nreplacement = \"computer\"\n",
    );
    assert!(replaced_while_typing(&mut engine, "\u{1f469}\u{200d}\u{1f4bb}").is_empty());
    // After a space the same trigger fills the buffer and fires.
    assert_eq!(
        replaced_while_typing(&mut engine, " \u{1f4bb}"),
        ["\u{1f4bb}"]
    );

    let mut engine = engine_for(
        "[settings]\nmax_buffer_chars = 4\n\n\
         [[expansion]]\ntrigger = \";adr\"\nreplacement = \"address\"\n",
    );
    assert_eq!(replaced_while_typing(&mut engine, "hello ;adr"), [";adr"]);

    let mut engine = engine_for(
        "[settings]\nmax_buffer_chars = 2\n\n\
         [[expansion]]\ntrigger = \"\u{2192}x\"\nreplacement = \"arrow\"\n",
    );
    assert_eq!(
        replaced_while_typing(&mut engine, "ab\u{2192}x"),
        ["\u{2192}x"]
    );
}

/// WE-PR-431-03: end of input honours the eligibility the text was typed
/// under, as the next character does.
#[test]
fn end_of_input_after_a_retitle_does_not_revive_a_trigger() {
    let end_of_input = |engine: &mut ExpansionEngine| -> Vec<String> {
        engine
            .process(InputEvent::EndOfInput)
            .iter()
            .map(|result| result.replacement_text().to_owned())
            .collect()
    };
    let mut engine = engine_for(
        "[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Mail signature\"\n\
         app_filter = [\"title_contains:inbox\"]\n",
    );
    focus_window(&mut engine, "mail", Some("Drafts"));
    assert!(typed_in(&mut engine, ";sig").is_empty());
    focus_window(&mut engine, "mail", Some("Inbox"));
    assert!(end_of_input(&mut engine).is_empty());

    let mut engine = engine_for(OVERLAPPING_SIGNATURES);
    focus_window(&mut engine, "mail", Some("Drafts"));
    assert!(typed_in(&mut engine, ";;sig").is_empty());
    focus_window(&mut engine, "mail", Some("Inbox"));
    assert_eq!(end_of_input(&mut engine), ["personal"]);
}

/// WE-PR-434-01: when the engine refuses the text, the diagnosis says so
/// and does not report it as expanding.
#[test]
fn diagnostics_never_pass_text_the_engine_refuses() {
    let engine = explained_engine(
        "[[expansion]]\ntrigger = \"sig\"\nreplacement = \"Kind regards\"\nmatch_mode = \"word-boundary\"\n",
    );
    for typed in ["designsig ", "designsig"] {
        let explanation = engine.explain(typed, "libei");
        assert!(!explanation.would_expand(), "{typed:?}: {explanation:?}");
        assert!(
            explanation
                .suppressed_by()
                .is_some_and(|check| check.detail.contains("letter or digit")),
            "{typed:?}: {explanation:?}"
        );
    }

    let engine =
        explained_engine("[[expansion]]\ntrigger = \"\u{1f4bb}\"\nreplacement = \"computer\"\n");
    let explanation = engine.explain("\u{1f469}\u{200d}\u{1f4bb}", "libei");
    assert!(!explanation.would_expand(), "{explanation:?}");
    assert!(
        explanation
            .suppressed_by()
            .is_some_and(|check| check.detail.contains("inside a larger character")),
        "{explanation:?}"
    );
    assert!(engine.explain("\u{1f4bb}", "libei").would_expand());
}

/// WE-PR-434-01: a trigger still waiting is reported as waiting, in words
/// distinct from an expansion.
#[test]
fn diagnostics_describe_a_pending_trigger_as_waiting() {
    let engine = explained_engine(
        "[[expansion]]\ntrigger = \";sig\"\nreplacement = \"signature\"\nmatch_mode = \"word-boundary\"\n",
    );
    let explanation = engine.explain(";sig", "libei");
    assert_eq!(explanation.snippet.as_deref(), Some(";sig"));
    assert_eq!(
        check_status(&explanation, "result"),
        Some(CheckStatus::Warn)
    );
    assert!(explanation
        .render_text()
        .contains("nothing has expanded yet"));
}

/// WE-PR-434-02: an immediate trigger followed by a space or punctuation
/// expanded; it was not interrupted. Text that continues the word was.
#[test]
fn diagnostics_treat_trailing_punctuation_as_following_an_expansion() {
    let engine = explained_engine(
        "[[expansion]]\ntrigger = \";;hello\"\nreplacement = \"Hello from Wayland!\"\n\n\
         [[expansion]]\ntrigger = 'ticket[0-9]+'\nmatch_mode = \"regex\"\nreplacement = \"Ticket\"\n",
    );
    for typed in [";;hello", ";;hello ", ";;hello."] {
        let explanation = engine.explain(typed, "libei");
        assert_eq!(explanation.snippet.as_deref(), Some(";;hello"), "{typed:?}");
        assert!(explanation.would_expand(), "{typed:?}: {explanation:?}");
        assert_eq!(check_status(&explanation, "interrupted"), None, "{typed:?}");
    }
    let explanation = engine.explain("ticket123", "libei");
    assert!(!explanation.would_expand());
    assert!(
        explanation
            .checks
            .iter()
            .any(|check| check.name == "interrupted"
                && check.detail.contains("ticket[0-9]+ expands first, after 7")),
        "{explanation:?}"
    );
}

/// WE-PR-434-03: the sanitized engine is built once per configuration and
/// reused, and repeated explanations agree.
#[test]
fn diagnostics_reuse_one_sanitized_engine() {
    let engine =
        explained_engine("[[expansion]]\ntrigger = \";;hello\"\nreplacement = \"Hello\"\n");
    let first = engine.explain_diagnostic(";;hello", "libei");
    let built = ready_diagnostic_matcher(&engine);
    assert!(built.is_some());
    let second = engine.explain_diagnostic(";;hello", "libei");
    let reused = ready_diagnostic_matcher(&engine);
    assert_eq!(built, reused);
    assert_eq!(first, second);
    assert!(first.would_expand(), "{first:?}");
}

/// WE-435-02: a cluster whose start was evicted still counts as one cluster,
/// for literal and regex triggers, with ZWJ sequences and flag pairs.
#[test]
fn eviction_preserves_grapheme_context() {
    let cases: &[(usize, &str, &str)] = &[
        (2, "\u{1f4bb}", "\u{1f469}\u{200d}\u{1f4bb}"),
        (3, "\u{200d}\u{1f4bb}", "\u{1f469}\u{200d}\u{1f4bb}"),
        // DE then FR: with two characters kept, `🇪🇫` straddles the flags.
        (
            2,
            "\u{1f1ea}\u{1f1eb}",
            "\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}",
        ),
        (2, "\u{1f3fd}", "x\u{1f44d}\u{1f3fd}"),
    ];
    for (buffer, trigger, typed) in cases {
        for mode in ["", "match_mode = \"regex\"\n"] {
            let mut engine = engine_for(&format!(
                "[settings]\nmax_buffer_chars = {buffer}\n\n\
                 [[expansion]]\ntrigger = \"{trigger}\"\n{mode}replacement = \"x\"\n"
            ));
            assert!(
                replaced_while_typing(&mut engine, typed).is_empty(),
                "{trigger:?} matched inside {typed:?} with a {buffer}-character buffer {mode}"
            );
        }
    }
}

/// WE-435-03: independent non-ASCII characters on either side of an
/// eviction stay separate clusters, so a trigger filling the buffer fires.
#[test]
fn eviction_between_independent_characters_keeps_triggers_working() {
    let cases: &[(&str, &str)] = &[
        ("\u{e4}", "\u{fc}s"),
        ("\u{e9}", "\u{f6}x"),
        ("\u{65e5}", "\u{672c}\u{8a9e}"),
        ("\u{416}", "\u{414}x"),
        ("\u{1f469}", "\u{1f4bb}x"),
    ];
    for (previous, trigger) in cases {
        let mut engine = engine_for(&format!(
            "[settings]\nmax_buffer_chars = 2\n\n\
             [[expansion]]\ntrigger = \"{trigger}\"\nreplacement = \"x\"\n"
        ));
        assert_eq!(
            replaced_while_typing(&mut engine, &format!("{previous}{trigger}")),
            [*trigger],
            "{trigger:?} after {previous:?}"
        );
    }
}

/// WE-435-04: a trigger still waiting to be completed is pending, not an
/// expansion, in the result, the text and `would_expand`.
#[test]
fn diagnostics_report_a_waiting_trigger_as_pending() {
    let engine = explained_engine(
        "[[expansion]]\ntrigger = \"btw\"\nmatch_mode = \"word-boundary\"\nreplacement = \"by the way\"\n",
    );
    let waiting = engine.explain_diagnostic("btw", "libei");
    assert!(waiting.pending, "{waiting:?}");
    assert!(!waiting.would_expand(), "{waiting:?}");
    assert!(waiting.suppressed_by().is_none(), "{waiting:?}");
    let text = waiting.render_text();
    assert!(text.contains("Result: not yet expanded"), "{text}");
    assert!(!text.contains("would expand"), "{text}");

    let completed = engine.explain_diagnostic("btw ", "libei");
    assert!(!completed.pending, "{completed:?}");
    assert!(completed.would_expand(), "{completed:?}");
}

/// WE-435-06: the alias that fired is reported even when several
/// characters follow it.
#[test]
fn diagnostics_name_the_alias_that_fired_before_trailing_punctuation() {
    let engine = explained_engine(
        "[[expansion]]\ntrigger = \";;address\"\naliases = [\";;adr\"]\nreplacement = \"123 Example Street\"\n",
    );
    for typed in [";;adr", ";;adr.", ";;adr...", ";;adr !?"] {
        let explanation = engine.explain_diagnostic(typed, "libei");
        assert!(
            explanation
                .checks
                .iter()
                .any(|check| check.name == "trigger"
                    && check
                        .detail
                        .contains("recognized as ;;adr (alias of ;;address)")),
            "{typed}: {explanation:?}"
        );
    }
}

/// WE-NEW-001: Backspace removes exactly the scalars of the deleted cluster
/// that are still buffered, judged against the whole document, even when the
/// cluster's start was evicted. Re-segmenting only the retained text used to
/// leave half a flag pair behind as a phantom character.
#[test]
fn backspace_follows_the_clusters_recorded_while_typing() {
    use unicode_segmentation::UnicodeSegmentation;
    let cases: &[(usize, &str, usize)] = &[
        (3, "\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}", 2),
        (
            2,
            "\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}\u{1f1ee}\u{1f1f9}",
            3,
        ),
        // WE-NEW-004: runs of flags longer than the buffer.
        (4, "\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}\u{1f1ee}\u{1f1f9}\u{1f1ea}\u{1f1f8}", 4),
        (6, "\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}\u{1f1ee}\u{1f1f9}\u{1f1ea}\u{1f1f8}\u{1f1f3}\u{1f1f1}", 5),
        (3, "x\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}\u{1f1ee}\u{1f1f9}", 3),
        (4, "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}", 1),
        (5, "x\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}", 2),
        (2, "ae\u{301}\u{302}", 2),
        (3, "be\u{301}c", 3),
        (8, "a\r\nb", 3),
    ];
    for &(max, typed, backspaces) in cases {
        for deferred in [false, true] {
            let mut engine = engine_for(&format!(
                "[settings]\nmax_buffer_chars = {max}\n\n\
                 [[expansion]]\ntrigger = \";;\"\nreplacement = \"x\"\n"
            ));
            for character in typed.chars() {
                if deferred {
                    engine.process_deferred(InputEvent::TextChar(character));
                } else {
                    engine.process(InputEvent::TextChar(character));
                }
            }
            let clusters: Vec<&str> = typed.graphemes(true).collect();
            let mut retained: Vec<char> = engine.buffer.iter().copied().collect();
            for deleted in 1..=backspaces {
                if deferred {
                    engine.process_deferred(InputEvent::Backspace);
                } else {
                    engine.process(InputEvent::Backspace);
                }
                let removed = clusters[clusters.len() - deleted].chars().count();
                retained.truncate(retained.len().saturating_sub(removed));
                assert_eq!(
                    engine.buffer.iter().copied().collect::<Vec<_>>(),
                    retained,
                    "{typed:?} with a {max}-character buffer after {deleted} Backspace(s), \
                     deferred={deferred}"
                );
                assert_eq!(engine.grapheme_starts.len(), engine.buffer.len());
            }
        }
    }
}

/// WE-NEW-001: a deleted regional indicator cannot complete a trigger.
#[test]
fn a_deleted_half_flag_does_not_complete_a_trigger() {
    let mut engine = engine_for(
        "[settings]\nmax_buffer_chars = 3\n\n\
         [[expansion]]\ntrigger = \"\u{1f1eb}x\"\nreplacement = \"wrong\"\n\n\
         [[expansion]]\ntrigger = \"\u{1f1ea}x\"\nreplacement = \"also wrong\"\n",
    );
    // The document is 🇩🇪🇫🇷; Backspace deletes 🇫🇷, leaving 🇩🇪.
    replaced_while_typing(&mut engine, "\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}");
    engine.process(InputEvent::Backspace);
    assert!(replaced_while_typing(&mut engine, "x").is_empty());

    let mut engine = engine_for(
        "[settings]\nmax_buffer_chars = 3\n\n\
         [[expansion]]\ntrigger = \";x\"\nreplacement = \"right\"\n",
    );
    replaced_while_typing(&mut engine, "\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}");
    engine.process(InputEvent::Backspace);
    assert_eq!(replaced_while_typing(&mut engine, ";x"), [";x"]);
}

/// WE-NEW-003: a diagnosis never waits past its budget for the matcher
/// cache, and a matcher finished after the budget ran out is kept.
#[test]
fn diagnostics_do_not_wait_past_the_budget_for_the_cache() {
    let engine =
        explained_engine("[[expansion]]\ntrigger = \";;hello\"\nreplacement = \"Hello\"\n");
    let held = engine.diagnostic_matcher.lock().unwrap();
    let started = std::time::Instant::now();
    let explanation = engine.explain_diagnostic(";;hello", "libei");
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert!(
        explanation
            .checks
            .iter()
            .any(|check| check.name == "diagnostics"),
        "{explanation:?}"
    );
    drop(held);
    assert!(engine.explain_diagnostic(";;hello", "libei").would_expand());
}

/// Cold and warm diagnosis timings for large libraries. Run with
/// `cargo test --release -p wayexpand-core -- --ignored diagnostics_timing --nocapture`.
#[test]
#[ignore = "timing report, not a pass/fail check"]
fn diagnostics_timing() {
    for count in [1_000usize, 10_000] {
        let mut config = String::new();
        for index in 0..count {
            config.push_str(&format!(
                "[[expansion]]\ntrigger = \";;s{index}\"\nreplacement = \"snippet {index}\"\n"
            ));
        }
        let engine = explained_engine(&config);
        let typed = format!(";;s{}", count / 2);
        let started = std::time::Instant::now();
        let cold = engine.explain_diagnostic(&typed, "libei");
        let cold_time = started.elapsed();
        let started = std::time::Instant::now();
        let warm = engine.explain_diagnostic(&typed, "libei");
        let warm_time = started.elapsed();
        println!(
            "{count} snippets: cold {cold_time:?} (expands: {}), warm {warm_time:?} (expands: {})",
            cold.would_expand(),
            warm.would_expand()
        );
    }
}

/// WE-NEW-004: flag pairing follows the whole run of regional indicators,
/// even after the buffer evicted its start.
#[test]
fn flags_pair_by_the_whole_run_after_eviction() {
    let flags = "\u{1f1e9}\u{1f1ea}\u{1f1eb}\u{1f1f7}\u{1f1ee}\u{1f1f9}";
    let spain = "\u{1f1ea}\u{1f1f8}";
    let config = |trigger: &str| {
        format!(
            "[settings]\nmax_buffer_chars = 4\n\n\
             [[expansion]]\ntrigger = \"{trigger}\"\nreplacement = \"x\"\n"
        )
    };
    // A trigger starting with a whole flag after three others expands.
    let trigger = format!("{spain};");
    for deferred in [false, true] {
        let mut engine = engine_for(&config(&trigger));
        let mut fired = 0;
        for character in flags.chars().chain(trigger.chars()) {
            fired += if deferred {
                engine
                    .process_deferred(InputEvent::TextChar(character))
                    .len()
            } else {
                engine.process(InputEvent::TextChar(character)).len()
            };
        }
        assert_eq!(fired, 1, "deferred={deferred}");
    }
    // One starting with the second half of a flag does not.
    let mut engine = engine_for(&config("\u{1f1f8};"));
    assert!(replaced_while_typing(&mut engine, &format!("{flags}{spain};")).is_empty());
    // After Backspace deletes Spain, a trigger on the flag before it works.
    let italy = "\u{1f1ee}\u{1f1f9}";
    let mut engine = engine_for(&config(&format!("{italy};")));
    replaced_while_typing(&mut engine, &format!("{flags}{spain}"));
    engine.process(InputEvent::Backspace);
    assert_eq!(engine.buffer.iter().collect::<String>(), italy);
    assert_eq!(
        replaced_while_typing(&mut engine, ";"),
        [format!("{italy};")]
    );
}

/// The address of the ready diagnostics engine, if there is one.
fn ready_diagnostic_matcher(engine: &ExpansionEngine) -> Option<usize> {
    match &*engine.diagnostic_matcher.lock().unwrap() {
        super::DiagnosticCache::Ready(cached) => Some(std::ptr::from_ref(&**cached) as usize),
        _ => None,
    }
}

/// WE-NEW-006: the diagnostics engine is built once per configuration
/// generation, a failed build is not retried for the same generation, and a
/// new generation never uses the old engine. (Diagnoses on one engine cannot
/// run at the same time: `ExpansionEngine` is not `Sync`.)
#[test]
fn diagnoses_build_the_engine_once_per_generation() {
    let builds = |engine: &ExpansionEngine| {
        engine
            .diagnostic_builds
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    let mut engine =
        explained_engine("[[expansion]]\ntrigger = \";;hello\"\nreplacement = \"Hello\"\n");
    for _ in 0..10 {
        assert!(engine.explain(";;hello", "libei").would_expand());
    }
    assert_eq!(builds(&engine), 1);
    let first = ready_diagnostic_matcher(&engine);

    engine
        .apply_administrator_policy(&crate::OrganizationPolicy::default())
        .unwrap();
    assert!(engine.explain(";;hello", "libei").would_expand());
    assert_eq!(builds(&engine), 2);
    assert_ne!(ready_diagnostic_matcher(&engine), None);
    assert!(first.is_some());

    // A generation whose engine cannot be built is answered as unknown
    // without building again.
    *engine.diagnostic_matcher.lock().unwrap() =
        super::DiagnosticCache::Failed(Arc::clone(&engine.validated));
    for _ in 0..3 {
        let explanation = engine.explain(";;hello", "libei");
        assert!(
            explanation
                .checks
                .iter()
                .any(|check| check.name == "engine check"),
            "{explanation:?}"
        );
    }
    assert_eq!(builds(&engine), 2);
}

#[test]
fn literal_triggers_only_turns_regex_matching_off() {
    let config = Config::parse(
        "[[expansion]]\ntrigger = '[0-9]kg'\nmatch_mode = \"regex\"\nreplacement = \"weight\"\n\n[[expansion]]\ntrigger = \";sig\"\nreplacement = \"signature\"\n",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_literal_triggers_only(true);
    assert!(engine.process(InputEvent::Text("5kg".into())).is_empty());
    let fired = engine.process(InputEvent::Text(" ;sig".into()));
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].insert.as_str(), "signature");
    engine.set_literal_triggers_only(false);
    let fired = engine.process(InputEvent::Text(" 5kg".into()));
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].insert.as_str(), "weight");
}

#[test]
fn delivered_enter_and_tab_are_hard_matching_boundaries() {
    let config = Config::parse(
        r#"[[expansion]]
trigger = 'hello\sworld'
match_mode = "regex"
replacement = "Hello World"

[[expansion]]
trigger = ";ab"
replacement = "alphabet"

[[expansion]]
trigger = ":sig"
replacement = "signature"
match_mode = "word-boundary"
"#,
    )
    .unwrap();
    for key in ['\n', '\r', '\t'] {
        for deferred in [false, true] {
            let run = |engine: &mut ExpansionEngine, event: InputEvent| {
                if deferred {
                    engine
                        .process_deferred(event)
                        .into_iter()
                        .map(|result| result.template_text.as_str().to_owned())
                        .collect::<Vec<_>>()
                } else {
                    engine
                        .process(event)
                        .into_iter()
                        .map(|result| result.insert.as_str().to_owned())
                        .collect()
                }
            };
            let label = format!("{key:?} deferred={deferred}");
            // A regex cannot span the delivered key: the line before it may
            // already have been submitted.
            let mut engine = ExpansionEngine::new(config.clone()).unwrap();
            assert!(run(&mut engine, InputEvent::Text("hello".into())).is_empty());
            assert!(run(&mut engine, InputEvent::Delimiter(key)).is_empty());
            assert!(
                run(&mut engine, InputEvent::Text("world".into())).is_empty(),
                "{label}: regex matched across the delivered key"
            );
            // Nor when the key arrives inside one text event.
            let mut engine = ExpansionEngine::new(config.clone()).unwrap();
            assert!(
                run(&mut engine, InputEvent::Text(format!("hello{key}world"))).is_empty(),
                "{label}: regex matched across the key in one event"
            );
            // Backspace after the key cannot bring the earlier text back:
            // the application kept the key's effect.
            let mut engine = ExpansionEngine::new(config.clone()).unwrap();
            assert!(run(&mut engine, InputEvent::Text(";a".into())).is_empty());
            assert!(run(&mut engine, InputEvent::Delimiter(key)).is_empty());
            assert!(run(&mut engine, InputEvent::Backspace).is_empty());
            assert!(
                run(&mut engine, InputEvent::Text("b".into())).is_empty(),
                "{label}: Backspace restored text from before the key"
            );
            // Triggers typed right after the key work normally, including a
            // word-boundary trigger, since the key is a known boundary.
            let mut engine = ExpansionEngine::new(config.clone()).unwrap();
            assert!(run(&mut engine, InputEvent::Text("x".into())).is_empty());
            assert!(run(&mut engine, InputEvent::Delimiter(key)).is_empty());
            let fired = run(&mut engine, InputEvent::Text(";ab".into()));
            assert_eq!(fired.len(), 1, "{label}");
            assert_eq!(fired[0], "alphabet");
            let mut engine = ExpansionEngine::new(config.clone()).unwrap();
            assert!(run(&mut engine, InputEvent::Text("word".into())).is_empty());
            assert!(run(&mut engine, InputEvent::Delimiter(key)).is_empty());
            let fired = run(&mut engine, InputEvent::Text(":sig ".into()));
            assert_eq!(fired.len(), 1, "{label}");
            assert_eq!(fired[0], "signature");
            let mut engine = ExpansionEngine::new(config.clone()).unwrap();
            assert!(run(&mut engine, InputEvent::Delimiter(key)).is_empty());
            let fired = run(&mut engine, InputEvent::Text("hello world".into()));
            assert_eq!(fired.len(), 1, "{label}");
            assert_eq!(fired[0], "Hello World");
        }
    }
    // Control: the same regex matches across the key when the source
    // withholds it, so the refusals above come from the boundary.
    let mut engine = ExpansionEngine::new(config).unwrap();
    engine.set_reinsert_terminators(false);
    let fired = engine.process(InputEvent::Text("hello\nworld".into()));
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].insert, "Hello World");
}

#[test]
fn an_apostrophe_after_evicted_text_is_not_a_word_boundary() {
    let config = |buffer: usize| {
        Config::parse(&format!(
            "[settings]\nmax_buffer_chars = {buffer}\n\n[[expansion]]\ntrigger = \"bar\"\nmatch_mode = \"word-boundary\"\nreplacement = \"Expanded\"\n"
        ))
        .unwrap()
    };
    for deferred in [false, true] {
        let run = |engine: &mut ExpansionEngine, text: &str| {
            let event = InputEvent::Text(text.into());
            if deferred {
                engine
                    .process_deferred(event)
                    .into_iter()
                    .map(|result| result.template_text.as_str().to_owned())
                    .collect::<Vec<_>>()
            } else {
                engine
                    .process(event)
                    .into_iter()
                    .map(|result| result.insert.as_str().to_owned())
                    .collect()
            }
        };
        // The `o` before the apostrophe was evicted, so `'bar` may be part
        // of `foo'bar`: no match.
        let mut engine = ExpansionEngine::new(config(4)).unwrap();
        assert!(
            run(&mut engine, "foo'bar ").is_empty(),
            "deferred={deferred}: matched after an evicted word character"
        );
        // A known start of input before the apostrophe is a boundary.
        let mut engine = ExpansionEngine::new(config(4)).unwrap();
        let fired = run(&mut engine, "'bar ");
        assert_eq!(fired.len(), 1, "deferred={deferred}");
        assert_eq!(fired[0], "Expanded");
        // With room for the character before the apostrophe, a word still
        // blocks the match and a space allows it.
        let mut engine = ExpansionEngine::new(config(8)).unwrap();
        assert!(run(&mut engine, "foo'bar ").is_empty());
        let mut engine = ExpansionEngine::new(config(8)).unwrap();
        let fired = run(&mut engine, "xy 'bar ");
        assert_eq!(fired.len(), 1, "deferred={deferred}");
    }
}

/// An explicit insert involves no typed key, so nothing else invalidates
/// the previous expansion's undo record. When the inserted output cannot be
/// undone itself (here a `{{cursor}}` snippet), that older record must go,
/// or the undo chord would erase text around the moved caret.
#[test]
fn an_output_that_cannot_be_undone_clears_the_older_undo_record() {
    let config = Config::parse(
        "[settings]\nundo_chord = \"Ctrl+Z\"\n[[expansion]]\ntrigger = \":sig\"\nreplacement = \"regards\"\n[[expansion]]\ntrigger = \":cur\"\nreplacement = \"a{{cursor}}b\"\n",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    let chord = KeyChord::parse("Ctrl+Z").unwrap();
    let first = engine.process(InputEvent::Text(":sig".into()))[0].clone();
    engine.commit_applied_expansion(&first);
    assert!(engine.prepare_undo(&chord).is_some());

    let inserted = engine.prepare_insert(":cur").unwrap();
    assert!(inserted.cursor_offset.is_some());
    engine.commit_applied_expansion(&inserted);

    assert!(engine.prepare_undo(&chord).is_none());
}

/// A raw-capture application is not a terminal: IBus must not move it to
/// terminal preedit (and lose surrounding-text matching) because the
/// raw-capture fallback shares the terminal scope list.
#[test]
fn a_raw_capture_app_is_not_a_terminal_for_ibus() {
    let config = Config::parse(
        r#"[settings]
terminal_apps = ["org.kde.konsole"]
raw_capture_apps = ["app_id_exact:org.mozilla.firefox"]
raw_capture_fallback_enabled = true
"#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    focus(&mut engine, Some("org.mozilla.firefox"));
    assert!(engine.raw_capture_app_owns_focus());
    assert!(!engine.terminal_app_owns_focus());
    focus(&mut engine, Some("org.kde.konsole"));
    assert!(engine.terminal_app_owns_focus());
}

#[cfg(unix)]
#[test]
fn a_broker_that_stops_reading_cannot_hold_the_form_gate() {
    // WX-1230F-08: the form's request is written under the start gate,
    // which pause and input also take. A broker that accepts but never
    // reads, sent a request larger than the socket buffer, holds that gate
    // for at most the admission budget, not the command's timeout; the
    // action fails, and a pause taken meanwhile is applied promptly.
    use super::command_runtime::{run_broker_action, FormAuthorization, FORM_ADMISSION_BUDGET};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::AtomicU64;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = crate::short_temp_dir().join(format!(
        "wayexpand-form-wedged-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir(&directory).unwrap();
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = directory.join("broker.sock");
    // Accepted by the kernel backlog, never read.
    let _listener = UnixListener::bind(&socket).unwrap();
    let environment = FakeFormActionEnvironment::new(directory.clone(), &socket);
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = ":pods"
        replacement = "x"
        [expansion.command]
        action = "list-pods"
        timeout_ms = 5000
        "#,
    )
    .unwrap();
    let command = config.expansion[0].command.clone().unwrap();
    let parameters = [("field:notes".to_owned(), "x".repeat(900 * 1024))]
        .into_iter()
        .collect();
    let current = AtomicU64::new(7);
    let gate = std::sync::Mutex::new(());
    let started = Instant::now();
    let (result, pause_wait) = std::thread::scope(|scope| {
        let sender = scope.spawn(|| {
            run_broker_action(
                "list-pods",
                &command,
                &parameters,
                None,
                false,
                Some(&FormAuthorization {
                    current: &current,
                    expected: 7,
                    gate: &gate,
                }),
            )
        });
        std::thread::sleep(Duration::from_millis(50));
        // A pause: take the gate and bump the epoch.
        let waiting = Instant::now();
        let guard = gate.lock().unwrap();
        let pause_wait = waiting.elapsed();
        current.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        drop(guard);
        (sender.join().unwrap(), pause_wait)
    });
    assert!(
        pause_wait < FORM_ADMISSION_BUDGET + Duration::from_millis(500),
        "the pause waited {pause_wait:?} for the form gate"
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(result.is_err(), "a request the broker never read succeeded");
    drop(environment);
}

#[test]
fn recasing_keeps_the_cursor_where_the_marker_was() {
    for (replacement, typed, expected, cursor) in [
        ("{{cursor}}straße", ":STR", "STRASSE", 7),
        ("straße{{cursor}} 1", ":STR", "STRASSE 1", 2),
        ("a{{cursor}}ﬁn", ":STR", "AFIN", 3),
        ("{{cursor}}ßa", ":Str", "SSa", 3),
        ("a{{cursor}}ßa", ":Str", "Aßa", 2),
        ("{{cursor}}straße", ":str", "straße", 6),
    ] {
        let config = format!(
            "[[expansion]]\ntrigger = ':str'\nreplacement = '{replacement}'\npropagate_case = true"
        );
        let mut engine = ExpansionEngine::new(Config::parse(&config).unwrap()).unwrap();
        let results = engine.process(InputEvent::Text(typed.into()));
        assert_eq!(results[0].insert, expected, "{replacement}");
        assert_eq!(results[0].cursor_offset, Some(cursor), "{replacement}");

        let mut engine = ExpansionEngine::new(Config::parse(&config).unwrap()).unwrap();
        let pending = engine.process_deferred(InputEvent::Text(typed.into()));
        let Ok(PendingExpansionDispatch::Ready(result)) =
            engine.dispatch_pending_with_policy(pending.into_iter().next().unwrap(), 0)
        else {
            panic!("a static snippet is ready at once");
        };
        assert_eq!(result.insert, expected, "{replacement}");
        assert_eq!(result.cursor_offset, Some(cursor), "{replacement}");
    }
}

#[cfg(unix)]
#[test]
fn a_form_snippet_follows_the_case_its_trigger_was_typed_in() {
    let _helper = FakeFormHelper::new(
        "case",
        // The preview is told the casing too, so it shows what is inserted,
        // but not what was typed: other processes can read arguments.
        r#"case "$2" in *:TK*) exit 1;; *'"case_style":"upper"'*) ;; *) exit 1;; esac
printf '%s' '{"field:name":"Groß"}'"#,
    );
    let config = Config::parse(
        "[[expansion]]\ntrigger = ':tk'\nreplacement = 'Hi {{cursor}}{{field:name}}'\n\
         propagate_case = true",
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    assert!(engine.enable_async_commands());
    engine.set_form_replacement_guarantee(crate::ReplacementGuarantee::VerifiedSurroundingText);
    engine.set_current_window(Some(WindowContext {
        app_id: Some("org.example.Mail".into()),
        title: None,
        instance_id: Some("toplevel-mail-1".into()),
    }));
    let pending = engine.process_deferred(InputEvent::Text(":TK".into()));
    assert_eq!(
        engine.dispatch_pending_with_policy(pending.into_iter().next().unwrap(), 0),
        Ok(PendingExpansionDispatch::Queued)
    );
    let results = wait_for_completion(&mut engine);
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].insert, "HI GROSS");
    assert_eq!(super::CaseStyle::Upper.apply("Hi Groß".into()), "HI GROSS");
    assert_eq!(results[0].cursor_offset, Some(5));
}

/// Apply `result` the way output does: erase before the caret, insert, then
/// move the caret back. Returns the new caret position, in characters.
fn apply_at_caret(document: &mut Vec<char>, caret: usize, result: &ExpansionResult) -> usize {
    let tail = usize::from(result.reinsert_after.is_some());
    let erase = result.matched_text.chars().count() + tail;
    let insert: Vec<char> = result.insert.chars().chain(result.reinsert_after).collect();
    let start = caret - erase;
    let end = start + insert.len();
    document.splice(start..caret, insert);
    end - result.cursor_offset.map_or(0, |offset| offset + tail)
}

/// The character that completes one trigger can be a trigger itself. Two
/// replacements for one key would have the second erase at the caret the
/// first moved, or before a command's output arrives.
#[test]
fn a_boundary_character_that_is_a_trigger_waits_for_the_next_key() {
    let config = "[[expansion]]\ntrigger = 'brb'\nreplacement = 'ba{{cursor}}ck'\n\
                  match_mode = 'word-boundary'\n\
                  [[expansion]]\ntrigger = '~'\nreplacement = 'approx'\n";
    let mut engine = ExpansionEngine::new(Config::parse(config).unwrap()).unwrap();
    let mut document = Vec::new();
    let mut caret = 0;
    for character in "brb~".chars() {
        document.insert(caret, character);
        caret += 1;
        for result in engine.process(InputEvent::TextChar(character)) {
            caret = apply_at_caret(&mut document, caret, &result);
        }
    }
    assert_eq!(document.iter().collect::<String>(), "back~");
    assert_eq!(caret, 2);

    // Without a cursor marker the waiting trigger expands on the next key.
    let config = config.replace("{{cursor}}", "");
    let mut engine = ExpansionEngine::new(Config::parse(&config).unwrap()).unwrap();
    let results = engine.process(InputEvent::Text("brb~".into()));
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].insert, "back");
    let results = engine.process(InputEvent::TextChar(' '));
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].insert, "approx");
    assert_eq!(results[0].reinsert_after, Some(' '));
}

#[test]
fn a_replacement_that_moved_the_caret_leaves_no_delimiter_to_match() {
    let config = "[[expansion]]\ntrigger = 'brb'\nreplacement = 'ba{{cursor}}ck'\n\
                  match_mode = 'word-boundary'\n\
                  [[expansion]]\ntrigger = '.x'\nreplacement = 'DOTX'\n";
    let mut engine = ExpansionEngine::new(Config::parse(config).unwrap()).unwrap();
    assert_eq!(engine.process(InputEvent::Text("brb.".into())).len(), 1);
    // The caret is now inside "ba|ck.", so "x" does not follow the ".".
    assert!(engine.process(InputEvent::Text("x".into())).is_empty());
}

#[test]
fn a_restored_trigger_goes_back_before_the_delimiter_that_completed_it() {
    let config = "[[expansion]]\ntrigger = 'brb'\nreplacement = 'back'\n\
                  match_mode = 'word-boundary'\n\
                  [[expansion]]\ntrigger = 'b !'\nreplacement = 'SPAN'\n";
    let mut engine = ExpansionEngine::new(Config::parse(config).unwrap()).unwrap();
    for whole_result in [false, true] {
        engine.process(InputEvent::Reset);
        let pending = engine
            .process_deferred(InputEvent::Text("brb ".into()))
            .pop()
            .unwrap();
        if whole_result {
            let Ok(PendingExpansionDispatch::Ready(result)) =
                engine.dispatch_pending_with_policy(pending, 0)
            else {
                panic!("a static snippet is ready at once");
            };
            engine.restore_deferred_result(&result);
        } else {
            engine.restore_deferred_match(pending.reservation());
        }
        // The document reads "brb ", so a second delimiter does not complete
        // "brb" again: erasing "brb." would take the wrong characters.
        assert!(
            engine.process(InputEvent::Text(".".into())).is_empty(),
            "whole_result={whole_result}"
        );
    }
}

/// Type random keys into a model document the way a non-exclusive source
/// does (the application receives each key first) and apply, refuse or
/// delay each replacement. Whatever the engine asks to erase must be exactly
/// what precedes the caret.
#[test]
fn random_typing_never_erases_text_that_is_not_the_trigger() {
    use unicode_segmentation::UnicodeSegmentation;

    const ALPHABET: [char; 11] = [
        'a',
        'b',
        'B',
        '.',
        ' ',
        '~',
        'e',
        '\u{301}',
        '\u{1F468}',
        '\u{200d}',
        '\u{1F4BB}',
    ];
    const TRIGGERS: [&str; 14] = [
        "a",
        "ab",
        "ab.",
        ".a",
        "~",
        "b~",
        "b .",
        "aba",
        "é",
        "e\u{301}b",
        "\u{1F4BB}",
        "bb",
        " a",
        "be",
    ];
    const REPLACEMENTS: [&str; 6] = [
        "",
        "ab",
        "a{{cursor}}b",
        "{{cursor}}e",
        "b{{cursor}}",
        "a\u{1F468}\u{200d}\u{1F4BB}{{cursor}}e\u{301}.",
    ];

    /// The document the application shows, split at its caret.
    #[derive(Clone, Debug, Default, PartialEq)]
    struct Document {
        before: String,
        after: String,
    }

    impl Document {
        fn step_left(&mut self, steps: usize) {
            let moved: usize = self
                .before
                .graphemes(true)
                .rev()
                .take(steps)
                .map(str::len)
                .sum();
            let at = self.before.len() - moved;
            self.after.insert_str(0, &self.before[at..]);
            self.before.truncate(at);
        }
    }

    fn window(id: usize) -> InputEvent {
        InputEvent::WindowChanged(Some(WindowContext {
            app_id: Some("app".into()),
            title: None,
            instance_id: Some(id.to_string()),
        }))
    }

    let mut applied = 0;
    let mut late = 0;
    let mut repeated = 0;
    let mut undone = 0;
    let undo_chord = KeyChord::parse("Ctrl+Z").unwrap();
    for seed in 1..=3_000_u64 {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut random = move |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 16) as usize % bound
        };
        let mut config = format!(
            "[settings]\nundo_chord = \"Ctrl+Z\"\nusage_stats = true\nmax_buffer_chars = {}\n",
            3 + random(8)
        );
        let mut used = Vec::new();
        for _ in 0..1 + random(4) {
            let trigger = TRIGGERS[random(TRIGGERS.len())];
            if used.contains(&trigger) {
                continue;
            }
            used.push(trigger);
            config.push_str(&format!(
                "[[expansion]]\ntrigger = '{trigger}'\nreplacement = '{}'\n\
                 match_mode = '{}'\npropagate_case = {}\n",
                REPLACEMENTS[random(REPLACEMENTS.len())],
                ["immediate", "word-boundary"][random(2)],
                random(6) == 0,
            ));
        }
        let Ok(parsed) = Config::parse(&config) else {
            continue;
        };
        let Ok(mut engine) = ExpansionEngine::new(parsed) else {
            continue;
        };
        let mut documents = [Document::default(), Document::default()];
        let mut focused = 0;
        engine.process_deferred(window(focused));
        // Results whose outcome arrives later, or more than once.
        let mut outstanding: Vec<ExpansionResult> = Vec::new();
        let mut settled: Vec<ExpansionResult> = Vec::new();
        let mut uses = 0;
        let mut log = Vec::new();
        for _ in 0..200 {
            // An outcome that was already reported arrives again.
            if !settled.is_empty() && random(4) == 0 {
                let result = &settled[random(settled.len())];
                repeated += 1;
                match random(4) {
                    0 | 1 => engine.commit_applied_expansion(result),
                    2 => engine.commit_emitted_unverified_expansion(result),
                    _ => engine.discard_deferred_result(result),
                }
                log.push("repeated outcome".into());
            }
            let document = &mut documents[focused];
            if random(2) == 0 {
                if let Some(undo) = engine.prepare_undo(&undo_chord) {
                    log.push("undo".into());
                    undone += 1;
                    assert!(
                        document.before.ends_with(undo.matched_text.as_str()),
                        "undo erases {:?} in {document:?}; seed {seed}: {log:?}\n{config}",
                        undo.matched_text
                    );
                    let kept = document.before.len() - undo.matched_text.len();
                    document.before.truncate(kept);
                    document.before.push_str(&undo.insert);
                    engine.commit_undo(&undo);
                    engine.reset_with_unknown_preceding_text();
                }
            }
            let pending = match random(40) {
                0..=4 => {
                    let cluster = document
                        .before
                        .graphemes(true)
                        .next_back()
                        .map_or(0, str::len);
                    document.before.truncate(document.before.len() - cluster);
                    log.push("backspace".to_owned());
                    engine.process_deferred(InputEvent::Backspace)
                }
                5 => {
                    log.push("window".into());
                    focused = 1 - focused;
                    engine.process_deferred(window(focused))
                }
                6 => {
                    // The caret moved by mouse or arrow keys.
                    log.push("reset".into());
                    document.step_left(random(4));
                    engine.process_deferred(InputEvent::Reset)
                }
                7 => {
                    log.push("paused typing".into());
                    engine.process_deferred(InputEvent::PauseChanged(true));
                    document.before.push('a');
                    assert!(engine.process_deferred_char('a').is_empty());
                    engine.process_deferred(InputEvent::PauseChanged(false))
                }
                8 => {
                    log.push("insert".into());
                    if let Ok(result) = engine.prepare_insert(used[random(used.len())]) {
                        document.before.push_str(&result.insert);
                        document.step_left(result.cursor_steps().unwrap_or(0));
                        engine.commit_emitted_unverified_expansion(&result);
                        uses += 1;
                    }
                    Vec::new()
                }
                9 => {
                    // An old outcome: refused, uncertain, or a duplicate.
                    if !outstanding.is_empty() {
                        let result = outstanding.swap_remove(random(outstanding.len()));
                        log.push("late outcome".into());
                        late += 1;
                        if random(2) == 0 {
                            engine.restore_deferred_result(&result);
                        } else {
                            engine.discard_deferred_result(&result);
                        }
                        settled.push(result);
                    }
                    Vec::new()
                }
                choice => {
                    let count = if choice == 10 { 2 + random(3) } else { 1 };
                    let text: String = (0..count)
                        .map(|_| ALPHABET[random(ALPHABET.len())])
                        .collect();
                    document.before.push_str(&text);
                    log.push(format!("{text:?}"));
                    engine.process_deferred(InputEvent::Text(text))
                }
            };
            let current = pending
                .iter()
                .filter(|pending| !pending.is_superseded())
                .count();
            assert!(
                current <= 1,
                "one replacement per event; seed {seed}: {log:?}"
            );
            for pending in pending {
                if pending.is_superseded() {
                    log.push("superseded".into());
                    engine.restore_superseded_match(pending.reservation());
                    continue;
                }
                let fate = random(8);
                if fate == 0 {
                    log.push("refused".into());
                    engine.restore_deferred_match(pending.reservation());
                    continue;
                }
                let Ok(PendingExpansionDispatch::Ready(mut result)) =
                    engine.dispatch_pending_with_policy(pending, 0)
                else {
                    panic!("static snippets are ready at once");
                };
                let document = &mut documents[focused];
                // Keys typed while the host waited are folded in.
                for _ in 0..random(8).saturating_sub(5) {
                    let character = ALPHABET[random(ALPHABET.len())];
                    log.push(format!("fold {character:?}"));
                    document.before.push(character);
                    if let Some(first) = result.reinsert_after.take() {
                        result.fold_typed_suffix(first);
                    }
                    result.fold_typed_suffix(character);
                }
                let mut erase = result.matched_text.to_string();
                let mut insert = result.insert.to_string();
                erase.extend(result.reinsert_after);
                insert.extend(result.reinsert_after);
                assert!(
                    document.before.ends_with(&erase),
                    "erases {erase:?} in {document:?}; seed {seed}: {log:?}\n{config}"
                );
                outstanding.push(result.clone());
                match fate {
                    1 => {
                        log.push("no outcome yet".into());
                        if result.folded_suffix_chars > 0 {
                            // The host replays what it could not fold; the
                            // engine must not assume it saw it.
                            engine.reset_with_unknown_preceding_text();
                        }
                        continue;
                    }
                    2 | 3 => {
                        log.push("not applied".into());
                        engine.restore_deferred_result(&result);
                        continue;
                    }
                    _ => {}
                }
                log.push("applied".into());
                applied += 1;
                let kept = document.before.len() - erase.len();
                document.before.truncate(kept);
                document.before.push_str(&insert);
                // The caret lands where the marker stood, unless what was
                // typed after it joined the cluster there.
                let marker = result.cursor_offset.map(|offset| {
                    let tail: usize = result
                        .insert
                        .graphemes(true)
                        .rev()
                        .take(offset)
                        .map(str::len)
                        .sum();
                    kept + result.insert.len() - tail
                });
                document.step_left(result.cursor_steps().unwrap_or(0));
                if let Some(marker) = marker {
                    let joined =
                        document.before.len().max(marker) - document.before.len().min(marker);
                    assert!(
                        joined == 0
                            || document.before.len() > marker
                                && !format!("{}{}", document.before, document.after)
                                    .grapheme_indices(true)
                                    .any(|(at, _)| at == marker),
                        "caret at {} for a marker at {marker}; seed {seed}: {log:?}",
                        document.before.len()
                    );
                }
                uses += 1;
                if random(2) == 0 {
                    engine.commit_applied_expansion(&result);
                } else {
                    engine.commit_emitted_unverified_expansion(&result);
                }
                outstanding.pop();
                settled.push(result);
            }
        }
        assert_eq!(
            engine.drain_usage_events().len(),
            uses,
            "each use counts once; seed {seed}: {log:?}"
        );
    }
    assert!(applied > 5_000, "only {applied} replacements exercised");
    assert!(late > 2_000, "only {late} late outcomes exercised");
    assert!(repeated > 5_000, "only {repeated} repeated outcomes");
    assert!(undone > 300, "only {undone} undone replacements");
}

/// Dispatch the one static match in `pending`.
fn ready(
    engine: &mut ExpansionEngine,
    mut pending: Vec<PendingExpansionResult>,
) -> ExpansionResult {
    assert_eq!(pending.len(), 1);
    match engine.dispatch_pending_with_policy(pending.pop().unwrap(), 0) {
        Ok(PendingExpansionDispatch::Ready(result)) => result,
        other => panic!("a static snippet is ready at once: {other:?}"),
    }
}

const SETTLEMENT: &str = "[settings]\nundo_chord = 'Ctrl+Z'\nusage_stats = true\n\
    [[expansion]]\ntrigger = ':one'\nreplacement = 'first'\n\
    [[expansion]]\ntrigger = ':two'\nreplacement = 'second'\n\
    [[expansion]]\ntrigger = ':cur'\nreplacement = 'a{{cursor}}b'\n";

/// Every kind of outcome, repeated as a success after the user typed on.
#[test]
fn a_repeated_success_changes_nothing() {
    let chord = KeyChord::parse("Ctrl+Z").unwrap();
    type Settle = fn(&mut ExpansionEngine, &ExpansionResult);
    let firsts: [(&str, Settle, usize); 4] = [
        ("applied", ExpansionEngine::commit_applied_expansion, 1),
        (
            "emitted",
            ExpansionEngine::commit_emitted_unverified_expansion,
            1,
        ),
        ("not applied", ExpansionEngine::restore_deferred_result, 0),
        ("uncertain", ExpansionEngine::discard_deferred_result, 0),
    ];
    let repeats: [Settle; 2] = [
        ExpansionEngine::commit_applied_expansion,
        ExpansionEngine::commit_emitted_unverified_expansion,
    ];
    for (name, first, uses) in firsts {
        for repeat in repeats {
            for (trigger, folded) in [(":one", false), (":one", true), (":cur", false)] {
                let label = format!("{name} {trigger} folded={folded}");
                let mut engine = ExpansionEngine::new(Config::parse(SETTLEMENT).unwrap()).unwrap();
                let pending = engine.process_deferred(InputEvent::Text(trigger.into()));
                let mut old = ready(&mut engine, pending);
                if folded {
                    old.fold_typed_suffix('x');
                }
                first(&mut engine, &old);
                assert_eq!(engine.drain_usage_events().len(), uses, "{label}");

                // A newer partial trigger survives.
                engine.process_deferred(InputEvent::Text(" :tw".into()));
                repeat(&mut engine, &old);
                let pending = engine.process_deferred(InputEvent::Text("o".into()));
                let newer = ready(&mut engine, pending);
                assert_eq!(newer.matched_text, ":two", "{label}");
                // So does a newer reservation, and then its undo record.
                repeat(&mut engine, &old);
                assert!(engine.has_deferred_reservations(), "{label}");
                engine.commit_applied_expansion(&newer);
                repeat(&mut engine, &old);
                let undo = engine.prepare_undo(&chord).expect("newer undo record");
                assert_eq!(undo.matched_text, "second", "{label}");
                assert_eq!(engine.drain_usage_events().len(), 1, "{label}");
            }
        }
    }
}

/// The reservation is gone once later input was processed, but the text did
/// reach the application: the first success still counts.
#[test]
fn a_first_success_after_later_input_counts_once_and_trusts_nothing_older() {
    let chord = KeyChord::parse("Ctrl+Z").unwrap();
    for verified in [true, false] {
        let mut engine = ExpansionEngine::new(Config::parse(SETTLEMENT).unwrap()).unwrap();
        let pending = engine.process_deferred(InputEvent::Text(":one".into()));
        let result = ready(&mut engine, pending);
        engine.process_deferred(InputEvent::Text(" :tw".into()));
        assert!(!engine.has_deferred_reservations());
        for _ in 0..2 {
            if verified {
                engine.commit_applied_expansion(&result);
            } else {
                engine.commit_emitted_unverified_expansion(&result);
            }
        }
        assert_eq!(engine.drain_usage_events().len(), 1);
        assert!(engine.prepare_undo(&chord).is_none());
        // Where "first" went relative to " :tw" is unknown.
        assert!(engine
            .process_deferred(InputEvent::Text("o".into()))
            .is_empty());
    }
}

#[test]
fn a_repeated_success_after_a_reload_changes_nothing() {
    let config = || Config::parse(SETTLEMENT).unwrap();
    let mut old_engine = ExpansionEngine::new(config()).unwrap();
    let pending = old_engine.process_deferred(InputEvent::Text(":one".into()));
    let settled = ready(&mut old_engine, pending);
    old_engine.commit_applied_expansion(&settled);
    let pending = old_engine.process_deferred(InputEvent::Text(":two".into()));
    let in_flight = ready(&mut old_engine, pending);

    let mut engine = ExpansionEngine::new(config()).unwrap();
    engine.inherit_runtime_state(&old_engine);
    engine.commit_emitted_unverified_expansion(&in_flight);
    assert_eq!(engine.drain_usage_events().len(), 1);
    engine.process_deferred(InputEvent::Text(":tw".into()));
    for result in [&settled, &in_flight] {
        engine.commit_applied_expansion(result);
    }
    assert!(engine.drain_usage_events().is_empty());
    assert_eq!(
        engine.process_deferred(InputEvent::Text("o".into())).len(),
        1
    );
}

#[test]
fn outcomes_too_old_to_remember_count_as_repeated() {
    let mut settled = super::state::SettledMatches::default();
    let ids: Vec<_> = (0..1_000)
        .map(|_| super::state::ReservationId::next())
        .collect();
    // One is still waiting while many newer ones settle.
    assert!(ids[1..].iter().all(|id| settled.settle(*id)));
    assert!(ids.iter().all(|id| !settled.settle(*id)));
    assert!(settled.settle(super::state::ReservationId::next()));
}

/// The delimiter typed again after the replacement can join the character
/// before it, so it is not always one more step to the left.
#[test]
fn the_route_limit_counts_cursor_steps_as_output_does() {
    let fixed = crate::InjectorCapabilities {
        full_unicode: true,
        cursor_reposition: false,
        ..Default::default()
    };
    for (insert, offset, delimiter, steps) in [
        ("ab", Some(0), None, 0),
        ("ab", Some(0), Some(' '), 1),
        ("ab", Some(1), Some(' '), 2),
        ("e", Some(0), Some('\u{301}'), 0),
        ("ae", Some(1), Some('\u{301}'), 1),
        ("a\r", Some(0), Some('\n'), 0),
        ("\u{1F468}", Some(0), Some('\u{200d}'), 0),
        ("\u{1F468}\u{200d}", Some(0), Some('\u{1F4BB}'), 0),
        ("\u{1F1E9}", Some(0), Some('\u{1F1EA}'), 0),
        ("\u{1F1E9}\u{1F1EA}", Some(0), Some('\u{1F1EB}'), 1),
        ("ab", None, Some(' '), 0),
    ] {
        let result = ExpansionResult {
            snippet_id: "".into(),
            trigger: "t".into(),
            matched_text: "t".into(),
            insert: insert.into(),
            cursor_offset: offset,
            reinsert_after: delimiter,
            command_backed: false,
            undoable: true,
            folded_suffix_chars: 0,
            reservation: None,
        };
        let label = format!("{insert:?} {offset:?} {delimiter:?}");
        assert_eq!(result.cursor_steps().unwrap_or(0), steps, "{label}");
        let limit = crate::route_limit(&fixed, insert, delimiter, offset);
        assert_eq!(
            limit,
            (steps > 0).then_some(crate::RouteLimit::CursorMove),
            "{label}"
        );
        // The same delimiter folded into the replacement instead.
        if let Some(delimiter) = delimiter.filter(|_| offset.is_some()) {
            let mut folded = result.clone();
            folded.reinsert_after = None;
            folded.fold_typed_suffix(delimiter);
            assert_eq!(folded.cursor_steps(), Some(steps), "folded {label}");
        }
    }
}

#[test]
fn an_insert_between_typed_characters_does_not_complete_a_trigger() {
    let config = "[[expansion]]\ntrigger = ':sig'\nreplacement = 'regards'\n\
                  [[expansion]]\ntrigger = ':x'\nreplacement = 'inserted'\n";
    let mut engine = ExpansionEngine::new(Config::parse(config).unwrap()).unwrap();
    engine.process(InputEvent::Text(":si".into()));
    let result = engine.prepare_insert(":x").unwrap();
    engine.commit_emitted_unverified_expansion(&result);
    // The document reads ":siinserted"; "g" does not complete ":sig".
    assert!(engine.process(InputEvent::Text("g".into())).is_empty());
    assert_eq!(engine.process(InputEvent::Text(":sig".into())).len(), 1);
}

/// `ΐ` is two bytes; upper-cased it is six.
#[test]
fn the_size_limit_applies_to_the_recased_text() {
    for (limit, typed, expands) in [
        (256, ":big", true),
        (256, ":BIG", false),
        (768, ":BIG", true),
        (767, ":BIG", false),
        (259, ":Big", false),
        (260, ":Big", true),
    ] {
        // 128 letters: 256 bytes, 768 upper-cased, 260 with a capital.
        let config = format!(
            "[organization]\nmax_replacement_size = {limit}\n[[expansion]]\ntrigger = ':big'\n\
             replacement = '{}'\npropagate_case = true",
            "ΐ".repeat(128)
        );
        let engine = || ExpansionEngine::new(Config::parse(&config).unwrap()).unwrap();
        let typed_event = || InputEvent::Text(typed.into());
        assert_eq!(
            engine().process(typed_event()).len(),
            usize::from(expands),
            "immediate, {limit} {typed}"
        );
        let mut deferred = engine();
        let pending = deferred.process_deferred(typed_event()).pop().unwrap();
        assert_eq!(
            deferred.dispatch_pending_with_policy(pending, 0).is_ok(),
            expands,
            "deferred, {limit} {typed}"
        );
        // The administrator's separately loaded limit counts the same way.
        let mut administrator = ExpansionEngine::new(
            Config::parse(&config.replace(&format!("= {limit}"), "= 0")).unwrap(),
        )
        .unwrap();
        let pending = administrator.process_deferred(typed_event()).pop().unwrap();
        assert_eq!(
            administrator
                .dispatch_pending_with_policy(pending, limit)
                .is_ok(),
            expands,
            "administrator, {limit} {typed}"
        );
    }
}

/// A command result that arrives late belongs to its own match, not to a
/// newer match of the same trigger.
#[test]
fn a_late_completion_leaves_a_newer_match_of_the_same_trigger_alone() {
    let config = "[[expansion]]\ntrigger = ':x'\nreplacement = ''\n\
                  [expansion.command]\nprogram = '/bin/sh'\nargs = ['-c', 'sleep 0.2; echo x']\n";
    let mut engine = ExpansionEngine::new(Config::parse(config).unwrap()).unwrap();
    assert!(engine.enable_async_commands());
    for text in [":x", "q", ":x"] {
        for pending in engine.process_deferred(InputEvent::Text(text.into())) {
            engine.dispatch_pending_with_policy(pending, 0).unwrap();
        }
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    // The first job is stale: its failure arrives first.
    while engine.command_failures.is_empty() {
        assert!(Instant::now() < deadline);
        assert!(engine.drain_completed_commands().is_empty());
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        engine.has_deferred_reservations(),
        "the stale completion took the newer match's reservation"
    );
    let completed = loop {
        assert!(Instant::now() < deadline);
        if let Some(result) = engine.drain_completed_commands().pop() {
            break result;
        }
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(completed.matched_text, ":x");
    engine.commit_emitted_unverified_expansion(&completed);
    assert!(!engine.has_deferred_reservations());
}

/// Keys typed while evdev waits for the trigger's release are folded into
/// the replacement and never reach the matcher, but the next trigger follows
/// them in the document.
#[test]
fn keys_folded_into_a_replacement_are_context_for_the_next_trigger() {
    let config = "[[expansion]]\ntrigger = ':x'\nreplacement = 'one'\n\
                  match_mode = 'word-boundary'\n\
                  [[expansion]]\ntrigger = ' b'\nreplacement = 'wrong'\n\
                  [[expansion]]\ntrigger = 'ab'\nreplacement = 'right'\n";
    let mut engine = ExpansionEngine::new(Config::parse(config).unwrap()).unwrap();
    let mut results = engine.process_deferred(InputEvent::Text(":x".into()));
    assert!(results.is_empty());
    results = engine.process_deferred_char(' ');
    let Ok(PendingExpansionDispatch::Ready(mut result)) =
        engine.dispatch_pending_with_policy(results.pop().unwrap(), 0)
    else {
        panic!("a static snippet is ready at once");
    };
    let delimiter = result.reinsert_after.take().unwrap();
    result.fold_typed_suffix(delimiter);
    result.fold_typed_suffix('a');
    engine.commit_emitted_unverified_expansion(&result);
    // The document is "one a": " b" is not what precedes the caret.
    let next = engine.process_deferred_char('b');
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].matched_text, "ab");
}

/// Command output is cached as the command wrote it; each use is held to the
/// limit as it is cased, from the worker and from the cache alike.
#[test]
fn the_size_limit_applies_to_recased_command_output() {
    let config = format!(
        "[organization]\nmax_replacement_size = 256\n[[expansion]]\ntrigger = ':big'\n\
         replacement = ''\npropagate_case = true\n[expansion.command]\n\
         program = '/bin/echo'\nargs = ['-n', '{}']\ncache_ms = 60000\n",
        "ΐ".repeat(128)
    );
    let mut engine = ExpansionEngine::new(Config::parse(&config).unwrap()).unwrap();
    assert!(engine.enable_async_commands());
    // Upper from the worker, then upper and lower from the cache.
    for (typed, queued, fits) in [
        (":BIG", true, false),
        (":BIG", false, false),
        (":big", false, true),
    ] {
        engine.process(InputEvent::Reset);
        let pending = engine
            .process_deferred(InputEvent::Text(typed.into()))
            .pop()
            .unwrap();
        let failures = engine.command_failures.len();
        match engine.dispatch_pending_with_policy(pending, 0) {
            Ok(PendingExpansionDispatch::Queued) => {
                assert!(queued, "{typed} should have come from the cache");
                let deadline = Instant::now() + Duration::from_secs(10);
                while engine.command_failures.len() == failures {
                    assert!(Instant::now() < deadline);
                    assert!(engine.drain_completed_commands().is_empty());
                    thread::sleep(Duration::from_millis(5));
                }
                assert!(!fits);
            }
            Ok(PendingExpansionDispatch::Ready(result)) => {
                assert!(fits && !queued, "{typed}");
                assert_eq!(result.insert.len(), 256);
            }
            Err(error) => {
                assert!(!fits && !queued, "{typed}");
                assert_eq!(error.kind(), CommandErrorKind::OutputTooLarge);
            }
        }
    }
}

/// Types `before` a word-boundary trigger and returns how often it expanded.
fn word_boundary_matches_after(before: &[InputEvent]) -> usize {
    let config = Config::parse(
        r#"
        [[expansion]]
        trigger = "sig"
        replacement = "Regards"
        match_mode = "word-boundary"
        "#,
    )
    .unwrap();
    let mut engine = ExpansionEngine::new(config).unwrap();
    for event in before {
        assert!(engine.process_deferred(event.clone()).is_empty());
    }
    engine
        .process_deferred(InputEvent::Text("sig ".into()))
        .len()
}

#[test]
fn backspace_over_enter_or_tab_rejoins_unknown_text() {
    use InputEvent::{Backspace, Text};
    for key in ["\n", "\r", "\t"] {
        // `con`, Enter, Backspace: the cursor is after `con` again.
        assert_eq!(
            word_boundary_matches_after(&[Text("con".into()), Text(key.into()), Backspace]),
            0,
            "{key:?}"
        );
        // The same after deleting text typed on the new line first.
        assert_eq!(
            word_boundary_matches_after(&[
                Text("con".into()),
                Text(key.into()),
                Text("x".into()),
                Backspace,
                Backspace,
            ]),
            0,
            "{key:?}"
        );
        // A boundary typed after rejoining makes the trigger match again.
        assert_eq!(
            word_boundary_matches_after(&[
                Text("con".into()),
                Text(key.into()),
                Backspace,
                Text(" ".into()),
            ]),
            1,
            "{key:?}"
        );
        // Deleting only what was typed on the new line stays on it.
        assert_eq!(
            word_boundary_matches_after(&[
                Text("con".into()),
                Text(key.into()),
                Text("x".into()),
                Backspace,
            ]),
            1,
            "{key:?}"
        );
    }
}

#[test]
fn backspace_at_an_ordinary_start_of_input_keeps_the_boundary() {
    use InputEvent::{Backspace, Reset, Text};
    // Clearing a field often presses Backspace once too often, and a
    // select-all before it arrives as a reset.
    assert_eq!(word_boundary_matches_after(&[Backspace]), 1);
    assert_eq!(
        word_boundary_matches_after(&[Text("ab".into()), Backspace, Backspace, Backspace]),
        1
    );
    assert_eq!(
        word_boundary_matches_after(&[Text("con\n".into()), Reset, Backspace]),
        1
    );
}
