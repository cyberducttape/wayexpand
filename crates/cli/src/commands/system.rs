//! Setup and diagnostics commands: setup, doctor, policy, certify, explain and portal tokens.

use super::Args;
use crate::args::take_flag;
use crate::*;
use std::io::IsTerminal;

pub(super) fn runnable_cli_command(subcommand: &str) -> String {
    crate::commands::install::make_cli_command_runnable(format!("wayexpand {subcommand}"))
}

pub(super) fn runnable_cli_text(text: &str) -> String {
    crate::commands::runnable_cli_suggestion(text)
}

fn setup_plan_actions(
    backend: &str,
    is_gnome_wayland: bool,
    accept_non_atomic_replacement: bool,
    install_system_integration: bool,
    terminals_requested: bool,
    evdev_apps_requested: bool,
) -> Vec<&'static str> {
    let mut actions = vec!["Create the starter configuration only if it is missing"];
    match backend {
        "ibus" => {
            actions.push("Check IBus prerequisites, shared-manifest safety, and replacement policy before applying integration changes");
            if is_gnome_wayland {
                actions.push("After IBus preflight and explicit replacement consent, prepare GNOME's window tracker and IBus source");
                actions.push("Keep GNOME extension files and enablement settings in the IBus rollback transaction until verification");
            }
            actions.push("Register and activate the IBus engine, repairing a missing or user-scoped shared registration with administrator authorization if needed, then verify the session route");
        }
        "input-method" => actions.push("Enable the input-method-v2 user service; portal authorization may be requested when it connects"),
        "evdev" => {
            actions.push("Configure global keyboard capture only with its separate privacy acknowledgment and device permission");
            if evdev_apps_requested {
                actions.push("Restrict automatic matching to configured terminal and browser application IDs; raw key observation still occurs globally, including password fields");
            }
        }
        _ => {}
    }
    if backend == "ibus" && !accept_non_atomic_replacement {
        actions.push("Stop before changing GNOME or IBus if replacement authorization is not already configured");
    }
    if install_system_integration {
        actions.push("Use the explicitly authorized system-integration repair if the shared IBus registration needs replacement");
    }
    if evdev_apps_requested && backend == "ibus" {
        actions.push(
            "Offer evdev fallback only after the core insertion test; if no app scope exists, add known browser app IDs, while raw capture sees every key and IBus yields in those apps",
        );
    } else if terminals_requested && backend == "ibus" {
        actions.push(
            "Offer optional terminal coverage only after the core insertion test; raw capture sees every key, matching is limited to terminal app IDs",
        );
    }
    actions
}

fn setup_backend_label(backend: &str) -> &'static str {
    match backend {
        "ibus" => "Desktop keyboard integration",
        "input-method" => "Desktop-controlled typing (experimental)",
        "evdev" => "Advanced raw keyboard mode",
        "uinput" => "Linux virtual-keyboard mode (experimental)",
        "unavailable" => "No safe automatic route found",
        _ => "Configured typing route",
    }
}

fn setup_can_apply_without_prompt(
    assume_yes: bool,
    apply_requested: bool,
    stdin_is_tty: bool,
) -> bool {
    assume_yes || apply_requested || stdin_is_tty
}

fn setup_should_stop_for_no_automatic_route(
    automatic_backend: &str,
    existing_backend: Option<&str>,
    explicit_route_requested: bool,
    assume_yes: bool,
    apply_requested: bool,
    stdin_is_tty: bool,
) -> bool {
    automatic_backend == "unavailable"
        && existing_backend.is_none()
        && !explicit_route_requested
        && !assume_yes
        && !apply_requested
        && !stdin_is_tty
}

fn setup_manual_copy_allowed(
    user_policy: &wayexpand_core::OrganizationPolicy,
    administrator_policy: &wayexpand_core::OrganizationPolicy,
) -> bool {
    let effective = user_policy.with_administrator_policy(administrator_policy);
    wayexpand_core::clipboard_action_allowed(
        &effective,
        wayexpand_core::ClipboardContentClass::public_text(),
        wayexpand_core::ClipboardAction::ManualSnippetExport {
            verified_focus: false,
        },
    )
}

/// Initialize the CLI setup path from the same reviewed starter library that
/// `install-check` verifies. Seed only a configuration this invocation found
/// missing, and use its exact revision as the save guard so a concurrent GUI
/// edit cannot be replaced by the starter file.
fn ensure_setup_configuration(path: &std::path::Path) -> Result<()> {
    let was_missing = match std::fs::symlink_metadata(path) {
        Ok(_) => false,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(error) => return Err(error.into()),
    };
    let loaded = Config::ensure_user_config(path).map_err(|error| {
        config_error(format!(
            "could not initialize configuration: {}",
            error.safe_summary()
        ))
    })?;
    if !was_missing {
        return Ok(());
    }

    const STARTER_CONFIG: &str = include_str!("../../../../expansions.toml");
    Config::parse(STARTER_CONFIG)
        .map_err(|error| anyhow::anyhow!("bundled starter configuration is invalid: {error}"))?;
    let empty = Config {
        expansion: Vec::new(),
        hotkey: Vec::new(),
        settings: wayexpand_core::Settings::default(),
        organization: OrganizationPolicy::default(),
    };
    if loaded.config != empty {
        return Ok(());
    }
    match Config::save_atomic_text_if_revision_matches(path, STARTER_CONFIG, &loaded.revision) {
        Ok(_) => Ok(()),
        // Another WayExpand window saved after setup loaded the just-created
        // empty file. Preserve that newer configuration; it is the user's
        // current setup and will be validated by its own writer.
        Err(wayexpand_core::ConfigError::RevisionConflict) => {
            Config::load(path)?;
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

/// Preserve a route already selected by a compatible running daemon. Setup
/// is also the repair command, so replacing an existing route merely because
/// another backend ranks higher would be surprising and can reduce coverage.
/// Control-only (stdin) daemons are paired with IBus and are handled by the
/// ordinary recommendation path.
fn existing_setup_backend(
    policy: &OrganizationPolicy,
    capabilities: &wayexpand_backend_selection::Capabilities,
) -> Option<&'static str> {
    let response = control_operation(wayexpand_core::DaemonOperation::Status).ok()?;
    existing_setup_backend_from_status(&response, policy, capabilities)
}

pub(crate) fn existing_setup_backend_from_status(
    response: &str,
    policy: &OrganizationPolicy,
    capabilities: &wayexpand_backend_selection::Capabilities,
) -> Option<&'static str> {
    existing_setup_backend_with(
        response,
        policy,
        capabilities,
        wayexpand_backend_ibus::global_engine_selected,
    )
}

/// Check organization policy against the route's resolved output. Raw evdev
/// output discovery is capability based and must not reuse the compositor
/// allowlist used for input-method keyboard pass-through.
fn setup_backend_policy_allowed(
    policy: &OrganizationPolicy,
    backend: &str,
    capabilities: &wayexpand_backend_selection::Capabilities,
) -> bool {
    if backend == "evdev" {
        let output = wayexpand_backend_selection::default_evdev_output(capabilities);
        wayexpand_backend_selection::evdev_setup_allowed_with_output(policy, output.name())
    } else {
        wayexpand_backend_selection::setup_backend_allowed_in(
            policy,
            backend,
            capabilities.compositor,
            capabilities.has_direct_libei_socket,
        )
    }
}

fn existing_setup_backend_with(
    response: &str,
    policy: &OrganizationPolicy,
    capabilities: &wayexpand_backend_selection::Capabilities,
    ibus_selected: impl FnOnce() -> bool,
) -> Option<&'static str> {
    let status = wayexpand_core::DaemonStatus::parse(response);
    if status.status_schema() != Some(CONTROL_STATUS_SCHEMA) || !status.field_is_unique("source") {
        return None;
    }
    let backend = match status.field("source")? {
        // An app-scoped evdev daemon beside the selected WayExpand IBus
        // engine is IBus's terminal/browser companion, not the typing route.
        // Repairing it as the evdev route would replace IBus; IBus setup
        // keeps the companion.
        "evdev"
            if status.bool_field("terminal_apps_only") == Some(true)
                && setup_backend_policy_allowed(policy, "ibus", capabilities)
                && ibus_selected() =>
        {
            "ibus"
        }
        "evdev" => "evdev",
        "input-method" | "input-method-v2" => "input-method",
        // The IBus engine is the typing route when the daemon only provides
        // the control socket. Let current IBus readiness and policy determine
        // whether it is recommended.
        "stdin" => return None,
        _ => return None,
    };
    setup_backend_policy_allowed(policy, backend, capabilities).then_some(backend)
}

pub(crate) fn setup_command(mut args: Args) -> Result<()> {
    let mut requested_backend: Option<String> = None;
    let mut requested_mode: Option<String> = None;
    let mut assume_yes = false;
    let mut accept_non_atomic_replacement = false;
    let mut accept_raw_capture = false;
    let mut install_system_integration = false;
    let mut terminals = false;
    let mut evdev_apps = false;
    let mut check_only = false;
    let mut apply_requested = false;
    let mut json = false;
    let mut details = false;
    let mut cancel_resume = false;
    let mut persist_session_integration = false;
    let mut remove_session_integration = false;
    let mut sync_session = false;
    let mut session_integration_status = false;
    let mut recover = false;
    let mut quarantine_journal = false;
    let mut accept_unverified = false;
    let mut tested_instance_id: Option<String> = None;
    let mut tested_config_fingerprint: Option<String> = None;
    let mut rollback_unverified = false;
    let mut trial_status = false;
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--check" => check_only = true,
            "--apply" => apply_requested = true,
            "--json" => json = true,
            "--details" => details = true,
            "--cancel-resume" => cancel_resume = true,
            "--persist-session-environment" => persist_session_integration = true,
            "--remove-session-integration" => remove_session_integration = true,
            "--sync-session" => sync_session = true,
            "--session-integration-status" => session_integration_status = true,
            "--recover" => recover = true,
            "--quarantine-journal" => quarantine_journal = true,
            "--accept-unverified" => accept_unverified = true,
            "--tested-instance-id" => {
                tested_instance_id = Some(args.next().ok_or_else(|| {
                    usage_error("--tested-instance-id requires the daemon instance ID")
                })?);
            }
            "--tested-config-fingerprint" => {
                tested_config_fingerprint = Some(args.next().ok_or_else(|| {
                    usage_error("--tested-config-fingerprint requires the config fingerprint")
                })?);
            }
            "--rollback-unverified" => rollback_unverified = true,
            "--trial-status" => trial_status = true,
            "--terminals" => terminals = true,
            "--evdev-apps" => evdev_apps = true,
            "--experimental-input-method-v2" => {
                requested_backend = Some("input-method".into());
            }
            "--yes" | "-y" => assume_yes = true,
            "--accept-non-atomic-replacement" => accept_non_atomic_replacement = true,
            "--accept-raw-capture" => accept_raw_capture = true,
            "--install-system-integration" => install_system_integration = true,
            "--backend" => {
                requested_backend = Some(args.next().ok_or_else(|| {
                    usage_error("--backend requires ibus, input-method, or evdev")
                })?);
            }
            "--mode" => {
                requested_mode = Some(args.next().ok_or_else(|| {
                    usage_error("--mode requires recommended, maximum, or experimental")
                })?);
            }
            value if value.starts_with("--backend=") => {
                requested_backend = Some(value.trim_start_matches("--backend=").to_owned());
            }
            value if value.starts_with("--mode=") => {
                requested_mode = Some(value.trim_start_matches("--mode=").to_owned());
            }
            _ => {
                usage_bail!(
                "usage: wayexpand setup [--mode recommended|maximum|experimental | --backend ibus|input-method|evdev] [--apply] [--terminals | --evdev-apps] [--yes] [--accept-non-atomic-replacement] [--accept-raw-capture] [--install-system-integration] [--persist-session-environment | --remove-session-integration | --session-integration-status | --recover | --quarantine-journal | --accept-unverified [--tested-instance-id ID --tested-config-fingerprint FINGERPRINT] | --rollback-unverified | --trial-status]"
                )
            }
        }
    }
    let standalone_setup_modes = [
        persist_session_integration,
        remove_session_integration,
        sync_session,
        session_integration_status,
        recover,
        quarantine_journal,
        accept_unverified,
        rollback_unverified,
        trial_status,
    ];
    if standalone_setup_modes
        .iter()
        .filter(|enabled| **enabled)
        .count()
        > 1
        || (standalone_setup_modes.iter().any(|enabled| *enabled)
            && (requested_backend.is_some()
                || requested_mode.is_some()
                || assume_yes
                || accept_non_atomic_replacement
                || accept_raw_capture
                || install_system_integration
                || terminals
                || evdev_apps
                || check_only
                || apply_requested
                || json
                || details
                || cancel_resume
                || tested_instance_id.is_some()
                || tested_config_fingerprint.is_some()))
    {
        usage_bail!("setup recovery and login-integration options must be used alone");
    }
    if recover {
        let lock = crate::setup_transaction::acquire_setup_lock()?;
        if !crate::setup_transaction::recover_interrupted(&lock)? {
            println!("No interrupted setup run needs undoing.");
        }
        return Ok(());
    }
    if quarantine_journal {
        let lock = crate::setup_transaction::acquire_setup_lock()?;
        match crate::setup_transaction::quarantine_unreadable_journal(&lock)? {
            Some(path) => {
                println!("SETUP RESULT: ACTION REQUIRED");
                println!("WAYEXPAND_SETUP_JOURNAL_QUARANTINED={}", path.display());
                println!("The recovery record was preserved. No service or environment changes were made; its rollback actions were not applied.");
                println!("Next: check `wayexpand doctor`, then inspect the preserved record under Advanced Diagnostics before switching routes again.");
            }
            None => println!("No setup recovery record was present. No service changes were made."),
        }
        return Ok(());
    }
    if accept_unverified {
        if tested_instance_id.is_some() != tested_config_fingerprint.is_some() {
            usage_bail!("--accept-unverified requires both --tested-instance-id and --tested-config-fingerprint when refreshing a trial after a daemon restart");
        }
        let lock = crate::setup_transaction::acquire_setup_lock()?;
        if !crate::setup_transaction::accept_unverified_trial(
            &lock,
            tested_instance_id.as_deref(),
            tested_config_fingerprint.as_deref(),
        )? {
            println!("No configured-but-unverified route needs acceptance.");
        }
        return Ok(());
    }
    if rollback_unverified {
        let lock = crate::setup_transaction::acquire_setup_lock()?;
        if !crate::setup_transaction::rollback_unverified_trial(&lock)? {
            println!("No configured-but-unverified route needs rollback.");
        }
        return Ok(());
    }
    if trial_status {
        let _lock = crate::setup_transaction::acquire_setup_lock()?;
        if crate::setup_transaction::has_unverified_trial()? {
            println!("WAYEXPAND_SETUP_TRIAL=unverified");
        } else {
            println!("WAYEXPAND_SETUP_TRIAL=none");
        }
        if crate::setup_transaction::has_interrupted_setup()? {
            println!("WAYEXPAND_SETUP_RECOVERY=required");
        } else {
            println!("WAYEXPAND_SETUP_RECOVERY=none");
        }
        return Ok(());
    }
    if session_integration_status {
        crate::setup_service::print_login_integration_status();
        return Ok(());
    }
    if persist_session_integration {
        let _setup_lock = crate::setup_transaction::acquire_recovered_setup_lock()?;
        let path = crate::setup_service::install_session_autostart()?;
        println!(
            "Installed a reversible WayExpand login integration at {}.",
            path.display()
        );
        println!("At graphical login it refreshes this session's systemd environment and restarts or recovers the WayExpand route you enabled. Remove it with `wayexpand setup --remove-session-integration`.");
        crate::setup_service::print_autostart_reach();
        return Ok(());
    }
    if remove_session_integration {
        let _setup_lock = crate::setup_transaction::acquire_recovered_setup_lock()?;
        if crate::setup_service::remove_session_autostart()? {
            println!("Removed the WayExpand session environment integration.");
        } else {
            println!("No WayExpand session environment integration was installed.");
        }
        return Ok(());
    }
    if sync_session {
        crate::setup_service::sync_session_and_restart()?;
        return Ok(());
    }
    if cancel_resume {
        if check_only
            || apply_requested
            || requested_backend.is_some()
            || requested_mode.is_some()
            || assume_yes
            || json
            || terminals
            || evdev_apps
            || accept_non_atomic_replacement
            || install_system_integration
            || details
        {
            usage_bail!("`wayexpand setup --cancel-resume` cannot be combined with other options");
        }
        let _setup_lock = crate::setup_transaction::acquire_recovered_setup_lock()?;
        wayexpand_core::clear_gnome_ibus_setup_resume(&default_config_path())
            .map_err(|error| anyhow::anyhow!("could not cancel setup continuation: {error}"))?;
        println!("GNOME setup continuation cancelled. No backend or configuration was changed.");
        return Ok(());
    }
    if check_only && apply_requested {
        usage_bail!("choose either `wayexpand setup --check` or `wayexpand setup --apply`");
    }
    if check_only {
        if requested_backend.is_some()
            || requested_mode.is_some()
            || terminals
            || evdev_apps
            || assume_yes
            || accept_non_atomic_replacement
            || install_system_integration
        {
            usage_bail!("usage: wayexpand setup --check [--details] [--json]");
        }
        return crate::commands::install::setup_check(json, details);
    }
    if requested_backend.is_some() && requested_mode.is_some() {
        usage_bail!("setup accepts either --mode or expert --backend, not both");
    }
    if json {
        usage_bail!("--json is supported with `wayexpand setup --check`");
    }
    println!(
        "WayExpand setup{}",
        if apply_requested {
            " — applying selected setup"
        } else {
            ""
        }
    );
    if details {
        println!(
            "WayExpand {} (commit {})",
            build_info::VERSION,
            build_info::COMMIT
        );
        println!("Session: {}", session_description());
    } else {
        println!("Preparing setup for this desktop.");
    }
    let is_gnome = wayexpand_backend_selection::Compositor::detect()
        == wayexpand_backend_selection::Compositor::Gnome;
    let is_gnome_wayland = is_gnome
        && std::env::var("XDG_SESSION_TYPE")
            .is_ok_and(|session| session.eq_ignore_ascii_case("wayland"));
    if is_gnome_wayland {
        println!(
            "GNOME Wayland detected. Your existing keyboard sources and layout will be preserved."
        );
        if details {
            println!("Technical route: WayExpand is added as an IBus source and uses the system keyboard layout.");
        } else {
            println!("WayExpand will appear in your keyboard list.");
        }
    }
    println!();
    let config_path = default_config_path();
    let resume_pending = wayexpand_core::gnome_ibus_setup_resume_pending_for_session(
        &config_path,
        is_gnome,
        is_gnome_wayland,
    );
    let resume_marker_exists = wayexpand_core::gnome_ibus_setup_resume_marker_present(&config_path);
    if resume_pending {
        println!("Resuming setup after the required desktop restart.");
    } else if resume_marker_exists {
        let message = if details {
            "A GNOME IBus setup continuation is stale, unsupported, or belongs to another session; it will not affect backend selection. Use `wayexpand setup --cancel-resume` to discard it."
        } else {
            "An old setup reminder will be ignored. Use `wayexpand setup --cancel-resume` to clear it."
        };
        println!("{}", runnable_cli_text(message));
    }
    let capabilities = probe_capabilities();
    let policy = load_policy()?;
    // A packaged IBus component can be installed but absent from the running
    // registry until setup refreshes IBus. Treat that as an available setup
    // route so the one-command first-run flow can register/activate it.
    let ibus = wayexpand_backend_ibus::readiness();
    let automatic = recommended_setup_backend_with_ibus(&capabilities, ibus, &policy);
    let existing_backend = existing_setup_backend(&policy, &capabilities);
    let route_plan = wayexpand_backend_selection::plan_routes(&capabilities, ibus, |route| {
        route_allowed_by_policy(&policy, route)
    });
    if automatic.backend == "ibus" && ibus.setup_can_provide() && !ibus.registered() {
        if details {
            println!("IBus is ready to configure, but its component is not registered in the running session yet. Setup will register it and refresh IBus; no IBus shell commands are needed.");
        } else {
            println!("The desktop keyboard integration is ready. Setup will connect WayExpand automatically; no terminal commands are needed.");
        }
    }
    println!();
    if details {
        println!("Automatic recommendation: {}", automatic.label);
        println!("  {}", automatic.detail);
    }
    if let Some(existing) = existing_backend {
        println!("Current typing route: {}.", setup_backend_label(existing));
        if existing != automatic.backend {
            println!("Setup keeps this route. Use `--mode recommended` to switch to the recommendation ({}).", setup_backend_label(&automatic.backend));
        }
    } else {
        println!(
            "Recommended typing route: {}.",
            setup_backend_label(&automatic.backend)
        );
    }
    if details {
        println!("\nRanked routes (current session and policy):");
        for planned in &route_plan.routes {
            println!(
                "  {:<24} {:<18} {}",
                planned.contract.label,
                planned.standing.as_str(),
                planned.reason
            );
            // A first-time user is asked about one route. Show its full
            // assessment and keep the alternatives to one line each; every
            // route's detail stays available from `explain-backend`.
            if planned.contract.label != automatic.label {
                continue;
            }
            let assessment = &planned.assessment;
            println!(
            "    Installed: {} · Supported: {} · Authorized: {} · Connected: {} · Policy allowed: {} · Certified: {}",
            assessment.installed.as_str(),
            assessment.supported.as_str(),
            assessment.authorized.as_str(),
            assessment.connected.as_str(),
            assessment.policy_allowed,
            assessment.certified,
        );
            for limitation in &assessment.limitations {
                println!("    Limitation: {}", limitation.description());
            }
            if let Some(portal) = &assessment.portal {
                if portal.provider_candidate || portal.direct_eis_socket_configured {
                    println!(
                    "    Portal/EIS: candidate={} · implementation={} · interface={} · authorization={} · direct socket={} · EIS={} · injection={} · verified={}",
                    portal.provider_candidate,
                    portal.implementation_discovered.as_str(),
                    portal.interface_available.as_str(),
                    portal.authorization.as_str(),
                    portal.direct_eis_socket_configured,
                    portal.eis_connected.as_str(),
                    portal.injection_negotiated.as_str(),
                    portal.injection_verified.as_str(),
                );
                }
            }
        }
    } else {
        println!(
            "\nFor route details, run `wayexpand setup --details` or `wayexpand explain-backend`."
        );
    }
    // For an applying maximum-mode setup, surface the explicit privacy
    // decision before backend planning can stop on unreadable /dev/input.
    // Read-only checks and plans must remain usable without prior consent.
    if requested_mode.as_deref() == Some("maximum")
        && !check_only
        && !accept_raw_capture
        && setup_can_apply_without_prompt(
            assume_yes,
            apply_requested,
            std::io::stdin().is_terminal(),
        )
    {
        crate::setup::require_evdev_consent("wayexpand setup --mode maximum --apply")?;
    }
    if setup_should_stop_for_no_automatic_route(
        &automatic.backend,
        existing_backend,
        requested_backend.is_some()
            || requested_mode.is_some()
            || terminals
            || evdev_apps
            || install_system_integration,
        assume_yes,
        apply_requested,
        std::io::stdin().is_terminal(),
    ) {
        let copy_fallback = Config::load_read_only(&config_path)
            .ok()
            .map(|loaded| setup_manual_copy_allowed(&loaded.config.organization, &policy))
            .unwrap_or(false);
        if copy_fallback {
            println!("No automatic typing route is available in this session. If your library has a permitted plain-text snippet, Quick Picker can copy it for you to paste. Run `wayexpand setup --mode experimental` only if you want to review an experimental route.");
        } else {
            println!("No automatic typing route is available in this session, and Quick Picker copy-and-paste is unavailable under the current configuration or organization policy. Ask your administrator about an approved route. Run `wayexpand setup --mode experimental` only if you want to review an experimental route.");
        }
        bail!("WX-SETUP-ROUTE-001: setup did not configure an automatic typing route because none is safely available in this session");
    }
    let backend = if let Some(backend) = requested_backend {
        backend
    } else if let Some(mode) = requested_mode {
        setup_backend_for_mode(&mode, &capabilities, &policy)?
    } else if resume_pending {
        "ibus".to_owned()
    } else if let Some(existing) = existing_backend {
        existing.to_owned()
    } else if automatic.backend != "unavailable" || assume_yes || apply_requested {
        automatic.backend
    } else {
        prompt_mode_choice(&capabilities, &policy)?
    };
    if accept_raw_capture && backend != "evdev" {
        usage_bail!("--accept-raw-capture applies only to a setup that selects the evdev backend");
    }
    if backend == "unavailable" {
        eprintln!("SETUP RESULT: ACTION REQUIRED");
        bail!(
                "Recommended mode found no safe automatic path; use --mode experimental or configure permissions and rerun setup"
            );
    }
    if !setup_backend_policy_allowed(&policy, &backend, &capabilities) {
        eprintln!("SETUP RESULT: ACTION REQUIRED");
        bail!("setup backend '{backend}' is disallowed by organization policy")
    }
    // GNOME registers and activates WayExpand through the Shell extension.
    // Check its declared version support before this setup path changes IBus
    // state, creates a starter config, or switches a service.
    let gnome_shell_blocker = (is_gnome && backend == "ibus")
        .then(crate::gnome_extension::unsupported_shell_version)
        .flatten();
    if accept_non_atomic_replacement && backend != "ibus" {
        usage_bail!("--accept-non-atomic-replacement applies only to the IBus backend");
    }
    if terminals && backend != "ibus" {
        usage_bail!("--terminals applies only beside the IBus backend");
    }
    if evdev_apps && !matches!(backend.as_str(), "ibus" | "evdev") {
        usage_bail!("--evdev-apps requires an IBus or evdev backend");
    }
    if install_system_integration && backend != "ibus" {
        usage_bail!("--install-system-integration applies only to the IBus backend");
    }
    println!("\nSetup plan (read-only):");
    if let Some(blocker) = &gnome_shell_blocker {
        println!("GNOME setup requirement: {blocker}");
    }
    if details {
        println!("  Backend: {backend}");
        println!(
            "  Configuration: {}",
            if default_config_path().exists() {
                "validate existing configuration"
            } else {
                "create bundled starter configuration"
            }
        );
        for action in setup_plan_actions(
            &backend,
            is_gnome_wayland && backend == "ibus",
            accept_non_atomic_replacement,
            install_system_integration,
            terminals,
            evdev_apps,
        ) {
            println!("  - {action}");
        }
    } else {
        println!(
            "  Snippets: {}",
            if default_config_path().exists() {
                "keep your existing library and settings"
            } else {
                "create a starter library"
            }
        );
        match backend.as_str() {
            "ibus" => {
                println!("  Setup: connect WayExpand to the desktop keyboard if needed.");
                if is_gnome_wayland {
                    println!("  GNOME: keep existing keyboard sources and layout.");
                }
                if !accept_non_atomic_replacement {
                    println!("  Safety: automatic typing stays off until you accept the replacement risk. Quick Picker remains available to copy and paste snippets.");
                }
            }
            "input-method" => {
                println!(
                    "  Setup: enable the desktop typing service; a permission prompt may appear."
                );
            }
            "evdev" => {
                println!(
                    "  Safety: raw keyboard capture requires separate permission and consent."
                );
            }
            _ => {}
        }
    }
    if !setup_can_apply_without_prompt(assume_yes, apply_requested, std::io::stdin().is_terminal())
    {
        println!("Setup plan only; no changes were made. Review the plan, then rerun with `--apply` to continue.");
        return Ok(());
    }
    if !assume_yes && !apply_requested && !prompt_yes_no("Apply this setup plan? [Y/n] ", true)? {
        println!("Setup plan declined. No configuration, GNOME extension, input-source, or service changes were made.");
        return Ok(());
    }
    // One lock for the whole run, taken before the first change: the
    // configuration, IBus, browser scope and route switch below all happen
    // under it, so no other setup, recovery or login refresh interleaves.
    // Recover before *any* setup path mutates configuration. In particular,
    // IBus and app-scoped evdev do work before starting a route service, so
    // recovery inside start_route_service() is too late for those paths.
    let setup_lock = crate::setup_transaction::acquire_recovered_setup_lock()?;
    if backend == "evdev" {
        if accept_raw_capture {
            crate::setup::record_evdev_consent()?;
        }
        crate::setup::require_evdev_consent(if evdev_apps {
            "wayexpand setup --backend evdev --evdev-apps"
        } else {
            "wayexpand setup --backend evdev"
        })?;
    }
    if let Some(blocker) = gnome_shell_blocker {
        eprintln!("SETUP RESULT: ACTION REQUIRED");
        eprintln!("WX-GNOME-SHELL-UNSUPPORTED-001: {blocker}");
        bail!("WX-GNOME-SHELL-UNSUPPORTED-001: IBus setup cannot continue on this GNOME Shell version");
    }
    ensure_setup_configuration(&default_config_path())?;
    let test_config = Config::load(default_config_path())?;
    let test_trigger = setup_test_trigger(&test_config);
    // `--yes` is used by automation and the GUI worker. It configures and
    // checks the route, but cannot claim that text was inserted in a real
    // application. Interactive insertion verification remains a separate
    // step, and is attempted only when a known harmless tutorial exists.
    let verify_insertion = setup_should_verify_insertion(
        assume_yes,
        std::io::stdin().is_terminal(),
        test_trigger.is_some(),
    );
    let terminals_requested = terminals;
    let evdev_apps_requested = evdev_apps;
    let setup_result = configure_setup_backend(
        &setup_lock,
        &backend,
        crate::setup_ibus::IbusSetupOptions {
            assume_yes,
            accept_non_atomic_replacement,
            // Terminal capture is a separately authorized compatibility
            // route. Set it up only after the core IBus path passes a real
            // insertion check below.
            terminals: false,
            evdev_apps: backend == "evdev" && evdev_apps_requested,
            real_insertion_verified: false,
            verify_insertion,
            install_system_integration,
        },
        test_trigger.as_deref(),
    );
    match setup_result {
        Ok(()) => {}
        Err(error) => {
            eprintln!("SETUP RESULT: ACTION REQUIRED");
            return Err(error);
        }
    }
    if backend == "ibus" && resume_pending {
        wayexpand_core::clear_gnome_ibus_setup_resume(&config_path).map_err(|error| {
            anyhow::anyhow!(
                "IBus setup completed, but its continuation marker could not be cleared: {error}"
            )
        })?;
    }
    let real_insertion_verified = verify_insertion;
    if real_insertion_verified {
        println!("SETUP RESULT: WORKING");
        println!("A real expansion was user-confirmed in the tested application. Other applications and persistence across logout remain unverified.");
    } else {
        println!("SETUP RESULT: CONFIGURED, AWAITING TEST");
        println!("The route is configured and passed service readiness checks. Text insertion has not been verified; test a harmless expansion in an application served by this route before relying on it.");
    }
    if backend == "ibus" {
        let explicit_evdev_scope = terminals_requested || evdev_apps_requested;
        let prompt_accepted = if should_offer_optional_evdev_prompt(
            assume_yes,
            real_insertion_verified,
            explicit_evdev_scope,
        ) {
            println!("\nOptional evdev route observes raw keyboard input globally, including password fields. An application-ID allowlist limits matching only; it does not limit keyboard capture. The app list must be configured first; use this for browser applications only when you accept the privacy and non-atomic replacement limits.");
            crate::prompt_yes_no(
                "Configure the global-observation evdev route with app-scoped matching beside IBus? [y/N] ",
                false,
            )?
        } else {
            false
        };
        let enable_evdev_scope = evdev_companion_requested(
            explicit_evdev_scope,
            real_insertion_verified,
            assume_yes,
            prompt_accepted,
        );
        if enable_evdev_scope {
            let companion_options = optional_companion_setup_options(
                assume_yes,
                accept_non_atomic_replacement,
                terminals_requested,
                evdev_apps_requested || !terminals_requested,
                install_system_integration,
            );
            if let Err(error) = configure_setup_backend(
                &setup_lock,
                "ibus",
                companion_options,
                test_trigger.as_deref(),
            ) {
                eprintln!("SETUP RESULT: WORKING (core IBus); optional evdev app fallback: ACTION REQUIRED.");
                return Err(error);
            }
            println!("SETUP RESULT: CONFIGURED, UNVERIFIED (evdev application fallback)");
            println!("The IBus route and requested evdev fallback are configured and passed service readiness checks. Test an expansion in each listed application before relying on either route there.");
        }
    }
    Ok(())
}

/// Pick only the exact bundled harmless tutorial for setup's optional real
/// client test. Never execute an arbitrary user snippet merely because it is
/// static: its text may still be surprising or sensitive.
pub(crate) fn setup_test_trigger(config: &Config) -> Option<String> {
    const TUTORIAL_REPLACEMENT: &str = "WayExpand is working!";
    const SHIPPED_GREETING_REPLACEMENT: &str = "Hello from Wayland!";
    let is_testable = |expansion: &&wayexpand_core::ExpansionConfig| {
        expansion.is_keyboard_matchable()
            && expansion.app_filter.is_empty()
            && expansion.command.is_none()
            && !expansion.replacement.contains("{{")
            && expansion.match_mode == wayexpand_core::MatchMode::Immediate
    };
    config
        .expansion
        .iter()
        .find(|expansion| {
            is_testable(expansion)
                && (expansion.replacement == TUTORIAL_REPLACEMENT
                    && expansion.tags.iter().any(|tag| tag == "tutorial")
                    || expansion.trigger == ";;hello"
                        && expansion.replacement == SHIPPED_GREETING_REPLACEMENT)
        })
        .map(|expansion| expansion.trigger.clone())
}

fn setup_should_verify_insertion(
    assume_yes: bool,
    stdin_is_tty: bool,
    harmless_tutorial_available: bool,
) -> bool {
    !assume_yes && stdin_is_tty && harmless_tutorial_available
}

fn should_offer_optional_evdev_prompt(
    assume_yes: bool,
    core_route_verified: bool,
    explicitly_requested: bool,
) -> bool {
    !assume_yes && core_route_verified && !explicitly_requested
}

fn evdev_companion_requested(
    explicitly_requested: bool,
    core_route_verified: bool,
    assume_yes: bool,
    prompt_accepted: bool,
) -> bool {
    explicitly_requested || (!assume_yes && core_route_verified && prompt_accepted)
}

fn optional_companion_setup_options(
    assume_yes: bool,
    accept_non_atomic_replacement: bool,
    terminals: bool,
    evdev_apps: bool,
    install_system_integration: bool,
) -> crate::setup_ibus::IbusSetupOptions {
    crate::setup_ibus::IbusSetupOptions {
        assume_yes,
        accept_non_atomic_replacement,
        terminals,
        evdev_apps,
        // The companion can be configured independently of interactive
        // insertion. A successful IBus insertion does not certify it, so the
        // result remains explicitly unverified until tested by the user.
        real_insertion_verified: false,
        verify_insertion: false,
        install_system_integration,
    }
}

pub(crate) fn doctor_command(args: Args) -> Result<()> {
    let mut rest: Vec<String> = args.collect();
    let requested_json = take_json_flag(&mut rest);
    let requested_security = rest
        .iter()
        .position(|argument| argument == "--security")
        .map(|index| rest.remove(index))
        .is_some();
    let requested_gnome = rest
        .iter()
        .position(|argument| argument == "--gnome")
        .map(|index| rest.remove(index))
        .is_some();
    if requested_gnome {
        if requested_security
            || rest.iter().any(|argument| argument == "--certify")
            || !rest.is_empty()
        {
            usage_bail!("usage: wayexpand doctor --gnome [--json]");
        }
        return crate::doctor::gnome::run(requested_json);
    }
    if requested_security {
        let mut profile = crate::doctor::security::ProtectionProfile::Workstation;
        let mut positional = Vec::new();
        let mut index = 0;
        while index < rest.len() {
            let argument = rest[index].as_str();
            if argument == "--certify" {
                usage_bail!("usage: wayexpand doctor --security [--profile workstation|hardened|strict] [--json] [config]");
            }
            if argument == "--profile" {
                let value = rest.get(index + 1).ok_or_else(|| {
                    usage_error("--profile requires workstation, hardened, or strict")
                })?;
                profile = crate::doctor::security::ProtectionProfile::parse(value)?;
                index += 2;
            } else if let Some(value) = argument.strip_prefix("--profile=") {
                profile = crate::doctor::security::ProtectionProfile::parse(value)?;
                index += 1;
            } else if argument.starts_with('-') {
                usage_bail!("usage: wayexpand doctor --security [--profile workstation|hardened|strict] [--json] [config]");
            } else {
                positional.push(argument.to_owned());
                index += 1;
            }
        }
        if positional.len() > 1 {
            usage_bail!("usage: wayexpand doctor --security [--profile workstation|hardened|strict] [--json] [config]");
        }
        let config_path = positional
            .into_iter()
            .next()
            .map(crate::args::config_path_arg)
            .transpose()?
            .unwrap_or_else(default_config_path);
        return crate::doctor::security::run(&config_path, requested_json, profile);
    }
    if rest.iter().any(|argument| argument == "--certify") {
        if rest.len() != 1 {
            usage_bail!("usage: wayexpand doctor --certify [--json]");
        }
        return crate::doctor::live_certification::run(requested_json);
    }
    if rest.len() > 1 {
        usage_bail!("usage: wayexpand doctor [--json] [config]");
    }
    let config_path = rest
        .into_iter()
        .next()
        .map(crate::args::config_path_arg)
        .transpose()?
        .unwrap_or_else(default_config_path);
    if requested_json {
        let (healthy, failure_hint) = print_json_diagnostics(&config_path)?;
        if !healthy {
            if let Some(hint) = failure_hint {
                bail!(
                    "{}",
                    runnable_cli_text(&format!(
                        "doctor found an unhealthy selected IBus route: {hint}"
                    ))
                );
            }
            bail!("{}", runnable_cli_text("doctor reported unhealthy host readiness or runtime health; run `wayexpand why` for the prioritized next action, or inspect the JSON checks for detail"));
        }
        return Ok(());
    }
    println!(
        "WayExpand {} (commit {})",
        build_info::VERSION,
        build_info::COMMIT
    );
    let quick_diagnosis =
        crate::commands::install::make_cli_command_runnable("wayexpand why".into());
    println!(
        "Quick answer for a missed expansion: run `{quick_diagnosis}`; this command shows the full readiness details."
    );
    println!("Session: {}", session_description());
    println!("Feature limits: WayExpand does not observe another IME's active preedit; commit or cancel composition before typing a trigger. Local dead-key/Compose guards and committed-Unicode support depend on the selected route. App-filter window tracking requires KWin or the WayExpand GNOME Shell extension and fails closed when unavailable.");
    let config_ok = print_config_diagnostics(&config_path);
    let graphical_session_available = crate::doctor::backends::display_session_available();
    // Check only whether a status socket path exists here. Do not connect to
    // it until print_control_socket_diagnostics has validated its owner and
    // permissions; otherwise a malicious socket could receive the probe.
    let explicit_control_socket = std::env::var_os("WAYEXPAND_SOCKET");
    let control_socket_path = explicit_control_socket
        .clone()
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_RUNTIME_DIR").map(|dir| PathBuf::from(dir).join("wayexpand.sock"))
        });
    let daemon_socket_present = control_socket_path
        .as_deref()
        .is_some_and(|path| fs::symlink_metadata(path).is_ok());
    let live_route_checks_applicable =
        graphical_session_available || daemon_socket_present || explicit_control_socket.is_some();
    let control_socket_ok = if live_route_checks_applicable {
        print_control_socket_diagnostics()
    } else {
        println!(
            "Control socket readiness: NOT EVALUATED (no graphical session or running daemon)."
        );
        true
    };
    let output_ok = if live_route_checks_applicable && control_socket_ok {
        crate::doctor::status::print_output_health_diagnostics()
    } else {
        if live_route_checks_applicable {
            println!("Output readiness: NOT EVALUATED (control socket did not pass ownership and permission checks).");
        } else {
            println!("Output readiness: NOT EVALUATED (no graphical session or running daemon).");
        }
        true
    };
    let policy_ok = print_policy_diagnostics();
    let broker_ok = print_broker_diagnostics(
        Config::load_read_only(&config_path)
            .map(|loaded| loaded.config)
            .ok()
            .as_ref(),
    );
    print_action_broker_resource_headroom();
    print_daemon_resource_headroom();
    let evdev_consent_ok = crate::doctor::backends::print_evdev_consent_diagnostics();
    let capture_ready = print_backend_diagnostics(true);
    print_capabilities_diagnostics();
    if !config_ok
        || !control_socket_ok
        || !output_ok
        || !policy_ok
        || !broker_ok
        || !evdev_consent_ok
        || !capture_ready
    {
        bail!("doctor found configuration, runtime, or backend problems; follow the failed check's Next guidance above");
    }
    Ok(())
}

fn print_action_broker_resource_headroom() {
    let report = crate::services::broker_resource_headroom();
    if report["available"].as_bool() != Some(true) {
        println!(
            "Action Broker resource headroom: unavailable (systemd user manager not responding)"
        );
        return;
    }
    print_resource_headroom("Action Broker", &report);
}

fn print_daemon_resource_headroom() {
    for report in crate::services::daemon_resource_headroom() {
        if report["available"].as_bool() != Some(true) {
            continue;
        }
        let active = report["active"].as_bool() == Some(true);
        let has_failure = report["systemd_resource_failure"].as_bool() == Some(true)
            || report["failure_cause_hints"]
                .as_array()
                .is_some_and(|causes| !causes.is_empty());
        // Keep the normal report short while preserving useful diagnostics for
        // a stopped unit whose last failure points at a resource limit.
        if !active && !has_failure {
            continue;
        }
        let unit = report["unit"].as_str().unwrap_or("WayExpand daemon");
        let label = unit
            .strip_prefix("wayexpand-")
            .unwrap_or(unit)
            .strip_suffix(".service")
            .unwrap_or(unit);
        print_resource_headroom(&format!("WayExpand {label} service"), &report);
    }
}

fn print_resource_headroom(label: &str, report: &serde_json::Value) {
    let quantity = |name: &str, unit: &str| {
        let current = report[name]["current"].as_u64();
        let limit = report[name]["limit"].as_u64();
        let remaining = report[name]["remaining"].as_u64();
        match (current, limit, remaining) {
            (Some(current), Some(limit), Some(remaining)) if unit == "MiB" => format!(
                "{} {unit} current / {} {unit} limit ({} {unit} remaining)",
                current / (1024 * 1024),
                limit / (1024 * 1024),
                remaining / (1024 * 1024)
            ),
            (Some(current), Some(limit), Some(remaining)) => {
                format!("{current} / {limit} ({remaining} remaining)")
            }
            _ => "unavailable".into(),
        }
    };
    println!("{label} resource headroom:");
    println!("  Memory: {}", quantity("memory_bytes", "MiB"));
    println!("  Tasks: {}", quantity("tasks", "count"));
    println!("  Open files: {}", quantity("open_files", "count"));
    if let Some(causes) = report["failure_cause_hints"]
        .as_array()
        .filter(|items| !items.is_empty())
    {
        let causes = causes
            .iter()
            .filter_map(serde_json::Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        println!("  Recent resource failure signatures: {causes}");
    }
}

pub(crate) fn policy_command(mut args: Args) -> Result<()> {
    let action = args.next();
    match action.as_deref() {
        Some("inspect") => policy_inspect(args),
        Some("check") => policy_check(args),
        _ => usage_bail!("usage: wayexpand policy inspect|check [--file PATH] [--json]"),
    }
}

fn policy_inspect(args: Args) -> Result<()> {
    let mut rest: Vec<String> = args.collect();
    let requested_json = take_json_flag(&mut rest);
    let policy_path = match rest.iter().position(|argument| argument == "--file") {
        Some(index) => {
            rest.remove(index);
            if index >= rest.len() {
                usage_bail!("--file requires a policy path");
            }
            Some(PathBuf::from(rest.remove(index)))
        }
        None => None,
    };
    if !rest.is_empty() {
        usage_bail!("usage: wayexpand policy inspect [--file PATH] [--json]");
    }
    let (policy, policy_path, trusted_system_policy) = match policy_path {
        Some(path) => {
            let content = fs::read_to_string(&path)
                .with_context(|| format!("could not read policy file {}", path.display()))?;
            let policy = wayexpand_core::parse_organization_policy(&content).map_err(|error| {
                anyhow::anyhow!("invalid policy file {}: {error}", path.display())
            })?;
            (policy, path, false)
        }
        None => (
            crate::doctor::policy::load_policy()?,
            PathBuf::from(wayexpand_core::ORGANIZATION_POLICY_PATH),
            true,
        ),
    };
    let report = crate::doctor::policy::effective_policy_report(&policy);
    if requested_json {
        println!(
            "{}",
            serde_json::json!({
                "path": policy_path,
                "trusted_system_policy": trusted_system_policy,
                "policy": report,
            })
        );
    } else {
        println!("Organization policy: {}", policy_path.display());
        if !trusted_system_policy {
            println!("Source file is syntax-inspected only; it is not loaded as the trusted system policy.");
        }
        println!("Mode: {}", report["mode"].as_str().unwrap_or("unknown"));
        let audit_only = report["audit_only_controls"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .collect::<Vec<_>>();
        if audit_only.is_empty() {
            println!("Audit-only controls: none");
        } else {
            println!("Audit-only controls: {}", audit_only.join(", "));
        }
        let unsupported = report["unsupported_controls"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .collect::<Vec<_>>();
        if unsupported.is_empty() {
            println!("Known unsupported controls: none");
        } else {
            println!("Known unsupported controls: {}", unsupported.join(", "));
        }
        println!("Capability assessment: {}", report["capability_assessment"]);
    }
    Ok(())
}

fn policy_check(args: Args) -> Result<()> {
    let mut rest: Vec<String> = args.collect();
    let requested_json = take_json_flag(&mut rest);
    let allow_audit_only = take_flag(&mut rest, "--allow-audit-only");
    let policy_file = take_option(&mut rest, "--file")
        .map_err(|error| usage_error(error.to_string()))?
        .map(PathBuf::from);
    if !rest.is_empty() {
        usage_bail!("usage: wayexpand policy check [--file PATH] [--allow-audit-only] [--json]");
    }
    let trusted_system_policy = policy_file.is_none();
    let report_path = policy_file
        .clone()
        .unwrap_or_else(|| PathBuf::from(wayexpand_core::ORGANIZATION_POLICY_PATH));
    let loaded_policy = match policy_file {
        Some(path) => fs::read_to_string(&path)
            .map_err(|error| {
                config_error(format!(
                    "could not read policy file {}: {error}",
                    path.display()
                ))
            })
            .and_then(|source| {
                wayexpand_core::parse_organization_policy(&source).map_err(|error| {
                    config_error(format!("invalid policy file {}: {error}", path.display()))
                })
            }),
        None => crate::doctor::policy::load_policy()
            .map_err(|error| config_error(format!("organization policy is invalid: {error}"))),
    };
    let policy = match loaded_policy {
        Ok(policy) => policy,
        Err(error) => {
            if requested_json {
                println!(
                    "{}",
                    serde_json::json!({
                        "schema_version": 1,
                        "command": "policy check",
                        "ok": false,
                        "exit_code": 3,
                        "trusted_system_policy": trusted_system_policy,
                        "path": report_path,
                        "findings": [{"control":"policy_file", "status":"fail", "reason": error.to_string()}],
                    })
                );
            }
            return Err(error);
        }
    };
    let report = crate::doctor::policy::effective_policy_report(&policy);
    let findings = policy_check_findings(&policy, &report, allow_audit_only);
    let failed = findings.iter().any(|finding| finding["status"] == "fail");
    let output = serde_json::json!({
        "schema_version": 1,
        "command": "policy check",
        "ok": !failed,
        "exit_code": if failed { 1 } else { 0 },
        "trusted_system_policy": trusted_system_policy,
        "path": report_path,
        "policy": report,
        "findings": findings,
    });
    if requested_json {
        println!("{output}");
    } else {
        println!(
            "Policy check: {} ({})",
            if failed { "FAIL" } else { "PASS" },
            output["policy"]["mode"].as_str().unwrap_or("unknown")
        );
        for finding in output["findings"].as_array().into_iter().flatten() {
            println!(
                "{}  {} — {}",
                finding["status"]
                    .as_str()
                    .unwrap_or("unknown")
                    .to_uppercase(),
                finding["control"].as_str().unwrap_or("policy"),
                finding["reason"].as_str().unwrap_or("")
            );
        }
    }
    if failed {
        bail!("policy check failed; inspect the control-level findings above");
    }
    Ok(())
}

fn policy_check_findings(
    policy: &OrganizationPolicy,
    report: &serde_json::Value,
    allow_audit_only: bool,
) -> Vec<serde_json::Value> {
    let mut findings = Vec::new();
    if !policy.safe_mode {
        findings.push(serde_json::json!({
            "control": "safe_mode",
            "status": if allow_audit_only {"warn"} else {"fail"},
            "reason": "safe_mode is false, so restriction controls are audit-only and are not enforced",
        }));
    }
    if let Some(controls) = report["controls"].as_object() {
        for (name, control) in controls {
            if control["status"] == "audit_only" {
                findings.push(serde_json::json!({
                    "control": name,
                    "status": if allow_audit_only {"warn"} else {"fail"},
                    "reason": format!("{name} is configured but cleared from the effective policy because safe_mode is false"),
                }));
            }
            if control["support"] == "unsupported" && control["status"] != "not_configured" {
                findings.push(serde_json::json!({
                    "control": name,
                    "status": "fail",
                    "reason": format!("{name} is configured but this build cannot provide the required capability"),
                }));
            }
        }
    }
    if findings.is_empty() {
        findings.push(serde_json::json!({"control":"policy","status":"pass","reason":"configured restrictions are enforced; session-dependent controls still require runtime verification"}));
    }
    findings
}

pub(crate) fn certify_command(args: Args) -> Result<()> {
    let mut rest: Vec<String> = args.collect();
    let requested_json = take_json_flag(&mut rest);
    if !rest.is_empty() {
        usage_bail!("usage: wayexpand certify [--json]");
    }
    let certified = print_certification(requested_json)?;
    if !certified && !requested_json {
        bail!("certification is incomplete; see the reported unsupported or untested checks");
    }
    Ok(())
}

pub(crate) fn explain_backend_command(mut args: Args) -> Result<()> {
    if args.next().is_some() {
        usage_bail!("usage: wayexpand explain-backend");
    }
    print_backend_selection_explain();
    Ok(())
}

pub(crate) fn portal_command(mut args: Args) -> Result<()> {
    match args.next().as_deref() {
        Some("status") => {
            if args.next().is_some() {
                usage_bail!("usage: wayexpand portal status|reset");
            }
            let path = portal_token_path().context("cannot determine config directory")?;
            println!(
                "portal restoration token: {} ({})",
                if path.is_file() {
                    "present"
                } else {
                    "not present"
                },
                path.display()
            );
        }
        Some("reset") => {
            if args.next().is_some() {
                usage_bail!("usage: wayexpand portal status|reset");
            }
            let removed =
                reset_portal_token().context("removing the libei portal restoration token")?;
            println!(
                "{}",
                if removed {
                    "removed the stored portal restoration token"
                } else {
                    "no stored portal restoration token was present"
                }
            );
            println!("the next libei connection may ask for portal access again");
        }
        _ => usage_bail!("usage: wayexpand portal status|reset"),
    };
    Ok(())
}

/// `wayexpand explain`: ask the running daemon, which knows the focused
/// application, field sensitivity, composition, pause state, and output
/// route; without a daemon (or with `--offline`/`--app`), explain from the
/// configuration and organization policy alone.
pub(crate) fn explain_command(mut args: Args) -> Result<()> {
    const USAGE: &str = "usage: wayexpand explain <text> [--json] [--offline] [--app ID] [config]";
    let text = args.next().ok_or_else(|| usage_error(USAGE))?;
    let mut rest: Vec<String> = args.collect();
    let requested_json = take_json_flag(&mut rest);
    let offline_flag = rest.iter().position(|arg| arg == "--offline");
    let offline = offline_flag.is_some();
    if let Some(index) = offline_flag {
        rest.remove(index);
    }
    let app = take_option(&mut rest, "--app")?;
    if rest.len() > 1 {
        usage_bail!("{USAGE}");
    }
    if text.is_empty() || text.chars().any(char::is_control) {
        usage_bail!("the text to explain cannot be empty or contain control characters");
    }
    let config_path = rest.into_iter().next().map(PathBuf::from);

    let mut daemon_unreachable = None;
    if !offline && app.is_none() && config_path.is_none() {
        match control_operation(wayexpand_core::DaemonOperation::Status) {
            Ok(status) => match live_explain_build_gate(
                &status,
                crate::build_info::COMMIT,
                crate::build_info::VERSION,
            ) {
                None => match control_operation(wayexpand_core::DaemonOperation::Explain {
                    text: text.clone(),
                    json: requested_json,
                }) {
                    Ok(response) if !response.starts_with("unknown command") => {
                        print!("{response}");
                        return Ok(());
                    }
                    Ok(_) => {
                        daemon_unreachable =
                            Some("the running daemon is too old to explain matches".to_owned())
                    }
                    Err(error) => daemon_unreachable = Some(format!("not reachable ({error})")),
                },
                Some(reason) => daemon_unreachable = Some(reason.to_owned()),
            },
            Err(error) => daemon_unreachable = Some(format!("not reachable ({error})")),
        }
    }

    let path = config_path.unwrap_or_else(default_config_path);
    let config = Config::load(&path).map_err(|error| config_load_error(&path, error))?;
    let policy = load_policy()
        .map_err(|error| config_error(format!("organization policy is invalid: {error}")))?;
    let mut engine = ExpansionEngine::new(config).map_err(|error| {
        config_error(format!("configuration invalid: {}", error.safe_summary()))
    })?;
    engine
        .apply_administrator_policy(&policy)
        .map_err(|error| {
            config_error(format!("configuration invalid: {}", error.safe_summary()))
        })?;
    if let Some(app) = &app {
        engine.process(InputEvent::WindowChanged(Some(
            wayexpand_core::WindowContext {
                app_id: Some(app.clone()),
                title: None,
                instance_id: None,
            },
        )));
    }
    let selection = wayexpand_backend_selection::auto_select(None, None).ok();
    let backend = selection
        .as_ref()
        .map(|selection| {
            wayexpand_core::policy_backend_name(selection.pair.source(), selection.pair.backend())
        })
        .unwrap_or("none");
    let mut explanation = engine.explain(&text, backend);
    match daemon_unreachable {
        Some(reason) => explanation.push(
            "daemon",
            wayexpand_core::CheckStatus::Fail,
            format!("{reason}; live session state is unavailable for verification"),
        ),
        None => explanation.push(
            "daemon",
            wayexpand_core::CheckStatus::Info,
            "offline explanation from the configuration; live focus, field, and output state \
             are not included",
        ),
    }
    if requested_json {
        let suppressed_by = explanation.suppressed_by().map(|check| check.name);
        println!(
            "{}",
            serde_json::json!({
                "would_expand": suppressed_by.is_none(),
                "suppressed_by": suppressed_by,
                "typed": explanation.typed,
                "snippet": explanation.snippet,
                "checks": explanation.checks,
                "offline": true,
            })
        );
    } else {
        print!("{}", explanation.render_text());
    }
    Ok(())
}

/// Live explanations depend on safety decisions made by the daemon. Never
/// present an older or unidentifiable daemon's answer as authoritative: its
/// route capabilities or form safeguards may differ from this CLI build.
pub(crate) fn live_explain_build_gate(
    status_response: &str,
    cli_commit: &str,
    cli_version: &str,
) -> Option<&'static str> {
    let status = wayexpand_core::DaemonStatus::parse(status_response);
    if status.status_schema() != Some(CONTROL_STATUS_SCHEMA) {
        return Some(
            "the running daemon's status protocol differs from this CLI; use the active installation's CLI to assess compatibility before deciding whether a restart is needed",
        );
    }
    let daemon_commit = status.field("daemon_commit");
    let daemon_version = status.field("daemon_version");
    let commit_matches = cli_commit != "unknown"
        && daemon_commit.is_some_and(|commit| commit != "unknown" && commit == cli_commit);
    let build_identity_unverified = cli_version.contains(".dirty-unknown")
        || daemon_version.is_some_and(|version| version.contains(".dirty-unknown"));
    let build_matches = !build_identity_unverified
        && daemon_version.map_or_else(
            || !cli_version.contains(".dirty.") && commit_matches,
            |version| commit_matches && version == cli_version,
        );
    if build_matches {
        None
    } else if cli_commit == "unknown"
        || cli_version.contains(".dirty-unknown")
        || daemon_version.map_or_else(
            || {
                cli_commit == "unknown"
                    || daemon_commit.is_none_or(|commit| commit == "unknown")
                    || (cli_version.contains(".dirty.") && daemon_commit == Some(cli_commit))
            },
            |version| {
                version == "unknown"
                    || version.contains(".dirty-unknown")
                    || daemon_commit.is_none_or(|c| c == "unknown")
            },
        )
    {
        Some(
            "the running daemon build cannot be verified; use the active installation's CLI to assess compatibility before deciding whether a restart is needed",
        )
    } else {
        Some(
            "the running daemon differs from this CLI; verify this CLI belongs to the active installation before deciding whether a restart is needed",
        )
    }
}

#[cfg(test)]
mod policy_check_tests {
    use super::{
        ensure_setup_configuration, evdev_companion_requested, optional_companion_setup_options,
        policy_check_findings, setup_backend_label, setup_backend_policy_allowed,
        setup_can_apply_without_prompt, setup_manual_copy_allowed, setup_plan_actions,
        setup_should_stop_for_no_automatic_route, setup_should_verify_insertion,
        setup_test_trigger, should_offer_optional_evdev_prompt,
    };
    use wayexpand_core::{Config, OrganizationPolicy};

    #[test]
    fn concise_setup_route_labels_describe_capabilities_not_protocol_names() {
        assert_eq!(setup_backend_label("ibus"), "Desktop keyboard integration");
        assert_eq!(
            setup_backend_label("input-method"),
            "Desktop-controlled typing (experimental)"
        );
        assert!(!setup_backend_label("ibus").contains("IBus"));
        assert!(!setup_backend_label("input-method").contains("compositor"));
    }

    #[test]
    fn raw_setup_policy_uses_the_resolved_output_on_unknown_compositors() {
        use wayexpand_backend_selection::{Capabilities, Compositor};

        let capabilities = Capabilities {
            compositor: Compositor::Unknown,
            has_virtual_keyboard: true,
            ..Capabilities::default()
        };
        let wlroots_allowed = OrganizationPolicy {
            safe_mode: true,
            allowed_backends: vec!["wlroots".into()],
            ..OrganizationPolicy::default()
        };
        let libei_only = OrganizationPolicy {
            safe_mode: true,
            allowed_backends: vec!["libei".into()],
            ..OrganizationPolicy::default()
        };

        assert!(setup_backend_policy_allowed(
            &wlroots_allowed,
            "evdev",
            &capabilities
        ));
        assert!(!setup_backend_policy_allowed(
            &libei_only,
            "evdev",
            &capabilities
        ));
    }

    #[test]
    fn cli_setup_seeds_a_missing_config_and_preserves_an_existing_library() {
        use std::os::unix::fs::PermissionsExt;
        let directory = std::env::temp_dir().join(format!(
            "wayexpand-cli-starter-config-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.join("expansions.toml");

        ensure_setup_configuration(&path).unwrap();
        let seeded = Config::load(&path).unwrap();
        assert!(seeded.expansion.iter().any(|item| {
            item.answers_to(";;hello") && item.replacement == "Hello from Wayland!"
        }));
        assert!(seeded.expansion.iter().any(|item| item.answers_to(":sig")));

        let custom =
            Config::parse("[[expansion]]\ntrigger = ';mine'\nreplacement = 'My library'\n")
                .unwrap();
        custom.save_atomic(&path).unwrap();
        ensure_setup_configuration(&path).unwrap();
        let preserved = Config::load(&path).unwrap();
        assert_eq!(preserved.expansion.len(), 1);
        assert_eq!(preserved.expansion[0].trigger, ";mine");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn read_only_ibus_setup_plan_discloses_possible_shared_registration_authorization() {
        let actions = setup_plan_actions("ibus", false, false, false, false, false);
        assert!(actions
            .iter()
            .any(|action| { action.contains("shared-manifest safety") }));
        assert!(actions.iter().any(|action| {
            action.contains("user-scoped shared registration")
                && action.contains("administrator authorization")
        }));

        let explicitly_authorized = setup_plan_actions("ibus", true, false, true, false, false);
        assert!(explicitly_authorized
            .iter()
            .any(|action| action.contains("explicitly authorized system-integration repair")));
    }

    #[test]
    fn setup_does_not_apply_a_plan_on_closed_noninteractive_stdin() {
        assert!(!setup_can_apply_without_prompt(false, false, false));
        assert!(setup_can_apply_without_prompt(false, true, false));
        assert!(setup_can_apply_without_prompt(true, false, false));
        assert!(setup_can_apply_without_prompt(false, false, true));
    }

    #[test]
    fn setup_without_a_route_explains_copy_fallback_instead_of_reading_closed_stdin() {
        assert!(setup_should_stop_for_no_automatic_route(
            "unavailable",
            None,
            false,
            false,
            false,
            false,
        ));
        assert!(!setup_should_stop_for_no_automatic_route(
            "unavailable",
            None,
            false,
            false,
            false,
            true,
        ));
        assert!(!setup_should_stop_for_no_automatic_route(
            "unavailable",
            None,
            true,
            false,
            false,
            false,
        ));
        assert!(!setup_should_stop_for_no_automatic_route(
            "unavailable",
            None,
            false,
            true,
            false,
            false,
        ));
        assert!(!setup_should_stop_for_no_automatic_route(
            "ibus", None, false, false, false, false,
        ));
        assert!(!setup_should_stop_for_no_automatic_route(
            "unavailable",
            Some("ibus"),
            false,
            false,
            false,
            false,
        ));
    }

    #[test]
    fn setup_copy_fallback_matches_the_effective_picker_policy() {
        let user = OrganizationPolicy::default();
        assert!(setup_manual_copy_allowed(
            &user,
            &OrganizationPolicy::default()
        ));

        let managed = OrganizationPolicy {
            safe_mode: true,
            require_verified_insert_target: true,
            ..OrganizationPolicy::default()
        };
        assert!(!setup_manual_copy_allowed(&user, &managed));

        let restricted_user = OrganizationPolicy {
            safe_mode: true,
            require_verified_insert_target: true,
            ..OrganizationPolicy::default()
        };
        assert!(!setup_manual_copy_allowed(
            &restricted_user,
            &OrganizationPolicy::default()
        ));
    }

    #[test]
    fn setup_only_selects_the_known_safe_tutorial_for_optional_testing() {
        let config = Config::parse(
            r#"[[expansion]]
trigger = ";custom"
replacement = "custom"

[[expansion]]
trigger = ";;hello"
replacement = "Hello from Wayland!"
"#,
        )
        .unwrap();
        assert_eq!(setup_test_trigger(&config).as_deref(), Some(";;hello"));
    }

    #[test]
    fn setup_does_not_select_a_word_boundary_tutorial_for_an_immediate_test() {
        let config = Config::parse(
            r#"[[expansion]]
trigger = ";hello"
replacement = "WayExpand is working!"
tags = ["tutorial"]
match_mode = "word-boundary"
"#,
        )
        .unwrap();

        assert_eq!(setup_test_trigger(&config), None);
    }

    #[test]
    fn setup_never_uses_an_arbitrary_static_snippet_for_its_test() {
        let config = Config::parse(
            r#"[[expansion]]
trigger = ";;hello"
replacement = "Hello {{field:name}}"

[[expansion]]
trigger = ";custom"
replacement = "safe static test"
"#,
        )
        .unwrap();
        assert_eq!(setup_test_trigger(&config), None);
    }

    #[test]
    fn setup_does_not_require_a_test_snippet_to_configure_a_route() {
        let config = Config::parse(
            r#"[[expansion]]
trigger = ";custom"
replacement = "custom"
"#,
        )
        .unwrap();
        assert_eq!(setup_test_trigger(&config), None);
        assert!(!setup_should_verify_insertion(false, true, false));
    }

    #[test]
    fn unattended_setup_never_claims_a_real_insertion_test() {
        assert!(!setup_should_verify_insertion(true, false, true));
        assert!(!setup_should_verify_insertion(true, true, true));
        assert!(setup_should_verify_insertion(false, true, true));
        assert!(!setup_should_verify_insertion(false, false, true));
    }

    #[test]
    fn optional_companion_does_not_inherit_or_require_insertion_verification() {
        let options = optional_companion_setup_options(false, true, false, true, false);
        assert!(!options.real_insertion_verified);
        assert!(!options.verify_insertion);
        assert!(options.evdev_apps);
    }

    #[test]
    fn explicit_unattended_companion_setup_is_configured_without_insertion_verification() {
        assert!(!should_offer_optional_evdev_prompt(true, false, true));
        assert!(evdev_companion_requested(true, false, true, false));
        let options = optional_companion_setup_options(true, true, true, false, false);
        assert!(options.terminals);
        assert!(!options.verify_insertion);
        assert!(!options.real_insertion_verified);
    }

    #[test]
    fn optional_companion_prompt_requires_a_verified_core_route() {
        assert!(!should_offer_optional_evdev_prompt(false, false, false));
        assert!(should_offer_optional_evdev_prompt(false, true, false));
        assert!(!should_offer_optional_evdev_prompt(false, true, true));
        assert!(!evdev_companion_requested(false, false, false, true));
        assert!(evdev_companion_requested(false, true, false, true));
    }

    #[test]
    fn setup_has_no_test_trigger_for_empty_disabled_or_command_only_configs() {
        let empty = Config::parse("").unwrap();
        assert_eq!(setup_test_trigger(&empty), None);

        let disabled = Config::parse(
            r#"[[expansion]]
trigger = ";disabled"
replacement = "value"
enabled = false
"#,
        )
        .unwrap();
        assert_eq!(setup_test_trigger(&disabled), None);

        let command_only = Config::parse(
            r#"[[expansion]]
trigger = ";action"
replacement = "value"
[expansion.command]
program = "/usr/bin/true"
"#,
        )
        .unwrap();
        assert_eq!(setup_test_trigger(&command_only), None);

        let template_only = Config::parse(
            r#"[[expansion]]
trigger = ";template"
replacement = "value: {{field:value}}"
"#,
        )
        .unwrap();
        assert_eq!(setup_test_trigger(&template_only), None);
    }

    #[test]
    fn policy_check_explains_audit_only_controls_and_can_allow_them_explicitly() {
        let policy = OrganizationPolicy {
            safe_mode: false,
            disable_commands: true,
            ..OrganizationPolicy::default()
        };
        let report = crate::doctor::policy::effective_policy_report(&policy);
        let findings = policy_check_findings(&policy, &report, false);
        assert!(findings.iter().any(|finding| {
            finding["control"] == "disable_commands"
                && finding["status"] == "fail"
                && finding["reason"]
                    .as_str()
                    .unwrap()
                    .contains("safe_mode is false")
        }));
        let allowed = policy_check_findings(&policy, &report, true);
        assert!(allowed.iter().all(|finding| finding["status"] != "fail"));
    }

    #[test]
    fn policy_check_fails_known_unsupported_controls_even_in_audit_mode() {
        let policy = OrganizationPolicy {
            safe_mode: true,
            require_composition_aware: true,
            ..OrganizationPolicy::default()
        };
        let report = crate::doctor::policy::effective_policy_report(&policy);
        let findings = policy_check_findings(&policy, &report, true);
        assert!(findings.iter().any(|finding| {
            finding["control"] == "require_composition_aware" && finding["status"] == "fail"
        }));
    }
}

#[cfg(test)]
mod existing_route_tests {
    use super::existing_setup_backend_with;
    use wayexpand_backend_selection::{Capabilities, Compositor};
    use wayexpand_core::{OrganizationPolicy, CONTROL_STATUS_SCHEMA};

    #[test]
    fn scoped_evdev_beside_selected_ibus_is_repaired_as_the_ibus_route() {
        let policy = OrganizationPolicy::default();
        let capabilities = Capabilities::default();
        let scoped = format!(
            "status_schema={CONTROL_STATUS_SCHEMA}\nsource=evdev\nterminal_apps_only=true\n"
        );
        let global = format!("status_schema={CONTROL_STATUS_SCHEMA}\nsource=evdev\n");
        assert_eq!(
            existing_setup_backend_with(&scoped, &policy, &capabilities, || true),
            Some("ibus")
        );
        // A scoped evdev route set up without IBus stays the evdev route.
        assert_eq!(
            existing_setup_backend_with(&scoped, &policy, &capabilities, || false),
            Some("evdev")
        );
        // IBus is only consulted for an app-scoped daemon.
        assert_eq!(
            existing_setup_backend_with(&global, &policy, &capabilities, || unreachable!()),
            Some("evdev")
        );
    }

    #[test]
    fn existing_evdev_route_is_preserved_using_its_resolved_output_policy() {
        let status = format!("status_schema={CONTROL_STATUS_SCHEMA}\nsource=evdev\n");
        let capabilities = Capabilities {
            compositor: Compositor::Unknown,
            has_virtual_keyboard: true,
            ..Capabilities::default()
        };
        let wlroots_only = OrganizationPolicy {
            safe_mode: true,
            allowed_backends: vec!["wlroots".into()],
            ..OrganizationPolicy::default()
        };
        let libei_only = OrganizationPolicy {
            safe_mode: true,
            allowed_backends: vec!["libei".into()],
            ..OrganizationPolicy::default()
        };

        assert_eq!(
            existing_setup_backend_with(&status, &wlroots_only, &capabilities, || unreachable!()),
            Some("evdev")
        );
        assert_eq!(
            existing_setup_backend_with(&status, &libei_only, &capabilities, || unreachable!()),
            None
        );
    }
}
