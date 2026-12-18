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
    let route_plan = wayexpand_backend_selection::plan_routes(capabilities, ibus, |route| {
        route_allowed_by_policy(policy, route)
    });
    match route_plan.routes.iter().find(|route| {
        matches!(
            route.standing,
            wayexpand_backend_selection::RouteStanding::Recommended
                | wayexpand_backend_selection::RouteStanding::RecommendedAfterAuthorization
        )
    }) {
        Some(route) => {
            let contract = route.contract;
            SetupRecommendation {
                backend: contract.setup_backend.clone(),
                label: contract.label.clone(),
                detail: if route.standing
                    == wayexpand_backend_selection::RouteStanding::RecommendedAfterAuthorization
                {
                    format!(
                        "{}; authorize typing when the desktop asks, raw keyboard capture will stay off, then test an expansion",
                        contract.setup_detail
                    )
                } else {
                    contract.setup_detail.clone()
                },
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
            if !capabilities.has_dev_input && !capabilities.dev_input_permission_required {
                if capabilities.dev_input_detection_incomplete {
                    bail!("WX-EVDEV-DEVICE-DETECTION-INCOMPLETE: WayExpand could not identify an inaccessible input device using keyboard or seat metadata. It will not recommend changing permissions from incomplete information. Check `/sys/class/input` and `/run/udev/data`, then run `wayexpand doctor` again.")
                }
                bail!("Maximum compatibility needs a detected, readable keyboard on this seat. WayExpand could not confirm one, so it will not recommend changing permissions yet. Check the keyboard and device-metadata diagnosis with `wayexpand doctor`.")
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
                    "Maximum compatibility needs a direct EIS socket, a desktop provider candidate, the wlroots virtual keyboard (Sway, Hyprland) or an X11 session; a candidate is not proof that the portal is installed, available, or authorized{}",
                    uinput_alternative(capabilities, policy)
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
                        "Experimental mode requires input-method-v2, which Wayfire turns off by default: run `wayexpand setup` in a terminal to add `enable_input_method_v2 = true` under [workarounds] in wayfire.ini, then restart Wayfire"
                    )
                }
                bail!(
                    "Experimental mode requires an available input-method-v2 compositor interface"
                )
            }
            if !wayexpand_backend_selection::setup_backend_allowed_in(
                policy,
                "input-method",
                capabilities,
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
                    | wayexpand_backend_selection::RouteStanding::RecommendedAfterAuthorization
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

/// What to add when maximum compatibility finds no output of its own but the
/// separate uinput route could type here. It is only named, never selected:
/// kernel-level output needs its own explicit choice.
pub(crate) fn uinput_alternative(
    capabilities: &wayexpand_backend_selection::Capabilities,
    policy: &OrganizationPolicy,
) -> &'static str {
    if capabilities.has_uinput
        && capabilities.uinput_seat_supported
        && capabilities.compositor != wayexpand_backend_selection::Compositor::Mir
        && wayexpand_backend_selection::evdev_setup_allowed_with_output(policy, "uinput")
    {
        ". This session can write /dev/uinput, so the experimental uinput route may work instead; choose it explicitly with `wayexpand setup --backend evdev-uinput --apply`"
    } else {
        ""
    }
}

pub(crate) fn libei_portal_candidate() -> bool {
    if wayexpand_core::direct_libei_socket_discovered() {
        return false;
    }
    // This is a discovery hint only. It allows an explicit setup flow to
    // proceed to the authorization step; it must never be treated as EIS
    // availability, connection, or injection readiness.
    matches!(
        wayexpand_core::DesktopName::current(),
        Some(wayexpand_core::DesktopName::KdePlasma | wayexpand_core::DesktopName::Gnome)
    )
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
            require_evdev_consent("wayexpand setup --backend evdev")?;
            let keyboard_access = wayexpand_backend_evdev::keyboard_access();
            // This route reads /dev/input, so partial access always matters.
            let capabilities = wayexpand_backend_selection::Capabilities {
                has_dev_input: keyboard_access.has_readable_keyboard(),
                dev_input_partially_denied: keyboard_access
                    == wayexpand_backend_evdev::KeyboardAccess::PartiallyAvailable,
                dev_input_partially_unverified: keyboard_access
                    == wayexpand_backend_evdev::KeyboardAccess::PartiallyUnverified,
                ..Default::default()
            };
            if let Some((warning, next_step)) =
                crate::doctor::backends::partial_keyboard_access_notice(&capabilities, true)
            {
                println!("{warning}");
                println!("{next_step}");
            }
            if keyboard_access == wayexpand_backend_evdev::KeyboardAccess::PermissionRequired {
                bail!(
                    "WX-EVDEV-DEVICE-PERMISSION-REQUIRED: WayExpand found input event devices it cannot inspect. One may be your keyboard, but that cannot be confirmed without access. Raw capture is opt-in and observes keys globally, including password fields. To continue, review docs/SECURITY.md, preview the active-seat permission change with `sudo wayexpand-install-evdev-access --dry-run`, then explicitly apply it with `sudo wayexpand-install-evdev-access` (release archives: `scripts/install-evdev-permissions.sh`). Log out and back in, then rerun setup. WayExpand will not grant this permission automatically."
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
                )?;
            }
        }
        "evdev-uinput" => {
            println!("Advanced route: evdev capture with Linux uinput output.");
            println!("Requirements: readable physical keyboards, writable /dev/uinput, and a live supported keyboard-layout snapshot.");
            println!("This observes raw keyboard input globally, cannot identify password fields, and never replays output after a possibly partial write.");
            crate::setup_ibus::configure_evdev_output_backend(Some("uinput"))?;
        }
        _ => bail!(
            "unknown setup backend {backend:?}; choose ibus, input-method, evdev, or evdev-uinput"
        ),
    }
    Ok(())
}

/// Check the explicit raw-capture acknowledgment before setup diagnoses device
/// permissions. This keeps consent, permission repair, and runtime readiness
/// as separate steps and prevents a missing /dev/input permission from hiding
/// the privacy decision the user must make first.
pub(crate) const EVDEV_CONSENT_REQUIRED: &str = "WX-EVDEV-CONSENT-REQUIRED";

pub(crate) fn require_evdev_consent(next_step: &str) -> Result<()> {
    let marker = evdev_consent_marker().ok_or_else(|| {
        anyhow::anyhow!(
            "{EVDEV_CONSENT_REQUIRED}: cannot locate the consent marker because HOME is not set"
        )
    })?;
    require_evdev_consent_at(&marker, next_step)
}

/// Persist a user's explicit authorization for global raw keyboard capture.
/// Callers must obtain consent separately; this helper only records that
/// decision for the systemd unit's ConditionPathExists gate.
pub(crate) fn record_evdev_consent() -> Result<()> {
    let marker = evdev_consent_marker()
        .ok_or_else(|| anyhow::anyhow!("WX-EVDEV-CONSENT-RECORD-FAILED: HOME is not set"))?;
    record_evdev_consent_at(&marker)
}

fn record_evdev_consent_at(marker: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    let parent = marker.parent().ok_or_else(|| {
        anyhow::anyhow!("WX-EVDEV-CONSENT-RECORD-FAILED: consent path has no parent")
    })?;
    std::fs::create_dir_all(parent).map_err(|error| {
        anyhow::anyhow!(
            "WX-EVDEV-CONSENT-RECORD-FAILED: could not prepare consent directory: {error}"
        )
    })?;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    match options.open(marker) {
        Ok(file) => {
            file.sync_all().map_err(|error| {
                anyhow::anyhow!(
                    "WX-EVDEV-CONSENT-RECORD-FAILED: could not persist consent: {error}"
                )
            })?;
            std::fs::File::open(parent)
                .and_then(|directory| directory.sync_all())
                .map_err(|error| {
                    anyhow::anyhow!("WX-EVDEV-CONSENT-RECORD-FAILED: could not persist consent directory: {error}")
                })?;
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let metadata = std::fs::symlink_metadata(marker).map_err(|error| {
                anyhow::anyhow!(
                    "WX-EVDEV-CONSENT-RECORD-FAILED: could not inspect existing consent: {error}"
                )
            })?;
            if !metadata.file_type().is_file()
                || metadata.uid() != unsafe { libc::getuid() }
                || metadata.mode() & 0o077 != 0
            {
                anyhow::bail!("WX-EVDEV-CONSENT-RECORD-FAILED: existing consent marker is not a private file owned by this user");
            }
            Ok(())
        }
        Err(error) => {
            anyhow::bail!("WX-EVDEV-CONSENT-RECORD-FAILED: could not record consent: {error}")
        }
    }
}

fn require_evdev_consent_at(marker: &Path, next_step: &str) -> Result<()> {
    if marker.exists() {
        return Ok(());
    }
    bail!(
        "{EVDEV_CONSENT_REQUIRED}: wayexpand-evdev.service only starts after you accept that raw capture observes every key, including keys typed into password fields.\n\
         Review docs/BACKENDS_SENSITIVE_FIELDS.md, then create the consent marker and rerun `{next_step}`:\n  \
         install -d -m 0700 {}\n  install -m 0600 /dev/null {}",
        marker.parent().unwrap_or(marker).display(),
        marker.display()
    );
}

/// A route trial commits only after the real desktop test reports an exact,
/// user-confirmed insertion. Keeping this gate injectable makes its outcome
/// contract testable without a compositor session.
pub(crate) fn verify_route_trial(
    trigger: &str,
    verify: impl FnOnce(&str) -> Result<crate::commands::debug::DesktopTestResult>,
) -> Result<()> {
    verify_route_trial_with_confirmation(trigger, verify, || {
        crate::prompt_yes_no(
            "The test observed the expected text but could not correlate a unique transaction. Did it appear exactly once in the intended field? [y/N] ",
            false,
        )
    })
}

fn verify_route_trial_with_confirmation(
    trigger: &str,
    verify: impl FnOnce(&str) -> Result<crate::commands::debug::DesktopTestResult>,
    confirm_observed_output: impl FnOnce() -> Result<bool>,
) -> Result<()> {
    match verify(trigger)? {
        crate::commands::debug::DesktopTestResult::Verified => Ok(()),
        crate::commands::debug::DesktopTestResult::NotTested
        | crate::commands::debug::DesktopTestResult::Failed => {
            bail!("WX-SETUP-TEST-002: first-run insertion was not verified")
        }
        crate::commands::debug::DesktopTestResult::AwaitingReview => {
            if confirm_observed_output()? {
                Ok(())
            } else {
                bail!("WX-SETUP-TEST-002: the target text was not confirmed; the previous route will be restored")
            }
        }
    }
}

/// Bind successful insertion evidence to the exact daemon and effective
/// configuration that remain active through the user-visible test.
fn verify_route_trial_bound(
    trigger: &str,
    expected: &crate::setup_service::ExpectedSetupRoute,
    verify: impl FnOnce(&str) -> Result<crate::commands::debug::DesktopTestResult>,
) -> Result<crate::setup_transaction::ServedRoute> {
    let before_response = crate::doctor::status::read_daemon_status()
        .context("could not identify the active route before its insertion test")?;
    let before_status = wayexpand_core::DaemonStatus::parse(&before_response);
    if !crate::setup_service::committed_route_matches(&before_status, expected) {
        bail!("the active route changed before insertion testing; the previous route remains available");
    }
    let before =
        crate::setup_transaction::ServedRoute::from_status(&before_status).ok_or_else(|| {
            anyhow::anyhow!("the active daemon identity is incomplete before insertion testing")
        })?;
    verify_route_trial(trigger, verify)?;
    let after_response = crate::doctor::status::read_daemon_status()
        .context("could not identify the active route after its insertion test")?;
    let after_status = wayexpand_core::DaemonStatus::parse(&after_response);
    let after =
        crate::setup_transaction::ServedRoute::from_status(&after_status).ok_or_else(|| {
            anyhow::anyhow!("the active daemon identity is incomplete after insertion testing")
        })?;
    if !crate::setup_service::committed_route_matches(&after_status, expected)
        || !before.same_test_runtime_as(&after)
    {
        bail!("the daemon or effective configuration changed during the insertion test; the route remains unverified and its previous-route rollback is available");
    }
    Ok(after)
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
) -> Result<()> {
    start_route_service_inner(
        service,
        expected_source,
        None,
        test_trigger,
        verify_insertion,
        Vec::new(),
    )
}

pub(crate) fn start_route_service_with_managed_backend(
    service: &str,
    expected_source: &str,
    expected_backend: Option<&str>,
    managed_changes: Vec<(PathBuf, Option<Vec<u8>>)>,
) -> Result<()> {
    start_route_service_inner(
        service,
        expected_source,
        expected_backend,
        None,
        false,
        managed_changes,
    )
}

fn start_route_service_inner(
    service: &str,
    expected_source: &str,
    expected_backend: Option<&str>,
    test_trigger: Option<&str>,
    verify_insertion: bool,
    managed_changes: Vec<(PathBuf, Option<Vec<u8>>)>,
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
    let mut tested_route = None;
    let result = (|| {
        if !managed_changes.is_empty() {
            transaction.record_managed_files(&managed_changes)?;
            for (path, contents) in &managed_changes {
                if let Some(contents) = contents {
                    crate::setup_transaction::write_managed_file(path, contents)?;
                } else {
                    match std::fs::remove_file(path) {
                        Ok(()) => {
                            std::fs::File::open(path.parent().expect("managed path has a parent"))?
                                .sync_all()?
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error.into()),
                    }
                }
            }
            reload_user_units(service)?;
        }
        if let Some(plan) = &environment {
            transaction.record_environment(&plan.previous)?;
            crate::setup_service::apply_environment_plan(plan)?;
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
            tested_route = Some(
                verify_route_trial_bound(
                    trigger,
                    &expected,
                    crate::commands::debug::setup_desktop_test,
                )
                .context("restoring the previous route after an unverified setup trial")?,
            );
        }
        Ok(())
    })();
    match result {
        Ok(()) => match transaction.commit_for_route(
            &expected,
            !verify_insertion,
            tested_route.as_ref(),
        ) {
            CommitOutcome::Committed => {
                print_enabled(service);
                Ok(())
            }
            CommitOutcome::UnverifiedTrialPending => {
                print_enabled(service);
                println!("SETUP RESULT: CONFIGURED, UNVERIFIED");
                println!("After checking a harmless expansion, run `wayexpand setup --accept-unverified` to clear the rollback snapshot. If it does not work, run `wayexpand setup --rollback-unverified` to restore the previous route.");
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

const ROLLBACK_INCOMPLETE_GUIDANCE: &str = "WX-SETUP-ROLLBACK-INCOMPLETE-001: Do not switch routes again yet. Run `wayexpand setup --recover`, then `wayexpand doctor`. If recovery still fails, open Setup Recovery in WayExpand and share its diagnostic report.";

fn rollback_incomplete_error(original: &anyhow::Error, rollback: &anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!(
        "{original:#}; additionally, setup could not verify that all changes were undone: {rollback:#}. {ROLLBACK_INCOMPLETE_GUIDANCE}"
    )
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
            Err(rollback) => Err(rollback_incomplete_error(&original, &rollback)),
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
    expected_setup_route_for(source, &capabilities, expected_backend)
}

pub(crate) fn expected_setup_route_for(
    source: &str,
    capabilities: &wayexpand_backend_selection::Capabilities,
    requested_output: Option<&str>,
) -> Result<crate::setup_service::ExpectedSetupRoute> {
    let injection = match source {
        "input-method" => "input-method-v2",
        "evdev" => {
            wayexpand_backend_selection::resolve_evdev_output(capabilities, requested_output)?
                .name()
        }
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
    use super::{
        record_evdev_consent_at, require_evdev_consent_at, setup_command_timeout,
        verify_route_trial, EVDEV_CONSENT_REQUIRED,
    };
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
    fn missing_raw_capture_consent_has_one_stable_actionable_error() {
        let root = std::env::temp_dir().join(format!(
            "wayexpand-consent-contract-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let marker = root.join("wayexpand/evdev-sensitive-fields-ack");
        let error = require_evdev_consent_at(&marker, "wayexpand setup --backend ibus --terminals")
            .unwrap_err()
            .to_string();
        assert!(error.contains(EVDEV_CONSENT_REQUIRED));
        assert!(error.contains("password fields"));
        assert!(error.contains("wayexpand setup --backend ibus --terminals"));
        assert!(!marker.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn explicit_raw_capture_consent_is_private_durable_and_idempotent() {
        use std::os::unix::fs::PermissionsExt;

        let directory = std::env::temp_dir().join(format!(
            "wayexpand-consent-record-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("test")
        ));
        let _ = std::fs::remove_dir_all(&directory);
        let marker = directory.join("wayexpand/evdev-sensitive-fields-ack");
        record_evdev_consent_at(&marker).unwrap();
        let metadata = std::fs::symlink_metadata(&marker).unwrap();
        assert!(metadata.file_type().is_file());
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        record_evdev_consent_at(&marker).unwrap();
        assert!(require_evdev_consent_at(&marker, "test setup").is_ok());
        std::fs::remove_dir_all(directory).unwrap();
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
        ] {
            let error = verify_route_trial(";;hello", |_| Ok(result)).unwrap_err();
            assert!(error.to_string().contains("WX-SETUP-TEST-002"));
        }
    }

    #[test]
    fn setup_trial_can_accept_visible_exact_output_after_user_confirmation() {
        let confirmed = super::verify_route_trial_with_confirmation(
            ";;hello",
            |_| Ok(crate::commands::debug::DesktopTestResult::AwaitingReview),
            || Ok(true),
        );
        assert!(confirmed.is_ok());

        let declined = super::verify_route_trial_with_confirmation(
            ";;hello",
            |_| Ok(crate::commands::debug::DesktopTestResult::AwaitingReview),
            || Ok(false),
        )
        .unwrap_err();
        assert!(declined.to_string().contains("will be restored"));
    }

    #[test]
    fn setup_trial_propagates_test_errors_without_treating_them_as_success() {
        let error = verify_route_trial(";;hello", |_| {
            Err(anyhow::anyhow!("synthetic desktop test failure"))
        })
        .unwrap_err();
        assert!(error.to_string().contains("synthetic desktop test failure"));
    }

    #[test]
    fn incomplete_setup_rollback_names_the_guided_recovery_path() {
        let error = super::rollback_incomplete_error(
            &anyhow::anyhow!("service start failed"),
            &anyhow::anyhow!("old session environment could not be restored"),
        );
        let message = format!("{error:#}");
        assert!(message.contains("service start failed"));
        assert!(message.contains("old session environment could not be restored"));
        assert!(message.contains("WX-SETUP-ROLLBACK-INCOMPLETE-001"));
        assert!(message.contains("wayexpand setup --recover"));
        assert!(message.contains("wayexpand doctor"));
        assert!(!message.contains("systemctl"));
    }
}
