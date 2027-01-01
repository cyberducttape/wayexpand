//! Background runtime: starting the worker and applying its completions (status, diagnostics, saves, reloads).

use crate::*;

impl GuiApp {
    pub(crate) fn start_runtime(&mut self) -> Result<()> {
        let (control_sender, diagnostics_sender, receiver) =
            runtime::start().context("starting GUI background runtime")?;
        self.runtime_unavailable = false;
        self.runtime_sender = Some(control_sender);
        self.diagnostics_sender = Some(diagnostics_sender);
        self.runtime_receiver = Some(receiver);
        self.refresh_diagnostics(false);
        Ok(())
    }

    pub(crate) fn poll_runtime(&mut self, ctx: &egui::Context) {
        self.retry_pending_compatibility_summary(ctx);
        self.poll_profiles(ctx);
        self.poll_pack_operation(ctx);
        let mut completions = Vec::new();
        let mut disconnected = false;
        if let Some(receiver) = self.runtime_receiver.as_ref() {
            loop {
                match receiver.try_recv() {
                    Ok(completion) => completions.push(completion),
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        for completion in completions {
            match completion {
                runtime::Completion::Recovery { command, result } => {
                    self.finish_recovery(&command, result);
                }
                runtime::Completion::Diagnostics(snapshot) => {
                    let snapshot = *snapshot;
                    self.request_recovery("recovery-status".into());
                    self.backend_status = snapshot.backend_status;
                    self.administrator_policy = snapshot.administrator_policy;
                    self.recommended_route = snapshot.recommended_route;
                    self.route_plan = Some(snapshot.route_plan);
                    self.selection_capabilities = Some(snapshot.selection_capabilities);
                    self.fleet_status = snapshot.fleet_status;
                    self.protocol_probes = snapshot.protocol_probes;
                    self.compositor_info = snapshot.compositor_info;
                    self.permission_health = snapshot.permission_health;
                    self.daemon_status = snapshot.daemon_status;
                    self.daemon_capabilities = snapshot.daemon_capabilities;
                    self.installation_audit = snapshot.installation_audit;
                    self.daemon_reachable = snapshot.daemon_reachable;
                    self.route_state = snapshot.route_state;
                    (self.ibus_active, self.ibus_instance) = runtime::ibus_engine_state();
                    self.ibus_route = Some(snapshot.ibus_route);
                    self.picker_shortcut = snapshot.picker_shortcut;
                    self.diagnostics_checked_at = Some(Instant::now());
                    let continuing_guided_setup = self.guided_setup_waiting_for_route;
                    // A pause sampled before the latest pause or resume is
                    // not shown; a fresh sample is asked for at once.
                    let stale_pause = snapshot.paused.is_some()
                        && !self.pause_sample_is_current(snapshot.sampled_at);
                    if let (Some(paused), false) = (snapshot.paused, stale_pause) {
                        self.paused = paused;
                    }
                    self.diagnostics_running = false;
                    self.next_status_poll = if stale_pause {
                        Instant::now()
                    } else {
                        Instant::now() + Duration::from_secs(2)
                    };
                    if self.guided_setup_waiting_for_route {
                        self.guided_setup_waiting_for_route = false;
                        if self.recommended_route.is_some()
                            || super::setup::consent_guided_setup_backend(self.route_plan.as_ref())
                                .is_some()
                        {
                            // Re-enter the same route-specific flow as the
                            // initial Turn on action. This preserves IBus
                            // preflight and passes other selected backends
                            // explicitly to CLI setup.
                            self.start_guided_setup();
                        } else {
                            self.status = Status::warning(self.strings.setup_no_route_available());
                            self.diagnostics_open = true;
                        }
                    }
                    if snapshot.announce && !continuing_guided_setup {
                        self.status = Status::success(self.strings.status_diagnostics_refreshed());
                    }
                }
                runtime::Completion::SupportPreview(result) => {
                    self.support_preview_loading = false;
                    match result {
                        Ok(report) => {
                            self.support_preview = Some(report);
                            self.support_preview_error = None;
                        }
                        Err(error) => self.support_preview_error = Some(error),
                    }
                }
                runtime::Completion::CompatibilitySummary { generation, result } => {
                    if self.settings_open
                        && self.settings_compatibility_inherit
                        && generation == self.settings_compatibility_generation
                    {
                        match result {
                            Ok((mode, source)) => {
                                self.settings_compatibility_effective_mode = Some(mode);
                                self.settings_compatibility_effective =
                                    self.strings.compatibility_effective(mode, &source);
                            }
                            Err(_error) => {
                                self.settings_compatibility_effective_mode = None;
                                self.settings_compatibility_effective =
                                    self.strings.compatibility_effective_unavailable();
                            }
                        }
                    }
                }
                runtime::Completion::Control { operation, result } => {
                    self.pending_control = self.pending_control.saturating_sub(1);
                    match operation {
                        runtime::Operation::Reload(previous_status) => match result {
                            Ok(_) => {
                                self.daemon_reachable = Some(true);
                                self.status = previous_status;
                            }
                            Err(error) => {
                                self.daemon_reachable = Some(false);
                                self.status = if self.onboarding_visible
                                    && previous_status.is_success()
                                {
                                    let picker_policy = crate::picker::PickerPolicy::merge(
                                        &self.config.organization,
                                        self.administrator_policy.as_ref(),
                                    );
                                    Status::success(if picker_policy.clipboard_allowed {
                                        self.strings.onboarding_saved_for_picker()
                                    } else {
                                        self.strings.onboarding_saved_insert_only()
                                    })
                                } else {
                                    previous_status.with_caveat(
                                        self.strings.status_daemon_not_reloaded(error.to_string()),
                                    )
                                };
                            }
                        },
                        runtime::Operation::Pause { paused } => match result {
                            Ok(_) => {
                                self.pause_pending = false;
                                self.pause_changed_at = Some(Instant::now());
                                self.daemon_reachable = Some(true);
                                self.paused = paused;
                                self.status = Status::success(if paused {
                                    self.strings.status_paused()
                                } else {
                                    self.strings.status_resumed()
                                });
                            }
                            // Not confirmed is not unreachable: the service
                            // may have recorded it. Keep reachability, and
                            // take the next status sample as it comes.
                            Err(error) => {
                                self.pause_pending = false;
                                self.pause_changed_at = Some(Instant::now());
                                self.next_status_poll = Instant::now();
                                self.status = Status::error(
                                    self.strings.status_control_unavailable(error.to_string()),
                                )
                            }
                        },
                        runtime::Operation::Status => match result {
                            Ok(response) => {
                                self.daemon_capabilities =
                                    runtime::DaemonCapabilities::parse(&response);
                                self.daemon_status = response.trim().replace('\n', " · ");
                                self.daemon_reachable = Some(true);
                                let status = wayexpand_core::DaemonStatus::parse(&response);
                                self.route_state = status.route_state();
                                // Status runs on the control thread, after any
                                // pause queued before it; only a pause still
                                // pending makes it stale.
                                if let (Some(paused), false) =
                                    (status.bool_field("paused"), self.pause_pending)
                                {
                                    self.paused = paused;
                                }
                            }
                            Err(error) => {
                                self.daemon_capabilities = None;
                                self.daemon_status = format!("Unavailable: {error}");
                                self.daemon_reachable = Some(false);
                                self.route_state = None;
                            }
                        },
                    }
                }
                runtime::Completion::ConfigReloaded(result) => {
                    self.pending_control = self.pending_control.saturating_sub(1);
                    let Some(expected_revision) = self.pending_reload_revision.take() else {
                        continue;
                    };
                    // A newer reload was asked for while this one ran: its
                    // snapshot may predate that change, so it is replaced
                    // by a fresh one (a conflicted save still merges into
                    // whichever snapshot arrives).
                    if std::mem::take(&mut self.reload_again)
                        && self.conflicted_save.is_none()
                        && result.is_ok()
                    {
                        self.perform_reload();
                        continue;
                    }
                    match *result {
                        // A change that hit a revision conflict is merged
                        // into the disk version (or reported) regardless of
                        // the open draft, which the merge leaves untouched.
                        Ok(snapshot) if self.conflicted_save.is_some() => {
                            self.resolve_conflicted_save(snapshot);
                        }
                        Ok(snapshot) => {
                            if self.config_revision != expected_revision || self.draft_is_dirty() {
                                self.status = Status::warning(
                                    self.strings.status_reload_discarded_due_edits(),
                                );
                            } else {
                                self.apply_reload_snapshot(snapshot);
                            }
                        }
                        Err(error) => {
                            // Nothing was written; say so, and keep the
                            // change for an explicit retry rather than leave
                            // it waiting on a reload that failed.
                            self.keep_conflicted_save();
                            self.status = Status::error(self.strings.status_reload_failed(&error));
                        }
                    }
                }
                runtime::Completion::ConfigSaved { request_id, result } => {
                    self.finish_save(request_id, *result);
                }
            }
        }
        if disconnected {
            // Apply every message drained above before deciding which pending
            // operations were lost. In particular, a successful ConfigSaved
            // completion queued immediately before channel closure is proof
            // of persistence and must not be demoted to an uncertain save.
            self.runtime_unavailable = true;
            self.runtime_receiver = None;
            self.runtime_sender = None;
            self.diagnostics_sender = None;
            self.diagnostics_running = false;
            self.pending_control = 0;
            // A pause lost with the worker is no longer pending: without
            // this, every later status sample would count as stale and the
            // shown pause would never update again.
            self.pause_pending = false;
            self.pause_changed_at = Some(Instant::now());
            self.pending_reload_revision = None;
            self.reload_again = false;
            // A dead GUI worker cannot establish whether the separate daemon
            // is reachable. Keep that state unknown instead of reporting it
            // as stopped.
            self.daemon_reachable = None;
            self.route_state = None;
            self.retain_unsaved_after_runtime_disconnect();
            self.status = Status::error(self.strings.background_runtime_stopped());
        }
        let now = Instant::now();
        self.retry_busy_save(now);
        if now >= self.next_status_poll {
            self.next_status_poll = now + Duration::from_secs(2);
            (self.ibus_active, self.ibus_instance) = runtime::ibus_engine_state();
            if self.pending_control == 0 {
                if let Some(sender) = self.runtime_sender.as_ref() {
                    if sender
                        .try_send(runtime::Request::Control {
                            daemon_operation: wayexpand_core::DaemonOperation::Status,
                            operation: runtime::Operation::Status,
                        })
                        .is_ok()
                    {
                        self.pending_control += 1;
                    }
                }
            }
        }
        if self.diagnostics_running || self.pending_control > 0 {
            ctx.request_repaint_after(Duration::from_millis(50));
        } else if let Some(due) = self.save_retry_at {
            ctx.request_repaint_after(due.saturating_duration_since(now));
        } else if self.runtime_receiver.is_some() {
            ctx.request_repaint_after(self.next_status_poll.saturating_duration_since(now));
        }
    }
}
