//! The route switch `wayexpand setup` makes when it starts a capture
//! service, as a journaled transaction.
//!
//! Before each change (the systemd user environment, the target unit's
//! enablement, its restart) setup writes the change to a journal under
//! `$XDG_STATE_HOME/wayexpand`. A failure, or a cancellation the GUI or a
//! terminal requests with SIGTERM or SIGINT, reverses exactly the recorded
//! changes: the target is stopped and its enablement restored, the previous
//! environment is put back, and only then is the previously active service
//! started again and checked to be serving its old route. A run that is
//! killed outright leaves the journal behind, and the next setup run (or
//! `wayexpand setup --recover`) finishes the rollback from it.

use std::{
    collections::BTreeMap,
    env,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::setup::run_setup_command;

pub(crate) const ROUTE_SERVICES: [&str; 4] = [
    "wayexpand.service",
    "wayexpand-input-method.service",
    "wayexpand-evdev.service",
    "wayexpand-control.service",
];

const JOURNAL_VERSION: u32 = 1;
/// How long a restored service may take to serve its previous route again.
const RESTORE_VERIFY_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RouteServiceState {
    pub(crate) unit: String,
    pub(crate) unit_file_state: String,
    pub(crate) active: bool,
}

/// What the previously active daemon reported, so a restore can be checked
/// against it rather than against `systemctl start` returning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ServedRoute {
    pub(crate) source: String,
    pub(crate) route_id: String,
    pub(crate) backend: String,
    pub(crate) connected: bool,
}

impl ServedRoute {
    pub(crate) fn from_status(status: &wayexpand_core::DaemonStatus) -> Option<Self> {
        Some(Self {
            source: status.field("source")?.to_owned(),
            route_id: status.field("route_id")?.to_owned(),
            backend: status.field("backend")?.to_owned(),
            connected: status.field("state") == Some("connected"),
        })
    }

    /// Whether `status` shows the same route serving at least as well.
    fn restored_by(&self, status: &wayexpand_core::DaemonStatus) -> bool {
        Self::from_status(status).is_some_and(|now| {
            now.source == self.source
                && now.route_id == self.route_id
                && now.backend == self.backend
                && (now.connected || !self.connected)
        })
    }
}

/// A change setup has started to make. Each is journaled before it is made,
/// so a rollback may reverse one that was interrupted halfway; every
/// reversal is safe to apply to a change that did not happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Step {
    EnvironmentChanged,
    TargetEnabled,
    TargetRestarted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RouteJournal {
    version: u32,
    pub(crate) target: String,
    pub(crate) previous_services: Vec<RouteServiceState>,
    pub(crate) previous_route: Option<ServedRoute>,
    /// The previous manager value of every variable setup changes; `None`
    /// means it was unset.
    pub(crate) environment: BTreeMap<String, Option<String>>,
    pub(crate) steps: Vec<Step>,
}

/// The reversals a rollback of `journal` performs, in order. Kept separate
/// from running them so the plan can be tested without systemd.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reversal {
    StopTarget,
    RestoreTargetEnablement(Option<String>),
    RestoreEnvironment,
    StartPrevious(String),
    VerifyPrevious,
}

impl RouteJournal {
    pub(crate) fn new(
        target: &str,
        previous_services: Vec<RouteServiceState>,
        previous_route: Option<ServedRoute>,
    ) -> Self {
        Self {
            version: JOURNAL_VERSION,
            target: target.to_owned(),
            previous_services,
            previous_route,
            environment: BTreeMap::new(),
            steps: Vec::new(),
        }
    }

    pub(crate) fn reversals(&self) -> Vec<Reversal> {
        let touched_target = self
            .steps
            .iter()
            .any(|step| matches!(step, Step::TargetEnabled | Step::TargetRestarted));
        let restarted = self.steps.contains(&Step::TargetRestarted);
        let mut plan = Vec::new();
        if touched_target {
            // Stopping comes first, so the environment is never restored
            // underneath a running replacement.
            if restarted {
                plan.push(Reversal::StopTarget);
            }
            plan.push(Reversal::RestoreTargetEnablement(
                self.previous_services
                    .iter()
                    .find(|state| state.unit == self.target)
                    .map(|state| state.unit_file_state.clone()),
            ));
        }
        if self.steps.contains(&Step::EnvironmentChanged) && !self.environment.is_empty() {
            plan.push(Reversal::RestoreEnvironment);
        }
        // Only a restart displaced anything that was running: the target's
        // Conflicts= stopped the other route, or the target itself was
        // restarted with the new environment.
        if restarted {
            let active = self
                .previous_services
                .iter()
                .filter(|state| state.active)
                .map(|state| state.unit.clone())
                .collect::<Vec<_>>();
            let any_active = !active.is_empty();
            plan.extend(active.into_iter().map(Reversal::StartPrevious));
            if any_active && self.previous_route.is_some() {
                plan.push(Reversal::VerifyPrevious);
            }
        }
        plan
    }
}

fn journal_path() -> Option<PathBuf> {
    let state = env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".local/state"))
        })?;
    Some(state.join("wayexpand/setup-route-transaction.json"))
}

fn write_journal(journal: &RouteJournal) -> Result<()> {
    let path = journal_path().context("cannot locate the setup journal: HOME is not set")?;
    let directory = path.parent().expect("the journal path has a parent");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory)
        .with_context(|| format!("could not create {}", directory.display()))?;
    let temporary = path.with_extension("json.tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)
        .with_context(|| format!("could not write {}", temporary.display()))?;
    file.write_all(&serde_json::to_vec(journal)?)?;
    file.sync_all()?;
    fs::rename(&temporary, &path).with_context(|| format!("could not write {}", path.display()))?;
    Ok(())
}

fn read_journal() -> Result<Option<RouteJournal>> {
    let Some(path) = journal_path() else {
        return Ok(None);
    };
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", path.display()))
        }
    };
    let journal: RouteJournal = serde_json::from_slice(&bytes).with_context(|| {
        format!(
            "the interrupted-setup journal {} is unreadable; inspect `systemctl --user status` and remove it once the services are as you want them",
            path.display()
        )
    })?;
    if journal.version != JOURNAL_VERSION || !ROUTE_SERVICES.contains(&journal.target.as_str()) {
        bail!(
            "the interrupted-setup journal {} was written by another WayExpand version; inspect `systemctl --user status` and remove it once the services are as you want them",
            path.display()
        );
    }
    Ok(Some(journal))
}

fn remove_journal() -> Result<()> {
    if let Some(path) = journal_path() {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("could not remove {}", path.display()))
            }
        }
    }
    Ok(())
}

// --- cancellation -----------------------------------------------------

static TRANSACTION_ACTIVE: AtomicBool = AtomicBool::new(false);
static CANCEL_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_termination_signal(signal: libc::c_int) {
    if TRANSACTION_ACTIVE.load(Ordering::SeqCst) {
        CANCEL_REQUESTED.store(true, Ordering::SeqCst);
    } else {
        // Nothing to undo: end as the default action would.
        // SAFETY: _exit is async-signal-safe.
        unsafe { libc::_exit(128 + signal) };
    }
}

fn install_cancellation_handler() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        for signal in [libc::SIGTERM, libc::SIGINT] {
            // SAFETY: the handler only touches atomics and calls _exit.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction =
                    on_termination_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
                action.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut action.sa_mask);
                libc::sigaction(signal, &action, std::ptr::null_mut());
            }
        }
    });
}

/// Fail with a cancellation error once SIGTERM or SIGINT arrived during the
/// route switch. Long waits call this so the rollback can run.
pub(crate) fn check_cancelled() -> Result<()> {
    if CANCEL_REQUESTED.load(Ordering::SeqCst) {
        bail!("setup was cancelled");
    }
    Ok(())
}

// --- the transaction --------------------------------------------------

pub(crate) fn snapshot_route_services() -> Result<Vec<RouteServiceState>> {
    let mut states = Vec::new();
    for unit in ROUTE_SERVICES {
        let (status, output) = crate::setup_ibus::command_output_with_status(
            "systemctl",
            &[
                "--user",
                "show",
                unit,
                "--property=LoadState",
                "--property=UnitFileState",
                "--property=ActiveState",
            ],
        )
        .ok_or_else(|| anyhow::anyhow!("could not inspect {unit} before setup"))?;
        if !status.success() {
            bail!("systemd could not inspect {unit} before setup");
        }
        let fields = output
            .lines()
            .filter_map(|line| line.split_once('='))
            .collect::<std::collections::HashMap<_, _>>();
        if fields.get("LoadState").copied().unwrap_or_default() == "not-found" {
            continue;
        }
        let unit_file_state = fields.get("UnitFileState").copied().unwrap_or_default();
        let active_state = fields.get("ActiveState").copied().unwrap_or_default();
        if unit_file_state.is_empty() || active_state.is_empty() {
            bail!("systemd returned incomplete state for {unit}; setup made no service changes");
        }
        states.push(RouteServiceState {
            unit: unit.to_owned(),
            unit_file_state: unit_file_state.to_owned(),
            active: active_state == "active",
        });
    }
    Ok(states)
}

/// A route switch in progress. Every mutation goes through [`Self::record`]
/// first, so the journal on disk always covers what may have changed.
pub(crate) struct RouteTransaction {
    journal: RouteJournal,
}

impl RouteTransaction {
    pub(crate) fn begin(journal: RouteJournal) -> Result<Self> {
        install_cancellation_handler();
        CANCEL_REQUESTED.store(false, Ordering::SeqCst);
        write_journal(&journal)?;
        TRANSACTION_ACTIVE.store(true, Ordering::SeqCst);
        Ok(Self { journal })
    }

    pub(crate) fn record_environment(
        &mut self,
        previous: &BTreeMap<String, Option<String>>,
    ) -> Result<()> {
        check_cancelled()?;
        self.journal.environment = previous.clone();
        self.journal.steps.push(Step::EnvironmentChanged);
        write_journal(&self.journal)
    }

    pub(crate) fn record(&mut self, step: Step) -> Result<()> {
        check_cancelled()?;
        self.journal.steps.push(step);
        write_journal(&self.journal)
    }

    pub(crate) fn commit(self) -> Result<()> {
        TRANSACTION_ACTIVE.store(false, Ordering::SeqCst);
        remove_journal()
    }

    /// Reverse the recorded changes. The journal is removed only when every
    /// reversal succeeded, so `--recover` can retry the rest.
    pub(crate) fn roll_back(self) -> Result<RollbackOutcome> {
        let outcome = roll_back_journal(&self.journal);
        TRANSACTION_ACTIVE.store(false, Ordering::SeqCst);
        outcome
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RollbackOutcome {
    /// Nothing had been changed yet.
    NothingChanged,
    /// Everything changed was reversed, and a displaced service is serving
    /// its previous route again.
    Restored,
}

fn roll_back_journal(journal: &RouteJournal) -> Result<RollbackOutcome> {
    let reversals = journal.reversals();
    if reversals.is_empty() {
        remove_journal()?;
        println!("WAYEXPAND_SETUP_ROLLBACK=not_needed");
        return Ok(RollbackOutcome::NothingChanged);
    }
    let target = journal.target.as_str();
    let mut failures = Vec::new();
    for reversal in reversals {
        let result = match &reversal {
            Reversal::StopTarget => ensure(
                &["--user", "stop", target],
                format!("could not stop the attempted route {target}"),
            ),
            Reversal::RestoreTargetEnablement(previous) => match previous.as_deref() {
                Some("enabled") => ensure(
                    &["--user", "enable", target],
                    format!("could not restore enablement for {target}"),
                ),
                Some("enabled-runtime") => ensure(
                    &["--user", "enable", "--runtime", target],
                    format!("could not restore runtime enablement for {target}"),
                ),
                // Setup is what enabled a unit that was disabled or not
                // installed; a failed route left enabled would start again
                // at every login.
                Some("disabled") | None => ensure(
                    &["--user", "disable", target],
                    format!("could not disable the attempted route {target}"),
                ),
                Some(_) => Ok(()),
            },
            Reversal::RestoreEnvironment => {
                if crate::setup_service::restore_manager_values(&journal.environment) {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!(
                        "could not restore the previous systemd user environment"
                    ))
                }
            }
            Reversal::StartPrevious(unit) => ensure(
                &["--user", "start", unit],
                format!("could not start the previously active {unit}"),
            ),
            Reversal::VerifyPrevious => verify_previous_route(journal),
        };
        if let Err(error) = result {
            failures.push(format!("{error:#}"));
        }
    }
    if failures.is_empty() {
        remove_journal()?;
        println!("WAYEXPAND_SETUP_ROLLBACK=restored");
        Ok(RollbackOutcome::Restored)
    } else {
        println!("WAYEXPAND_SETUP_ROLLBACK=incomplete");
        bail!(
            "{}. The record of what remains to undo is kept; run `wayexpand setup --recover` to retry",
            failures.join("; ")
        )
    }
}

fn ensure(arguments: &[&str], message: String) -> Result<()> {
    if run_setup_command("systemctl", arguments)?.success() {
        Ok(())
    } else {
        Err(anyhow::anyhow!(message))
    }
}

fn verify_previous_route(journal: &RouteJournal) -> Result<()> {
    let Some(previous) = &journal.previous_route else {
        return Ok(());
    };
    let deadline = Instant::now() + RESTORE_VERIFY_TIMEOUT;
    loop {
        if let Ok(response) = crate::doctor::status::read_daemon_status() {
            if previous.restored_by(&wayexpand_core::DaemonStatus::parse(&response)) {
                println!(
                    "The previous service is serving its {} route again.",
                    previous.route_id
                );
                return Ok(());
            }
        }
        if Instant::now() >= deadline {
            bail!(
                "the previous service was started again, but within {} seconds it did not report its previous {} route{}",
                RESTORE_VERIFY_TIMEOUT.as_secs(),
                previous.route_id,
                if previous.connected { " as connected" } else { "" }
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Finish the rollback of a setup run that was killed before it could undo
/// its changes. Returns whether a journal was found.
pub(crate) fn recover_interrupted() -> Result<bool> {
    let Some(journal) = read_journal()? else {
        return Ok(false);
    };
    println!(
        "An earlier setup run stopped before undoing its changes to {}; restoring the previous WayExpand services and environment first.",
        journal.target
    );
    install_cancellation_handler();
    roll_back_journal(&journal).context("could not finish undoing the interrupted setup run")?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(unit: &str, unit_file_state: &str, active: bool) -> RouteServiceState {
        RouteServiceState {
            unit: unit.into(),
            unit_file_state: unit_file_state.into(),
            active,
        }
    }

    fn journal(previous: Vec<RouteServiceState>, steps: &[Step]) -> RouteJournal {
        let mut journal = RouteJournal::new(
            "wayexpand-input-method.service",
            previous,
            Some(ServedRoute {
                source: "evdev".into(),
                route_id: "kde-evdev-libei".into(),
                backend: "libei".into(),
                connected: true,
            }),
        );
        journal
            .environment
            .insert("WAYLAND_DISPLAY".into(), Some("wayland-0".into()));
        journal.steps = steps.to_vec();
        journal
    }

    #[test]
    fn a_failure_before_any_change_reverses_nothing() {
        let previous = vec![state("wayexpand-input-method.service", "enabled", true)];
        assert!(journal(previous, &[]).reversals().is_empty());
    }

    #[test]
    fn an_environment_change_alone_does_not_touch_a_running_service() {
        let previous = vec![state("wayexpand-input-method.service", "enabled", true)];
        assert_eq!(
            journal(previous, &[Step::EnvironmentChanged]).reversals(),
            [Reversal::RestoreEnvironment]
        );
    }

    #[test]
    fn the_environment_is_restored_before_the_previous_service_starts() {
        let previous = vec![
            state("wayexpand-evdev.service", "enabled", true),
            state("wayexpand-input-method.service", "disabled", false),
        ];
        assert_eq!(
            journal(
                previous,
                &[
                    Step::EnvironmentChanged,
                    Step::TargetEnabled,
                    Step::TargetRestarted
                ]
            )
            .reversals(),
            [
                Reversal::StopTarget,
                Reversal::RestoreTargetEnablement(Some("disabled".into())),
                Reversal::RestoreEnvironment,
                Reversal::StartPrevious("wayexpand-evdev.service".into()),
                Reversal::VerifyPrevious,
            ]
        );
    }

    #[test]
    fn an_enablement_without_a_restart_leaves_the_running_route_alone() {
        let previous = vec![state("wayexpand-input-method.service", "enabled", true)];
        assert_eq!(
            journal(previous, &[Step::TargetEnabled]).reversals(),
            [Reversal::RestoreTargetEnablement(Some("enabled".into()))]
        );
    }

    #[test]
    fn a_target_that_was_not_installed_is_disabled_again() {
        assert_eq!(
            journal(Vec::new(), &[Step::TargetEnabled, Step::TargetRestarted]).reversals(),
            [
                Reversal::StopTarget,
                Reversal::RestoreTargetEnablement(None)
            ]
        );
    }

    #[test]
    fn a_restore_must_serve_the_same_route_as_before() {
        let previous = ServedRoute {
            source: "evdev".into(),
            route_id: "kde-evdev-libei".into(),
            backend: "libei".into(),
            connected: true,
        };
        let status = |fields: &str| wayexpand_core::DaemonStatus::parse(fields);
        assert!(previous.restored_by(&status(
            "source=evdev\nroute_id=kde-evdev-libei\nbackend=libei\nstate=connected\n"
        )));
        assert!(!previous.restored_by(&status(
            "source=evdev\nroute_id=kde-evdev-libei\nbackend=libei\nstate=starting\n"
        )));
        assert!(!previous.restored_by(&status(
            "source=input-method\nroute_id=input-method-v2\nbackend=input-method-v2\nstate=connected\n"
        )));
    }

    #[test]
    fn the_journal_round_trips_values_that_need_escaping() {
        let mut original = journal(Vec::new(), &[Step::EnvironmentChanged]);
        let awkward = "/home/u/My Config/\"quoted\"\\back'slash/ünï\tcode";
        original
            .environment
            .insert("XDG_CONFIG_HOME".into(), Some(awkward.into()));
        original.environment.insert("NIRI_SOCKET".into(), None);
        let restored: RouteJournal =
            serde_json::from_slice(&serde_json::to_vec(&original).unwrap()).unwrap();
        assert_eq!(restored, original);
        assert_eq!(
            restored.environment["XDG_CONFIG_HOME"].as_deref(),
            Some(awkward)
        );
    }
}
