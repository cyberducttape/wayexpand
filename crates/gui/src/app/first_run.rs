use crate::app::setup::onboarding_step;
use crate::*;

const ONBOARDING_TRIGGER: &str = ";hello";
const ONBOARDING_REPLACEMENT: &str = "WayExpand is working!";
const SHIPPED_GREETING_TRIGGER: &str = ";;hello";
const SHIPPED_GREETING_REPLACEMENT: &str = "Hello from Wayland!";
/// What `wayexpand shortcut set` assigns without an argument.
const DEFAULT_PICKER_SHORTCUT: &str = "Ctrl+Alt+Space";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FirstRunOutcome {
    WorkingInTestedApplication,
    UserConfirmedInTestedApplication,
    ConfiguredAwaitingTest,
    SafeFallback,
    SetupConsentRequired,
    SetupIncomplete,
}

fn first_run_outcome(
    route_ready: bool,
    replacement_admitted: bool,
    quick_picker_available: bool,
    test_snippet_available: bool,
    real_app_test_verified: bool,
    machine_observed: bool,
) -> FirstRunOutcome {
    if !route_ready {
        FirstRunOutcome::SetupIncomplete
    } else if replacement_admitted && test_snippet_available && real_app_test_verified {
        if machine_observed {
            FirstRunOutcome::WorkingInTestedApplication
        } else {
            FirstRunOutcome::UserConfirmedInTestedApplication
        }
    } else if replacement_admitted {
        FirstRunOutcome::ConfiguredAwaitingTest
    } else if quick_picker_available {
        FirstRunOutcome::SafeFallback
    } else {
        FirstRunOutcome::SetupConsentRequired
    }
}

fn first_run_outcome_label(strings: &Strings, outcome: FirstRunOutcome) -> &'static str {
    match outcome {
        FirstRunOutcome::WorkingInTestedApplication => strings.outcome_working(),
        FirstRunOutcome::UserConfirmedInTestedApplication => strings.outcome_user_confirmed(),
        FirstRunOutcome::ConfiguredAwaitingTest => strings.outcome_configured_awaiting_test(),
        FirstRunOutcome::SafeFallback => strings.outcome_safe_fallback(),
        FirstRunOutcome::SetupConsentRequired => strings.outcome_review_setup(),
        FirstRunOutcome::SetupIncomplete => strings.outcome_setup_incomplete(),
    }
}

fn replacement_test_is_admitted(
    route_ready: bool,
    atomic_replace: Option<bool>,
    replacement_assurance: Option<runtime::ReplacementAssurance>,
    compatibility_mode: Option<wayexpand_core::CompatibilityMode>,
) -> bool {
    route_ready
        && (atomic_replace == Some(true)
            && replacement_assurance == Some(runtime::ReplacementAssurance::Verified)
            || compatibility_mode
                .is_some_and(|mode| mode != wayexpand_core::CompatibilityMode::Off))
}

fn compatibility_replacement_is_active(
    route_ready: bool,
    replacement_admitted: bool,
    atomic_replace: Option<bool>,
    ibus_route: bool,
) -> bool {
    route_ready && replacement_admitted && (ibus_route || atomic_replace != Some(true))
}

/// Whether the active route can proceed to a real application test. A scoped
/// route waiting for an allowed application is operational, but not currently
/// matching in the setup window; show the route-aware test instructions
/// instead of misreporting it as disconnected. Missing or contradictory
/// telemetry must still fail closed.
fn matching_ready_or_waiting_for_application(
    matching_available: Option<&str>,
    matching_unavailable_reason: Option<&str>,
) -> bool {
    matching_available == Some("true") && matching_unavailable_reason == Some("none")
        || matching_available == Some("false")
            && matches!(
                matching_unavailable_reason,
                Some("application_scope_unknown" | "application_scope_denied")
            )
}

fn daemon_route_test_available(
    route_connected: bool,
    matching_available: Option<&str>,
    matching_unavailable_reason: Option<&str>,
    build_is_current: bool,
) -> bool {
    route_connected
        && build_is_current
        && matching_ready_or_waiting_for_application(
            matching_available,
            matching_unavailable_reason,
        )
}

fn awaiting_application_scope(
    route_ready: bool,
    application_scoped: bool,
    matching_available: Option<&str>,
    matching_unavailable_reason: Option<&str>,
) -> bool {
    route_ready
        && application_scoped
        && matching_available == Some("false")
        && matches!(
            matching_unavailable_reason,
            Some("application_scope_unknown" | "application_scope_denied")
        )
}

/// Whether first-run should judge this desktop by its GNOME IBus route. A
/// companion daemon runs beside the engine, so it never decides this.
#[cfg(test)]
fn uses_gnome_ibus_route(
    is_gnome: bool,
    gnome_source_active: bool,
    gnome_source_registered: bool,
    recommends_ibus: bool,
    daemon_reachable: Option<bool>,
    active_daemon_source: Option<&str>,
) -> bool {
    uses_gnome_ibus_route_with_scope(
        is_gnome,
        gnome_source_active,
        gnome_source_registered,
        recommends_ibus,
        daemon_reachable,
        active_daemon_source,
        false,
    )
}

pub(super) fn uses_gnome_ibus_route_with_scope(
    is_gnome: bool,
    gnome_source_active: bool,
    gnome_source_registered: bool,
    recommends_ibus: bool,
    daemon_reachable: Option<bool>,
    active_daemon_source: Option<&str>,
    terminal_only_daemon: bool,
) -> bool {
    // A live engine process can have stale contexts without being selected by
    // GNOME. An active source proves the route; a registered source identifies
    // the route that needs repair only when no other typing backend is active,
    // unless that backend is limited to terminal applications. A recommendation
    // likewise must not override an explicit full-coverage typing route.
    let no_active_typing_daemon = daemon_reachable == Some(false)
        || daemon_reachable == Some(true) && active_daemon_source == Some("stdin")
        || terminal_only_daemon;
    is_gnome
        && (gnome_source_active
            || (gnome_source_registered || recommends_ibus) && no_active_typing_daemon)
}

/// Whether a saved snippet can drive the real-application test: enabled,
/// global, static text with no command or template to render.
pub(super) fn desktop_testable(expansion: &ExpansionConfig) -> bool {
    expansion.is_keyboard_matchable()
        && expansion.app_filter.is_empty()
        && expansion.command.is_none()
        && !expansion.replacement.contains("{{")
}

/// The harmless tutorial snippet the guide can create for the test.
fn is_onboarding_snippet(expansion: &ExpansionConfig) -> bool {
    desktop_testable(expansion)
        && expansion.replacement == ONBOARDING_REPLACEMENT
        && expansion.match_mode == MatchMode::Immediate
        && expansion.tags.iter().any(|tag| tag == "tutorial")
}

/// The greeting every new library starts with (`expansions.toml`). It is as
/// harmless as the tutorial, so a fresh library uses it for the first-run
/// check instead of gaining a second, nearly identical `;hello` example. The
/// CLI's argument-free desktop test accepts the same pair.
fn is_shipped_greeting(expansion: &ExpansionConfig) -> bool {
    desktop_testable(expansion)
        && expansion.answers_to(SHIPPED_GREETING_TRIGGER)
        && expansion.replacement == SHIPPED_GREETING_REPLACEMENT
        && expansion.match_mode == MatchMode::Immediate
}

fn onboarding_snippet(config: &Config) -> Option<&ExpansionConfig> {
    config
        .expansion
        .iter()
        .find(|expansion| is_onboarding_snippet(expansion))
        .or_else(|| {
            config
                .expansion
                .iter()
                .find(|expansion| is_shipped_greeting(expansion))
        })
}

/// Only the dedicated harmless tutorial is used for the automatic first-run
/// check. User snippets may contain private or unexpectedly large text, so
/// they are not repurposed as onboarding test output.
pub(super) fn onboarding_test_snippet(config: &Config) -> Option<&ExpansionConfig> {
    onboarding_snippet(config)
}

impl GuiApp {
    pub(crate) fn clipboard_fallback_allowed(&self) -> bool {
        crate::picker::PickerPolicy::merge(
            &self.config.organization,
            self.administrator_policy.as_ref(),
        )
        .clipboard_allowed
    }

    pub(crate) fn copy_only_picker_available(&self) -> bool {
        crate::picker::copy_only_picker_available(&self.config, self.clipboard_fallback_allowed())
    }

    pub(crate) fn onboarding_ibus_field_limitation(&self) -> &'static str {
        if !self.clipboard_fallback_allowed() {
            self.strings.onboarding_ibus_field_limitation_no_copy()
        } else if self.copy_only_picker_available() {
            self.strings.onboarding_ibus_field_limitation()
        } else {
            self.strings
                .onboarding_ibus_field_limitation_no_eligible_snippet()
        }
    }

    /// Add one harmless, globally applicable tutorial snippet the first time
    /// onboarding needs a real insertion test. Reuse only the shipped
    /// greeting or a dedicated tutorial; never choose arbitrary user text as
    /// test output. The preference prevents an intentionally removed tutorial
    /// from reappearing on every launch.
    pub(crate) fn ensure_onboarding_test_snippet(&mut self) {
        if !self.onboarding_visible
            || self
                .onboarding_test_snippet_created_for
                .iter()
                .any(|identity| crate::settings::matches_config_identity(identity, &self.path))
            || self.onboarding_test_snippet_exists_or_queued()
        {
            return;
        }
        // Failure is reported by create_test_snippet itself; nothing follows.
        let _ = self.add_onboarding_example();
    }

    /// The guide may be rendered before the asynchronous save that adds its
    /// example has committed. Keep the create action unavailable while any
    /// saved, queued, conflicted, or failed candidate already contains it.
    pub(super) fn onboarding_test_snippet_save_pending(&self) -> bool {
        self.pending_save
            .as_ref()
            .is_some_and(|pending| onboarding_test_snippet(&pending.candidate).is_some())
            || self
                .queued_save
                .as_ref()
                .is_some_and(|pending| onboarding_test_snippet(&pending.candidate).is_some())
            || self
                .conflicted_save
                .as_ref()
                .is_some_and(|pending| onboarding_test_snippet(&pending.candidate).is_some())
    }

    pub(super) fn onboarding_test_snippet_save_failed(&self) -> bool {
        self.failed_save
            .as_ref()
            .is_some_and(|pending| onboarding_test_snippet(&pending.candidate).is_some())
    }

    pub(super) fn onboarding_test_snippet_exists_or_queued(&self) -> bool {
        onboarding_test_snippet(&self.config).is_some()
            || self.onboarding_test_snippet_save_pending()
            || self.onboarding_test_snippet_save_failed()
    }

    /// Do not construct an onboarding save that would exceed the library
    /// limit after an already accepted background edit completes.
    pub(crate) fn onboarding_library_at_capacity(&self) -> bool {
        let maximum = wayexpand_core::limits::MAX_EXPANSIONS;
        self.config.expansion.len() >= maximum
            || [
                self.pending_save.as_ref(),
                self.queued_save.as_ref(),
                self.conflicted_save.as_ref(),
                self.failed_save.as_ref(),
            ]
            .into_iter()
            .flatten()
            .any(|pending| pending.candidate.expansion.len() >= maximum)
    }

    /// Record the tutorial only after its config save has committed. The
    /// preference prevents a deliberately removed example from returning, so
    /// writing it before an asynchronous config save succeeds could strand a
    /// first-run library with no example at all.
    pub(crate) fn record_onboarding_test_snippet_saved(&mut self) -> Result<(), String> {
        if !self.onboarding_visible
            || self
                .onboarding_test_snippet_created_for
                .iter()
                .any(|identity| crate::settings::matches_config_identity(identity, &self.path))
            || onboarding_test_snippet(&self.config).is_none()
        {
            return Ok(());
        }
        self.persist_onboarding_state(None, true, None)
    }

    /// Persist the pending-test state so a previously completed guide reopens
    /// if setup was changed and the user postpones verification.
    pub(crate) fn require_desktop_test(&mut self) -> Option<String> {
        self.onboarding_completed = false;
        self.onboarding_visible = true;
        self.desktop_test_dialog_required = true;
        self.desktop_test_verified = false;
        self.desktop_test_verified_application = None;
        self.ensure_onboarding_test_snippet();
        self.persist_onboarding_state(Some(false), false, Some(true))
            .err()
    }

    pub(super) fn start_onboarding_desktop_test(&mut self) {
        self.open_desktop_test(true);
    }

    /// Open a real insertion test from troubleshooting without reopening the
    /// mandatory first-run guide or clearing an existing setup confirmation.
    pub(crate) fn start_desktop_integration_test(&mut self) {
        self.open_desktop_test(false);
    }

    fn open_desktop_test(&mut self, require_onboarding: bool) {
        // Focus confirmation applies to one test attempt only. Reopening the
        // dialog must not carry an old acknowledgement to a different field.
        self.desktop_test_target_acknowledged = false;
        if !self.select_default_desktop_test() {
            self.status = Status::warning(self.strings.status_create_test_expansion_first());
            if require_onboarding {
                return;
            }
        }
        if require_onboarding {
            if let Some(error) = self.require_desktop_test() {
                self.status =
                    Status::warning(self.strings.status_real_app_test_state_unsaved(&error));
            }
        }
        self.test_expansion_dialog_open = true;
    }

    pub(crate) fn finish_onboarding(&mut self) {
        self.picker_start_waiting_for_save = false;
        self.picker_start_finishes_onboarding = false;
        if !self.expansion_observed()
            || self.desktop_test_dialog_required && !self.desktop_test_verified
        {
            self.onboarding_visible = true;
            self.status = Status::warning(self.strings.status_first_run_not_complete());
            return;
        }
        // The verified result lives in memory even if its first disk write
        // failed. Never mark onboarding complete while that report is still
        // unsaved; the visible Finish setup action retries this write.
        if !self.setup_record_saved {
            let Some(record) = self.setup_record.as_ref() else {
                self.onboarding_visible = true;
                self.status = Status::warning(self.strings.verification_not_saved());
                return;
            };
            if let Err(error) = crate::setup_record::save(record) {
                self.onboarding_visible = true;
                self.status = Status::warning(format!(
                    "{} ({error})",
                    self.strings.verification_not_saved()
                ));
                return;
            }
            self.setup_record_saved = true;
        }
        let completion_note = match self
            .setup_record
            .as_ref()
            .and_then(|record| record.verification_method)
        {
            Some(crate::setup_record::VerificationMethod::MachineObserved) => {
                self.strings.onboarding_complete_observed_note()
            }
            Some(crate::setup_record::VerificationMethod::UserConfirmed) | None => {
                self.strings.onboarding_complete_note()
            }
        };
        self.persist_onboarding(completion_note);
    }

    /// Dismiss the guide for good at the user's explicit request. Unlike
    /// finishing it, this records no real-application verification.
    pub(crate) fn skip_onboarding(&mut self) {
        self.picker_start_waiting_for_save = false;
        self.picker_start_finishes_onboarding = false;
        // Keep an earlier confirmed test only when no fresh test is pending.
        // Once setup changes require retesting, skipping must not preserve
        // the old result as current verification.
        let verified = self.setup_record_saved
            && (!self.desktop_test_dialog_required || self.desktop_test_verified)
            && self.setup_record.as_ref().is_some_and(|record| {
                record.outcome == crate::setup_record::SetupOutcome::Verified
            });
        let record_save_error = if !verified {
            let mut record = crate::setup_record::SetupRecord::skipped();
            record.inherit_application_checks(self.setup_record.as_ref());
            let result = crate::setup_record::save(&record);
            self.setup_record = Some(record);
            match result {
                Ok(()) => {
                    self.setup_record_saved = true;
                    None
                }
                Err(error) => {
                    self.setup_record_saved = false;
                    Some(error)
                }
            }
        } else {
            None
        };
        let skipped_note = self.strings.onboarding_skipped_note();
        // If a fresh test was required and the skipped outcome could not be
        // written, keep that requirement on disk. Otherwise an older
        // Verified report could survive the failed write and look current on
        // the next launch.
        let keep_test_required = record_save_error.is_some() && self.desktop_test_dialog_required;
        let result = self.persist_onboarding_state(Some(true), false, Some(keep_test_required));
        self.finish_onboarding_persistence(skipped_note, result);
        if keep_test_required && self.onboarding_completed {
            // The user's skip closes this session's guide, but the unresolved
            // verification must be shown again after restart.
            self.desktop_test_dialog_required = true;
        }
        // The explicit skip still dismisses the guide when only the optional
        // setup report could not be saved. Make that durability loss visible
        // instead of silently claiming the report is on disk.
        if record_save_error.is_some() && self.onboarding_completed {
            self.status = Status::warning(format!(
                "{skipped_note} {}",
                self.strings.setup_outcome_not_saved()
            ));
        }
    }

    /// Finish first run by choosing the safe copy-and-paste workflow. This
    /// closes the guide without claiming that automatic insertion works.
    pub(crate) fn finish_onboarding_with_copy_only(&mut self) {
        self.picker_start_waiting_for_save = false;
        self.picker_start_finishes_onboarding = false;
        if !self.copy_only_picker_available() {
            self.status = Status::warning(self.strings.onboarding_copy_only_unavailable());
            return;
        }
        let already_verified = (!self.desktop_test_dialog_required || self.desktop_test_verified)
            && self.setup_record.as_ref().is_some_and(|record| {
                record.outcome == crate::setup_record::SetupOutcome::Verified
            });
        let already_copy_only = self
            .setup_record
            .as_ref()
            .is_some_and(|record| record.outcome == crate::setup_record::SetupOutcome::CopyOnly);
        if already_verified || already_copy_only {
            // Keep the existing report, but do not treat an in-memory record
            // as durable merely because copy-only setup was selected.
            if !self.setup_record_saved {
                let Some(record) = self.setup_record.as_ref() else {
                    self.status = Status::warning(self.strings.onboarding_copy_only_not_saved());
                    return;
                };
                if crate::setup_record::save(record).is_err() {
                    self.status = Status::warning(self.strings.onboarding_copy_only_not_saved());
                    return;
                }
            }
        } else {
            let mut record = crate::setup_record::SetupRecord::copy_only();
            record.inherit_application_checks(self.setup_record.as_ref());
            if crate::setup_record::save(&record).is_err() {
                self.setup_record_saved = false;
                self.setup_record = Some(record);
                self.status = Status::warning(self.strings.onboarding_copy_only_not_saved());
                return;
            }
            self.setup_record = Some(record);
        }
        self.setup_record_saved = true;
        self.persist_onboarding(self.strings.onboarding_copy_only_note());
    }

    pub(crate) fn use_quick_picker_for_first_run(&mut self) {
        self.start_copy_only_picker(true);
    }

    pub(crate) fn defer_onboarding(&mut self) {
        self.picker_start_waiting_for_save = false;
        self.picker_start_finishes_onboarding = false;
        // Let users continue working for this session while preserving the
        // incomplete state. They can still finish with the copy-only workflow
        // without claiming a real-application verification.
        self.onboarding_visible = false;
        self.status = Status::warning(self.strings.status_setup_deferred());
    }

    pub(crate) fn open_copy_only_picker(&mut self) {
        self.start_copy_only_picker(false);
    }

    /// Existing picker focus and new picker startup both run in the background
    /// so slow acknowledgments never freeze the onboarding window.
    fn start_copy_only_picker(&mut self, finish_onboarding: bool) {
        if self.picker_start_receiver.is_some() {
            self.picker_start_finishes_onboarding |= finish_onboarding;
            return;
        }
        let finish_onboarding = self.picker_start_finishes_onboarding || finish_onboarding;
        if self.save_in_flight() || self.failed_save.is_some() {
            self.picker_start_waiting_for_save = true;
            self.picker_start_finishes_onboarding |= finish_onboarding;
            self.status = Status::info(self.strings.status_picker_waiting_for_config_save());
            return;
        }
        self.picker_start_waiting_for_save = false;
        self.launch_copy_only_picker(finish_onboarding);
    }

    fn launch_copy_only_picker(&mut self, finish_onboarding: bool) {
        self.picker_start_finishes_onboarding = false;
        let executable = match env::current_exe() {
            Ok(executable) => executable,
            Err(error) => {
                self.status = Status::error(
                    self.strings
                        .status_picker_executable_missing(error.to_string()),
                );
                return;
            }
        };
        let config_path = self.path.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        match thread::Builder::new()
            .name("wayexpand-picker-startup".into())
            .spawn(move || {
                let result = (|| {
                    if let Some(focus) = crate::picker::focus_existing_picker_copy_only()? {
                        return Ok(Some(focus));
                    }
                    crate::picker::launch_copy_only_picker(&executable, &config_path)?;
                    Ok(None)
                })()
                .map_err(|error: anyhow::Error| error.to_string());
                let _ = sender.send(result);
            }) {
            Ok(_) => {
                self.picker_start_receiver = Some(receiver);
                self.picker_start_finishes_onboarding = finish_onboarding;
                self.status = Status::info(self.strings.status_picker_opening());
            }
            Err(error) => {
                self.picker_start_finishes_onboarding = false;
                self.status =
                    Status::error(self.strings.status_picker_open_failed(error.to_string()));
            }
        }
    }

    fn take_ready_picker_start(&mut self) -> Option<bool> {
        if !self.picker_start_waiting_for_save
            || self.save_in_flight()
            || self.failed_save.is_some()
        {
            return None;
        }
        self.picker_start_waiting_for_save = false;
        Some(self.picker_start_finishes_onboarding)
    }

    pub(crate) fn poll_picker_start(&mut self, ctx: &egui::Context) {
        if self.picker_start_receiver.is_none() {
            if let Some(finish_onboarding) = self.take_ready_picker_start() {
                self.launch_copy_only_picker(finish_onboarding);
            } else if self.picker_start_waiting_for_save && self.failed_save.is_none() {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
        let Some(receiver) = self.picker_start_receiver.as_ref() else {
            return;
        };
        match receiver.try_recv() {
            Ok(result) => {
                self.picker_start_receiver = None;
                let finish_onboarding =
                    std::mem::replace(&mut self.picker_start_finishes_onboarding, false);
                match result {
                    Ok(Some(crate::picker::ExistingPickerFocus::Unconfirmed)) => {
                        self.status =
                            Status::warning(self.strings.status_picker_focus_unconfirmed());
                    }
                    Ok(Some(crate::picker::ExistingPickerFocus::Confirmed)) | Ok(None) => {
                        self.status = Status::info(self.strings.status_picker_copy_only());
                        if finish_onboarding {
                            if self.save_in_flight() || self.failed_save.is_some() {
                                self.status = Status::warning(
                                    self.strings.status_picker_waiting_for_config_save(),
                                );
                            } else {
                                self.finish_onboarding_with_copy_only();
                            }
                        }
                    }
                    Err(error) => {
                        self.status = Status::error(self.strings.status_picker_open_failed(error));
                    }
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.picker_start_receiver = None;
                self.picker_start_waiting_for_save = false;
                self.picker_start_finishes_onboarding = false;
                self.status = Status::error(
                    self.strings
                        .status_picker_open_failed("picker startup worker stopped"),
                );
            }
        }
    }

    fn persist_onboarding(&mut self, message: &str) {
        let result = self.persist_onboarding_state(Some(true), false, Some(false));
        self.finish_onboarding_persistence(message, result);
    }

    fn finish_onboarding_persistence(&mut self, message: &str, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.onboarding_completed = true;
                self.onboarding_visible = false;
                self.desktop_test_dialog_required = false;
                self.onboarding_show_troubleshooting = false;
                self.status = Status::success(message);
            }
            Err(error) => {
                // Keep the guide visible and incomplete until the user's
                // choice is durable. Otherwise the UI would dismiss setup
                // for this session even though the next launch repeats it.
                self.status = Status::warning(format!("{message} ({error})"));
            }
        }
    }

    pub(crate) fn open_getting_started(&mut self) {
        self.onboarding_visible = true;
        self.onboarding_show_troubleshooting = false;
        self.ensure_onboarding_test_snippet();
        self.refresh_diagnostics(false);
    }

    /// Retry a transient failure to start the GUI's diagnostics and setup
    /// workers without asking the user to close and relaunch the application.
    pub(crate) fn retry_background_runtime(&mut self) {
        self.runtime_unavailable = false;
        self.daemon_reachable = None;
        self.diagnostics_checked_at = None;
        self.route_plan = None;
        match self.start_runtime() {
            Ok(()) => self.status = Status::info(self.strings.first_run_checking()),
            Err(error) => {
                eprintln!("WayExpand background runtime could not start: {error:#}");
                self.runtime_unavailable = true;
                self.daemon_reachable = None;
                self.status = Status::error(self.strings.background_runtime_unavailable(
                    self.clipboard_fallback_allowed(),
                    self.copy_only_picker_available(),
                ));
            }
        }
    }

    /// The login entry that reopens WayExpand after a GNOME setup logout is
    /// one-shot. A launch from it already removed it in `main`; any other
    /// launch removes this configuration's entry when it has no pending
    /// setup, so WayExpand never keeps starting at every login. An entry
    /// continuing another configuration's setup is kept.
    ///
    /// A launch continues setup by itself only for the transaction its entry
    /// was made for: after a cancel and a new pause, a delayed launch from
    /// the old entry just opens WayExpand.
    pub(crate) fn prepare_finish_setup_launch(
        &mut self,
        launched_by_login_entry: bool,
        transaction: Option<&str>,
    ) {
        if !launched_by_login_entry && !self.gnome_setup_resume_pending {
            if let Err(error) = wayexpand_core::remove_finish_setup_autostart_for(&self.path) {
                eprintln!("could not remove the one-time WayExpand login entry: {error}");
                let notice = self.strings.login_entry_not_removed(error.to_string());
                self.notices.push(notice);
            }
        }
        self.finish_setup_transaction = transaction
            .filter(|_| launched_by_login_entry && self.gnome_setup_resume_pending)
            .filter(|transaction| paused_setup_transaction_is(&self.path, transaction))
            .map(str::to_owned);
    }

    /// Continue the paused setup the user already started, once, as soon as
    /// no other task is running. Guided setup still stops and asks for any
    /// consent or administrator approval it has not been given.
    pub(crate) fn continue_finish_setup_launch(&mut self) {
        if self.finish_setup_transaction.is_none() || self.setup_task.is_some() {
            return;
        }
        let Some(transaction) = self.finish_setup_transaction.take() else {
            return;
        };
        // Checked again here, not only at launch: a cancel and a new pause
        // in between must not let this launch continue the newer setup.
        if self.gnome_setup_resume_pending && paused_setup_transaction_is(&self.path, &transaction)
        {
            self.finish_paused_setup_transaction(transaction);
        }
    }

    /// Continue a setup paused for logout. Everything approved before the
    /// logout is reused; guided setup asks only for what is still missing.
    pub(crate) fn finish_paused_setup(&mut self) {
        // The user chose to finish the setup that is paused now; bind the
        // run to that transaction so a change before it starts is noticed.
        match pending_paused_setup_transaction(&self.path) {
            Some(pending) => self.finish_paused_setup_transaction(pending),
            None => {
                self.logout_to_finish_setup = false;
                self.start_guided_setup();
            }
        }
    }

    fn finish_paused_setup_transaction(&mut self, transaction: String) {
        self.logout_to_finish_setup = false;
        self.finish_paused_setup_transaction = Some(transaction);
        self.start_guided_setup();
        if self.setup_task.is_none() {
            self.finish_paused_setup_transaction = None;
        }
    }

    /// The user's explicit choice on the logout card: reopen WayExpand once
    /// after the next login to finish, or not.
    fn set_finish_setup_reopen(&mut self, reopen: bool) {
        let result = if reopen {
            std::env::current_exe().and_then(|gui| {
                wayexpand_core::install_finish_setup_autostart(
                    &wayexpand_core::stable_gui_executable(&gui),
                    &self.path,
                )
                .map(drop)
            })
        } else {
            wayexpand_core::remove_finish_setup_autostart_for(&self.path).map(drop)
        };
        if let Err(error) = result {
            // Say why and what to do: another setup holding the entry, a
            // filesystem that cannot hold it safely and a permissions problem
            // need different steps. It stays until closed.
            let notice = login_entry_problem(&self.strings, &error);
            self.status = Status::warning(self.strings.logout_to_finish_auto_failed());
            self.notices.push(notice);
        }
    }

    fn cancel_gnome_setup_resume(&mut self) {
        self.start_cli_task(
            vec!["setup".into(), "--cancel-resume".into()],
            self.strings.gnome_resume_title().into(),
            self.strings.gnome_resume_cancelled().into(),
        );
    }

    /// Keep the first-run guide available after saving the tutorial snippet.
    /// The preview below checks matching locally; the user separately confirms
    /// whether a real application received the replacement.
    /// Readiness uses the same evidence model as the next-step adviser.
    /// `wayexpand-control.service` is deliberately not a substitute for the
    /// GNOME IBus engine.
    pub(crate) fn gnome_ibus_route_ready(&self) -> bool {
        super::next_step::gnome_ibus_route_configured(&self.situation())
    }

    pub(crate) fn render_first_run(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        let gnome_resume_marker_present =
            wayexpand_core::gnome_ibus_setup_resume_marker_present(&self.path);
        let desktop = env::var("XDG_CURRENT_DESKTOP")
            .or_else(|_| env::var("XDG_SESSION_DESKTOP"))
            .unwrap_or_else(|_| self.strings.unknown_desktop().into());
        let is_wayland = env::var_os("WAYLAND_DISPLAY").is_some();
        let app_context_available = self.backend_status.iter().any(|status| {
            status.kind == wayexpand_core::BackendKind::WindowTracker
                && status.state == BackendState::Available
        });
        let route_contract = self
            .recommended_route
            .map(|route| route.contract())
            .or_else(|| {
                self.route_plan
                    .as_ref()
                    .and_then(|plan| plan.routes.first().map(|route| route.contract))
            });
        let recommendation = route_contract.and_then(|route| {
            route_recommendation(
                route,
                self.route_plan.as_ref(),
                self.selection_capabilities.as_ref(),
                &self.backend_status,
                self.ibus_route.as_ref(),
            )
        });
        let (recommended_route, recommended_route_detail) =
            self.strings.onboarding_recommended_route(recommendation);
        let daemon_running = self.daemon_reachable == Some(true);
        // The control-only service (stdin source) runs the Quick Picker and
        // hotkeys and captures nothing; it is a typing route only through
        // the IBus engine beside it.
        let control_only = daemon_running
            && runtime::status_field(&self.daemon_status, "source").as_deref() == Some("stdin");
        // The IBus route needs no typing service; a live engine means
        // WayExpand is already on (the same rule as `next_step`).
        // Until the first status answer arrives, "not running" would be a
        // guess, and offering Turn on could start setup for a running service.
        let route_connected = daemon_running
            && !control_only
            && !self.paused
            && self.route_state == Some(runtime::RouteState::Connected);
        // A scoped route waiting for a compatible application remains
        // operational; the test prompt below directs the user to that app.
        // Other explicit matching blockers keep the first expansion gated.
        let daemon_build = daemon_running.then(|| runtime::daemon_build_state(&self.daemon_status));
        let terminal_only_daemon =
            daemon_running && super::next_step::terminal_route_is_scoped(&self.daemon_status);
        let gnome_ibus = uses_gnome_ibus_route_with_scope(
            self.compositor == wayexpand_backend_selection::Compositor::Gnome
                || self.ibus_route.as_ref().is_some_and(|report| {
                    report.desktop == wayexpand_backend_ibus::chain::IbusDesktop::Gnome
                }),
            self.ibus_route
                .as_ref()
                .and_then(|report| report.check("gnome-source-active"))
                .is_some_and(|check| {
                    check.state == wayexpand_backend_ibus::chain::IbusCheckState::Pass
                }),
            self.ibus_route
                .as_ref()
                .and_then(|report| report.check("gnome-source-registered"))
                .is_some_and(|check| {
                    check.state == wayexpand_backend_ibus::chain::IbusCheckState::Pass
                }),
            self.recommended_route
                .is_some_and(|route| route.setup_backend() == "ibus"),
            self.daemon_reachable,
            runtime::status_field(&self.daemon_status, "source").as_deref(),
            terminal_only_daemon,
        );
        let kde_ibus = self.compositor == wayexpand_backend_selection::Compositor::KdePlasma
            && terminal_only_daemon
            && (self.ibus_active
                || self.ibus_route.as_ref().is_some_and(|report| {
                    report.desktop == wayexpand_backend_ibus::chain::IbusDesktop::KdeWayland
                })
                || self
                    .recommended_route
                    .is_some_and(|route| route.setup_backend() == "ibus"));
        let ibus_only = self.ibus_route_active() && (!daemon_running || control_only);
        let terminal_scoped_active_route =
            terminal_only_daemon && !ibus_only && !gnome_ibus && !kde_ibus;
        let checking = !self.runtime_unavailable
            && self.daemon_reachable.is_none()
            && !ibus_only
            && !gnome_ibus
            && !kde_ibus;
        // A running IBus engine is only a configured GNOME route when GNOME
        // has registered and actually selected the source. A connection by
        // itself must never look like a working desktop integration.
        let route_ready = !self.runtime_unavailable
            && (if self.installation_audit.ready == Some(false) {
                false
            } else if gnome_ibus {
                self.gnome_ibus_route_ready()
            } else if kde_ibus {
                self.ibus_route_active()
                    && self.ibus_check_state("manifest-scope")
                        == wayexpand_backend_ibus::chain::IbusCheckState::Pass
                    && !(self.ibus_route.as_ref().is_some_and(|report| {
                        report.check("desktop").is_some_and(|check| {
                            check.problem_id == Some("WX-KWIN-IBUS-001")
                                && check.state
                                    == wayexpand_backend_ibus::chain::IbusCheckState::Fail
                        })
                    }))
                    && !self.paused
            } else {
                ibus_only && !self.paused
                    || daemon_route_test_available(
                        route_connected,
                        runtime::status_field(&self.daemon_status, "matching_available").as_deref(),
                        runtime::status_field(&self.daemon_status, "matching_unavailable_reason")
                            .as_deref(),
                        daemon_build == Some(runtime::DaemonBuildState::Current),
                    )
            });
        let test_snippet = onboarding_test_snippet(&self.config)
            .map(|expansion| (expansion.trigger.clone(), expansion.replacement.clone()));
        let test_snippet_save_pending =
            test_snippet.is_none() && self.onboarding_test_snippet_save_pending();
        let test_snippet_save_failed =
            test_snippet.is_none() && self.onboarding_test_snippet_save_failed();
        let onboarding_library_full = self.onboarding_library_at_capacity();
        let picker_policy = crate::picker::PickerPolicy::merge(
            &self.config.organization,
            self.administrator_policy.as_ref(),
        );
        let picker_copy_allowed = picker_policy.clipboard_allowed;
        let picker_readiness = self.picker_readiness();
        let picker_policy_notice = (!self.config.expansion.is_empty()
            && !picker_copy_allowed
            && self.administrator_policy.is_some())
        .then(|| match picker_readiness {
            crate::picker::PickerReadiness::TypesDirectly => {
                if let Some(keys) = self
                    .picker_shortcut
                    .as_ref()
                    .and_then(|shortcut| shortcut.keys.as_deref())
                {
                    crate::lang::fill(
                        self.strings.first_run_picker_direct_shortcut_with_keys(),
                        &[&keys],
                    )
                } else {
                    self.strings.first_run_picker_direct_shortcut().to_owned()
                }
            }
            readiness => self.strings.picker_readiness_detail(readiness),
        });
        let sample_trigger = test_snippet
            .as_ref()
            .map(|(trigger, _)| trigger.clone())
            .unwrap_or_else(|| ONBOARDING_TRIGGER.to_owned());
        let matcher_passed = test_snippet.is_some()
            && self.playground.last_trigger.as_deref() == Some(sample_trigger.as_str())
            && self.playground.last_match_app.as_deref() == Some(self.preview_app.trim())
            && test_snippet
                .as_ref()
                .is_some_and(|(_, replacement)| self.playground.text.contains(replacement));
        // A pending or stale diagnostic is not yet a setup failure. Keep the
        // headline aligned with the connection step while it refreshes or
        // reconnects, and reserve the attention state for an observed blocker.
        let setup_check_pending = checking
            || matches!(
                self.current_next_step().map(|(problem, _)| problem),
                Some(
                    super::Problem::InputStatusPending
                        | super::Problem::InputStatusStale
                        | super::Problem::GnomeSourceStatusUnavailable
                        | super::Problem::ReplacementConsentUnknown
                        | super::Problem::Connecting
                        | super::Problem::StatusUnknown
                        | super::Problem::RouteStatusUnknown
                )
            );
        // The dedicated first-run sample is known to be a selectable static
        // entry, so the usual case avoids another scan of the library every
        // frame. Inspect other entries only when no sample is available.
        let quick_picker_available = picker_copy_allowed
            && (test_snippet.is_some()
                || crate::picker::copy_only_picker_available(&self.config, picker_copy_allowed));
        // Consent-based routes can continue through guided setup after the
        // user clicks Turn on. Raw evdev is a separate advanced choice and
        // must not suppress the working copy-only path.
        let route_setup_available = self.recommended_route.is_some()
            || self.route_plan.as_ref().is_some_and(|plan| {
                plan.routes.iter().any(|route| {
                    matches!(
                        route.standing,
                        wayexpand_backend_selection::RouteStanding::Recommended
                            | wayexpand_backend_selection::RouteStanding::Available
                            | wayexpand_backend_selection::RouteStanding::RecommendedAfterAuthorization
                            | wayexpand_backend_selection::RouteStanding::RequiresAuthorization
                    )
                }) || super::setup::consent_guided_setup_backend(Some(plan)).is_some()
            });
        let no_automatic_route = self.runtime_unavailable
            || (!route_ready
                && !setup_check_pending
                && self.diagnostics_checked_at.is_some()
                // A timestamp only says some diagnostics finished; if the
                // route planner did not return a plan (for example because
                // the daemon is off), setup is not known to be unavailable.
                && self.route_plan.is_some()
                && !route_setup_available);
        let quick_picker_is_primary = quick_picker_available && no_automatic_route;
        let status_value = |key: &str| {
            self.daemon_status
                .split(" · ")
                .find_map(|part| part.strip_prefix(&format!("{key}=")))
                .map(str::to_owned)
                .or_else(|| runtime::status_field(&self.daemon_status, key))
        };
        let source = status_value("source").unwrap_or_else(|| "unknown capture".into());
        let restart_unit = match source.as_str() {
            "evdev" => Some("wayexpand-evdev.service"),
            "input-method" | "input-method-v2" => Some("wayexpand-input-method.service"),
            "stdin" => Some("wayexpand-control.service"),
            _ => None,
        };
        let restart_command = restart_unit.map(|unit| format!("systemctl --user restart {unit}"));
        let restart_command = restart_command.as_deref();
        let detail = |key: &str| self.strings.onboarding_route_detail(key).to_owned();
        let route_state_detail = match self.route_state {
            _ if self.runtime_unavailable => detail("waiting"),
            _ if self.paused => detail("paused"),
            // A companion's own route state says nothing about the IBus route.
            _ if route_ready && terminal_scoped_active_route => detail("terminal_only_ready"),
            _ if awaiting_application_scope(
                route_ready,
                self.active_route_is_application_scoped(),
                runtime::status_field(&self.daemon_status, "matching_available").as_deref(),
                runtime::status_field(&self.daemon_status, "matching_unavailable_reason")
                    .as_deref(),
            ) =>
            {
                detail("application_scope_waiting")
            }
            _ if ibus_only || (gnome_ibus || kde_ibus) && route_ready => detail("typing_ready"),
            Some(runtime::RouteState::PermissionRequired) => detail("permission_required"),
            Some(runtime::RouteState::PortalRevoked) => detail("portal_revoked"),
            Some(runtime::RouteState::Unsupported) => detail("unsupported"),
            Some(runtime::RouteState::Failed) => detail("failed"),
            Some(runtime::RouteState::Reconnecting) => detail("reconnecting"),
            Some(runtime::RouteState::Starting) => detail("starting"),
            Some(runtime::RouteState::Degraded) => detail("degraded"),
            Some(runtime::RouteState::Stopped) => detail("stopped"),
            Some(runtime::RouteState::Connected)
                if daemon_build == Some(runtime::DaemonBuildState::RestartRequired) =>
            {
                self.strings.onboarding_stale_daemon_state(restart_command)
            }
            Some(runtime::RouteState::Connected)
                if daemon_build == Some(runtime::DaemonBuildState::Unverified) =>
            {
                self.strings.onboarding_unverified_daemon_state().into()
            }
            Some(runtime::RouteState::Connected) => detail("typing_ready"),
            None if !daemon_running => detail("service_not_running"),
            None => detail("waiting"),
        };
        let route_assurance = self
            .daemon_capabilities
            .as_ref()
            .and_then(|capabilities| capabilities.replacement_assurance)
            .map(|assurance| self.strings.replacement_explanation(assurance));
        // IBus owns replacement consent on both GNOME and KDE. The
        // companion control daemon's injection capabilities are unrelated
        // and may be empty while the selected IBus engine is working.
        let replacement_test_admitted = if gnome_ibus || kde_ibus || ibus_only {
            route_ready
                && self
                    .ibus_route
                    .as_ref()
                    .and_then(|report| report.check("consent"))
                    .is_some_and(|check| {
                        check.state == wayexpand_backend_ibus::chain::IbusCheckState::Pass
                    })
        } else {
            self.daemon_capabilities.as_ref().is_some_and(|caps| {
                replacement_test_is_admitted(
                    route_ready,
                    caps.inject_atomic_replace,
                    caps.replacement_assurance,
                    caps.compatibility_mode,
                )
            })
        };
        let test_observed = self.expansion_observed()
            && (!self.desktop_test_dialog_required || self.desktop_test_verified);
        let outcome = first_run_outcome(
            route_ready,
            replacement_test_admitted,
            quick_picker_available,
            test_snippet.is_some(),
            test_observed,
            test_observed
                && self.verification_status().is_some_and(|(record, stale)| {
                    stale.is_none()
                        && record.verification_method
                            == Some(crate::setup_record::VerificationMethod::MachineObserved)
                }),
        );
        let compatibility_replacement_active = compatibility_replacement_is_active(
            route_ready,
            replacement_test_admitted,
            self.daemon_capabilities
                .as_ref()
                .and_then(|capabilities| capabilities.inject_atomic_replace),
            gnome_ibus || kde_ibus || ibus_only,
        );
        let detected_gnome_version = self
            .compositor_info
            .strip_prefix("GNOME Shell · ")
            .filter(|version| *version != "version unavailable")
            .map(str::to_owned);
        let detected_gnome_major = detected_gnome_version
            .as_deref()
            .and_then(|version| version.split('.').next())
            .filter(|major| !major.is_empty() && major.chars().all(|ch| ch.is_ascii_digit()))
            .map(str::to_owned);

        // Nothing has failed before a new user turns WayExpand on, so that
        // state reads as a neutral next step rather than a problem.
        let not_turned_on = !checking
            && !daemon_running
            && !ibus_only
            && self
                .current_next_step()
                .is_none_or(|(problem, _)| problem != super::Problem::InstallationIncomplete);
        // The library pane shares the window with the guide. At common
        // 800px-wide laptop windows, the guide itself is only about 500px
        // wide; use its compact header there so the first desktop action
        // remains visible above the fold.
        let compact_first_run = ui.available_width() < 700.0 || ui.available_height() < 420.0;
        // At the minimum supported window height, the desktop action can fall
        // below the first visible area. Put the same primary action in the
        // status card there, and leave the normal-height layout unchanged.
        let turn_on_in_summary =
            not_turned_on && !no_automatic_route && ui.available_height() < 420.0;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .id_salt("first_run_guide")
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(if compact_first_run { 4.0 } else { 20.0 });
                    theme::brand_mark(
                        ui,
                        if compact_first_run { 30.0 } else { 36.0 },
                        palette.accent,
                    );
                    ui.label(
                        RichText::new(self.strings.welcome_title())
                            .size(if compact_first_run { 24.0 } else { 26.0 })
                            .strong()
                            .color(ui.visuals().strong_text_color()),
                    );
                    ui.label(
                        RichText::new(if !picker_copy_allowed {
                            if self.administrator_policy.is_none() {
                                self.strings.welcome_intro_policy_unreadable()
                            } else {
                                self.strings.welcome_intro_insert_only()
                            }
                        } else if test_snippet.is_some() {
                            self.strings.welcome_intro()
                        } else if test_snippet_save_pending {
                            self.strings.welcome_intro_preparing_example()
                        } else {
                            self.strings.welcome_intro_needs_example()
                        })
                        .color(palette.muted),
                    );
                });
                ui.add_space(if compact_first_run { 8.0 } else { 14.0 });
                let resume_card_visible =
                    self.gnome_setup_resume_pending && !self.resume_card_postponed;
                if resume_card_visible && self.logout_to_finish_setup {
                    theme::card(ui, palette, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(self.strings.logout_to_finish_title())
                                .strong()
                                .color(palette.accent),
                        );
                        let mut reopen =
                            wayexpand_core::finish_setup_autostart_installed_for(&self.path);
                        ui.label(if reopen {
                            self.strings.logout_to_finish_body_reopens()
                        } else {
                            self.strings.logout_to_finish_body_manual()
                        });
                        if ui
                            .checkbox(&mut reopen, self.strings.logout_to_finish_auto_checkbox())
                            .changed()
                        {
                            self.set_finish_setup_reopen(reopen);
                        }
                        ui.horizontal_wrapped(|ui| {
                            if theme::primary_button(
                                ui,
                                palette,
                                self.strings.logout_to_finish_button(),
                            )
                            .clicked()
                            {
                                self.request_gnome_logout();
                            }
                            if ui.button(self.strings.logout_to_finish_later()).clicked() {
                                self.resume_card_postponed = true;
                            }
                            if ui
                                .button(self.strings.gnome_resume_cancel_button())
                                .clicked()
                            {
                                self.cancel_gnome_setup_resume();
                            }
                        });
                    });
                    ui.add_space(10.0);
                } else if resume_card_visible {
                    theme::card(ui, palette, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(self.strings.gnome_resume_title())
                                .strong()
                                .color(palette.accent),
                        );
                        ui.label(self.strings.gnome_resume_body());
                        ui.horizontal_wrapped(|ui| {
                            if theme::primary_button(
                                ui,
                                palette,
                                self.strings.gnome_resume_button(),
                            )
                            .clicked()
                            {
                                self.finish_paused_setup();
                            }
                            if ui.button(self.strings.logout_to_finish_button()).clicked() {
                                self.request_gnome_logout();
                            }
                            if ui.button(self.strings.logout_to_finish_later()).clicked() {
                                self.resume_card_postponed = true;
                            }
                            if ui
                                .button(self.strings.gnome_resume_cancel_button())
                                .clicked()
                            {
                                self.cancel_gnome_setup_resume();
                            }
                        });
                    });
                    ui.add_space(10.0);
                } else if gnome_resume_marker_present && !self.gnome_setup_resume_pending {
                    theme::card(ui, palette, |ui| {
                        ui.set_width(ui.available_width());
                        ui.colored_label(palette.warning, self.strings.gnome_resume_stale_title());
                        ui.label(self.strings.gnome_resume_stale_body());
                        if ui
                            .button(self.strings.gnome_resume_cancel_button())
                            .clicked()
                        {
                            self.cancel_gnome_setup_resume();
                        }
                    });
                    ui.add_space(10.0);
                }
                theme::card(ui, palette, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(if self.runtime_unavailable {
                                self.strings.background_runtime_unavailable(
                                    self.clipboard_fallback_allowed(),
                                    self.copy_only_picker_available(),
                                )
                            } else if setup_check_pending {
                                self.strings.first_run_checking()
                            } else if no_automatic_route
                                && outcome == FirstRunOutcome::SetupIncomplete
                            {
                                if quick_picker_available {
                                    self.strings.outcome_picker_ready()
                                } else {
                                    first_run_outcome_label(&self.strings, outcome)
                                }
                            } else if not_turned_on && outcome == FirstRunOutcome::SetupIncomplete {
                                self.strings.outcome_not_turned_on()
                            } else {
                                first_run_outcome_label(&self.strings, outcome)
                            })
                            .strong()
                            .color(
                                if setup_check_pending || not_turned_on {
                                    palette.muted
                                } else {
                                    match outcome {
                                        FirstRunOutcome::WorkingInTestedApplication => {
                                            palette.success
                                        }
                                        _ => palette.warning,
                                    }
                                },
                            ),
                        );
                        if quick_picker_available {
                            // Copy and paste is the clear next action only
                            // when this desktop has no automatic route to set
                            // up. Otherwise step 1 carries the one primary
                            // action (Turn on, a repair, or a recheck), and
                            // two highlighted buttons would compete.
                            let quick_picker_button = if !quick_picker_is_primary {
                                ui.button(self.strings.first_run_use_quick_picker())
                            } else {
                                theme::primary_button(
                                    ui,
                                    palette,
                                    self.strings.first_run_use_quick_picker(),
                                )
                            };
                            if quick_picker_button.clicked() {
                                self.use_quick_picker_for_first_run();
                            }
                        }
                        if self.runtime_unavailable {
                            let retry_button = if quick_picker_available {
                                theme::secondary_button(
                                    ui,
                                    palette,
                                    self.strings.first_run_retry_background(),
                                )
                            } else {
                                theme::primary_button(
                                    ui,
                                    palette,
                                    self.strings.first_run_retry_background(),
                                )
                            };
                            if retry_button.clicked() {
                                self.retry_background_runtime();
                            }
                        }
                        if ui.small_button(self.strings.onboarding_defer()).clicked() {
                            self.defer_onboarding();
                        }
                        // Skipping is always available, including when the
                        // only snippet is the tutorial. It records no
                        // verification and can be reversed from Getting
                        // started in the menu.
                        if ui.small_button(self.strings.onboarding_skip()).clicked() {
                            self.skip_onboarding();
                        }
                    });
                    if turn_on_in_summary {
                        self.turn_on_button(ui, palette, !quick_picker_is_primary);
                    }
                    if let Some(notice) = picker_policy_notice {
                        ui.label(RichText::new(notice).color(palette.warning));
                    }
                    ui.add_space(10.0);

                    // 1. Connect your desktop.
                    onboarding_step(
                        ui,
                        palette,
                        1,
                        self.strings.step_connect_title(),
                        route_ready,
                    );
                    ui.indent("first_run_connect", |ui| {
                        ui.label(
                            RichText::new(if self.runtime_unavailable {
                                self.strings.onboarding_integration_unavailable()
                            } else if no_automatic_route {
                                self.strings.onboarding_automatic_expansion_unavailable()
                            } else {
                                self.strings.onboarding_integration_state(
                                    checking,
                                    route_ready,
                                    recommendation,
                                )
                            })
                            .strong()
                            .color(if route_ready {
                                palette.success
                            } else {
                                palette.muted
                            }),
                        );
                        if checking {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new(self.strings.first_run_checking())
                                        .color(palette.muted),
                                );
                            });
                        } else if !(daemon_running
                            || ibus_only
                            || self.current_next_step().is_some_and(|(problem, _)| {
                                problem == super::Problem::InstallationIncomplete
                            }))
                        {
                            if self.runtime_unavailable {
                                // The card above already explains that route
                                // checks are unavailable and offers retry. Do
                                // not turn missing evidence into a claim that
                                // no safe route exists.
                            } else if no_automatic_route {
                                ui.label(
                                    RichText::new(self.strings.onboarding_no_automatic_route_help(
                                        quick_picker_available,
                                        picker_copy_allowed,
                                    ))
                                    .color(palette.muted),
                                );
                                ui.horizontal_wrapped(|ui| {
                                    if theme::secondary_button(
                                        ui,
                                        palette,
                                        self.strings.first_run_check_again(),
                                    )
                                    .clicked()
                                    {
                                        self.refresh_diagnostics(true);
                                    }
                                    if not_turned_on
                                        && theme::secondary_button(
                                            ui,
                                            palette,
                                            self.strings.onboarding_open_diagnostics(),
                                        )
                                        .clicked()
                                    {
                                        self.diagnostics_open = true;
                                        self.refresh_diagnostics(false);
                                    }
                                });
                            } else {
                                ui.label(
                                    RichText::new(self.strings.onboarding_turn_on_help())
                                        .color(palette.muted),
                                );
                                if !turn_on_in_summary {
                                    self.turn_on_button(ui, palette, !quick_picker_is_primary);
                                }
                            }
                            if self.status.is_error() {
                                ui.colored_label(palette.danger, self.status.text());
                                ui.label(
                                    RichText::new(self.strings.onboarding_setup_recovery())
                                        .small()
                                        .color(palette.muted),
                                );
                            }
                        } else if route_ready {
                            ui.colored_label(
                                palette.success,
                                self.strings.first_run_connected(&route_state_detail),
                            );
                            if compatibility_replacement_active {
                                ui.colored_label(
                                    palette.warning,
                                    self.strings.compatibility_replacement_active(),
                                );
                            }
                        } else {
                            // One problem and one action: the same answer the
                            // banner under the header gives after first run.
                            let busy = self.setup_task.is_some();
                            match self.current_next_step() {
                                Some((problem, action)) => {
                                    ui.colored_label(
                                        palette.warning,
                                        self.strings.user_problem_text(problem),
                                    );
                                    let help = match problem {
                                        super::Problem::InputSourceNotSetUp => {
                                            Some(self.strings.gnome_register_help().to_owned())
                                        }
                                        super::Problem::InputSourceNotSelected => {
                                            Some(self.strings.gnome_select_help().to_owned())
                                        }
                                        _ => None,
                                    };
                                    if let Some(help) = help {
                                        ui.label(RichText::new(help).color(palette.muted));
                                    }
                                    let picker_available = self.copy_only_picker_available();
                                    ui.horizontal_wrapped(|ui| {
                                        if action == super::NextAction::QuickPicker
                                            && !picker_available
                                        {
                                            ui.label(
                                                RichText::new(
                                                    self.strings.onboarding_copy_only_unavailable(),
                                                )
                                                .color(palette.warning),
                                            );
                                        } else if ui
                                            .add_enabled_ui(!busy, |ui| {
                                                theme::primary_button(
                                                    ui,
                                                    palette,
                                                    self.strings.action_label(action),
                                                )
                                            })
                                            .inner
                                            .clicked()
                                        {
                                            self.perform_next_step(action);
                                        }
                                        if action != super::NextAction::CheckAgain
                                            && theme::secondary_button(
                                                ui,
                                                palette,
                                                self.strings.first_run_check_again(),
                                            )
                                            .clicked()
                                        {
                                            self.refresh_diagnostics(true);
                                        }
                                    });
                                    if self.can_offer_recommended_ibus_setup(problem)
                                        && theme::secondary_button(
                                            ui,
                                            palette,
                                            self.strings.onboarding_set_up_recommended_ibus(),
                                        )
                                        .clicked()
                                    {
                                        self.start_guided_setup();
                                    }
                                }
                                None => {
                                    ui.colored_label(
                                        palette.warning,
                                        self.strings.onboarding_session_state(
                                            false,
                                            &route_state_detail,
                                            daemon_build,
                                            restart_command,
                                        ),
                                    );
                                    if theme::secondary_button(
                                        ui,
                                        palette,
                                        self.strings.first_run_check_again(),
                                    )
                                    .clicked()
                                    {
                                        self.refresh_diagnostics(true);
                                    }
                                }
                            }
                        }
                        if !route_ready
                            && !not_turned_on
                            && theme::secondary_button(
                                ui,
                                palette,
                                self.strings.onboarding_open_diagnostics(),
                            )
                            .clicked()
                        {
                            self.diagnostics_open = true;
                            self.refresh_diagnostics(false);
                        }
                        // A healthy terminal-scoped route can still be too
                        // narrow for a user's browser/editor workflow. Keep the
                        // capability recommendation actionable during first run
                        // even when the current route itself has no failure.
                        let current_backend = super::setup::current_guided_setup_backend(
                            self.daemon_reachable,
                            &self.daemon_status,
                            self.route_plan.as_ref(),
                            self.ibus_route_active(),
                        );
                        if route_ready
                            && self
                                .recommended_route
                                .is_some_and(|route| route.setup_backend() == "ibus")
                            && current_backend.is_some_and(|backend| backend != "ibus")
                        {
                            ui.label(
                                RichText::new(self.onboarding_ibus_field_limitation())
                                    .small()
                                    .color(palette.muted),
                            );
                            if theme::secondary_button(
                                ui,
                                palette,
                                self.strings.onboarding_set_up_recommended_ibus(),
                            )
                            .clicked()
                            {
                                self.start_guided_setup();
                            }
                        }
                    });
                    ui.add_space(12.0);

                    // 2. Use the harmless example, or add it if needed.
                    onboarding_step(
                        ui,
                        palette,
                        2,
                        if test_snippet.is_some() {
                            self.strings.step_example_ready_title()
                        } else {
                            self.strings.step_create_title()
                        },
                        test_snippet.is_some(),
                    );
                    ui.indent("first_run_snippet", |ui| {
                        if let Some((trigger, replacement)) = &test_snippet {
                            ui.label(self.strings.first_run_test_trigger_label());
                            ui.horizontal_wrapped(|ui| {
                                ui.colored_label(
                                    palette.success,
                                    RichText::new(trigger).strong().monospace(),
                                );
                                if picker_copy_allowed
                                    && theme::secondary_button(
                                        ui,
                                        palette,
                                        self.strings.first_run_copy_trigger(),
                                    )
                                    .clicked()
                                {
                                    ui.ctx().copy_text(trigger.clone());
                                    self.status =
                                        Status::info(self.strings.first_run_trigger_copied());
                                }
                            });
                            ui.label(crate::lang::fill(
                                self.strings.first_run_expected_output(),
                                &[replacement],
                            ));
                        } else if test_snippet_save_pending {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new(self.strings.status_saving())
                                        .color(palette.muted),
                                );
                            });
                        } else if test_snippet_save_failed {
                            ui.colored_label(
                                palette.warning,
                                self.strings.onboarding_test_snippet_save_failed(),
                            );
                            if ui
                                .add_enabled(
                                    !self.save_in_flight(),
                                    egui::Button::new(self.strings.retry_save()),
                                )
                                .clicked()
                            {
                                self.retry_failed_save();
                            }
                        } else if onboarding_library_full {
                            ui.colored_label(
                                palette.warning,
                                self.strings.onboarding_snippet_capacity_reached(),
                            );
                        } else {
                            ui.label(
                                RichText::new(self.strings.onboarding_snippet_help())
                                    .color(palette.muted),
                            );
                            ui.horizontal_wrapped(|ui| {
                                if theme::primary_button(
                                    ui,
                                    palette,
                                    self.strings.create_test_snippet(),
                                )
                                .clicked()
                                {
                                    self.create_test_snippet();
                                }
                                // The editor shows a new draft over the guide,
                                // which returns once the snippet is saved or
                                // discarded, with this step checked.
                                if theme::secondary_button(ui, palette, self.strings.new_button())
                                    .clicked()
                                {
                                    self.request_action(PendingAction::New);
                                }
                                if theme::secondary_button(
                                    ui,
                                    palette,
                                    self.strings.import_espanso(),
                                )
                                .clicked()
                                {
                                    self.import_open = true;
                                    self.import_preview = None;
                                }
                            });
                        }
                    });
                    ui.add_space(12.0);

                    // 3. Test it, or fall back to copy and paste.
                    onboarding_step(
                        ui,
                        palette,
                        3,
                        self.strings.step_test_title(),
                        matches!(
                            outcome,
                            FirstRunOutcome::WorkingInTestedApplication
                                | FirstRunOutcome::UserConfirmedInTestedApplication
                        ),
                    );
                    ui.indent("first_run_test", |ui| {
                        let copy_only_selected = self.onboarding_visible
                            && quick_picker_available
                            && self.setup_record.as_ref().is_some_and(|record| {
                                record.outcome == crate::setup_record::SetupOutcome::CopyOnly
                            });
                        if copy_only_selected {
                            ui.label(
                                RichText::new(self.strings.onboarding_copy_only_note())
                                    .color(palette.muted),
                            );
                            if theme::primary_button(ui, palette, self.strings.onboarding_finish())
                                .clicked()
                            {
                                self.finish_onboarding_with_copy_only();
                            }
                        } else if matches!(
                            outcome,
                            FirstRunOutcome::WorkingInTestedApplication
                                | FirstRunOutcome::UserConfirmedInTestedApplication
                        ) {
                            let saved_application = self
                                .verification_status()
                                .filter(|(_, staleness)| staleness.is_none())
                                .and_then(|(record, _)| record.application.as_deref());
                            let application = self
                                .desktop_test_verified_application
                                .as_deref()
                                .or(saved_application)
                                .unwrap_or(self.strings.the_tested_application());
                            ui.colored_label(
                                palette.success,
                                if outcome == FirstRunOutcome::WorkingInTestedApplication {
                                    self.strings.machine_verified_in_application(application)
                                } else {
                                    self.strings.confirmed_in_application(application)
                                },
                            );
                            self.render_login_integration_offer(ui, palette);
                            if self.onboarding_visible
                                && theme::primary_button(
                                    ui,
                                    palette,
                                    self.strings.onboarding_finish(),
                                )
                                .clicked()
                            {
                                self.finish_onboarding();
                            }
                        } else if test_snippet.is_none() {
                            ui.label(
                                RichText::new(self.strings.first_run_test_needs_snippet())
                                    .color(palette.muted),
                            );
                            if test_snippet_save_pending {
                                ui.label(
                                    RichText::new(self.strings.status_saving())
                                        .color(palette.muted),
                                );
                            } else if test_snippet_save_failed {
                                if theme::primary_button(ui, palette, self.strings.retry_save())
                                    .clicked()
                                {
                                    self.retry_failed_save();
                                }
                            } else if onboarding_library_full {
                                ui.colored_label(
                                    palette.warning,
                                    self.strings.onboarding_snippet_capacity_reached(),
                                );
                            } else if theme::primary_button(
                                ui,
                                palette,
                                self.strings.create_test_snippet(),
                            )
                            .clicked()
                            {
                                self.create_test_snippet();
                            }
                        } else if !route_ready && quick_picker_available {
                            let guidance = if no_automatic_route {
                                self.strings.first_run_test_route_unavailable()
                            } else {
                                self.strings.first_run_test_needs_connection()
                            };
                            ui.label(RichText::new(guidance).color(palette.muted));
                        } else if !route_ready {
                            ui.label(
                                RichText::new(
                                    self.strings.first_run_test_needs_connection_insert_only(),
                                )
                                .color(palette.muted),
                            );
                        } else if !replacement_test_admitted {
                            let consent_help = if quick_picker_available {
                                self.strings.authorize_or_use_picker()
                            } else {
                                self.strings.authorize_when_picker_unavailable()
                            };
                            ui.colored_label(palette.warning, consent_help);
                            if theme::primary_button(
                                ui,
                                palette,
                                self.strings.review_setup_and_consent(),
                            )
                            .clicked()
                            {
                                self.review_replacement_consent();
                            }
                        } else {
                            ui.label(
                                RichText::new(if terminal_scoped_active_route {
                                    self.strings.first_run_terminal_test_help()
                                } else if self.active_route_is_application_scoped() {
                                    self.strings.first_run_application_scoped_test_help()
                                } else {
                                    self.strings.first_run_test_help()
                                })
                                .color(palette.muted),
                            );
                            if theme::primary_button(
                                ui,
                                palette,
                                self.strings.test_in_real_application(),
                            )
                            .clicked()
                            {
                                self.start_onboarding_desktop_test();
                            }
                        }
                        if test_snippet.is_some()
                            && outcome != FirstRunOutcome::WorkingInTestedApplication
                        {
                            if matcher_passed {
                                ui.colored_label(
                                    palette.muted,
                                    self.strings.first_run_trigger_works_inside(),
                                );
                            } else if ui.link(self.strings.first_run_try_inside()).clicked() {
                                self.open_onboarding_matcher_preview();
                            }
                        }
                        if self.onboarding_show_troubleshooting {
                            ui.add_space(8.0);
                            ui.colored_label(
                                palette.warning,
                                self.strings.onboarding_troubleshooting_title(),
                            );
                            ui.label(
                                RichText::new(crate::lang::fill(
                                    self.strings.onboarding_troubleshooting_steps(),
                                    &[&sample_trigger],
                                ))
                                .small(),
                            );
                        }
                    });
                    ui.add_space(12.0);

                    // The picker shortcut is useful, but it is not required
                    // to install or verify ordinary expansions. Keep it out
                    // of the three-step first-run path and let users opt into
                    // it after they have seen the core workflow.
                    let shortcut_keys = self
                        .picker_shortcut
                        .as_ref()
                        .and_then(|shortcut| shortcut.keys.clone());
                    let shortcut_offer = self.diagnostics_checked_at.is_some()
                        && (picker_copy_allowed
                            || picker_readiness == crate::picker::PickerReadiness::TypesDirectly)
                        && self
                            .picker_shortcut
                            .as_ref()
                            .is_some_and(|shortcut| shortcut.supported && shortcut.keys.is_none());
                    egui::CollapsingHeader::new(
                        RichText::new(self.strings.step_shortcut_title()).color(palette.muted),
                    )
                    .id_salt("first_run_optional_picker_shortcut")
                    // When policy forbids clipboard use, a verified direct
                    // picker is still available through a desktop shortcut.
                    // Surface that path immediately instead of hiding the
                    // only permitted picker workflow under an optional step.
                    .default_open(
                        !picker_copy_allowed
                            && picker_readiness == crate::picker::PickerReadiness::TypesDirectly,
                    )
                    .show(ui, |ui| {
                        match (&self.picker_shortcut, &shortcut_keys) {
                            (_, Some(keys)) => {
                                ui.colored_label(
                                    palette.success,
                                    self.strings.shortcut_ready(keys),
                                );
                                ui.label(
                                    RichText::new(self.strings.shortcut_change_hint())
                                        .small()
                                        .color(palette.muted),
                                );
                            }
                            (Some(shortcut), None) if !shortcut.supported => {
                                ui.label(
                                    RichText::new(self.strings.shortcut_manual())
                                        .color(palette.muted),
                                );
                            }
                            _ => {
                                ui.label(
                                    RichText::new(self.strings.shortcut_help())
                                        .color(palette.muted),
                                );
                                // Shortcut status arrives with the first
                                // asynchronous diagnostics snapshot. Offer to
                                // set one only once the desktop reports that
                                // it can and none is configured.
                                if shortcut_offer
                                    && ui
                                        .add_enabled(
                                            self.setup_task.is_none(),
                                            egui::Button::new(
                                                self.strings
                                                    .shortcut_use_keys(DEFAULT_PICKER_SHORTCUT),
                                            ),
                                        )
                                        .clicked()
                                {
                                    self.set_picker_shortcut();
                                }
                                if let Some(error) = &self.picker_shortcut_error {
                                    ui.colored_label(palette.warning, error);
                                }
                            }
                        }
                    });
                    ui.add_space(12.0);

                    // Everything a new user does not need to act on, kept
                    // for anyone diagnosing a problem.
                    egui::CollapsingHeader::new(
                        RichText::new(self.strings.first_run_troubleshooting_details())
                            .color(palette.muted),
                    )
                    .id_salt("first_run_troubleshooting_details")
                    .default_open(self.onboarding_show_troubleshooting)
                    .show(ui, |ui| {
                        let note = |text: &str| {
                            RichText::new(text.to_owned()).small().color(palette.muted)
                        };
                        ui.label(note(&self.strings.onboarding_desktop(&desktop, is_wayland)));
                        ui.label(note(
                            &self
                                .strings
                                .onboarding_install_summary(env!("CARGO_PKG_VERSION")),
                        ));
                        if daemon_running || ibus_only {
                            ui.label(note(&self.strings.onboarding_session_state(
                                route_ready,
                                &route_state_detail,
                                daemon_build,
                                restart_command,
                            )));
                        }
                        if let Some(assurance) = route_assurance {
                            ui.label(note(assurance));
                        }
                        if let Some(route) = recommendation {
                            ui.label(note(&format!(
                                "{recommended_route} · {recommended_route_detail}"
                            )));
                            ui.label(
                                RichText::new(format!(
                                    "{} · {}",
                                    route.capture_label, route.injection_label
                                ))
                                .small()
                                .monospace()
                                .color(palette.muted),
                            );
                        } else {
                            ui.label(note(&recommended_route));
                        }
                        ui.label(note(
                            self.strings.onboarding_detection(app_context_available),
                        ));
                        ui.label(note(self.strings.onboarding_app_caveat()));
                        ui.label(note(self.strings.onboarding_probe_caveat()));
                        ui.label(note(self.strings.onboarding_certification_note()));
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .button(self.strings.onboarding_refresh_checks())
                                .clicked()
                            {
                                self.refresh_diagnostics(true);
                            }
                            if ui
                                .button(self.strings.onboarding_open_diagnostics())
                                .clicked()
                            {
                                self.diagnostics_open = true;
                                self.refresh_diagnostics(false);
                            }
                        });
                        if !(daemon_running || ibus_only)
                            && ui.link(self.strings.onboarding_evdev_setup()).clicked()
                        {
                            self.evdev_setup_acknowledged = false;
                            self.evdev_setup_open = true;
                        }
                    });
                });
                ui.add_space(10.0);
                // Compatibility details are useful but do not belong ahead
                // of the first working action, especially in a short window.
                theme::card(ui, palette, |ui| {
                    ui.set_width(ui.available_width());
                    if self.compositor == wayexpand_backend_selection::Compositor::Gnome {
                        let version_hint = detected_gnome_version
                            .as_deref()
                            .map(|version| {
                                self.strings.desktop_compatibility_detected_version(version)
                            })
                            .unwrap_or_else(|| {
                                self.strings.desktop_compatibility_version_hint().to_owned()
                            });
                        ui.label(RichText::new(version_hint).small().color(palette.muted));
                    }
                    egui::CollapsingHeader::new(self.strings.desktop_compatibility_heading())
                        .id_salt("first_run_desktop_compatibility_details")
                        .default_open(false)
                        .show(ui, |ui| {
                            egui::Grid::new("first_run_desktop_compatibility")
                                .num_columns(2)
                                .striped(true)
                                .show(ui, |ui| {
                                    let rows = self.strings.desktop_compatibility_rows();
                                    let detected_major_is_listed =
                                        detected_gnome_major.as_deref().is_some_and(|major| {
                                            rows.iter().any(|(desktop, _)| {
                                                desktop.strip_prefix("GNOME ").is_some_and(
                                                    |versions| {
                                                        versions
                                                            .split(',')
                                                            .any(|version| version.trim() == major)
                                                    },
                                                )
                                            })
                                        });
                                    for (desktop, route) in rows {
                                        let is_detected =
                                            detected_gnome_major.as_deref().is_some_and(|major| {
                                                desktop.strip_prefix("GNOME ").is_some_and(
                                                    |versions| {
                                                        versions
                                                            .split(',')
                                                            .any(|version| version.trim() == major)
                                                    },
                                                ) || desktop.starts_with("Other GNOME")
                                                    && !detected_major_is_listed
                                            });
                                        if is_detected {
                                            let color = if detected_gnome_major
                                                .as_deref()
                                                .is_some_and(|major| {
                                                    matches!(major, "46" | "48" | "50" | "51")
                                                }) {
                                                palette.accent
                                            } else {
                                                palette.warning
                                            };
                                            ui.label(RichText::new(desktop).strong().color(color));
                                            ui.label(RichText::new(route).color(color));
                                        } else {
                                            ui.label(RichText::new(desktop).strong());
                                            ui.label(route);
                                        }
                                        ui.end_row();
                                    }
                                });
                        });
                });
                ui.add_space(16.0);
            });
    }
}

#[cfg(test)]
mod guided_setup_tests {
    use super::{
        compatibility_replacement_is_active, first_run_outcome, first_run_outcome_label,
        replacement_test_is_admitted, uses_gnome_ibus_route, FirstRunOutcome,
    };
    use crate::runtime::ReplacementAssurance;
    use wayexpand_core::CompatibilityMode;

    #[test]
    fn first_run_outcome_requires_a_ready_route_and_a_real_app_confirmation() {
        assert_eq!(
            first_run_outcome(false, false, false, false, false, false),
            FirstRunOutcome::SetupIncomplete
        );
        assert_eq!(
            first_run_outcome(false, true, true, true, true, true),
            FirstRunOutcome::SetupIncomplete,
            "a stale success cannot hide an unavailable route"
        );
        assert_eq!(
            first_run_outcome(true, true, true, true, false, false),
            FirstRunOutcome::ConfiguredAwaitingTest
        );
        assert_eq!(
            first_run_outcome(true, true, true, true, true, true),
            FirstRunOutcome::WorkingInTestedApplication
        );
        assert_eq!(
            first_run_outcome(true, false, true, true, true, true),
            FirstRunOutcome::SafeFallback,
            "a consent change invalidates the previous ready state"
        );
        assert_eq!(
            first_run_outcome(true, false, false, true, true, true),
            FirstRunOutcome::SetupConsentRequired,
            "do not recommend copy and paste when policy blocks the clipboard"
        );
        assert_eq!(
            first_run_outcome(true, true, true, false, true, true),
            FirstRunOutcome::ConfiguredAwaitingTest,
            "removing the test snippet invalidates the previous ready state"
        );
    }

    #[test]
    fn first_run_states_have_distinct_labels_and_only_one_claims_success() {
        let strings = crate::lang::Strings::new(crate::lang::Language::English);
        assert_eq!(
            first_run_outcome_label(&strings, FirstRunOutcome::WorkingInTestedApplication),
            "Verified in the controlled test field"
        );
        assert_eq!(
            first_run_outcome_label(&strings, FirstRunOutcome::ConfiguredAwaitingTest),
            "Configured, awaiting test"
        );
        assert_eq!(
            first_run_outcome_label(&strings, FirstRunOutcome::SafeFallback),
            "Automatic replacement needs review · copy and paste is available"
        );
        assert_eq!(
            first_run_outcome_label(&strings, FirstRunOutcome::SetupConsentRequired),
            "Review setup before testing"
        );
        assert_eq!(
            first_run_outcome_label(&strings, FirstRunOutcome::SetupIncomplete),
            "Automatic expansion needs attention"
        );
    }

    #[test]
    fn policy_blocked_setup_outcome_is_localized() {
        let english = crate::lang::Strings::new(crate::lang::Language::English)
            .outcome_review_setup()
            .to_owned();
        assert_eq!(english, "Review setup before testing");
        for language in [
            crate::lang::Language::German,
            crate::lang::Language::Indonesian,
        ] {
            assert_ne!(
                crate::lang::Strings::new(language).outcome_review_setup(),
                english,
                "the setup outcome should be translated for {language:?}"
            );
        }
    }

    #[test]
    fn no_route_help_only_recommends_quick_picker_when_it_is_available() {
        let strings = crate::lang::Strings::new(crate::lang::Language::English);
        let copy_fallback = strings.onboarding_no_automatic_route_help(true, true);
        assert!(copy_fallback.contains("Use Quick Picker above"));
        assert!(copy_fallback
            .contains("Your snippet library and the rest of WayExpand remain available"));

        let no_snippets = strings.onboarding_no_automatic_route_help(false, true);
        assert!(no_snippets.contains("Add or import a snippet"));
        assert!(!no_snippets.contains("Use Quick Picker"));

        let policy_blocked = strings.onboarding_no_automatic_route_help(false, false);
        assert!(policy_blocked.contains("administrator"));
        assert!(policy_blocked.contains("library remains available"));
        assert!(!policy_blocked.contains("Use Quick Picker"));
    }

    #[test]
    fn visible_status_evidence_names_the_tested_application_and_method() {
        for language in [
            crate::lang::Language::English,
            crate::lang::Language::German,
            crate::lang::Language::Indonesian,
        ] {
            let strings = crate::lang::Strings::new(language);
            let observed = strings.verification_badge("GTK 3 test field", true, false);
            let confirmed = strings.verification_badge("Firefox", false, false);
            let stale = strings.verification_badge("Terminal", true, true);
            assert!(observed.contains("GTK 3 test field"));
            assert!(confirmed.contains("Firefox"));
            assert!(stale.contains("Terminal"));
            assert!(!strings.verification_scope().is_empty());
            assert!(!strings.picker_action_copy().is_empty());
            assert!(!strings.picker_action_insert().is_empty());
        }
    }

    #[test]
    fn compatibility_replacement_is_distinguished_from_atomic_and_copy_only_routes() {
        assert!(compatibility_replacement_is_active(
            true,
            true,
            Some(false),
            false
        ));
        assert!(compatibility_replacement_is_active(true, true, None, true));
        assert!(!compatibility_replacement_is_active(
            true,
            false,
            Some(false),
            false
        ));
        assert!(!compatibility_replacement_is_active(
            false,
            true,
            Some(false),
            false
        ));
        assert!(!compatibility_replacement_is_active(
            true,
            true,
            Some(true),
            false
        ));

        let strings = crate::lang::Strings::new(crate::lang::Language::English);
        assert!(strings
            .compatibility_replacement_active()
            .contains("deletes the trigger and types the replacement separately"));
    }

    #[test]
    fn real_app_test_requires_atomic_admission_or_explicit_compatibility_consent() {
        assert!(replacement_test_is_admitted(
            true,
            Some(true),
            Some(ReplacementAssurance::Verified),
            Some(CompatibilityMode::Off)
        ));
        assert!(!replacement_test_is_admitted(
            true,
            Some(false),
            Some(ReplacementAssurance::Blocked),
            Some(CompatibilityMode::Off)
        ));
        assert!(replacement_test_is_admitted(
            true,
            Some(false),
            Some(ReplacementAssurance::FocusTrackedBestEffort),
            Some(CompatibilityMode::TrackedFocus)
        ));
        assert!(!replacement_test_is_admitted(
            false,
            Some(true),
            Some(ReplacementAssurance::Verified),
            Some(CompatibilityMode::UntrackedFocus)
        ));
    }

    #[test]
    fn only_an_observed_gnome_source_or_setup_recommendation_selects_the_route() {
        assert!(uses_gnome_ibus_route(
            true,
            true,
            false,
            false,
            Some(true),
            Some("evdev")
        ));
        assert!(uses_gnome_ibus_route(
            true,
            false,
            false,
            true,
            Some(false),
            None
        ));
        assert!(uses_gnome_ibus_route(
            true,
            false,
            false,
            true,
            Some(true),
            Some("stdin")
        ));
        assert!(!uses_gnome_ibus_route(
            true,
            false,
            false,
            false,
            Some(false),
            None
        ));
        assert!(!uses_gnome_ibus_route(
            false,
            true,
            false,
            true,
            Some(false),
            None
        ));
        assert!(!uses_gnome_ibus_route(
            true,
            false,
            true,
            true,
            Some(true),
            Some("evdev")
        ));
        // A reachable daemon with missing source information is not proof
        // that no other typing route is active.
        assert!(!uses_gnome_ibus_route(
            true,
            false,
            false,
            true,
            Some(true),
            None
        ));
        assert!(!uses_gnome_ibus_route(
            true,
            false,
            false,
            true,
            Some(true),
            Some("input-method-v2")
        ));
        assert!(!uses_gnome_ibus_route(true, false, false, true, None, None));
    }
}

#[cfg(test)]
mod tests {
    use super::{
        awaiting_application_scope, daemon_route_test_available,
        matching_ready_or_waiting_for_application, onboarding_test_snippet,
    };
    use crate::status::StatusTone;
    use wayexpand_core::{Config, ExpansionConfig};

    #[test]
    fn desktop_test_requires_complete_positive_matching_status() {
        assert!(matching_ready_or_waiting_for_application(
            Some("true"),
            Some("none")
        ));
        assert!(matching_ready_or_waiting_for_application(
            Some("false"),
            Some("application_scope_unknown")
        ));
        assert!(matching_ready_or_waiting_for_application(
            Some("false"),
            Some("application_scope_denied")
        ));
        for (available, reason) in [
            (None, None),
            (Some("false"), Some("none")),
            (Some("true"), None),
            (Some("true"), Some("paused")),
            (Some("false"), Some("paused")),
            (Some("false"), Some("capture_disconnected")),
        ] {
            assert!(
                !matching_ready_or_waiting_for_application(available, reason),
                "available={available:?}, reason={reason:?}"
            );
        }
    }

    #[test]
    fn connected_app_scoped_route_can_offer_its_real_application_test() {
        assert!(daemon_route_test_available(
            true,
            Some("false"),
            Some("application_scope_denied"),
            true,
        ));
        assert!(daemon_route_test_available(
            true,
            Some("false"),
            Some("application_scope_unknown"),
            true,
        ));
        assert!(!daemon_route_test_available(
            true,
            Some("false"),
            Some("paused"),
            true,
        ));
        assert!(!daemon_route_test_available(
            true,
            Some("false"),
            Some("output_unavailable"),
            true,
        ));
        assert!(!daemon_route_test_available(
            false,
            Some("false"),
            Some("application_scope_denied"),
            true,
        ));
        assert!(!daemon_route_test_available(
            true,
            Some("false"),
            Some("application_scope_denied"),
            false,
        ));
    }

    #[test]
    fn app_scoped_route_status_explains_that_a_selected_app_is_needed() {
        assert!(awaiting_application_scope(
            true,
            true,
            Some("false"),
            Some("application_scope_unknown"),
        ));
        assert!(awaiting_application_scope(
            true,
            true,
            Some("false"),
            Some("application_scope_denied"),
        ));
        assert!(!awaiting_application_scope(
            true,
            false,
            Some("false"),
            Some("application_scope_unknown"),
        ));
        assert!(!awaiting_application_scope(
            true,
            true,
            Some("false"),
            Some("paused"),
        ));
        assert!(!awaiting_application_scope(
            false,
            true,
            Some("false"),
            Some("application_scope_denied"),
        ));
    }

    #[test]
    fn failed_onboarding_persistence_keeps_the_guide_open() {
        let path = std::env::temp_dir().join(format!(
            "wayexpand-gui-onboarding-prefs-failure-{}.toml",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let mut app = crate::GuiApp::load(path.clone()).unwrap();
        app.onboarding_completed = false;
        app.onboarding_visible = true;
        app.desktop_test_dialog_required = true;
        app.onboarding_show_troubleshooting = true;

        app.finish_onboarding_persistence("done", Err("disk full".into()));

        assert!(!app.onboarding_completed);
        assert!(app.onboarding_visible);
        assert!(app.desktop_test_dialog_required);
        assert!(app.onboarding_show_troubleshooting);
        assert_eq!(app.status.tone_for_test(), StatusTone::Warning);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn copy_only_picker_waits_until_pending_library_changes_are_saved() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "wayexpand-gui-picker-pending-save-{}-{suffix}.toml",
            std::process::id()
        ));
        let mut app = crate::GuiApp::load(path.clone()).unwrap();
        let (sender, _receiver) = std::sync::mpsc::sync_channel(1);
        app.runtime_sender = Some(sender);
        let mut candidate = app.config.clone();
        candidate.settings.allow_clipboard = !candidate.settings.allow_clipboard;
        assert!(app.queue_save_config(candidate, crate::SaveIntent::Settings));
        assert!(app.save_in_flight());

        app.start_copy_only_picker(true);

        assert!(app.picker_start_receiver.is_none());
        assert!(app.picker_start_waiting_for_save);
        assert!(app.picker_start_finishes_onboarding);
        assert!(!app.onboarding_completed);
        assert_eq!(
            app.status.text(),
            crate::lang::Strings::new(crate::lang::Language::English)
                .status_picker_waiting_for_config_save()
        );
        assert_eq!(app.status.tone_for_test(), StatusTone::Info);
        assert_eq!(app.take_ready_picker_start(), None);
        app.pending_save = None;
        app.failed_save = Some(crate::PendingSave {
            request_id: 0,
            candidate: app.config.clone(),
            base: app.config.clone(),
            base_document: app.config_document.clone(),
            preview_revision: 0,
            intent: crate::SaveIntent::Settings,
            setting_mutation: None,
            attempts: 0,
        });
        assert_eq!(app.take_ready_picker_start(), None);
        app.failed_save = None;
        assert_eq!(app.take_ready_picker_start(), Some(true));
        assert!(!app.picker_start_waiting_for_save);
        drop(app);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn first_run_uses_only_the_global_harmless_tutorial_snippet() {
        let config = Config::parse(
            "[[expansion]]\ntrigger = ';custom-check'\nreplacement = 'Custom check passed'\n",
        )
        .unwrap();
        assert!(onboarding_test_snippet(&config).is_none());

        let mut config = Config::parse("").unwrap();
        let mut tutorial = ExpansionConfig {
            group: String::new(),
            id: ExpansionConfig::new_id(),
            trigger: ";hello".into(),
            aliases: Vec::new(),
            replacement: "WayExpand is working!".into(),
            html: None,
            delivery: wayexpand_core::ExpansionDelivery::Insert,
            description: String::new(),
            tags: vec!["tutorial".into()],
            category: String::new(),
            app_filter: vec!["app_id_exact:org.example.Editor".into()],
            match_mode: Default::default(),
            command: None,
            enabled: true,
            propagate_case: false,
            output_file: None,
        };
        config.expansion.push(tutorial.clone());
        assert!(onboarding_test_snippet(&config).is_none());

        tutorial.app_filter.clear();
        config.expansion[0] = tutorial;
        let snippet = onboarding_test_snippet(&config).expect("global tutorial is testable");
        assert_eq!(snippet.trigger, ";hello");
        assert_eq!(snippet.replacement, "WayExpand is working!");

        // With another testable snippet listed first, the tutorial still wins.
        let mut both = Config::parse(
            "[[expansion]]\ntrigger = ';custom-check'\nreplacement = 'Custom check passed'\n",
        )
        .unwrap();
        both.expansion.push(config.expansion[0].clone());
        assert_eq!(onboarding_test_snippet(&both).unwrap().trigger, ";hello");
    }

    #[test]
    fn invalid_tutorial_variants_are_not_selected_for_first_run() {
        let config = Config::parse(
            "[[expansion]]\ntrigger = ';hello'\nreplacement = 'WayExpand is working! {{field:review}}'\ntags = ['tutorial']\n",
        )
        .unwrap();
        assert!(onboarding_test_snippet(&config).is_none());
    }

    #[test]
    fn a_fresh_library_reuses_its_shipped_greeting_instead_of_adding_a_second_example() {
        let template = Config::parse(include_str!("../../../../expansions.toml")).unwrap();
        let snippet =
            onboarding_test_snippet(&template).expect("the template greeting is testable");
        assert_eq!(snippet.trigger, ";;hello");
        assert_eq!(snippet.replacement, "Hello from Wayland!");

        // An edited greeting is the user's own text and is not reused.
        let edited = Config::parse(
            "[[expansion]]\ntrigger = ';;hello'\nreplacement = 'Hello from my laptop'\n",
        )
        .unwrap();
        assert!(onboarding_test_snippet(&edited).is_none());

        // The dedicated tutorial wins when both exist.
        let both = Config::parse(
            "[[expansion]]\ntrigger = ';;hello'\nreplacement = 'Hello from Wayland!'\n\n[[expansion]]\ntrigger = ';hello'\nreplacement = 'WayExpand is working!'\ntags = ['tutorial']\n",
        )
        .unwrap();
        assert_eq!(onboarding_test_snippet(&both).unwrap().trigger, ";hello");
    }
}

/// The login entry `wayexpand setup --persist-session-environment` installs
/// (the CLI owns its content; the GUI only checks that it is present).
fn login_integration_path() -> Option<std::path::PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .filter(|path| !path.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            env::var_os("HOME")
                .filter(|path| !path.is_empty())
                .map(|home| std::path::PathBuf::from(home).join(".config"))
        })?;
    base.is_absolute()
        .then(|| base.join("autostart/wayexpand-session-environment.desktop"))
}

pub(crate) fn login_integration_installed() -> bool {
    login_integration_path().is_some_and(|path| path.is_file())
}

/// The compositor startup line the CLI printed when this session does not
/// run XDG autostart entries.
pub(crate) fn login_integration_startup_line(output: &str) -> Option<String> {
    let mut lines = output.lines();
    lines.find(|line| line.starts_with("Add this to your compositor's startup configuration"))?;
    lines
        .next()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
}

impl GuiApp {
    /// After the first expansion worked: offer to keep it working across
    /// sign-ins. The CLI picks the integration for this desktop, and it can
    /// be removed again from the same place.
    fn render_login_integration_offer(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        ui.add_space(6.0);
        ui.label(RichText::new(self.strings.login_integration_title()).strong());
        ui.label(
            RichText::new(self.strings.login_integration_body())
                .small()
                .color(palette.muted),
        );
        let busy = self.setup_task.is_some();
        if login_integration_installed() {
            if ui
                .add_enabled(
                    !busy,
                    egui::Button::new(self.strings.login_integration_disable()),
                )
                .clicked()
            {
                self.start_cli_task(
                    vec!["setup".into(), "--remove-session-integration".into()],
                    self.strings.login_integration_removing().into(),
                    self.strings.login_integration_removed().into(),
                );
                if self.setup_task.is_some() {
                    self.cli_task_kind = Some("login-integration".into());
                }
            }
        } else if ui
            .add_enabled(
                !busy,
                egui::Button::new(self.strings.login_integration_enable()),
            )
            .clicked()
        {
            self.start_cli_task(
                vec!["setup".into(), "--persist-session-environment".into()],
                self.strings.login_integration_installing().into(),
                self.strings.login_integration_installed().into(),
            );
            if self.setup_task.is_some() {
                self.cli_task_kind = Some("login-integration".into());
            }
        }
        ui.add_space(6.0);
    }
}

/// A login-entry failure in words a user can act on.
/// The pending paused setup for `config` (its transaction and plan, from
/// one read of the marker), if any. Tests stand in for it so they never
/// write markers under the real account's state directory.
pub(crate) fn pending_paused_setup(
    config: &std::path::Path,
) -> Option<wayexpand_core::SetupResumeTransaction> {
    #[cfg(test)]
    if let Some(pending) = PENDING_TRANSACTION_FOR_TEST.with(|cell| cell.borrow().clone()) {
        return pending;
    }
    wayexpand_core::gnome_ibus_setup_resume_transaction(config)
}

/// The pending paused setup's transaction ID for `config`, if any.
pub(crate) fn pending_paused_setup_transaction(config: &std::path::Path) -> Option<String> {
    pending_paused_setup(config).map(|pending| pending.id)
}

#[cfg(test)]
thread_local! {
    /// `Some(pending)` replaces the marker lookup in this test thread.
    pub(crate) static PENDING_TRANSACTION_FOR_TEST: std::cell::RefCell<
        Option<Option<wayexpand_core::SetupResumeTransaction>>,
    > = const { std::cell::RefCell::new(None) };
}

/// Whether `transaction` is still the pending paused setup for `config`.
pub(crate) fn paused_setup_transaction_is(config: &std::path::Path, transaction: &str) -> bool {
    pending_paused_setup_transaction(config).is_some_and(|pending| pending == transaction)
}

pub(crate) fn login_entry_problem(
    strings: &crate::lang::Strings,
    error: &std::io::Error,
) -> String {
    if let Some(held) = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<wayexpand_core::LoginEntryHeldByOtherSetup>())
    {
        let other = held
            .config
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        return strings.login_entry_held_by_other_setup(&other);
    }
    match error.kind() {
        std::io::ErrorKind::Unsupported => strings.login_entry_unsupported_filesystem().into(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem => {
            strings.login_entry_permission_denied(error.to_string())
        }
        _ => strings.login_entry_failed(error.to_string()),
    }
}
