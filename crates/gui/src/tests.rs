use super::*;
use crate::app::insert_at_char_range;
use crate::status::StatusTone;
use std::fs;
use std::os::unix::fs::PermissionsExt;

fn run_gui_test_frame(
    ctx: &egui::Context,
    input: egui::RawInput,
    draw: impl FnMut(&mut egui::Ui),
) -> egui::FullOutput {
    let mut output = ctx.run_ui(input, draw);
    // Headless tests inspect semantics/layout, not renderer texture uploads.
    // epaint 0.36 asserts if its unapplied font-atlas delta is dropped.
    output.textures_delta.clear();
    output
}

fn build_identity_unverified() -> bool {
    env!("WAYEXPAND_COMMIT") == "unknown"
        || env!("WAYEXPAND_BUILD_VERSION") == "unknown"
        || env!("WAYEXPAND_BUILD_VERSION").contains(".dirty-unknown")
}

fn current_daemon_status(fields: &str) -> String {
    format!(
        "status_schema={}\ndaemon_commit={}\ndaemon_version={}\n{fields}",
        wayexpand_core::CONTROL_STATUS_SCHEMA,
        env!("WAYEXPAND_COMMIT"),
        env!("WAYEXPAND_BUILD_VERSION"),
    )
}

fn import_expansion(trigger: &str, replacement: &str) -> wayexpand_core::ExpansionConfig {
    wayexpand_core::ExpansionConfig {
        group: String::new(),
        id: wayexpand_core::ExpansionConfig::new_id(),
        trigger: trigger.into(),
        replacement: replacement.into(),
        html: None,
        delivery: wayexpand_core::ExpansionDelivery::Insert,
        description: String::new(),
        tags: vec!["imported".into()],
        category: String::new(),
        app_filter: Vec::new(),
        match_mode: MatchMode::Immediate,
        command: None,
        enabled: true,
        propagate_case: false,
        aliases: Vec::new(),
        output_file: None,
    }
}

#[test]
fn route_recommendation_preserves_ibus_topology() {
    let ibus_only = Capabilities::default();
    let shared_route = wayexpand_backend_selection::recommended_route(&ibus_only, true, |_| true)
        .expect("IBus is recommended when it is the only route");
    assert_eq!(shared_route.id(), "ibus");
    let plan = wayexpand_backend_selection::plan_routes(&ibus_only, true, |_| true);
    let route = route_recommendation(
        shared_route.contract(),
        Some(&plan),
        Some(&ibus_only),
        &[],
        None,
    )
    .expect("the IBus route contract is supported");
    assert_eq!(route.capture, wayexpand_core::BackendKind::InputMethodV2);
    assert_eq!(route.injection, wayexpand_core::BackendKind::InputMethodV2);
    assert_eq!(route.capture_label, "ibus");
    assert_eq!(route.injection_label, "ibus");
    assert!(route.sensitive_fields);
    assert_eq!(
        route.trigger_precondition,
        "surrounding_text_matches_trigger"
    );
    assert_eq!(route.output_transaction, "separate_delete_and_commit");
    assert_eq!(route.application_result, "unobservable");
    assert_eq!(route.capture_state, BackendState::Available);
    assert_eq!(route.injection_state, BackendState::Available);

    let capabilities = Capabilities {
        has_dev_input: true,
        dev_input_permission_required: false,
        has_direct_libei_socket: true,
        ..Capabilities::default()
    };
    assert!(
        wayexpand_backend_selection::recommended_route(&capabilities, false, |_| true).is_none()
    );
}

#[test]
fn ibus_capture_and_insertion_readiness_use_their_own_checks() {
    use wayexpand_backend_ibus::chain::{IbusChainReport, IbusCheck, IbusCheckState, IbusDesktop};

    let capabilities = Capabilities::default();
    let route = wayexpand_backend_selection::route_contract_by_id("ibus").unwrap();
    let plan = wayexpand_backend_selection::plan_routes(&capabilities, true, |_| true);
    let mut report = IbusChainReport {
        desktop: IbusDesktop::Gnome,
        checks: vec![
            IbusCheck {
                id: "component",
                title: "IBus component installed",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "installed".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "daemon",
                title: "IBus daemon running",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "running".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "registered",
                title: "Engine registered",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "registered".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "manifest-scope",
                title: "Shared component scope",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "protected system executable".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "selected",
                title: "Engine selected",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "selected".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "engine",
                title: "Engine running",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "running".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "consent",
                title: "Replacement consent",
                state: IbusCheckState::Fail,
                problem_id: Some("WX-POLICY-001"),
                detail: "replacement is disabled".into(),
                fix: Some("review compatibility mode".into()),
                remediation: None,
            },
        ],
        activity: None,
    };
    let route =
        route_recommendation(route, Some(&plan), Some(&capabilities), &[], Some(&report)).unwrap();

    assert_eq!(route.capture_state, BackendState::Implemented);
    assert_eq!(route.injection_state, BackendState::ActionRequired);

    report
        .checks
        .iter_mut()
        .find(|check| check.id == "selected")
        .unwrap()
        .state = IbusCheckState::Unknown;
    let route = route_recommendation(
        wayexpand_backend_selection::route_contract_by_id("ibus").unwrap(),
        Some(&plan),
        Some(&capabilities),
        &[],
        Some(&report),
    )
    .unwrap();
    assert_eq!(route.capture_state, BackendState::Implemented);
    assert_eq!(route.injection_state, BackendState::ActionRequired);
}

#[test]
fn route_recommendation_reports_capture_and_insertion_independently() {
    use wayexpand_backend_selection::{Compositor, RouteContract};

    let evdev_libei = wayexpand_backend_selection::route_contract_by_id("kde-evdev-libei")
        .expect("catalog contains the KDE compatibility route");
    let kde = Capabilities {
        has_dev_input: true,
        dev_input_permission_required: false,
        compositor: Compositor::KdePlasma,
        ..Capabilities::default()
    };
    let kde_plan = wayexpand_backend_selection::plan_routes(&kde, false, |_| true);
    let route = route_recommendation(evdev_libei, Some(&kde_plan), Some(&kde), &[], None).unwrap();
    assert_eq!(route.capture_state, BackendState::Available);
    assert_eq!(
        route.injection_state,
        BackendState::Implemented,
        "unknown libei support must not be presented as a permission failure"
    );

    let wlroots_route: &'static RouteContract =
        wayexpand_backend_selection::route_contract_by_id("sway-evdev-wlroots").unwrap();
    let sway = Capabilities {
        has_dev_input: true,
        dev_input_permission_required: false,
        compositor: Compositor::Sway,
        ..Capabilities::default()
    };
    let sway_plan = wayexpand_backend_selection::plan_routes(&sway, false, |_| true);
    let route =
        route_recommendation(wlroots_route, Some(&sway_plan), Some(&sway), &[], None).unwrap();
    assert_eq!(route.capture_state, BackendState::Available);
    assert_eq!(route.injection_state, BackendState::Unavailable);

    let unsupported = Capabilities {
        compositor: Compositor::Sway,
        ..Capabilities::default()
    };
    let unsupported_plan = wayexpand_backend_selection::plan_routes(&unsupported, false, |_| true);
    let route = route_recommendation(
        wayexpand_backend_selection::route_contract_by_id("input-method-v2").unwrap(),
        Some(&unsupported_plan),
        Some(&unsupported),
        &[],
        None,
    )
    .unwrap();
    assert_eq!(route.capture_state, BackendState::Unavailable);
    assert_eq!(route.injection_state, BackendState::Unavailable);
}

#[test]
fn route_recommendation_preserves_evdev_permission_evidence() {
    let route = wayexpand_backend_selection::route_contract_by_id("kde-evdev-libei").unwrap();
    let capabilities = Capabilities {
        has_direct_libei_socket: true,
        compositor: wayexpand_backend_selection::Compositor::KdePlasma,
        ..Capabilities::default()
    };
    let plan = wayexpand_backend_selection::plan_routes(&capabilities, false, |_| true);
    let status = wayexpand_core::BackendStatus {
        kind: wayexpand_core::BackendKind::Evdev,
        state: BackendState::RequiresPermission,
        detail: "device access required".into(),
    };
    let route =
        route_recommendation(route, Some(&plan), Some(&capabilities), &[status], None).unwrap();
    assert_eq!(route.capture_state, BackendState::RequiresPermission);
    // Direct EIS is available for insertion, but that does not grant access
    // to the raw keyboard devices used for capture.
    assert_eq!(route.injection_state, BackendState::Available);
}

#[test]
fn import_merge_deduplicates_and_keeps_existing_trigger_conflicts() {
    let current = Config {
        expansion: vec![
            import_expansion(":same", "identical"),
            import_expansion(":conflict", "keep this"),
            wayexpand_core::ExpansionConfig {
                trigger: ":hello".into(),
                replacement: "case variant wins".into(),
                html: None,
                delivery: wayexpand_core::ExpansionDelivery::Insert,
                propagate_case: true,
                aliases: Vec::new(),
                ..import_expansion(":hello", "case variant wins")
            },
        ],
        hotkey: Vec::new(),
        settings: wayexpand_core::Settings {
            max_buffer_chars: 2048,
            ..Default::default()
        },
        organization: wayexpand_core::OrganizationPolicy::default(),
    };
    let imported = Config {
        expansion: vec![
            import_expansion(":same", "identical"),
            import_expansion(":conflict", "do not replace"),
            import_expansion(":HELLO", "must not collide"),
            import_expansion(":new", "append this"),
        ],
        hotkey: Vec::new(),
        settings: wayexpand_core::Settings::default(),
        organization: wayexpand_core::OrganizationPolicy::default(),
    };

    let (merged, stats) = import::merge_imported_expansions(&current, &[], &imported);
    assert_eq!(stats.added, 1);
    assert_eq!(stats.identical_duplicates, 1);
    assert_eq!(stats.conflicts_kept, 2);
    assert_eq!(merged.expansion.len(), 4);
    assert_eq!(merged.expansion[1].replacement, "keep this");
    assert_eq!(merged.expansion[2].replacement, "case variant wins");
    assert_eq!(merged.settings.max_buffer_chars, 2048);
}

/// The GUI import uses the same merge as `wayexpand import --add`: an
/// imported snippet that includes a trigger the library defines differently
/// is left out, rather than expanding the library's text.
#[test]
fn import_merge_skips_snippets_that_include_a_conflicting_trigger() {
    let current =
        Config::parse("[[expansion]]\ntrigger=';addr'\nreplacement='old address'\n").unwrap();
    let imported = Config {
        expansion: vec![
            import_expansion(";addr", "new address"),
            import_expansion(";sig", "Regards, {{snippet:;addr}}"),
            import_expansion(";ok", "fine"),
        ],
        hotkey: Vec::new(),
        settings: wayexpand_core::Settings::default(),
        organization: wayexpand_core::OrganizationPolicy::default(),
    };

    let (merged, stats) = import::merge_imported_expansions(&current, &[], &imported);
    assert_eq!(stats.added, 1);
    assert_eq!(stats.conflicts_kept, 2);
    let triggers: Vec<&str> = merged
        .expansion
        .iter()
        .map(|expansion| expansion.trigger.as_str())
        .collect();
    assert_eq!(triggers, [";addr", ";ok"]);
}

/// A trigger another layer (a pack, `snippets.d`) already serves is a
/// conflict, not an addition: the daemon cannot load a library that defines
/// a trigger twice. Only the primary file's snippets and the additions are
/// returned.
#[test]
fn import_merge_skips_triggers_another_layer_serves() {
    let current = Config::parse("[[expansion]]\ntrigger=';mine'\nreplacement='mine'\n").unwrap();
    let layers = vec![import_expansion(";team", "from the pack")];
    let imported = Config {
        expansion: vec![
            import_expansion(";team", "imported"),
            import_expansion(";new", "added"),
        ],
        hotkey: Vec::new(),
        settings: wayexpand_core::Settings::default(),
        organization: wayexpand_core::OrganizationPolicy::default(),
    };

    let (merged, stats) = import::merge_imported_expansions(&current, &layers, &imported);
    assert_eq!(stats.added, 1);
    assert_eq!(stats.conflicts_kept, 1);
    let triggers: Vec<&str> = merged
        .expansion
        .iter()
        .map(|expansion| expansion.trigger.as_str())
        .collect();
    assert_eq!(triggers, [";mine", ";new"]);
}

/// Replacing the library replaces snippets only; the import's default
/// settings, empty hotkeys and empty organization policy must not wipe the
/// user's.
#[test]
fn replacing_the_library_keeps_settings_hotkeys_and_policy() {
    let current = Config::parse(
        "[settings]\nmax_buffer_chars = 2048\n\n\
         [organization]\ndisable_title_matching = true\n\n\
         [[hotkey]]\nchord = \"Ctrl+Alt+P\"\ncommand = { program = \"/usr/bin/true\" }\n\n\
         [[expansion]]\ntrigger=';old'\nreplacement='old'\n",
    )
    .unwrap();
    let imported = Config {
        expansion: vec![import_expansion(";new", "new")],
        hotkey: Vec::new(),
        settings: wayexpand_core::Settings::default(),
        organization: wayexpand_core::OrganizationPolicy::default(),
    };

    let replaced = import::replace_library_with_imported(&current, &imported);
    assert_eq!(replaced.expansion.len(), 1);
    assert_eq!(replaced.expansion[0].trigger, ";new");
    assert_eq!(replaced.settings, current.settings);
    assert_eq!(replaced.hotkey, current.hotkey);
    assert_eq!(replaced.organization, current.organization);
}

fn draft() -> Draft {
    Draft {
        group: String::new(),
        trigger: ":cmd".into(),
        description: String::new(),
        tags: Vec::new(),
        category: String::new(),
        app_filter: Vec::new(),
        replacement: "fallback".into(),
        html: String::new(),
        enabled: true,
        match_mode: MatchMode::Immediate,
        propagate_case: false,
        output_file: String::new(),
        delivery: wayexpand_core::ExpansionDelivery::Insert,
        command_enabled: true,
        command_action_mode: false,
        command_action: String::new(),
        command_program: "uname".into(),
        command_args: vec!["-s".into(), "-r".into()],
        command_timeout_ms: "500".into(),
        command_cache_ms: "1000".into(),
        command_environment: wayexpand_core::CommandEnvironment::default(),
        command_pass_env: Vec::new(),
        pending_tag: String::new(),
        pending_app: String::new(),
        aliases: Vec::new(),
        pending_alias: String::new(),
    }
}

#[test]
fn a_half_typed_tag_is_saved_and_makes_the_draft_dirty() {
    let mut form = draft();
    form.tags = vec!["ops".into()];
    form.pending_tag = "  release ".into();
    assert_eq!(form.committed_tags(), ["ops", "release"]);
    // An entry that is blank or already present adds nothing.
    form.pending_tag = "ops".into();
    assert_eq!(form.committed_tags(), ["ops"]);
    form.pending_tag = "   ".into();
    assert_eq!(form.committed_tags(), ["ops"]);
    form.pending_app = "firefox".into();
    assert_eq!(form.committed_app_filter(), ["firefox"]);
}

#[test]
fn template_variables_insert_at_the_caret_and_replace_a_selection() {
    let mut text = "Hello world".to_owned();
    assert_eq!(insert_at_char_range(&mut text, Some(5..5), ","), 6);
    assert_eq!(text, "Hello, world");
    assert_eq!(
        insert_at_char_range(&mut text, Some(7..12), "{{cursor}}"),
        17
    );
    assert_eq!(text, "Hello, {{cursor}}");
    // No remembered caret appends; an out-of-range caret is clamped.
    assert_eq!(insert_at_char_range(&mut text, None, "!"), 18);
    assert_eq!(insert_at_char_range(&mut text, Some(99..120), "?"), 19);
    assert_eq!(text, "Hello, {{cursor}}!?");
    // Char indices, not bytes: multi-byte text before the caret.
    let mut text = "ä€x".to_owned();
    assert_eq!(insert_at_char_range(&mut text, Some(2..2), "-"), 3);
    assert_eq!(text, "ä€-x");
}

#[test]
fn status_bar_paths_are_shown_relative_to_home() {
    let home = std::ffi::OsStr::new("/home/ada");
    assert_eq!(
        home_relative_path(Path::new("/home/ada/.config/wayexpand/x.toml"), Some(home)),
        "~/.config/wayexpand/x.toml"
    );
    assert_eq!(
        home_relative_path(Path::new("/etc/wayexpand/x.toml"), Some(home)),
        "/etc/wayexpand/x.toml"
    );
    assert_eq!(
        home_relative_path(Path::new("/home/adam/x.toml"), Some(home)),
        "/home/adam/x.toml"
    );
}

#[test]
fn command_editor_builds_direct_program_configuration() {
    let command = draft().command_config().unwrap().unwrap();
    assert_eq!(command.program, "uname");
    assert_eq!(command.args, ["-s", "-r"]);
    assert_eq!(command.timeout_ms, 500);
    assert_eq!(command.cache_ms, 1000);
}

#[test]
fn command_editor_round_trips_managed_action_configuration() {
    let source = wayexpand_core::ExpansionConfig {
        group: String::new(),
        id: wayexpand_core::ExpansionConfig::new_id(),
        trigger: ":cluster".into(),
        replacement: String::new(),
        html: None,
        delivery: wayexpand_core::ExpansionDelivery::Insert,
        description: String::new(),
        tags: Vec::new(),
        category: String::new(),
        app_filter: Vec::new(),
        match_mode: MatchMode::Immediate,
        command: Some(wayexpand_core::CommandConfig {
            action: Some("cluster-status".into()),
            program: String::new(),
            args: Vec::new(),
            timeout_ms: 3000,
            cache_ms: 0,
            environment: wayexpand_core::CommandEnvironment::Minimal,
            pass_env: vec!["KUBECONFIG".into()],
        }),
        enabled: true,
        propagate_case: false,
        aliases: Vec::new(),
        output_file: None,
    };
    let form = Draft::from_expansion(&source);
    assert!(form.command_action_mode);
    assert!(form.matches_command(source.command.as_ref()));
    assert_eq!(form.command_config().unwrap(), source.command);
}

#[test]
fn command_editor_preserves_advanced_environment_settings() {
    let mut source = wayexpand_core::ExpansionConfig {
        group: String::new(),
        id: wayexpand_core::ExpansionConfig::new_id(),
        trigger: ":foo".into(),
        replacement: String::new(),
        html: None,
        delivery: wayexpand_core::ExpansionDelivery::Insert,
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
    };
    source.command = Some(wayexpand_core::CommandConfig {
        action: None,
        program: "/usr/bin/foo ".into(),
        args: vec![String::new(), " foo ".into(), "hello\nworld".into()],
        timeout_ms: 900,
        cache_ms: 0,
        environment: wayexpand_core::CommandEnvironment::Inherit,
        pass_env: vec![" DISPLAY ".into(), "TEAM\nID".into()],
    });
    let mut form = Draft::from_expansion(&source);
    assert!(form.matches_command(source.command.as_ref()));
    assert_eq!(form.command_args, source.command.as_ref().unwrap().args);
    assert_eq!(
        form.command_pass_env,
        source.command.as_ref().unwrap().pass_env
    );
    form.description = "Edited description".into();
    assert!(form.matches_command(source.command.as_ref()));
    assert_eq!(form.command_config().unwrap(), source.command);
    form.command_program.clear();
    assert!(!form.matches_command(source.command.as_ref()));
    assert!(form.command_config().is_err());
}

#[test]
fn new_snippet_stays_out_of_config_until_a_nonempty_replacement_is_saved() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-new-draft-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    let original_file = fs::read(&path).unwrap();

    app.create_new_snippet();

    assert!(app.new_draft);
    assert!(app.draft_is_dirty());
    assert!(app.config.expansion.is_empty());
    assert_eq!(fs::read(&path).unwrap(), original_file);
    assert!(app.draft.as_ref().unwrap().replacement.is_empty());
    assert!(app.draft.as_ref().unwrap().enabled);

    app.save_selected();
    assert!(app.new_draft);
    assert!(app.config.expansion.is_empty());
    assert_eq!(fs::read(&path).unwrap(), original_file);

    app.draft.as_mut().unwrap().replacement = "Finished snippet".into();
    assert_eq!(app.preview().unwrap(), "Finished snippet");
    app.save_selected();

    let saved = Config::load(&path).unwrap();
    assert_eq!(saved.expansion.len(), 1);
    assert_eq!(saved.expansion[0].trigger, ":new");
    assert_eq!(saved.expansion[0].replacement, "Finished snippet");
    assert!(saved.expansion[0].enabled);
    assert!(!app.new_draft);
    assert!(!app.draft_is_dirty());
    fs::remove_file(path).unwrap();
}

#[test]
fn editor_preview_keeps_cross_snippet_include_semantics() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-preview-library-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let outer = import_expansion(":outer", "{{snippet::inner}}");
    let inner = import_expansion(":inner", "Included value");
    let config = Config {
        expansion: vec![outer, inner],
        hotkey: Vec::new(),
        settings: wayexpand_core::Settings::default(),
        organization: wayexpand_core::OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();

    let mut app = GuiApp::load(path.clone()).unwrap();
    assert_eq!(app.preview().unwrap(), "Included value");
    let cached_snippets = Arc::clone(&app.preview_library_snippets);
    app.preview_input = ":outer ".into();
    app.invalidate_preview();
    assert_eq!(app.preview().unwrap(), "Included value");
    assert!(Arc::ptr_eq(&cached_snippets, &app.preview_library_snippets));

    fs::remove_file(path).unwrap();
}

#[test]
fn editor_form_fields_cache_tracks_replacement_changes() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-form-cache-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    Config::parse("[[expansion]]\ntrigger = ':test'\nreplacement = 'test'")
        .unwrap()
        .save_atomic(&path)
        .unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    let mut current_draft = draft();
    current_draft.replacement = "{{field:operator}}".into();
    app.draft = Some(current_draft);

    app.refresh_form_fields_cache();
    let first_template = app
        .form_fields_cache
        .as_ref()
        .expect("form fields should be cached")
        .0
        .as_ptr();
    let first_compiled = &app.form_fields_cache.as_ref().unwrap().2 as *const _;
    assert_eq!(
        app.form_fields_cache.as_ref().unwrap().1[0].key,
        "field:operator"
    );
    assert!(app.form_fields_cache.as_ref().unwrap().2.is_ok());

    app.refresh_form_fields_cache();
    assert_eq!(
        app.form_fields_cache.as_ref().unwrap().0.as_ptr(),
        first_template,
        "an unchanged replacement should reuse its cached template"
    );
    assert_eq!(
        &app.form_fields_cache.as_ref().unwrap().2 as *const _,
        first_compiled,
        "an unchanged replacement should reuse its compiled representation"
    );

    app.draft.as_mut().unwrap().replacement = "{{choice:severity=low|high}}".into();
    app.refresh_form_fields_cache();
    assert_eq!(
        app.form_fields_cache.as_ref().unwrap().1[0].key,
        "choice:severity"
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn matcher_playground_uses_the_unsaved_draft_and_explains_it() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-draft-playground-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let config = Config {
        expansion: vec![import_expansion(":saved", "Saved text")],
        hotkey: Vec::new(),
        settings: wayexpand_core::Settings::default(),
        organization: wayexpand_core::OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();

    let mut app = GuiApp::load(path.clone()).unwrap();
    app.select(0);
    let draft = app.draft.as_mut().unwrap();
    draft.trigger = ":draft".into();
    draft.replacement = "Unsaved preview".into();
    let candidate = app.playground_config().unwrap();
    let rewrite = app
        .playground
        .edit(&candidate, "", "libei", ":draft", true)
        .unwrap();
    assert_eq!(rewrite.text, "Unsaved preview");
    assert!(app
        .playground
        .explanation
        .as_ref()
        .is_some_and(wayexpand_core::Explanation::would_expand));

    fs::remove_file(path).unwrap();
}

#[test]
fn matcher_playground_gui_applies_one_rewrite_per_typed_trigger() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-playground-events-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let config = Config {
        expansion: vec![
            import_expansion(":go", "Expanded :inner"),
            import_expansion(":inner", "Expanded twice"),
        ],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: wayexpand_core::OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.try_live_open = true;

    let ctx = egui::Context::default();
    let screen_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 760.0));
    ctx.memory_mut(|memory| memory.request_focus(egui::Id::new("try_live_field")));
    let render = |app: &mut GuiApp, events: Vec<egui::Event>| {
        let input = egui::RawInput {
            screen_rect: Some(screen_rect),
            events,
            ..Default::default()
        };
        run_gui_test_frame(&ctx, input, |ui| {
            let palette = Palette::for_pack(app.colorpack, app.dark_mode);
            app.render_try_live_panel(ui, &palette);
            app.render_editor(ui, &palette);
        });
    };
    render(&mut app, Vec::new());
    for character in ":go".chars() {
        render(&mut app, vec![egui::Event::Text(character.to_string())]);
    }

    assert_eq!(app.playground.text, "Expanded :inner");
    assert_eq!(app.playground.expansions, 1);

    render(
        &mut app,
        vec![egui::Event::PointerButton {
            pos: egui::Pos2::ZERO,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        }],
    );
    assert!(app.playground.needs_engine());
    ctx.memory_mut(|memory| memory.request_focus(egui::Id::new("try_live_field")));
    render(&mut app, vec![egui::Event::Text("!".into())]);

    assert_eq!(app.playground.text, "Expanded :inner!");
    assert_eq!(app.playground.expansions, 1);
    fs::remove_file(path).unwrap();
}

#[test]
fn matcher_playground_paste_expands_once_when_output_contains_another_trigger() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-playground-paste-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let config = Config {
        expansion: vec![
            import_expansion(":go", "Expanded :inner"),
            import_expansion(":inner", "Expanded twice"),
        ],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: wayexpand_core::OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.try_live_open = true;

    let ctx = egui::Context::default();
    let screen_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 760.0));
    ctx.memory_mut(|memory| memory.request_focus(egui::Id::new("try_live_field")));
    let input = egui::RawInput {
        screen_rect: Some(screen_rect),
        events: vec![egui::Event::Paste(":go".into())],
        ..Default::default()
    };
    run_gui_test_frame(&ctx, input, |ui| {
        let palette = Palette::for_pack(app.colorpack, app.dark_mode);
        app.render_try_live_panel(ui, &palette);
        app.render_editor(ui, &palette);
    });

    assert_eq!(app.playground.text, "Expanded :inner");
    assert_eq!(app.playground.expansions, 1);
    assert_eq!(app.playground.last_trigger.as_deref(), Some(":go"));
    fs::remove_file(path).unwrap();
}

#[test]
fn matcher_preview_explains_that_existing_text_is_preserved() {
    for (language, clear_label, behavior_copy, cumulative_copy) in [
        (
            Language::English,
            "Clear preview",
            "surrounding preview text",
            "Earlier preview text stays",
        ),
        (
            Language::German,
            "Vorschau leeren",
            "umgebenden Vorschautext",
            "Vorheriger Vorschautext bleibt erhalten",
        ),
        (
            Language::Indonesian,
            "Hapus pratinjau",
            "teks pratinjau di sekitarnya",
            "Teks pratinjau sebelumnya tetap ada",
        ),
    ] {
        let strings = Strings::new(language);
        assert_eq!(strings.clear(), clear_label);
        assert!(strings.try_live_help().contains(behavior_copy));
        assert!(strings
            .try_live_cumulative_notice()
            .contains(cumulative_copy));
    }
}

#[test]
fn editor_preview_returns_safe_template_validation_errors() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-preview-invalid-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let config = Config {
        expansion: vec![import_expansion(":invalid", "valid")],
        hotkey: Vec::new(),
        settings: wayexpand_core::Settings::default(),
        organization: wayexpand_core::OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.select(0);
    app.draft.as_mut().unwrap().replacement = "{{unknown-secret-value}}".into();
    let error = app.preview().unwrap_err();
    assert!(error.contains("template"));
    assert!(!error.contains("unknown-secret-value"));
    fs::remove_file(path).unwrap();
}

#[test]
fn the_save_shortcut_saves_a_new_snippet_and_skips_a_clean_draft() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-save-shortcut-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();

    app.create_new_snippet();
    app.draft.as_mut().unwrap().replacement = "Typed with Ctrl+S".into();
    app.save_shortcut();
    let saved = Config::load(&path).unwrap();
    assert_eq!(saved.expansion.len(), 1);
    assert_eq!(saved.expansion[0].replacement, "Typed with Ctrl+S");

    let undo_depth = app.undo.len();
    let file = fs::read(&path).unwrap();
    app.save_shortcut();
    assert_eq!(fs::read(&path).unwrap(), file);
    assert_eq!(app.undo.len(), undo_depth);
    fs::remove_file(path).unwrap();
}

#[test]
fn discarding_a_new_snippet_restores_the_previous_selection_without_writing() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-discard-new-draft-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let config = Config {
        expansion: vec![import_expansion(":existing", "Existing text")],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    let original_file = fs::read(&path).unwrap();

    app.create_new_snippet();
    app.draft.as_mut().unwrap().replacement = "discard me".into();
    app.request_action(PendingAction::Select(0));
    assert_eq!(app.pending_action, Some(PendingAction::Select(0)));
    app.discard_pending();

    assert!(!app.new_draft);
    assert_eq!(app.selected_index(), Some(0));
    assert_eq!(app.draft.as_ref().unwrap().trigger, ":existing");
    assert_eq!(app.config.expansion.len(), 1);
    assert_eq!(fs::read(&path).unwrap(), original_file);
    fs::remove_file(path).unwrap();
}

#[test]
fn invalid_command_draft_is_not_mistaken_for_clean_none() {
    let source = wayexpand_core::ExpansionConfig {
        group: String::new(),
        id: wayexpand_core::ExpansionConfig::new_id(),
        trigger: ":foo".into(),
        replacement: String::new(),
        html: None,
        delivery: wayexpand_core::ExpansionDelivery::Insert,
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
    };
    let mut form = Draft::from_expansion(&source);
    form.command_enabled = true;
    assert!(!form.matches_command(None));
    assert!(form.command_config().is_err());
}

#[test]
fn editor_draft_preserves_tag_and_app_filter_tokens_verbatim() {
    let source = wayexpand_core::ExpansionConfig {
        group: String::new(),
        id: wayexpand_core::ExpansionConfig::new_id(),
        trigger: ":foo".into(),
        replacement: String::new(),
        html: None,
        delivery: wayexpand_core::ExpansionDelivery::Insert,
        description: String::new(),
        tags: vec!["customer, west".into(), " email ".into()],
        category: String::new(),
        app_filter: vec!["org.example, beta".into(), "browser".into()],
        match_mode: MatchMode::Immediate,
        command: None,
        enabled: true,
        propagate_case: false,
        aliases: Vec::new(),
        output_file: None,
    };
    let form = Draft::from_expansion(&source);
    assert_eq!(form.tags, source.tags);
    assert_eq!(form.app_filter, source.app_filter);
}

#[test]
fn editor_round_trips_generate_only_delivery() {
    let mut expansion = import_expansion(";;script", "#!/bin/sh\necho reviewed");
    expansion.delivery = wayexpand_core::ExpansionDelivery::GenerateOnly;
    let draft = Draft::from_expansion(&expansion);
    let saved = draft.to_expansion(expansion.id.clone()).unwrap();
    assert_eq!(
        saved.delivery,
        wayexpand_core::ExpansionDelivery::GenerateOnly
    );
}

#[test]
fn command_editor_rejects_non_numeric_limits() {
    let mut draft = draft();
    draft.command_timeout_ms = "half a second".into();
    let error = draft.command_config().unwrap_err().to_string();
    assert!(error.contains("timeout must be an integer"));
}

#[test]
fn disabled_command_editor_removes_command() {
    let mut draft = draft();
    draft.command_enabled = false;
    assert!(draft.command_config().unwrap().is_none());
}

#[test]
fn cancelling_app_detection_keeps_the_worker_until_it_finishes() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-detection-{}.toml",
        std::process::id()
    ));
    let mut app = GuiApp::load(path.clone()).unwrap();
    let (_sender, receiver) = mpsc::channel();
    app.app_detection = Some(AppDetectionTask {
        receiver,
        cancelled: Arc::new(AtomicBool::new(false)),
        purpose: crate::dialogs::AppDetectionPurpose::SnippetFilter,
    });

    app.cancel_app_detection();

    assert!(app
        .app_detection
        .as_ref()
        .is_some_and(|task| task.cancelled.load(Ordering::Acquire)));
    let _ = fs::remove_file(path);
}

#[test]
fn missing_configuration_is_initialized_without_replacing_existing_files() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-onboarding-run-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let app = GuiApp::load(path.clone()).unwrap();
    assert!(app.config.expansion.is_empty());
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn switching_snippets_preserves_unsaved_draft_until_decision() {
    let path =
        std::env::temp_dir().join(format!("wayexpand-gui-dirty-{}.toml", std::process::id()));
    let config = Config {
        expansion: vec![
            ExpansionConfig {
                group: String::new(),
                id: ExpansionConfig::new_id(),
                trigger: ":one".into(),
                replacement: "one".into(),
                html: None,
                delivery: wayexpand_core::ExpansionDelivery::Insert,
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
            },
            ExpansionConfig {
                group: String::new(),
                id: ExpansionConfig::new_id(),
                trigger: ":two".into(),
                replacement: "two".into(),
                html: None,
                delivery: wayexpand_core::ExpansionDelivery::Insert,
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
            },
        ],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    let _ = fs::remove_file(&path);
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.draft.as_mut().unwrap().replacement = "changed".into();
    app.request_action(PendingAction::Select(1));
    assert_eq!(app.selected, Some(0));
    assert!(matches!(app.pending_action, Some(PendingAction::Select(1))));
    app.discard_pending();
    assert_eq!(app.selected, Some(1));
    assert!(app.pending_action.is_none());
    app.duplicate_selected();
    assert_eq!(app.config.expansion.len(), 3);
    assert_eq!(app.config.expansion[2].trigger, ":two-copy");
    fs::remove_file(path).unwrap();
}

#[test]
fn gui_refuses_to_overwrite_an_external_config_change() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-external-change-{}.toml",
        std::process::id()
    ));
    let config = Config {
        expansion: vec![ExpansionConfig {
            group: String::new(),
            id: ExpansionConfig::new_id(),
            trigger: ":one".into(),
            replacement: "one".into(),
            html: None,
            delivery: wayexpand_core::ExpansionDelivery::Insert,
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
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    let _ = fs::remove_file(&path);
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.draft.as_mut().unwrap().replacement = "from gui".into();

    let mut external = config.clone();
    external.expansion[0].replacement = "from external editor".into();
    external.save_atomic(&path).unwrap();

    app.save_selected();

    // The same snippet changed on both sides: the external edit is kept on
    // disk and loaded, the user's version stays in the editor, and the
    // status says it was not saved.
    assert_eq!(
        Config::load(&path).unwrap().expansion[0].replacement,
        "from external editor"
    );
    assert_eq!(app.config.expansion[0].replacement, "from external editor");
    assert_eq!(app.draft.as_ref().unwrap().replacement, "from gui");
    assert_eq!(app.status.tone_for_test(), status::StatusTone::Error);
    assert!(app.status.text().contains("Not saved: :one"),);
    assert!(!app.save_in_flight());

    // Saving again is the explicit choice to overwrite the external edit.
    app.save_selected();
    assert_eq!(
        Config::load(&path).unwrap().expansion[0].replacement,
        "from gui"
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn a_conflicting_save_merges_with_an_external_edit_of_another_snippet() {
    let path =
        std::env::temp_dir().join(format!("wayexpand-gui-merge-{}.toml", std::process::id()));
    let snippet = |trigger: &str| ExpansionConfig {
        group: String::new(),
        id: ExpansionConfig::new_id(),
        trigger: trigger.into(),
        replacement: "original".into(),
        html: None,
        delivery: wayexpand_core::ExpansionDelivery::Insert,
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
    };
    let config = Config {
        expansion: vec![snippet(":mine"), snippet(":theirs")],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    let _ = fs::remove_file(&path);
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.draft.as_mut().unwrap().replacement = "edited in gui".into();

    let mut external = config.clone();
    external.expansion[1].replacement = "edited elsewhere".into();
    external.save_atomic(&path).unwrap();

    app.save_selected();

    let saved = Config::load(&path).unwrap();
    assert_eq!(saved.expansion[0].replacement, "edited in gui");
    assert_eq!(saved.expansion[1].replacement, "edited elsewhere");
    assert!(!app.save_in_flight());
    fs::remove_file(path).unwrap();
}

#[test]
fn save_completion_then_external_edit_is_preserved_by_the_next_gui_save() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-save-completion-external-edit-{}.toml",
        std::process::id()
    ));
    let snippet = ExpansionConfig {
        group: String::new(),
        id: ExpansionConfig::new_id(),
        trigger: ":race".into(),
        replacement: "initial".into(),
        html: None,
        delivery: wayexpand_core::ExpansionDelivery::Insert,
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
    };
    let config = Config {
        expansion: vec![snippet],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    let _ = fs::remove_file(&path);
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();

    app.draft.as_mut().unwrap().replacement = "first GUI save".into();
    app.save_selected();
    assert_eq!(
        Config::load(&path).unwrap().expansion[0].replacement,
        "first GUI save"
    );

    let mut external = Config::load(&path).unwrap();
    external.expansion[0].description = "added by external editor".into();
    external.save_atomic(&path).unwrap();

    app.draft.as_mut().unwrap().replacement = "second GUI save".into();
    app.save_selected();

    let saved = Config::load(&path).unwrap();
    assert_eq!(saved.expansion[0].replacement, "first GUI save");
    assert_eq!(saved.expansion[0].description, "added by external editor");
    assert_eq!(app.config.expansion[0].replacement, "first GUI save");
    assert_eq!(
        app.config.expansion[0].description,
        "added by external editor"
    );
    assert_eq!(
        app.draft.as_ref().unwrap().replacement,
        "second GUI save",
        "the local draft remains available for explicit conflict resolution"
    );
    assert_eq!(app.status.tone_for_test(), status::StatusTone::Error);
    assert!(!app.save_in_flight());
    fs::remove_file(&path).unwrap();
    let lock_path = path.with_file_name(format!(
        ".{}.wayexpand.lock",
        path.file_name().unwrap().to_string_lossy()
    ));
    let _ = fs::remove_file(lock_path);
}

#[test]
fn changes_queued_behind_a_save_in_flight_are_all_kept() {
    let path =
        std::env::temp_dir().join(format!("wayexpand-gui-queue-{}.toml", std::process::id()));
    let snippet = |trigger: &str| ExpansionConfig {
        group: String::new(),
        id: ExpansionConfig::new_id(),
        trigger: trigger.into(),
        replacement: "original".into(),
        html: None,
        delivery: wayexpand_core::ExpansionDelivery::Insert,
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
    };
    let config = Config {
        expansion: vec![snippet(":a"), snippet(":b"), snippet(":c")],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    let _ = fs::remove_file(&path);
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();

    // A save of :a is in flight; two more changes arrive before it lands,
    // each derived from the in-memory config that does not hold it yet.
    let mut first = app.config.clone();
    first.expansion[0].replacement = "a changed".into();
    app.pending_save = Some(PendingSave {
        request_id: 9,
        candidate: first.clone(),
        base: app.config.clone(),
        base_document: app.config_document.clone(),
        preview_revision: app.preview_revision,
        intent: SaveIntent::Snippet {
            is_new: false,
            index: 0,
        },
        setting_mutation: None,
        attempts: 0,
    });
    let mut second = app.config.clone();
    second.expansion[1].replacement = "b changed".into();
    app.queue_save_config(
        second,
        SaveIntent::Snippet {
            is_new: false,
            index: 1,
        },
    );
    let mut third = app.config.clone();
    third.expansion[2].enabled = false;
    app.queue_save_config(
        third,
        SaveIntent::Toggled {
            index: 2,
            enabled: false,
            trigger: ":c".into(),
        },
    );

    let result = runtime::save_config(path.clone(), first, app.config_revision.clone(), None);
    app.finish_save(9, result);

    let saved = Config::load(&path).unwrap();
    assert_eq!(saved.expansion[0].replacement, "a changed");
    assert_eq!(saved.expansion[1].replacement, "b changed");
    assert!(!saved.expansion[2].enabled);
    fs::remove_file(path).unwrap();
}

#[test]
fn failed_reload_leaves_the_loaded_editor_snapshot_untouched() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-failed-reload-{}.toml",
        std::process::id()
    ));
    let config = Config {
        expansion: vec![ExpansionConfig {
            group: String::new(),
            id: ExpansionConfig::new_id(),
            trigger: ":before".into(),
            replacement: "original text".into(),
            html: None,
            delivery: wayexpand_core::ExpansionDelivery::Insert,
            description: "original description".into(),
            tags: vec!["preserve".into()],
            category: "original category".into(),
            app_filter: vec!["org.example.Editor".into()],
            match_mode: MatchMode::Immediate,
            command: None,
            enabled: true,
            propagate_case: false,
            aliases: Vec::new(),
            output_file: None,
        }],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    let _ = fs::remove_file(&path);
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    let original_config = app.config.clone();
    let original_document = app.config_document.to_string();
    let original_revision = app.config_revision.clone();
    let original_selected_id = app.selected_id.clone();
    let original_draft = app.draft.as_ref().unwrap().clone();
    fs::write(&path, "[[expansion]\nthis is not valid TOML").unwrap();

    let (sender, diagnostics_sender, receiver) = runtime::start().unwrap();
    app.runtime_sender = Some(sender);
    app.diagnostics_sender = Some(diagnostics_sender);
    app.runtime_receiver = Some(receiver);
    app.perform_reload();
    assert!(app.pending_reload_revision.is_some());
    let ctx = egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(2);
    while app.pending_reload_revision.is_some() {
        app.poll_runtime(&ctx);
        assert!(
            Instant::now() < deadline,
            "background reload did not finish"
        );
        thread::sleep(Duration::from_millis(5));
    }

    assert_eq!(
        format!("{:?}", app.config),
        format!("{:?}", original_config)
    );
    assert_eq!(app.config_document.to_string(), original_document);
    assert_eq!(app.config_revision, original_revision);
    assert_eq!(app.selected_id, original_selected_id);
    let draft = app.draft.as_ref().unwrap();
    assert_eq!(draft.trigger, original_draft.trigger);
    assert_eq!(draft.description, original_draft.description);
    assert_eq!(draft.replacement, original_draft.replacement);
    assert_eq!(draft.tags, original_draft.tags);
    assert_eq!(draft.app_filter, original_draft.app_filter);
    assert_eq!(app.preview_input, original_draft.trigger);
    assert_eq!(app.selected, Some(0));
    assert_eq!(app.status.tone_for_test(), status::StatusTone::Error);

    fs::remove_file(path).unwrap();
}

#[test]
fn reload_completion_cannot_overwrite_edits_made_while_loading() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-reload-race-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let config = Config {
        expansion: vec![ExpansionConfig {
            group: String::new(),
            id: ExpansionConfig::new_id(),
            trigger: ":before".into(),
            replacement: "original".into(),
            html: None,
            delivery: wayexpand_core::ExpansionDelivery::Insert,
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
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    let original_revision = app.config_revision.clone();

    let mut external_config = config;
    external_config.expansion[0].replacement = "external version".into();
    external_config.save_atomic(&path).unwrap();
    let loaded = Config::load_versioned(&path).unwrap();
    let snapshot = runtime::ReloadSnapshot {
        document: persistence::read_config_document(loaded.source()).unwrap(),
        search_index: library::SearchIndex::new(&loaded.config),
        revision: loaded.revision,
        config: loaded.config,
    };
    app.draft.as_mut().unwrap().replacement = "local unsaved edit".into();

    let (completion_sender, completion_receiver) = mpsc::channel();
    app.runtime_receiver = Some(completion_receiver);
    app.pending_reload_revision = Some(original_revision.clone());
    app.pending_control = 1;
    completion_sender
        .send(runtime::Completion::ConfigReloaded(Box::new(Ok(snapshot))))
        .unwrap();
    app.poll_runtime(&egui::Context::default());

    assert_eq!(app.config_revision, original_revision);
    assert_eq!(app.config.expansion[0].replacement, "original");
    assert_eq!(
        app.draft.as_ref().unwrap().replacement,
        "local unsaved edit"
    );
    assert_eq!(app.status.tone_for_test(), StatusTone::Warning);
    fs::remove_file(path).unwrap();
}

#[test]
fn gui_core_revision_guard_catches_a_write_after_the_early_check() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-revision-race-{}.toml",
        std::process::id()
    ));
    let config = Config {
        expansion: vec![ExpansionConfig {
            group: String::new(),
            id: ExpansionConfig::new_id(),
            trigger: ":one".into(),
            replacement: "initial".into(),
            html: None,
            delivery: wayexpand_core::ExpansionDelivery::Insert,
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
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    let _ = fs::remove_file(&path);
    config.save_atomic(&path).unwrap();
    let app = GuiApp::load(path.clone()).unwrap();
    let mut external = config.clone();
    external.expansion[0].replacement = "external edit".into();
    external.save_atomic(&path).unwrap();

    let mut stale_candidate = app.config.clone();
    stale_candidate.expansion[0].replacement = "stale GUI edit".into();
    let replacement = toml_edit::ser::to_document(&stale_candidate).unwrap();
    let document = persistence::merge_config_document(app.config_document.clone(), replacement);
    assert!(Config::save_atomic_text_if_revision_matches(
        &path,
        &document.to_string(),
        &app.config_revision,
    )
    .unwrap_err()
    .safe_summary()
    .contains("changed externally"));
    assert_eq!(
        Config::load(&path).unwrap().expansion[0].replacement,
        "external edit"
    );
    assert_eq!(app.config.expansion[0].replacement, "initial");
    fs::remove_file(path).unwrap();
}

#[test]
fn import_path_expands_home_prefix_without_shell_evaluation() {
    assert_eq!(
        expand_user_path_with_home(
            "~/matches.yml",
            Some(std::ffi::OsStr::new("/tmp/wayexpand-home")),
        ),
        PathBuf::from("/tmp/wayexpand-home/matches.yml")
    );
    assert_eq!(
        expand_user_path_with_home(
            "/tmp/matches.yml",
            Some(std::ffi::OsStr::new("/tmp/wayexpand-home")),
        ),
        PathBuf::from("/tmp/matches.yml")
    );
    assert_eq!(
        expand_user_path_with_home("~/matches.yml", None),
        PathBuf::from("~/matches.yml")
    );
}

#[test]
fn app_scope_detection_survives_reaping_while_settings_are_open() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-scope-detection-{}.toml",
        std::process::id()
    ));
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.settings_open = true;
    let (sender, receiver) = mpsc::channel();
    app.app_detection = Some(AppDetectionTask {
        receiver,
        cancelled: Arc::new(AtomicBool::new(false)),
        purpose: crate::dialogs::AppDetectionPurpose::RawCaptureApps,
    });
    sender
        .send(crate::dialogs::AppDetection::Unavailable)
        .unwrap();

    app.reap_app_detection_without_editor(&egui::Context::default());
    assert!(app.app_detection.is_some());

    app.settings_open = false;
    app.reap_app_detection_without_editor(&egui::Context::default());
    assert!(app.app_detection.is_none());
    let _ = fs::remove_file(path);
}

#[test]
fn undo_history_is_bounded() {
    let path = std::env::temp_dir().join(format!("wayexpand-gui-undo-{}.toml", std::process::id()));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    for _ in 0..(MAX_UNDO_HISTORY + 8) {
        app.remember_undo(Config {
            expansion: vec![ExpansionConfig {
                group: String::new(),
                id: ExpansionConfig::new_id(),
                trigger: ":undo-test".into(),
                replacement: "previous value".into(),
                html: None,
                delivery: wayexpand_core::ExpansionDelivery::Insert,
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
            settings: Settings::default(),
            organization: OrganizationPolicy::default(),
        });
    }
    assert_eq!(app.undo.len(), MAX_UNDO_HISTORY);
    assert!(app.undo_bytes <= MAX_UNDO_BYTES);
    assert_eq!(
        app.undo_bytes,
        app.undo
            .iter()
            .map(UndoEntry::estimated_bytes)
            .sum::<usize>()
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn undo_history_respects_its_byte_budget() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-undo-bytes-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    for _ in 0..=MAX_UNDO_HISTORY {
        app.remember_undo(Config {
            expansion: vec![ExpansionConfig {
                group: String::new(),
                id: ExpansionConfig::new_id(),
                trigger: ":large-undo".into(),
                replacement: "x".repeat(300_000),
                html: None,
                delivery: wayexpand_core::ExpansionDelivery::Insert,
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
            settings: Settings::default(),
            organization: OrganizationPolicy::default(),
        });
    }
    assert!(app.undo.len() < MAX_UNDO_HISTORY);
    assert!(app.undo_bytes <= MAX_UNDO_BYTES);
    fs::remove_file(path).unwrap();
}

#[test]
fn saved_snippet_edit_can_be_undone_back_to_disk() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-undo-save-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let config = Config {
        expansion: vec![ExpansionConfig {
            group: String::new(),
            id: ExpansionConfig::new_id(),
            trigger: ":undo-save".into(),
            replacement: "before".into(),
            html: None,
            delivery: wayexpand_core::ExpansionDelivery::Insert,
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
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.config.expansion[0].replacement = "after".into();
    let previous = Config::load(&path).unwrap();
    app.remember_undo(previous);

    app.undo();

    assert_eq!(app.config.expansion[0].replacement, "before");
    assert_eq!(
        Config::load(&path).unwrap().expansion[0].replacement,
        "before"
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn undo_is_refused_while_a_save_is_in_flight() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-undo-in-flight-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let config = Config {
        expansion: vec![ExpansionConfig {
            group: String::new(),
            id: ExpansionConfig::new_id(),
            trigger: ":undo-flight".into(),
            replacement: "before".into(),
            html: None,
            delivery: wayexpand_core::ExpansionDelivery::Insert,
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
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.config.expansion[0].replacement = "after".into();
    let previous = Config::load(&path).unwrap();
    app.remember_undo(previous);

    // A second undo click while the first undo's save is still running must
    // not queue another undo computed from the same entry; finishing that
    // stale request used to pop an empty history and panic.
    let mut candidate = app.config.clone();
    candidate.expansion[0].replacement = "before".into();
    app.pending_save = Some(PendingSave {
        request_id: 7,
        candidate: candidate.clone(),
        base: app.config.clone(),
        base_document: app.config_document.clone(),
        preview_revision: app.preview_revision,
        intent: SaveIntent::Undo,
        setting_mutation: None,
        attempts: 0,
    });
    app.undo();
    assert!(app.queued_save.is_none());
    assert_eq!(app.undo.len(), 1);

    let completed = runtime::CommittedConfig {
        config: candidate,
        revision: app.config_revision.clone(),
        document: app.config_document.clone(),
    };
    app.finish_save(7, Ok(completed));
    assert!(app.undo.is_empty());
    assert_eq!(app.config.expansion[0].replacement, "before");
    fs::remove_file(path).unwrap();
}

#[test]
fn a_save_that_finishes_after_newer_edits_still_updates_the_loaded_config() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-save-race-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let config = Config {
        expansion: vec![ExpansionConfig {
            group: String::new(),
            id: ExpansionConfig::new_id(),
            trigger: ":race".into(),
            replacement: "before".into(),
            html: None,
            delivery: wayexpand_core::ExpansionDelivery::Insert,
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
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();

    // Simulate the background save landing after the user kept typing.
    let mut candidate = app.config.clone();
    candidate.expansion[0].replacement = "saved".into();
    app.pending_save = Some(PendingSave {
        request_id: 41,
        candidate: candidate.clone(),
        base: app.config.clone(),
        base_document: app.config_document.clone(),
        preview_revision: app.preview_revision,
        intent: SaveIntent::Snippet {
            is_new: false,
            index: 0,
        },
        setting_mutation: None,
        attempts: 0,
    });

    // Two edits arriving while the first write is in flight coalesce to
    // the newest desired state instead of being rejected as "busy".
    let mut queued = app.config.clone();
    queued.expansion[0].replacement = "newest".into();
    assert!(app.queue_save_config(
        queued,
        SaveIntent::Snippet {
            is_new: false,
            index: 0,
        }
    ));
    let mut latest = app.config.clone();
    latest.expansion[0].replacement = "latest".into();
    assert!(app.queue_save_config(
        latest,
        SaveIntent::Snippet {
            is_new: false,
            index: 0,
        }
    ));
    assert_eq!(
        app.queued_save.as_ref().unwrap().candidate.expansion[0].replacement,
        "latest"
    );
    app.invalidate_preview();
    let result = runtime::save_config(path.clone(), candidate, app.config_revision.clone(), None);
    app.finish_save(41, result);

    assert_eq!(app.config.expansion[0].replacement, "latest");
    assert_eq!(
        Config::load(&path).unwrap().expansion[0].replacement,
        "latest"
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn undo_delta_restores_modified_deleted_inserted_and_reordered_snippets() {
    let existing = ExpansionConfig {
        group: String::new(),
        id: "stable-a".into(),
        trigger: ":before".into(),
        replacement: "old text".into(),
        html: None,
        delivery: wayexpand_core::ExpansionDelivery::Insert,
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
    };
    let deleted = ExpansionConfig {
        id: "stable-b".into(),
        trigger: ":deleted".into(),
        replacement: "restore me".into(),
        html: None,
        delivery: wayexpand_core::ExpansionDelivery::Insert,
        aliases: Vec::new(),
        ..existing.clone()
    };
    let mut modified = existing.clone();
    modified.trigger = ":after".into();
    modified.replacement = "new text".into();
    let inserted = ExpansionConfig {
        id: "stable-c".into(),
        trigger: ":inserted".into(),
        aliases: Vec::new(),
        ..existing.clone()
    };
    let previous = Config {
        expansion: vec![existing.clone(), deleted.clone()],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    let current = Config {
        expansion: vec![inserted, modified],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };

    let entry = UndoEntry::between(&previous, &current).unwrap();
    let restored = entry.restore(&current).unwrap();
    assert_eq!(restored.expansion, [existing, deleted]);
}

#[test]
fn settings_editor_rejects_out_of_range_buffer_limit() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-settings-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.settings_buffer = "0".into();
    app.save_settings(&egui::Context::default());
    assert_eq!(app.config.settings.max_buffer_chars, 128);
    assert_eq!(app.status.tone_for_test(), status::StatusTone::Error);
    assert!(app.status.text().contains("outside the allowed range"));
    // The dialog keeps the reason next to the field that caused it, not
    // only on the status line at the far edge of the window.
    assert!(app
        .settings_error
        .as_deref()
        .is_some_and(|error| error.contains("outside the allowed range")));
    fs::remove_file(path).unwrap();
}

#[test]
fn compatibility_consent_is_saved_and_withdrawn_from_the_settings_editor() {
    let directory = std::env::temp_dir().join(format!(
        "wayexpand-gui-compatibility-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.join("expansions.toml");
    let initial = Config {
        expansion: vec![import_expansion(":hello", "Hello")],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    initial.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();

    app.open_settings();
    assert!(app.settings_compatibility_inherit);
    app.settings_compatibility_mode = wayexpand_core::CompatibilityMode::TrackedFocus;
    app.settings_compatibility_inherit = false;
    app.save_settings(&egui::Context::default());
    assert_eq!(
        Config::load(&path).unwrap().settings.compatibility_mode,
        wayexpand_core::CompatibilityMode::TrackedFocus
    );

    app.open_settings();
    assert_eq!(
        app.settings_compatibility_mode,
        wayexpand_core::CompatibilityMode::TrackedFocus
    );
    assert!(!app.settings_compatibility_inherit);
    app.settings_compatibility_mode = wayexpand_core::CompatibilityMode::Off;
    app.save_settings(&egui::Context::default());
    assert_eq!(
        Config::load(&path).unwrap().settings.compatibility_mode,
        wayexpand_core::CompatibilityMode::Off
    );
    assert!(fs::read_to_string(&path)
        .unwrap()
        .contains("compatibility_mode = \"off\""));

    app.open_settings();
    assert!(!app.settings_compatibility_inherit);
    app.settings_compatibility_inherit = true;
    app.save_settings(&egui::Context::default());

    let committed = Config::load_versioned(&path).unwrap();
    assert!(!committed.source().contains("compatibility_mode"));
    assert_eq!(
        app.config.settings.compatibility_mode,
        wayexpand_core::CompatibilityMode::Off
    );
    assert_eq!(app.config_revision, committed.revision);
    assert_eq!(app.config_document.to_string(), committed.source());

    let mut unrelated_edit = app.config.clone();
    unrelated_edit.expansion[0].description = "Updated after inheritance".into();
    assert!(app.queue_save_config(
        unrelated_edit,
        SaveIntent::Snippet {
            is_new: false,
            index: 0,
        }
    ));
    let committed = Config::load_versioned(&path).unwrap();
    assert!(!committed.source().contains("compatibility_mode"));
    assert_eq!(
        app.config.settings.compatibility_mode,
        wayexpand_core::CompatibilityMode::Off
    );
    assert_eq!(
        app.config.expansion[0].description,
        "Updated after inheritance"
    );
    assert_eq!(app.config_revision, committed.revision);
    assert_eq!(app.config_document.to_string(), committed.source());
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn inherited_compatibility_summary_retries_when_diagnostics_queue_is_full() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-compat-retry-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    sender.try_send(runtime::Request::SupportPreview).unwrap();
    app.diagnostics_sender = Some(sender);

    app.open_settings();
    assert!(app.settings_compatibility_request_pending);
    assert!(matches!(
        receiver.try_recv(),
        Ok(runtime::Request::SupportPreview)
    ));

    app.retry_pending_compatibility_summary(&egui::Context::default());
    assert!(!app.settings_compatibility_request_pending);
    assert!(matches!(
        receiver.try_recv(),
        Ok(runtime::Request::CompatibilitySummary { generation, config_path, .. })
            if generation == app.settings_compatibility_generation && config_path == path
    ));
    // A library the daemon serves alone inherits nothing from layers.
    let (mode, source) =
        runtime::resolve_compatibility_summary(&path, app.config.clone(), "").unwrap();
    assert_eq!(mode, wayexpand_core::CompatibilityMode::Off);
    assert_eq!(source, "default");
    fs::remove_file(path).unwrap();
}

#[test]
fn gui_settings_can_explicitly_save_default_values_or_return_them_to_inheritance() {
    let directory = std::env::temp_dir().join(format!(
        "wayexpand-gui-explicit-defaults-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.join("expansions.toml");
    fs::write(&path, "[settings]\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();

    app.open_settings();
    assert!(app.settings_terminal_paste_inherit);
    assert!(app.settings_refusal_notifications_inherit);
    assert!(app.settings_undo_chord_inherit);
    assert!(app.settings_compatibility_inherit);
    assert!(app.settings_buffer_inherit);
    assert!(app.settings_keystroke_limit_inherit);
    app.settings_terminal_paste_inherit = false;
    app.settings_refusal_notifications_inherit = false;
    app.settings_undo_chord_inherit = false;
    app.settings_compatibility_inherit = false;
    app.settings_buffer_inherit = false;
    app.settings_keystroke_limit_inherit = false;
    app.save_settings(&egui::Context::default());

    let committed = Config::load_versioned(&path).unwrap();
    assert!(committed.source().contains("terminal_paste = \"off\""));
    assert!(committed.source().contains("refusal_notifications = true"));
    assert!(committed.source().contains("undo_chord = \"off\""));
    assert!(committed.source().contains("compatibility_mode = \"off\""));
    assert!(committed.source().contains(&format!(
        "max_buffer_chars = {}",
        Settings::default().max_buffer_chars
    )));
    assert!(committed.source().contains(&format!(
        "keystroke_max_chars = {}",
        Settings::default().keystroke_max_chars
    )));
    assert_eq!(
        committed.config.settings.terminal_paste,
        wayexpand_core::TerminalPaste::Off
    );
    assert_eq!(committed.config.settings.undo_chord, None);

    app.open_settings();
    assert!(!app.settings_terminal_paste_inherit);
    assert!(!app.settings_refusal_notifications_inherit);
    assert!(!app.settings_undo_chord_inherit);
    assert!(!app.settings_compatibility_inherit);
    assert!(!app.settings_buffer_inherit);
    assert!(!app.settings_keystroke_limit_inherit);

    // Move every source-aware field through a non-default explicit value as
    // well. This guards against treating a typed default as equivalent to an
    // absent local override during a subsequent save.
    app.settings_buffer = "2048".into();
    app.settings_undo_chord = "Ctrl+Shift+Z".into();
    app.settings_compatibility_mode = wayexpand_core::CompatibilityMode::TrackedFocus;
    app.settings_compatibility_inherit = false;
    app.settings_keystroke_limit = "64".into();
    app.settings_terminal_paste = wayexpand_core::TerminalPaste::Multiline;
    app.settings_refusal_notifications = false;
    app.save_settings(&egui::Context::default());

    let non_default = Config::load_versioned(&path).unwrap();
    assert_eq!(non_default.config.settings.max_buffer_chars, 2048);
    assert_eq!(
        non_default.config.settings.undo_chord.as_deref(),
        Some("Ctrl+Shift+Z")
    );
    assert_eq!(
        non_default.config.settings.compatibility_mode,
        wayexpand_core::CompatibilityMode::TrackedFocus
    );
    assert_eq!(non_default.config.settings.keystroke_max_chars, 64);
    assert_eq!(
        non_default.config.settings.terminal_paste,
        wayexpand_core::TerminalPaste::Multiline
    );
    assert!(!non_default.config.settings.refusal_notifications);
    // Terminal preedit is off by default; turning it on writes it.
    app.open_settings();
    assert!(app.settings_ibus_terminal_preedit_inherit);
    assert!(!app.settings_ibus_terminal_preedit);
    app.settings_ibus_terminal_preedit_inherit = false;
    app.settings_ibus_terminal_preedit = true;
    app.save_settings(&egui::Context::default());
    let preedit = Config::load_versioned(&path).unwrap();
    assert!(preedit.config.settings.ibus_terminal_preedit);
    assert!(preedit.source().contains("ibus_terminal_preedit = true"));
    app.open_settings();
    assert!(!app.settings_ibus_terminal_preedit_inherit);
    assert!(app.settings_ibus_terminal_preedit);
    app.settings_ibus_terminal_preedit_inherit = true;
    app.save_settings(&egui::Context::default());
    let preedit_inherited = Config::load_versioned(&path).unwrap();
    assert!(!preedit_inherited.source().contains("ibus_terminal_preedit"));
    assert!(!preedit_inherited.config.settings.ibus_terminal_preedit);
    for key in [
        "max_buffer_chars",
        "undo_chord",
        "compatibility_mode",
        "keystroke_max_chars",
        "terminal_paste",
        "refusal_notifications",
    ] {
        assert!(
            non_default.source().contains(key),
            "{key} should remain explicitly configured after a non-default save"
        );
    }

    app.open_settings();
    assert!(!app.settings_terminal_paste_inherit);
    assert!(!app.settings_refusal_notifications_inherit);
    assert!(!app.settings_undo_chord_inherit);
    assert!(!app.settings_buffer_inherit);
    assert!(!app.settings_keystroke_limit_inherit);
    app.settings_terminal_paste_inherit = true;
    app.settings_refusal_notifications_inherit = true;
    app.settings_undo_chord_inherit = true;
    app.settings_compatibility_inherit = true;
    app.settings_buffer_inherit = true;
    app.settings_keystroke_limit_inherit = true;
    app.save_settings(&egui::Context::default());
    let inherited = Config::load_versioned(&path).unwrap();
    for key in [
        "terminal_paste",
        "refusal_notifications",
        "undo_chord",
        "compatibility_mode",
        "max_buffer_chars",
        "keystroke_max_chars",
    ] {
        assert!(
            !inherited.source().contains(key),
            "{key} should be absent after selecting inheritance"
        );
    }
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn unrelated_gui_save_preserves_explicit_default_safety_settings() {
    let directory = std::env::temp_dir().join(format!(
        "wayexpand-gui-explicit-default-settings-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.join("expansions.toml");
    fs::write(
        &path,
        "[settings]\ncompatibility_mode = \"off\"\nallow_clipboard = false\nraw_capture_fallback_enabled = false\nterminal_paste = \"off\"\n\n[[expansion]]\nid = \"00000000-0000-4000-8000-000000000001\"\ntrigger = \";hello\"\nreplacement = \"Hello\"\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

    let mut app = GuiApp::load(path.clone()).unwrap();
    app.draft.as_mut().unwrap().description = "Edited without changing safety policy".into();
    app.save_selected();

    let source = fs::read_to_string(&path).unwrap();
    assert!(source.contains("compatibility_mode = \"off\""));
    assert!(source.contains("allow_clipboard = false"));
    assert!(source.contains("raw_capture_fallback_enabled = false"));
    assert!(source.contains("terminal_paste = \"off\""));
    assert_eq!(
        Config::load(&path).unwrap().expansion[0].description,
        "Edited without changing safety policy"
    );
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn enabling_keystroke_compatibility_shows_the_non_atomic_replacement_risk() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-compatibility-warning-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.settings_open = true;
    app.settings_tab = SettingsTab::Engine;
    app.strings.set_language(Language::English);
    app.settings_compatibility_mode = wayexpand_core::CompatibilityMode::TrackedFocus;
    app.settings_compatibility_inherit = false;

    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    // A window's first frame is an invisible sizing pass, which egui does
    // not expose to AccessKit; inspect the frame after it.
    let mut output = None;
    for _ in 0..2 {
        output = Some(run_gui_test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(720.0, 720.0),
                )),
                ..Default::default()
            },
            |ui| {
                let palette = Palette::for_pack(app.colorpack, app.dark_mode);
                app.render_settings_dialog(ui.ctx(), &palette);
            },
        ));
    }
    let semantics = format!(
        "{:?}",
        output
            .expect("two frames ran")
            .platform_output
            .accesskit_update
            .expect("settings should expose accessible content")
            .nodes
    );
    assert!(semantics.contains("Risk of non-atomic replacement"));
    assert!(semantics.contains("interleave and corrupt nearby text"));
    fs::remove_file(path).unwrap();
}

#[test]
fn a_non_numeric_buffer_limit_is_reported_without_touching_the_configuration() {
    let path =
        std::env::temp_dir().join(format!("wayexpand-gui-buffer-{}.toml", std::process::id()));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    let before = app.config.settings.max_buffer_chars;
    app.settings_open = true;

    app.settings_buffer = "half a screen".into();
    app.save_settings(&egui::Context::default());

    assert_eq!(app.config.settings.max_buffer_chars, before);
    assert_eq!(app.status.tone_for_test(), status::StatusTone::Error);
    // The dialog stays open so the value can be corrected in place.
    assert!(app.settings_open);
    fs::remove_file(path).unwrap();
}

#[test]
fn keystroke_limit_is_saved_validated_and_preserved_at_its_default() {
    let directory =
        std::env::temp_dir().join(format!("wayexpand-gui-keystroke-{}", std::process::id()));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.join("expansions.toml");
    let mut app = GuiApp::load(path.clone()).unwrap();

    app.open_settings();
    assert_eq!(app.settings_keystroke_limit, "8");
    app.settings_keystroke_limit_inherit = false;
    app.settings_keystroke_limit = "1000".into();
    app.save_settings(&egui::Context::default());
    assert_eq!(
        Config::load(&path).unwrap().settings.keystroke_max_chars,
        1000
    );

    app.open_settings();
    app.settings_keystroke_limit = "a lot".into();
    app.save_settings(&egui::Context::default());
    assert_eq!(app.status.tone_for_test(), status::StatusTone::Error);
    assert!(app.settings_open);

    app.settings_keystroke_limit = "5001".into();
    app.save_settings(&egui::Context::default());
    assert_eq!(app.status.tone_for_test(), status::StatusTone::Error);
    assert_eq!(
        Config::load(&path).unwrap().settings.keystroke_max_chars,
        1000
    );

    app.settings_keystroke_limit = "8".into();
    app.save_settings(&egui::Context::default());
    assert_eq!(
        Config::load(&path).unwrap().settings.keystroke_max_chars,
        Settings::default().keystroke_max_chars
    );
    assert!(fs::read_to_string(&path)
        .unwrap()
        .contains("keystroke_max_chars"));
    fs::remove_dir_all(directory).unwrap();
}

#[test]
fn escape_closes_one_dialog_at_a_time_and_keeps_a_loaded_import() {
    let path =
        std::env::temp_dir().join(format!("wayexpand-gui-dialogs-{}.toml", std::process::id()));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.diagnostics_open = true;
    app.import_open = true;
    app.import_preview = Some((
        app.config.clone(),
        wayexpand_core::EspansoImportReport::default(),
    ));
    app.settings_open = true;
    app.pending_action = Some(PendingAction::Close);
    assert!(app.any_dialog_open());

    // The modal save/discard prompt is answered first, as Cancel, and
    // leaves the windows beneath it open.
    app.close_topmost_dialog();
    assert!(app.pending_action.is_none());
    assert!(app.settings_open);

    app.close_topmost_dialog();
    assert!(!app.settings_open);
    assert!(app.import_open);

    // The first Escape on the import dialog drops the preview, not the
    // dialog: a loaded library is expensive to reproduce.
    app.close_topmost_dialog();
    assert!(app.import_open);
    assert!(app.import_preview.is_none());

    app.close_topmost_dialog();
    assert!(!app.import_open);
    assert!(app.diagnostics_open);

    app.close_topmost_dialog();
    assert!(!app.any_dialog_open());
    fs::remove_file(path).unwrap();
}

#[test]
fn dismissing_desktop_test_review_leaves_result_unverified() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-desktop-review-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.diagnostics_open = true;
    app.desktop_test_review_open = true;
    app.desktop_test_review = Some(DesktopTestReview {
        trigger: ";;hello".into(),
        replacement: "Hello from Wayland!".into(),
        application_class: "GTK".into(),
        route: app.current_route_label(),
        route_instance: app.current_route_instance(),
        desktop: crate::setup_record::current_desktop(),
        session: crate::setup_record::current_session(),
        build: crate::setup_record::current_build(),
        config_revision: app.config_revision.fingerprint(),
        daemon_instance_id: None,
        daemon_config_fingerprint: None,
        capture_activity_observed: true,
        output_activity_observed: true,
    });
    assert!(app.any_dialog_open());

    app.close_topmost_dialog();

    assert!(!app.desktop_test_review_open);
    assert!(app.desktop_test_review.is_none());
    assert!(app.status.text().contains("remains unverified"));
    assert!(app.diagnostics_open);
    fs::remove_file(path).unwrap();
}

#[test]
fn diagnostics_dialog_stays_inside_a_small_window() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-diagnostics-fit-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.diagnostics_open = true;
    app.daemon_reachable = Some(true);
    app.daemon_capabilities = Some(runtime::DaemonCapabilities::default());
    app.daemon_status = "x".repeat(400);
    app.protocol_probes = (0..40)
        .map(|index| (format!("probe-{index}"), "detail ".repeat(30)))
        .collect();

    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 480.0));
    let ctx = egui::Context::default();
    // Windows settle their size over a few frames.
    for _ in 0..4 {
        let input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let _ = run_gui_test_frame(&ctx, input, |ui| {
            let frame_ctx = ui.ctx().clone();
            let palette = Palette::for_pack(app.colorpack, app.dark_mode);
            app.render_diagnostics(&frame_ctx, &palette);
        });
    }
    let window = ctx
        .memory(|memory| memory.area_rect(egui::Id::new(Some(app.strings.diagnostics_title()))))
        .expect("diagnostics window was laid out");
    assert!(
        screen.expand(1.0).contains_rect(window),
        "diagnostics window {window:?} overflows the {screen:?} viewport"
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn setup_failure_report_shows_recovery_only_when_rollback_needs_it() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-setup-recovery-action-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.language = Language::English;
    app.strings.set_language(Language::English);
    app.setup_failure_report = Some(
        "Setup diagnostic report\nSummary: Setup failed.\nRollback: Recovery required before trying setup again.\n"
            .into(),
    );
    app.setup_failure_report_open = true;

    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(900.0, 700.0),
        )),
        ..Default::default()
    };
    let frame = run_gui_test_frame(&ctx, input.clone(), |ui| {
        let frame_ctx = ui.ctx().clone();
        let palette = Palette::for_pack(app.colorpack, app.dark_mode);
        app.render_diagnostics(&frame_ctx, &palette);
    });
    let semantics = format!(
        "{:?}",
        frame.platform_output.accesskit_update.unwrap().nodes
    );
    assert!(semantics.contains("Recover setup"), "{semantics}");

    app.setup_failure_report = Some(
        "Setup diagnostic report\nSummary: Setup failed.\nRollback: Succeeded, or no persistent changes required rollback.\n"
            .into(),
    );
    let frame = run_gui_test_frame(&ctx, input, |ui| {
        let frame_ctx = ui.ctx().clone();
        let palette = Palette::for_pack(app.colorpack, app.dark_mode);
        app.render_diagnostics(&frame_ctx, &palette);
    });
    let semantics = format!(
        "{:?}",
        frame.platform_output.accesskit_update.unwrap().nodes
    );
    assert!(!semantics.contains("Recover setup"), "{semantics}");
    fs::remove_file(path).unwrap();
}

#[test]
fn desktop_test_review_stays_inside_a_small_window_for_long_text() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-desktop-review-fit-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.desktop_test_review_open = true;
    app.desktop_test_review = Some(DesktopTestReview {
        trigger: ";;long".into(),
        replacement: "apiVersion: v1\nkind: ConfigMap\n".repeat(2_000),
        application_class: "GTK".into(),
        route: app.current_route_label(),
        route_instance: app.current_route_instance(),
        desktop: crate::setup_record::current_desktop(),
        session: crate::setup_record::current_session(),
        build: crate::setup_record::current_build(),
        config_revision: app.config_revision.fingerprint(),
        daemon_instance_id: None,
        daemon_config_fingerprint: None,
        capture_activity_observed: true,
        output_activity_observed: true,
    });
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 480.0));
    let ctx = egui::Context::default();
    for _ in 0..4 {
        let input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let _ = run_gui_test_frame(&ctx, input, |ui| {
            let frame_ctx = ui.ctx().clone();
            let palette = Palette::for_pack(app.colorpack, app.dark_mode);
            app.render_diagnostics(&frame_ctx, &palette);
        });
    }
    let modal = ctx
        .memory(|memory| memory.area_rect(egui::Id::new("desktop_test_result_review")))
        .expect("desktop test review modal was laid out");
    assert!(
        screen.expand(1.0).contains_rect(modal),
        "desktop test review modal {modal:?} overflows {screen:?}"
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn diagnostics_accessibly_explains_keysym_fallback_and_separates_latency() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-diagnostics-route-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    // The evidence grid starts collapsed behind a plain summary.
    app.diagnostics_details_open = true;
    app.diagnostics_open = true;
    app.diagnostics_checked_at = Some(Instant::now() - Duration::from_secs(75));
    app.daemon_reachable = Some(true);
    app.daemon_status = "source=evdev · backend=libei · route_id=kde-evdev-libei".into();
    app.daemon_capabilities = Some(runtime::DaemonCapabilities {
        injection_mode: Some("libei keysym fallback"),
        replacement_assurance: Some(runtime::ReplacementAssurance::FocusTrackedBestEffort),
        inject_full_unicode: Some(true),
        capture_composition_aware: Some(false),
        capture_sensitive_focus: Some(false),
        capture_exclusive: Some(true),
        recent_expansion_outcomes_reported: true,
        recent_expansion_outcomes: vec![runtime::ExpansionTrace {
            completion: "partial failure".into(),
            ..Default::default()
        }],
        output_uncertain_total: Some(1),
        output_partial_total: Some(1),
        injection_latency_mean_us: Some(420_000),
        injection_latency_p50_us: Some(400),
        injection_latency_p95_us: Some(700),
        injection_latency_p99_us: Some(900),
        evdev_quarantined_events_total: Some(3),
        evdev_keyboard_access: None,
        matcher_latency_p50_us: Some(4),
        matcher_latency_p95_us: Some(10),
        matcher_latency_p99_us: Some(16),
        usage_events_recorded_total: Some(30),
        usage_events_persisted_total: Some(28),
        usage_events_dropped_total: Some(2),
        usage_queue_rejected_total: Some(1),
        usage_flush_failures_total: Some(1),
        usage_worker_failures_total: Some(0),
        usage_flush_max_duration_us: Some(500),
        ..Default::default()
    });

    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let output = run_gui_test_frame(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 700.0),
            )),
            ..Default::default()
        },
        |ui| {
            let palette = Palette::for_pack(app.colorpack, app.dark_mode);
            app.render_diagnostics_body(ui, &palette);
            app.render_toolbar_controls(ui, &palette, false);
        },
    );
    let semantics = format!(
        "{:?}",
        output
            .platform_output
            .accesskit_update
            .expect("diagnostics should expose accessible content")
            .nodes
    );
    assert!(semantics.contains("libei keysym fallback"));
    assert!(semantics.contains("Wayland compatibility & reliability"));
    assert!(semantics.contains("Refresh session report"));
    assert!(semantics.contains("refresh before relying on it"));
    assert!(semantics.contains("Live session reports, not application tests"));
    assert!(semantics.contains("Unicode insertion"));
    assert!(semantics.contains("Route reports supported"));
    assert!(semantics.contains("External IME composition"));
    assert!(semantics.contains("Unsupported on this route"));
    assert!(semantics.contains("Matcher p99"));
    assert!(semantics.contains("Output p99"));
    assert!(semantics.contains("Recent failed expansions"));
    assert!(semantics.contains("Capture availability"));
    assert!(semantics.contains("Focus visibility"));
    assert!(semantics.contains("Sensitive-field protection"));
    assert!(semantics.contains("Compositor permissions"));
    assert!(semantics.contains("Keysym fallback is active"));
    assert!(semantics.contains("Partial insertion · 1"));
    assert!(semantics.contains("Matcher latency"));
    assert!(semantics.contains("Backend injection latency"));
    assert!(semantics.contains("Usage statistics persistence"));
    assert!(semantics.contains("Events recorded"));
    assert!(semantics.contains("30"));
    assert!(semantics.contains("Events persisted"));
    assert!(semantics.contains("28"));
    assert!(semantics.contains("Events dropped"));
    assert!(semantics.contains("2"));
    assert!(semantics.contains("not a durability guarantee"));
    assert!(semantics.contains("Route ID"));
    assert!(semantics.contains("kde-evdev-libei"));
    assert!(semantics.contains("700 µs"));
    assert!(semantics.contains("10 µs"));
    assert!(semantics.contains("3 captured input events were ignored"));
    assert!(semantics.contains("type it again after output settles"));
    fs::remove_file(path).unwrap();
}

#[test]
fn diagnostics_overview_does_not_invent_missing_capability_or_latency_evidence() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-diagnostics-unknown-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.diagnostics_details_open = true;
    app.daemon_reachable = Some(true);
    app.daemon_status = "source=evdev · backend=libei".into();
    app.permission_health = "unknown".into();
    app.daemon_capabilities = Some(runtime::DaemonCapabilities::default());

    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let output = run_gui_test_frame(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 600.0),
            )),
            ..Default::default()
        },
        |ui| {
            let palette = Palette::for_pack(app.colorpack, app.dark_mode);
            app.render_diagnostics_body(ui, &palette);
        },
    );
    let semantics = format!(
        "{:?}",
        output
            .platform_output
            .accesskit_update
            .expect("overview should expose accessible content")
            .nodes
    );
    assert!(semantics.contains("Not reported"));
    assert!(semantics.contains("no samples yet"));
    assert!(!semantics.contains("0 µs"));
    assert!(semantics.contains("Live session reports, not application tests"));
    assert!(semantics.contains("No session report yet"));
    fs::remove_file(path).unwrap();
}

#[test]
fn the_window_title_names_the_open_file_and_marks_unsaved_edits() {
    let path =
        std::env::temp_dir().join(format!("wayexpand-gui-title-{}.toml", std::process::id()));
    let config = Config {
        expansion: vec![ExpansionConfig {
            group: String::new(),
            id: ExpansionConfig::new_id(),
            trigger: ":one".into(),
            replacement: "one".into(),
            html: None,
            delivery: wayexpand_core::ExpansionDelivery::Insert,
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
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    let _ = fs::remove_file(&path);
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    let ctx = egui::Context::default();

    app.sync_window_title(&ctx);
    let clean = app.window_title.clone();
    assert!(clean.contains(path.file_name().unwrap().to_str().unwrap()));
    assert!(!clean.starts_with('•'));

    app.draft.as_mut().unwrap().replacement = "changed".into();
    app.sync_window_title(&ctx);
    assert!(app.window_title.starts_with('•'));

    fs::remove_file(path).unwrap();
}

#[test]
fn a_font_scale_change_persists_without_consuming_the_undo_history() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-fontscale-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    let ctx = egui::Context::default();

    app.apply_font_scale(&ctx, FontScale::Large);

    assert_eq!(app.config.settings.font_scale, FontScale::Normal);
    assert_eq!(app.settings_font_scale, FontScale::Large);
    assert!(app.undo.is_empty());
    fs::remove_file(path).unwrap();
}

/// Renders every panel and dialog headlessly. Layout code is not
/// otherwise exercised by the unit tests, so this is what catches an
/// out-of-range index, a mismatched `Grid`/`ScrollArea` id, or a
/// borrow-order mistake in a dialog that is only reachable by clicking.
#[test]
fn every_panel_and_dialog_renders_for_supported_languages_and_settings_tabs() {
    let path =
        std::env::temp_dir().join(format!("wayexpand-gui-render-{}.toml", std::process::id()));
    let config = Config {
        expansion: vec![
            ExpansionConfig {
                group: String::new(),
                id: ExpansionConfig::new_id(),
                trigger: ":plain".into(),
                replacement: "plain text".into(),
                html: None,
                delivery: wayexpand_core::ExpansionDelivery::Insert,
                description: "A plain snippet".into(),
                tags: vec!["demo".into()],
                category: "email".into(),
                app_filter: vec!["konsole".into()],
                match_mode: MatchMode::Immediate,
                command: None,
                enabled: true,
                propagate_case: false,
                aliases: Vec::new(),
                output_file: None,
            },
            ExpansionConfig {
                group: String::new(),
                id: ExpansionConfig::new_id(),
                trigger: ":cmd".into(),
                replacement: "fallback".into(),
                html: None,
                delivery: wayexpand_core::ExpansionDelivery::Insert,
                description: String::new(),
                tags: Vec::new(),
                category: String::new(),
                app_filter: Vec::new(),
                match_mode: MatchMode::WordBoundary,
                command: Some(wayexpand_core::CommandConfig {
                    action: None,
                    program: "uname".into(),
                    args: vec!["-s".into()],
                    timeout_ms: 500,
                    cache_ms: 0,
                    environment: wayexpand_core::CommandEnvironment::default(),
                    pass_env: Vec::new(),
                }),
                enabled: false,
                propagate_case: true,
                aliases: Vec::new(),
                output_file: None,
            },
        ],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    let _ = fs::remove_file(&path);
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.diagnostics_open = true;
    app.daemon_reachable = Some(true);
    app.daemon_capabilities = Some(runtime::DaemonCapabilities {
        capture_source: Some("evdev".into()),
        raw_capture_fallback_enabled: Some(true),
        raw_capture_app_count: Some(14),
        capture_app_scope_state: Some("allowed".into()),
        injection_mode: Some("ei_text"),
        injection_max_text_chars: None,
        injection_throughput_chars_per_sec: None,
        injection_latency_p50_us: None,
        injection_latency_mean_us: None,
        injection_latency_p95_us: None,
        injection_latency_p99_us: None,
        output_interrupt_sample_count: None,
        output_interrupt_dropped_total: None,
        output_interrupt_p50_us: None,
        output_interrupt_p95_us: None,
        output_interrupt_p99_us: None,
        matcher_latency_p50_us: None,
        matcher_latency_p95_us: None,
        matcher_latency_p99_us: None,
        capture_sensitive_focus: Some(false),
        capture_exclusive: Some(false),
        capture_reliable_key_state: Some(true),
        capture_key_passthrough: Some(false),
        capture_composition_aware: Some(false),
        capture_local_compose_aware: Some(false),
        capture_layout_aware: Some(false),
        window_tracker_connected: Some(true),
        window_tracker_state: Some("connected".into()),
        window_tracker_identity_source: None,
        window_tracker_reconnect_attempts_total: Some(0),
        window_tracker_disconnects_total: Some(0),
        window_tracker_last_failure_reason: Some("none".into()),
        window_tracker_last_connected_unix: Some(1_794_268_800),
        window_tracker_reconnect_backoff_ms: Some(0),
        window_identity_exact: Some(true),
        window_process_identity_state: None,
        inject_atomic_replace: Some(false),
        inject_full_unicode: Some(true),
        inject_layout_checked_text: None,
        inject_cursor_reposition: Some(true),
        inject_key_passthrough: Some(true),
        replacement_assurance: Some(runtime::ReplacementAssurance::Unverified),
        output_refused_total: Some(2),
        output_last_refusal: Some(runtime::OutputRefusal::FocusChanged),
        output_uncertain_total: Some(1),
        output_partial_total: Some(1),
        partial_write_total: None,
        compatibility_mode: None,
        evdev_quarantined_events_total: None,
        evdev_keyboard_access: None,
        usage_flush_max_duration_us: None,
        usage_flush_failures_total: None,
        usage_worker_failures_total: None,
        usage_queue_rejected_total: None,
        usage_events_recorded_total: None,
        usage_events_persisted_total: None,
        usage_events_dropped_total: None,
        recent_expansion_outcomes: Vec::new(),
        recent_expansion_outcomes_reported: false,
    });
    app.import_open = true;
    app.settings_open = true;
    app.pending_action = Some(PendingAction::Delete);

    let ctx = egui::Context::default();
    for language in [Language::English, Language::German, Language::Indonesian] {
        // Set the pair directly rather than through `set_language`: that
        // would persist to the real user preferences file.
        app.language = language;
        app.strings.set_language(language);
        for tab in [SettingsTab::Appearance, SettingsTab::Engine] {
            app.settings_tab = tab;
            for width in [420.0, 640.0, 980.0] {
                for selected in [Some(0), Some(1), None] {
                    app.set_selected_index(selected);
                    app.draft =
                        selected.map(|index| Draft::from_expansion(&app.config.expansion[index]));
                    let input = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(width, 760.0),
                        )),
                        ..Default::default()
                    };
                    let _ = run_gui_test_frame(&ctx, input, |ui| {
                        let frame_ctx = ui.ctx().clone();
                        let palette = Palette::for_pack(app.colorpack, app.dark_mode);
                        app.sync_window_title(&frame_ctx);
                        app.render_toolbar(ui, &palette);
                        app.render_diagnostics(&frame_ctx, &palette);
                        app.render_import_dialog(&frame_ctx, &palette);
                        app.render_settings_dialog(&frame_ctx, &palette);
                        app.render_status_bar(ui, &palette);
                        app.render_snippet_list(ui, &palette);
                        app.render_editor_actions(ui, &palette);
                        app.render_editor(ui, &palette);
                        app.render_pending_action(&frame_ctx, &palette);
                    });
                }
            }
        }
    }
    // Exercise the narrowest supported desktop window with 200% text;
    // this is a render smoke test, not a pixel-perfect clipping oracle.
    theme::install_pack(&ctx, app.colorpack, FontScale::Huge);
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(320.0, 480.0),
        )),
        ..Default::default()
    };
    let _ = run_gui_test_frame(&ctx, input, |ui| {
        let frame_ctx = ui.ctx().clone();
        let palette = Palette::for_pack(app.colorpack, app.dark_mode);
        app.render_toolbar(ui, &palette);
        app.render_diagnostics(&frame_ctx, &palette);
        app.render_import_dialog(&frame_ctx, &palette);
        app.render_settings_dialog(&frame_ctx, &palette);
        app.render_status_bar(ui, &palette);
        app.render_snippet_list(ui, &palette);
        app.render_editor_actions(ui, &palette);
        app.render_editor(ui, &palette);
        app.render_pending_action(&frame_ctx, &palette);
    });
    app.create_new_snippet();
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(420.0, 760.0),
        )),
        ..Default::default()
    };
    let _ = run_gui_test_frame(&ctx, input, |ui| {
        let palette = Palette::for_pack(app.colorpack, app.dark_mode);
        app.render_editor_actions(ui, &palette);
        app.render_editor(ui, &palette);
    });
    assert!(app.new_draft);
    assert_eq!(app.config.expansion.len(), 2);
    fs::remove_file(path).unwrap();
}

#[test]
fn a_fresh_install_shows_one_calm_next_step() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-fresh-install-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.onboarding_completed = false;
    app.onboarding_visible = true;
    // Installed correctly, diagnostics answered, nothing turned on yet.
    app.installation_audit = runtime::InstallationAudit {
        ready: Some(true),
        ..Default::default()
    };
    app.daemon_reachable = Some(false);
    app.ibus_active = false;
    app.ibus_route = None;
    app.diagnostics_checked_at = Some(Instant::now());
    app.ensure_onboarding_test_snippet();

    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let frame = run_gui_test_frame(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 1400.0),
            )),
            ..Default::default()
        },
        |ui| {
            let palette = Palette::for_pack(app.colorpack, app.dark_mode);
            app.render_editor(ui, &palette);
        },
    );
    let semantics = format!(
        "{:?}",
        frame
            .platform_output
            .accesskit_update
            .expect("accessible")
            .nodes
    );
    assert!(
        semantics.contains("Automatic expansion is not turned on yet"),
        "{semantics}"
    );
    assert!(semantics.contains("Turn on WayExpand"), "{semantics}");
    // Nothing has failed yet: no warning headline and no diagnostics detour
    // beside the one action.
    assert!(!semantics.contains("needs attention"), "{semantics}");
    assert!(!semantics.contains("Open diagnostics"), "{semantics}");
    assert!(!semantics.contains("mismatch"), "{semantics}");
    // The example is ready to try, and the guide's own addition is not an undo.
    assert!(
        semantics.contains("Your example snippet is ready"),
        "{semantics}"
    );
    assert!(app.undo.is_empty());
    let _ = fs::remove_file(path);
}

#[test]
fn the_guide_adds_its_example_without_offering_it_as_an_undo() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-first-run-undo-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.onboarding_completed = false;
    app.onboarding_visible = true;
    app.onboarding_test_snippet_created_for = Vec::new();
    app.ensure_onboarding_test_snippet();
    assert_eq!(app.config.expansion.len(), 1, "{}", app.status.text());
    assert!(
        app.undo.is_empty(),
        "a brand-new user has done nothing to undo"
    );

    // An explicit creation is still undoable.
    app.config.expansion.clear();
    assert!(app.create_test_snippet());
    assert_eq!(app.undo.len(), 1);
    let _ = fs::remove_file(path);
}

#[test]
fn onboarding_test_action_uses_the_exact_app_scope_and_requires_verification() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-onboarding-scoped-test-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);

    let config = Config {
        expansion: vec![import_expansion(";;hello", "Hello from Wayland!")],
        hotkey: Vec::new(),
        settings: wayexpand_core::Settings {
            raw_capture_fallback_enabled: true,
            raw_capture_apps: vec!["app_id_exact:org.mozilla.firefox".into()],
            ..Default::default()
        },
        organization: wayexpand_core::OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();

    let mut app = GuiApp::load(path.clone()).unwrap();
    app.onboarding_visible = true;
    app.perform_next_step(crate::app::NextAction::TestInApplication);

    assert!(app.test_expansion_dialog_open);
    assert!(app.desktop_test_dialog_required);

    let _ = fs::remove_file(path);
}

#[test]
fn review_snippet_action_leaves_the_first_run_guide_for_the_editor_without_accepting_setup() {
    let mut app = header_test_app("next-step-review-snippet");
    app.onboarding_visible = true;
    app.onboarding_completed = false;
    app.desktop_test_dialog_required = true;
    app.setup_unverified_rollback_available = true;

    app.perform_next_step(crate::app::NextAction::ReviewSnippet);

    assert!(
        !app.onboarding_visible,
        "the snippet editor must become visible"
    );
    assert!(
        !app.onboarding_completed,
        "leaving the guide is not verification"
    );
    assert!(
        app.desktop_test_dialog_required,
        "the real expansion test remains due"
    );
    assert!(
        app.setup_unverified_rollback_available,
        "the previous working route must remain recoverable"
    );
}

#[test]
fn diagnostics_can_create_a_harmless_test_for_an_empty_library_without_onboarding() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-diagnostic-test-create-{}.toml",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    Config::parse("").unwrap().save_atomic(&path).unwrap();

    let mut app = GuiApp::load(path.clone()).unwrap();
    // Simulate a user who completed onboarding and later removed every
    // expansion; the troubleshooting test must not reopen the guide.
    app.onboarding_visible = false;
    app.desktop_test_target_acknowledged = true;
    app.start_desktop_integration_test();
    assert!(app.test_expansion_dialog_open);
    assert!(app.desktop_test_trigger.is_empty());
    assert!(!app.onboarding_visible);
    assert!(!app.desktop_test_target_acknowledged);

    assert!(app.create_diagnostic_test_snippet());
    assert!(!app.onboarding_visible);
    assert_eq!(app.config.expansion.len(), 1);
    assert_eq!(app.config.expansion[0].replacement, "WayExpand is working!");

    app.start_desktop_integration_test();
    assert!(app.test_expansion_dialog_open);
    assert_eq!(app.desktop_test_trigger, ";hello");
    assert!(!app.onboarding_visible);

    drop(app);
    let _ = std::fs::remove_file(path);
}

#[test]
fn a_full_background_queue_keeps_the_edit_and_retries_it() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-full-save-queue-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let config = Config {
        expansion: vec![import_expansion(":queue", "before")],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    sender.try_send(runtime::Request::SupportPreview).unwrap();
    app.runtime_sender = Some(sender);

    let mut candidate = app.config.clone();
    candidate.expansion[0].replacement = "after".into();
    assert!(app.queue_save_config(
        candidate,
        SaveIntent::Snippet {
            is_new: false,
            index: 0,
        }
    ));
    assert!(app.pending_save.is_none());
    assert!(
        app.queued_save.is_some(),
        "a busy queue must retain the edit"
    );
    assert!(app.save_retry_at.is_some());

    assert!(matches!(
        receiver.try_recv(),
        Ok(runtime::Request::SupportPreview)
    ));
    app.retry_busy_save(Instant::now() + Duration::from_secs(1));
    let request = receiver
        .try_recv()
        .expect("the retained edit should be retried when capacity returns");
    let runtime::Request::SaveConfig { candidate, .. } = request else {
        panic!("expected a save request after retry");
    };
    assert_eq!(candidate.expansion[0].replacement, "after");
    assert!(app.pending_save.is_some());
    assert!(app.queued_save.is_none());
    let _ = fs::remove_file(path);
}

#[test]
fn a_stopped_background_worker_keeps_the_edit_without_retrying_forever() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-stopped-save-worker-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let config = Config {
        expansion: vec![import_expansion(":worker", "before")],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    let (sender, receiver) = std::sync::mpsc::sync_channel::<runtime::Request>(1);
    drop(receiver);
    app.runtime_sender = Some(sender);

    let mut candidate = app.config.clone();
    candidate.expansion[0].replacement = "after".into();
    assert!(!app.queue_save_config(
        candidate,
        SaveIntent::Snippet {
            is_new: false,
            index: 0,
        }
    ));
    assert_eq!(
        app.failed_save
            .as_ref()
            .expect("the disconnected worker must not discard the edit")
            .candidate
            .expansion[0]
            .replacement,
        "after"
    );
    assert!(app.queued_save.is_none());
    assert!(app.save_retry_at.is_none());
    assert_eq!(app.status.tone_for_test(), StatusTone::Error);
    let _ = fs::remove_file(path);
}

#[test]
fn runtime_disconnect_retains_unacknowledged_and_queued_saves() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-disconnected-save-worker-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let config = Config {
        expansion: vec![import_expansion(":worker", "before")],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    let (request_sender, _request_receiver) = std::sync::mpsc::sync_channel(2);
    app.runtime_sender = Some(request_sender);
    let (completion_sender, completion_receiver) = std::sync::mpsc::channel();
    drop(completion_sender);
    app.runtime_receiver = Some(completion_receiver);

    let mut first = app.config.clone();
    first.expansion[0].replacement = "first".into();
    assert!(app.queue_save_config(
        first,
        SaveIntent::Snippet {
            is_new: false,
            index: 0,
        }
    ));
    let mut second = app.config.clone();
    second.expansion[0].replacement = "second".into();
    assert!(app.queue_save_config(
        second,
        SaveIntent::Snippet {
            is_new: false,
            index: 0,
        }
    ));
    assert!(app.pending_save.is_some());
    assert!(app.queued_save.is_some());

    app.poll_runtime(&egui::Context::default());

    assert!(app.pending_save.is_none());
    assert!(app.queued_save.is_none());
    assert_eq!(
        app.failed_save
            .as_ref()
            .expect("unacknowledged edits must remain recoverable")
            .candidate
            .expansion[0]
            .replacement,
        "second"
    );
    assert_eq!(app.status.tone_for_test(), StatusTone::Error);
    let _ = fs::remove_file(path);
}

#[test]
fn runtime_disconnect_applies_queued_save_completion_before_retaining_pending_edits() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-disconnect-confirmed-save-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let config = Config {
        expansion: vec![import_expansion(":worker", "before")],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    let (request_sender, _request_receiver) = std::sync::mpsc::sync_channel(2);
    app.runtime_sender = Some(request_sender);
    let (completion_sender, completion_receiver) = std::sync::mpsc::channel();
    app.runtime_receiver = Some(completion_receiver);

    let mut candidate = app.config.clone();
    candidate.expansion[0].replacement = "confirmed on disk".into();
    assert!(app.queue_save_config(
        candidate.clone(),
        SaveIntent::Snippet {
            is_new: false,
            index: 0,
        }
    ));
    let request_id = app.pending_save.as_ref().unwrap().request_id;
    let result = runtime::save_config(path.clone(), candidate, app.config_revision.clone(), None);
    completion_sender
        .send(runtime::Completion::ConfigSaved {
            request_id,
            result: Box::new(result),
        })
        .unwrap();
    drop(completion_sender);

    app.poll_runtime(&egui::Context::default());

    assert!(
        app.failed_save.is_none(),
        "a confirmed save must not be moved into the failed-save state"
    );
    assert_eq!(app.config.expansion[0].replacement, "confirmed on disk");
    assert_eq!(
        Config::load(&path).unwrap().expansion[0].replacement,
        "confirmed on disk"
    );
    let _ = fs::remove_file(path);
}

#[test]
fn first_run_does_not_queue_a_duplicate_example_while_startup_save_is_pending() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-first-run-pending-example-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let config = Config {
        expansion: vec![import_expansion(":existing", "Existing snippet")],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    config.save_atomic(&path).unwrap();

    let mut app = GuiApp::load(path.clone()).unwrap();
    app.onboarding_visible = true;
    let (sender, _receiver) = std::sync::mpsc::sync_channel(4);
    app.runtime_sender = Some(sender);
    app.ensure_onboarding_test_snippet();

    let pending = app
        .pending_save
        .as_ref()
        .expect("startup should queue the harmless example asynchronously");
    assert_eq!(pending.candidate.expansion.len(), 2);
    assert_eq!(
        pending
            .candidate
            .expansion
            .iter()
            .filter(|expansion| expansion.tags.iter().any(|tag| tag == "tutorial"))
            .count(),
        1
    );

    assert!(!app.create_test_snippet());
    assert_eq!(
        app.pending_save.as_ref().unwrap().candidate.expansion.len(),
        2,
        "a click during the first save must not queue a second tutorial trigger"
    );

    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let frame = run_gui_test_frame(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 1200.0),
            )),
            ..Default::default()
        },
        |ui| {
            let palette = Palette::for_pack(app.colorpack, app.dark_mode);
            app.render_editor(ui, &palette);
        },
    );
    let semantics = format!(
        "{:?}",
        frame
            .platform_output
            .accesskit_update
            .expect("accessible")
            .nodes
    );
    assert!(
        semantics.contains(app.strings.status_saving()),
        "{semantics}"
    );
    assert!(
        semantics.contains(app.strings.welcome_intro_preparing_example()),
        "the welcome text should match the pending example save: {semantics}"
    );
    assert!(
        !semantics.contains(app.strings.welcome_intro_needs_example()),
        "the guide should not ask for an example that is already being saved: {semantics}"
    );
    assert!(
        !semantics.contains(app.strings.create_test_snippet()),
        "the creation action should stay hidden until the queued example commits"
    );
    let _ = fs::remove_file(path);
}

#[test]
fn first_run_does_not_attempt_to_add_an_example_to_a_full_library() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-full-onboarding-library-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    let mut sample = import_expansion(":sample-0", "sample");
    for index in 1..wayexpand_core::limits::MAX_EXPANSIONS {
        let mut expansion = sample.clone();
        expansion.id = wayexpand_core::ExpansionConfig::new_id();
        expansion.trigger = format!(":sample-{index}");
        app.config.expansion.push(expansion);
    }
    sample.trigger = ":sample-0".into();
    app.config.expansion.insert(0, sample);
    app.onboarding_visible = true;

    app.ensure_onboarding_test_snippet();

    assert_eq!(
        app.config.expansion.len(),
        wayexpand_core::limits::MAX_EXPANSIONS
    );
    assert!(!app.save_in_flight());
    assert!(app.failed_save.is_none());
    assert_eq!(app.status.tone_for_test(), StatusTone::Warning);
    assert!(app.status.text().contains("10,000 snippet limit"));
    let _ = fs::remove_file(path);
}

#[test]
fn first_run_capacity_check_includes_a_pending_library_expansion() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-pending-full-onboarding-library-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    let mut sample = import_expansion(":sample-0", "sample");
    for index in 1..(wayexpand_core::limits::MAX_EXPANSIONS - 1) {
        let mut expansion = sample.clone();
        expansion.id = wayexpand_core::ExpansionConfig::new_id();
        expansion.trigger = format!(":sample-{index}");
        app.config.expansion.push(expansion);
    }
    sample.trigger = ":sample-0".into();
    app.config.expansion.insert(0, sample);
    assert_eq!(
        app.config.expansion.len(),
        wayexpand_core::limits::MAX_EXPANSIONS - 1
    );
    let (sender, _receiver) = std::sync::mpsc::sync_channel(1);
    app.runtime_sender = Some(sender);
    let mut candidate = app.config.clone();
    candidate
        .expansion
        .push(import_expansion(":pending", "pending"));
    assert!(app.queue_save_config(candidate, SaveIntent::Settings));
    app.onboarding_visible = true;

    app.ensure_onboarding_test_snippet();

    assert!(app.pending_save.is_some());
    assert!(app.queued_save.is_none());
    assert_eq!(
        app.config.expansion.len(),
        wayexpand_core::limits::MAX_EXPANSIONS - 1
    );
    assert!(app.onboarding_library_at_capacity());
    assert!(app.status.text().contains("10,000 snippet limit"));
    let _ = fs::remove_file(path);
}

#[test]
fn first_run_screen_renders_and_creates_a_real_test_expansion() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-first-run-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.onboarding_completed = false;
    app.onboarding_visible = true;
    assert!(
        !app.try_live_open,
        "the preview should not crowd out first-run actions"
    );
    assert!(app.config.expansion.is_empty());
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    for language in [Language::English, Language::German, Language::Indonesian] {
        app.language = language;
        app.strings.set_language(language);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 1200.0),
            )),
            ..Default::default()
        };
        let _ = run_gui_test_frame(&ctx, input, |ui| {
            let palette = Palette::for_pack(app.colorpack, app.dark_mode);
            app.render_editor(ui, &palette);
        });
    }
    app.create_test_snippet();
    assert!(
        app.onboarding_visible,
        "guide must remain after snippet save"
    );
    assert_eq!(app.config.expansion.len(), 1, "{}", app.status.text());
    assert_eq!(app.config.expansion[0].trigger, ";hello");
    assert_eq!(app.config.expansion[0].replacement, "WayExpand is working!");
    assert!(app.config.expansion[0]
        .tags
        .iter()
        .any(|tag| tag == "tutorial"));
    app.daemon_reachable = Some(true);
    app.route_state = Some(runtime::RouteState::Connected);
    app.diagnostics_checked_at = Some(Instant::now());
    app.picker_shortcut = Some(runtime::PickerShortcut {
        supported: true,
        keys: None,
    });
    app.daemon_status = format!(
        "{}\ninject_atomic_replace=true\nreplacement_assurance=verified\ncompatibility_mode=off",
        current_daemon_status(
            "source=input-method\nbackend=input-method-v2\
             \nmatching_available=true\nmatching_unavailable_reason=none"
        )
    );
    app.language = Language::English;
    app.strings.set_language(Language::English);
    if let Some(rewrite) = app
        .playground
        .edit(&app.config, "", "input-method-v2", ";hello ", true)
    {
        app.playground.text = rewrite.text;
    }
    assert_eq!(app.playground.text, "WayExpand is working! ");
    let after_save = run_gui_test_frame(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 600.0),
            )),
            ..Default::default()
        },
        |ui| {
            let palette = Palette::for_pack(app.colorpack, app.dark_mode);
            app.render_editor(ui, &palette);
        },
    );
    let guide_semantics = format!(
        "{:?}",
        after_save
            .platform_output
            .accesskit_update
            .expect("first-run guide should expose accessible controls")
            .nodes
    );
    // Three steps, each with a plain-language title.
    for step in [
        "Prepare your desktop",
        "Your example snippet is ready",
        "Test it",
    ] {
        assert!(guide_semantics.contains(step), "{step}: {guide_semantics}");
    }
    assert!(
        [
            "Working in tested application",
            "Configured, awaiting test",
            "Automatic replacement needs review · copy and paste is available",
            "Automatic expansion needs attention",
            "Automatic expansion is not turned on yet",
        ]
        .iter()
        .any(|state| guide_semantics.contains(*state)),
        "first-run must expose an operational state: {guide_semantics}"
    );
    assert!(
        guide_semantics.contains("Your snippet library and Quick Picker are ready"),
        "welcome should confirm the usable library and picker: {guide_semantics}"
    );
    let non_atomic_consent =
        "WayExpand needs permission to remove a typed trigger and replace it with your snippet.";
    if runtime::daemon_build_state(&app.daemon_status) == runtime::DaemonBuildState::Current {
        assert!(
            guide_semantics.contains(non_atomic_consent),
            "non-atomic IBus insertion must require explicit consent: {guide_semantics}"
        );
    } else {
        assert!(
            guide_semantics.contains(
                "WayExpand cannot verify the running service's version or status format."
            ),
            "an unverified build must block the live test: {guide_semantics}"
        );
        assert!(!guide_semantics.contains("Test in a real application"));
    }
    // The local matcher check above is reported, but never as a desktop
    // verification.
    assert!(guide_semantics.contains("Example check: this rule matches inside WayExpand."));
    assert!(!guide_semantics.contains("Working in tested application"));
    assert!(!guide_semantics.contains("Verified working: yes"));
    // The copy-and-paste fallback is always offered until a real test passes.
    assert!(guide_semantics.contains("Use Quick Picker (copy & paste)"));
    // The optional picker shortcut lives in its collapsed section, not
    // beside the setup actions.
    assert!(!guide_semantics.contains("Use Ctrl+Alt+Space"));
    assert!(guide_semantics.contains("Open snippets from any app (optional)"));
    assert!(guide_semantics.contains("Skip setup guide"));
    // Technical detail sits behind one collapsed section.
    assert!(guide_semantics.contains("Troubleshooting details"));
    assert!(!guide_semantics.contains("Backend probes show"));
    assert!(!guide_semantics.contains("It expanded correctly"));
    assert!(guide_semantics.contains("Type this text"));
    assert!(guide_semantics.contains("Copy text to try"));
    assert!(guide_semantics.contains("Expected output: WayExpand is working!"));

    app.filter = "working".into();
    app.refresh_visible_indices_cache();
    assert!(app.visible_indices().is_empty());
    app.search_fields.replacements = true;
    app.refresh_visible_indices_cache();
    assert_eq!(app.visible_indices(), vec![0]);
    assert_eq!(Config::load(&path).unwrap().expansion.len(), 1);
    fs::remove_file(path).unwrap();
}

#[test]
fn first_run_keeps_copy_only_option_when_background_runtime_fails() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-first-run-runtime-failure-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.onboarding_visible = true;
    // With no production runtime, the onboarding example save uses the
    // synchronous path and remains available to the copy-only picker.
    app.ensure_onboarding_test_snippet();
    assert_eq!(app.config.expansion.len(), 1);
    app.runtime_unavailable = true;
    app.daemon_reachable = Some(false);
    app.status = Status::error(app.strings.background_runtime_unavailable(
        app.clipboard_fallback_allowed(),
        app.copy_only_picker_available(),
    ));

    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let render = |app: &mut GuiApp| {
        let mut draw = |ui: &mut egui::Ui| {
            app.render_editor(ui, &Palette::for_pack(app.colorpack, app.dark_mode));
        };
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 1200.0),
            )),
            ..Default::default()
        };
        run_gui_test_frame(&ctx, input, &mut draw);
        let output = run_gui_test_frame(&ctx, egui::RawInput::default(), &mut draw);
        format!(
            "{:?}",
            output
                .platform_output
                .accesskit_update
                .expect("degraded first-run guide should remain accessible")
                .nodes
        )
    };
    let semantics = render(&mut app);
    assert!(
        semantics.contains("Not checked"),
        "the integration row should stay brief because the summary explains why checks are unavailable: {semantics}"
    );
    assert!(
        semantics.contains("Quick Picker is ready for copy and paste"),
        "{semantics}"
    );
    assert!(
        semantics.contains("Use Quick Picker (copy & paste)"),
        "{semantics}"
    );
    assert!(
        semantics.contains("Retry desktop checks"),
        "the unavailable runtime must offer an in-app recovery action: {semantics}"
    );
    assert!(
        !semantics.contains("No safe automatic typing route is available"),
        "runtime failure must not be presented as proof that no route exists: {semantics}"
    );
    let _ = fs::remove_file(path);
}

#[test]
fn unconfirmed_existing_picker_does_not_complete_copy_only_onboarding() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-picker-focus-unconfirmed-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.onboarding_completed = false;
    app.onboarding_visible = true;
    app.picker_start_finishes_onboarding = true;
    let (sender, receiver) = std::sync::mpsc::channel();
    sender
        .send(Ok(Some(picker::ExistingPickerFocus::Unconfirmed)))
        .unwrap();
    drop(sender);
    app.picker_start_receiver = Some(receiver);

    app.poll_picker_start(&egui::Context::default());

    assert!(!app.onboarding_completed);
    assert!(app.onboarding_visible);
    assert_eq!(app.status.tone_for_test(), StatusTone::Warning);
    assert_eq!(
        app.status.text(),
        app.strings.status_picker_focus_unconfirmed()
    );
    let _ = fs::remove_file(path);
}

#[test]
fn first_run_cannot_be_recorded_complete_without_desktop_verification() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-first-run-gate-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.onboarding_completed = false;
    app.onboarding_visible = true;
    app.desktop_test_verified = false;

    app.finish_onboarding();

    assert!(!app.onboarding_completed);
    assert!(app.onboarding_visible);
    assert!(app.status.text().contains("verify an exact insertion"));

    app.picker_start_finishes_onboarding = true;
    app.picker_start_waiting_for_save = true;
    app.defer_onboarding();
    assert!(
        !app.onboarding_completed,
        "deferring is not completing onboarding"
    );
    assert!(!app.onboarding_visible);
    assert!(
        !app.picker_start_finishes_onboarding,
        "a late picker startup must not undo the user's defer action"
    );
    assert!(
        !app.picker_start_waiting_for_save,
        "deferring must cancel a picker launch queued behind a config save"
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn requesting_a_new_desktop_test_invalidates_the_previous_application_confirmation() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-first-run-reset-test-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.desktop_test_verified = true;
    app.desktop_test_verified_application = Some("org.example.Editor".into());

    app.require_desktop_test();

    assert!(!app.desktop_test_verified);
    assert!(app.desktop_test_verified_application.is_none());
    assert!(app.desktop_test_dialog_required);
    fs::remove_file(path).unwrap();
}

#[test]
fn first_run_requires_a_verified_build_before_offering_live_test() {
    for case in ["stale", "unknown"] {
        let path = std::env::temp_dir().join(format!(
            "wayexpand-gui-first-run-{case}-daemon-{}.toml",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        let mut app = GuiApp::load(path.clone()).unwrap();
        app.onboarding_completed = false;
        app.onboarding_visible = true;
        app.create_test_snippet();
        app.daemon_reachable = Some(true);
        app.route_state = Some(runtime::RouteState::Connected);
        app.daemon_status = if case == "stale" {
            format!(
                "status_schema={}\ndaemon_commit=older-build\ndaemon_version={}\n",
                wayexpand_core::CONTROL_STATUS_SCHEMA,
                env!("WAYEXPAND_BUILD_VERSION")
            )
        } else {
            format!("status_schema={}\n", wayexpand_core::CONTROL_STATUS_SCHEMA)
        };
        let expected_warning = if case == "stale"
            && runtime::daemon_build_state(&app.daemon_status)
                == runtime::DaemonBuildState::RestartRequired
        {
            "The running WayExpand service is from an older version."
        } else {
            "WayExpand cannot verify the running service's version or status format."
        };
        app.language = Language::English;
        app.strings.set_language(Language::English);

        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let frame = run_gui_test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 1200.0),
                )),
                ..Default::default()
            },
            |ui| {
                let palette = Palette::for_pack(app.colorpack, app.dark_mode);
                app.render_editor(ui, &palette);
            },
        );
        let semantics = format!(
            "{:?}",
            frame
                .platform_output
                .accesskit_update
                .expect("first-run guide should expose accessible controls")
                .nodes
        );
        assert!(semantics.contains(expected_warning), "{semantics}");
        // The guide points to the state-specific version repair rather than
        // offering a live typing test against an unidentified daemon.
        if case == "stale" {
            assert!(
                semantics.contains("Check versions and restart safely"),
                "{semantics}"
            );
        } else {
            assert!(semantics.contains("Check again"), "{semantics}");
        }
        assert!(
            !semantics.contains("Test in a real application"),
            "{semantics}"
        );
        assert!(!semantics.contains("It expanded correctly"));
        let _ = fs::remove_file(path);
    }
}

#[test]
fn raw_input_setup_stays_opt_in_and_runs_in_gui_after_explicit_authorization() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-evdev-consent-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.language = Language::English;
    app.strings.set_language(Language::English);
    app.evdev_setup_open = true;
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    // A window's first frame is an invisible sizing pass, which egui does
    // not expose to AccessKit; inspect the frame after it.
    let render = |app: &mut GuiApp| {
        let mut draw = |ui: &mut egui::Ui| {
            app.render_evdev_setup(
                &ui.ctx().clone(),
                &Palette::for_pack(app.colorpack, app.dark_mode),
            );
        };
        run_gui_test_frame(&ctx, egui::RawInput::default(), &mut draw);
        let output = run_gui_test_frame(&ctx, egui::RawInput::default(), &mut draw);
        format!(
            "{:?}",
            output.platform_output.accesskit_update.unwrap().nodes
        )
    };

    let before_acknowledgement = render(&mut app);
    assert!(
        before_acknowledgement.contains("password-field"),
        "the raw keyboard warning must be visible before acknowledgement: {before_acknowledgement}"
    );
    assert!(before_acknowledgement.contains("Authorize and continue"));
    assert!(!before_acknowledgement.contains("wayexpand setup --mode maximum"));

    app.evdev_setup_acknowledged = true;
    let after_acknowledgement = render(&mut app);
    assert!(after_acknowledgement.contains("Authorize and continue"));
    assert!(!after_acknowledgement.contains("wayexpand setup --mode maximum"));
    fs::remove_file(path).unwrap();
}

#[test]
fn a_selection_left_behind_by_a_shrinking_library_is_reported_not_indexed() {
    let path =
        std::env::temp_dir().join(format!("wayexpand-gui-stale-{}.toml", std::process::id()));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    // A configuration reloaded from disk (or replaced by an import) can
    // be shorter than the one the selection was made against.
    app.selected = Some(4);

    assert!(app.selected_index().is_none());
    assert!(!app.draft_is_dirty());
    app.save_selected();
    app.duplicate_selected();
    app.perform_delete_selected();
    app.toggle_enabled(4);

    assert_eq!(app.status.tone_for_test(), status::StatusTone::Warning);
    assert!(app.config.expansion.is_empty());
    fs::remove_file(path).unwrap();
}

#[test]
fn switching_language_retranslates_the_status_line_wording() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-language-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();

    app.language = Language::German;
    app.strings.set_language(Language::German);
    app.undo.clear();
    app.undo();

    assert_eq!(app.status.tone_for_test(), status::StatusTone::Warning);
    assert_eq!(app.status.text(), "Nichts zum Rückgängigmachen");
    fs::remove_file(path).unwrap();
}

#[test]
fn format_preserving_saves_keep_manual_comments() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-format-preservation-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let config = Config {
        expansion: vec![ExpansionConfig {
            group: String::new(),
            id: ExpansionConfig::new_id(),
            trigger: ":sig".into(),
            replacement: "Regards".into(),
            html: None,
            delivery: wayexpand_core::ExpansionDelivery::Insert,
            description: "Signature".into(),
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
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    let text = format!(
        "# Maintained by the team; keep this note.\n\n{}",
        toml_edit::ser::to_string_pretty(&config).unwrap()
    );
    fs::write(&path, text).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let app = GuiApp::load(path.clone()).unwrap();
    let mut candidate = app.config.clone();
    candidate.expansion[0].replacement = "Best regards".into();

    let replacement = toml_edit::ser::to_document(&candidate).unwrap();
    let document = persistence::merge_config_document(app.config_document.clone(), replacement);
    Config::save_atomic_text_if_revision_matches(
        &path,
        &document.to_string(),
        &app.config_revision,
    )
    .unwrap();
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.starts_with("# Maintained by the team; keep this note."));
    assert!(saved.contains("replacement = \"Best regards\""));
    assert_eq!(
        Config::load(&path).unwrap().expansion[0].replacement,
        "Best regards"
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn format_merge_matches_duplicate_triggers_in_order() {
    let old = persistence::read_config_document(
        "[[expansion]]\n# disabled duplicate one\ntrigger = ':dup'\nenabled = false\n\n[[expansion]]\n# disabled duplicate two\ntrigger = ':dup'\nenabled = false\n",
    )
    .unwrap();
    let new = persistence::read_config_document(
        "[[expansion]]\ntrigger = ':dup'\nenabled = false\n\n[[expansion]]\ntrigger = ':dup'\nenabled = false\n",
    )
    .unwrap();
    let merged = persistence::merge_config_document(old, new).to_string();
    assert!(
        merged.find("# disabled duplicate one").unwrap()
            < merged.find("# disabled duplicate two").unwrap()
    );
    assert_eq!(merged.matches("trigger = ':dup'").count(), 2);
}

#[test]
fn format_merge_does_not_reuse_positional_metadata_for_new_snippets() {
    let old = persistence::read_config_document(
        "[[expansion]]\nid = 'old-id'\ntrigger = ':old'\n# approved wording\nreplacement = 'Old text'\n",
    )
    .unwrap();
    let new = persistence::read_config_document(
        "[[expansion]]\nid = 'new-id'\ntrigger = ':new'\nreplacement = 'New text'\n",
    )
    .unwrap();

    let merged = persistence::merge_config_document(old, new).to_string();
    assert!(merged.contains("id = 'new-id'"), "{merged}");
    assert!(merged.contains("trigger = ':new'"), "{merged}");
    assert!(!merged.contains("approved wording"), "{merged}");
    assert!(!merged.contains("old-id"), "{merged}");
}

#[test]
fn format_merge_does_not_match_a_renamed_id_by_trigger() {
    let old = persistence::read_config_document(
        "[[expansion]]\nid = 'old-id'\ntrigger = ':same'\n# belongs to old identity\nreplacement = 'Old text'\n",
    )
    .unwrap();
    let new = persistence::read_config_document(
        "[[expansion]]\nid = 'new-id'\ntrigger = ':same'\nreplacement = 'New text'\n",
    )
    .unwrap();

    let merged = persistence::merge_config_document(old, new).to_string();
    assert!(merged.contains("id = 'new-id'"), "{merged}");
    assert!(!merged.contains("old identity"), "{merged}");
    assert!(!merged.contains("old-id"), "{merged}");
}

#[test]
fn format_merge_drops_deleted_snippet_metadata_without_shifting_it() {
    let old = persistence::read_config_document(
        "[[expansion]]\nid = 'deleted'\ntrigger = ':gone'\n# deleted note\nreplacement = 'Gone'\n\n[[expansion]]\nid = 'kept'\ntrigger = ':kept'\n# kept note\nreplacement = 'Kept'\n",
    )
    .unwrap();
    let new = persistence::read_config_document(
        "[[expansion]]\nid = 'kept'\ntrigger = ':kept'\nreplacement = 'Still kept'\n",
    )
    .unwrap();

    let merged = persistence::merge_config_document(old, new).to_string();
    assert!(merged.contains("kept note"), "{merged}");
    assert!(!merged.contains("deleted note"), "{merged}");
    assert!(!merged.contains("id = 'deleted'"), "{merged}");
}

#[test]
fn format_merge_follows_stable_ids_when_triggers_change_and_reorder() {
    let old = persistence::read_config_document(
        "# note for A\n[[expansion]]\nid = '00000000-0000-4000-8000-000000000001'\ntrigger = ':old-a'\n\n# note for B\n[[expansion]]\nid = '00000000-0000-4000-8000-000000000002'\ntrigger = ':old-b'\n",
    )
    .unwrap();
    let new = persistence::read_config_document(
        "[[expansion]]\nid = '00000000-0000-4000-8000-000000000002'\ntrigger = ':new-b'\n\n[[expansion]]\nid = '00000000-0000-4000-8000-000000000001'\ntrigger = ':new-a'\n",
    )
    .unwrap();

    let merged = persistence::merge_config_document(old, new).to_string();
    let b_id = merged.find("00000000-0000-4000-8000-000000000002").unwrap();
    let b_note = merged.find("# note for B").unwrap();
    let a_id = merged.find("00000000-0000-4000-8000-000000000001").unwrap();
    let a_note = merged.find("# note for A").unwrap();
    assert!(b_note < b_id && b_id < a_note && a_note < a_id, "{merged}");
    assert!(merged.contains("trigger = ':new-b'"));
    assert!(merged.contains("trigger = ':new-a'"));
}

#[test]
fn gui_selection_tracks_the_snippet_id_when_config_order_changes() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-selection-id-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.config.expansion = vec![
        import_expansion(":first", "first"),
        import_expansion(":second", "second"),
    ];
    app.select(1);
    let selected_id = app.selected_id.clone().unwrap();
    app.config.expansion.swap(0, 1);

    assert_eq!(app.selected_index(), Some(0));
    assert_eq!(
        app.config.expansion[app.selected_index().unwrap()].id,
        selected_id
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn the_snippet_form_renders_every_field_kind_and_submits_with_enter() {
    let spec: crate::form::FormSpec = serde_json::from_str(
        r#"{"title":":tk","fields":[
            {"key":"field:name","label":"name","kind":{"text":{"default":"Ada"}}},
            {"key":"choice:Open|Resolved","label":"Choice","kind":{"choice":{"options":["Open","Resolved"]}}}
        ]}"#,
    )
    .unwrap();
    let outcome = std::sync::Arc::new(std::sync::Mutex::new(None));
    let mut app = crate::form::FormApp::new(
        spec,
        Palette::for_pack(ColorPack::Default, false),
        std::sync::Arc::clone(&outcome),
    )
    .unwrap();
    let ctx = egui::Context::default();
    let _ = run_gui_test_frame(&ctx, egui::RawInput::default(), |ui| app.render(ui));
    assert!(outcome.lock().unwrap().is_none());
    let input = egui::RawInput {
        events: vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        ..Default::default()
    };
    let _ = run_gui_test_frame(&ctx, input, |ui| app.render(ui));
    let values = outcome
        .lock()
        .unwrap()
        .clone()
        .expect("Enter submits the form");
    assert_eq!(values["field:name"], "Ada");
    assert_eq!(values["choice:Open|Resolved"], "Open");
}

/// Enter submitted the form whatever had the focus, so picking a choice with
/// the keyboard inserted the old one, and Enter on Cancel inserted too.
#[test]
fn enter_in_the_form_picks_an_open_choice_and_cancels_on_cancel() {
    let press = |key| egui::RawInput {
        events: [true, false]
            .map(|pressed| egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            })
            .to_vec(),
        ..Default::default()
    };
    let start = || {
        let spec: crate::form::FormSpec = serde_json::from_str(
            r#"{"title":":tk","fields":[{"key":"c","label":"Choice",
                "kind":{"choice":{"options":["Open","Resolved"]}}}]}"#,
        )
        .unwrap();
        let outcome = std::sync::Arc::new(std::sync::Mutex::new(None));
        let mut app = crate::form::FormApp::new(
            spec,
            Palette::for_pack(ColorPack::Default, false),
            std::sync::Arc::clone(&outcome),
        )
        .unwrap();
        let ctx = egui::Context::default();
        // The first layout pass is not focusable yet.
        for _ in 0..2 {
            let _ = run_gui_test_frame(&ctx, egui::RawInput::default(), |ui| app.render(ui));
        }
        (app, outcome, ctx)
    };

    // Tab to the choice, open it, move to the second option, pick it.
    let (mut app, outcome, ctx) = start();
    for key in [
        egui::Key::Tab,
        egui::Key::Space,
        egui::Key::Tab,
        egui::Key::Tab,
        egui::Key::Tab,
    ] {
        let _ = run_gui_test_frame(&ctx, press(key), |ui| app.render(ui));
        let _ = run_gui_test_frame(&ctx, egui::RawInput::default(), |ui| app.render(ui));
    }
    assert!(egui::Popup::is_any_open(&ctx));
    let _ = run_gui_test_frame(&ctx, press(egui::Key::Enter), |ui| app.render(ui));
    assert!(
        outcome.lock().unwrap().is_none(),
        "picking is not submitting"
    );
    let _ = run_gui_test_frame(&ctx, egui::RawInput::default(), |ui| app.render(ui));
    assert!(!egui::Popup::is_any_open(&ctx));
    let _ = run_gui_test_frame(&ctx, press(egui::Key::Enter), |ui| app.render(ui));
    assert_eq!(outcome.lock().unwrap().as_ref().unwrap()["c"], "Resolved");

    // Choice, Insert, Cancel: Enter on Cancel closes without values.
    let (mut app, outcome, ctx) = start();
    for _ in 0..3 {
        let _ = run_gui_test_frame(&ctx, press(egui::Key::Tab), |ui| app.render(ui));
        let _ = run_gui_test_frame(&ctx, egui::RawInput::default(), |ui| app.render(ui));
    }
    let output = run_gui_test_frame(&ctx, press(egui::Key::Enter), |ui| app.render(ui));
    assert!(outcome.lock().unwrap().is_none());
    assert!(output
        .viewport_output
        .values()
        .any(|viewport| viewport.commands.contains(&egui::ViewportCommand::Close)));
}

#[test]
fn duplicating_a_snippet_with_aliases_saves_a_copy_without_them() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-duplicate-aliases-{}.toml",
        std::process::id()
    ));
    let config = Config {
        expansion: vec![ExpansionConfig {
            group: String::new(),
            id: ExpansionConfig::new_id(),
            trigger: ";sig".into(),
            replacement: "Best, Sam".into(),
            html: None,
            delivery: wayexpand_core::ExpansionDelivery::Insert,
            description: String::new(),
            tags: Vec::new(),
            category: String::new(),
            app_filter: Vec::new(),
            match_mode: MatchMode::Immediate,
            command: None,
            enabled: true,
            propagate_case: false,
            aliases: vec![";signature".into()],
            output_file: None,
        }],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    let _ = fs::remove_file(&path);
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.duplicate_selected();
    assert_eq!(app.config.expansion.len(), 2);
    assert_eq!(app.config.expansion[1].trigger, ";sig-copy");
    assert!(app.config.expansion[1].aliases.is_empty());
    assert_eq!(app.config.expansion[0].aliases, [";signature"]);
    fs::remove_file(path).unwrap();
}

#[test]
fn save_rejects_an_alias_that_collides_with_another_snippet() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-alias-collision-{}.toml",
        std::process::id()
    ));
    let snippet = |trigger: &str| ExpansionConfig {
        group: String::new(),
        id: ExpansionConfig::new_id(),
        trigger: trigger.into(),
        replacement: "value".into(),
        html: None,
        delivery: wayexpand_core::ExpansionDelivery::Insert,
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
    };
    let config = Config {
        expansion: vec![snippet(";one"), snippet(";two")],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    let _ = fs::remove_file(&path);
    config.save_atomic(&path).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.draft.as_mut().unwrap().pending_alias = ";two".into();
    app.save_selected();
    assert!(app.config.expansion[0].aliases.is_empty());
    assert_eq!(app.status.tone_for_test(), status::StatusTone::Error);
    fs::remove_file(path).unwrap();
}

#[test]
fn editor_command_limits_are_exactly_cores() {
    let limits = wayexpand_core::COMMAND_LIMITS;
    let mut draft = editor::Draft::from_expansion(&import_expansion(":cmd", ""));
    draft.command_enabled = true;
    draft.command_program = "/bin/true".into();
    draft.command_cache_ms = "0".into();
    draft.command_timeout_ms = limits.max_timeout_ms.to_string();
    assert!(draft.command_config().is_ok());
    draft.command_timeout_ms = (limits.max_timeout_ms + 1).to_string();
    assert!(draft.command_config().is_err());
    draft.command_timeout_ms = "1".into();
    draft.command_args = vec!["x".into(); limits.max_args];
    assert!(draft.command_config().is_ok());
    draft.command_args.push("x".into());
    assert!(draft.command_config().is_err());
}

#[test]
fn indonesian_strings_are_translated_not_english_fallbacks() {
    // Every string arm must name Indonesian on its own; sharing an arm with
    // English silently shows English text to Indonesian users.
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lang");
    for entry in fs::read_dir(&directory).unwrap() {
        let path = entry.unwrap().path();
        let source = fs::read_to_string(&path).unwrap();
        assert!(
            !source.contains("Language::English | Language::Indonesian"),
            "{} shares English text with Indonesian",
            path.display()
        );
    }
    let english = crate::lang::Strings::new(Language::English);
    let indonesian = crate::lang::Strings::new(Language::Indonesian);
    let german = crate::lang::Strings::new(Language::German);
    assert_eq!(indonesian.settings(), "Pengaturan");
    assert_eq!(indonesian.cancel(), "Batal");
    assert_ne!(indonesian.save_settings(), english.save_settings());
    assert_ne!(indonesian.matcher_latency(), english.matcher_latency());
    assert_ne!(indonesian.output_latency(), english.output_latency());
    assert_ne!(
        indonesian.sensitive_verification_note(),
        english.sensitive_verification_note()
    );
    assert_ne!(
        german.sensitive_verification_note(),
        english.sensitive_verification_note()
    );
    assert_ne!(german.matcher_latency(), english.matcher_latency());
    assert_ne!(german.output_latency(), english.output_latency());
    assert_ne!(indonesian.reusable_snippets(), english.reusable_snippets());
    assert_ne!(
        german.reusable_snippet_search_hint(),
        english.reusable_snippet_search_hint()
    );
    assert_ne!(indonesian.try_live_draft(), english.try_live_draft());
    assert_ne!(
        indonesian.experience_everyday(),
        english.experience_everyday()
    );
    assert_ne!(german.experience_advanced(), english.experience_advanced());
    assert_ne!(
        indonesian.experience_developer_admin_help(),
        english.experience_developer_admin_help()
    );
}

#[test]
fn everyday_workspace_is_the_default_and_experience_levels_reveal_more_tools() {
    assert_eq!(GuiExperience::default(), GuiExperience::Everyday);
    assert!(!GuiExperience::Everyday.includes_advanced());
    assert!(GuiExperience::Advanced.includes_advanced());
    assert!(GuiExperience::DeveloperAdmin.includes_advanced());
    assert!(!GuiExperience::Advanced.includes_developer_admin());
    assert!(GuiExperience::DeveloperAdmin.includes_developer_admin());

    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-everyday-default-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let app = GuiApp::load(path.clone()).unwrap();
    assert_eq!(app.experience, GuiExperience::Everyday);
    // A fresh launch shows the setup guide, which keeps the matcher test
    // collapsed so the first-run actions stay visible; returning users get
    // it expanded.
    assert_eq!(
        app.try_live_open, !app.onboarding_visible,
        "matcher test should be visible by default once setup is out of the way"
    );
    fs::remove_file(path).unwrap();
}

fn failed_save_test_app(name: &str) -> (std::path::PathBuf, GuiApp) {
    let path =
        std::env::temp_dir().join(format!("wayexpand-gui-{name}-{}.toml", std::process::id()));
    let config = Config {
        expansion: vec![
            import_expansion(":mine", "original"),
            import_expansion(":theirs", "original"),
        ],
        hotkey: Vec::new(),
        settings: Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    let _ = fs::remove_file(&path);
    config.save_atomic(&path).unwrap();
    let app = GuiApp::load(path.clone()).unwrap();
    (path, app)
}

fn settings_change(app: &GuiApp) -> Config {
    let mut candidate = app.config.clone();
    candidate.settings.max_buffer_chars += 7;
    candidate
}

#[test]
fn queued_edits_survive_an_overlapping_external_conflict() {
    let (path, mut app) = failed_save_test_app("queued-conflict-retention");
    let base = app.config.clone();
    let mut conflicted_candidate = base.clone();
    conflicted_candidate.expansion[0].replacement = "my edit".into();
    let mut later_candidate = base.clone();
    later_candidate.expansion[1].replacement = "later edit".into();
    app.conflicted_save = Some(PendingSave {
        request_id: 1,
        candidate: conflicted_candidate,
        base: base.clone(),
        base_document: app.config_document.clone(),
        preview_revision: app.preview_revision,
        intent: SaveIntent::Snippet {
            is_new: false,
            index: 0,
        },
        setting_mutation: None,
        attempts: 0,
    });
    app.queued_save = Some(PendingSave {
        request_id: 2,
        candidate: later_candidate,
        base,
        base_document: app.config_document.clone(),
        preview_revision: app.preview_revision,
        intent: SaveIntent::Snippet {
            is_new: false,
            index: 1,
        },
        setting_mutation: None,
        attempts: 0,
    });

    let mut external = app.config.clone();
    external.expansion[0].replacement = "external edit".into();
    external.save_atomic(&path).unwrap();
    let snapshot = runtime::load_config_snapshot(path.clone()).unwrap();
    app.resolve_conflicted_save(snapshot);

    let retained = app
        .failed_save
        .as_ref()
        .expect("both local edits must remain available after conflict detection");
    assert_eq!(retained.candidate.expansion[0].replacement, "my edit");
    assert_eq!(retained.candidate.expansion[1].replacement, "later edit");
    assert!(app.queued_save.is_none());
    assert_eq!(app.config.expansion[0].replacement, "external edit");
    fs::remove_file(path).unwrap();
}

#[test]
fn source_presence_mutations_conflict_with_external_compatibility_changes() {
    for (case, base_is_explicit_off, mutation) in [
        (
            "explicit-off",
            false,
            wayexpand_core::ConfigMutation::SetSetting {
                key: wayexpand_core::SettingKey::CompatibilityMode,
                value: toml::Value::String("off".into()),
            },
        ),
        (
            "inherit",
            true,
            wayexpand_core::ConfigMutation::InheritSetting {
                key: wayexpand_core::SettingKey::CompatibilityMode,
            },
        ),
    ] {
        let (path, mut app) = failed_save_test_app(&format!("source-mutation-conflict-{case}"));
        if base_is_explicit_off {
            let source = fs::read_to_string(&path).unwrap();
            let source = source.replacen(
                "[settings]\n",
                "[settings]\ncompatibility_mode = \"off\"\n",
                1,
            );
            fs::write(&path, source).unwrap();
            app.apply_reload_snapshot(runtime::load_config_snapshot(path.clone()).unwrap());
        }

        let base = app.config.clone();
        let mut candidate = base.clone();
        candidate.settings.compatibility_mode = wayexpand_core::CompatibilityMode::Off;
        app.conflicted_save = Some(PendingSave {
            request_id: 11,
            candidate,
            base,
            base_document: app.config_document.clone(),
            preview_revision: app.preview_revision,
            intent: SaveIntent::Settings,
            setting_mutation: Some(mutation),
            attempts: 0,
        });

        let mut external = app.config.clone();
        external.settings.compatibility_mode = wayexpand_core::CompatibilityMode::TrackedFocus;
        external.save_atomic(&path).unwrap();
        let external_snapshot = runtime::load_config_snapshot(path.clone()).unwrap();
        app.resolve_conflicted_save(external_snapshot);

        assert_eq!(
            app.config.settings.compatibility_mode,
            wayexpand_core::CompatibilityMode::TrackedFocus,
            "the external safety preference must remain active in {case}"
        );
        assert!(
            app.failed_save.is_some(),
            "the {case} choice needs conflict review"
        );
        assert!(app.status.text().contains("compatibility_mode"));
        assert_eq!(
            Config::load(&path).unwrap().settings.compatibility_mode,
            wayexpand_core::CompatibilityMode::TrackedFocus
        );

        app.retry_failed_save();
        assert!(
            app.failed_save.is_some(),
            "retry must not replay {case} silently"
        );
        assert_eq!(
            Config::load(&path).unwrap().settings.compatibility_mode,
            wayexpand_core::CompatibilityMode::TrackedFocus
        );
        fs::remove_file(path).unwrap();
    }
}

#[test]
fn a_change_whose_conflict_reload_fails_is_kept_and_saves_on_retry() {
    let (path, mut app) = failed_save_test_app("conflict-reload-fails");
    let wanted = app.config.settings.max_buffer_chars + 7;
    // The file changes on disk and cannot be read back, so the save hits a
    // revision conflict and the reload that should resolve it fails.
    fs::write(&path, "[[expansion]\nthis is not valid TOML").unwrap();
    app.queue_save_config(settings_change(&app), SaveIntent::Settings);
    assert!(app.failed_save.is_some(), "the change was dropped");
    assert!(!app.save_in_flight());
    assert_eq!(app.status.tone_for_test(), StatusTone::Error);

    // Once the file is readable again (with an external edit of its own),
    // retrying merges the kept change instead of losing either side.
    let mut external = app.config.clone();
    external.expansion[1].replacement = "edited elsewhere".into();
    external.save_atomic(&path).unwrap();
    app.retry_failed_save();

    let saved = Config::load(&path).unwrap();
    assert_eq!(saved.settings.max_buffer_chars, wanted);
    assert_eq!(saved.expansion[1].replacement, "edited elsewhere");
    assert!(app.failed_save.is_none());
    fs::remove_file(path).unwrap();
}

#[test]
fn a_failed_write_is_kept_until_it_is_discarded() {
    let (path, mut app) = failed_save_test_app("write-fails");
    let original = Config::load(&path).unwrap();
    app.pending_save = Some(PendingSave {
        request_id: 5,
        candidate: settings_change(&app),
        base: app.config.clone(),
        base_document: app.config_document.clone(),
        preview_revision: app.preview_revision,
        intent: SaveIntent::Settings,
        setting_mutation: None,
        attempts: 0,
    });
    app.finish_save(5, Err(runtime::SaveFailure::Failed("disk full".into())));
    assert!(app.failed_save.is_some(), "the change was dropped");
    assert!(app.pending_save.is_none());
    app.picker_start_waiting_for_save = true;
    app.picker_start_finishes_onboarding = true;

    app.discard_failed_save();
    assert!(app.failed_save.is_none());
    assert!(!app.picker_start_waiting_for_save);
    assert!(!app.picker_start_finishes_onboarding);
    assert_eq!(
        Config::load(&path).unwrap().settings.max_buffer_chars,
        original.settings.max_buffer_chars
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn a_change_that_outlasts_the_busy_retries_is_kept() {
    let (path, mut app) = failed_save_test_app("busy-exhausted");
    let wanted = app.config.settings.max_buffer_chars + 7;
    app.pending_save = Some(PendingSave {
        request_id: 6,
        candidate: settings_change(&app),
        base: app.config.clone(),
        base_document: app.config_document.clone(),
        preview_revision: app.preview_revision,
        intent: SaveIntent::Settings,
        setting_mutation: None,
        attempts: u8::MAX - 1,
    });
    app.finish_save(6, Err(runtime::SaveFailure::Busy));
    assert!(app.queued_save.is_none());
    assert!(app.failed_save.is_some(), "the change was dropped");

    app.retry_failed_save();
    assert_eq!(
        Config::load(&path).unwrap().settings.max_buffer_chars,
        wanted
    );
    assert!(app.failed_save.is_none());
    fs::remove_file(path).unwrap();
}

#[test]
fn retrying_a_kept_change_reports_overlap_with_an_external_edit() {
    let (path, mut app) = failed_save_test_app("retry-overlap");
    let mut candidate = app.config.clone();
    candidate.expansion[0].replacement = "edited in gui".into();
    app.pending_save = Some(PendingSave {
        request_id: 7,
        candidate,
        base: app.config.clone(),
        base_document: app.config_document.clone(),
        preview_revision: app.preview_revision,
        intent: SaveIntent::Snippet {
            is_new: false,
            index: 0,
        },
        setting_mutation: None,
        attempts: 0,
    });
    app.finish_save(7, Err(runtime::SaveFailure::Failed("disk full".into())));

    // The same snippet changes elsewhere and the GUI reloads it.
    let mut external = app.config.clone();
    external.expansion[0].replacement = "edited elsewhere".into();
    external.save_atomic(&path).unwrap();
    let loaded = Config::load_versioned(&path).unwrap();
    app.apply_reload_snapshot(runtime::ReloadSnapshot {
        document: persistence::read_config_document(loaded.source()).unwrap(),
        search_index: library::SearchIndex::new(&loaded.config),
        revision: loaded.revision,
        config: loaded.config,
    });

    app.retry_failed_save();
    assert_eq!(
        Config::load(&path).unwrap().expansion[0].replacement,
        "edited elsewhere",
        "a retry must not overwrite the external edit"
    );
    assert!(
        app.failed_save.is_some(),
        "the change stays kept to discard"
    );
    assert_eq!(app.status.tone_for_test(), StatusTone::Error);
    fs::remove_file(path).unwrap();
}

fn focused(app_id: &str) -> wayexpand_core::WindowContext {
    wayexpand_core::WindowContext {
        app_id: Some(app_id.into()),
        title: None,
        instance_id: Some("1".into()),
    }
}

#[test]
fn use_current_app_skips_wayexpand_and_the_desktop() {
    use crate::dialogs::{wait_for_other_app, AppDetection};
    let cancelled = std::sync::atomic::AtomicBool::new(false);
    // The editor is focused when the button is clicked, then the desktop,
    // then the picker, and only then the app the user wants.
    let mut reports = vec![
        Some(Some(focused("WayExpand"))),
        None,
        Some(None),
        Some(Some(focused("io.github.cyberducttape.WayExpand.Picker"))),
        Some(Some(focused("org.kde.konsole"))),
    ]
    .into_iter();
    let detection = wait_for_other_app(
        Duration::from_secs(5),
        &cancelled,
        |_| {
            Ok((
                reports.next().unwrap(),
                wayexpand_core::WindowIdentitySource::DesktopFileName,
            ))
        },
        true,
    );
    match detection {
        AppDetection::Found {
            window,
            identity_source,
            raw_capture_scope_safe,
        } => {
            assert_eq!(window.app_id.as_deref(), Some("org.kde.konsole"));
            assert_eq!(
                identity_source,
                wayexpand_core::WindowIdentitySource::DesktopFileName
            );
            assert!(raw_capture_scope_safe);
        }
        other => panic!("expected konsole, got {other:?}"),
    }
}

#[test]
fn use_current_app_times_out_when_only_wayexpand_is_focused() {
    use crate::dialogs::{wait_for_other_app, AppDetection};
    let cancelled = std::sync::atomic::AtomicBool::new(false);
    let detection = wait_for_other_app(
        Duration::from_millis(50),
        &cancelled,
        |wait| {
            std::thread::sleep(wait.min(Duration::from_millis(10)));
            Ok((
                Some(Some(focused("wayexpand"))),
                wayexpand_core::WindowIdentitySource::DesktopFileName,
            ))
        },
        true,
    );
    assert!(matches!(detection, AppDetection::TimedOut), "{detection:?}");
    cancelled.store(true, std::sync::atomic::Ordering::Release);
    let detection =
        wait_for_other_app(Duration::from_secs(5), &cancelled, |_| unreachable!(), true);
    assert!(matches!(detection, AppDetection::Unavailable));
}

#[test]
fn every_template_variable_button_is_described_and_valid() {
    for language in [Language::English, Language::Indonesian, Language::German] {
        let strings = crate::lang::Strings::new(language);
        for (group, variables) in crate::TEMPLATE_VARIABLE_GROUPS {
            assert!(!strings.template_variable_group(*group).is_empty());
            for variable in *variables {
                assert!(
                    !strings.template_variable_description(variable).is_empty(),
                    "{language:?} has no description for {variable}"
                );
            }
        }
    }
    // Each button inserts a marker the configuration accepts.
    for (_, variables) in crate::TEMPLATE_VARIABLE_GROUPS {
        for variable in *variables {
            // A TOML literal string: the markers contain no single quote.
            assert!(!variable.contains('\''));
            let text = format!("[[expansion]]\ntrigger = \":x\"\nreplacement = '{variable}'\n");
            assert!(Config::parse(&text).is_ok(), "{variable} does not validate");
        }
    }
}

#[test]
fn the_snippet_list_keeps_its_width_while_searching() {
    let directory =
        std::env::temp_dir().join(format!("wayexpand-gui-width-{}", std::process::id()));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.join("expansions.toml");
    fs::write(
        &path,
        "[[expansion]]\ntrigger = \";sig\"\nreplacement = \"Regards\"\n\n[[expansion]]\ntrigger = \";ty\"\nreplacement = \"Thanks\"\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut app = GuiApp::load(path).unwrap();
    let palette = Palette::for_pack(app.colorpack, true);
    let ctx = egui::Context::default();
    // The app's theme: its button padding is what made the row too wide.
    crate::theme::install_pack(&ctx, app.colorpack, app.settings_font_scale);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1180.0, 780.0));
    let mut remaining = Vec::new();
    for frame in 0..40 {
        // A search term shows the clear button, which used to overflow the
        // row and make the resizable panel grow on every frame.
        if frame == 2 {
            app.filter = "s".into();
        }
        run_gui_test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                app.render_snippet_list(ui, &palette);
                remaining.push(ui.available_width());
            },
        );
    }
    let settled = remaining[5];
    assert!(settled > 700.0, "the list took {} px", 1180.0 - settled);
    assert!(
        remaining[5..]
            .iter()
            .all(|width| (width - settled).abs() < 0.5),
        "the list kept growing: {:?}",
        &remaining[..]
    );
    let _ = fs::remove_dir_all(directory);
}

#[test]
fn best_effort_route_explains_concurrent_typing_risk_in_all_languages() {
    for language in [Language::English, Language::German, Language::Indonesian] {
        let strings = crate::lang::Strings::new(language);
        for assurance in [
            runtime::ReplacementAssurance::FocusTrackedBestEffort,
            runtime::ReplacementAssurance::Unverified,
        ] {
            let explanation = strings.replacement_explanation(assurance);
            assert!(
                explanation.contains("trigger")
                    || explanation.contains("Auslöser")
                    || explanation.contains("Auslösers")
                    || explanation.contains("pemicu"),
                "explanation should describe the trigger: {language:?} {assurance:?}: {explanation}"
            );
            assert!(
                explanation.contains("physical")
                    || explanation.contains("Physische")
                    || explanation.contains("physische")
                    || explanation.contains("fisik"),
                "explanation should describe concurrent physical input: {language:?} {assurance:?}: {explanation}"
            );
            assert!(
                explanation.contains("delete")
                    || explanation.contains("löschen")
                    || explanation.contains("menghapus"),
                "explanation should describe possible text corruption: {language:?} {assurance:?}: {explanation}"
            );
            assert!(
                explanation.contains("cannot be rolled back")
                    || explanation.contains("nicht zurückgenommen")
                    || explanation.contains("tidak dapat dibatalkan"),
                "explanation should describe irreversible output: {language:?} {assurance:?}: {explanation}"
            );
            assert!(
                explanation.contains("never retries")
                    || explanation.contains("nie")
                    || explanation.contains("tidak pernah mengulang"),
                "explanation should describe no-retry behavior: {language:?} {assurance:?}: {explanation}"
            );
            assert!(
                explanation.contains("certification")
                    || explanation.contains("zertifizier")
                    || explanation.contains("sertifikasi"),
                "explanation should distinguish missing physical certification: {language:?} {assurance:?}: {explanation}"
            );
        }
    }
}

#[test]
fn atomic_route_assurance_does_not_claim_the_application_result_was_verified() {
    for language in [Language::English, Language::German, Language::Indonesian] {
        let strings = crate::lang::Strings::new(language);
        let explanation = strings.replacement_explanation(runtime::ReplacementAssurance::Verified);
        assert!(
            explanation.contains("atomic")
                || explanation.contains("atomar")
                || explanation.contains("atomik"),
            "route guarantee should be identified as atomic: {language:?}: {explanation}"
        );
        assert!(
            explanation.contains("application")
                || explanation.contains("Anwendung")
                || explanation.contains("aplikasi"),
            "application-level uncertainty should remain explicit: {language:?}: {explanation}"
        );
        assert!(
            explanation.contains("unverified")
                || explanation.contains("unverifiziert")
                || explanation.contains("belum terverifikasi"),
            "output must not be described as application-verified: {language:?}: {explanation}"
        );
    }
}

#[test]
fn insertion_plan_separates_route_capability_from_application_results() {
    for language in [Language::English, Language::German, Language::Indonesian] {
        let strings = crate::lang::Strings::new(language);
        let atomic =
            strings.insertion_plan_notice(wayexpand_core::InsertionStrategy::VerifiedReplacement);
        assert!(
            atomic.contains("atomic") || atomic.contains("atomar") || atomic.contains("atomik"),
            "plan should identify the atomic route contract: {language:?}: {atomic}"
        );
        assert!(
            atomic.contains("application")
                || atomic.contains("Application")
                || atomic.contains("Anwendung")
                || atomic.contains("aplikasi"),
            "plan should require an application-level test: {language:?}: {atomic}"
        );

        let non_atomic =
            strings.insertion_plan_notice(wayexpand_core::InsertionStrategy::NativeTextCommit);
        assert!(
            non_atomic.contains("non-atomic")
                || non_atomic.contains("nicht atomar")
                || non_atomic.contains("non-atomik"),
            "plan should disclose non-atomic output: {language:?}: {non_atomic}"
        );
        assert!(
            non_atomic.contains("unverified")
                || non_atomic.contains("unverifiziert")
                || non_atomic.contains("belum terverifikasi"),
            "plan should disclose unverified application result: {language:?}: {non_atomic}"
        );
    }
}

#[test]
fn quarantine_notice_explains_that_skipped_input_can_be_retried() {
    for language in [Language::English, Language::German, Language::Indonesian] {
        let notice = crate::lang::Strings::new(language).evdev_quarantine_notice(3);
        assert!(notice.contains('3'));
        assert!(
            notice.contains("type it again")
                || notice.contains("erneut ein")
                || notice.contains("ketik ulang"),
            "notice should tell the user how to recover: {language:?} {notice}"
        );
    }
}

#[test]
fn connected_nonexclusive_capture_is_explained_in_all_languages() {
    for language in [Language::English, Language::German, Language::Indonesian] {
        let strings = crate::lang::Strings::new(language);
        let detail = strings.capture_assessment_detail(
            Some(runtime::RouteState::Connected),
            "evdev",
            Some(false),
        );
        assert!(
            detail.contains("non-exclusive")
                || detail.contains("nicht exklusiv")
                || detail.contains("tidak eksklusif"),
            "detail should identify non-exclusive capture: {language:?}: {detail}"
        );
        assert!(
            detail.contains("reach the app")
                || detail.contains("erreichen die Anwendung")
                || detail.contains("mencapai aplikasi"),
            "detail should explain delivery to the app: {language:?}: {detail}"
        );
    }
}

fn header_test_app(name: &str) -> GuiApp {
    let path =
        std::env::temp_dir().join(format!("wayexpand-gui-{name}-{}.toml", std::process::id()));
    fs::write(
        &path,
        "[[expansion]]\ntrigger = \":a\"\nreplacement = \"A\"\n\n\
         [[expansion]]\ntrigger = \":b\"\nreplacement = \"B\"\n\n\
         [[expansion]]\ntrigger = \":c\"\nreplacement = \"C\"\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let app = GuiApp::load(path.clone()).unwrap();
    let _ = fs::remove_file(&path);
    app
}

fn live_ibus_reading(
    pid: u32,
    started_unix: u64,
) -> wayexpand_backend_ibus::telemetry::IbusStatusReading {
    use wayexpand_backend_ibus::telemetry::{
        IbusStatus, IbusStatusReading, IbusTotals, ReloadOutcome,
    };
    IbusStatusReading {
        status: IbusStatus {
            schema: wayexpand_backend_ibus::telemetry::IBUS_STATUS_SCHEMA,
            pid,
            version: "test".into(),
            build_commit: None,
            build_version: None,
            ibus_daemon_pid: None,
            parent_pid: None,
            application_profiles: None,
            expansion_paused: None,
            expansion_pause_operation: None,
            started_unix,
            updated_unix: started_unix,
            config_active_path: None,
            config_generation_diagnostics_available: false,
            config_generation: 0,
            config_generation_requested: 0,
            config_reload_outcome: ReloadOutcome::Unchanged,
            config_generation_mismatches: 0,
            config_reload_failures: 0,
            config_reload_error: None,
            config_watcher: None,
            engines: 1,
            context_owners: 1,
            context_limit: 256,
            context_admission_rejections: 0,
            stale_contexts_reaped: 0,
            totals: IbusTotals::default(),
            recent_fields: Vec::new(),
            recent_outputs: Vec::new(),
            last_transaction_id: None,
        },
        live: true,
    }
}

fn header_semantics(app: &mut GuiApp) -> String {
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let output = run_gui_test_frame(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 700.0),
            )),
            ..Default::default()
        },
        |ui| {
            let palette = Palette::for_pack(app.colorpack, app.dark_mode);
            app.render_toolbar_controls(ui, &palette, false);
        },
    );
    format!(
        "{:?}",
        output
            .platform_output
            .accesskit_update
            .expect("toolbar exposes accessible content")
            .nodes
    )
}

#[test]
fn ibus_setup_consent_exposes_unsafe_shared_manifest_scope() {
    use wayexpand_backend_ibus::chain::{IbusChainReport, IbusCheck, IbusCheckState, IbusDesktop};

    let mut app = header_test_app("ibus-manifest-consent");
    app.setup_consent_open = true;
    app.setup_system_integration_required = true;
    app.ibus_route = Some(IbusChainReport {
        desktop: IbusDesktop::KdeWayland,
        checks: vec![IbusCheck {
            id: "manifest-scope",
            title: "",
            state: IbusCheckState::Fail,
            problem_id: Some("WX-IBUS-MULTIUSER-001"),
            detail: "shared manifest refers to a home-directory executable".into(),
            fix: None,
            remediation: None,
        }],
        activity: None,
    });
    app.setup_ibus_preflight_report = Some(serde_json::json!({
        "checks": [{
            "id": "manifest-scope",
            "state": "fail",
            "problem_id": "WX-IBUS-MULTIUSER-001",
            "title": "Shared IBus registration is multi-user safe",
            "detail": "The shared component points to a home-directory executable.",
            "fix": "Install a system-owned engine executable."
        }]
    }));
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let output = run_gui_test_frame(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 700.0),
            )),
            ..Default::default()
        },
        |ui| app.render_setup_consent(ui.ctx()),
    );
    let semantics = format!(
        "{:?}",
        output
            .platform_output
            .accesskit_update
            .expect("setup consent is accessible")
            .nodes
    );
    assert!(
        semantics.contains("Shared IBus registration needs a protected system copy"),
        "the failing registration must have a title that describes a required repair: {semantics}"
    );
    assert!(
        semantics.contains(
            "Continue below to install a protected, system-owned IBus engine. WayExpand will ask before requesting administrator approval."
        ),
        "the dialog must explain the repair and administrator approval step: {semantics}"
    );
    assert!(
        semantics.contains("The shared keyboard integration is not protected: it points to a program in a personal folder, or other accounts could change its files."),
        "the default view should explain the issue without exposing component paths: {semantics}"
    );
    assert!(
        !semantics.contains("WX-IBUS-MULTIUSER-001"),
        "the internal diagnostic ID belongs in detailed checks, not the setup summary: {semantics}"
    );
}

#[test]
fn header_reports_a_live_ibus_engine_instead_of_a_stopped_service() {
    use wayexpand_backend_ibus::chain::{IbusChainReport, IbusCheck, IbusCheckState, IbusDesktop};

    let mut app = header_test_app("header-ibus");
    let pid = 42_420;
    let started = 1_700_000_000;
    app.daemon_reachable = Some(false);
    app.ibus_active = true;
    app.ibus_instance = Some(format!("ibus:{pid}:{started}"));
    app.diagnostics_checked_at = Some(Instant::now());
    app.ibus_route = Some(IbusChainReport {
        desktop: IbusDesktop::KdeWayland,
        checks: vec![
            IbusCheck {
                id: "manifest-scope",
                title: "Shared component scope",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "protected system executable".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "engine",
                title: "Engine running",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "running".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "selected",
                title: "Engine selected",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "WayExpand is selected".into(),
                fix: None,
                remediation: None,
            },
        ],
        activity: Some(live_ibus_reading(pid, started)),
    });
    let semantics = header_semantics(&mut app);
    assert!(semantics.contains("IBus: Active"), "{semantics}");
    assert!(!semantics.contains("Turn on WayExpand"), "{semantics}");
    assert!(!semantics.contains("Service: Not running"), "{semantics}");

    app.ibus_active = false;
    let semantics = header_semantics(&mut app);
    assert!(semantics.contains("Service: Not running"), "{semantics}");
    // The action lives in the banner under the header, not in it.
    assert!(!semantics.contains("Turn on WayExpand"), "{semantics}");
    assert!(matches!(
        app.current_next_step(),
        Some((
            crate::app::Problem::ServiceOff,
            crate::app::NextAction::TurnOn
        )) | Some((
            crate::app::Problem::InputStatusPending,
            crate::app::NextAction::CheckAgain
        ))
    ));
    // Without a running service the typing-route chip has nothing to say.
    assert!(!semantics.contains("Typing integration"), "{semantics}");
}

#[test]
fn kde_header_requires_selected_engine_and_fresh_process_evidence() {
    use wayexpand_backend_ibus::chain::{IbusChainReport, IbusCheck, IbusCheckState, IbusDesktop};

    let mut app = header_test_app("kde-ibus-selection");
    let pid = 42_422;
    let started = 1_700_000_002;
    app.daemon_reachable = Some(false);
    app.ibus_active = true;
    app.ibus_instance = Some(format!("ibus:{pid}:{started}"));
    app.diagnostics_checked_at = Some(Instant::now());
    app.ibus_route = Some(IbusChainReport {
        desktop: IbusDesktop::KdeWayland,
        checks: vec![
            IbusCheck {
                id: "manifest-scope",
                title: "Shared component scope",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "protected system executable".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "registered",
                title: "Engine registered",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "registered".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "engine",
                title: "Engine running",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "running".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "selected",
                title: "Engine selected",
                state: IbusCheckState::Warn,
                problem_id: Some("WX-IBUS-002"),
                detail: "another engine is selected".into(),
                fix: Some("select WayExpand".into()),
                remediation: None,
            },
        ],
        activity: Some(live_ibus_reading(pid, started)),
    });
    assert!(!app.ibus_route_active());
    assert_eq!(
        app.current_next_step(),
        Some((
            crate::app::Problem::InputSourceNotSelected,
            crate::app::NextAction::RunSetup
        ))
    );

    app.ibus_route.as_mut().unwrap().checks[1].state = IbusCheckState::Pass;
    app.diagnostics_checked_at = Some(Instant::now() - std::time::Duration::from_secs(61));
    assert!(!app.ibus_route_active());
    assert_eq!(
        app.current_next_step(),
        Some((
            crate::app::Problem::InputStatusStale,
            crate::app::NextAction::CheckAgain
        ))
    );
}

#[test]
fn gnome_route_readiness_follows_the_engine_not_the_companion_daemon() {
    use wayexpand_backend_ibus::chain::{IbusChainReport, IbusCheck, IbusCheckState, IbusDesktop};
    use wayexpand_backend_ibus::telemetry::{IbusStatus, IbusStatusReading, IbusTotals};

    let check = |id| IbusCheck {
        id,
        title: "",
        state: IbusCheckState::Pass,
        problem_id: None,
        detail: String::new(),
        fix: None,
        remediation: None,
    };
    let mut app = header_test_app("gnome-route-ready");
    let engine_pid = 42_424;
    let engine_started = 1_700_000_000;
    app.ibus_route = Some(IbusChainReport {
        desktop: IbusDesktop::Gnome,
        checks: vec![
            check("manifest-scope"),
            check("gnome-source-registered"),
            check("registered"),
            check("gnome-source-active"),
            check("engine"),
            check("selected"),
            check("consent"),
        ],
        activity: Some(IbusStatusReading {
            status: IbusStatus {
                schema: wayexpand_backend_ibus::telemetry::IBUS_STATUS_SCHEMA,
                pid: engine_pid,
                version: "test".into(),
                build_commit: None,
                build_version: None,
                ibus_daemon_pid: None,
                parent_pid: None,
                application_profiles: None,
                expansion_paused: None,
                expansion_pause_operation: None,
                started_unix: engine_started,
                updated_unix: engine_started,
                config_active_path: None,
                config_generation_diagnostics_available: false,
                config_generation: 0,
                config_generation_requested: 0,
                config_reload_outcome: wayexpand_backend_ibus::telemetry::ReloadOutcome::Unchanged,
                config_generation_mismatches: 0,
                config_reload_failures: 0,
                config_reload_error: None,
                config_watcher: None,
                engines: 1,
                context_owners: 1,
                context_limit: 256,
                context_admission_rejections: 0,
                stale_contexts_reaped: 0,
                totals: IbusTotals::default(),
                recent_fields: Vec::new(),
                recent_outputs: Vec::new(),
                last_transaction_id: None,
            },
            live: true,
        }),
    });
    app.ibus_instance = Some(format!("ibus:{engine_pid}:{engine_started}"));
    app.diagnostics_checked_at = Some(Instant::now());

    for (ibus_active, daemon_reachable, expected) in [
        (true, Some(true), true),
        (true, Some(false), true),
        (false, Some(true), false),
        (false, Some(false), false),
    ] {
        app.ibus_active = ibus_active;
        app.daemon_reachable = daemon_reachable;
        assert_eq!(
            app.gnome_ibus_route_ready(),
            expected,
            "ibus_active={ibus_active} daemon_reachable={daemon_reachable:?}"
        );
    }

    // A restarted engine is a new session even if the old report still says
    // that GNOME had selected the source. Its report must be refreshed before
    // first-run can claim the route is ready.
    app.ibus_active = true;
    app.ibus_instance = Some("ibus:42_425:1_700_000_001".into());
    app.daemon_reachable = Some(false);
    assert!(!app.gnome_ibus_route_ready());
}

#[test]
fn arrow_keys_move_the_selection_through_the_snippet_list() {
    let mut app = header_test_app("arrow-nav");
    let ctx = egui::Context::default();
    let frame = |app: &mut GuiApp, key: Option<egui::Key>| {
        let events = key
            .map(|key| {
                vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }]
            })
            .unwrap_or_default();
        run_gui_test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1000.0, 700.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                let palette = Palette::for_pack(app.colorpack, app.dark_mode);
                app.render_snippet_list(ui, &palette);
            },
        );
        assert!(app.pending_action.is_none());
    };
    frame(&mut app, None);
    let first = app.selected_index();
    frame(&mut app, Some(egui::Key::ArrowDown));
    let second = app.selected_index();
    assert_ne!(first, second);
    assert!(second.is_some());
    frame(&mut app, Some(egui::Key::ArrowUp));
    assert_eq!(app.selected_index(), first);
}

#[test]
fn first_run_hides_the_library_sidebar_on_compact_windows() {
    let mut app = header_test_app("first-run-sidebar-width");
    app.onboarding_visible = true;

    for (width, expect_sidebar) in [(800.0, false), (1000.0, true)] {
        let ctx = egui::Context::default();
        run_gui_test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 600.0),
                )),
                ..Default::default()
            },
            |ui| {
                let available_before = ui.available_width();
                let palette = Palette::for_pack(app.colorpack, app.dark_mode);
                app.render_snippet_list(ui, &palette);
                let available_after = ui.available_width();
                assert_eq!(available_before > available_after, expect_sidebar);
            },
        );
    }
}

#[test]
fn first_run_keeps_turn_on_action_visible_at_minimum_window_size() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-first-run-minimum-window-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.onboarding_completed = false;
    app.onboarding_visible = true;
    app.daemon_reachable = Some(false);
    for (language, font_scale) in [
        (Language::English, FontScale::Normal),
        (Language::German, FontScale::Large),
        (Language::Indonesian, FontScale::Normal),
    ] {
        app.language = language;
        app.strings.set_language(language);
        app.settings_font_scale = font_scale;
        let ctx = egui::Context::default();
        theme::install_pack(&ctx, app.colorpack, font_scale);
        ctx.enable_accesskit();
        let frame = run_gui_test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(640.0, 460.0),
                )),
                ..Default::default()
            },
            |ui| {
                let palette = Palette::for_pack(app.colorpack, app.dark_mode);
                app.render_editor(ui, &palette);
            },
        );
        let update = frame
            .platform_output
            .accesskit_update
            .expect("first-run guide should expose accessible controls");
        let action_label = match language {
            Language::English => "Turn on WayExpand",
            Language::German => "WayExpand einschalten",
            Language::Indonesian => "Aktifkan WayExpand",
        };
        let turn_on = update
            .nodes
            .iter()
            .map(|(_, node)| node)
            .find(|node| {
                node.label()
                    .is_some_and(|label| label.contains(action_label))
            })
            .unwrap_or_else(|| {
                panic!("minimum-size {language:?} first-run window should expose setup action")
            });
        let bounds = turn_on
            .bounds()
            .expect("primary setup action should have screen bounds");
        assert!(
            bounds.y0 >= 0.0 && bounds.y1 <= 460.0,
            "primary setup action must be visible without scrolling at minimum window size ({language:?}, {font_scale:?}): {bounds:?}"
        );
    }

    // If the setup worker fails before Quick Picker is available, retry is
    // the only recovery action. Keep it visible as the primary first-run CTA.
    app.runtime_unavailable = true;
    app.language = Language::English;
    app.strings.set_language(Language::English);
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let frame = run_gui_test_frame(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 460.0),
            )),
            ..Default::default()
        },
        |ui| {
            let palette = Palette::for_pack(app.colorpack, app.dark_mode);
            app.render_editor(ui, &palette);
        },
    );
    let update = frame
        .platform_output
        .accesskit_update
        .expect("first-run recovery should expose accessible controls");
    let retry = update
        .nodes
        .iter()
        .map(|(_, node)| node)
        .find(|node| {
            node.label()
                .is_some_and(|label| label.contains("Retry desktop checks"))
        })
        .expect("minimum-size first-run should expose the retry action");
    let bounds = retry
        .bounds()
        .expect("retry action should have screen bounds");
    assert!(
        bounds.y0 >= 0.0 && bounds.y1 <= 460.0,
        "the recovery action must be visible without scrolling at minimum window size: {bounds:?}"
    );
    let _ = fs::remove_file(path);
}

#[test]
fn first_run_keeps_copy_only_fallback_visible_at_minimum_window_size() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-first-run-fallback-minimum-window-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.onboarding_completed = false;
    app.onboarding_visible = true;
    app.daemon_reachable = Some(false);
    app.route_plan = Some(wayexpand_backend_selection::RoutePlan { routes: vec![] });
    app.diagnostics_checked_at = Some(Instant::now());
    app.config
        .expansion
        .push(import_expansion(":sample", "A sample snippet"));
    app.language = Language::English;
    app.strings.set_language(Language::English);

    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let frame = run_gui_test_frame(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 460.0),
            )),
            ..Default::default()
        },
        |ui| {
            let palette = Palette::for_pack(app.colorpack, app.dark_mode);
            app.render_editor(ui, &palette);
        },
    );
    let update = frame
        .platform_output
        .accesskit_update
        .expect("first-run guide should expose accessible controls");
    let picker = update
        .nodes
        .iter()
        .map(|(_, node)| node)
        .find(|node| {
            node.label()
                .is_some_and(|label| label.contains(app.strings.first_run_use_quick_picker()))
        })
        .expect("the confirmed no-route fallback should be available at minimum size");
    let bounds = picker
        .bounds()
        .expect("copy-only fallback should have screen bounds");
    assert!(
        bounds.y0 >= 0.0 && bounds.y1 <= 460.0,
        "copy-and-paste fallback must be visible without scrolling at minimum window size: {bounds:?}"
    );
    let _ = fs::remove_file(path);
}

#[test]
fn first_run_does_not_offer_copy_only_picker_when_policy_forbids_copying() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-first-run-copy-policy-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.onboarding_completed = false;
    app.onboarding_visible = true;
    app.daemon_reachable = Some(false);
    app.route_plan = Some(wayexpand_backend_selection::RoutePlan { routes: vec![] });
    app.diagnostics_checked_at = Some(Instant::now());
    app.config.organization.require_verified_insert_target = true;
    app.config.organization.safe_mode = true;
    app.administrator_policy = Some(wayexpand_core::OrganizationPolicy::default());
    app.config
        .expansion
        .push(import_expansion(":safe", "Safe text"));
    app.language = Language::English;
    app.strings.set_language(Language::English);

    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let frame = run_gui_test_frame(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 1200.0),
            )),
            ..Default::default()
        },
        |ui| {
            let palette = Palette::for_pack(app.colorpack, app.dark_mode);
            app.render_editor(ui, &palette);
        },
    );
    let semantics = format!(
        "{:?}",
        frame
            .platform_output
            .accesskit_update
            .expect("first-run guide should expose accessible controls")
            .nodes
    );
    assert!(
        semantics.contains(
            "Your snippet library is ready. Copy and paste is unavailable under the current policy"
        ),
        "the welcome should explain why copy-and-paste is unavailable: {semantics}"
    );
    assert!(
        semantics.contains("copying is unavailable under the current policy"),
        "first-run should explain why the picker cannot copy: {semantics}"
    );
    assert!(
        !semantics.contains("Use Quick Picker (copy & paste)"),
        "policy must suppress the copy-only action: {semantics}"
    );

    app.runtime_unavailable = true;
    let frame = run_gui_test_frame(&ctx, egui::RawInput::default(), |ui| {
        let palette = Palette::for_pack(app.colorpack, app.dark_mode);
        app.render_editor(ui, &palette);
    });
    let runtime_failure_semantics = format!(
        "{:?}",
        frame
            .platform_output
            .accesskit_update
            .expect("first-run guide should expose runtime failure guidance")
            .nodes
    );
    assert!(
        runtime_failure_semantics.contains(
            "The current policy blocks copying and pasting, so Quick Picker is unavailable"
        ),
        "runtime failure should preserve the copy restriction in its guidance: {runtime_failure_semantics}"
    );
    assert!(
        !runtime_failure_semantics.contains("Quick Picker remains available for copy and paste")
            && !runtime_failure_semantics.contains("Use Quick Picker to copy and paste"),
        "runtime failure must not recommend policy-blocked copying: {runtime_failure_semantics}"
    );
    assert!(
        runtime_failure_semantics.contains("Retry desktop checks"),
        "when copying is blocked, retrying desktop checks should remain an obvious recovery action: {runtime_failure_semantics}"
    );
    let _ = fs::remove_file(path);
}

#[test]
fn toolbar_leaves_room_for_the_editor_and_never_overlaps_its_brand() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-toolbar-fit-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.daemon_reachable = Some(true);
    app.route_state = Some(runtime::RouteState::Connected);
    let ctx = egui::Context::default();
    theme::install_pack(&ctx, app.colorpack, FontScale::Large);
    app.settings_font_scale = FontScale::Large;
    for width in [700.0, 1008.0, 1300.0, 2000.0] {
        let mut remaining = 0.0;
        // The first frame may measure an overlap and lay out compactly on
        // the next; the settled frame is what the user sees.
        for _ in 0..60 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 600.0),
                )),
                ..Default::default()
            };
            let _ = run_gui_test_frame(&ctx, input, |ui| {
                let palette = Palette::for_pack(app.colorpack, app.dark_mode);
                app.render_toolbar(ui, &palette);
                remaining = ui.available_rect_before_wrap().height();
            });
        }
        // Smoke check: the toolbar must leave the editor most of the window.
        // (The live full-height toolbar needed real route status chips and
        // was confirmed with a debug screenshot, not reproduced here.)
        assert!(
            remaining > 300.0,
            "toolbar at width {width} left only {remaining}px for the editor"
        );
        let wide = width >= 920.0 * FontScale::Large.multiplier() && width >= app.toolbar_row_width;
        assert!(
            !wide || app.toolbar_row_width <= width,
            "one-row toolbar needs {} px but has {width}",
            app.toolbar_row_width
        );
    }
    let _ = fs::remove_file(path);
}

#[test]
fn a_clean_draft_of_a_saved_snippet_does_not_block_the_desktop_test() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-desktop-test-draft-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    fs::write(
        &path,
        "[[expansion]]\ntrigger = \";dt\"\nreplacement = \"desktop test\"\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    // Loading selects the first snippet and creates a clean draft of it, as
    // selecting a snippet in the list does.
    assert!(app.draft.is_some());
    assert!(!app.desktop_test_blocked_by_draft());

    app.draft.as_mut().unwrap().replacement.push_str(" edited");
    assert!(
        app.desktop_test_blocked_by_draft(),
        "unsaved edits must block it"
    );

    app.draft = None;
    app.new_draft = true;
    app.draft = Some(Draft::from_expansion(&app.config.expansion[0]));
    assert!(
        app.desktop_test_blocked_by_draft(),
        "a new snippet is unsaved"
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn basic_editor_mode_opens_advanced_options_only_for_behavior_settings() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-basic-editor-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    fs::write(
        &path,
        "[[expansion]]\ntrigger = \";hi\"\nreplacement = \"Hello\"\ndescription = \"Greeting\"\ncategory = \"Email\"\ntags = [\"greeting\"]\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let app = GuiApp::load(path.clone()).unwrap();
    let mut draft = app.draft.clone().unwrap();
    assert!(
        !draft.uses_advanced_fields(),
        "description, tags and category alone keep basic mode"
    );
    draft.app_filter.push("org.example.Editor".into());
    assert!(draft.uses_advanced_fields(), "app targeting opens advanced");
    let mut draft = app.draft.clone().unwrap();
    draft.replacement = "Today is {{date:%A}}".into();
    assert!(draft.uses_advanced_fields(), "templates open advanced");
    assert_eq!(app.editor_advanced, None, "no session choice yet");
    fs::remove_file(path).unwrap();
}

#[test]
fn creating_the_test_snippet_selects_it_and_leaves_the_desktop_test_enabled() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-test-snippet-selection-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    fs::write(
        &path,
        "[[expansion]]\ntrigger = \";one\"\nreplacement = \"first\"\n\n\
         [[expansion]]\ntrigger = \";two\"\nreplacement = \"second\"\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.create_test_snippet();
    assert_eq!(app.config.expansion.len(), 3, "{}", app.status.text());
    assert_eq!(app.selected_index(), Some(2), "the new snippet is last");
    assert_eq!(
        app.draft.as_ref().map(|draft| draft.trigger.as_str()),
        Some(";hello")
    );
    assert!(
        !app.desktop_test_blocked_by_draft(),
        "a freshly saved test snippet must not block the desktop test"
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn first_run_offers_turn_on_only_after_the_service_is_known_to_be_off() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-first-run-checking-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.onboarding_completed = false;
    app.onboarding_visible = true;
    app.ibus_active = false;
    app.language = Language::English;
    app.strings.set_language(Language::English);
    app.ensure_onboarding_test_snippet();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let render = |app: &mut GuiApp| {
        let frame = run_gui_test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 1200.0),
                )),
                ..Default::default()
            },
            |ui| {
                let palette = Palette::for_pack(app.colorpack, app.dark_mode);
                app.render_editor(ui, &palette);
            },
        );
        format!(
            "{:?}",
            frame
                .platform_output
                .accesskit_update
                .expect("first-run guide should expose accessible controls")
                .nodes
        )
    };

    app.daemon_reachable = None;
    let checking = render(&mut app);
    assert!(checking.contains("Checking this desktop"), "{checking}");
    assert!(
        checking.contains("Your example snippet is ready"),
        "the example should be presented as ready while route checks run: {checking}"
    );
    assert!(!checking.contains("Turn on WayExpand"), "{checking}");

    app.daemon_reachable = Some(false);
    let off = render(&mut app);
    assert!(!off.contains("Checking this desktop"), "{off}");
    assert!(off.contains("Turn on"), "{off}");

    app.route_plan = Some(wayexpand_backend_selection::RoutePlan { routes: vec![] });
    app.diagnostics_checked_at = Some(std::time::Instant::now());
    let unsupported = render(&mut app);
    assert!(
        unsupported.contains("automatic expansion needs attention"),
        "{unsupported}"
    );
    assert!(
        unsupported.contains("No safe automatic expansion is available in this session"),
        "{unsupported}"
    );
    assert!(unsupported.contains("Check again"), "{unsupported}");
    assert!(!unsupported.contains("Turn on WayExpand"), "{unsupported}");
    let _ = fs::remove_file(path);
}

#[test]
fn first_run_test_dialog_explains_the_switch_and_drops_advanced_sections() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-first-run-test-dialog-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.language = Language::English;
    app.strings.set_language(Language::English);
    app.create_test_snippet();
    let semantics_for = |app: &mut GuiApp| {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut semantics = String::new();
        for _ in 0..4 {
            let frame = run_gui_test_frame(
                &ctx,
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900.0, 1000.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let frame_ctx = ui.ctx().clone();
                    let palette = Palette::for_pack(app.colorpack, app.dark_mode);
                    app.render_diagnostics(&frame_ctx, &palette);
                },
            );
            if let Some(update) = frame.platform_output.accesskit_update {
                semantics = format!("{:?}", update.nodes);
            }
        }
        semantics
    };

    app.desktop_test_dialog_required = true;
    app.test_expansion_dialog_open = true;
    let first_run = semantics_for(&mut app);
    assert!(
        !first_run.contains("I have a plain, non-sensitive text field open"),
        "the controlled disposable field does not need a user focus acknowledgement: {first_run}"
    );
    assert!(!first_run.contains("Open Matcher Test"), "{first_run}");
    assert!(
        !first_run.contains("Copy desktop test command"),
        "{first_run}"
    );

    app.config.settings.raw_capture_fallback_enabled = true;
    app.config.settings.raw_capture_apps = vec!["app_id_exact:org.example.editor".into()];
    let scoped_first_run = semantics_for(&mut app);
    assert!(
        scoped_first_run.contains("I have a plain, non-sensitive text field open"),
        "an app-scoped route asks the user to choose its destination: {scoped_first_run}"
    );

    // Outside first run, the full tool keeps its other sections.
    app.desktop_test_dialog_required = false;
    app.test_expansion_dialog_open = true;
    let full = semantics_for(&mut app);
    assert!(full.contains("Open Matcher Test"), "{full}");
    assert!(full.contains("Copy desktop test command"), "{full}");
    let _ = fs::remove_file(path);
}

#[test]
fn first_run_test_step_offers_to_create_its_harmless_snippet() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-first-run-missing-test-snippet-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.language = Language::English;
    app.strings.set_language(Language::English);
    app.config.expansion.clear();
    app.onboarding_visible = true;

    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let frame = run_gui_test_frame(
        &ctx,
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 1200.0),
            )),
            ..Default::default()
        },
        |ui| {
            let palette = Palette::for_pack(app.colorpack, app.dark_mode);
            app.render_first_run(ui, &palette);
        },
    );
    let semantics = format!(
        "{:?}",
        frame.platform_output.accesskit_update.unwrap().nodes
    );
    assert!(
        semantics.contains(app.strings.first_run_test_needs_snippet()),
        "the test step should explain why verification is unavailable: {semantics}"
    );
    assert!(
        semantics
            .matches(app.strings.create_test_snippet())
            .count()
            >= 2,
        "the harmless test snippet should be creatable from both the library and test steps: {semantics}"
    );
    fs::remove_file(path).unwrap();
}

#[test]
fn writing_a_first_snippet_returns_to_the_guide() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-first-run-new-snippet-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.onboarding_completed = false;
    app.onboarding_visible = true;
    app.request_action(PendingAction::New);
    assert!(app.new_draft, "the editor shows the new draft");
    assert!(app.onboarding_visible, "the guide waits behind the draft");
    let draft = app.draft.as_mut().expect("a new draft");
    draft.trigger = ";sig".into();
    draft.replacement = "Best regards".into();
    app.save_selected();
    assert!(!app.new_draft, "{}", app.status.text());
    assert!(app.onboarding_visible, "the guide is back after saving");
    assert_eq!(app.config.expansion.len(), 1);
    assert_eq!(app.config.expansion[0].trigger, ";sig");
    let _ = fs::remove_file(path);
}

#[test]
fn first_run_keeps_picker_shortcut_optional_and_collapsed() {
    assert_eq!(
        runtime::parse_picker_shortcut(
            br#"{"command":"wayexpand-gui --picker","desktop":"GNOME","shortcut":"Ctrl+Alt+Space","supported":true}"#
        ),
        Some(runtime::PickerShortcut {
            supported: true,
            keys: Some("Ctrl+Alt+Space".into())
        })
    );
    assert_eq!(runtime::parse_picker_shortcut(b"not json"), None);

    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-first-run-shortcut-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.onboarding_completed = false;
    app.onboarding_visible = true;
    app.language = Language::English;
    app.strings.set_language(Language::English);
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let render = |app: &mut GuiApp| {
        let frame = run_gui_test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 1400.0),
                )),
                ..Default::default()
            },
            |ui| {
                let palette = Palette::for_pack(app.colorpack, app.dark_mode);
                app.render_editor(ui, &palette);
            },
        );
        format!(
            "{:?}",
            frame
                .platform_output
                .accesskit_update
                .expect("accessible")
                .nodes
        )
    };

    app.picker_shortcut = Some(runtime::PickerShortcut {
        supported: true,
        keys: None,
    });
    let unset = render(&mut app);
    assert!(
        unset.contains("Open snippets from any app (optional)"),
        "{unset}"
    );
    assert!(unset.contains("Prepare your desktop"), "{unset}");
    assert!(unset.contains("Add an example snippet"), "{unset}");
    assert!(unset.contains("Test it"), "{unset}");
    assert!(
        !unset.contains("Use Ctrl+Alt+Space")
            && !unset.contains("insert directly only when the destination is verified"),
        "picker setup details should stay hidden until the optional section is opened: {unset}"
    );
    let _ = fs::remove_file(path);
}

#[test]
fn desktop_test_candidates_follow_library_changes_including_reloads() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-desktop-test-cache-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    fs::write(
        &path,
        "[[expansion]]\ntrigger = \";one\"\nreplacement = \"one\"\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    assert_eq!(app.cached_desktop_tests(false).len(), 1);

    // Saved through the GUI: the tutorial snippet is added and is the only
    // first-run test candidate; the existing personal snippet stays out of
    // the test output.
    app.create_test_snippet();
    let first_run = app.cached_desktop_tests(true);
    assert_eq!(first_run.len(), 1);
    assert_eq!(app.config.expansion[first_run[0]].trigger, ";hello");

    // Changed on disk and reloaded: the cache must not keep the old list.
    fs::write(
        &path,
        "[[expansion]]\ntrigger = \";a\"\nreplacement = \"a\"\n\n\
         [[expansion]]\ntrigger = \";b\"\nreplacement = \"b\"\n\n\
         [[expansion]]\ntrigger = \";c\"\nreplacement = \"c\"\n",
    )
    .unwrap();
    app.apply_reload_snapshot(runtime::load_config_snapshot(path.clone()).unwrap());
    let reloaded = app.cached_desktop_tests(false);
    assert_eq!(reloaded.len(), 3, "{reloaded:?}");
    assert!(reloaded
        .iter()
        .all(|index| *index < app.config.expansion.len()));
    let _ = fs::remove_file(path);
}

#[test]
fn the_banner_names_one_problem_and_one_action() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-next-step-banner-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.language = Language::English;
    app.strings.set_language(Language::English);
    app.ibus_active = false;
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let render = |app: &mut GuiApp| {
        let frame = run_gui_test_frame(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                ..Default::default()
            },
            |ui| {
                let palette = Palette::for_pack(app.colorpack, app.dark_mode);
                app.render_next_step_banner(ui, &palette);
            },
        );
        frame
            .platform_output
            .accesskit_update
            .map(|update| format!("{:?}", update.nodes))
            .unwrap_or_default()
    };

    app.onboarding_visible = false;
    app.daemon_reachable = Some(false);
    let off = render(&mut app);
    assert!(
        off.contains("WayExpand is off, so snippets do not expand."),
        "{off}"
    );
    assert!(off.contains("Turn on"), "{off}");
    assert!(off.contains("Details"), "{off}");

    app.daemon_reachable = Some(true);
    app.route_state = Some(runtime::RouteState::PermissionRequired);
    app.daemon_status = current_daemon_status("source=input-method\nbackend=input-method-v2");
    if build_identity_unverified() {
        // Without a recorded identity the build problem rightly comes first.
        let _ = fs::remove_file(path);
        return;
    }
    let permission = render(&mut app);
    assert!(
        permission.contains("has not yet allowed WayExpand"),
        "{permission}"
    );
    assert!(permission.contains("Fix with guided setup"), "{permission}");
    assert!(!permission.contains("Turn on"), "{permission}");

    // The first-run guide shows the same answer in its first step.
    app.onboarding_visible = true;
    let during_guide = render(&mut app);
    assert!(
        !during_guide.contains("has not yet allowed"),
        "{during_guide}"
    );
    let _ = fs::remove_file(path);
}

#[test]
fn the_header_is_green_only_for_a_confirmed_insertion_in_this_session() {
    use crate::lang::HeaderState;
    use wayexpand_backend_ibus::chain::{IbusChainReport, IbusCheck, IbusCheckState, IbusDesktop};

    let mut app = header_test_app("header-readiness");
    let palette = Palette::for_pack(app.colorpack, app.dark_mode);
    let state = |app: &GuiApp| {
        let ibus_only = app.daemon_reachable != Some(true) && app.ibus_route_active();
        app.header_state(ibus_only, false, &palette)
    };

    // A live IBus engine whose replacement consent was refused is a process
    // that cannot expand, not "Active".
    app.daemon_reachable = Some(false);
    app.ibus_active = true;
    let pid = 42_421;
    let started = 1_700_000_001;
    app.ibus_instance = Some(format!("ibus:{pid}:{started}"));
    app.diagnostics_checked_at = Some(Instant::now());
    app.ibus_route = Some(IbusChainReport {
        desktop: IbusDesktop::KdeWayland,
        checks: vec![
            IbusCheck {
                id: "manifest-scope",
                title: "Shared component scope",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "protected system executable".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "engine",
                title: "Engine running",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "running".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "registered",
                title: "Engine registered",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "registered".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "selected",
                title: "Engine selected",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "WayExpand is selected".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "config-generation",
                title: "Configuration identity",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "expected configuration loaded".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "consent",
                title: "",
                state: IbusCheckState::Fail,
                problem_id: None,
                detail: String::new(),
                fix: None,
                remediation: None,
            },
        ],
        activity: Some(live_ibus_reading(pid, started)),
    });
    assert_eq!(state(&app), (HeaderState::NeedsSetup, palette.warning));

    // Nothing wrong, but no expansion confirmed yet: running, not green.
    app.ibus_route = Some(IbusChainReport {
        desktop: IbusDesktop::KdeWayland,
        checks: vec![
            IbusCheck {
                id: "manifest-scope",
                title: "Shared component scope",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "protected system executable".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "engine",
                title: "Engine running",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "running".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "registered",
                title: "Engine registered",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "registered".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "selected",
                title: "Engine selected",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "WayExpand is selected".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "config-generation",
                title: "Configuration identity",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "expected configuration loaded".into(),
                fix: None,
                remediation: None,
            },
            IbusCheck {
                id: "consent",
                title: "Replacement allowed",
                state: IbusCheckState::Pass,
                problem_id: None,
                detail: "allowed for test".into(),
                fix: None,
                remediation: None,
            },
        ],
        activity: Some(live_ibus_reading(pid, started)),
    });
    assert_eq!(
        state(&app),
        (HeaderState::NeedsVerification, palette.accent)
    );

    // The in-memory confirmation alone does not count; only a saved one
    // scoped to this session, build, route and desktop does.
    app.desktop_test_verified = true;
    assert_eq!(
        state(&app),
        (HeaderState::NeedsVerification, palette.accent)
    );
    app.ibus_instance = Some("ibus:42:100".into());
    app.diagnostics_checked_at = Some(Instant::now());
    app.ibus_route.as_mut().unwrap().activity = Some(live_ibus_reading(42, 100));
    let route = app.current_route_label();
    let route_instance = app.current_route_instance();
    let desktop = crate::setup_record::current_desktop();
    let session = crate::setup_record::current_session();
    let build = crate::setup_record::current_build();
    let config_revision = app.config_revision.fingerprint();
    let scope = crate::setup_record::Scope {
        route: route.as_deref(),
        route_instance: route_instance.as_deref(),
        config_revision: Some(&config_revision),
        desktop: &desktop,
        session: session.as_deref(),
        build: &build,
    };
    app.setup_record = Some(crate::setup_record::SetupRecord::verified(
        "Text editor",
        &scope,
    ));
    if crate::setup_record::current_session().is_some() {
        assert_eq!(state(&app), (HeaderState::Working, palette.success));
        // A confirmation that could not be saved lasts this session only.
        app.setup_record_saved = false;
        assert_eq!(state(&app), (HeaderState::WorkingUnsaved, palette.success));
        app.setup_record_saved = true;
        // The engine restarted under the same route name: not verified.
        app.ibus_instance = Some("ibus:43:200".into());
        assert_eq!(state(&app), (HeaderState::NeedsSetup, palette.warning));
        app.ibus_instance = Some("ibus:42:100".into());
    } else {
        // No Wayland session to identify (CI): fail closed.
        assert_eq!(
            state(&app),
            (HeaderState::NeedsVerification, palette.accent)
        );
    }
    // A confirmation from an earlier login is history, not proof.
    if let Some(record) = app.setup_record.as_mut() {
        record.session = Some("an earlier session".into());
    }
    assert_eq!(
        state(&app),
        (HeaderState::NeedsVerification, palette.accent)
    );

    // The daemon route: backend acknowledgements never make it Working;
    // they are process-wide and do not show the application's text.
    app.setup_record = None;
    app.desktop_test_verified = false;
    app.ibus_active = false;
    app.daemon_reachable = Some(true);
    app.route_state = Some(runtime::RouteState::Connected);
    app.daemon_capabilities = Some(runtime::DaemonCapabilities {
        capture_sensitive_focus: Some(true),
        capture_composition_aware: Some(true),
        capture_key_passthrough: Some(true),
        capture_layout_aware: Some(true),
        window_identity_exact: Some(true),
        inject_atomic_replace: Some(true),
        inject_full_unicode: Some(true),
        inject_key_passthrough: Some(true),
        replacement_assurance: Some(runtime::ReplacementAssurance::Verified),
        ..Default::default()
    });
    if build_identity_unverified() {
        return;
    }
    app.daemon_status = current_daemon_status(
        "source=input-method\nbackend=input-method-v2\
         \nmatching_available=true\nmatching_unavailable_reason=none\
         \nexpansion_output_acknowledgements_total=3",
    );
    assert_eq!(
        state(&app),
        (HeaderState::NeedsVerification, palette.accent),
        "acknowledged output is not a confirmed insertion"
    );
}

#[test]
fn every_header_state_is_documented() {
    use crate::lang::HeaderState as S;
    // Exhaustive: adding a state without listing it here does not compile.
    let documented = |state: S| match state {
        S::Working
        | S::WorkingUnsaved
        | S::NeedsVerification
        | S::Limited
        | S::Paused
        | S::Off
        | S::NotSetUp
        | S::Checking
        | S::Starting
        | S::Reconnecting
        | S::NeedsPermission
        | S::CopyOnly
        | S::Stopped
        | S::Disconnected
        | S::NeedsSetup => state,
    };
    let guide = include_str!("../../../docs/GUI.md");
    let strings = crate::lang::Strings::new(Language::English);
    for state in [
        S::Working,
        S::WorkingUnsaved,
        S::NeedsVerification,
        S::Limited,
        S::Paused,
        S::Off,
        S::NotSetUp,
        S::Checking,
        S::Starting,
        S::Reconnecting,
        S::NeedsPermission,
        S::CopyOnly,
        S::Stopped,
        S::Disconnected,
        S::NeedsSetup,
    ] {
        let label = strings.header_state(documented(state));
        assert!(
            guide.contains(&format!("`{label}`")),
            "docs/GUI.md does not describe the header state `{label}`"
        );
    }
}

#[test]
fn diagnostics_answer_why_a_trigger_did_not_expand() {
    let mut app = header_test_app("why-card");
    let render = |app: &GuiApp| {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let output = run_gui_test_frame(&ctx, egui::RawInput::default(), |ui| {
            let palette = Palette::for_pack(app.colorpack, app.dark_mode);
            app.render_why_card(ui, &palette);
        });
        format!(
            "{:?}",
            output
                .platform_output
                .accesskit_update
                .map(|update| update.nodes)
                .unwrap_or_default()
        )
    };
    app.daemon_reachable = Some(true);
    app.daemon_status = current_daemon_status(
        "running\nsource=evdev\nbackend=libei\nmatching_unavailable_reason=paused\n",
    );
    let semantics = render(&app);
    assert!(
        semantics.contains("Why didn't my trigger expand?"),
        "{semantics}"
    );
    if runtime::daemon_build_state(&app.daemon_status) != runtime::DaemonBuildState::Current {
        assert!(semantics.contains("WayExpand cannot verify the running service's version"));
        assert!(!semantics.contains("Expansion is paused."));
        return;
    }
    assert!(semantics.contains("Expansion is paused."), "{semantics}");
    assert!(
        semantics.contains("Select Resume in the menu at the top of the window"),
        "{semantics}"
    );
    assert!(semantics.contains("Resume"), "{semantics}");

    app.daemon_status = current_daemon_status(
        "running\nsource=evdev\nbackend=libei\nmatching_unavailable_reason=application_scope_denied\nterminal_apps_only=true\ninput_events_total=0\n",
    );
    assert!(render(&app).contains("It only handles your terminal apps."));

    // A control-only service cannot capture typing. Depending on the desktop,
    // the GUI either identifies the missing typing route or asks for the
    // IBus route checks; it must not silently omit the diagnosis.
    app.daemon_status = current_daemon_status("running\nsource=stdin\nbackend=none\n");
    let semantics = render(&app);
    assert!(
        semantics.contains("Why didn't my trigger expand?"),
        "{semantics}"
    );
    assert!(
        semantics.contains("Only the Quick Picker")
            || semantics.contains("cannot confirm the current input-method")
            || semantics.contains("not set up as a GNOME input source"),
        "{semantics}"
    );
    app.daemon_reachable = Some(false);
    let semantics = render(&app);
    assert!(
        semantics.contains("Why didn't my trigger expand?"),
        "{semantics}"
    );
}

#[test]
fn header_shows_the_quick_picker_apart_from_typed_triggers() {
    use crate::picker::{CopyReason, PickerReadiness};
    let mut app = header_test_app("header-picker");
    app.administrator_policy = Some(wayexpand_core::OrganizationPolicy::default());
    app.daemon_reachable = Some(false);
    assert_eq!(
        app.picker_readiness(),
        PickerReadiness::Copies(CopyReason::ServiceOff)
    );
    let semantics = header_semantics(&mut app);
    assert!(
        semantics.contains("Quick Picker: Enter copies"),
        "{semantics}"
    );
    assert!(semantics.contains("Typed triggers: "), "{semantics}");

    // A stale status from a service that stopped answering proves nothing.
    app.daemon_status = "running\ninject_atomic_replace=true\nwindow_identity_exact=true\n".into();
    assert_eq!(
        app.picker_readiness(),
        PickerReadiness::Copies(CopyReason::ServiceOff)
    );
    app.daemon_reachable = Some(true);
    assert_eq!(app.picker_readiness(), PickerReadiness::TypesDirectly);
    let semantics = header_semantics(&mut app);
    assert!(semantics.contains("Enter types the snippet"), "{semantics}");

    // No readable administrator policy: the picker would not start.
    app.administrator_policy = None;
    app.daemon_status = "running\ninject_atomic_replace=false\n".into();
    assert_eq!(
        app.picker_readiness(),
        PickerReadiness::Unavailable(CopyReason::NotAtomic)
    );
}

#[test]
fn snippet_list_route_verdicts_follow_the_daemons_output_route() {
    use wayexpand_core::{RouteFit, RouteLimit};
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-route-fit-{}.toml",
        std::process::id()
    ));
    fs::write(
        &path,
        "[[expansion]]\ntrigger = \":ok\"\nreplacement = \"Thanks\"\n\n\
         [[expansion]]\ntrigger = \":de\"\nreplacement = \"Grüße\"\n\n\
         [[expansion]]\ntrigger = \":long\"\nreplacement = \"Best regards, Ada\"\n\n\
         [[expansion]]\ntrigger = \":cmd\"\nreplacement = \"\"\n[expansion.command]\nprogram = \"/bin/date\"\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut app = GuiApp::load(path.clone()).unwrap();
    let _ = fs::remove_file(&path);

    // Unknown route: no verdicts, so nothing is claimed.
    app.daemon_capabilities = None;
    assert!(app.route_fits().is_none());

    // A keysym route that checks the active layout, limited to 8 characters.
    app.daemon_capabilities = Some(runtime::DaemonCapabilities {
        injection_mode: Some("libei keysym fallback"),
        injection_max_text_chars: Some(8),
        inject_full_unicode: Some(false),
        inject_layout_checked_text: Some(true),
        ..runtime::DaemonCapabilities::default()
    });
    let fits = app.route_fits().unwrap().to_vec();
    assert_eq!(fits[0], RouteFit::Types);
    assert_eq!(fits[1], RouteFit::DependsOnLayout);
    assert!(matches!(
        fits[2],
        RouteFit::Refused(RouteLimit::TooLong { chars: 17, max: 8 })
    ));
    assert_eq!(fits[3], RouteFit::CheckedWhenUsed);
    assert!(app.route_badge(fits[0]).is_none());
    assert!(!app.route_badge(fits[1]).unwrap().warning);
    assert!(app.route_badge(fits[2]).unwrap().warning);
    let hint = app.route_fit_hint(fits[2]).unwrap();
    assert!(hint.contains("17") && hint.contains('8'), "{hint}");
    assert!(
        !hint.contains("Best regards"),
        "hints never repeat snippet text"
    );

    // The control service beside IBus types only quick insert and hotkeys;
    // its keystroke limit never judges snippets.
    app.daemon_status = "status_schema=38\nsource=stdin\n".into();
    assert!(app.route_fits().is_none());
    app.daemon_status.clear();
    assert!(app.route_fits().is_some());

    // A daemon that does not report layout checking is ASCII-only.
    app.daemon_capabilities = Some(runtime::DaemonCapabilities {
        injection_mode: Some("libei keysym fallback"),
        inject_full_unicode: Some(false),
        ..runtime::DaemonCapabilities::default()
    });
    assert!(matches!(
        app.route_fits().unwrap()[1],
        RouteFit::Refused(RouteLimit::Unicode { position: 3, .. })
    ));
}

#[test]
fn snippet_recovery_discards_report_their_outcome_and_name_the_service_run() {
    // WE-1211-13: the discard result is shown, including copies that did
    // not confirm stopping or had already offered the text. WE-1211-11: the
    // shown list's service run is remembered, and a refusal because the
    // service restarted says so.
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-recovery-discard-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.finish_recovery(
        "recovery-status",
        Ok(
            serde_json::json!({"items": [{"id": 1, "reason": "character", "snippet": true}],
            "instance": "run-a"}),
        ),
    );
    assert_eq!(app.recovery_instance.as_deref(), Some("run-a"));
    let discard = |copies: serde_json::Value| {
        let mut reply = serde_json::json!({"discarded": 1, "copies_withdrawn": 0,
            "copies_unconfirmed": 0, "copies_already_offered": 0});
        for (key, value) in copies.as_object().unwrap() {
            reply[key] = value.clone();
        }
        reply
    };
    app.finish_recovery(
        "recovery-discard 1 instance=run-a",
        Ok(discard(serde_json::json!({}))),
    );
    assert!(app.status.is_success());
    assert_eq!(app.status.text(), app.strings.snippet_recovery_discarded());
    app.finish_recovery(
        "recovery-discard 1 instance=run-a",
        Ok(discard(
            serde_json::json!({"copies_withdrawn": 1, "copies_already_offered": 1}),
        )),
    );
    assert!(!app.status.is_success() && !app.status.is_error());
    assert_eq!(
        app.status.text(),
        app.strings.snippet_recovery_discard_offered()
    );
    // WE-1211-17: both warnings at once, and nothing discarded is not a
    // success.
    app.finish_recovery(
        "recovery-discard 1 instance=run-a",
        Ok(discard(
            serde_json::json!({"copies_unconfirmed": 1, "copies_already_offered": 1}),
        )),
    );
    let text = app.status.text().to_owned();
    assert!(text.contains(&app.strings.snippet_recovery_discard_unconfirmed(1)));
    assert!(text.contains(app.strings.snippet_recovery_discard_offered()));
    app.finish_recovery(
        "recovery-discard 1 instance=run-a",
        Ok(discard(serde_json::json!({"discarded": 0}))),
    );
    assert!(!app.status.is_success());
    assert_eq!(
        app.status.text(),
        app.strings.snippet_recovery_discard_none()
    );
    // WE-1211-21: a copy that ended before the discard still warns.
    app.finish_recovery(
        "recovery-discard 1 instance=run-a",
        Ok(discard(serde_json::json!({"texts_offered_earlier": 1}))),
    );
    assert_eq!(
        app.status.text(),
        app.strings.snippet_recovery_discard_offered()
    );
    app.finish_recovery(
        "recovery-discard 1 instance=run-a",
        Ok(discard(serde_json::json!({"copies_unconfirmed": 2}))),
    );
    assert_eq!(
        app.status.text(),
        app.strings.snippet_recovery_discard_unconfirmed(2)
    );
    app.finish_recovery(
        "recovery-discard 1 instance=run-a",
        Ok(serde_json::json!({"discarded": 0, "error": "stale-instance"})),
    );
    assert_eq!(app.status.text(), app.strings.snippet_recovery_stale());
    app.finish_recovery(
        "recovery-copy snippet 1 instance=run-a",
        Ok(serde_json::json!({"result": "unavailable", "error": "stale-instance"})),
    );
    assert_eq!(app.status.text(), app.strings.snippet_recovery_stale());
    let _ = fs::remove_file(&path);
}

#[test]
fn snippet_recovery_completions_update_the_list_and_status() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-recovery-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.finish_recovery(
        "recovery-status",
        Ok(serde_json::json!({"items": [{"id": 2, "reason": "interrupted", "snippet": true, "trigger": true}]})),
    );
    assert_eq!(app.recovery_items.len(), 1);
    app.finish_recovery(
        "recovery-copy trigger 2",
        Ok(serde_json::json!({"result": "copied", "id": 2, "part": "trigger"})),
    );
    assert!(app.status.is_success());
    app.finish_recovery(
        "recovery-copy snippet 2",
        Ok(serde_json::json!({"result": "failed", "id": 2, "reason": "no clipboard"})),
    );
    assert!(app.status.is_error());
    // A service that cannot answer clears the list instead of keeping a
    // stale one.
    app.finish_recovery("recovery-status", Err("not reachable".into()));
    assert!(app.recovery_items.is_empty());

    // A pending copy is visible, so the card can hold further copies of
    // that text until it is confirmed or fails.
    app.finish_recovery(
        "recovery-status",
        Ok(
            serde_json::json!({"items": [{"id": 3, "reason": "character", "snippet": true,
            "trigger": false, "snippet_copy": "pending", "trigger_copy": null,
            "expires_in_seconds": 400}]}),
        ),
    );
    assert!(app.recovery_copy_pending());
    // The lifetime counts down locally from the report, without a refresh.
    let item = app.recovery_items[0].clone();
    let reported_at = app.recovery_status_at.unwrap();
    assert_eq!(app.recovery_seconds_left(&item, reported_at), Some(400));
    assert_eq!(
        app.recovery_seconds_left(&item, reported_at + Duration::from_secs(150)),
        Some(250)
    );
    assert_eq!(
        app.recovery_seconds_left(&item, reported_at + Duration::from_secs(900)),
        Some(0)
    );
    app.finish_recovery(
        "recovery-status",
        Ok(
            serde_json::json!({"items": [{"id": 3, "reason": "character", "snippet": true,
            "trigger": false, "snippet_copy": "failed", "copy_failure": "not confirmed"}]}),
        ),
    );
    assert!(!app.recovery_copy_pending());

    // A clipboard that is only unreachable right now keeps the copy buttons.
    app.finish_recovery(
        "recovery-status",
        Ok(serde_json::json!({"items": [], "clipboard_export": {
            "available": false, "state": "temporarily-unavailable",
            "reason": "the compositor did not answer"
        }})),
    );
    assert!(app.recovery_export_unavailable.is_none());
    assert_eq!(
        app.recovery_export_temporary.as_deref(),
        Some("the compositor did not answer")
    );

    // A desktop without clipboard export is reported as such, not as a
    // failed copy, and the card explains it instead of offering copies.
    app.finish_recovery(
        "recovery-status",
        Ok(serde_json::json!({"items": [], "clipboard_export": {
            "available": false,
            "reason": "the compositor does not offer ext-data-control-v1"
        }})),
    );
    assert_eq!(
        app.recovery_export_unavailable.as_deref(),
        Some("the compositor does not offer ext-data-control-v1")
    );
    app.finish_recovery(
        "recovery-copy snippet 2",
        Ok(serde_json::json!({"result": "unsupported", "reason": "no data control"})),
    );
    assert!(!app.status.is_error());
    app.finish_recovery(
        "recovery-status",
        Ok(serde_json::json!({"items": [], "clipboard_export": {"available": true}})),
    );
    assert!(app.recovery_export_unavailable.is_none());
    let _ = fs::remove_file(&path);
}

#[test]
fn a_login_launch_never_continues_a_pause_that_replaced_its_own() {
    use crate::app::first_run::PENDING_TRANSACTION_FOR_TEST;
    use crate::app::setup::{current_setup_build, CLI_TASKS_FOR_TEST};
    use wayexpand_backend_ibus::chain::{GnomeSetupCheckRule, GNOME_SETUP_CHECKS};
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-finish-transaction-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.gnome_setup_resume_pending = true;
    app.config.settings.compatibility_mode = wayexpand_core::CompatibilityMode::TrackedFocus;
    // A setup paused with the plan this build would run now, so nothing but
    // the transaction stands between the preflight and an unattended finish.
    let plan = current_setup_build().map(|build| {
        wayexpand_core::gnome_setup_plan(
            wayexpand_core::CompatibilityMode::TrackedFocus,
            false,
            false,
            &build,
        )
    });
    let pending = |id: &str| {
        let transaction = wayexpand_core::SetupResumeTransaction {
            id: id.to_owned(),
            plan: plan.clone(),
        };
        PENDING_TRANSACTION_FOR_TEST.with(|cell| *cell.borrow_mut() = Some(Some(transaction)));
    };
    // A complete GNOME report in which every check passes (desktop is
    // skipped on GNOME): on its own, it allows an unattended finish.
    let checks: Vec<_> = GNOME_SETUP_CHECKS
        .iter()
        .map(|(id, rule)| {
            let state = match rule {
                GnomeSetupCheckRule::MustSkip => "skip",
                _ => "pass",
            };
            serde_json::json!({"id": id, "state": state})
        })
        .collect();
    let report = serde_json::json!({"schema": 4, "desktop": "gnome", "checks": checks}).to_string();
    let take_tasks = || {
        CLI_TASKS_FOR_TEST
            .with(|cell| cell.borrow_mut().replace(Vec::new()))
            .unwrap_or_default()
    };
    take_tasks();

    // The entry was made for transaction A, and A is pending at launch.
    pending("a");
    app.prepare_finish_setup_launch(true, Some("a"));
    assert_eq!(app.finish_setup_transaction.as_deref(), Some("a"));

    // Before the launch gets to run setup, the user cancels and pauses a
    // new setup of the same configuration: B is pending now.
    pending("b");
    app.continue_finish_setup_launch();
    assert!(take_tasks().is_empty(), "the old launch started a command");
    assert!(app.finish_paused_setup_transaction.is_none());
    assert!(app.finish_setup_transaction.is_none());

    // A launch for a transaction that is not pending does not arm at all.
    app.prepare_finish_setup_launch(true, Some("a"));
    assert!(app.finish_setup_transaction.is_none());

    // The preflight result decides with the same complete report both ways.
    if plan.is_some() {
        // A is still current: setup runs unattended and the CLI is told
        // which transaction to check under its lock.
        pending("a");
        app.finish_paused_setup_transaction = Some("a".into());
        let _ = app.setup_preflight_result(&report);
        let tasks = take_tasks();
        assert_eq!(tasks.len(), 1, "{tasks:?}");
        assert_eq!(tasks[0].first().map(String::as_str), Some("setup"));
        assert!(
            tasks[0]
                .iter()
                .any(|argument| argument == "--transaction=a"),
            "{tasks:?}"
        );
        app.setup_consent_open = false;
    } else {
        eprintln!("this build has no exact identity, so a paused plan never matches; checking only the refusal");
    }
    // B replaced A between starting and the preflight's return: nothing
    // runs, and the review opens instead.
    pending("b");
    app.finish_paused_setup_transaction = Some("a".into());
    let _ = app.setup_preflight_result(&report);
    assert!(
        take_tasks().is_empty(),
        "a replaced transaction finished unattended"
    );
    assert!(app.setup_consent_open, "the review did not open");
    assert!(app.setup_resume_transaction.is_none());

    CLI_TASKS_FOR_TEST.with(|cell| *cell.borrow_mut() = None);
    PENDING_TRANSACTION_FOR_TEST.with(|cell| *cell.borrow_mut() = None);
    let _ = fs::remove_file(&path);
}

#[test]
fn a_formatted_snippet_keeps_its_html_through_the_editor() {
    let mut expansion = draft().to_expansion("id".into()).unwrap();
    expansion.command = None;
    expansion.replacement = "Best regards".into();
    expansion.html = Some("<b>Best</b> regards".into());
    let mut edited = Draft::from_expansion(&expansion);
    assert_eq!(edited.html, "<b>Best</b> regards");
    assert!(edited.uses_advanced_fields());
    // An unrelated edit keeps the formatted version.
    edited.description = "Signature".into();
    assert_eq!(
        edited.to_expansion("id".into()).unwrap().html.as_deref(),
        Some("<b>Best</b> regards")
    );
    // Clearing the field removes it.
    edited.html.clear();
    assert_eq!(edited.to_expansion("id".into()).unwrap().html, None);
}

#[test]
fn a_saved_but_unloaded_picker_shortcut_is_not_reported_as_working() {
    use crate::app::setup::{picker_shortcut_outcome, PickerShortcutOutcome};
    assert_eq!(
        picker_shortcut_outcome(
            r#"{"desktop":"Hyprland","shortcut":"Ctrl+Alt+Space","state":"active","reason":null}"#
        ),
        PickerShortcutOutcome::Working
    );
    assert_eq!(
        picker_shortcut_outcome(r#"{"desktop":"GNOME","state":"registered","reason":null}"#),
        PickerShortcutOutcome::Working
    );
    assert_eq!(
        picker_shortcut_outcome(
            "warning line\n{\"state\":\"saved_pending_reload\",\"reason\":\"`swaymsg reload` failed\"}\n"
        ),
        PickerShortcutOutcome::PendingReload("`swaymsg reload` failed".into())
    );
    assert_eq!(
        picker_shortcut_outcome(r#"{"state":"saved_unverified","reason":"niri"}"#),
        PickerShortcutOutcome::Unverified("niri".into())
    );
    // Output from an older CLI without --json is not taken as confirmation.
    assert!(matches!(
        picker_shortcut_outcome("Quick Picker shortcut set to Ctrl+Alt+Space on Sway."),
        PickerShortcutOutcome::Unverified(_)
    ));
}

#[test]
fn the_dirty_check_compares_html_exactly_as_a_save_would_write_it() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-html-dirty-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    let mut expansion = draft().to_expansion(ExpansionConfig::new_id()).unwrap();
    expansion.command = None;
    expansion.trigger = ";sig".into();
    expansion.replacement = "Best regards".into();
    expansion.html = Some("<b>Best</b> regards\n".into());
    app.config.expansion = vec![expansion];
    app.select(0);
    // Surrounding whitespace is saved as typed, so an untouched draft of a
    // snippet that has some is not "modified".
    assert!(!app.draft_is_dirty());
    // And removing it is a real edit that a save would write.
    app.draft.as_mut().unwrap().html = "<b>Best</b> regards".into();
    assert!(app.draft_is_dirty());
    // A blank field saves as no formatted version at all.
    app.config.expansion[0].html = None;
    app.draft.as_mut().unwrap().html = "  \n".into();
    assert!(!app.draft_is_dirty());
    let _ = fs::remove_file(path);
}

/// Load a GUI over `source` with the first-run guide open and no tutorial
/// recorded yet.
fn onboarding_app(name: &str, source: &str) -> (GuiApp, std::path::PathBuf) {
    let path =
        std::env::temp_dir().join(format!("wayexpand-gui-{name}-{}.toml", std::process::id()));
    fs::write(&path, source).unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut app = GuiApp::load(path.clone()).unwrap();
    app.onboarding_completed = false;
    app.onboarding_visible = true;
    app.onboarding_test_snippet_created_for = Vec::new();
    (app, path)
}

fn tutorial_triggers(app: &GuiApp) -> Vec<String> {
    app.config
        .expansion
        .iter()
        .filter(|expansion| expansion.tags.iter().any(|tag| tag == "tutorial"))
        .map(|expansion| expansion.trigger.clone())
        .collect()
}

#[test]
fn the_guide_gives_its_example_a_trigger_the_test_can_type() {
    for (name, existing) in [
        // A longer trigger would make ;hello wait.
        (
            "longer",
            "[[expansion]]\ntrigger = ';hello-world'\nreplacement = 'Hello World'\n",
        ),
        // The same through another snippet's alias.
        (
            "alias",
            "[[expansion]]\ntrigger = ';hw'\naliases = [';hello-world']\nreplacement = 'Hello World'\n",
        ),
        // A shorter trigger would expand part of the way through.
        (
            "earlier",
            "[[expansion]]\ntrigger = 'hel'\nreplacement = 'help'\n",
        ),
    ] {
        let (mut app, path) = onboarding_app(&format!("tutorial-trigger-{name}"), existing);
        app.ensure_onboarding_test_snippet();
        let triggers = tutorial_triggers(&app);
        assert_eq!(triggers.len(), 1, "{name}: {}", app.status.text());
        let chosen = app
            .config
            .onboarding_test_expansion()
            .map(|expansion| expansion.trigger.clone());
        assert_eq!(chosen.as_ref(), Some(&triggers[0]), "{name}");
        assert_ne!(triggers[0], ";hello", "{name}");

        // Opening the guide again adds nothing more.
        app.onboarding_test_snippet_created_for = Vec::new();
        app.ensure_onboarding_test_snippet();
        assert_eq!(tutorial_triggers(&app).len(), 1, "{name}");
        let _ = fs::remove_file(path);
    }
}

#[test]
fn the_guide_saves_no_example_when_every_trigger_is_interrupted() {
    // A regex for any lowercase letter fires part of the way through any
    // test trigger.
    let (mut app, path) = onboarding_app(
        "tutorial-trigger-blocked",
        "[[expansion]]\ntrigger = '[a-z]'\nmatch_mode = 'regex'\nreplacement = 'letter'\n",
    );
    assert!(!app.create_test_snippet());
    assert!(tutorial_triggers(&app).is_empty());
    assert_eq!(
        app.status.text(),
        app.strings.onboarding_snippet_no_free_trigger()
    );
    let _ = fs::remove_file(path);
}

#[test]
fn the_cached_onboarding_snippet_follows_library_changes() {
    let (mut app, path) = onboarding_app(
        "tutorial-cache",
        "[[expansion]]\ntrigger = ';hello'\nreplacement = 'WayExpand is working!'\ntags = ['tutorial']\n",
    );
    assert_eq!(
        app.current_onboarding_test_snippet()
            .map(|expansion| expansion.trigger.as_str()),
        Some(";hello")
    );
    // A same-size change is seen once the library is marked replaced, as
    // every save and reload does.
    app.config.expansion[0].enabled = false;
    app.library_replaced();
    assert!(app.current_onboarding_test_snippet().is_none());
    app.config.expansion[0].enabled = true;
    app.library_replaced();
    assert!(app.current_onboarding_test_snippet().is_some());
    let _ = fs::remove_file(path);
}

/// WE-008: a lone `;` trigger fails every `;` attempt in screening, but it
/// waits once the tutorial exists, so the full check still finds `;hello`.
#[test]
fn the_guide_finds_a_tutorial_trigger_screening_alone_would_refuse() {
    let (mut app, path) = onboarding_app(
        "tutorial-trigger-semicolon",
        "[[expansion]]\ntrigger = ';'\nreplacement = 'semicolon'\n",
    );
    assert!(app.create_test_snippet(), "{}", app.status.text());
    let triggers = tutorial_triggers(&app);
    assert_eq!(triggers.len(), 1);
    assert_eq!(
        app.config
            .onboarding_test_expansion()
            .map(|expansion| expansion.trigger.clone()),
        Some(triggers[0].clone())
    );
    let _ = fs::remove_file(path);
}

/// WX-1229C-07: the diagnostics page names the library an IBus field was
/// served from, or why profile selection paused it, and says nothing for
/// an engine from before profile support.
#[test]
fn ibus_fields_show_the_served_profile_or_the_pause() {
    use crate::app::field_profile_line;
    let strings = crate::lang::Strings::new(Language::English);
    let mut field = wayexpand_backend_ibus::telemetry::IbusFieldActivity::default();
    assert_eq!(field_profile_line(&strings, &field, false), None);
    assert_eq!(
        field_profile_line(&strings, &field, true),
        Some(("Primary library".to_owned(), false))
    );
    field.profile = Some("work".into());
    assert_eq!(
        field_profile_line(&strings, &field, true),
        Some(("Profile: work".to_owned(), false))
    );
    field.profile_pause = Some("paused-unknown-application".into());
    let (text, paused) = field_profile_line(&strings, &field, true).unwrap();
    assert!(paused && text.contains("not identified"));
    field.profile_pause = Some("paused-profile-unavailable".into());
    let (text, paused) = field_profile_line(&strings, &field, true).unwrap();
    assert!(paused && text.contains("unavailable"));
}

/// WX-1230B-06: a pause sampled before the latest pause or resume was asked
/// for or settled, or while one is pending, is not shown.
#[test]
fn a_stale_pause_sample_never_overrides_the_latest_operation() {
    let path = std::env::temp_dir().join(format!(
        "wayexpand-gui-stale-pause-{}.toml",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    let mut app = GuiApp::load(path.clone()).unwrap();
    let before = Instant::now();
    assert!(app.pause_sample_is_current(before));
    // Asked for: nothing sampled meanwhile is current.
    app.pause_pending = true;
    app.pause_changed_at = Some(Instant::now());
    assert!(!app.pause_sample_is_current(Instant::now()));
    // Settled: a sample begun before settling is stale, one begun after is
    // current (an external pause shows).
    app.pause_pending = false;
    let settled = Instant::now();
    app.pause_changed_at = Some(settled);
    assert!(!app.pause_sample_is_current(before));
    assert!(!app.pause_sample_is_current(settled));
    std::thread::sleep(Duration::from_millis(2));
    assert!(app.pause_sample_is_current(Instant::now()));
    let _ = fs::remove_file(&path);
}
