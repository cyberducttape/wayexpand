//! First-run and backend setup: the guided setup task, turn-on button, and raw-input (evdev) setup.

use crate::*;
use std::{
    io::Read,
    os::fd::AsRawFd,
    os::unix::ffi::OsStringExt,
    process::{ChildStderr, ChildStdout},
    sync::Mutex,
};
use wayexpand_process_supervisor::{configure_process_group, ChildSupervisor};

const MAX_SETUP_OUTPUT_BYTES: usize = 128 * 1024;
const SETUP_OUTPUT_READS_PER_DRAIN: usize = 64;

/// What the upgrade check says about the GNOME Shell extension build that
/// Shell is running, from `gnome_extension_runtime.state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpgradeGnomeExtension {
    /// Running the installed build, or not a GNOME session.
    Current,
    /// Shell still runs the previous build until the next login.
    LogoutRequired,
    /// The installed copy is an old build, so a login alone would load it
    /// again: setup must update it first.
    UpdateRequired,
    /// The running build could not be read.
    Unknown,
}

pub(crate) fn upgrade_gnome_extension_state(report: &serde_json::Value) -> UpgradeGnomeExtension {
    match report
        .get("gnome_extension_runtime")
        .and_then(|runtime| runtime.get("state"))
        .and_then(serde_json::Value::as_str)
    {
        // No extension installed or loaded: the upgrade left nothing stale.
        Some("current" | "not_gnome" | "not_installed" | "not_in_use") => {
            UpgradeGnomeExtension::Current
        }
        Some("logout_required") => UpgradeGnomeExtension::LogoutRequired,
        Some("update_required") => UpgradeGnomeExtension::UpdateRequired,
        // A missing or unrecognized state is never reported as current.
        _ => UpgradeGnomeExtension::Unknown,
    }
}

/// What the user did with an offered package install command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PackageCommandAction {
    Copied,
    CheckAgain,
}

/// The advanced fallback for a missing package: copy the exact command, and
/// check again once it has been run.
fn package_command_actions(
    ui: &mut egui::Ui,
    strings: &Strings,
    command: &'static str,
) -> Option<PackageCommandAction> {
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        if ui
            .small_button(strings.setup_copy_package_command())
            .clicked()
        {
            ui.ctx().copy_text(command.to_owned());
            action = Some(PackageCommandAction::Copied);
        }
        if ui.small_button(strings.setup_check_again()).clicked() {
            action = Some(PackageCommandAction::CheckAgain);
        }
    });
    action
}

/// The copyable install command from a check's structured `install_package`
/// field. Only the known package-manager commands are offered, so a report
/// can never put an arbitrary command on the clipboard.
fn copyable_ibus_package_command(check: &serde_json::Value) -> Option<&'static str> {
    let command = check.get("install_package")?.get("command")?.as_str()?;
    allowed_ibus_package_command(command)
}

fn allowed_ibus_package_command(command: &str) -> Option<&'static str> {
    [
        "sudo apt install ibus",
        "sudo dnf install ibus",
        "sudo pacman -S ibus",
        "sudo zypper install ibus",
    ]
    .into_iter()
    .find(|candidate| *candidate == command)
}

/// A structurally valid `ibus status --json` report: the known schema, and
/// checks that are all well formed (a string id and a known state) with no
/// id repeated, since contradictory duplicates could be read differently by
/// different consumers. Everything setup decides from a preflight reads this,
/// never the raw JSON, so a malformed report is caught before any of it is
/// interpreted.
pub(crate) struct PreflightReport<'a> {
    desktop: Option<&'a str>,
    checks: Vec<(&'a str, &'a str)>,
}

impl<'a> PreflightReport<'a> {
    pub(crate) fn parse(report: &'a serde_json::Value) -> Option<Self> {
        if report.get("schema").and_then(serde_json::Value::as_u64) != Some(PREFLIGHT_SCHEMA) {
            return None;
        }
        let mut checks = Vec::new();
        for check in report.get("checks")?.as_array()? {
            let id = check.get("id")?.as_str()?;
            let state = check.get("state")?.as_str()?;
            if !CHECK_STATES.contains(&state) || checks.iter().any(|(seen, _)| *seen == id) {
                return None;
            }
            checks.push((id, state));
        }
        Some(Self {
            desktop: report.get("desktop").and_then(serde_json::Value::as_str),
            checks,
        })
    }

    fn state(&self, id: &str) -> Option<&'a str> {
        self.checks
            .iter()
            .find(|(check, _)| *check == id)
            .map(|(_, state)| *state)
    }

    /// Whether the administrator registration step is needed.
    pub(crate) fn registration_needed(&self) -> bool {
        // A system component that invokes one user's home-directory binary
        // is registered, but is not a valid shared installation. Keep the
        // explicit administrator-integration step available for this unsafe
        // legacy state.
        !["component", "manifest", "manifest-scope"]
            .iter()
            .all(|id| self.state(id) == Some("pass"))
    }

    /// Whether the preflight blocks an unattended finish. It must be a GNOME
    /// report listing exactly the checks in the shared `GNOME_SETUP_CHECKS`
    /// table, each in a state its rule allows: a missing check, an unknown
    /// one, or a safety prerequisite that is not an explicit pass sends the
    /// user to the review.
    pub(crate) fn blocks_unattended_finish(&self) -> bool {
        use wayexpand_backend_ibus::chain::{GnomeSetupCheckRule as Rule, GNOME_SETUP_CHECKS};
        let allowed = |rule: Rule, state: &str| match rule {
            Rule::MustPass => state == "pass",
            Rule::MustSkip => state == "skip",
            Rule::MustNotFail => state != "fail",
            Rule::SetupResolves => true,
        };
        self.desktop != Some("gnome")
            || self.checks.len() != GNOME_SETUP_CHECKS.len()
            || !GNOME_SETUP_CHECKS
                .iter()
                .all(|(id, rule)| self.state(id).is_some_and(|state| allowed(*rule, state)))
    }
}

#[cfg(test)]
fn ibus_registration_needed(report: &serde_json::Value) -> Option<bool> {
    PreflightReport::parse(report).map(|report| report.registration_needed())
}

fn configure_cli_task_command(command: &mut std::process::Command, config_path: &std::path::Path) {
    // Setup's restart marker and every preflight must refer to the same config
    // the GUI opened. Otherwise a custom CONFIG launch can prepare a marker in
    // the default config directory that this GUI never sees after login.
    command.env("WAYEXPAND_CONFIG", config_path);
}

pub(super) fn current_guided_setup_backend(
    daemon_reachable: Option<bool>,
    daemon_status: &str,
    route_plan: Option<&wayexpand_backend_selection::RoutePlan>,
    ibus_route_active: bool,
) -> Option<&'static str> {
    if daemon_reachable != Some(true) {
        return None;
    }
    let status = crate::runtime::parse_daemon_status(daemon_status);
    if status.status_schema() != Some(wayexpand_core::CONTROL_STATUS_SCHEMA)
        || !status.field_is_unique("source")
    {
        return None;
    }
    let backend = match status.field("source")? {
        // An app-scoped evdev daemon beside an active IBus route is IBus's
        // terminal/browser companion; IBus is the typing route.
        "evdev" if ibus_route_active && status.bool_field("terminal_apps_only") == Some(true) => {
            return Some("ibus");
        }
        "evdev" => "evdev",
        "input-method" | "input-method-v2" => "input-method",
        // The control-only service is not a typing route. IBus readiness and
        // the GNOME source checks determine that path separately.
        "stdin" => return None,
        _ => return None,
    };
    let route_is_available = route_plan?.routes.iter().any(|route| {
        route.contract.setup_backend == backend
            && route.assessment.policy_allowed
            && route.standing != wayexpand_backend_selection::RouteStanding::BlockedByPolicy
            && route.standing != wayexpand_backend_selection::RouteStanding::Unavailable
    });
    route_is_available.then_some(backend)
}

/// Setup stopped on purpose because GNOME must load WayExpand's helper at
/// the next login. This is an expected step, not a failure, and is
/// recognized only by setup's exact pause line: a real failure's
/// remediation can also mention logging out.
/// What `wayexpand shortcut set --json` reported.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PickerShortcutOutcome {
    /// The desktop accepted the shortcut, or the compositor reports it
    /// loaded.
    Working,
    PendingReload(String),
    Unverified(String),
}

pub(crate) fn picker_shortcut_outcome(output: &str) -> PickerShortcutOutcome {
    let reply = output
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok());
    let field = |name: &str| {
        reply
            .as_ref()
            .and_then(|reply| reply.get(name)?.as_str().map(str::to_owned))
    };
    let reason = || field("reason").unwrap_or_default();
    match field("state").as_deref() {
        Some("active" | "registered") => PickerShortcutOutcome::Working,
        Some("saved_pending_reload") => PickerShortcutOutcome::PendingReload(reason()),
        // Anything else, including an unreadable reply, is not confirmed.
        _ => PickerShortcutOutcome::Unverified(reason()),
    }
}

pub(crate) fn setup_paused_for_logout(output: &str) -> bool {
    wayexpand_core::setup_output_paused_for_logout(output)
}

/// Whether `gnome-session-quit` reported success; `None` is a waiter that
/// stopped without reporting.
pub(crate) fn logout_request_succeeded(result: Option<bool>) -> bool {
    result == Some(true)
}

const CHECK_STATES: &[&str] = &["pass", "warn", "fail", "skip", "unknown"];

/// The `ibus status --json` schema this check understands.
const PREFLIGHT_SCHEMA: u64 = 4;

/// Whether the preflight blocks an unattended finish. It fails closed: a
/// missing, empty or malformed report always blocks (see [`PreflightReport`]).
#[cfg(test)]
pub(crate) fn preflight_has_blocking_failure(report: &serde_json::Value) -> bool {
    PreflightReport::parse(report).is_none_or(|report| report.blocks_unattended_finish())
}

/// Finishing a GNOME setup paused for logout may skip the review dialog only
/// when nothing new needs approval or attention: replacement consent was
/// already saved before the logout, the plan recorded with the paused
/// continuation (route, replacement mode and build) is the plan that would
/// run now, no administrator step is required, and the preflight shows no
/// failure setup cannot fix itself. Otherwise the review opens.
pub(crate) fn finish_paused_setup_without_review(
    finishing_paused_setup: bool,
    compatibility_mode: wayexpand_core::CompatibilityMode,
    paused_plan: Option<&str>,
    build: Option<&str>,
    registration_needed: bool,
    blocking_failure: bool,
) -> bool {
    // The finishing run passes neither `--terminals` nor `--evdev-apps`;
    // the CLI replays the paused `--terminals` choice, so the plan that runs
    // keeps it. A build without an exact identity never matches.
    let terminals = paused_plan.is_some_and(wayexpand_core::gnome_setup_plan_terminals);
    let current_plan = build
        .map(|build| wayexpand_core::gnome_setup_plan(compatibility_mode, terminals, false, build));
    finishing_paused_setup
        && compatibility_mode != wayexpand_core::CompatibilityMode::Off
        && paused_plan.is_some()
        && paused_plan == current_plan.as_deref()
        && !registration_needed
        && !blocking_failure
}

#[cfg(test)]
thread_local! {
    /// `Some(tasks)`: `start_cli_task` records each command here instead of
    /// running the CLI, so tests never change the real system.
    pub(crate) static CLI_TASKS_FOR_TEST: std::cell::RefCell<Option<Vec<Vec<String>>>> =
        const { std::cell::RefCell::new(None) };
}

/// This GUI's exact build, for comparing setup plans: the CLI it runs comes
/// from the same build and records the same identity.
pub(crate) fn current_setup_build() -> Option<String> {
    wayexpand_core::setup_build_identity(env!("WAYEXPAND_BUILD_VERSION"), env!("WAYEXPAND_COMMIT"))
}

/// A route that can continue through its consent-aware guided setup after the
/// user clicks Turn on. Raw keyboard capture stays in its separate, explicit
/// compatibility flow and is never treated as a one-click route.
pub(super) fn consent_guided_setup_backend(
    route_plan: Option<&wayexpand_backend_selection::RoutePlan>,
) -> Option<String> {
    route_plan?
        .routes
        .iter()
        .find(|route| {
            route.standing == wayexpand_backend_selection::RouteStanding::RequiresConsent
                && route.assessment.policy_allowed
                && route.contract.setup_backend != "evdev"
        })
        .map(|route| route.contract.setup_backend.clone())
}

fn set_nonblocking<R: AsRawFd>(stream: &R) -> Result<(), String> {
    let fd = stream.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(format!(
            "could not make setup output nonblocking: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

fn has_durable_unverified_route_snapshot(output: &str) -> bool {
    output
        .lines()
        .any(|line| line.trim() == "SETUP RESULT: CONFIGURED, UNVERIFIED")
}

fn setup_result_awaits_verification(output: &str) -> bool {
    output.lines().any(|line| {
        matches!(
            line.trim(),
            "SETUP RESULT: CONFIGURED, UNVERIFIED" | "SETUP RESULT: CONFIGURED, AWAITING TEST"
        )
    })
}

fn daemon_test_identity(status: &str) -> Option<(String, String)> {
    Some((
        crate::runtime::status_field(status, "daemon_instance_id")?,
        crate::runtime::status_field(status, "config_fingerprint")?,
    ))
}

fn unverified_trial_acceptance_arguments(tested_identity: Option<(&str, &str)>) -> Vec<String> {
    let mut arguments = vec!["setup".into(), "--accept-unverified".into()];
    if let Some((instance_id, config_fingerprint)) = tested_identity {
        arguments.extend([
            "--tested-instance-id".into(),
            instance_id.to_owned(),
            "--tested-config-fingerprint".into(),
            config_fingerprint.to_owned(),
        ]);
    }
    arguments
}

fn has_pending_unverified_trial(output: &str) -> bool {
    output
        .lines()
        .any(|line| line.trim() == "WAYEXPAND_SETUP_TRIAL=unverified")
}

fn has_pending_interrupted_setup(output: &str) -> bool {
    output
        .lines()
        .any(|line| line.trim() == "WAYEXPAND_SETUP_RECOVERY=required")
}

fn interrupted_setup_failure_report() -> String {
    "Setup diagnostic report\n\
     Summary: An earlier setup was interrupted and needs recovery.\n\
     Failing stage: Restoring changes from the interrupted setup\n\
     Problem ID: WX-SETUP-RECOVERY-001\n\
     Suggested remedy: Recover setup before trying another route.\n\
     Rollback: Recovery required before trying setup again.\n\n\
     --- stdout ---\n\n\n\
     --- stderr ---\n"
        .to_owned()
}

fn unreadable_setup_recovery_report(detail: &str) -> String {
    if detail.contains("WX-SETUP-JOURNAL-UNREADABLE-001")
        || detail.contains("WX-SETUP-JOURNAL-VERSION-001")
        || detail.contains("WX-SETUP-JOURNAL-UNSAFE-001")
    {
        return format!(
            "Setup diagnostic report\n\
             Summary: WayExpand cannot safely read the previous setup recovery record.\n\
             Failing stage: Reading the interrupted setup record\n\
             Problem ID: WX-SETUP-JOURNAL-UNREADABLE-001\n\
             Suggested remedy: Preserve the unreadable record, then check the active route with Doctor before changing setup again. Quarantining does not restore services.\n\
             Rollback: Not applied; current service state is unchanged by this diagnostic.\n\
             Recovery action: Available; preserve the unreadable record without applying its rollback.\n\n\
             --- stdout ---\n\n\n\
             --- stderr ---\n{}",
            redact_setup_text(detail.trim())
        );
    }
    format!(
        "Setup diagnostic report\n\
         Summary: WayExpand could not check whether setup recovery is needed.\n\
         Failing stage: Checking the interrupted setup record\n\
         Problem ID: WX-SETUP-RECOVERY-002\n\
         Suggested remedy: Select Recover setup to safely check and finish any recorded rollback.\n\
         Rollback: Status could not be verified.\n\
         Recovery action: Available; safely check and finish any recorded rollback.\n\n\
         --- stdout ---\n\n\n\
         --- stderr ---\n{}",
        redact_setup_text(detail.trim())
    )
}

fn drain_setup_output<R: Read>(reader: &mut R, output: &mut Vec<u8>) -> Result<bool, String> {
    let mut buffer = [0_u8; 8192];
    for _ in 0..SETUP_OUTPUT_READS_PER_DRAIN {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(true),
            Ok(count) => {
                output.extend_from_slice(&buffer[..count]);
                if output.len() > MAX_SETUP_OUTPUT_BYTES {
                    return Err("setup output exceeded the safety limit".to_owned());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(false)
}

fn redact_setup_text(text: &str) -> String {
    let mut redacted = text.to_owned();
    if let Some(home) = env::var_os("HOME") {
        let home = home.to_string_lossy();
        if !home.is_empty() {
            redacted = redacted.replace(home.as_ref(), "~");
        }
    }
    redacted
}

fn visible_setup_output(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter(|line| !line.trim_start().starts_with("WAYEXPAND_SETUP_"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The last value the CLI printed for an internal `WAYEXPAND_SETUP_<name>=`
/// marker.
fn last_setup_marker<'a>(output: &'a str, name: &str) -> Option<&'a str> {
    output
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix(name)?.strip_prefix('='))
}

/// The setup stage the CLI reported last. A stage other than waiting for
/// the person ends the permission state: progress is reversible.
fn latest_setup_progress(stdout: &[u8]) -> Option<SetupProgress> {
    match last_setup_marker(&String::from_utf8_lossy(stdout), "WAYEXPAND_SETUP_PROGRESS")? {
        "desktop_permission_required" => Some(SetupProgress::DesktopPermissionRequired),
        _ => None,
    }
}

/// Time spent in the permission stage, which is the person's time rather
/// than service startup time.
#[derive(Debug, Default)]
struct AuthorizationClock {
    since: Option<Instant>,
    total: Duration,
}

impl AuthorizationClock {
    fn observe(&mut self, waiting: bool, now: Instant) {
        match (waiting, self.since) {
            (true, None) => self.since = Some(now),
            (false, Some(since)) => {
                self.total += now.saturating_duration_since(since);
                self.since = None;
            }
            _ => {}
        }
    }

    fn total(&self, now: Instant) -> Duration {
        self.total
            + self
                .since
                .map_or(Duration::ZERO, |since| now.saturating_duration_since(since))
    }
}

/// Whether setup ran out of time: the person's time on a permission prompt
/// is not counted, up to SETUP_AUTHORIZATION_ALLOWANCE, so the overall
/// maximum is the sum of the two.
fn setup_deadline_passed(elapsed: Duration, authorization: Duration) -> bool {
    elapsed.saturating_sub(authorization.min(SETUP_AUTHORIZATION_ALLOWANCE)) >= SETUP_TIMEOUT
}

/// Describe how a stopped setup left the system, from the rollback result
/// the CLI reported.
fn stopped_setup_reason(reason: &str, stdout: &[u8]) -> String {
    match last_setup_marker(&String::from_utf8_lossy(stdout), "WAYEXPAND_SETUP_ROLLBACK") {
        Some("restored") => format!(
            "{reason}. Setup undid its changes and restored the previous WayExpand service and its environment."
        ),
        Some("committed") => format!(
            "{reason} too late: setup had already finished, and the new WayExpand route stays enabled."
        ),
        Some("not_needed") => format!("{reason}. Setup had not changed the WayExpand service yet."),
        Some("incomplete") => format!(
            "{reason}. Setup could not undo all of its changes; run `wayexpand setup --recover`, then check `wayexpand status`."
        ),
        _ => reason.to_owned(),
    }
}

fn setup_failure_report(stdout: &[u8], stderr: &[u8], reason: &str) -> String {
    let stdout = visible_setup_output(stdout);
    let stderr = visible_setup_output(stderr);
    let combined = format!("{stdout}\n{stderr}\n{reason}");
    let summary = if reason.starts_with("Setup cancelled") {
        "Setup was cancelled."
    } else {
        stderr
            .lines()
            .rev()
            .find(|line| {
                let line = line.trim();
                !line.is_empty()
                    && !line.starts_with("Next:")
                    && !line.starts_with("Fix:")
                    && !line.starts_with("Remedy:")
            })
            .map(str::trim)
            .filter(|line| !line.starts_with("Usage:"))
            .or_else(|| {
                stdout.lines().rev().find(|line| {
                    let line = line.trim();
                    line.starts_with("Error:")
                        || line.starts_with("FAIL:")
                        || line.contains(" failed:")
                        || line.starts_with("SETUP RESULT: ACTION REQUIRED")
                })
            })
            .unwrap_or(reason)
            .trim_start_matches("Error: ")
    };
    let stage = stdout
        .lines()
        .rev()
        .find(|line| {
            let line = line.trim();
            !line.is_empty()
                && (line.starts_with("Step ")
                    || line.starts_with("✓")
                    || line.starts_with("•")
                    || line.starts_with("Installing ")
                    || line.starts_with("Checking ")
                    || line.starts_with("Activating "))
        })
        .map(str::trim)
        .unwrap_or("Setup command execution");
    let find_problem_id = |output: &str| {
        output
            .split(|character: char| !(character.is_ascii_alphanumeric() || character == '-'))
            .find(|part| part.starts_with("WX-") && part.len() > 3)
            .map(str::to_owned)
    };
    let problem_id = find_problem_id(summary)
        .or_else(|| find_problem_id(&stderr))
        .or_else(|| find_problem_id(&stdout))
        .unwrap_or_else(|| "WX-SETUP-001".to_owned());
    let find_remedy = |output: &str| {
        output
            .lines()
            .rev()
            .find(|line| {
                let line = line.trim_start();
                line.starts_with("Next:") || line.starts_with("Fix:") || line.starts_with("Remedy:")
            })
            .map(str::trim)
            .map(str::to_owned)
    };
    // CLI diagnostics commonly write their specific Fix/Next guidance to
    // stderr while stdout contains generic progress hints. Prefer the
    // actionable error stream, and within it the last hint, so the report
    // does not send users to an earlier, less specific step.
    let remedy = find_remedy(&stderr)
        .or_else(|| find_remedy(&stdout))
        .unwrap_or_else(|| {
            "Run `wayexpand setup --check` and address the reported prerequisite.".to_owned()
        });
    let cli_missing = combined.contains("could not find the `wayexpand` CLI");
    let (summary, stage, problem_id, remedy) = if cli_missing {
        (
                "The WayExpand command-line component is missing from this installation.",
                "Starting the WayExpand command-line component",
                "WX-INSTALL-001".to_owned(),
                "Reinstall WayExpand using the same package, release archive, or per-user installer as this GUI, then reopen it.".to_owned(),
            )
    } else {
        (summary, stage, problem_id, remedy)
    };
    let remedy = if !cli_missing && remedy.contains("wayexpand") {
        format!(
            "{remedy} If a suggested command starts with `wayexpand` and this is a per-user install without PATH configured, replace that first word with `\"$HOME/.local/bin/wayexpand\"`."
        )
    } else {
        remedy.to_owned()
    };
    let lower = combined.to_ascii_lowercase();
    let rollback = if lower.contains("rollback was incomplete")
        || lower.contains("rollback failed")
        || lower.contains("rollback issues")
        || lower.contains("could not undo all of its changes")
        || lower.contains("recovery did not finish")
        || lower.contains("storage could not confirm its durability")
    {
        "Recovery required before trying setup again."
    } else if lower.contains("rollback restored:")
        || lower.contains("rollback completed")
        || lower.contains("no persistent setup changes needed rollback")
    {
        "Succeeded, or no persistent changes required rollback."
    } else {
        "Not reported by the setup command."
    };
    format!(
        "Setup diagnostic report\n\
         Summary: {}\n\
         Failing stage: {}\n\
         Problem ID: {}\n\
         Suggested remedy: {}\n\
         Rollback: {}\n\n\
         --- stdout ---\n{}\n\n\
         --- stderr ---\n{}",
        redact_setup_text(summary.trim()),
        redact_setup_text(stage),
        problem_id,
        redact_setup_text(&remedy),
        rollback,
        redact_setup_text(stdout.trim()),
        redact_setup_text(stderr.trim()),
    )
}

pub(crate) fn setup_failure_offers_recovery(report: &str) -> bool {
    report.lines().any(|line| {
        matches!(
            line.trim(),
            "Rollback: Recovery required before trying setup again."
                | "Recovery action: Available; safely check and finish any recorded rollback."
        )
    })
}

/// GNOME rollback left input sources for the user to finish restoring.
pub(crate) fn setup_failure_offers_keyboard_settings(report: &str) -> bool {
    report.contains(wayexpand_core::GNOME_INPUT_SOURCE_MANUAL_RECOVERY_ID)
}

pub(crate) fn setup_failure_offers_quarantine(report: &str) -> bool {
    [
        "WX-SETUP-JOURNAL-UNREADABLE-001",
        "WX-SETUP-JOURNAL-VERSION-001",
        "WX-SETUP-JOURNAL-UNSAFE-001",
    ]
    .iter()
    .any(|problem| report.contains(problem))
}

fn quarantined_setup_journal_report(output: &str) -> String {
    if !output.contains("WAYEXPAND_SETUP_JOURNAL_QUARANTINED=") {
        return format!(
            "Setup diagnostic report\n\
             Summary: No setup recovery record was present to preserve.\n\
             Failing stage: Checking the interrupted setup record\n\
             Problem ID: WX-SETUP-JOURNAL-NOT-FOUND-001\n\
             Suggested remedy: Run Doctor to inspect the active service route.\n\
             Rollback: Not applied; no recovery record was present.\n\n\
             --- stdout ---\n{}\n\n\
             --- stderr ---\n",
            redact_setup_text(output.trim())
        );
    }
    format!(
        "Setup diagnostic report\n\
         Summary: The unreadable setup record was preserved, but its rollback was not applied.\n\
         Failing stage: The previous setup record could not be interpreted\n\
         Problem ID: WX-SETUP-JOURNAL-QUARANTINED-001\n\
         Suggested remedy: Run Doctor to inspect the active service route before trying setup again. Keep the preserved record for troubleshooting.\n\
         Rollback: Not applied; inspect the service route before proceeding.\n\n\
         --- stdout ---\n{}\n\n\
         --- stderr ---\n",
        redact_setup_text(output.trim())
    )
}

fn setup_failure_problem_id(report: &str) -> Option<&str> {
    report
        .lines()
        .find_map(|line| line.strip_prefix("Problem ID: "))
}

pub(crate) fn setup_failure_summary(report: &str, strings: &Strings) -> String {
    match setup_failure_problem_id(report) {
        Some("WX-EVDEV-DEVICE-PERMISSION-REQUIRED") => {
            strings.setup_failure_evdev_permission_summary().to_owned()
        }
        Some("WX-EVDEV-DEVICE-DETECTION-INCOMPLETE") => {
            strings.setup_failure_evdev_metadata_summary().to_owned()
        }
        Some("WX-EVDEV-CONSENT-REQUIRED") => {
            strings.setup_failure_evdev_consent_summary().to_owned()
        }
        _ => report
            .lines()
            .find_map(|line| line.strip_prefix("Summary: "))
            .unwrap_or("Setup failed; open the diagnostic report for details.")
            .to_owned(),
    }
}

pub(crate) fn setup_failure_remedy(report: &str, strings: &Strings) -> Option<String> {
    let localized = match setup_failure_problem_id(report) {
        Some("WX-EVDEV-DEVICE-PERMISSION-REQUIRED") => {
            Some(strings.setup_failure_evdev_permission_next())
        }
        Some("WX-EVDEV-DEVICE-DETECTION-INCOMPLETE") => {
            Some(strings.setup_failure_evdev_metadata_next())
        }
        Some("WX-EVDEV-CONSENT-REQUIRED") => Some(strings.setup_failure_evdev_consent_next()),
        _ => None,
    };
    localized.map(str::to_owned).or_else(|| {
        report
            .lines()
            .find_map(|line| line.strip_prefix("Suggested remedy: "))
            .map(str::to_owned)
    })
}

fn finish_setup_process(
    supervisor: &mut ChildSupervisor,
    stdout: &mut ChildStdout,
    stderr: &mut ChildStderr,
    stdout_bytes: &mut Vec<u8>,
    stderr_bytes: &mut Vec<u8>,
    mut stdout_eof: bool,
    mut stderr_eof: bool,
) -> Result<std::process::ExitStatus, String> {
    supervisor.kill_group();
    let status = supervisor.reap().map_err(|error| error.to_string())?;
    let drain_deadline = Instant::now() + Duration::from_millis(100);
    while !(stdout_eof && stderr_eof) && Instant::now() < drain_deadline {
        if !stdout_eof {
            stdout_eof = drain_setup_output(stdout, stdout_bytes)?;
        }
        if !stderr_eof {
            stderr_eof = drain_setup_output(stderr, stderr_bytes)?;
        }
        if !(stdout_eof && stderr_eof) {
            thread::sleep(Duration::from_millis(5));
        }
    }
    if !stdout_eof || !stderr_eof {
        return Err("setup output did not complete".to_owned());
    }
    Ok(status)
}

fn run_user_systemctl(
    arguments: &[&str],
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<std::process::ExitStatus, String> {
    let mut command = std::process::Command::new("systemctl");
    configure_process_group(&mut command);
    let child = command
        .args(arguments)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| format!("could not start systemctl: {error}"))?;
    let mut supervisor = ChildSupervisor::new(child);
    let deadline = Instant::now() + timeout;
    loop {
        if cancelled.load(Ordering::Acquire) {
            supervisor.kill_group();
            let _ = supervisor.reap();
            return Err("Service operation cancelled".into());
        }
        match supervisor.has_exited() {
            Ok(true) => return supervisor.reap().map_err(|error| error.to_string()),
            Ok(false) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(25));
            }
            Ok(false) => {
                supervisor.kill_group();
                let cleanup = supervisor.reap();
                return Err(format!(
                    "systemctl {} timed out; process cleanup {}",
                    arguments.join(" "),
                    if cleanup.is_ok() {
                        "completed"
                    } else {
                        "failed"
                    }
                ));
            }
            Err(error) => {
                supervisor.kill_group();
                let cleanup = supervisor.reap();
                return Err(format!(
                    "could not monitor systemctl {} ({error}); process cleanup {}",
                    arguments.join(" "),
                    if cleanup.is_ok() {
                        "completed"
                    } else {
                        "failed"
                    }
                ));
            }
        }
    }
}

fn run_user_systemctl_capture(
    arguments: &[&str],
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<(std::process::ExitStatus, Vec<u8>), String> {
    const MAX_OUTPUT_BYTES: usize = 4096;

    let mut command = std::process::Command::new("systemctl");
    configure_process_group(&mut command);
    let mut child = command
        .args(arguments)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| format!("could not start systemctl: {error}"))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "systemctl stdout was not captured".to_owned())?;
    let mut supervisor = ChildSupervisor::new(child);
    if let Err(error) = set_nonblocking(&stdout) {
        supervisor.kill_group();
        let _ = supervisor.reap();
        return Err(error);
    }
    let mut output = Vec::new();
    let mut stdout_eof = false;
    let mut status = None;
    let deadline = Instant::now() + timeout;

    loop {
        if !stdout_eof {
            stdout_eof = match drain_setup_output(&mut stdout, &mut output) {
                Ok(eof) => eof,
                Err(error) => {
                    supervisor.kill_group();
                    if status.is_none() {
                        let _ = supervisor.reap();
                    }
                    return Err(error);
                }
            };
            if output.len() > MAX_OUTPUT_BYTES {
                supervisor.kill_group();
                if status.is_none() {
                    let _ = supervisor.reap();
                }
                return Err("systemctl output exceeded the safety limit".to_owned());
            }
        }
        if cancelled.load(Ordering::Acquire) {
            supervisor.kill_group();
            if status.is_none() {
                let _ = supervisor.reap();
            }
            return Err("systemctl lookup cancelled".into());
        }
        if Instant::now() >= deadline && (!stdout_eof || status.is_none()) {
            supervisor.kill_group();
            if status.is_none() {
                let cleanup = supervisor.reap();
                return Err(format!(
                    "systemctl {} timed out; process cleanup {}",
                    arguments.join(" "),
                    if cleanup.is_ok() {
                        "completed"
                    } else {
                        "failed"
                    }
                ));
            }
            return Err(format!(
                "systemctl {} output did not close before the timeout",
                arguments.join(" ")
            ));
        }
        if status.is_none() {
            match supervisor.has_exited() {
                Ok(true) => status = Some(supervisor.reap().map_err(|error| error.to_string())?),
                Ok(false) => {}
                Err(error) => {
                    supervisor.kill_group();
                    let cleanup = supervisor.reap();
                    return Err(format!(
                        "could not monitor systemctl {} ({error}); process cleanup {}",
                        arguments.join(" "),
                        if cleanup.is_ok() {
                            "completed"
                        } else {
                            "failed"
                        }
                    ));
                }
            }
        }
        if stdout_eof {
            if let Some(status) = status {
                return Ok((status, output));
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn run_portal_token_reset(
    config_path: &std::path::Path,
    portal_token_path: &std::path::Path,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    let cli = runtime::cli_executable();
    let mut command = std::process::Command::new(&cli);
    configure_cli_task_command(&mut command, config_path);
    command.env("WAYEXPAND_PORTAL_TOKEN_PATH", portal_token_path);
    configure_process_group(&mut command);
    let child = command
        .args(["portal", "reset"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|error| format!("could not start the WayExpand CLI: {error}"))?;
    let mut supervisor = ChildSupervisor::new(child);
    let deadline = Instant::now() + timeout;
    loop {
        if cancelled.load(Ordering::Acquire) {
            supervisor.kill_group();
            let _ = supervisor.reap();
            return Err("portal permission reset cancelled".into());
        }
        match supervisor.has_exited() {
            Ok(true) => {
                let status = supervisor.reap().map_err(|error| error.to_string())?;
                return if status.success() {
                    Ok(())
                } else {
                    Err(format!("`wayexpand portal reset` exited with {status}"))
                };
            }
            Ok(false) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(25));
            }
            Ok(false) => {
                supervisor.kill_group();
                let cleanup = supervisor.reap();
                return Err(format!(
                    "portal permission reset timed out; process cleanup {}",
                    if cleanup.is_ok() {
                        "completed"
                    } else {
                        "failed"
                    }
                ));
            }
            Err(error) => {
                supervisor.kill_group();
                let cleanup = supervisor.reap();
                return Err(format!(
                    "could not monitor portal permission reset ({error}); process cleanup {}",
                    if cleanup.is_ok() {
                        "completed"
                    } else {
                        "failed"
                    }
                ));
            }
        }
    }
}

fn active_service_portal_token_path(
    unit: &str,
    cancelled: &AtomicBool,
) -> Result<std::path::PathBuf, String> {
    let (status, stdout) = run_user_systemctl_capture(
        &[
            "--user",
            "--no-pager",
            "show",
            "--property=MainPID",
            "--value",
            unit,
        ],
        Duration::from_secs(5),
        cancelled,
    )?;
    if !status.success() {
        return Err(format!("systemd could not inspect {unit}"));
    }
    let pid = String::from_utf8_lossy(&stdout)
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|pid| *pid != 0)
        .ok_or_else(|| format!("systemd did not report an active process for {unit}"))?;
    let environment = std::fs::read(format!("/proc/{pid}/environ"))
        .map_err(|error| format!("could not read {unit}'s runtime environment: {error}"))?;
    let value = |name: &str| {
        let mut prefix = name.as_bytes().to_vec();
        prefix.push(b'=');
        environment
            .split(|byte| *byte == 0)
            .find_map(|entry| entry.strip_prefix(prefix.as_slice()))
            .map(|value| std::ffi::OsString::from_vec(value.to_vec()))
    };
    if let Some(path) = value("WAYEXPAND_PORTAL_TOKEN_PATH") {
        let path = std::path::PathBuf::from(path);
        return path
            .is_absolute()
            .then_some(path)
            .ok_or_else(|| format!("{unit} has a non-absolute portal token path"));
    }
    if let Some(config_home) = value("XDG_CONFIG_HOME")
        .filter(|path| path.to_str().is_some())
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        return Ok(config_home.join("wayexpand").join("libei-portal-token"));
    }
    value("HOME")
        .map(std::path::PathBuf::from)
        .filter(|home| !home.as_os_str().is_empty())
        .map(|home| home.join(".config/wayexpand/libei-portal-token"))
        .ok_or_else(|| format!("{unit} has no usable portal token path environment"))
}

impl GuiApp {
    pub(crate) fn check_unverified_route_trial(&mut self) {
        self.start_cli_task(
            vec!["setup".into(), "--trial-status".into()],
            String::new(),
            String::new(),
        );
        if self.setup_task.is_some() {
            self.cli_task_kind = Some("trial-status".into());
        }
    }

    /// Run setup off the UI thread. The additional IBus flags are included
    /// only after the user explicitly accepts replacement and, when needed,
    /// system-wide manifest registration.
    fn start_setup_with_replacement_consent(
        &mut self,
        replacement_consent: bool,
        system_integration_consent: bool,
        backend: Option<&str>,
    ) {
        self.desktop_test_verified = false;
        self.desktop_test_verified_application = None;
        let mut arguments = vec!["setup".into(), "--yes".into()];
        if let Some(backend) = backend {
            arguments.push("--backend".into());
            arguments.push(backend.into());
        }
        if replacement_consent {
            arguments.push("--accept-non-atomic-replacement".into());
        }
        if system_integration_consent {
            arguments.push("--install-system-integration".into());
        }
        if let Some(transaction) = self.setup_resume_transaction.take() {
            arguments.push(format!(
                "{}{transaction}",
                wayexpand_core::FINISH_SETUP_TRANSACTION_OPTION
            ));
        }
        self.start_cli_task(
            arguments,
            self.strings.status_setup_running().to_owned(),
            self.strings.status_setup_done().to_owned(),
        );
    }

    pub(crate) fn start_guided_setup(&mut self) {
        let situation = self.situation();
        let consent_route_backend = consent_guided_setup_backend(self.route_plan.as_ref());
        // Desktop-managed IBus can cover browser/editor fields that a
        // terminal-restricted evdev route cannot. When IBus readiness is the
        // reported blocker, guided setup must preflight that route instead of
        // reopening setup for the currently running terminal backend.
        let ibus_route = self.gnome_setup_resume_pending
            || situation.gnome_ibus
            || situation.ibus_route_expected
            || consent_route_backend.as_deref() == Some("ibus")
            || self
                .recommended_route
                .is_some_and(|route| route.setup_backend() == "ibus");
        let current_backend = current_guided_setup_backend(
            self.daemon_reachable,
            &self.daemon_status,
            self.route_plan.as_ref(),
            self.ibus_route_active(),
        );
        if !ibus_route {
            if let Some(backend) = current_backend.filter(|backend| *backend != "ibus") {
                self.guided_setup_waiting_for_route = false;
                self.start_setup_with_replacement_consent(false, false, Some(backend));
                return;
            }
            if let Some(backend) = consent_route_backend.as_deref() {
                self.guided_setup_waiting_for_route = false;
                self.start_setup_with_replacement_consent(false, false, Some(backend));
                return;
            }
        }
        if ibus_route {
            self.start_ibus_setup_preflight();
        } else if self.recommended_route.is_none() {
            let diagnostics_was_running = self.diagnostics_running;
            self.guided_setup_waiting_for_route = true;
            self.refresh_diagnostics(false);
            if !diagnostics_was_running && !self.diagnostics_running && !self.runtime_unavailable {
                // The diagnostics queue can reject a request when it is full.
                // Do not leave a guided setup request waiting for a completion
                // that will never arrive; the visible action can be retried.
                self.guided_setup_waiting_for_route = false;
                self.status = Status::warning(self.strings.background_queue_full());
            } else {
                self.status = Status::info(self.strings.setup_waiting_for_routes());
            }
        } else {
            self.guided_setup_waiting_for_route = false;
            // Pass the route chosen by the GUI's current assessment. The CLI
            // has additional installation probes for IBus, so its generic
            // recommendation can differ from the route the user just saw.
            // IBus recommendations were handled by the preflight above.
            if let Some(route) = self.recommended_route {
                self.start_setup_with_replacement_consent(
                    false,
                    false,
                    Some(route.setup_backend()),
                );
            }
        }
    }

    /// Verify the active CLI, daemon and managed service before offering any
    /// restart. This avoids restarting a unit selected only from a stale or
    /// unverifiable route report.
    pub(crate) fn check_upgrade_runtime(&mut self) {
        self.start_cli_task(
            vec!["upgrade".into(), "--check".into(), "--json".into()],
            self.strings.dg_software_versions().into(),
            self.strings.dg_software_versions().into(),
        );
        if self.setup_task.is_some() {
            self.cli_task_kind = Some("upgrade-check".into());
        }
    }

    /// Inspect the installation's explicitly safe repairs before changing
    /// anything. The persistent next-step banner uses this path so users can
    /// review and apply missing user-service links without opening a terminal.
    pub(crate) fn check_installation_repairs(&mut self) {
        if self.setup_task.is_some() {
            return;
        }
        self.start_cli_task(
            vec!["repair".into(), "--check".into(), "--json".into()],
            self.strings.repair_check_running().into(),
            self.strings.repair_check_running().into(),
        );
        if self.setup_task.is_some() {
            self.cli_task_kind = Some("repair-check".into());
        }
    }

    fn finish_installation_repair_check(&mut self, output: &str) -> Status {
        let Ok(report) = serde_json::from_str::<serde_json::Value>(output) else {
            self.diagnostics_open = true;
            return Status::warning(self.strings.repair_check_unreadable());
        };
        let repairs = report.get("repairs").and_then(serde_json::Value::as_array);
        if report.get("schema").and_then(serde_json::Value::as_u64) != Some(1)
            || report.get("mode").and_then(serde_json::Value::as_str) != Some("check")
            || repairs.is_none()
        {
            self.diagnostics_open = true;
            return Status::warning(self.strings.repair_check_unreadable());
        }
        let repairs = repairs.expect("validated repair array");
        if repairs.is_empty() {
            self.check_upgrade_runtime();
            return Status::info(self.strings.no_safe_repairs_available());
        }
        if repairs.iter().any(|repair| {
            repair.get("status").and_then(serde_json::Value::as_str) != Some("available")
                || repair
                    .get("component")
                    .and_then(serde_json::Value::as_str)
                    .is_none_or(str::is_empty)
                || repair
                    .get("path")
                    .and_then(serde_json::Value::as_str)
                    .is_none_or(str::is_empty)
        }) {
            self.diagnostics_open = true;
            return Status::warning(self.strings.repair_check_unreadable());
        }
        self.installation_repair_preview = Some(report);
        self.installation_repair_dialog_open = true;
        Status::info(self.strings.repair_review_ready())
    }

    pub(crate) fn apply_installation_repairs(&mut self) {
        if self.setup_task.is_some() || self.installation_repair_preview.is_none() {
            return;
        }
        self.start_cli_task(
            vec!["repair".into(), "--apply".into(), "--json".into()],
            self.strings.repair_running().into(),
            self.strings.repair_running().into(),
        );
        if self.setup_task.is_some() {
            self.cli_task_kind = Some("repair-apply".into());
        }
    }

    fn finish_installation_repair_apply(&mut self, output: &str) -> Status {
        let Ok(report) = serde_json::from_str::<serde_json::Value>(output) else {
            self.installation_repair_preview = None;
            self.installation_repair_dialog_open = false;
            self.diagnostics_open = true;
            return Status::warning(self.strings.repair_result_unreadable());
        };
        let repairs = report.get("repairs").and_then(serde_json::Value::as_array);
        let valid_apply_report = report.get("schema").and_then(serde_json::Value::as_u64)
            == Some(1)
            && report.get("mode").and_then(serde_json::Value::as_str) == Some("apply")
            && repairs.is_some_and(|repairs| {
                repairs.iter().all(|repair| {
                    repair.get("status").and_then(serde_json::Value::as_str) == Some("repaired")
                })
            });
        let repairs_applied =
            valid_apply_report && repairs.is_some_and(|repairs| !repairs.is_empty());
        let no_repairs_remained = valid_apply_report && repairs.is_some_and(Vec::is_empty);
        let repaired_components = repairs
            .into_iter()
            .flatten()
            .filter_map(|repair| repair.get("component").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>()
            .join(", ");
        self.installation_repair_preview = None;
        self.installation_repair_dialog_open = false;
        if repairs_applied {
            self.refresh_diagnostics(false);
            Status::info(
                self.strings
                    .repair_completed_components(&repaired_components),
            )
        } else if no_repairs_remained {
            self.refresh_diagnostics(false);
            Status::info(self.strings.repair_already_completed())
        } else {
            self.diagnostics_open = true;
            Status::warning(self.strings.repair_result_unreadable())
        }
    }

    fn finish_upgrade_check(&mut self, output: &str) -> Status {
        let Ok(report) = serde_json::from_str::<serde_json::Value>(output) else {
            self.diagnostics_open = true;
            return Status::error(self.strings.upgrade_check_unreadable());
        };
        let installation_check = report.get("installation_check");
        let installation_check_schema = installation_check
            .and_then(|check| check.get("schema"))
            .and_then(serde_json::Value::as_u64);
        let installation_ready = installation_check
            .and_then(|check| check.get("ready"))
            .and_then(serde_json::Value::as_bool);
        if installation_check_schema != Some(2)
            || installation_check
                .and_then(|check| check.get("level"))
                .and_then(serde_json::Value::as_str)
                != Some("installed")
        {
            self.diagnostics_open = true;
            return Status::error(self.strings.upgrade_check_unreadable());
        }
        if installation_ready != Some(true) {
            self.diagnostics_open = true;
            return Status::warning(self.strings.upgrade_installation_incomplete());
        }
        let active_cli = report
            .get("active_payload_cli")
            .and_then(serde_json::Value::as_str);
        if report
            .get("cli_matches_current_install")
            .and_then(serde_json::Value::as_bool)
            == Some(false)
        {
            self.diagnostics_open = true;
            return Status::warning(self.strings.upgrade_cli_mismatch(active_cli));
        }
        match report
            .get("runtime_action")
            .and_then(serde_json::Value::as_str)
        {
            Some("restart_daemon_service") => {
                let unit = report
                    .get("restart_process")
                    .and_then(|process| process.get("unit"))
                    .and_then(serde_json::Value::as_str);
                if let Some(unit) = unit {
                    self.service_restart_unit = Some(unit.to_owned());
                    self.service_restart_reset_portal_token = false;
                    self.service_restart_confirm_open = true;
                    Status::warning(self.strings.upgrade_restart_available())
                } else {
                    self.diagnostics_open = true;
                    Status::warning(self.strings.upgrade_restart_unmanaged())
                }
            }
            Some("restart_daemon_manually") => {
                self.diagnostics_open = true;
                Status::warning(self.strings.upgrade_restart_unmanaged())
            }
            Some("run_current_install_cli" | "verify_current_install_cli") => {
                self.diagnostics_open = true;
                Status::warning(self.strings.upgrade_cli_mismatch(active_cli))
            }
            Some("none") => {
                self.refresh_diagnostics(false);
                match upgrade_gnome_extension_state(&report) {
                    UpgradeGnomeExtension::Current => {
                        Status::success(self.strings.upgrade_build_current())
                    }
                    UpgradeGnomeExtension::LogoutRequired => {
                        self.upgrade_logout_prompt_open = true;
                        Status::warning(self.strings.upgrade_gnome_logout_required())
                    }
                    UpgradeGnomeExtension::UpdateRequired => {
                        self.diagnostics_open = true;
                        Status::warning(self.strings.upgrade_gnome_update_required())
                    }
                    UpgradeGnomeExtension::Unknown => {
                        self.diagnostics_open = true;
                        Status::warning(self.strings.upgrade_gnome_extension_unknown())
                    }
                }
            }
            _ => {
                self.diagnostics_open = true;
                Status::warning(self.strings.upgrade_check_unreadable())
            }
        }
    }

    /// After an upgrade, GNOME Shell keeps running the previous extension
    /// build until the next login. Offer the logout, or let the user
    /// postpone it; expansion keeps working meanwhile.
    pub(crate) fn render_upgrade_logout_prompt(&mut self, ctx: &egui::Context) {
        if !self.upgrade_logout_prompt_open {
            return;
        }
        egui::Modal::new(egui::Id::new("upgrade_gnome_logout")).show(ctx, |ui| {
            ui.set_width(430.0);
            ui.heading(self.strings.upgrade_gnome_logout_title());
            ui.add_space(6.0);
            ui.label(self.strings.upgrade_gnome_logout_body());
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let palette = Palette::for_pack(self.colorpack, self.dark_mode);
                if theme::primary_button(ui, &palette, self.strings.upgrade_gnome_logout_now())
                    .clicked()
                {
                    self.upgrade_logout_prompt_open = false;
                    self.request_gnome_logout();
                }
                if ui
                    .button(self.strings.upgrade_gnome_logout_later())
                    .clicked()
                {
                    self.upgrade_logout_prompt_open = false;
                }
            });
        });
    }

    /// Ask GNOME to log out. `gnome-session-quit` shows GNOME's own
    /// confirmation, so unsaved work elsewhere is never closed silently.
    pub(crate) fn request_gnome_logout(&mut self) {
        if self.logout_request.is_some() {
            return;
        }
        match std::process::Command::new("gnome-session-quit")
            .arg("--logout")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(mut child) => {
                let (sender, receiver) = mpsc::sync_channel(1);
                thread::spawn(move || {
                    let _ = sender.send(child.wait().is_ok_and(|status| status.success()));
                });
                self.logout_request = Some(receiver);
            }
            Err(_) => self.status = Status::warning(self.strings.gnome_logout_unavailable()),
        }
    }

    /// Report a logout request that GNOME's session manager did not accept,
    /// with how to log out by hand. A successful request has GNOME show its
    /// own confirmation; cancelling it there is not an error and leaves the
    /// session as it was, so it is not reported.
    pub(crate) fn poll_logout_request(&mut self, ctx: &egui::Context) {
        let Some(receiver) = self.logout_request.as_ref() else {
            return;
        };
        match receiver.try_recv() {
            Ok(accepted) => {
                self.logout_request = None;
                if !logout_request_succeeded(Some(accepted)) {
                    self.status = Status::warning(self.strings.gnome_logout_unavailable());
                }
            }
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.logout_request = None;
                self.status = Status::warning(self.strings.gnome_logout_unavailable());
            }
        }
    }

    /// Give the Quick Picker the default global shortcut through
    /// `wayexpand shortcut set`, which refuses a combination already in use.
    pub(crate) fn set_picker_shortcut(&mut self) {
        self.picker_shortcut_error = None;
        self.start_cli_task(
            vec!["shortcut".into(), "set".into(), "--json".into()],
            self.strings.shortcut_setting().into(),
            self.strings.shortcut_set_done().into(),
        );
        if self.setup_task.is_some() {
            self.cli_task_kind = Some("picker-shortcut".into());
        }
    }

    pub(crate) fn retry_gnome_source_activation(&mut self) {
        self.start_cli_task(
            vec!["repair".into(), "--gnome-input-source".into()],
            self.strings.setup_selecting_gnome().into(),
            self.strings.setup_gnome_selected_refreshing().into(),
        );
        if self.setup_task.is_some() {
            self.cli_task_kind = Some("gnome-source-repair".into());
        }
    }

    pub(crate) fn start_cli_task(
        &mut self,
        arguments: Vec<String>,
        running_message: String,
        success_message: String,
    ) {
        if self.setup_task.is_some() {
            return;
        }
        // Tests record the command instead of running a real CLI.
        #[cfg(test)]
        if CLI_TASKS_FOR_TEST.with(|recorded| {
            let mut recorded = recorded.borrow_mut();
            recorded
                .as_mut()
                .map(|tasks| tasks.push(arguments.clone()))
                .is_some()
        }) {
            return;
        }
        let is_trial_status = arguments
            .iter()
            .map(String::as_str)
            .eq(["setup", "--trial-status"]);
        let is_setup_recovery = arguments
            .first()
            .is_some_and(|argument| argument == "setup")
            && arguments.iter().any(|argument| argument == "--recover");
        let is_setup = arguments
            .first()
            .is_some_and(|argument| argument == "setup")
            && !is_trial_status;
        let is_setup_preflight = arguments
            .iter()
            .map(String::as_str)
            .eq(["ibus", "status", "--json"]);
        if is_setup && !is_setup_recovery {
            self.setup_failure_report = None;
            self.setup_failure_report_open = false;
            self.setup_failure_report_copied = false;
        }
        self.cli_task_kind = None;
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let worker_is_setup = is_setup;
        let worker_is_setup_preflight = is_setup_preflight;
        let worker_config_path = self.path.clone();
        let task_progress = Arc::new(Mutex::new(None));
        let worker_progress = Arc::clone(&task_progress);
        let cli = runtime::cli_executable();
        let spawned = thread::Builder::new()
            .name("wayexpand-cli-task".into())
            .spawn(move || {
                let result = (|| {
                    let mut command = std::process::Command::new(&cli);
                    configure_cli_task_command(&mut command, &worker_config_path);
                    configure_process_group(&mut command);
                    let mut child = command
                        .args(&arguments)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::piped())
                        .stderr(std::process::Stdio::piped())
                        .spawn()
                        .map_err(|error| {
                            if error.kind() == std::io::ErrorKind::NotFound {
                                format!("could not find the `wayexpand` CLI at {} or on PATH; install WayExpand's CLI package and reopen the GUI", cli.display())
                            } else {
                                format!("could not start WayExpand command: {error}")
                            }
                        })?;
                    let mut stdout = child
                        .stdout
                        .take()
                        .ok_or_else(|| "setup stdout was not captured".to_owned())?;
                    let mut stderr = child
                        .stderr
                        .take()
                        .ok_or_else(|| "setup stderr was not captured".to_owned())?;
                    let child_pid = child.id();
                    let mut supervisor = ChildSupervisor::new(child);
                    set_nonblocking(&stdout)?;
                    set_nonblocking(&stderr)?;
                    let mut stdout_bytes = Vec::new();
                    let mut stderr_bytes = Vec::new();
                    let mut stdout_eof = false;
                    let mut stderr_eof = false;
                    let started = Instant::now();
                    let mut authorization = AuthorizationClock::default();
                    // When setup was asked to stop, and why. Setup is asked
                    // with SIGTERM so it can undo its changes; it is only
                    // killed if that takes longer than SETUP_ROLLBACK_GRACE.
                    let mut stop_requested: Option<(Instant, String)> = None;
                    let status = loop {
                        if !stdout_eof {
                            stdout_eof = drain_setup_output(&mut stdout, &mut stdout_bytes)?;
                        }
                        if !stderr_eof {
                            stderr_eof = drain_setup_output(&mut stderr, &mut stderr_bytes)?;
                        }
                        let now = Instant::now();
                        let mut authorization_time = Duration::ZERO;
                        if worker_is_setup {
                            let progress = latest_setup_progress(&stdout_bytes);
                            authorization.observe(
                                progress == Some(SetupProgress::DesktopPermissionRequired),
                                now,
                            );
                            authorization_time = authorization.total(now);
                            *worker_progress
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner) = progress;
                        }
                        let cancelled = worker_cancel.load(Ordering::Acquire);
                        let timed_out = setup_deadline_passed(
                            now.saturating_duration_since(started),
                            authorization_time,
                        );
                        if (cancelled || timed_out) && stop_requested.is_none() {
                            let reason = if cancelled {
                                if worker_is_setup { "Setup cancelled" } else { "Command cancelled" }
                                    .to_owned()
                            } else {
                                format!(
                                    "Command timed out after {} seconds",
                                    now.saturating_duration_since(started).as_secs()
                                )
                            };
                            if !worker_is_setup {
                                supervisor.kill_group();
                                let _ = supervisor.reap();
                                return Err(reason);
                            }
                            // Ask the CLI itself, not its process group, to
                            // stop: it undoes the service changes it made.
                            if let Ok(pid) = libc::pid_t::try_from(child_pid) {
                                // SAFETY: the child is not reaped yet, so the
                                // pid still names it.
                                unsafe { libc::kill(pid, libc::SIGTERM) };
                            }
                            stop_requested = Some((now, reason));
                        }
                        if supervisor.has_exited().map_err(|error| error.to_string())? {
                            let status = finish_setup_process(
                                &mut supervisor,
                                &mut stdout,
                                &mut stderr,
                                &mut stdout_bytes,
                                &mut stderr_bytes,
                                stdout_eof,
                                stderr_eof,
                            )?;
                            if let Some((_, reason)) = &stop_requested {
                                return Err(setup_failure_report(
                                    &stdout_bytes,
                                    &stderr_bytes,
                                    &stopped_setup_reason(reason, &stdout_bytes),
                                ));
                            }
                            break status;
                        }
                        if let Some((requested_at, reason)) = &stop_requested {
                            if now.saturating_duration_since(*requested_at) >= SETUP_ROLLBACK_GRACE {
                                supervisor.kill_group();
                                let _ = supervisor.reap();
                                return Err(setup_failure_report(
                                    &stdout_bytes,
                                    &stderr_bytes,
                                    &format!(
                                        "{reason}. Setup did not finish undoing its changes within {} seconds and was stopped; WayExpand finishes undoing them the next time setup runs, or run `wayexpand setup --recover`.",
                                        SETUP_ROLLBACK_GRACE.as_secs()
                                    ),
                                ));
                            }
                        }
                        thread::sleep(Duration::from_millis(50));
                    };
                    if worker_is_setup_preflight {
                        Ok(String::from_utf8_lossy(&stdout_bytes).into_owned())
                    } else if status.success() {
                        Ok(Self::setup_output_text(&stdout_bytes))
                    } else if worker_is_setup {
                        Err(setup_failure_report(
                            &stdout_bytes,
                            &stderr_bytes,
                            &format!("Setup exited with status {}", status),
                        ))
                    } else {
                        Err(Self::setup_output_text(&stderr_bytes))
                    }
                })();
                let _ = sender.send(result);
            });
        match spawned {
            Ok(_) => {
                if !is_trial_status {
                    self.status = Status::info(running_message.clone());
                }
                self.setup_task = Some(SetupTask {
                    receiver,
                    cancel,
                    progress: task_progress,
                    success_message,
                    running_message,
                    permission_shown: std::cell::Cell::new(false),
                    is_setup: is_setup && !is_setup_recovery,
                });
            }
            Err(error) => {
                if is_setup_recovery {
                    if let Some(report) = &mut self.setup_failure_report {
                        report.push_str("\n\n--- recovery attempt ---\n");
                        report.push_str(&redact_setup_text(&error.to_string()));
                    }
                    self.setup_failure_report_open = true;
                    self.status = Status::warning(self.strings.setup_recovery_failed());
                } else if is_setup {
                    let report = setup_failure_report(
                        &[],
                        error.to_string().as_bytes(),
                        "Could not start the setup worker",
                    );
                    let summary = setup_failure_summary(&report, &self.strings);
                    self.setup_failure_report = Some(report);
                    self.setup_failure_report_open = true;
                    self.setup_failure_report_copied = false;
                    self.diagnostics_open = true;
                    self.status = Status::error(self.strings.status_setup_failed(&summary));
                } else {
                    self.status =
                        Status::error(self.strings.status_setup_failed(&error.to_string()));
                }
            }
        }
    }

    pub(crate) fn setup_output_text(bytes: &[u8]) -> String {
        let output = visible_setup_output(bytes);
        let lines = output.lines().collect::<Vec<_>>();
        if let Some(result) = lines
            .iter()
            .find(|line| line.trim_start().starts_with("DESKTOP TEST RESULT:"))
        {
            let details = lines
                .iter()
                .filter(|line| {
                    let line = line.trim_start();
                    line.starts_with("Capture [")
                        || line.starts_with("Output activity [")
                        || line.starts_with("Correlation [")
                        || line.starts_with("Test scope:")
                        || line.starts_with("Problem:")
                        || line.starts_with("Next:")
                })
                .take(4)
                .map(|line| line.trim())
                .collect::<Vec<_>>();
            return if details.is_empty() {
                result.trim().to_owned()
            } else {
                format!("{}\n{}", result.trim(), details.join("\n"))
            };
        }
        if let Some(result) = lines
            .iter()
            .find(|line| line.trim_start().starts_with("SETUP RESULT:"))
        {
            let detail = lines
                .iter()
                .find(|line| line.trim_start().starts_with("Next:"))
                .or_else(|| {
                    lines.iter().find(|line| {
                        line.trim_start()
                            .starts_with("A real expansion was user-confirmed")
                    })
                });
            return detail.map_or_else(
                || result.trim().to_owned(),
                |detail| format!("{}\n{}", result.trim(), detail.trim()),
            );
        }
        lines
            .into_iter()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default()
            .trim()
            .trim_start_matches("Error: ")
            .to_owned()
    }

    fn setup_completion_status(
        strings: &Strings,
        output: &str,
        fallback: String,
    ) -> (Status, bool) {
        if output
            .lines()
            .any(|line| line.trim() == "Summary: Setup was cancelled.")
        {
            let rollback_confirmed = output.lines().any(|line| {
                line.trim() == "Rollback: Succeeded, or no persistent changes required rollback."
            });
            (
                Status::warning(strings.status_setup_cancelled()),
                !rollback_confirmed,
            )
        } else if setup_paused_for_logout(output) {
            (
                Status::warning(strings.setup_needs_desktop_restart()),
                false,
            )
        } else if output.contains("WX-POLICY-001") {
            (
                Status::warning(strings.setup_replacement_consent_needed()),
                false,
            )
        } else if output
            .lines()
            .any(|line| line.trim() == "DESKTOP TEST RESULT: OUTPUT OBSERVED, AWAITING REVIEW")
        {
            (Status::info(strings.setup_output_observed()), false)
        } else if output.lines().any(|line| {
            matches!(
                line.trim(),
                "DESKTOP TEST RESULT: INPUT NOT OBSERVED"
                    | "DESKTOP TEST RESULT: NO OUTPUT OUTCOME"
                    | "DESKTOP TEST RESULT: UNCERTAIN OUTPUT"
                    | "DESKTOP TEST RESULT: CONTROLLED GTK TEST FAILED"
                    | "DESKTOP TEST RESULT: CANCELLED"
            )
        }) {
            (
                Status::warning(strings.setup_desktop_test_unverified()),
                true,
            )
        } else if setup_result_awaits_verification(output) {
            (Status::info(strings.setup_configured_untested()), true)
        } else if output
            .lines()
            .any(|line| line.trim() == "SETUP RESULT: WORKING")
        {
            (Status::success(strings.setup_working()), false)
        } else if output
            .lines()
            .any(|line| line.trim() == "SETUP RESULT: ACTION REQUIRED")
        {
            (Status::warning(strings.setup_needs_action()), true)
        } else {
            (
                Status::info(strings.setup_unverified_fallback(&fallback)),
                true,
            )
        }
    }

    pub(crate) fn setup_preflight_result(&mut self, output: &str) -> Status {
        // Consumed by this preflight however it ends, so it can never carry
        // over to a later, ordinary Turn on.
        // Checked again now that the preflight is back: the transaction this
        // run was started for must still be the pending one, or the review
        // is shown instead of continuing on its own.
        // The transaction and the plan it paused with come from one read.
        let finishing =
            std::mem::take(&mut self.finish_paused_setup_transaction).and_then(|transaction| {
                super::first_run::pending_paused_setup(&self.path)
                    .filter(|pending| pending.id == transaction)
            });
        let finishing_paused_setup = finishing.is_some();
        let Ok(report) = serde_json::from_str::<serde_json::Value>(output) else {
            self.diagnostics_open = true;
            return Status::error(self.strings.setup_checks_unreadable());
        };
        // Validate the whole structure before reading any of it: a malformed
        // report goes to diagnostics, never to the review as if valid.
        let Some((registration_needed, blocking_failure)) =
            PreflightReport::parse(&report).map(|parsed| {
                (
                    parsed.registration_needed(),
                    parsed.blocks_unattended_finish(),
                )
            })
        else {
            self.diagnostics_open = true;
            return Status::error(self.strings.setup_checks_incomplete());
        };
        // The consent dialog must show findings from the preflight that
        // opened it, not a potentially older background diagnostics snapshot.
        self.setup_ibus_preflight_report = Some(report);
        self.setup_system_integration_required = registration_needed;
        self.setup_consent_acknowledged =
            self.config.settings.compatibility_mode != wayexpand_core::CompatibilityMode::Off;
        let (finishing_transaction, paused_plan) = finishing
            .map(|pending| (Some(pending.id), pending.plan))
            .unwrap_or_default();
        if finish_paused_setup_without_review(
            finishing_paused_setup,
            self.config.settings.compatibility_mode,
            paused_plan.as_deref(),
            current_setup_build().as_deref(),
            registration_needed,
            blocking_failure,
        ) {
            // Everything this step needs was approved before the logout. The
            // CLI checks the transaction once more under its setup lock.
            self.setup_resume_transaction = finishing_transaction;
            self.start_setup_with_replacement_consent(false, false, Some("ibus"));
            return Status::info(self.strings.setup_finishing_after_logout());
        }
        self.setup_consent_open = true;
        Status::info(self.strings.setup_review_stages())
    }

    pub(crate) fn select_default_desktop_test(&mut self) -> bool {
        if let Some(expansion) = self.current_onboarding_test_snippet() {
            self.desktop_test_trigger = expansion.trigger.clone();
            true
        } else {
            self.desktop_test_trigger.clear();
            false
        }
    }

    fn finish_controlled_desktop_test(&mut self) -> Status {
        let Some(mut review) = self.pending_desktop_test.take() else {
            self.diagnostics_open = true;
            return Status::warning(self.strings.setup_desktop_test_unverified());
        };
        review.application_class = "GTK 3 controlled test field".into();
        let tested_scope = crate::setup_record::Scope {
            route: review.route.as_deref(),
            route_instance: review.route_instance.as_deref(),
            config_revision: Some(&review.config_revision),
            desktop: &review.desktop,
            session: review.session.as_deref(),
            build: &review.build,
        };
        let mut record = crate::setup_record::SetupRecord::machine_verified(
            &review.application_class,
            &tested_scope,
        );
        record.inherit_application_checks(self.setup_record.as_ref());
        let route = self.current_route_label();
        let route_instance = self.current_route_instance();
        let desktop = crate::setup_record::current_desktop();
        let session = crate::setup_record::current_session();
        let build = crate::setup_record::current_build();
        let config_revision = self.config_revision.fingerprint();
        let current_scope = crate::setup_record::Scope {
            route: route.as_deref(),
            route_instance: route_instance.as_deref(),
            config_revision: Some(&config_revision),
            desktop: &desktop,
            session: session.as_deref(),
            build: &build,
        };
        let staleness = record.staleness(&current_scope).or_else(|| {
            if review.daemon_instance_id
                != crate::runtime::status_field(&self.daemon_status, "daemon_instance_id")
            {
                Some(crate::setup_record::Staleness::RouteRestarted)
            } else if review.daemon_config_fingerprint
                != crate::runtime::status_field(&self.daemon_status, "config_fingerprint")
            {
                Some(crate::setup_record::Staleness::ConfigurationChanged)
            } else {
                None
            }
        });
        if let Some(staleness) = staleness {
            self.desktop_test_verified = false;
            self.desktop_test_verified_application = None;
            return Status::warning(
                self.strings
                    .setup_changed_since_test(self.strings.setup_change(&staleness)),
            );
        }

        self.desktop_test_verified = true;
        self.desktop_test_verified_application = Some(review.application_class.clone());
        self.setup_record_saved = crate::setup_record::save(&record).is_ok();
        self.setup_record = Some(record);
        let message = crate::lang::fill(
            self.strings.dg_test_field_observed_exact_output_in_this(),
            &[&review.application_class],
        );
        if !self.setup_record_saved && self.desktop_test_dialog_required {
            self.onboarding_visible = true;
        }
        if self.setup_record_saved {
            self.finish_confirmed_setup_test(
                Status::success(message),
                review
                    .daemon_instance_id
                    .as_deref()
                    .zip(review.daemon_config_fingerprint.as_deref()),
            )
        } else {
            Status::warning(format!(
                "{message} {}",
                self.strings.verification_not_saved()
            ))
        }
    }

    /// Finalize first-run state only after its durable route-trial record is
    /// cleared. The UI has observed a real insertion, but a failed cleanup
    /// must leave the rollback action visible and onboarding incomplete.
    pub(crate) fn finish_confirmed_setup_test(
        &mut self,
        success: Status,
        tested_identity: Option<(&str, &str)>,
    ) -> Status {
        if self.setup_unverified_rollback_available {
            self.start_cli_task(
                unverified_trial_acceptance_arguments(tested_identity),
                self.strings.setup_desktop_test_running().into(),
                self.strings.setup_working().into(),
            );
            if self.setup_task.is_some() {
                self.cli_task_kind = Some("accept-unverified".into());
                return Status::info(self.strings.setup_finalizing_verified_route());
            }
            self.onboarding_visible = true;
            self.test_expansion_dialog_open = true;
            return Status::warning(self.strings.setup_verified_route_cleanup_pending());
        }
        if self.desktop_test_dialog_required || self.onboarding_visible {
            self.onboarding_visible = true;
            self.finish_onboarding();
        }
        success
    }

    /// Show the matcher preview for the same saved snippet used by the
    /// onboarding desktop test. Preserve unsaved editor work rather than
    /// silently switching the selected snippet underneath the user.
    pub(crate) fn open_onboarding_matcher_preview(&mut self) {
        if self.draft_is_dirty() {
            self.status = Status::warning(self.strings.status_save_before_matcher_preview());
            return;
        }
        let Some(expansion) = self.current_onboarding_test_snippet() else {
            self.status = Status::warning(self.strings.status_create_test_expansion_first());
            return;
        };
        let Some(index) = self
            .config
            .expansion
            .iter()
            .position(|candidate| candidate.id == expansion.id)
        else {
            self.status = Status::warning(self.strings.status_create_test_expansion_first());
            return;
        };

        self.select(index);
        self.invalidate_preview();
        self.playground.clear();
        self.playground.invalidate();
        self.try_live_open = true;
        self.status = Status::info(self.strings.matcher_preview_scope());
    }

    pub(crate) fn start_desktop_test(&mut self, trigger: String, replacement: String) {
        if self.setup_task.is_some() {
            return;
        }
        // This label is only report metadata. The test records observed focus
        // separately, so users do not need to classify their toolkit or app.
        let application_class = "focused application".to_owned();
        self.desktop_test_verified = false;
        self.desktop_test_verified_application = None;
        let mut arguments = vec![
            "debug".into(),
            "--test".into(),
            trigger.clone(),
            "--focus-confirmed".into(),
            "--observe-only".into(),
        ];
        // First-run uses the dedicated GTK field, whose contents can be
        // checked exactly without recording them. Diagnostics leaves focus
        // with the user and observes the selected application instead of
        // silently opening GTK.
        if should_use_controlled_setup_test(
            self.desktop_test_dialog_required,
            self.active_route_is_application_scoped(),
        ) {
            arguments.push("--controlled-client".into());
        }
        let tested_identity = daemon_test_identity(&self.daemon_status);
        self.pending_desktop_test = Some(DesktopTestReview {
            trigger,
            replacement,
            application_class,
            route: self.current_route_label(),
            route_instance: self.current_route_instance(),
            desktop: crate::setup_record::current_desktop(),
            session: crate::setup_record::current_session(),
            build: crate::setup_record::current_build(),
            config_revision: self.config_revision.fingerprint(),
            daemon_instance_id: tested_identity.as_ref().map(|(id, _)| id.clone()),
            daemon_config_fingerprint: tested_identity.map(|(_, fingerprint)| fingerprint),
            capture_activity_observed: false,
            output_activity_observed: false,
        });
        self.start_cli_task(
            arguments,
            self.strings.setup_desktop_test_running().into(),
            self.strings.setup_desktop_test_finished().into(),
        );
        if self.setup_task.is_some() {
            self.cli_task_kind = Some("desktop-test".into());
        } else {
            self.pending_desktop_test = None;
            self.diagnostics_open = true;
        }
    }

    pub(crate) fn rollback_unverified_setup(&mut self) {
        if self.setup_task.is_some() || !self.setup_unverified_rollback_available {
            return;
        }
        self.start_cli_task(
            vec!["setup".into(), "--rollback-unverified".into()],
            self.strings.setup_restoring_previous_route().into(),
            self.strings.setup_previous_route_restored().into(),
        );
        if self.setup_task.is_some() {
            self.cli_task_kind = Some("rollback-unverified".into());
        }
    }

    pub(crate) fn recover_setup_after_failure(&mut self) {
        if self.setup_task.is_some()
            || !self
                .setup_failure_report
                .as_deref()
                .is_some_and(setup_failure_offers_recovery)
        {
            return;
        }
        self.start_cli_task(
            vec!["setup".into(), "--recover".into()],
            self.strings.setup_recovery_running().into(),
            self.strings.setup_recovery_finished().into(),
        );
        if self.setup_task.is_some() {
            self.cli_task_kind = Some("setup-recover".into());
        }
    }

    pub(crate) fn quarantine_unreadable_setup_journal(&mut self) {
        if self.setup_task.is_some()
            || !self
                .setup_failure_report
                .as_deref()
                .is_some_and(setup_failure_offers_quarantine)
        {
            return;
        }
        self.start_cli_task(
            vec!["setup".into(), "--quarantine-journal".into()],
            self.strings.setup_quarantine_running().into(),
            self.strings.setup_journal_preserved().into(),
        );
        if self.setup_task.is_some() {
            self.cli_task_kind = Some("quarantine-journal".into());
        }
    }

    /// Start the advanced raw-capture route only after the user has accepted
    /// the explicit global-keyboard privacy warning in the dialog.
    pub(crate) fn start_evdev_compatibility_setup(&mut self) {
        if self.setup_task.is_some() || !self.evdev_setup_acknowledged {
            return;
        }
        self.evdev_setup_open = false;
        self.start_cli_task(
            vec![
                "setup".into(),
                "--mode".into(),
                "maximum".into(),
                "--apply".into(),
                "--yes".into(),
                "--accept-raw-capture".into(),
            ],
            self.strings.status_setup_running().into(),
            self.strings.status_setup_done().into(),
        );
        if self.setup_task.is_some() {
            self.cli_task_kind = Some("evdev-setup".into());
        }
        self.evdev_setup_acknowledged = false;
    }

    pub(crate) fn cancel_setup(&mut self) {
        if let Some(task) = self.setup_task.as_ref() {
            task.cancel.store(true, Ordering::Release);
            self.status = Status::info(self.strings.status_setup_cancelling());
        }
    }

    pub(crate) fn poll_setup(&mut self, ctx: &egui::Context) {
        let Some(task) = self.setup_task.as_ref() else {
            return;
        };
        match task.receiver.try_recv() {
            Ok(result) => {
                let success_message = task.success_message.clone();
                let is_setup = task.is_setup;
                self.setup_task = None;
                let previous_status = self.status.clone();
                self.status = match result {
                    Ok(output) => {
                        if is_setup {
                            self.setup_unverified_rollback_available =
                                has_durable_unverified_route_snapshot(&output);
                        }
                        let onboarding_state_error =
                            if is_setup && setup_result_awaits_verification(&output) {
                                self.require_desktop_test()
                            } else {
                                None
                            };
                        if is_setup {
                            self.gnome_setup_resume_pending =
                                crate::gnome_setup_resume_pending_for_current_session(
                                    &self.path,
                                    self.compositor,
                                );
                        }
                        let task_kind = self.cli_task_kind.take();
                        if !matches!(
                            task_kind.as_deref(),
                            Some("setup-preflight" | "trial-status")
                        ) {
                            self.last_cli_task_output = Some(output.clone());
                        }
                        if task_kind.as_deref() == Some("setup-preflight") {
                            self.setup_preflight_result(&output)
                        } else if task_kind.as_deref() == Some("trial-status") {
                            let pending = has_pending_unverified_trial(&output);
                            self.setup_unverified_rollback_available = pending;
                            if pending {
                                self.desktop_test_dialog_required = true;
                                self.test_expansion_dialog_open = true;
                                self.onboarding_visible = true;
                                Status::warning(
                                    self.strings.setup_unverified_route_can_be_restored(),
                                )
                            } else if has_pending_interrupted_setup(&output) {
                                self.setup_failure_report =
                                    Some(interrupted_setup_failure_report());
                                self.setup_failure_report_open = true;
                                self.setup_failure_report_copied = false;
                                Status::warning(self.strings.setup_recovery_pending())
                            } else {
                                previous_status
                            }
                        } else if task_kind.as_deref() == Some("upgrade-check") {
                            self.finish_upgrade_check(&output)
                        } else if task_kind.as_deref() == Some("accept-unverified") {
                            self.setup_unverified_rollback_available = false;
                            if self.desktop_test_dialog_required || self.onboarding_visible {
                                self.onboarding_visible = true;
                                self.finish_onboarding();
                            }
                            self.refresh_diagnostics(false);
                            Status::success(self.strings.setup_working())
                        } else if task_kind.as_deref() == Some("rollback-unverified") {
                            self.setup_unverified_rollback_available = false;
                            self.refresh_diagnostics(false);
                            Status::success(self.strings.setup_previous_route_restored())
                        } else if task_kind.as_deref() == Some("setup-recover") {
                            self.setup_failure_report_open = false;
                            self.refresh_diagnostics(false);
                            Status::success(self.strings.setup_recovery_finished())
                        } else if task_kind.as_deref() == Some("quarantine-journal") {
                            let record_preserved =
                                output.contains("WAYEXPAND_SETUP_JOURNAL_QUARANTINED=");
                            self.setup_failure_report =
                                Some(quarantined_setup_journal_report(&output));
                            self.setup_failure_report_open = true;
                            self.setup_failure_report_copied = false;
                            self.refresh_diagnostics(false);
                            if record_preserved {
                                Status::warning(self.strings.setup_journal_preserved())
                            } else {
                                Status::info(self.strings.setup_no_recovery_record())
                            }
                        } else if task_kind.as_deref() == Some("repair-check") {
                            self.finish_installation_repair_check(&output)
                        } else if task_kind.as_deref() == Some("repair-apply") {
                            self.finish_installation_repair_apply(&output)
                        } else if task_kind.as_deref() == Some("login-integration") {
                            match crate::app::first_run::login_integration_startup_line(&output) {
                                Some(line) => Status::warning(
                                    self.strings.login_integration_unsupported_session(&line),
                                ),
                                None => Status::success(success_message),
                            }
                        } else if task_kind.as_deref() == Some("picker-shortcut") {
                            // Saved is not the same as working: say so when
                            // the compositor did not load the shortcut or
                            // could not confirm it.
                            match picker_shortcut_outcome(&output) {
                                PickerShortcutOutcome::Working => {
                                    self.picker_shortcut_error = None;
                                    Status::success(success_message)
                                }
                                PickerShortcutOutcome::PendingReload(reason) => {
                                    let message =
                                        self.strings.shortcut_saved_pending_reload(&reason);
                                    self.picker_shortcut_error = Some(message.clone());
                                    Status::warning(message)
                                }
                                PickerShortcutOutcome::Unverified(reason) => {
                                    let message = self.strings.shortcut_saved_unverified(&reason);
                                    self.picker_shortcut_error = Some(message.clone());
                                    Status::warning(message)
                                }
                            }
                        } else if task_kind.as_deref() == Some("gnome-source-repair") {
                            self.desktop_test_verified = false;
                            self.desktop_test_verified_application = None;
                            if self.desktop_test_dialog_required {
                                Status::info(self.strings.setup_gnome_selected_first_run())
                            } else {
                                Status::info(self.strings.setup_gnome_selected())
                            }
                        } else {
                            match task_kind.as_deref() {
                                Some("restore-check") => {
                                    self.restore_preview = serde_json::from_str(&output).ok();
                                    self.restore_confirmed = false;
                                }
                                Some("restore-apply") => {
                                    self.restore_preview = None;
                                    self.restore_confirmed = false;
                                }
                                _ => {}
                            }
                            if task_kind.as_deref() == Some("desktop-test") {
                                if output.lines().any(|line| {
                                    line.trim()
                                        == "DESKTOP TEST RESULT: VERIFIED IN CONTROLLED GTK 3 FIELD"
                                }) {
                                    self.desktop_test_review = None;
                                    self.desktop_test_review_open = false;
                                    self.diagnostics_open = false;
                                    self.finish_controlled_desktop_test()
                                } else if output.lines().any(|line| {
                                    line.trim()
                                        == "DESKTOP TEST RESULT: OUTPUT OBSERVED, AWAITING REVIEW"
                                }) {
                                    self.desktop_test_review = self.pending_desktop_test.take();
                                    if let Some(review) = &mut self.desktop_test_review {
                                        if output.lines().any(|line| {
                                            line.contains("Test field [")
                                                && line.contains("GTK 3 controlled test field")
                                        }) {
                                            review.application_class =
                                                "GTK 3 controlled test field".into();
                                        }
                                        review.capture_activity_observed =
                                            output.lines().any(|line| {
                                                line.trim_start().starts_with("Capture [")
                                                    && line.contains("ACTIVITY OBSERVED")
                                            });
                                        review.output_activity_observed =
                                            output.lines().any(|line| {
                                                line.trim_start().starts_with("Output activity [")
                                            });
                                    }
                                    self.desktop_test_review_open =
                                        self.desktop_test_review.is_some();
                                    Status::info(self.strings.setup_activity_uncorrelated())
                                } else {
                                    self.pending_desktop_test = None;
                                    self.diagnostics_open = true;
                                    Self::setup_completion_status(
                                        &self.strings,
                                        &output,
                                        success_message,
                                    )
                                    .0
                                }
                            } else {
                                let (status, open_diagnostics) = Self::setup_completion_status(
                                    &self.strings,
                                    &output,
                                    success_message,
                                );
                                if is_setup && setup_result_awaits_verification(&output) {
                                    self.select_default_desktop_test();
                                    self.test_expansion_dialog_open = true;
                                    self.diagnostics_open = false;
                                    if let Some(error) = onboarding_state_error {
                                        Status::warning(
                                            self.strings
                                                .setup_unverified_state_unsaved(error.to_string()),
                                        )
                                    } else {
                                        Status::info(self.strings.setup_configured_unverified())
                                    }
                                } else {
                                    self.diagnostics_open |= open_diagnostics;
                                    status
                                }
                            }
                        }
                    }
                    Err(detail) => {
                        let task_kind = self.cli_task_kind.take();
                        self.pending_desktop_test = None;
                        if task_kind.as_deref() == Some("trial-status") {
                            self.setup_failure_report =
                                Some(unreadable_setup_recovery_report(&detail));
                            self.setup_failure_report_open = true;
                            self.setup_failure_report_copied = false;
                            self.last_cli_task_output = Some(detail);
                            Status::warning(self.strings.setup_recovery_status_unavailable())
                        } else if task_kind.as_deref() == Some("accept-unverified") {
                            self.setup_unverified_rollback_available = true;
                            self.onboarding_visible = true;
                            self.test_expansion_dialog_open = true;
                            self.last_cli_task_output = Some(detail);
                            Status::warning(self.strings.setup_verified_route_cleanup_pending())
                        } else if task_kind.as_deref() == Some("setup-recover") {
                            if let Some(report) = &mut self.setup_failure_report {
                                report.push_str("\n\n--- recovery attempt ---\n");
                                report.push_str(&redact_setup_text(&detail));
                            }
                            self.setup_failure_report_open = true;
                            self.last_cli_task_output = Some(detail);
                            Status::warning(self.strings.setup_recovery_failed())
                        } else if task_kind.as_deref() == Some("quarantine-journal") {
                            if let Some(report) = &mut self.setup_failure_report {
                                report.push_str("\n\n--- quarantine attempt ---\n");
                                report.push_str(&redact_setup_text(&detail));
                            }
                            self.setup_failure_report_open = true;
                            self.last_cli_task_output = Some(detail);
                            Status::warning(self.strings.setup_recovery_failed())
                        } else if is_setup {
                            self.gnome_setup_resume_pending =
                                crate::gnome_setup_resume_pending_for_current_session(
                                    &self.path,
                                    self.compositor,
                                );
                            if self.gnome_setup_resume_pending {
                                self.onboarding_visible = true;
                            }
                            let report = if detail.starts_with("Setup diagnostic report\n") {
                                detail
                            } else {
                                setup_failure_report(
                                    &[],
                                    detail.as_bytes(),
                                    "Setup could not be started",
                                )
                            };
                            let summary = setup_failure_summary(&report, &self.strings);
                            let outcome = Self::setup_completion_status(
                                &self.strings,
                                &report,
                                self.strings.status_setup_failed(&summary),
                            )
                            .0;
                            let (_, open_diagnostics) = Self::setup_completion_status(
                                &self.strings,
                                &report,
                                self.strings.status_setup_failed(&summary),
                            );
                            // A pause for logout is the expected middle of
                            // GNOME setup: show the logout card, not a
                            // failure report.
                            let paused_for_logout =
                                self.gnome_setup_resume_pending && setup_paused_for_logout(&report);
                            self.logout_to_finish_setup = paused_for_logout;
                            self.setup_failure_report = Some(report);
                            self.setup_failure_report_open = !paused_for_logout;
                            self.setup_failure_report_copied = false;
                            self.diagnostics_open = open_diagnostics;
                            outcome
                        } else if task_kind.as_deref() == Some("picker-shortcut") {
                            // Usually a combination already in use; the CLI
                            // names it and suggests another.
                            let reason =
                                detail.trim().trim_start_matches("Error:").trim().to_owned();
                            self.picker_shortcut_error = Some(reason.clone());
                            Status::warning(reason)
                        } else if task_kind.as_deref() == Some("setup-preflight") {
                            self.finish_paused_setup_transaction = None;
                            self.diagnostics_open = true;
                            Status::error(self.strings.setup_could_not_check_stages(&detail))
                        } else if task_kind.as_deref() == Some("upgrade-check") {
                            self.diagnostics_open = true;
                            Status::error(self.strings.upgrade_check_unreadable())
                        } else if task_kind.as_deref() == Some("repair-check") {
                            self.diagnostics_open = true;
                            Status::warning(self.strings.repair_check_unreadable())
                        } else if task_kind.as_deref() == Some("repair-apply") {
                            self.installation_repair_preview = None;
                            self.installation_repair_dialog_open = false;
                            self.diagnostics_open = true;
                            Status::warning(self.strings.repair_result_unreadable())
                        } else if task_kind.as_deref() == Some("portal-reconnect") {
                            self.diagnostics_open = true;
                            Status::error(self.strings.portal_reconnect_failed(&detail))
                        } else if task_kind.as_deref() == Some("gnome-source-repair") {
                            let report = setup_failure_report(
                                &[],
                                detail.as_bytes(),
                                "GNOME input-source activation failed",
                            );
                            let summary = setup_failure_summary(&report, &self.strings);
                            let outcome = Self::setup_completion_status(
                                &self.strings,
                                &report,
                                self.strings.status_setup_failed(&summary),
                            )
                            .0;
                            self.setup_failure_report = Some(report);
                            self.setup_failure_report_open = true;
                            self.setup_failure_report_copied = false;
                            self.diagnostics_open = true;
                            outcome
                        } else {
                            Status::error(self.strings.status_setup_failed(&detail))
                        }
                    }
                };
                self.refresh_diagnostics(false);
            }
            Err(mpsc::TryRecvError::Empty) => {
                let waiting_for_permission = task.is_setup
                    && *task
                        .progress
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        == Some(SetupProgress::DesktopPermissionRequired);
                if waiting_for_permission {
                    self.status = Status::info(self.strings.status_setup_permission_required());
                    task.permission_shown.set(true);
                } else if task.permission_shown.replace(false)
                    && !task.cancel.load(Ordering::Acquire)
                {
                    self.status = Status::info(task.running_message.clone());
                }
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                let is_setup = task.is_setup;
                let task_kind = self.cli_task_kind.take();
                self.setup_task = None;
                if is_setup {
                    let report = setup_failure_report(
                        &[],
                        b"Setup worker stopped unexpectedly",
                        "Setup worker stopped",
                    );
                    let summary = setup_failure_summary(&report, &self.strings);
                    self.setup_failure_report = Some(report);
                    self.setup_failure_report_open = true;
                    self.setup_failure_report_copied = false;
                    self.diagnostics_open = true;
                    self.status = Status::error(self.strings.status_setup_failed(&summary));
                } else if task_kind.as_deref() == Some("setup-preflight") {
                    self.finish_paused_setup_transaction = None;
                    self.diagnostics_open = true;
                    self.status = Status::error(self.strings.setup_preflight_stopped());
                } else if task_kind.as_deref() == Some("upgrade-check") {
                    self.diagnostics_open = true;
                    self.status = Status::error(self.strings.upgrade_check_unreadable());
                } else if task_kind.as_deref() == Some("repair-check") {
                    self.diagnostics_open = true;
                    self.status = Status::warning(self.strings.repair_check_unreadable());
                } else if task_kind.as_deref() == Some("repair-apply") {
                    self.installation_repair_preview = None;
                    self.installation_repair_dialog_open = false;
                    self.diagnostics_open = true;
                    self.status = Status::warning(self.strings.repair_result_unreadable());
                } else if task_kind.as_deref() == Some("portal-reconnect") {
                    self.diagnostics_open = true;
                    self.status = Status::error(
                        self.strings
                            .portal_reconnect_failed("the worker stopped unexpectedly"),
                    );
                } else {
                    self.status = Status::error(self.strings.status_setup_failed("worker stopped"));
                }
            }
        }
    }

    pub(crate) fn start_service_restart(&mut self, unit: String) {
        if self.setup_task.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let worker_unit = unit.clone();
        let spawned = thread::Builder::new()
            .name("wayexpand-service-restart".into())
            .spawn(move || {
                let result = (|| {
                    let active = run_user_systemctl(
                        &["--user", "is-active", "--quiet", worker_unit.as_str()],
                        Duration::from_secs(5),
                        &worker_cancel,
                    )?;
                    if !active.success() {
                        return Err(format!(
                            "{worker_unit} is not active; refusing to start a different route implicitly"
                        ));
                    }
                    let status = run_user_systemctl(
                        &["--user", "restart", worker_unit.as_str()],
                        Duration::from_secs(60),
                        &worker_cancel,
                    )?;
                    if status.success() {
                        Ok(worker_unit)
                    } else {
                        Err(format!("systemctl exited with {status}"))
                    }
                })();
                let _ = sender.send(result);
            });
        match spawned {
            Ok(_) => {
                self.setup_task = Some(SetupTask {
                    receiver,
                    cancel,
                    progress: Arc::new(Mutex::new(None)),
                    success_message: format!("{unit} restarted; refreshing diagnostics."),
                    running_message: String::new(),
                    permission_shown: std::cell::Cell::new(false),
                    is_setup: false,
                });
                self.status = Status::info(self.strings.status_restarting_unit(&unit));
            }
            Err(error) => {
                self.status = Status::error(self.strings.status_restart_failed(error.to_string()))
            }
        }
    }

    /// Ask before restarting the active typing service so a revoked desktop
    /// portal session can be opened again and request permission afresh.
    pub(crate) fn confirm_portal_reconnect(&mut self) {
        if self.setup_task.is_some()
            || self.daemon_reachable != Some(true)
            || self.route_state != Some(runtime::RouteState::PortalRevoked)
        {
            self.diagnostics_open = true;
            self.refresh_diagnostics(false);
            self.status = Status::warning(self.strings.portal_reconnect_unavailable());
            return;
        }
        let status = crate::runtime::parse_daemon_status(&self.daemon_status);
        if status.status_schema() != Some(wayexpand_core::CONTROL_STATUS_SCHEMA)
            || !status.field_is_unique("source")
        {
            self.diagnostics_open = true;
            self.status = Status::warning(self.strings.portal_reconnect_unavailable());
            return;
        }
        let unit = match status.field("source") {
            Some("evdev") => "wayexpand-evdev.service",
            Some("input-method" | "input-method-v2") => "wayexpand-input-method.service",
            _ => {
                self.diagnostics_open = true;
                self.status = Status::warning(self.strings.portal_reconnect_unavailable());
                return;
            }
        };
        self.service_restart_unit = Some(unit.to_owned());
        self.service_restart_reset_portal_token = true;
        self.service_restart_confirm_open = true;
    }

    pub(crate) fn start_portal_reconnect(&mut self, unit: String) {
        if self.setup_task.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let worker_unit = unit.clone();
        let config_path = self.path.clone();
        let spawned = thread::Builder::new()
            .name("wayexpand-portal-reconnect".into())
            .spawn(move || {
                let result = (|| {
                    let active = run_user_systemctl(
                        &["--user", "is-active", "--quiet", worker_unit.as_str()],
                        Duration::from_secs(5),
                        &worker_cancel,
                    )?;
                    if !active.success() {
                        return Err(format!(
                            "{worker_unit} is not active; refusing to start a different route implicitly"
                        ));
                    }
                    let portal_token_path =
                        active_service_portal_token_path(&worker_unit, &worker_cancel)?;
                    let stopped = run_user_systemctl(
                        &["--user", "stop", worker_unit.as_str()],
                        Duration::from_secs(60),
                        &worker_cancel,
                    );
                    if !matches!(stopped, Ok(status) if status.success()) {
                        let never_cancel = AtomicBool::new(false);
                        let restored = run_user_systemctl(
                            &["--user", "start", worker_unit.as_str()],
                            Duration::from_secs(60),
                            &never_cancel,
                        );
                        let stop_detail = match stopped {
                            Ok(status) => format!("systemctl stop exited with {status}"),
                            Err(error) => error,
                        };
                        return Err(format!(
                            "could not stop {worker_unit}: {stop_detail}; service restore {}",
                            if matches!(restored, Ok(status) if status.success()) {
                                "completed"
                            } else {
                                "failed"
                            }
                        ));
                    }
                    if let Err(error) = run_portal_token_reset(
                        &config_path,
                        &portal_token_path,
                        Duration::from_secs(15),
                        &worker_cancel,
                    ) {
                        let never_cancel = AtomicBool::new(false);
                        let restored = run_user_systemctl(
                            &["--user", "start", worker_unit.as_str()],
                            Duration::from_secs(60),
                            &never_cancel,
                        );
                        return Err(format!(
                            "could not clear the saved portal permission: {error}; service restore {}",
                            if matches!(restored, Ok(status) if status.success()) {
                                "completed"
                            } else {
                                "failed"
                            }
                        ));
                    }
                    // Once stopped and the stale token is removed, finish the
                    // start even if the user closes the progress UI. Leaving
                    // the typing service down would be a worse recovery state.
                    let never_cancel = AtomicBool::new(false);
                    let started = run_user_systemctl(
                        &["--user", "start", worker_unit.as_str()],
                        Duration::from_secs(60),
                        &never_cancel,
                    )?;
                    if started.success() {
                        Ok(worker_unit)
                    } else {
                        Err(format!(
                            "portal permission was cleared, but systemctl could not start {worker_unit} ({started})"
                        ))
                    }
                })();
                let _ = sender.send(result);
            });
        match spawned {
            Ok(_) => {
                self.cli_task_kind = Some("portal-reconnect".into());
                self.setup_task = Some(SetupTask {
                    receiver,
                    cancel,
                    progress: Arc::new(Mutex::new(None)),
                    success_message: self.strings.portal_reconnect_reset_done().into(),
                    running_message: String::new(),
                    permission_shown: std::cell::Cell::new(false),
                    is_setup: false,
                });
                self.status = Status::info(self.strings.portal_reconnect_resetting());
            }
            Err(error) => {
                self.service_restart_unit = None;
                self.service_restart_reset_portal_token = false;
                self.status = Status::error(self.strings.portal_reconnect_failed(&format!(
                    "could not start reconnect worker: {error}"
                )));
            }
        }
    }

    /// The "Turn on WayExpand" call to action, shown while no daemon runs.
    pub(crate) fn turn_on_button(&mut self, ui: &mut egui::Ui, palette: &Palette, primary: bool) {
        let running = self.setup_task.is_some();
        let response = ui
            .add_enabled_ui(!running, |ui| {
                let label = if running {
                    self.strings.turning_on()
                } else {
                    self.strings.turn_on()
                };
                if primary {
                    theme::primary_button(ui, palette, label)
                } else {
                    theme::secondary_button(ui, palette, label)
                }
            })
            .inner
            .on_hover_text(self.strings.turn_on_tooltip());
        if response.clicked() {
            self.start_guided_setup();
        }
        if running && ui.small_button(self.strings.cancel()).clicked() {
            self.cancel_setup();
        }
    }

    pub(crate) fn render_setup_consent(&mut self, ctx: &egui::Context) {
        if !self.setup_consent_open {
            self.ibus_package_command_copied = false;
            return;
        }
        // After copying the install command the user goes to a terminal;
        // check again by itself when they come back to this window.
        let focused = ctx.input(|input| input.viewport().focused).unwrap_or(true);
        let focus_regained = focused && !self.setup_window_was_focused;
        self.setup_window_was_focused = focused;
        if focus_regained && self.ibus_package_command_copied {
            self.recheck_ibus_setup_preflight();
            if !self.setup_consent_open {
                return;
            }
        }
        let compositor = self.compositor;
        let (input_title, input_detail, tracking_title, tracking_detail) = match compositor {
            wayexpand_backend_selection::Compositor::Gnome => (
                self.strings.setup_gnome_input(),
                self.strings.setup_gnome_input_detail(),
                self.strings.setup_gnome_tracking(),
                self.strings.setup_gnome_tracking_detail(),
            ),
            wayexpand_backend_selection::Compositor::KdePlasma => (
                self.strings.setup_kde_input(),
                self.strings.setup_kde_input_detail(),
                self.strings.setup_kde_tracking(),
                self.strings.setup_tracking_detail(),
            ),
            compositor => (
                self.strings.setup_other_input(),
                self.strings.setup_other_input_detail(),
                self.strings.setup_other_tracking(),
                if compositor == wayexpand_backend_selection::Compositor::Unknown {
                    self.strings.setup_unknown_tracking_detail()
                } else {
                    self.strings.setup_other_tracking_detail()
                },
            ),
        };
        let show_tracking_step = compositor == wayexpand_backend_selection::Compositor::Gnome
            || self
                .config
                .expansion
                .iter()
                .any(|expansion| expansion.enabled && !expansion.app_filter.is_empty());
        let mut checks = vec![
            ("tools", self.strings.setup_check_tools()),
            ("component", self.strings.setup_check_component()),
            ("manifest", self.strings.setup_check_manifest()),
            ("manifest-scope", self.strings.setup_check_manifest_scope()),
            ("registered", self.strings.setup_check_registered()),
        ];
        if compositor == wayexpand_backend_selection::Compositor::Gnome {
            checks.extend([
                ("gnome-session", self.strings.setup_check_gnome_bridge()),
                (
                    "gnome-source-registered",
                    self.strings.setup_check_gnome_registered(),
                ),
                (
                    "gnome-source-active",
                    self.strings.setup_check_gnome_active(),
                ),
            ]);
        } else {
            checks.extend([
                ("desktop", self.strings.setup_check_desktop()),
                ("selected", self.strings.setup_check_selected()),
            ]);
        }
        checks.extend([
            ("engine", self.strings.setup_check_engine()),
            ("consent", self.strings.setup_check_consent()),
        ]);
        let mut attention = self
            .setup_ibus_preflight_report
            .as_ref()
            .and_then(|report| report.get("checks"))
            .and_then(serde_json::Value::as_array)
            .map(|checks| {
                checks
                    .iter()
                    .filter_map(|check| {
                        let state = check.get("state").and_then(serde_json::Value::as_str)?;
                        if !matches!(state, "fail" | "warn" | "unknown") {
                            return None;
                        }
                        Some((
                            match state {
                                "fail" => "✗",
                                "warn" => "!",
                                _ => "?",
                            },
                            check
                                .get("problem_id")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("")
                                .to_owned(),
                            check
                                .get("title")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("IBus check")
                                .to_owned(),
                            check
                                .get("detail")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("The check did not provide details.")
                                .to_owned(),
                            check
                                .get("fix")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned),
                            copyable_ibus_package_command(check),
                        ))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        attention.sort_by_key(|(symbol, ..)| match *symbol {
            "✗" => 0,
            "!" => 1,
            _ => 2,
        });
        // Put one prioritized action in the default view. The complete list
        // remains available in the expandable checks below for support work.
        attention.truncate(1);
        let mut package_action = None;
        egui::Modal::new(egui::Id::new("ibus_replacement_consent")).show(ctx, |ui| {
            ui.set_width(430.0);
            ui.heading(self.strings.setup_title());
            if !attention.is_empty() {
                ui.add_space(6.0);
                ui.group(|ui| {
                    ui.label(RichText::new(self.strings.setup_review_stages()).strong());
                    for (symbol, problem_id, title, detail, fix, package_command) in &attention {
                        // Only a failed scope check is known to be unsafe; an
                        // unknown result keeps the check's own explanation.
                        let unsafe_shared_registration =
                            *symbol == "✗" && problem_id == "WX-IBUS-MULTIUSER-001";
                        let title = if unsafe_shared_registration {
                            self.strings.setup_system_registration_title()
                        } else {
                            title
                        };
                        let id = if problem_id.is_empty() || unsafe_shared_registration {
                            String::new()
                        } else {
                            format!(" [{problem_id}]")
                        };
                        ui.label(format!("{symbol} {title}{id}"));
                        if unsafe_shared_registration {
                            ui.label(
                                RichText::new(self.strings.setup_system_registration_reason())
                                    .small()
                                    .color(ui.visuals().weak_text_color()),
                            );
                            ui.label(
                                RichText::new(self.strings.setup_system_registration_action())
                                    .small(),
                            );
                        } else {
                            ui.label(
                                RichText::new(detail)
                                    .small()
                                    .color(ui.visuals().weak_text_color()),
                            );
                            if let Some(fix) = fix {
                                ui.label(
                                    RichText::new(format!(
                                        "{} {fix}",
                                        self.strings.setup_check_action()
                                    ))
                                    .small(),
                                );
                            }
                            if let Some(command) = package_command {
                                package_action = package_action.or(package_command_actions(
                                    ui,
                                    &self.strings,
                                    command,
                                ));
                            }
                        }
                    }
                });
            }
            ui.add_space(8.0);
            egui::CollapsingHeader::new(self.strings.setup_checks())
                .default_open(false)
                .show(ui, |ui| {
                    for (id, label) in checks {
                        let preflight_check = self
                            .setup_ibus_preflight_report
                            .as_ref()
                            .and_then(|report| report.get("checks"))
                            .and_then(serde_json::Value::as_array)
                            .and_then(|checks| {
                                checks.iter().find(|check| {
                                    check.get("id").and_then(serde_json::Value::as_str) == Some(id)
                                })
                            });
                        let (state, check_detail, check_fix, package_command) = if self
                            .setup_ibus_preflight_report
                            .is_some()
                        {
                            match preflight_check {
                                Some(check) => {
                                    let state = match check
                                        .get("state")
                                        .and_then(serde_json::Value::as_str)
                                    {
                                        Some("pass") => Some(
                                            wayexpand_backend_ibus::chain::IbusCheckState::Pass,
                                        ),
                                        Some("warn") => Some(
                                            wayexpand_backend_ibus::chain::IbusCheckState::Warn,
                                        ),
                                        Some("fail") => Some(
                                            wayexpand_backend_ibus::chain::IbusCheckState::Fail,
                                        ),
                                        Some("skip") => Some(
                                            wayexpand_backend_ibus::chain::IbusCheckState::Skip,
                                        ),
                                        Some("unknown") => Some(
                                            wayexpand_backend_ibus::chain::IbusCheckState::Unknown,
                                        ),
                                        _ => None,
                                    };
                                    (
                                        state,
                                        check
                                            .get("detail")
                                            .and_then(serde_json::Value::as_str)
                                            .unwrap_or(
                                            "The preflight did not include details for this check.",
                                        ),
                                        check.get("fix").and_then(serde_json::Value::as_str),
                                        copyable_ibus_package_command(check),
                                    )
                                }
                                None => (
                                    Some(wayexpand_backend_ibus::chain::IbusCheckState::Unknown),
                                    "The preflight did not report this check.",
                                    None,
                                    None,
                                ),
                            }
                        } else if let Some(check) =
                            self.ibus_route.as_ref().and_then(|report| report.check(id))
                        {
                            (
                                Some(check.state),
                                check.detail.as_str(),
                                check.fix.as_deref(),
                                wayexpand_backend_ibus::chain::ibus_package_install_for(check)
                                    .and_then(|install| {
                                        allowed_ibus_package_command(install.command)
                                    }),
                            )
                        } else {
                            (
                                Some(wayexpand_backend_ibus::chain::IbusCheckState::Unknown),
                                "No current IBus diagnostic is available for this check.",
                                None,
                                None,
                            )
                        };
                        let (symbol, detail) = match state {
                            Some(wayexpand_backend_ibus::chain::IbusCheckState::Pass) => {
                                ("✓", self.strings.setup_state_ready())
                            }
                            Some(wayexpand_backend_ibus::chain::IbusCheckState::Warn) => {
                                ("!", self.strings.setup_state_warn())
                            }
                            Some(wayexpand_backend_ibus::chain::IbusCheckState::Fail) => {
                                ("✗", self.strings.setup_state_fail())
                            }
                            Some(wayexpand_backend_ibus::chain::IbusCheckState::Skip) => {
                                ("·", self.strings.setup_state_skip())
                            }
                            _ => ("·", self.strings.setup_state_unknown()),
                        };
                        ui.label(format!("{symbol} {label}: {detail}"));
                        if matches!(
                            state,
                            Some(
                                wayexpand_backend_ibus::chain::IbusCheckState::Warn
                                    | wayexpand_backend_ibus::chain::IbusCheckState::Fail
                                    | wayexpand_backend_ibus::chain::IbusCheckState::Skip
                                    | wayexpand_backend_ibus::chain::IbusCheckState::Unknown
                            )
                        ) {
                            ui.indent(("ibus-check-detail", id), |ui| {
                                ui.label(
                                    RichText::new(check_detail)
                                        .small()
                                        .color(ui.visuals().weak_text_color()),
                                );
                                if let Some(fix) = check_fix {
                                    ui.label(
                                        RichText::new(format!(
                                            "{} {fix}",
                                            self.strings.setup_check_action()
                                        ))
                                        .small(),
                                    );
                                }
                                if let Some(command) = package_command {
                                    package_action = package_action.or(package_command_actions(
                                        ui,
                                        &self.strings,
                                        command,
                                    ));
                                }
                            });
                        }
                    }
                });
            ui.add_space(8.0);
            let mut steps = vec![
                (
                    "1",
                    self.strings.setup_step_prepare(),
                    self.strings.setup_step_prepare_detail(),
                ),
                ("2", input_title, input_detail),
                (
                    "3",
                    self.strings.setup_step_activate(),
                    self.strings.setup_step_activate_detail(),
                ),
            ];
            if show_tracking_step {
                steps.push(("4", tracking_title, tracking_detail));
            }
            for (number, title, detail) in steps {
                ui.horizontal_top(|ui| {
                    ui.label(RichText::new(number).strong());
                    ui.vertical(|ui| {
                        ui.label(RichText::new(title).strong());
                        ui.label(detail);
                    });
                });
            }
            ui.add_space(8.0);
            if self.setup_system_integration_required {
                ui.add_space(8.0);
                // The desktop's administrator password prompt is the
                // confirmation for this system-wide step; a checkbox in
                // front of it only asked the same question twice.
                ui.label(self.strings.setup_admin_needed());
            } else {
                ui.add_space(8.0);
                ui.label(self.strings.setup_admin_not_needed());
            }
            ui.add_space(8.0);
            ui.label(self.strings.non_atomic_setup_warning());
            let copy_only_available = self.copy_only_picker_available();
            if copy_only_available {
                ui.label(self.strings.setup_copy_alternative());
            }
            if self.config.settings.compatibility_mode == wayexpand_core::CompatibilityMode::Off {
                ui.checkbox(
                    &mut self.setup_consent_acknowledged,
                    self.strings.setup_consent_checkbox(),
                );
            } else {
                ui.add_space(8.0);
                ui.label(
                    self.strings
                        .setup_consent_already(self.config.settings.compatibility_mode),
                );
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let ready = self.setup_consent_acknowledged && self.setup_task.is_none();
                let palette = Palette::for_pack(self.colorpack, self.dark_mode);
                if ui
                    .add_enabled_ui(ready, |ui| {
                        theme::primary_button(ui, &palette, self.strings.setup_continue())
                    })
                    .inner
                    .clicked()
                {
                    self.setup_consent_open = false;
                    let replacement_consent = self.config.settings.compatibility_mode
                        == wayexpand_core::CompatibilityMode::Off;
                    self.start_setup_with_replacement_consent(
                        replacement_consent,
                        self.setup_system_integration_required,
                        Some("ibus"),
                    );
                }
                if copy_only_available
                    && ui
                        .button(self.strings.first_run_use_quick_picker())
                        .clicked()
                {
                    self.setup_consent_open = false;
                    self.setup_consent_acknowledged = false;
                    self.setup_system_integration_required = false;
                    if self.onboarding_visible {
                        self.use_quick_picker_for_first_run();
                    } else {
                        self.open_copy_only_picker();
                    }
                }
                if ui.button(self.strings.cancel()).clicked() {
                    self.setup_consent_open = false;
                    self.setup_consent_acknowledged = false;
                    self.setup_system_integration_required = false;
                }
            });
        });
        match package_action {
            Some(PackageCommandAction::Copied) => self.ibus_package_command_copied = true,
            Some(PackageCommandAction::CheckAgain) => self.recheck_ibus_setup_preflight(),
            None => {}
        }
    }

    /// Run the IBus preflight again and reopen the review with its fresh
    /// results, after the user installed something it asked for.
    /// Run the setup checks again from the review dialog. While another
    /// task runs, the dialog keeps its current findings and says so; an
    /// automatic recheck after a copied command stays armed for later.
    fn recheck_ibus_setup_preflight(&mut self) {
        if self.start_ibus_setup_preflight() {
            self.ibus_package_command_copied = false;
            self.setup_consent_open = false;
        } else {
            self.status = Status::warning(self.strings.setup_check_busy());
        }
    }

    /// Start the `ibus status --json` preflight; false, changing nothing,
    /// if another task runs. The previous findings are cleared only once the
    /// new check has started, so the review never shows stale or missing
    /// findings from a check that did not run.
    fn start_ibus_setup_preflight(&mut self) -> bool {
        if self.setup_task.is_some() {
            return false;
        }
        self.start_cli_task(
            vec!["ibus".into(), "status".into(), "--json".into()],
            self.strings.setup_checking_ibus().into(),
            self.strings.setup_preflight_complete().into(),
        );
        if self.setup_task.is_none() {
            return false;
        }
        self.setup_ibus_preflight_report = None;
        self.cli_task_kind = Some("setup-preflight".into());
        true
    }

    pub(crate) fn render_installation_repair_dialog(
        &mut self,
        ctx: &egui::Context,
        palette: &Palette,
    ) {
        if !self.installation_repair_dialog_open {
            return;
        }
        let Some(report) = self.installation_repair_preview.as_ref() else {
            self.installation_repair_dialog_open = false;
            return;
        };
        let repairs = report
            .get("repairs")
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut open = self.installation_repair_dialog_open;
        let mut close_requested = false;
        egui::Window::new(self.strings.repair_title())
            .id(egui::Id::new("installation_safe_repair"))
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_width(430.0);
                ui.label(self.strings.repair_explainer());
                ui.add_space(8.0);
                for repair in &repairs {
                    let component = repair
                        .get("component")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("user service");
                    let path = repair
                        .get("path")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("installation path unavailable");
                    ui.label(RichText::new(component).strong());
                    ui.label(RichText::new(path).small().color(palette.muted));
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            self.setup_task.is_none(),
                            egui::Button::new(self.strings.repair_apply_button()),
                        )
                        .clicked()
                    {
                        self.apply_installation_repairs();
                    }
                    if ui.button(self.strings.repair_not_now()).clicked() {
                        close_requested = true;
                    }
                });
            });
        self.installation_repair_dialog_open = open && !close_requested;
    }

    pub(crate) fn render_evdev_setup(&mut self, ctx: &egui::Context, palette: &Palette) {
        if !self.evdev_setup_open {
            return;
        }
        egui::Window::new(self.strings.evdev_setup_title())
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(true)
            .default_width(440.0)
            .show(ctx, |ui| {
                ui.label(RichText::new(self.strings.evdev_setup_warning()).color(palette.warning));
                ui.add_space(8.0);
                ui.checkbox(
                    &mut self.evdev_setup_acknowledged,
                    self.strings.evdev_setup_acknowledge(),
                );
                ui.add_space(8.0);
                ui.label(self.strings.evdev_setup_steps());
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            self.evdev_setup_acknowledged && self.setup_task.is_none(),
                            egui::Button::new(self.strings.evdev_setup_continue()),
                        )
                        .clicked()
                    {
                        self.start_evdev_compatibility_setup();
                    }
                    if ui.button(self.strings.close()).clicked() {
                        self.evdev_setup_open = false;
                        self.evdev_setup_acknowledged = false;
                    }
                });
            });
    }
}

pub(crate) fn should_use_controlled_setup_test(first_run: bool, application_scoped: bool) -> bool {
    first_run && !application_scoped
}

/// A numbered onboarding step heading, with a check mark once it is done.
pub(crate) fn onboarding_step(
    ui: &mut egui::Ui,
    palette: &Palette,
    number: u8,
    title: &str,
    done: bool,
) {
    ui.horizontal(|ui| {
        let (badge, color) = if done {
            ("✓".to_owned(), palette.success)
        } else {
            (number.to_string(), palette.accent)
        };
        let (rect, _) = ui.allocate_exact_size(egui::vec2(24.0, 24.0), egui::Sense::hover());
        ui.painter()
            .circle_filled(rect.center(), 12.0, theme::tint(color, 50));
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            badge,
            egui::FontId::proportional(13.0),
            color,
        );
        ui.label(RichText::new(title).strong().size(16.0));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_scoped_first_run_does_not_force_the_gtk_test_client() {
        assert!(!should_use_controlled_setup_test(true, true));
        assert!(should_use_controlled_setup_test(true, false));
        assert!(!should_use_controlled_setup_test(false, false));
    }

    #[test]
    fn refreshed_trial_acceptance_carries_the_instance_and_config_seen_by_the_test() {
        let status = "daemon_instance_id=daemon-2\nconfig_fingerprint=hmac-sha256:v1:abc\n";
        let evidence = daemon_test_identity(status).unwrap();
        assert_eq!(
            unverified_trial_acceptance_arguments(Some((&evidence.0, &evidence.1))),
            [
                "setup",
                "--accept-unverified",
                "--tested-instance-id",
                "daemon-2",
                "--tested-config-fingerprint",
                "hmac-sha256:v1:abc",
            ]
        );
        assert_eq!(
            unverified_trial_acceptance_arguments(None),
            ["setup", "--accept-unverified"]
        );
        assert!(daemon_test_identity("daemon_instance_id=daemon-2\n").is_none());
    }

    #[test]
    fn gui_offers_rollback_only_when_setup_reports_a_durable_trial_snapshot() {
        assert!(has_durable_unverified_route_snapshot(
            "SETUP RESULT: CONFIGURED, UNVERIFIED\nSETUP RESULT: CONFIGURED, AWAITING TEST"
        ));
        assert!(!has_durable_unverified_route_snapshot(
            "SETUP RESULT: CONFIGURED, AWAITING TEST"
        ));
        assert!(!has_durable_unverified_route_snapshot(
            "SETUP RESULT: WORKING"
        ));
    }

    #[test]
    fn gui_opens_the_first_expansion_test_for_both_unverified_setup_results() {
        assert!(setup_result_awaits_verification(
            "SETUP RESULT: CONFIGURED, UNVERIFIED\n"
        ));
        assert!(setup_result_awaits_verification(
            "SETUP RESULT: CONFIGURED, AWAITING TEST\n"
        ));
        assert!(!setup_result_awaits_verification("SETUP RESULT: WORKING\n"));
        assert!(!setup_result_awaits_verification(
            "SETUP RESULT: ACTION REQUIRED\n"
        ));
    }

    #[test]
    fn unverified_setup_completion_opens_the_real_test_and_keeps_rollback_available() {
        let path = std::env::temp_dir().join(format!(
            "wayexpand-gui-unverified-setup-completion-{}.toml",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let config = wayexpand_core::Config::parse(
            "[[expansion]]\ntrigger = ';;hello'\nreplacement = 'Hello from Wayland!'",
        )
        .unwrap();
        config.save_atomic(&path).unwrap();
        let mut app = GuiApp::load(path.clone()).unwrap();
        app.onboarding_visible = false;

        let (sender, receiver) = std::sync::mpsc::channel();
        sender
            .send(Ok("SETUP RESULT: CONFIGURED, UNVERIFIED\n".to_owned()))
            .unwrap();
        app.setup_task = Some(SetupTask {
            receiver,
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            progress: std::sync::Arc::new(std::sync::Mutex::new(None)),
            success_message: "setup complete".into(),
            running_message: "setting up".into(),
            permission_shown: std::cell::Cell::new(false),
            is_setup: true,
        });

        app.poll_setup(&egui::Context::default());

        assert!(app.setup_task.is_none());
        assert!(app.setup_unverified_rollback_available);
        assert!(app.desktop_test_dialog_required);
        assert!(app.test_expansion_dialog_open);
        assert!(app.onboarding_visible);
        assert!(!app.diagnostics_open);
        assert_eq!(app.desktop_test_trigger, ";;hello");
        assert_eq!(
            app.status.text(),
            crate::lang::Strings::new(crate::lang::Language::English).setup_configured_unverified()
        );

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn gui_restores_trial_recovery_action_from_structured_cli_status() {
        assert!(has_pending_unverified_trial(
            "WAYEXPAND_SETUP_TRIAL=unverified\n"
        ));
        assert!(!has_pending_unverified_trial(
            "WAYEXPAND_SETUP_TRIAL=none\n"
        ));
        assert!(!has_pending_unverified_trial("no trial pending\n"));
        assert!(has_pending_interrupted_setup(
            "WAYEXPAND_SETUP_RECOVERY=required\n"
        ));
        assert!(!has_pending_interrupted_setup(
            "WAYEXPAND_SETUP_RECOVERY=none\n"
        ));
        assert!(setup_failure_offers_recovery(
            &interrupted_setup_failure_report()
        ));

        let unreadable = unreadable_setup_recovery_report(
            "another WayExpand setup, recovery or login refresh is running; wait for it to finish",
        );
        assert!(setup_failure_offers_recovery(&unreadable));
        assert!(unreadable.contains("WX-SETUP-RECOVERY-002"));
        assert!(unreadable.contains("another WayExpand setup"));

        for problem in [
            "WX-SETUP-JOURNAL-UNREADABLE-001",
            "WX-SETUP-JOURNAL-VERSION-001",
            "WX-SETUP-JOURNAL-UNSAFE-001",
        ] {
            let report = unreadable_setup_recovery_report(problem);
            assert!(setup_failure_offers_quarantine(&report), "{problem}");
            assert!(!setup_failure_offers_recovery(&report), "{problem}");
            assert!(report.contains("Quarantining does not restore services"));
        }
        assert!(!setup_failure_offers_quarantine(&unreadable));

        let no_record = quarantined_setup_journal_report("No setup recovery record was present.");
        assert!(no_record.contains("WX-SETUP-JOURNAL-NOT-FOUND-001"));
        assert!(no_record.contains("no recovery record was present"));
        assert!(!no_record.contains("was preserved"));
        let preserved = quarantined_setup_journal_report(
            "WAYEXPAND_SETUP_JOURNAL_QUARANTINED=/tmp/setup.json.quarantined",
        );
        assert!(preserved.contains("WX-SETUP-JOURNAL-QUARANTINED-001"));
        assert!(preserved.contains("rollback was not applied"));
    }

    #[test]
    fn unreadable_startup_recovery_check_keeps_a_direct_recovery_action() {
        let path = std::env::temp_dir().join(format!(
            "wayexpand-gui-unreadable-recovery-status-{}.toml",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let mut app = GuiApp::load(path.clone()).unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        sender
            .send(Err(
                "another WayExpand setup, recovery or login refresh is running".to_owned(),
            ))
            .unwrap();
        app.setup_task = Some(SetupTask {
            receiver,
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            progress: std::sync::Arc::new(std::sync::Mutex::new(None)),
            success_message: String::new(),
            running_message: String::new(),
            permission_shown: std::cell::Cell::new(false),
            is_setup: false,
        });
        app.cli_task_kind = Some("trial-status".into());

        app.poll_setup(&egui::Context::default());

        let report = app
            .setup_failure_report
            .as_deref()
            .expect("an unreadable recovery check should be shown as a report");
        assert!(app.setup_failure_report_open);
        assert!(setup_failure_offers_recovery(report));
        assert_eq!(
            app.status.text(),
            crate::lang::Strings::new(crate::lang::Language::English)
                .setup_recovery_status_unavailable()
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn copyable_package_command_comes_only_from_structured_known_commands() {
        for command in [
            "sudo apt install ibus",
            "sudo dnf install ibus",
            "sudo pacman -S ibus",
            "sudo zypper install ibus",
        ] {
            let check = serde_json::json!({
                "id": "tools",
                "fix": "anything",
                "install_package": {"manager": "x", "package": "ibus", "command": command},
            });
            assert_eq!(copyable_ibus_package_command(&check), Some(command));
        }
        for check in [
            serde_json::json!({"install_package": {"command": "sudo apt install other"}}),
            serde_json::json!({"install_package": {"command": "sudo apt install ibus; echo unsafe"}}),
            // The human-readable fix is never parsed for a command.
            serde_json::json!({"fix": "Install IBus with: `sudo apt install ibus`."}),
            serde_json::json!({"install_package": null}),
        ] {
            assert_eq!(copyable_ibus_package_command(&check), None, "{check}");
        }
    }

    #[test]
    fn scoped_evdev_beside_active_ibus_is_the_ibus_route() {
        let status = format!(
            "status_schema={}\nsource=evdev\nterminal_apps_only=true\n",
            wayexpand_core::CONTROL_STATUS_SCHEMA
        );
        assert_eq!(
            super::current_guided_setup_backend(Some(true), &status, None, true),
            Some("ibus")
        );
        // Without an active IBus route the scoped daemon is not relabelled;
        // with no route plan it is not offered as a guided route either.
        assert_eq!(
            super::current_guided_setup_backend(Some(true), &status, None, false),
            None
        );
    }

    #[test]
    fn upgrade_check_distinguishes_a_pending_gnome_logout() {
        let state = |value: serde_json::Value| upgrade_gnome_extension_state(&value);
        assert_eq!(
            state(serde_json::json!({"gnome_extension_runtime": {"state": "current"}})),
            UpgradeGnomeExtension::Current
        );
        assert_eq!(
            state(serde_json::json!({"gnome_extension_runtime": {"state": "not_gnome"}})),
            UpgradeGnomeExtension::Current
        );
        assert_eq!(
            state(
                serde_json::json!({"gnome_extension_runtime": {"state": "logout_required", "live": "a", "bundled": "b"}})
            ),
            UpgradeGnomeExtension::LogoutRequired
        );
        assert_eq!(
            state(serde_json::json!({"gnome_extension_runtime": {"state": "unknown"}})),
            UpgradeGnomeExtension::Unknown
        );
        for quiet in ["not_installed", "not_in_use"] {
            assert_eq!(
                state(serde_json::json!({"gnome_extension_runtime": {"state": quiet}})),
                UpgradeGnomeExtension::Current,
                "{quiet}"
            );
        }
        assert_eq!(
            state(serde_json::json!({"gnome_extension_runtime": {"state": "update_required"}})),
            UpgradeGnomeExtension::UpdateRequired
        );
        // Never call a report current when it does not say so.
        assert_eq!(state(serde_json::json!({})), UpgradeGnomeExtension::Unknown);
        assert_eq!(
            state(serde_json::json!({"gnome_extension_runtime": {"state": "newer-state"}})),
            UpgradeGnomeExtension::Unknown
        );
    }

    #[test]
    fn manual_gnome_rollback_offers_keyboard_settings() {
        assert!(setup_failure_offers_keyboard_settings(&format!(
            "Error: could not switch back to English (US): reloaded; [{}] to finish by hand, first switch to English (US)",
            wayexpand_core::GNOME_INPUT_SOURCE_MANUAL_RECOVERY_ID
        )));
        assert!(!setup_failure_offers_keyboard_settings(
            "Error: setup failed"
        ));
    }

    #[test]
    fn first_run_consent_explains_interleaving_risk_and_no_retry() {
        for required_warning in [
            "removes the trigger",
            "separate step",
            "If you keep typing",
            "switch windows during that gap",
            "text can be incomplete or go to another app",
            "Sent text cannot be undone",
            "will not retry uncertain output",
            "test each app before relying on it",
        ] {
            assert!(
                crate::lang::Strings::new(crate::lang::Language::English)
                    .non_atomic_setup_warning()
                    .contains(required_warning),
                "missing consent warning: {required_warning}"
            );
        }
    }

    #[test]
    fn gui_cli_tasks_use_the_active_config_for_restart_resume() {
        let config_path = std::path::Path::new("/tmp/wayexpand-custom/expansions.toml");
        let mut command = std::process::Command::new("wayexpand");
        configure_cli_task_command(&mut command, config_path);
        assert!(command.get_envs().any(|(name, value)| {
            name == "WAYEXPAND_CONFIG" && value == Some(config_path.as_os_str())
        }));
    }

    #[test]
    fn system_registration_consent_requires_a_multiuser_safe_component() {
        let registered = serde_json::json!({
            "schema": 4,
            "checks": [
                {"id": "component", "state": "pass"},
                {"id": "manifest", "state": "pass"},
                {"id": "manifest-scope", "state": "pass"}
            ]
        });
        assert_eq!(ibus_registration_needed(&registered), Some(false));

        let missing = serde_json::json!({
            "schema": 4,
            "checks": [
                {"id": "component", "state": "fail"},
                {"id": "manifest", "state": "skip"}
            ]
        });
        assert_eq!(ibus_registration_needed(&missing), Some(true));

        let legacy_shared_manifest = serde_json::json!({
            "schema": 4,
            "checks": [
                {"id": "component", "state": "pass"},
                {"id": "manifest", "state": "pass"},
                {"id": "manifest-scope", "state": "warn"}
            ]
        });
        assert_eq!(
            ibus_registration_needed(&legacy_shared_manifest),
            Some(true)
        );

        let older_report_without_scope_evidence = serde_json::json!({
            "schema": 4,
            "checks": [
                {"id": "component", "state": "pass"},
                {"id": "manifest", "state": "pass"}
            ]
        });
        assert_eq!(
            ibus_registration_needed(&older_report_without_scope_evidence),
            Some(true)
        );

        assert_eq!(
            ibus_registration_needed(&serde_json::json!({"schema": 2})),
            None
        );
        // Structure is validated before registration is read: an older
        // schema, a repeated id or a malformed check is not interpreted.
        let mut older = registered.clone();
        older["schema"] = serde_json::json!(3);
        assert_eq!(ibus_registration_needed(&older), None);
        for bad in [
            serde_json::json!({"id": "component", "state": "fail"}),
            serde_json::json!({"id": "other", "state": "maybe"}),
            serde_json::json!({"id": 7, "state": "pass"}),
            serde_json::json!({"state": "pass"}),
        ] {
            let mut report = registered.clone();
            report["checks"].as_array_mut().unwrap().push(bad.clone());
            assert_eq!(ibus_registration_needed(&report), None, "{bad}");
        }
    }

    struct ContinuousOutput {
        reads: usize,
    }

    impl Read for ContinuousOutput {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            buffer[0] = b'x';
            Ok(1)
        }
    }

    #[test]
    fn setup_output_drain_yields_for_continuous_output() {
        let mut reader = ContinuousOutput { reads: 0 };
        let mut output = Vec::new();
        assert_eq!(
            drain_setup_output(&mut reader, &mut output),
            Ok(false),
            "continuously readable output must yield after the per-turn read budget"
        );
        assert_eq!(reader.reads, SETUP_OUTPUT_READS_PER_DRAIN);
        assert_eq!(output.len(), SETUP_OUTPUT_READS_PER_DRAIN);
    }

    #[test]
    fn setup_output_retains_operational_result_and_next_step() {
        let output = b"WayExpand setup\nSETUP RESULT: CONFIGURED, AWAITING TEST\nNext: run wayexpand debug --test ';custom'.\n";
        let visible = GuiApp::setup_output_text(output);
        assert!(visible.contains("SETUP RESULT: CONFIGURED, AWAITING TEST"));
        assert!(visible.contains("Next: run wayexpand debug"));
    }

    #[test]
    fn internal_setup_progress_marker_is_not_user_visible() {
        let output =
            b"WAYEXPAND_SETUP_PROGRESS=desktop_permission_required\nWaiting for permission\n";
        let visible = GuiApp::setup_output_text(output);
        assert_eq!(visible, "Waiting for permission");
        let report = setup_failure_report(output, b"", "setup command failed");
        assert!(!report.contains("WAYEXPAND_SETUP_PROGRESS="));
    }

    #[test]
    fn the_login_integration_reports_the_compositor_line_when_autostart_may_not_run() {
        let output = "Installed a reversible WayExpand login integration at /h/.config/autostart/x.desktop.\nThis session does not appear to run XDG autostart entries, so the entry may never run.\nAdd this to your compositor's startup configuration instead (WayExpand does not edit it for you):\n  in ~/.config/sway/config:  exec /usr/bin/wayexpand setup --sync-session\n";
        assert_eq!(
            crate::app::first_run::login_integration_startup_line(output).as_deref(),
            Some("in ~/.config/sway/config:  exec /usr/bin/wayexpand setup --sync-session")
        );
        assert_eq!(
            crate::app::first_run::login_integration_startup_line(
                "This session should run it at login: GNOME.\n"
            ),
            None
        );
    }

    #[test]
    fn setup_progress_is_the_last_reported_stage() {
        assert_eq!(latest_setup_progress(b"Starting\n"), None);
        assert_eq!(
            latest_setup_progress(b"WAYEXPAND_SETUP_PROGRESS=desktop_permission_required\n"),
            Some(SetupProgress::DesktopPermissionRequired)
        );
        // Answering the prompt ends the permission stage.
        assert_eq!(
            latest_setup_progress(
                b"WAYEXPAND_SETUP_PROGRESS=desktop_permission_required\nWAYEXPAND_SETUP_PROGRESS=service_starting\n"
            ),
            None
        );
    }

    #[test]
    fn time_on_a_permission_prompt_does_not_use_up_the_setup_deadline() {
        let start = Instant::now();
        let mut clock = AuthorizationClock::default();
        clock.observe(true, start + Duration::from_secs(100));
        clock.observe(true, start + Duration::from_secs(150));
        clock.observe(false, start + Duration::from_secs(200));
        assert_eq!(
            clock.total(start + Duration::from_secs(300)),
            Duration::from_secs(100)
        );
        clock.observe(true, start + Duration::from_secs(300));
        assert_eq!(
            clock.total(start + Duration::from_secs(310)),
            Duration::from_secs(110)
        );

        assert!(!setup_deadline_passed(
            SETUP_TIMEOUT - Duration::from_secs(1),
            Duration::ZERO
        ));
        assert!(setup_deadline_passed(SETUP_TIMEOUT, Duration::ZERO));
        assert!(!setup_deadline_passed(
            SETUP_TIMEOUT + Duration::from_secs(100),
            Duration::from_secs(120)
        ));
        // The allowance bounds the overall maximum.
        let maximum = SETUP_TIMEOUT + SETUP_AUTHORIZATION_ALLOWANCE;
        assert!(setup_deadline_passed(maximum, maximum));
    }

    #[test]
    fn a_stopped_setup_reports_how_it_left_the_service() {
        assert!(
            stopped_setup_reason("Setup cancelled", b"WAYEXPAND_SETUP_ROLLBACK=restored\n")
                .contains("restored the previous WayExpand service")
        );
        assert!(
            stopped_setup_reason("Setup cancelled", b"WAYEXPAND_SETUP_ROLLBACK=incomplete\n")
                .contains("wayexpand setup --recover")
        );
        assert!(
            stopped_setup_reason("Setup cancelled", b"WAYEXPAND_SETUP_ROLLBACK=committed\n")
                .contains("new WayExpand route stays enabled")
        );
        assert_eq!(
            stopped_setup_reason("Setup cancelled", b"Checking\n"),
            "Setup cancelled"
        );
        let report = setup_failure_report(
            b"WAYEXPAND_SETUP_ROLLBACK=restored\n",
            b"",
            &stopped_setup_reason("Setup cancelled", b"WAYEXPAND_SETUP_ROLLBACK=restored\n"),
        );
        assert!(!report.contains("WAYEXPAND_SETUP_ROLLBACK="));
        assert!(report.contains("Setup was cancelled."));

        let incomplete = setup_failure_report(
            b"WAYEXPAND_SETUP_ROLLBACK=incomplete\n",
            b"",
            &stopped_setup_reason("Setup cancelled", b"WAYEXPAND_SETUP_ROLLBACK=incomplete\n"),
        );
        assert!(setup_failure_offers_recovery(&incomplete));
    }

    #[test]
    fn failed_setup_report_preserves_both_streams_and_actionable_fields() {
        let stdout = b"Step 3: activating IBus\nSetup rollback was incomplete. Changes remaining: engine source.\n";
        let stderr = b"Error: WX-GNOME-IBUS-RESTART: engine did not become available\nFix: run wayexpand setup --check\n";
        let report = setup_failure_report(stdout, stderr, "Setup exited with status 1");
        assert!(report.contains("Summary: WX-GNOME-IBUS-RESTART"));
        assert!(report.contains("Failing stage: Step 3: activating IBus"));
        assert!(report.contains("Problem ID: WX-GNOME-IBUS-RESTART"));
        assert!(report.contains("Suggested remedy: Fix: run wayexpand setup --check"));
        assert!(setup_failure_offers_recovery(&report));
        assert!(report.contains("--- stdout ---\nStep 3: activating IBus"));
        assert!(report.contains("--- stderr ---\nError: WX-GNOME-IBUS-RESTART"));
        assert_eq!(
            setup_failure_summary(&report, &Strings::new(crate::lang::Language::English),),
            "WX-GNOME-IBUS-RESTART: engine did not become available"
        );
    }

    #[test]
    fn common_raw_keyboard_setup_failures_show_plain_language_actions_first() {
        let report = "Summary: WX-EVDEV-DEVICE-PERMISSION-REQUIRED: permission missing\n\
                      Problem ID: WX-EVDEV-DEVICE-PERMISSION-REQUIRED\n\
                      Suggested remedy: sudo wayexpand-install-evdev-access\n";
        let english = Strings::new(crate::lang::Language::English);
        let summary = setup_failure_summary(report, &english);
        let remedy = setup_failure_remedy(report, &english).unwrap();
        assert!(summary.contains("keyboard on this seat"));
        assert!(remedy.contains("sign out and back in"));
        assert!(!remedy.contains("sudo"));

        let german = Strings::new(crate::lang::Language::German);
        assert_ne!(
            setup_failure_summary(report, &german),
            setup_failure_summary(report, &english)
        );
        assert_ne!(setup_failure_remedy(report, &german).unwrap(), remedy);
    }

    #[test]
    fn cancelled_setup_is_not_reported_as_an_ordinary_failure() {
        let report = setup_failure_report(
            b"Activating IBus\nRollback was incomplete.\n",
            b"A previous setup warning\n",
            "Setup cancelled",
        );
        assert!(report.contains("Summary: Setup was cancelled."));
        assert!(setup_failure_offers_recovery(&report));
        let (status, open_diagnostics) = GuiApp::setup_completion_status(
            &crate::lang::Strings::new(crate::lang::Language::English),
            &report,
            "generic failure".into(),
        );
        assert_eq!(
            status.text(),
            "Setup was cancelled. Check the report for changes that may need attention."
        );
        assert!(
            open_diagnostics,
            "incomplete rollback needs diagnostics open"
        );

        let clean_report = setup_failure_report(
            b"No persistent setup changes needed rollback.\n",
            b"",
            "Setup cancelled",
        );
        let (_, open_diagnostics) = GuiApp::setup_completion_status(
            &crate::lang::Strings::new(crate::lang::Language::English),
            &clean_report,
            "generic failure".into(),
        );
        assert!(
            !open_diagnostics,
            "clean rollback should return to the guide"
        );
    }

    #[test]
    fn unverified_cli_setup_result_is_reported_as_ready_for_a_real_test() {
        let strings = crate::lang::Strings::new(crate::lang::Language::English);
        for result in [
            "SETUP RESULT: CONFIGURED, UNVERIFIED\n",
            "SETUP RESULT: CONFIGURED, AWAITING TEST\n",
        ] {
            let (status, open_diagnostics) =
                GuiApp::setup_completion_status(&strings, result, "generic setup result".into());
            assert_eq!(status.text(), strings.setup_configured_untested());
            assert!(open_diagnostics);
        }
    }

    #[test]
    fn failed_setup_without_cli_metadata_gets_stable_problem_id_and_remedy() {
        let report = setup_failure_report(&[], b"permission denied", "setup command failed");
        assert!(report.contains("Problem ID: WX-SETUP-001"));
        assert!(report.contains("Suggested remedy: Run `wayexpand setup --check`"));
        assert!(report.contains("Rollback: Not reported"));
        assert!(!setup_failure_offers_recovery(&report));
    }

    #[test]
    fn durability_uncertainty_offers_recovery_before_retrying_setup() {
        let report = setup_failure_report(
            &[],
            b"Error: storage could not confirm its durability; run `wayexpand setup --recover` before switching routes",
            "setup command failed",
        );
        assert!(setup_failure_offers_recovery(&report));
        assert!(report.contains("Rollback: Recovery required before trying setup again."));

        let completed = setup_failure_report(
            b"Rollback completed successfully.\n",
            &[],
            "setup command failed",
        );
        assert!(!setup_failure_offers_recovery(&completed));
    }

    #[test]
    fn setup_output_retains_real_test_result_even_if_followup_steps_follow() {
        let output = b"SETUP RESULT: WORKING\nA real expansion was user-confirmed in the tested application.\nOptional terminal coverage is not configured.\n";
        let visible = GuiApp::setup_output_text(output);
        assert!(visible.contains("SETUP RESULT: WORKING"));
        assert!(visible.contains("A real expansion was user-confirmed"));
    }

    #[test]
    fn desktop_test_output_keeps_the_observed_stage_without_input_content() {
        let output = b"For the next 30 seconds, type once.\nCapture [id]: ACTIVITY OBSERVED -- test trigger not independently confirmed.\nOutput activity [id]: uncorrelated completion.\nDESKTOP TEST RESULT: OUTPUT OBSERVED, AWAITING REVIEW\n";
        let visible = GuiApp::setup_output_text(output);
        assert!(visible.contains("DESKTOP TEST RESULT: OUTPUT OBSERVED, AWAITING REVIEW"));
        assert!(visible.contains("Capture [id]: ACTIVITY OBSERVED"));
        assert!(!visible.contains("trigger contents"));
    }

    #[test]
    fn setup_status_does_not_call_an_unverified_route_working() {
        let (status, open_diagnostics) = GuiApp::setup_completion_status(
            &crate::lang::Strings::new(crate::lang::Language::English),
            "SETUP RESULT: CONFIGURED, AWAITING TEST",
            "generic success".into(),
        );
        assert_eq!(
            status.text(),
            "Configured, untested: complete Desktop Integration Test to verify a real insertion in a target application."
        );
        assert!(!status.is_error());
        assert!(open_diagnostics);
    }

    #[test]
    fn setup_status_reports_working_only_after_a_confirmed_test() {
        let (status, open_diagnostics) = GuiApp::setup_completion_status(
            &crate::lang::Strings::new(crate::lang::Language::English),
            "SETUP RESULT: WORKING",
            "generic success".into(),
        );
        assert_eq!(
            status.text(),
            "Working: a real insertion was confirmed in the tested application."
        );
        assert!(!open_diagnostics);
    }

    #[test]
    fn logout_pause_is_recognized_as_an_expected_step() {
        assert!(setup_paused_for_logout(&format!(
            "SETUP RESULT: ACTION REQUIRED\n{}\nNext: log out",
            wayexpand_core::SETUP_PAUSED_FOR_LOGOUT_LINE
        )));
        // A real failure whose remedy mentions logging out is still a failure.
        assert!(!setup_paused_for_logout(
            "  readiness: not-loaded-this-session — GNOME Shell did not accept activation\n  Fix: log out of GNOME and log back in only after confirming the installed extension\nWX-GNOME-EXTENSION-001: GNOME extension readiness could not be verified"
        ));
        // Failing to save the continuation is not a pause either.
        assert!(!setup_paused_for_logout(
            "WX-GNOME-SESSION-RESTART-001: GNOME requires a logout/login, but WayExpand could not save the resume marker"
        ));
    }

    #[test]
    fn finishing_a_paused_setup_skips_review_only_when_nothing_new_needs_approval() {
        use wayexpand_core::CompatibilityMode::{Off, TrackedFocus, UntrackedFocus};
        let build = "1.3.7-dev+abc@abc";
        let plan = wayexpand_core::gnome_setup_plan(TrackedFocus, false, false, build);
        let paused = Some(plan.as_str());
        let finish = |finishing, mode, paused, build, registration, blocking| {
            finish_paused_setup_without_review(
                finishing,
                mode,
                paused,
                build,
                registration,
                blocking,
            )
        };
        assert!(finish(
            true,
            TrackedFocus,
            paused,
            Some(build),
            false,
            false
        ));
        // A fresh Turn on always shows the review.
        assert!(!finish(
            false,
            TrackedFocus,
            paused,
            Some(build),
            false,
            false
        ));
        // Replacement consent was never saved: ask for it.
        assert!(!finish(true, Off, paused, Some(build), false, false));
        // The mode changed since the pause, or no plan was recorded (an older
        // build, or the config could not be read): review again.
        assert!(!finish(
            true,
            UntrackedFocus,
            paused,
            Some(build),
            false,
            false
        ));
        assert!(!finish(true, TrackedFocus, None, Some(build), false, false));
        // Another build, even with the same version, changes the plan.
        assert!(!finish(
            true,
            TrackedFocus,
            paused,
            Some("1.3.7-dev+def@def"),
            false,
            false
        ));
        // A build without an exact identity never skips the review.
        assert!(!finish(true, TrackedFocus, paused, None, false, false));
        // A pause started from the terminal with extra evdev coverage would
        // finish without it: review instead.
        let evdev_apps = wayexpand_core::gnome_setup_plan(TrackedFocus, false, true, build);
        assert!(!finish(
            true,
            TrackedFocus,
            Some(&evdev_apps),
            Some(build),
            false,
            false
        ));
        // The terminals choice is replayed by the finishing run, so the
        // plan approved before the logout is the plan that runs.
        let terminals = wayexpand_core::gnome_setup_plan(TrackedFocus, true, false, build);
        assert!(finish(
            true,
            TrackedFocus,
            Some(&terminals),
            Some(build),
            false,
            false
        ));
        // An administrator step is still needed: ask before the password prompt.
        assert!(!finish(
            true,
            TrackedFocus,
            paused,
            Some(build),
            true,
            false
        ));
        // Something setup cannot fix changed since the logout: show it.
        assert!(!finish(
            true,
            TrackedFocus,
            paused,
            Some(build),
            false,
            true
        ));
    }

    // While another task runs, Check again changes nothing about the review:
    // its findings stay, the other task keeps its kind, and an automatic
    // recheck after a copied command stays armed.
    #[test]
    fn a_recheck_that_cannot_start_keeps_the_review_findings() {
        let path = std::env::temp_dir().join(format!(
            "wayexpand-gui-busy-recheck-{}.toml",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        wayexpand_core::Config::parse("[[expansion]]\ntrigger = ';;a'\nreplacement = 'A'")
            .unwrap()
            .save_atomic(&path)
            .unwrap();
        let mut app = GuiApp::load(path.clone()).unwrap();
        let _ = std::fs::remove_file(&path);
        let (_sender, receiver) = std::sync::mpsc::channel();
        app.setup_task = Some(SetupTask {
            receiver,
            cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            progress: std::sync::Arc::new(std::sync::Mutex::new(None)),
            success_message: "done".into(),
            running_message: "checking trial".into(),
            permission_shown: std::cell::Cell::new(false),
            is_setup: false,
        });
        app.cli_task_kind = Some("trial-status".into());
        let findings = serde_json::json!({"checks": [{"id": "tools", "state": "fail"}]});
        app.setup_ibus_preflight_report = Some(findings.clone());
        app.setup_consent_open = true;
        app.ibus_package_command_copied = true;

        app.recheck_ibus_setup_preflight();

        assert_eq!(app.setup_ibus_preflight_report, Some(findings));
        assert_eq!(app.cli_task_kind.as_deref(), Some("trial-status"));
        assert!(app.setup_consent_open);
        assert!(app.ibus_package_command_copied);
    }

    #[test]
    fn only_complete_reports_without_unfixable_problems_skip_the_review() {
        use wayexpand_backend_ibus::chain::{GnomeSetupCheckRule, GNOME_SETUP_CHECKS};
        // A complete GNOME report: each check in the shared table, in the
        // state a resumed setup typically sees before it finishes.
        let typical = |id: &str| match id {
            "tools" | "gnome-session" | "component" | "manifest" | "manifest-scope" => "pass",
            "desktop" => "skip",
            "gnome-source-registered" | "registered" => "fail",
            "selected" | "engine" => "warn",
            _ => "unknown",
        };
        let complete = |state_of: &dyn Fn(&str) -> &'static str| {
            let checks: Vec<_> = GNOME_SETUP_CHECKS
                .iter()
                .map(|(id, _)| serde_json::json!({"id": id, "state": state_of(id)}))
                .collect();
            serde_json::json!({ "schema": 4, "desktop": "gnome", "checks": checks })
        };
        assert!(!preflight_has_blocking_failure(&complete(&typical)));

        // Every rule, for every state.
        for (id, rule) in GNOME_SETUP_CHECKS {
            for state in CHECK_STATES {
                let report = complete(&|check| if check == *id { state } else { typical(check) });
                let allowed = match rule {
                    GnomeSetupCheckRule::MustPass => *state == "pass",
                    GnomeSetupCheckRule::MustSkip => *state == "skip",
                    GnomeSetupCheckRule::MustNotFail => *state != "fail",
                    GnomeSetupCheckRule::SetupResolves => true,
                };
                assert_eq!(
                    preflight_has_blocking_failure(&report),
                    !allowed,
                    "{id} {state}"
                );
            }
        }
        // Safety prerequisites need an explicit pass: unknown or skip is not one.
        for id in ["tools", "gnome-session"] {
            for state in ["unknown", "skip", "warn"] {
                let report = complete(&|check| if check == id { state } else { typical(check) });
                assert!(preflight_has_blocking_failure(&report), "{id} {state}");
            }
        }

        // Structurally valid but incomplete reports block: any one check
        // missing, only the prerequisites, or an extra check not in the table.
        for (missing, _) in GNOME_SETUP_CHECKS {
            let mut report = complete(&typical);
            report["checks"]
                .as_array_mut()
                .unwrap()
                .retain(|check| check["id"] != *missing);
            assert!(preflight_has_blocking_failure(&report), "without {missing}");
        }
        assert!(preflight_has_blocking_failure(&serde_json::json!({
            "schema": 4, "desktop": "gnome", "checks": [
                {"id": "tools", "state": "pass"},
                {"id": "gnome-session", "state": "pass"},
            ]
        })));
        for state in CHECK_STATES {
            let mut report = complete(&typical);
            report["checks"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({"id": "some-new-check", "state": state}));
            assert!(preflight_has_blocking_failure(&report), "extra {state}");
        }

        // Missing, empty or malformed reports block.
        assert!(preflight_has_blocking_failure(&serde_json::json!({})));
        let mut empty = complete(&typical);
        empty["checks"] = serde_json::json!([]);
        assert!(preflight_has_blocking_failure(&empty));
        for bad in [
            serde_json::json!({"id": "engine", "state": "maybe"}),
            serde_json::json!({"state": "pass"}),
            serde_json::json!({"id": "engine"}),
            // A repeated id, even with agreeing states, is malformed.
            serde_json::json!({"id": "tools", "state": "pass"}),
            serde_json::json!({"id": "tools", "state": "fail"}),
        ] {
            let mut report = complete(&typical);
            report["checks"].as_array_mut().unwrap().push(bad.clone());
            assert!(preflight_has_blocking_failure(&report), "{bad}");
        }
        // A schema this GUI does not know, or none, is not trusted.
        for schema in [
            serde_json::json!(5),
            serde_json::json!(null),
            serde_json::json!("4"),
        ] {
            let mut report = complete(&typical);
            report["schema"] = schema.clone();
            assert!(preflight_has_blocking_failure(&report), "{schema}");
        }
        // A report from another desktop never finishes a GNOME setup unattended.
        let mut kde = complete(&typical);
        kde["desktop"] = "kde-wayland".into();
        assert!(preflight_has_blocking_failure(&kde));
    }

    #[test]
    fn setup_status_explains_restart_and_replacement_authorization_states() {
        let (restart, open_diagnostics) = GuiApp::setup_completion_status(
            &crate::lang::Strings::new(crate::lang::Language::English),
            wayexpand_core::SETUP_PAUSED_FOR_LOGOUT_LINE,
            "setup failed".into(),
        );
        assert!(restart.text().contains("log out and back in"));
        assert!(!open_diagnostics);

        let (permission, open_diagnostics) = GuiApp::setup_completion_status(
            &crate::lang::Strings::new(crate::lang::Language::English),
            "WX-POLICY-001: replacement is disabled",
            "setup incomplete".into(),
        );
        assert!(permission.text().contains("Replacement consent needed"));
        assert!(!open_diagnostics);
    }

    #[test]
    fn generic_setup_completion_is_never_presented_as_verified_success() {
        let (status, open_diagnostics) = GuiApp::setup_completion_status(
            &crate::lang::Strings::new(crate::lang::Language::English),
            "IBus component installed",
            "Setup finished.".into(),
        );
        assert!(!status.is_error());
        assert!(status
            .text()
            .contains("not enough to verify a real application insertion"));
        assert!(open_diagnostics);
    }

    #[test]
    fn desktop_test_without_activity_opens_diagnostics_not_success() {
        let (status, open_diagnostics) = GuiApp::setup_completion_status(
            &crate::lang::Strings::new(crate::lang::Language::English),
            "DESKTOP TEST RESULT: INPUT NOT OBSERVED",
            "generic success".into(),
        );
        assert!(status.text().contains("Desktop test was not verified"));
        assert!(open_diagnostics);
    }
}
