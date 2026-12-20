//! One reactor turn of input for each capture source. Each step either
//! asks for the next turn or stops the daemon; shared maintenance, status,
//! and output recovery run before it in `main`.

use crate::input_loop::{
    attach_key_pass_through, check_input_method_policy, connect_virtual_keyboard_input_method,
    key_pass_through_failure, uses_virtual_keyboard_pass_through,
};
use crate::output_connect::{BackgroundConnect, ConnectRequest};
use crate::status_publisher::set_daemon_status_with_config_state;
use crate::*;

/// What the reactor loop does after an input step.
pub(crate) enum Step {
    /// Start the next turn.
    Next,
    /// Leave the loop and shut down.
    Stop,
}

impl Daemon {
    const EVDEV_POST_OUTPUT_QUIET: Duration = Duration::from_millis(40);

    /// Stop after the first output checkpoint observes a newer stdin line.
    /// The current replacement may already be partial, so invalidate matcher
    /// state and quarantine every generation the reader has observed.
    fn quarantine_interrupted_stdin(
        &mut self,
        error: Option<&EventError>,
        output_attempted: bool,
    ) -> bool {
        if !self.stdin_input_monitor.interrupted() {
            return false;
        }
        let observed = self.stdin_input_monitor.observed_generation();
        if error.is_none() && !output_attempted {
            // A later line arrived, but no output ran while it did, so
            // nothing was interleaved. Keep processing; later output in this
            // line is checked against the new epoch.
            self.stdin_input_monitor.begin_line(observed);
            return false;
        }
        if let Some(error) = error {
            warn!(
                outcome = error.diagnostic_category(),
                trigger_chars = error.result.trigger.chars().count(),
                insert_bytes = error.result.insert.len(),
                "new stdin input interrupted non-atomic output; quarantining buffered input"
            );
        } else {
            warn!("new stdin input arrived during output; quarantining buffered input");
        }
        self.retire_output_injector();
        self.config.engine.reset_with_unknown_preceding_text();
        self.stdin_quarantine_through = observed;
        self.stdin_input_monitor.begin_line(observed);
        true
    }

    /// Start a quiet window after serialized output. Any evdev events already
    /// queued by typing during the injection are discarded, and matching
    /// resumes only after a short interval with no captured input.
    pub(crate) fn quarantine_evdev_input(&mut self) {
        if !self.evdev_mode {
            return;
        }
        self.config.engine.reset_with_unknown_preceding_text();
        self.evdev_quiet_since = Some(Instant::now());
    }

    pub(crate) fn discard_quarantined_evdev_input(&mut self) -> bool {
        if self.evdev_quiet_since.is_none() {
            return false;
        }
        crate::counters::note_evdev_quarantined_event();
        self.config.engine.reset_with_unknown_preceding_text();
        self.evdev_quiet_since = Some(Instant::now());
        true
    }

    /// Wait out a scheduled input reconnect on the waker rather than in a
    /// sleep, so stop, reload, and control requests keep their turns.
    /// Returns whether the retry is still pending.
    fn waiting_for_input_retry(&mut self, poll_interval: Duration) -> bool {
        let Some(deadline) = self.input_retry_at else {
            return false;
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            self.input_retry_at = None;
            return false;
        }
        self.waker.wait(remaining.min(poll_interval));
        true
    }

    /// Schedule the next input reconnect with exponential backoff.
    pub(crate) fn schedule_input_retry(&mut self) {
        crate::counters::note_input_backoff(self.reconnect_delay);
        self.input_retry_at = Some(Instant::now() + self.reconnect_delay);
        self.reconnect_delay = next_retry_delay(self.reconnect_delay);
    }

    /// Install a freshly connected input-method source, or schedule the
    /// next attempt. A permanent failure stops the daemon.
    fn connect_input_method_result(
        &mut self,
        connected: Result<
            wayexpand_backend_input_method::InputMethodSource,
            wayexpand_backend_input_method::InputMethodError,
        >,
    ) -> Result<()> {
        match connected {
            Ok(source) => {
                let mut source = source;
                source.set_wake_fd(Some(self.waker.fd()));
                self.input_method = Some(source);
                self.reconnect_delay = Duration::from_millis(250);
                self.connection_state = "connected";
                set_daemon_status_with_config_state(
                    &mut self.status_publisher,
                    &self.control,
                    self.active_source,
                    self.active_backend,
                    self.connection_state,
                    self.config.path(),
                    self.config.status_state(),
                );
                crate::counters::note_input_reconnect();
                info!("input-method source reconnected");
            }
            Err(error) if error.is_retryable() => {
                crate::counters::note_input_connection_failure();
                warn!(%error, "input-method unavailable; retrying");
                self.schedule_input_retry();
            }
            Err(error) => {
                return Err(anyhow::anyhow!(
                    "input-method reconnect failed permanently: {error}"
                ));
            }
        }
        Ok(())
    }

    /// Reconnect the input-method source if needed, then wait for and process one event.
    pub(crate) fn input_method_step(&mut self, poll_interval: Duration) -> Result<Step> {
        if self.input_method.is_none() {
            // The libei key pass-through goes through the portal, which can
            // take up to 30 seconds, so it connects on a worker and this step
            // only starts the attempt or collects its result.
            let connected = if let Some(connect) = &self.input_connect {
                let Some(result) = connect.poll() else {
                    self.waker.wait(poll_interval);
                    return Ok(Step::Next);
                };
                self.input_connect = None;
                let healthy = self.config.healthy();
                result
                    .map_err(|error| {
                        key_pass_through_failure(&self.control, &self.path, healthy, error)
                    })
                    .and_then(|key_injector| {
                        attach_key_pass_through(&self.control, &self.path, healthy, key_injector)
                    })
            } else {
                if self.waiting_for_input_retry(poll_interval) {
                    return Ok(Step::Next);
                }
                if let Err(error) = check_input_method_policy(&self.policy) {
                    return Err(anyhow::anyhow!(
                        "input-method reconnect failed permanently: {error}"
                    ));
                }
                crate::counters::note_input_reconnecting();
                if uses_virtual_keyboard_pass_through() {
                    // Wayland-only and bounded; no portal to wait for.
                    let healthy = self.config.healthy();
                    self.connect_input_method_result(connect_virtual_keyboard_input_method(
                        &self.control,
                        &self.path,
                        healthy,
                    ))?;
                    return Ok(Step::Next);
                }
                self.input_connect = Some(BackgroundConnect::start(
                    ConnectRequest {
                        backend: "libei",
                        persist_portal_token: self.config.engine.libei_token_persistence(),
                        fcitx5_direct_commit: false,
                        portal_token_path: self.portal_token_path.clone(),
                    },
                    self.waker.clone(),
                ));
                return Ok(Step::Next);
            };
            self.connect_input_method_result(connected)?;
            return Ok(Step::Next);
        }
        let Some(source) = self.input_method.as_mut() else {
            return Err(anyhow::anyhow!("input-method mode lost its input source"));
        };
        let event_result = source.next_event_timeout(poll_interval);
        match event_result {
            Ok(Some(event)) => {
                drain_pending_window_events(
                    &self.window_tracker,
                    &mut self.config.engine,
                    &self.policy,
                    self.active_backend,
                    &self.control,
                    &mut self.focus_state,
                )?;
                self.update_profile_for_focus()?;
                let result = match self.input_method.as_mut() {
                    Some(source) => process_event_with_pending_buffer(
                        &mut self.config.engine,
                        event,
                        Some(source),
                        &self.policy,
                        self.active_backend,
                        &mut self.pending_results,
                        &mut self.ready_results,
                    ),
                    None => {
                        return Err(anyhow::anyhow!(
                            "input-method source disappeared while processing an event"
                        ));
                    }
                };
                match result {
                    Ok(()) => self.reconnect_delay = Duration::from_millis(250),
                    Err(error)
                        if error.applied_with_cursor_position_failure() && !error.retryable() =>
                    {
                        // The replacement is already applied and finish_expansion
                        // invalidated the matcher context. A non-retryable cursor
                        // placement failure must not terminate the input service.
                        warn!(
                            outcome = error.diagnostic_category(),
                            trigger_chars = error.result.trigger.chars().count(),
                            insert_bytes = error.result.insert.len(),
                            "input-method replacement applied but cursor placement failed; continuing"
                        );
                        self.reconnect_delay = Duration::from_millis(250);
                    }
                    Err(error) if error.expansion_rejected() => {
                        self.note_unsupported_output(&error);
                        warn!(
                            outcome = error.diagnostic_category(),
                            trigger_chars = error.result.trigger.chars().count(),
                            insert_bytes = error.result.insert.len(),
                            "input-method rejected expansion; continuing"
                        );
                        self.reconnect_delay = Duration::from_millis(250);
                    }
                    Err(error) if error.retryable() => {
                        // Input-method injector messages are protocol
                        // states, never snippet or field text.
                        warn!(
                            outcome = error.diagnostic_category(),
                            detail = %error.source,
                            trigger_chars = error.result.trigger.chars().count(),
                            insert_bytes = error.result.insert.len(),
                            "input-method output failed; current expansion is not replayed"
                        );
                        self.input_method = None;
                        crate::counters::note_input_disconnected("transport_lost");
                        self.connection_state = "reconnecting";
                        self.schedule_input_retry();
                        process_event_with_pending_buffer(
                            &mut self.config.engine,
                            InputEvent::FocusChanged { sensitive: true },
                            None,
                            &self.policy,
                            self.active_backend,
                            &mut self.pending_results,
                            &mut self.ready_results,
                        )?;
                        set_daemon_status_with_config_state(
                            &mut self.status_publisher,
                            &self.control,
                            self.active_source,
                            self.active_backend,
                            self.connection_state,
                            self.config.path(),
                            self.config.status_state(),
                        );
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Ok(None) => {}
            Err(error) if error.retryable => {
                let unavailable = wayexpand_backend_input_method::is_unavailable_error(&error);
                if unavailable {
                    warn!("the compositor withdrew the input method, usually because another input method (such as Fcitx5) holds it; retrying");
                } else {
                    warn!(%error, "input-method connection lost; reconnecting");
                }
                self.input_method = None;
                crate::counters::note_input_disconnected(if unavailable {
                    "input_method_unavailable"
                } else {
                    "transport_lost"
                });
                self.connection_state = "reconnecting";
                self.schedule_input_retry();
                process_event_with_pending_buffer(
                    &mut self.config.engine,
                    InputEvent::FocusChanged { sensitive: true },
                    None,
                    &self.policy,
                    self.active_backend,
                    &mut self.pending_results,
                    &mut self.ready_results,
                )?;
                set_daemon_status_with_config_state(
                    &mut self.status_publisher,
                    &self.control,
                    self.active_source,
                    self.active_backend,
                    self.connection_state,
                    self.config.path(),
                    self.config.status_state(),
                );
            }
            Err(error) => {
                return Err(anyhow::anyhow!("input source failed: {error}"));
            }
        }
        Ok(Step::Next)
    }

    /// Reconnect the evdev source if needed, then wait for and process one event.
    pub(crate) fn evdev_step(&mut self, poll_interval: Duration) -> Result<Step> {
        if self.evdev.is_none() {
            if self.waiting_for_input_retry(poll_interval) {
                return Ok(Step::Next);
            }
            crate::counters::note_input_reconnecting();
            match EvdevSource::connect_with_layout_provider(crate::evdev_layout::provider()) {
                Ok(source) => {
                    let mut source = source;
                    source.set_wake_fd(Some(self.waker.fd()));
                    status::set_evdev_input_diagnostics(
                        wayexpand_backend_evdev::EvdevInputDiagnostics::default(),
                    );
                    self.evdev = Some(source);
                    self.reconnect_delay = Duration::from_millis(250);
                    self.connection_state = "connected";
                    set_daemon_status_with_config_state(
                        &mut self.status_publisher,
                        &self.control,
                        self.active_source,
                        self.active_backend,
                        self.connection_state,
                        self.config.path(),
                        self.config.status_state(),
                    );
                    crate::counters::note_input_reconnect();
                    info!("evdev source reconnected");
                }
                Err(error) if error.is_retryable() => {
                    crate::counters::note_input_connection_failure();
                    warn!(%error, "evdev source unavailable; retrying");
                    self.schedule_input_retry();
                }
                Err(error) => {
                    return Err(anyhow::anyhow!(
                        "evdev reconnect failed permanently: {error}"
                    ));
                }
            }
            return Ok(Step::Next);
        }
        let Some(source) = self.evdev.as_mut() else {
            return Err(anyhow::anyhow!("evdev mode lost its input source"));
        };
        let timeout = self
            .evdev_quiet_since
            .map(|since| {
                Self::EVDEV_POST_OUTPUT_QUIET
                    .saturating_sub(since.elapsed())
                    .min(poll_interval)
            })
            .unwrap_or(poll_interval);
        let event_result = source.next_event_timeout(timeout);
        status::set_evdev_input_diagnostics(source.input_diagnostics());
        match event_result {
            Ok(Some(event)) => {
                drain_pending_window_events(
                    &self.window_tracker,
                    &mut self.config.engine,
                    &self.policy,
                    self.active_backend,
                    &self.control,
                    &mut self.focus_state,
                )?;
                self.update_profile_for_focus()?;
                if self.discard_quarantined_evdev_input() {
                    // The event may have been physically typed while a slow
                    // keysym fallback was still writing. Replaying it now can
                    // trigger a second replacement against stale text.
                    return Ok(Step::Next);
                }
                if self.serialized_output() {
                    self.start_evdev_output(event)?;
                    return Ok(Step::Next);
                }
                let result = if let Some(mut backend) = self.injector.take() {
                    // Match immediately. The release/quiet gates are only
                    // needed if the matcher actually produced text that
                    // will modify the focused application.
                    let result = if matches!(event, InputEvent::Key(_)) {
                        process_event_with_pending_buffer(
                            &mut self.config.engine,
                            event,
                            Some(backend.as_mut()),
                            &self.policy,
                            self.active_backend,
                            &mut self.pending_results,
                            &mut self.ready_results,
                        )
                    } else {
                        // The outcome is a value: the injector is restored
                        // below and failures reach the recovery match, never
                        // an early return out of the event loop.
                        apply_deferred_evdev_event_with_pending_buffer(
                            &mut self.config.engine,
                            event,
                            backend.as_mut(),
                            &mut self.evdev,
                            &self.policy,
                            self.active_backend,
                            &mut self.pending_results,
                            &mut self.ready_results,
                        )
                    };
                    self.injector = Some(backend);
                    result
                } else {
                    process_event_with_pending_buffer(
                        &mut self.config.engine,
                        event,
                        None,
                        &self.policy,
                        self.active_backend,
                        &mut self.pending_results,
                        &mut self.ready_results,
                    )
                };
                match result {
                    Ok(()) => self.reconnect_delay = Duration::from_millis(250),
                    Err(error) => {
                        if error.expansion_rejected() {
                            self.reconnect_delay = Duration::from_millis(250);
                        }
                        self.recover_from_output_error(*error)?;
                    }
                }
            }
            Ok(None) => {
                if self
                    .evdev_quiet_since
                    .is_some_and(|since| since.elapsed() >= Self::EVDEV_POST_OUTPUT_QUIET)
                {
                    self.evdev_quiet_since = None;
                }
            }
            Err(error) if error.retryable => {
                warn!(%error, "evdev connection lost; reconnecting");
                self.evdev = None;
                crate::counters::note_input_disconnected("transport_lost");
                self.connection_state = "reconnecting";
                self.schedule_input_retry();
                let _ = process_event_with_pending_buffer(
                    &mut self.config.engine,
                    InputEvent::EndOfInput,
                    None,
                    &self.policy,
                    self.active_backend,
                    &mut self.pending_results,
                    &mut self.ready_results,
                );
                set_daemon_status_with_config_state(
                    &mut self.status_publisher,
                    &self.control,
                    self.active_source,
                    self.active_backend,
                    self.connection_state,
                    self.config.path(),
                    self.config.status_state(),
                );
            }
            Err(error) => {
                return Err(anyhow::anyhow!("input source failed: {error}"));
            }
        }
        Ok(Step::Next)
    }

    /// Wait for and process one line from the stdin input stream.
    pub(crate) fn stdin_step(&mut self, poll_interval: Duration) -> Result<Step> {
        if self.stdin_closed {
            thread::sleep(poll_interval);
            return Ok(Step::Next);
        }
        let Some(lines) = self.receiver.as_ref() else {
            return Ok(Step::Stop);
        };
        match lines.recv_timeout(poll_interval) {
            Ok(line) => {
                if line.generation <= self.stdin_quarantine_through {
                    warn!("stdin input line quarantined after interrupted output");
                    self.config.engine.reset_with_unknown_preceding_text();
                    return Ok(Step::Next);
                }
                // The reader thread reads ahead, so lines already queued when
                // this one starts were not typed during its output. Only lines
                // read after this point count as concurrent input.
                self.stdin_input_monitor.begin_line(
                    line.generation
                        .max(self.stdin_input_monitor.observed_generation()),
                );
                drain_pending_window_events(
                    &self.window_tracker,
                    &mut self.config.engine,
                    &self.policy,
                    self.active_backend,
                    &self.control,
                    &mut self.focus_state,
                )?;
                self.update_profile_for_focus()?;
                let mut stdin_interrupted = false;
                if self.injector.is_some() {
                    for character in line.text.chars() {
                        let event = InputEvent::TextChar(character);
                        let attempts_before = crate::failure_trace::expansion_attempts();
                        let (result, backend) = if let Some(mut backend) = self.injector.take() {
                            let result = process_event_with_pending_buffer(
                                &mut self.config.engine,
                                event,
                                Some(backend.as_mut()),
                                &self.policy,
                                self.active_backend,
                                &mut self.pending_results,
                                &mut self.ready_results,
                            );
                            (result, Some(backend))
                        } else {
                            (
                                process_event_with_pending_buffer(
                                    &mut self.config.engine,
                                    event,
                                    None,
                                    &self.policy,
                                    self.active_backend,
                                    &mut self.pending_results,
                                    &mut self.ready_results,
                                ),
                                None,
                            )
                        };
                        self.injector = backend;
                        let output_attempted =
                            crate::failure_trace::expansion_attempts() != attempts_before;
                        if self.quarantine_interrupted_stdin(
                            result.as_ref().err().map(Box::as_ref),
                            output_attempted,
                        ) {
                            stdin_interrupted = true;
                            break;
                        }
                        if let Err(error) = result {
                            if error.expansion_rejected() {
                                self.note_unsupported_output(&error);
                                warn!(
                                    outcome = error.diagnostic_category(),
                                    trigger_chars = error.result.trigger.chars().count(),
                                    insert_bytes = error.result.insert.len(),
                                    "output backend rejected expansion; continuing"
                                );
                                continue;
                            }
                            if !error.retryable() {
                                return Err(error.into());
                            }
                            warn!(
                                outcome = error.diagnostic_category(),
                                trigger_chars = error.result.trigger.chars().count(),
                                insert_bytes = error.result.insert.len(),
                                "output session failed; current expansion is not replayed"
                            );
                            self.retire_output_injector();
                            let _ = process_event_with_pending_buffer(
                                &mut self.config.engine,
                                InputEvent::EndOfInput,
                                None,
                                &self.policy,
                                self.active_backend,
                                &mut self.pending_results,
                                &mut self.ready_results,
                            );
                            self.connection_state = "reconnecting";
                            set_daemon_status_with_config_state(
                                &mut self.status_publisher,
                                &self.control,
                                self.active_source,
                                wayexpand_backend_selection::injection_status_label(
                                    self.backend_name,
                                ),
                                self.connection_state,
                                self.config.path(),
                                self.config.status_state(),
                            );
                            self.output_retry_at = Some(Instant::now());
                            self.output_retry_delay = Duration::from_millis(250);
                        }
                    }
                    // The line break is the harness's, not typed text. While a
                    // command from this line runs, ending the input would
                    // discard it, so its flush waits for the next line.
                    if !stdin_interrupted {
                        if let Some(backend) = self.injector.as_deref_mut() {
                            if !self.config.engine.has_deferred_reservations() {
                                // The flush can apply an expansion too; a refused
                                // one typed nothing and must not stop the daemon.
                                let attempts_before = crate::failure_trace::expansion_attempts();
                                let result = process_event_with_pending_buffer(
                                    &mut self.config.engine,
                                    InputEvent::EndOfInput,
                                    Some(backend),
                                    &self.policy,
                                    self.active_backend,
                                    &mut self.pending_results,
                                    &mut self.ready_results,
                                );
                                let output_attempted =
                                    crate::failure_trace::expansion_attempts() != attempts_before;
                                let interrupted = self.quarantine_interrupted_stdin(
                                    result.as_ref().err().map(Box::as_ref),
                                    output_attempted,
                                );
                                if !interrupted {
                                    if let Err(error) = result {
                                        if error.expansion_rejected() {
                                            self.note_unsupported_output(&error);
                                        } else {
                                            return Err(error.into());
                                        }
                                        warn!(
                                            outcome = error.diagnostic_category(),
                                            trigger_chars = error.result.trigger.chars().count(),
                                            insert_bytes = error.result.insert.len(),
                                            "output backend rejected expansion; continuing"
                                        );
                                    }
                                }
                            }
                        }
                    }
                } else {
                    process_event_with_pending_buffer(
                        &mut self.config.engine,
                        InputEvent::Text(line.text),
                        None,
                        &self.policy,
                        self.active_backend,
                        &mut self.pending_results,
                        &mut self.ready_results,
                    )?;
                    process_event_with_pending_buffer(
                        &mut self.config.engine,
                        InputEvent::EndOfInput,
                        None,
                        &self.policy,
                        self.active_backend,
                        &mut self.pending_results,
                        &mut self.ready_results,
                    )?;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => return Ok(Step::Next),
            Err(mpsc::RecvTimeoutError::Disconnected) if self.managed => {
                warn!("stdin input source ended; daemon remains idle under control socket");
                self.stdin_closed = true;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(Step::Stop),
        }
        Ok(Step::Next)
    }
}
