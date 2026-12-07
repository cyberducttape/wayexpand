//! Guided setup: compatibility-mode selection, policy gates, backend configuration, and user-service enablement.

use crate::*;
use std::process::{Command, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};
use wayexpand_process_supervisor::{configure_process_group, ChildSupervisor};

const DEFAULT_SETUP_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

fn setup_command_timeout(program: &str, arguments: &[&str]) -> Duration {
    let joined = arguments.join(" ");
    if program == "systemctl"
        && (joined.contains(" is-active ")
            || joined.starts_with("--user is-active")
            || joined.contains(" is-enabled "))
    {
        Duration::from_secs(5)
    } else if (program == "systemctl" && joined.contains(" restart "))
        || (program == "ibus" && (joined == "restart" || joined == "exit"))
    {
        Duration::from_secs(60)
    } else if program == "systemctl"
        && (joined.contains("daemon-reload") || joined.contains("enable"))
    {
        Duration::from_secs(20)
    } else if program == "pkexec" {
        // Waits for a person to notice the desktop prompt and type a
        // password; 30 seconds made the IBus system integration fail before
        // most people could answer.
        Duration::from_secs(300)
    } else {
        DEFAULT_SETUP_COMMAND_TIMEOUT
    }
}

pub(crate) fn run_setup_command(program: &str, arguments: &[&str]) -> Result<ExitStatus> {
    run_setup_command_with_env(program, arguments, &[])
}

pub(crate) fn run_setup_command_with_env(
    program: &str,
    arguments: &[&str],
    environment: &[(&str, &str)],
) -> Result<ExitStatus> {
    let timeout = setup_command_timeout(program, arguments);
    let mut command = Command::new(program);
    command.args(arguments).envs(environment.iter().copied());
    configure_process_group(&mut command);
    let child = command
        .spawn()
        .map_err(|error| anyhow::anyhow!("could not start {program}: {error}"))?;
    let mut supervisor = ChildSupervisor::new(child);
    let deadline = Instant::now() + timeout;
    loop {
        match supervisor.has_exited() {
            Ok(true) => {
                supervisor.kill_group();
                return supervisor
                    .reap()
                    .map_err(|error| anyhow::anyhow!("could not reap {program}: {error}"));
            }
            Ok(false) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(25));
            }
            Ok(false) => {
                supervisor.kill_group();
                let cleanup = supervisor.reap();
                bail!(
                    "{program} {} timed out after {} seconds; process-group cleanup {}",
                    arguments.join(" "),
                    timeout.as_secs(),
                    if cleanup.is_ok() {
                        "completed"
                    } else {
                        "failed"
                    }
                );
            }
            Err(error) => {
                supervisor.kill_group();
                let cleanup = supervisor.reap();
                bail!(
                    "could not monitor {program} {} ({error}); process-group cleanup {}",
                    arguments.join(" "),
                    if cleanup.is_ok() {
                        "completed"
                    } else {
                        "failed"
                    }
                );
            }
        }
    }
}

pub(crate) struct SetupRecommendation {
    pub(crate) backend: String,
    pub(crate) label: String,
    pub(crate) detail: String,
}

pub(crate) fn recommended_setup_backend(
    capabilities: &wayexpand_backend_selection::Capabilities,
    policy: &OrganizationPolicy,
) -> SetupRecommendation {
    // Setup can install the component and refresh IBus, so an installable
    // engine is enough to offer IBus as the setup route. Live registration
    // remains a separate readiness check.
    recommended_setup_backend_with_ibus(capabilities, wayexpand_backend_ibus::readiness(), policy)
}

pub(crate) fn recommended_setup_backend_with_ibus(
    capabilities: &wayexpand_backend_selection::Capabilities,
    ibus: impl Into<wayexpand_backend_selection::IbusReadiness>,
    policy: &OrganizationPolicy,
) -> SetupRecommendation {
    match recommended_route(capabilities, ibus, |route| {
        route_allowed_by_policy(policy, route)
    }) {
        Some(route) => {
            let contract = route.contract();
            SetupRecommendation {
                backend: contract.setup_backend.clone(),
                label: contract.label.clone(),
                detail: contract.setup_detail.clone(),
            }
        }
        None => SetupRecommendation {
            backend: "unavailable".into(),
            label: "No safe automatic path".into(),
            detail:
                "setup will not enable an experimental or globally observing path automatically"
                    .into(),
        },
    }
}

pub(crate) fn setup_backend_for_mode(
    mode: &str,
    capabilities: &wayexpand_backend_selection::Capabilities,
    policy: &OrganizationPolicy,
) -> Result<String> {
    setup_backend_for_mode_with_layout_fallback(
        mode,
        capabilities,
        policy,
        wayexpand_backend_selection::configured_xkb_fallback_requested(),
    )
}

pub(crate) fn setup_backend_for_mode_with_layout_fallback(
    mode: &str,
    capabilities: &wayexpand_backend_selection::Capabilities,
    policy: &OrganizationPolicy,
    configured_layout_fallback: bool,
) -> Result<String> {
    match mode {
        "recommended" => Ok(recommended_setup_backend(capabilities, policy).backend),
        "maximum" => {
            if !capabilities.has_dev_input {
                bail!("Maximum compatibility requires a readable /dev/input keyboard")
            }
            if !wayexpand_backend_selection::raw_evdev_layout_available(
                capabilities.compositor,
                configured_layout_fallback,
            ) {
                bail!(
                    "Maximum compatibility (raw evdev capture) is unavailable on {}: WayExpand has no live keyboard layout source; configure an explicit single-layout XKB fallback to use this route",
                    capabilities.compositor.name()
                )
            }
            // The wlroots virtual keyboard and X11's XTEST need no portal.
            let virtual_keyboard_output = matches!(
                wayexpand_backend_selection::default_evdev_output(capabilities),
                wayexpand_backend_selection::InjectorBackend::Wlroots
                    | wayexpand_backend_selection::InjectorBackend::Xtest
            );
            if !virtual_keyboard_output
                && !capabilities.has_direct_libei_socket
                && !libei_portal_candidate()
            {
                bail!(
                    "Maximum compatibility needs a direct EIS socket, a desktop provider candidate, the wlroots virtual keyboard (Sway, Hyprland) or an X11 session; a candidate is not proof that the portal is installed, available, or authorized"
                )
            }
            let output = wayexpand_backend_selection::default_evdev_output(capabilities);
            if !wayexpand_backend_selection::evdev_setup_allowed_with_output(policy, output.name())
            {
                bail!("Maximum compatibility is disallowed by organization policy (it needs its output backend allowed)")
            }
            Ok("evdev".into())
        }
        "experimental" => {
            if !capabilities.has_input_method_v2 {
                if capabilities.compositor == wayexpand_backend_selection::Compositor::Wayfire {
                    bail!(
                        "Experimental mode requires input-method-v2, which Wayfire turns off by default: add `enable_input_method_v2 = true` under [workarounds] in wayfire.ini and restart Wayfire"
                    )
                }
                bail!(
                    "Experimental mode requires an available input-method-v2 compositor interface"
                )
            }
            if !wayexpand_backend_selection::setup_backend_allowed_in(
                policy,
                "input-method",
                capabilities.compositor,
                capabilities.has_direct_libei_socket,
            ) {
                let pass_through = wayexpand_backend_selection::input_method_pass_through_backend(
                    capabilities.compositor,
                    capabilities.has_direct_libei_socket,
                );
                bail!("Experimental input-method-v2 mode is disallowed by organization policy (it needs input-method-v2 and its key pass-through backend, {pass_through:?}, allowed)")
            }
            let plan = wayexpand_backend_selection::plan_routes(capabilities, false, |route| {
                route.id == "input-method-v2"
                    && wayexpand_backend_selection::route_allowed_by_policy_in(
                        policy,
                        route,
                        capabilities.compositor,
                        capabilities.has_direct_libei_socket,
                    )
            });
            let Some(route) = plan
                .routes
                .iter()
                .find(|route| route.contract.id == "input-method-v2")
            else {
                bail!("input-method-v2 route is missing from the backend catalog")
            };
            if !matches!(
                route.standing,
                wayexpand_backend_selection::RouteStanding::Available
                    | wayexpand_backend_selection::RouteStanding::Recommended
                    | wayexpand_backend_selection::RouteStanding::RequiresConsent
            ) {
                bail!(
                    "Experimental mode is unavailable for this compositor: {}",
                    route.reason
                )
            }
            Ok("input-method".into())
        }
        other => bail!(
            "unknown compatibility mode {other:?}; choose recommended, maximum, or experimental"
        ),
    }
}

pub(crate) fn libei_portal_candidate() -> bool {
    if wayexpand_core::direct_libei_socket_discovered() {
        return false;
    }
    // This is a discovery hint only. It allows an explicit setup flow to
    // proceed to the authorization step; it must never be treated as EIS
    // availability, connection, or injection readiness.
    std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_ascii_lowercase()
        .split(':')
        .any(|desktop| desktop.contains("kde") || desktop.contains("gnome"))
}

pub(crate) fn prompt_mode_choice(
    capabilities: &wayexpand_backend_selection::Capabilities,
    policy: &OrganizationPolicy,
) -> Result<String> {
    println!("Compatibility modes");
    println!("  recommended   safest detected path; run doctor/certify for verification");
    println!("  maximum       explicit evdev fallback; wider application coverage with global-input and privacy tradeoffs");
    println!("  experimental  protocol paths whose key pass-through is not certified");
    print!("Choose a mode [recommended/maximum/experimental/q]: ");
    io::stdout().flush()?;
    let mut choice = String::new();
    io::stdin().read_line(&mut choice)?;
    let choice = choice.trim().to_ascii_lowercase();
    match choice.as_str() {
        "recommended" | "maximum" | "experimental" => {
            setup_backend_for_mode(choice.as_str(), capabilities, policy)
        }
        _ => bail!("setup cancelled; choose recommended, maximum, or experimental"),
    }
}

/// Every change setup makes happens under `lock`, which the caller took
/// before its first change and holds until setup ends.
pub(crate) fn configure_setup_backend(
    _lock: &crate::setup_transaction::SetupLock,
    backend: &str,
    options: crate::setup_ibus::IbusSetupOptions,
    test_trigger: Option<&str>,
) -> Result<()> {
    if options.terminals && backend != "ibus" {
        bail!("--terminals only applies beside the IBus route (`--backend ibus`)");
    }
    if options.evdev_apps && !matches!(backend, "ibus" | "evdev") {
        bail!("--evdev-apps requires an IBus or evdev route");
    }
    match backend {
        "ibus" => return crate::setup_ibus::configure_ibus(options, test_trigger),
        "input-method" => {
            println!("Input Method v2 setup: protocol discovery does not establish portal availability, authorization, EIS connection, or verified injection.");
            if libei_portal_candidate() {
                println!("A desktop portal may request authorization when the service connects.");
            }
            start_route_service(
                "wayexpand-input-method.service",
                "input-method",
                test_trigger,
                options.verify_insertion,
                None,
            )?
        }
        "evdev" => {
            println!("Compatibility mode: Maximum");
            println!("Advantage: global keyboard capture can reach applications that do not use a supported input method.");
            println!("Limitations:");
            println!("  - Requires access to keyboard event devices and observes keyboard input globally.");
            println!(
                "  - Cannot reliably identify password fields or verify text before replacing it."
            );
            println!("  - libei may request desktop portal authorization. A KDE/GNOME desktop name only identifies a possible provider; it does not prove the portal is available or authorized.");
            println!("Recommended for operators who understand and accept these limitations.");
            if options.evdev_apps {
                println!("The requested browser scope limits matching by tracked application ID, not by individual browser field.");
            }
            println!("Automatic replacement requires an explicitly enabled compatibility mode (tracked-focus or untracked-focus under [settings]).");
            // The unit is inert without the consent marker, and systemd
            // reports a failed condition as a successful start. Setup does
            // not create the marker: that would let a scripted rollout opt a
            // fleet into raw capture.
            let marker = evdev_consent_marker()
                .context("cannot locate the evdev consent marker: HOME is not set")?;
            if !marker.exists() {
                bail!(
                    "wayexpand-evdev.service only starts after you accept that it captures password fields.\n\
                     Review docs/BACKENDS_SENSITIVE_FIELDS.md, then create the consent marker and rerun setup:\n  \
                     install -d -m 0700 {}\n  install -m 0600 /dev/null {}",
                    marker.parent().unwrap_or(&marker).display(),
                    marker.display()
                );
            }
            if options.evdev_apps {
                crate::setup_ibus::configure_evdev_apps_only(
                    test_trigger,
                    options.verify_insertion,
                )?;
                return Ok(());
            } else {
                start_route_service(
                    "wayexpand-evdev.service",
                    "evdev",
                    test_trigger,
                    options.verify_insertion,
                    None,
                )?;
            }
        }
        "evdev-uinput" => {
            println!("Advanced route: evdev capture with Linux uinput output.");
            println!("Raw keyboard capture is global and cannot identify password fields. Output is never retried after a possibly partial write.");
            let capabilities = wayexpand_backend_selection::probe_capabilities();
            anyhow::ensure!(
                capabilities.has_dev_input,
                "uinput setup needs a readable physical keyboard; no changes were made"
            );
            anyhow::ensure!(
                capabilities.has_uinput,
                "uinput setup needs writable /dev/uinput; no changes were made"
            );
            anyhow::ensure!(capabilities.has_keyboard_layout_provider || wayexpand_backend_selection::configured_xkb_fallback_requested(), "uinput setup needs a live keyboard layout or an explicitly configured static XKB layout; no changes were made");
            let marker = evdev_consent_marker()
                .context("cannot locate the evdev consent marker: HOME is not set")?;
            anyhow::ensure!(marker.exists(), "uinput requires explicit consent to global raw-keyboard capture. Review docs/BACKENDS_SENSITIVE_FIELDS.md and create the consent marker before retrying.");
            let policy = crate::doctor::policy::load_policy()?;
            anyhow::ensure!(
                wayexpand_backend_selection::evdev_setup_allowed_with_output(&policy, "uinput"),
                "uinput output is disallowed by organization policy"
            );
            start_route_service(
                "wayexpand-evdev.service",
                "evdev",
                test_trigger,
                options.verify_insertion,
                Some("uinput"),
            )?;
        }
        _ => bail!(
            "unknown setup backend {backend:?}; choose ibus, input-method, evdev, or evdev-uinput"
        ),
    }
    Ok(())
}

/// A route trial commits only after the real desktop test reports an exact,
/// user-confirmed insertion. Keeping this gate injectable makes its outcome
/// contract testable without a compositor session.
pub(crate) fn verify_route_trial(
    trigger: &str,
    verify: impl FnOnce(&str) -> Result<crate::commands::debug::DesktopTestResult>,
) -> Result<()> {
    match verify(trigger)? {
        crate::commands::debug::DesktopTestResult::Verified => Ok(()),
        crate::commands::debug::DesktopTestResult::NotTested
        | crate::commands::debug::DesktopTestResult::Failed
        | crate::commands::debug::DesktopTestResult::AwaitingReview => {
            bail!("WX-SETUP-TEST-002: first-run insertion was not verified")
        }
    }
}

/// The marker `wayexpand-evdev.service` requires through
/// `ConditionPathExists=%h/.config/...`. systemd expands `%h` to the home
/// directory regardless of `XDG_CONFIG_HOME`, so this path does too.
/// Where older installers looked for the marker when
/// `XDG_CONFIG_HOME` was customized. The unit never read it; diagnostics use
/// it only to tell the user where to move their consent.
pub(crate) fn legacy_evdev_consent_marker() -> Option<PathBuf> {
    env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(|config| PathBuf::from(config).join("wayexpand/evdev-sensitive-fields-ack"))
}

/// The one evdev consent-marker location shared by setup, doctor, the GUI,
/// the installers and the unit's `ConditionPathExists`. It is fixed under
/// `$HOME/.config` because systemd evaluates unit conditions before any
/// `XDG_CONFIG_HOME` environment applies.
pub(crate) fn evdev_consent_marker() -> Option<PathBuf> {
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".config/wayexpand/evdev-sensitive-fields-ack"))
}

/// Refuse early, before changing anything, when `service` is not installed.
fn ensure_user_service_installed(service: &str) -> Result<()> {
    // `systemctl cat` prints the whole unit; only its exit status matters.
    let (installed, _) =
        crate::setup_ibus::command_output_with_status("systemctl", &["--user", "cat", service])
            .ok_or_else(|| {
                anyhow::anyhow!(
            "could not check user service {service}: systemctl did not respond within 5 seconds"
        )
            })?;
    if !installed.success() {
        bail!("user service {service} is not installed; run the WayExpand installer first")
    }
    Ok(())
}

fn reload_user_units(service: &str) -> Result<()> {
    if !run_setup_command("systemctl", &["--user", "daemon-reload"])?.success() {
        bail!("systemd could not apply {service}; no further setup actions were taken")
    }
    Ok(())
}

fn enable_installed_service(service: &str) -> Result<()> {
    // Do not start the unit here. The setup callers restart it after all
    // session environment and drop-in changes have been applied. Using
    // `enable --now` would briefly start a fresh unit, then immediately
    // restart it; portal-backed routes can prompt during that discarded
    // startup and make readiness appear flaky.
    if !run_setup_command("systemctl", &["--user", "enable", service])?.success() {
        bail!("systemd could not apply {service}; no further setup actions were taken")
    }
    Ok(())
}

fn print_enabled(service: &str) {
    println!("Enabled {service}.");
    println!("Run `wayexpand status` and `wayexpand doctor` to verify the live integration.");
}

pub(crate) fn enable_user_service(service: &str) -> Result<()> {
    ensure_user_service_installed(service)?;
    // The service must reach this session's display and compositor, which
    // setup's own probes used.
    crate::setup_service::sync_session_environment()?;
    reload_user_units(service)?;
    enable_installed_service(service)?;
    print_enabled(service);
    Ok(())
}

/// Enable `service`, restart it so it runs this build with the environment
/// just given to the manager, and wait until the daemon serves
/// `expected_source` with an output route. Every change is journaled first
/// (see `setup_transaction`), and a failure or cancellation reverses only
/// the changes that were made.
fn start_route_service(
    service: &str,
    expected_source: &str,
    test_trigger: Option<&str>,
    verify_insertion: bool,
    expected_backend: Option<&str>,
) -> Result<()> {
    use crate::setup_transaction::{
        snapshot_route_services, CommitOutcome, RouteJournal, RouteTransaction, ServedRoute, Step,
    };
    // Preflight: nothing up to RouteTransaction::begin changes anything, so
    // a failure here needs no rollback and interrupts no running service.
    let previous = snapshot_route_services()?;
    if previous.iter().filter(|state| state.active).count() > 1 {
        bail!("multiple WayExpand services are active, so setup cannot safely switch routes; run `wayexpand status` and stop the unintended unit first");
    }
    let mut previous_route = None;
    if previous.iter().any(|state| state.active) {
        let response = crate::doctor::status::read_daemon_status()
            .context("an existing WayExpand service is active but its pause state cannot be read; setup left it unchanged")?;
        let status = wayexpand_core::DaemonStatus::parse(&response);
        if status.bool_field("paused") != Some(false) {
            bail!("the active WayExpand route is paused or its pause state is unknown; setup left it unchanged. Run `wayexpand resume` if you want setup to switch routes");
        }
        previous_route = ServedRoute::from_status(&status);
    }
    let expected = expected_setup_route_with_backend(expected_source, expected_backend)?;
    ensure_user_service_installed(service)?;
    let environment = crate::setup_service::plan_session_environment()?;

    let mut transaction =
        RouteTransaction::begin(RouteJournal::new(service, previous, previous_route))?;
    let result = (|| {
        if let Some(plan) = &environment {
            transaction.record_environment(&plan.previous)?;
            crate::setup_service::apply_environment_plan(plan)?;
        }
        if service == "wayexpand-evdev.service" {
            let output_path = crate::setup_ibus::evdev_output_drop_in()
                .context("cannot locate the systemd user directory")?;
            let scope_path = crate::setup_ibus::terminal_drop_in()
                .context("cannot locate the systemd user directory")?;
            let output_contents =
                crate::setup_ibus::render_evdev_output_drop_in(expected_backend).into_bytes();
            transaction.record_managed_files(&[
                (output_path.clone(), Some(output_contents.clone())),
                (scope_path.clone(), None),
            ])?;
            crate::setup_transaction::write_managed_file(&output_path, &output_contents)?;
            // A global route must not inherit an older application-scope
            // restriction; the prior file is in the durable route journal.
            match std::fs::remove_file(scope_path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        reload_user_units(service)?;
        transaction.record(Step::TargetEnabled)?;
        enable_installed_service(service)?;
        transaction.record(Step::TargetRestarted)?;
        if !run_setup_command("systemctl", &["--user", "restart", service])?.success() {
            bail!("systemd could not restart {service}");
        }
        crate::setup_service::wait_for_route_ready(service, &expected)?;
        // The units conflict, so the old route stopped; it must not start
        // again at the next login either.
        let displaced = transaction
            .displaced_routes()
            .map(|state| (state.unit.clone(), state.unit_file_state.clone()))
            .collect::<Vec<_>>();
        if !displaced.is_empty() {
            transaction.record(Step::OthersDisabled)?;
            for (unit, unit_file_state) in &displaced {
                let mut arguments = vec!["--user", "disable"];
                if unit_file_state == "enabled-runtime" {
                    arguments.push("--runtime");
                }
                arguments.push(unit);
                if !run_setup_command("systemctl", &arguments)?.success() {
                    bail!("could not disable {unit}, so it would start again at the next login");
                }
                println!("Disabled {unit}: {service} replaces it.");
            }
        }
        if verify_insertion {
            let trigger = test_trigger.ok_or_else(|| {
                anyhow::anyhow!("no bundled harmless tutorial is available for the optional first-run insertion test; the previous route will be restored")
            })?;
            println!("The new route is ready. It will replace the previous route only after a real expansion is confirmed.");
            verify_route_trial(trigger, crate::commands::debug::setup_desktop_test)
                .context("restoring the previous route after an unverified setup trial")?;
        }
        Ok(())
    })();
    match result {
        Ok(()) => match transaction.commit() {
            CommitOutcome::Committed => {
                print_enabled(service);
                Ok(())
            }
            // Cancelled after the route became ready but before the commit:
            // the cancellation wins and everything is undone.
            CommitOutcome::Cancelled(transaction) => {
                roll_back_cancelled(transaction, anyhow::anyhow!("setup was cancelled"))
            }
            CommitOutcome::NotRecorded(transaction, error) => roll_back_cancelled(
                transaction,
                error.context("setup could not record that the switch completed"),
            ),
            CommitOutcome::DurabilityUncertain(error) => Err(error).context(
                "the committed setup record became visible, but storage could not confirm its durability; no rollback was attempted because recovery may already see the commit. Run `wayexpand setup --recover` before switching routes",
            ),
        },
        Err(original) => roll_back_cancelled(transaction, original),
    }
}

fn roll_back_cancelled(
    transaction: crate::setup_transaction::RouteTransaction,
    original: anyhow::Error,
) -> Result<()> {
    {
        match transaction.roll_back() {
            Ok(crate::setup_transaction::RollbackOutcome::NothingChanged) => Err(original),
            Ok(crate::setup_transaction::RollbackOutcome::Restored) => Err(original).context(
                "setup undid its changes: the previous WayExpand services and systemd user environment were restored",
            ),
            Err(rollback) => bail!("{original:#}; additionally, setup could not fully undo its changes: {rollback:#}. Inspect `systemctl --user status` before retrying"),
        }
    }
}

pub(crate) fn expected_setup_route(
    source: &str,
) -> Result<crate::setup_service::ExpectedSetupRoute> {
    expected_setup_route_with_backend(source, None)
}

pub(crate) fn expected_setup_route_with_backend(
    source: &str,
    expected_backend: Option<&str>,
) -> Result<crate::setup_service::ExpectedSetupRoute> {
    let capabilities = wayexpand_backend_selection::probe_capabilities();
    let injection = match source {
        "input-method" => "input-method-v2",
        "evdev" => expected_backend.unwrap_or_else(|| {
            wayexpand_backend_selection::default_evdev_output(&capabilities).name()
        }),
        _ => bail!("setup cannot resolve expected output for source {source:?}"),
    };
    let backend = wayexpand_backend_selection::injection_status_label(injection);
    // The uinput route is introduced by the stacked backend PR. Keep its
    // stable ID available here so this setup branch can be validated against
    // that route when the branches are integrated.
    let route_id = if source == "evdev" && backend == "uinput" {
        "evdev-uinput"
    } else {
        wayexpand_backend_selection::route_id_for(source, backend)
    };
    if route_id == "unknown" {
        bail!("setup could not resolve a catalog route for {source}/{backend}");
    }
    Ok(crate::setup_service::ExpectedSetupRoute {
        source: source.to_owned(),
        route_id: route_id.to_owned(),
        backend: backend.to_owned(),
        config_path: default_config_path(),
        build_commit: build_info::COMMIT.to_owned(),
        build_version: build_info::VERSION.to_owned(),
    })
}

#[cfg(test)]
mod timeout_tests {
    use super::{setup_command_timeout, verify_route_trial};
    use std::time::Duration;

    #[test]
    fn setup_deadlines_follow_operation_cost() {
        assert_eq!(
            setup_command_timeout("systemctl", &["--user", "is-active", "unit"]),
            Duration::from_secs(5)
        );
        assert_eq!(
            setup_command_timeout("systemctl", &["--user", "restart", "unit"]),
            Duration::from_secs(60)
        );
        assert_eq!(
            setup_command_timeout("systemctl", &["--user", "daemon-reload"]),
            Duration::from_secs(20)
        );
        assert_eq!(
            setup_command_timeout("unknown", &["operation"]),
            Duration::from_secs(30)
        );
        assert_eq!(
            setup_command_timeout("pkexec", &["/usr/bin/install", "-D"]),
            Duration::from_secs(300)
        );
    }

    #[test]
    fn setup_trial_commits_only_an_exactly_verified_result() {
        let mut received_trigger = None;
        verify_route_trial(";;hello", |trigger| {
            received_trigger = Some(trigger.to_owned());
            Ok(crate::commands::debug::DesktopTestResult::Verified)
        })
        .unwrap();
        assert_eq!(received_trigger.as_deref(), Some(";;hello"));

        for result in [
            crate::commands::debug::DesktopTestResult::NotTested,
            crate::commands::debug::DesktopTestResult::Failed,
            crate::commands::debug::DesktopTestResult::AwaitingReview,
        ] {
            let error = verify_route_trial(";;hello", |_| Ok(result)).unwrap_err();
            assert!(error.to_string().contains("WX-SETUP-TEST-002"));
        }
    }

    #[test]
    fn setup_trial_propagates_test_errors_without_treating_them_as_success() {
        let error = verify_route_trial(";;hello", |_| {
            Err(anyhow::anyhow!("synthetic desktop test failure"))
        })
        .unwrap_err();
        assert!(error.to_string().contains("synthetic desktop test failure"));
    }
}
