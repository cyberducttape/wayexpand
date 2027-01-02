//! Expansion event processing: policy-checked dispatch, evdev key-release gating, and applying results through the injector.

use crate::*;
use wayexpand_core::InputSourceError;

pub(crate) fn evdev_release_is_safe<E: std::fmt::Display>(release: Result<(), E>) -> bool {
    match release {
        Ok(()) => true,
        Err(error) => {
            warn!(
                %error,
                "waiting for key release failed; dropping expansion because safe injection cannot be verified"
            );
            false
        }
    }
}

pub(crate) fn process_event(
    engine: &mut ExpansionEngine,
    event: InputEvent,
    injector: Option<&mut dyn TextInjector>,
    policy: &wayexpand_core::OrganizationPolicy,
    active_backend: &str,
) -> std::result::Result<(), Box<EventError>> {
    let mut pending_results = Vec::new();
    let mut ready_results = Vec::new();
    process_event_with_pending_buffer(
        engine,
        event,
        injector,
        policy,
        active_backend,
        &mut pending_results,
        &mut ready_results,
    )
}

/// Process an event while reusing caller-owned storage for deferred match
/// results. The vector is drained before dispatch returns, retaining its
/// capacity without allowing jobs to borrow from it.
pub(crate) fn process_event_with_pending_buffer(
    engine: &mut ExpansionEngine,
    event: InputEvent,
    mut injector: Option<&mut dyn TextInjector>,
    policy: &wayexpand_core::OrganizationPolicy,
    active_backend: &str,
    pending_results: &mut Vec<wayexpand_core::PendingExpansionResult>,
    ready_results: &mut Vec<ExpansionResult>,
) -> std::result::Result<(), Box<EventError>> {
    if matches!(
        &event,
        InputEvent::TextChar(_)
            | InputEvent::Text(_)
            | InputEvent::Key(_)
            | InputEvent::Backspace
            | InputEvent::Delimiter(_)
    ) {
        crate::status::record_input_event();
    }
    if let InputEvent::Key(chord) = event {
        pending_results.clear();
        ready_results.clear();
        // Undo is a transaction too: do not consume the undo record until
        // there is an injector and the replacement has been applied. This
        // preserves retryability across backend reconnects and failures.
        if let Some(result) = process_key_event(engine, chord, injector.is_some(), policy) {
            if let Some(backend) = injector.as_deref_mut() {
                let outcome = latency::apply(backend, &result);
                return finish_undo(engine, result, outcome);
            }
        }
        return Ok(());
    }
    // Check policy before executing deferred commands.
    failure_trace::note_matcher_evaluation();
    latency::measure_matcher(|| engine.process_deferred_into(event, pending_results));
    failure_trace::note_matches(pending_results.len());
    apply_pending_results_with_pending_buffer(
        engine,
        pending_results,
        injector,
        policy,
        active_backend,
        ready_results,
    )
}

/// Match a key event and queue its hotkey actions. Returns the undo
/// transaction to apply, prepared only when an injector is available.
pub(crate) fn process_key_event(
    engine: &mut ExpansionEngine,
    chord: wayexpand_core::KeyChord,
    injector_available: bool,
    policy: &wayexpand_core::OrganizationPolicy,
) -> Option<ExpansionResult> {
    {
        // Invalidate any pending asynchronous expansions before processing
        // the hotkey. This also updates undo validity: undo is only preserved
        // for the undo chord itself; all other keys invalidate it.
        latency::measure_matcher(|| engine.process_key_state(&chord));
        if let Some((ran, shadowed)) = engine.take_new_key_ambiguity(&chord) {
            // Chords are configuration, not snippet content.
            warn!(
                "{shadowed} is shadowed by {ran}: both name the key just pressed on the active \
                 keyboard layout, and the one naming the typed symbol runs; change one of them"
            );
        }

        for action in engine.process_key(&chord) {
            // Apply the organization policy only to configured hotkey
            // actions. Ordinary evdev key events must not be treated as
            // hotkey violations, and undo is handled independently below.
            if let Err(violation) = policy::check_hotkey_allowed(policy) {
                policy::log_violation(policy, &violation);
                if policy.safe_mode {
                    continue;
                }
            }
            if action.command.action.is_none() {
                if let Some(violation) = policy.command_path_violation(&action.command.program) {
                    policy::log_violation(policy, &violation);
                    if policy.command_path_is_blocked(&action.command.program) {
                        continue;
                    }
                }
            }
            if engine.queue_hotkey(&action).is_err() {
                warn!("hotkey action was not queued");
            }
        }
    }
    injector_available
        .then(|| engine.prepare_undo(&chord))
        .flatten()
}

/// Record the outcome of an undo transaction in the engine.
pub(crate) fn finish_undo(
    engine: &mut ExpansionEngine,
    result: ExpansionResult,
    outcome: wayexpand_core::TransactionOutcome,
) -> std::result::Result<(), Box<EventError>> {
    finish_undo_with_retry_allowed(engine, result, outcome, true)
}

pub(crate) fn finish_undo_with_retry_allowed(
    engine: &mut ExpansionEngine,
    result: ExpansionResult,
    outcome: wayexpand_core::TransactionOutcome,
    retry_allowed: bool,
) -> std::result::Result<(), Box<EventError>> {
    if !outcome.is_output_acknowledged() {
        // Only a transaction known not to have started may retain the undo
        // record for a retry. After a possibly partial one, replaying the
        // undo would erase text the user never typed, so drop it.
        if !retry_allowed || !outcome.is_safe_to_retry() {
            engine.discard_undo();
        }
        return Err(Box::new(EventError {
            result,
            source: outcome,
        }));
    }
    let cursor_failure = match &outcome {
        wayexpand_core::TransactionOutcome::AppliedWithCursorPositionFailure { source } => {
            warn!(%source, "undo applied but cursor repositioning failed");
            Some(outcome.clone())
        }
        _ => None,
    };
    failure_trace::note_output_acknowledged();
    engine.commit_undo(&result);
    if let Some(cursor_failure) = cursor_failure {
        // Undo text is already applied, so consume its record, invalidate the
        // cursor-dependent matcher context, and stop the current event batch.
        engine.reset_with_unknown_preceding_text();
        return Err(Box::new(EventError {
            result,
            source: cursor_failure,
        }));
    }
    info!("expansion undone");
    Ok(())
}

pub(crate) fn apply_pending_results_with_pending_buffer(
    engine: &mut ExpansionEngine,
    pending: &mut Vec<wayexpand_core::PendingExpansionResult>,
    injector: Option<&mut dyn TextInjector>,
    policy: &wayexpand_core::OrganizationPolicy,
    active_backend: &str,
    ready_results: &mut Vec<ExpansionResult>,
) -> std::result::Result<(), Box<EventError>> {
    dispatch_pending_results_with_pending_buffer(
        engine,
        pending,
        ready_results,
        policy,
        active_backend,
    );
    apply_results_from_buffer(engine, ready_results, injector, policy, active_backend)
}

/// Apply policy and dispatch deferred expansions without injecting ready results.
///
/// Keeping this stage separate lets evdev perform its physical key-release and
/// input-quiet checks before injection, while still guaranteeing that command
/// expansions are dispatched through the bounded asynchronous worker.
#[cfg(test)]
pub(crate) fn dispatch_pending_results(
    engine: &mut ExpansionEngine,
    pending: Vec<wayexpand_core::PendingExpansionResult>,
    policy: &wayexpand_core::OrganizationPolicy,
    active_backend: &str,
) -> Vec<ExpansionResult> {
    let mut pending = pending;
    let mut results = Vec::new();
    dispatch_pending_results_with_pending_buffer(
        engine,
        &mut pending,
        &mut results,
        policy,
        active_backend,
    );
    results
}

pub(crate) fn dispatch_pending_results_with_pending_buffer(
    engine: &mut ExpansionEngine,
    pending: &mut Vec<wayexpand_core::PendingExpansionResult>,
    results: &mut Vec<ExpansionResult>,
    policy: &wayexpand_core::OrganizationPolicy,
    active_backend: &str,
) {
    results.clear();
    for pending_result in pending.drain(..) {
        if pending_result.is_superseded() {
            // One key can type several characters (a Compose sequence), and
            // the application has them all: erasing a match in the middle
            // would take what follows it.
            engine.restore_superseded_match(pending_result.reservation());
            continue;
        }
        let has_command = pending_result.command.is_some();

        if let Some(command) = &pending_result.command {
            if command.action.is_none() {
                if let Some(violation) = policy.command_path_violation(&command.program) {
                    policy::log_violation(policy, &violation);
                    if policy.command_path_is_blocked(&command.program) {
                        failure_trace::record_blocked_expansion(
                            active_backend,
                            "blocked by command policy",
                        );
                        engine.restore_deferred_match(pending_result.reservation());
                        continue;
                    }
                }
            }
        }

        // Check policy BEFORE executing commands
        if policy::check_and_log_expansion_violations(
            policy,
            pending_result.template_text.len(),
            has_command,
            active_backend,
        ) {
            // In safe_mode, block the expansion
            failure_trace::record_blocked_expansion(
                active_backend,
                "blocked by organization policy",
            );
            engine.restore_deferred_match(pending_result.reservation());
            continue;
        }

        // Policy approved: command-backed expansions go to the bounded worker;
        // static replacements and cache hits are ready immediately.
        let enforcement_policy = policy.effective_enforcement_policy();
        let result = match engine
            .dispatch_pending_with_policy(pending_result, enforcement_policy.max_replacement_size)
        {
            Ok(wayexpand_core::PendingExpansionDispatch::Ready(result)) => result,
            Ok(wayexpand_core::PendingExpansionDispatch::Queued) => continue,
            Err(error) => {
                if has_command {
                    failure_trace::record_command_failure(active_backend, error.kind());
                } else {
                    failure_trace::record_preparation_failure(active_backend, &error);
                }
                warn!(error_kind = ?error.kind(), "expansion could not be queued or completed");
                continue;
            }
        };
        results.push(result);
    }
}

/// The physical-input checks the output gate makes on its capture source.
/// Production uses [`EvdevSource`]; tests script the key order.
pub(crate) trait PhysicalInput {
    fn wait_for_key_release(
        &mut self,
        timeout: Duration,
    ) -> std::result::Result<(), InputSourceError>;
    fn wait_for_input_quiet(
        &mut self,
        timeout: Duration,
    ) -> std::result::Result<bool, InputSourceError>;
    fn keys_held(&self) -> bool;
    fn take_pending_events(&mut self) -> Vec<InputEvent>;
}

impl PhysicalInput for EvdevSource {
    fn wait_for_key_release(
        &mut self,
        timeout: Duration,
    ) -> std::result::Result<(), InputSourceError> {
        EvdevSource::wait_for_key_release(self, timeout)
    }

    fn wait_for_input_quiet(
        &mut self,
        timeout: Duration,
    ) -> std::result::Result<bool, InputSourceError> {
        EvdevSource::wait_for_input_quiet(self, timeout)
    }

    fn keys_held(&self) -> bool {
        EvdevSource::keys_held(self)
    }

    fn take_pending_events(&mut self) -> Vec<InputEvent> {
        EvdevSource::take_pending_events(self)
    }
}

/// Apply evdev safety gating to expansion results before injection.
/// Ensures physical key-up event is processed and no competing input arrived.
/// Only applies when evdev source is available and in use.
pub(crate) struct EvdevGatingOutcome {
    pub(crate) results: Vec<ExpansionResult>,
    pub(crate) follow_up: Vec<InputEvent>,
    pub(crate) abandoned: Vec<ExpansionResult>,
}

pub(crate) fn apply_evdev_gating<S: PhysicalInput>(
    mut results: Vec<ExpansionResult>,
    evdev: &mut Option<S>,
    active_backend: &str,
) -> EvdevGatingOutcome {
    let mut follow_up = Vec::new();
    if let Some(source) = evdev.as_mut() {
        let input_quiet = match wait_until_safe_to_output(source) {
            Ok(quiet) => quiet,
            Err(reason) => {
                record_abandoned_expansions(active_backend, results.len(), reason);
                // Keep what was captured, so the matcher sees the same stream
                // as the focused application.
                follow_up = source.take_pending_events();
                return EvdevGatingOutcome {
                    results: Vec::new(),
                    follow_up,
                    abandoned: results,
                };
            }
        };

        // If other input arrived, fold plain typing into the transaction or
        // drop the expansion.
        if !input_quiet {
            follow_up = source.take_pending_events();
            if !fold_evdev_follow_up_text(&mut results, &mut follow_up) {
                // Navigation, editing keys, or too much text: the cursor may
                // no longer sit after the trigger, so don't inject.
                warn!(
                    events = follow_up.len(),
                    "input arrived while waiting for key release; dropping expansion to avoid cursor misplacement"
                );
                record_abandoned_expansions(
                    active_backend,
                    results.len(),
                    "input arrived before output",
                );
                let abandoned = results.clone();
                results.clear();
                return EvdevGatingOutcome {
                    results,
                    follow_up,
                    abandoned,
                };
            }
        }
    }
    EvdevGatingOutcome {
        results,
        follow_up,
        abandoned: Vec::new(),
    }
}

/// Wait until no physical key is down and input has settled. Output sent
/// while a key is held can look like its auto-repeat or cancel its release,
/// and Shift or Ctrl would change what the output means.
///
/// Returns whether no input arrived at all, or why output is not safe. The
/// quiet check can itself see a new press, so the keys are checked again
/// after it, within one time limit for the whole wait. Capture is not
/// exclusive: a key pressed after the last check still reaches the
/// application, and is handled as an interruption of the output.
fn wait_until_safe_to_output(
    source: &mut impl PhysicalInput,
) -> std::result::Result<bool, &'static str> {
    let deadline = Instant::now() + KEY_RELEASE_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if !evdev_release_is_safe(source.wait_for_key_release(remaining)) {
            return Err("key release was not confirmed before output");
        }
        let quiet = source
            .wait_for_input_quiet(EVDEV_QUIET_TIMEOUT)
            .map_err(|error| {
                warn!(%error, "evdev quiet-period check failed; abandoning expansion");
                "input quiet check failed"
            })?;
        if !source.keys_held() {
            return Ok(quiet);
        }
    }
}

fn record_abandoned_expansions(backend: &str, count: usize, reason: &'static str) {
    for _ in 0..count {
        failure_trace::record_blocked_expansion(backend, reason);
    }
}

/// Most characters typed during the post-trigger wait that are folded into
/// the replacement. They are erased with the trigger and typed again after
/// it; more than this suggests the user moved on, so the expansion is dropped.
pub(crate) const MAX_FOLDED_FOLLOW_UP_CHARS: usize = 8;

/// Fold characters the user kept typing while evdev waited for the trigger
/// key's release. Non-exclusive capture already delivered them to the
/// application right after the trigger, so the cursor is still after them:
/// the transaction erases trigger plus characters and types replacement plus
/// characters. Returns false, changing nothing, when any event is not plain
/// text (navigation, Backspace, shortcuts, focus) or there are too many.
/// Enter and Tab are not plain text either: the application has acted on
/// them, so the trigger may be gone from before the cursor.
pub(crate) fn fold_evdev_follow_up_text(
    results: &mut [ExpansionResult],
    follow_up: &mut Vec<InputEvent>,
) -> bool {
    // Evdev reports every key press as a chord followed by the text it
    // typed. Chords without Ctrl, Alt or Super only accompany that text (or
    // a key whose effect arrives as its own Backspace or Reset event, which
    // still refuses the fold), so they carry nothing to replay.
    let plain_chord = |event: &InputEvent| {
        matches!(event, InputEvent::Key(chord)
            if !chord.modifiers.ctrl && !chord.modifiers.alt && !chord.modifiers.super_key)
    };
    let typed_text = |event: &InputEvent| {
        matches!(event, InputEvent::TextChar(character) | InputEvent::Delimiter(character)
            if !wayexpand_core::acts_when_delivered(*character))
    };
    let typed = follow_up.iter().filter(|event| typed_text(event)).count();
    if results.is_empty()
        || typed > MAX_FOLDED_FOLLOW_UP_CHARS
        || !follow_up
            .iter()
            .all(|event| typed_text(event) || plain_chord(event))
    {
        return false;
    }
    for event in follow_up.iter_mut() {
        if let InputEvent::TextChar(character) | InputEvent::Delimiter(character) = event {
            absorb_evdev_delimiter(results, *character);
        }
        // Represented in the adjusted result; must not reach the matcher again.
        event.zeroize_sensitive_data();
    }
    follow_up.clear();
    true
}

pub(crate) fn absorb_evdev_delimiter(results: &mut [ExpansionResult], character: char) {
    if let Some(result) = results.last_mut() {
        // The current delimiter may already be represented separately in
        // `reinsert_after`. Once another delimiter arrives while evdev is
        // waiting for a safe injection point, fold that first delimiter into
        // the transaction before appending the follow-up character. This
        // preserves the exact order already present in the application.
        if let Some(first) = result.reinsert_after.take() {
            result.fold_typed_suffix(first);
        }
        result.fold_typed_suffix(character);
    }
}

/// Match a non-key evdev event, gate its results on the physical key state,
/// and inject them. Failures are returned, not propagated past the caller,
/// which must restore its injector before classifying them for recovery.
#[cfg(test)]
pub(crate) fn apply_deferred_evdev_event<S: PhysicalInput>(
    engine: &mut ExpansionEngine,
    event: InputEvent,
    backend: &mut dyn TextInjector,
    evdev: &mut Option<S>,
    policy: &wayexpand_core::OrganizationPolicy,
    active_backend: &str,
) -> std::result::Result<(), Box<EventError>> {
    let mut pending_results = Vec::new();
    let mut ready_results = Vec::new();
    apply_deferred_evdev_event_with_pending_buffer(
        engine,
        event,
        backend,
        evdev,
        policy,
        active_backend,
        &mut pending_results,
        &mut ready_results,
    )
}

// The borrowed injector, evdev gate, policy, and the two reusable result
// buffers are independent runtime inputs to this event boundary.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_deferred_evdev_event_with_pending_buffer<S: PhysicalInput>(
    engine: &mut ExpansionEngine,
    event: InputEvent,
    backend: &mut dyn TextInjector,
    evdev: &mut Option<S>,
    policy: &wayexpand_core::OrganizationPolicy,
    active_backend: &str,
    pending_results: &mut Vec<wayexpand_core::PendingExpansionResult>,
    ready_results: &mut Vec<ExpansionResult>,
) -> std::result::Result<(), Box<EventError>> {
    engine.process_deferred_into(event, pending_results);
    dispatch_pending_results_with_pending_buffer(
        engine,
        pending_results,
        ready_results,
        policy,
        active_backend,
    );
    if ready_results.is_empty() {
        return Ok(());
    }
    let gating = apply_evdev_gating(std::mem::take(ready_results), evdev, active_backend);
    restore_abandoned_results(engine, gating.abandoned);
    apply_results(
        engine,
        gating.results,
        Some(backend),
        policy,
        active_backend,
    )?;
    replay_evdev_follow_up_with_pending_buffer(
        engine,
        gating.follow_up,
        policy,
        active_backend,
        pending_results,
        ready_results,
    )
}

/// Replay input captured during evdev gating through the matcher. The focused
/// application receives these events through non-exclusive capture already;
/// this keeps the engine's buffer and boundary state in sync without applying
/// a second replacement for the same physical input.
pub(crate) fn replay_evdev_follow_up(
    engine: &mut ExpansionEngine,
    follow_up: Vec<InputEvent>,
    policy: &wayexpand_core::OrganizationPolicy,
    active_backend: &str,
) -> std::result::Result<(), Box<EventError>> {
    let mut pending_results = Vec::new();
    let mut ready_results = Vec::new();
    replay_evdev_follow_up_with_pending_buffer(
        engine,
        follow_up,
        policy,
        active_backend,
        &mut pending_results,
        &mut ready_results,
    )
}

pub(crate) fn replay_evdev_follow_up_with_pending_buffer(
    engine: &mut ExpansionEngine,
    follow_up: Vec<InputEvent>,
    policy: &wayexpand_core::OrganizationPolicy,
    active_backend: &str,
    pending_results: &mut Vec<wayexpand_core::PendingExpansionResult>,
    ready_results: &mut Vec<ExpansionResult>,
) -> std::result::Result<(), Box<EventError>> {
    let mut follow_up = follow_up.into_iter();
    while let Some(event) = follow_up.next() {
        if let Err(error) = process_event_with_pending_buffer(
            engine,
            event,
            None,
            policy,
            active_backend,
            pending_results,
            ready_results,
        ) {
            for mut abandoned in follow_up {
                abandoned.zeroize_sensitive_data();
            }
            return Err(error);
        }
    }
    Ok(())
}

pub(crate) fn restore_abandoned_results(
    engine: &mut ExpansionEngine,
    results: Vec<ExpansionResult>,
) {
    for result in results {
        engine.restore_deferred_result(&result);
    }
}

/// Apply organization policy to a ready expansion. A blocked expansion is
/// returned to the matcher and must not be output.
pub(crate) fn expansion_allowed(
    engine: &mut ExpansionEngine,
    result: &ExpansionResult,
    policy: &wayexpand_core::OrganizationPolicy,
    active_backend: &str,
) -> bool {
    // Use explicit provenance instead of heuristic: command_backed is set by engine
    if policy::check_and_log_expansion_violations(
        policy,
        result.insert.len(),
        result.command_backed,
        active_backend,
    ) {
        // In safe_mode, block the expansion
        failure_trace::record_blocked_expansion(active_backend, "blocked by organization policy");
        engine.restore_deferred_result(result);
        return false;
    }
    true
}

/// Record an expansion transaction outcome. A known-not-applied result is
/// restored only while its original target context remains valid. Uncertain
/// results discard the deferred reservation so the engine cannot replay a
/// trigger that may already have been replaced.
pub(crate) fn finish_expansion(
    engine: &mut ExpansionEngine,
    result: ExpansionResult,
    outcome: wayexpand_core::TransactionOutcome,
) -> std::result::Result<(), Box<EventError>> {
    finish_expansion_with_retry_allowed(engine, result, outcome, true)
}

pub(crate) fn finish_expansion_with_retry_allowed(
    engine: &mut ExpansionEngine,
    result: ExpansionResult,
    outcome: wayexpand_core::TransactionOutcome,
    retry_allowed: bool,
) -> std::result::Result<(), Box<EventError>> {
    let cursor_failure = matches!(
        &outcome,
        wayexpand_core::TransactionOutcome::AppliedWithCursorPositionFailure { .. }
    )
    .then(|| outcome.clone());
    if !outcome.is_output_acknowledged() {
        failure_trace::note_expansion_outcome(false);
        if retry_allowed && outcome.is_safe_to_retry() {
            engine.restore_deferred_result(&result);
        } else {
            engine.discard_deferred_result(&result);
            let terminal_paste_failure = outcome
                .source()
                .and_then(failure_trace::terminal_paste_failure)
                .unwrap_or("none");
            match &outcome {
                wayexpand_core::TransactionOutcome::UnknownApplicationOutcome { .. } => {
                    warn!(
                        terminal_paste_failure,
                        "expansion replacement outcome is unknown; refusing automatic retry"
                    );
                }
                wayexpand_core::TransactionOutcome::UnknownPartialFailure { .. } => {
                    warn!(
                        terminal_paste_failure,
                        "expansion transaction may have partially applied; refusing automatic retry"
                    );
                }
                wayexpand_core::TransactionOutcome::NotApplied { .. } => {
                    warn!(
                        terminal_paste_failure,
                        "expansion context changed before retry; dropping stale trigger"
                    );
                }
                _ => unreachable!("acknowledged outcomes were handled before retry policy"),
            }
        }
        return Err(Box::new(EventError {
            result,
            source: outcome,
        }));
    }

    match outcome {
        wayexpand_core::TransactionOutcome::Applied => {
            failure_trace::note_expansion_outcome(true);
            failure_trace::note_output_acknowledged();
            crate::route_refresh::note_healthy();
        }
        wayexpand_core::TransactionOutcome::ClipboardTransferObserved => {
            failure_trace::note_expansion_outcome(true);
            failure_trace::note_output_acknowledged();
            crate::route_refresh::note_healthy();
            // The normal result of a clipboard paste: the application read
            // the whole replacement. Wayland cannot say which client read it.
            info!(
                "clipboard paste delivered; the reading application is not identified by Wayland"
            );
        }
        wayexpand_core::TransactionOutcome::ClipboardTransferObservedCursorUnplaced => {
            failure_trace::note_expansion_outcome(true);
            failure_trace::note_output_acknowledged();
            crate::route_refresh::note_healthy();
            warn!("complete clipboard transfer observed; cursor placement was skipped because the consuming application is unverified; inspect before retrying");
        }
        wayexpand_core::TransactionOutcome::AppliedWithCursorPositionFailure { ref source } => {
            failure_trace::note_expansion_outcome(true);
            failure_trace::note_output_acknowledged();
            crate::route_refresh::note_healthy();
            warn!(%source, "output acknowledged but cursor repositioning failed; target text remains unverified");
        }
        wayexpand_core::TransactionOutcome::NotApplied { .. }
        | wayexpand_core::TransactionOutcome::UnknownApplicationOutcome { .. }
        | wayexpand_core::TransactionOutcome::UnknownPartialFailure { .. } => {
            unreachable!("unacknowledged outcomes are handled before commit")
        }
    }
    // Injector acknowledgment does not prove that the target application's
    // document changed. Do not create undo state that could erase unrelated
    // text if the client did not apply the output.
    engine.commit_emitted_unverified_expansion(&result);
    if let Some(cursor_failure) = cursor_failure {
        // Output was acknowledged, but neither the document result nor the
        // cursor position is verified. Invalidate matcher context and stop
        // this synchronous batch rather than applying another result at an
        // unknown location.
        engine.reset_with_unknown_preceding_text();
        return Err(Box::new(EventError {
            result,
            source: cursor_failure,
        }));
    }
    info!(
        trigger_chars = result.trigger.chars().count(),
        insert_bytes = result.insert.len(),
        application_result = "unverified",
        "expansion output acknowledged; target text unverified"
    );
    Ok(())
}

pub(crate) fn apply_results(
    engine: &mut ExpansionEngine,
    results: Vec<ExpansionResult>,
    injector: Option<&mut dyn TextInjector>,
    policy: &wayexpand_core::OrganizationPolicy,
    active_backend: &str,
) -> std::result::Result<(), Box<EventError>> {
    apply_results_iter(engine, results, injector, policy, active_backend)
}

fn apply_results_from_buffer(
    engine: &mut ExpansionEngine,
    results: &mut Vec<ExpansionResult>,
    injector: Option<&mut dyn TextInjector>,
    policy: &wayexpand_core::OrganizationPolicy,
    active_backend: &str,
) -> std::result::Result<(), Box<EventError>> {
    apply_results_iter(engine, results.drain(..), injector, policy, active_backend)
}

fn apply_results_iter(
    engine: &mut ExpansionEngine,
    results: impl IntoIterator<Item = ExpansionResult>,
    mut injector: Option<&mut dyn TextInjector>,
    policy: &wayexpand_core::OrganizationPolicy,
    active_backend: &str,
) -> std::result::Result<(), Box<EventError>> {
    for result in results {
        if !expansion_allowed(engine, &result, policy, active_backend) {
            continue;
        }

        if let Some(backend) = injector.as_deref_mut() {
            failure_trace::note_expansion_attempt();
            let outcome = latency::apply(backend, &result);
            finish_expansion(engine, result, outcome)?;
        } else {
            engine.restore_deferred_result(&result);
            info!(
                trigger_chars = result.trigger.chars().count(),
                matched_chars = result.matched_text.chars().count(),
                insert_bytes = result.insert.len(),
                "expansion matched"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deferred_engine_and_result() -> (ExpansionEngine, ExpansionResult) {
        let config = wayexpand_core::Config::parse(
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
            wayexpand_core::PendingExpansionDispatch::Ready(result) => result,
            wayexpand_core::PendingExpansionDispatch::Queued => {
                panic!("static replacement must be ready")
            }
        };
        (engine, result)
    }

    fn failure() -> wayexpand_core::InjectorError {
        wayexpand_core::InjectorError {
            backend: "test",
            message: "output acknowledgement lost".into(),
            retryable: true,
        }
    }

    #[test]
    fn known_not_applied_result_restores_the_deferred_trigger_for_retry() {
        let (mut engine, result) = deferred_engine_and_result();
        let failed = finish_expansion(
            &mut engine,
            result,
            wayexpand_core::TransactionOutcome::NotApplied { source: failure() },
        );

        assert!(failed.is_err());
        assert_eq!(
            engine.process_deferred(InputEvent::Text(" ".into())).len(),
            1
        );
    }

    #[test]
    fn invalidated_context_drops_known_not_applied_trigger_instead_of_restoring_it() {
        let (mut engine, result) = deferred_engine_and_result();

        // This is the pending-output ordering: external input invalidates the
        // cursor context before the backend reports that it did not start.
        engine.reset_with_unknown_preceding_text();
        let failed = finish_expansion_with_retry_allowed(
            &mut engine,
            result,
            wayexpand_core::TransactionOutcome::NotApplied { source: failure() },
            false,
        );

        assert!(failed.is_err());
        assert!(
            engine
                .process_deferred(InputEvent::Text(" ".into()))
                .is_empty(),
            "a trigger from the invalidated context must not be restored and retried"
        );
    }

    #[test]
    fn uncertain_results_discard_the_deferred_trigger_instead_of_replaying_it() {
        for outcome in [
            wayexpand_core::TransactionOutcome::UnknownApplicationOutcome { source: failure() },
            wayexpand_core::TransactionOutcome::UnknownPartialFailure { source: failure() },
        ] {
            let (mut engine, result) = deferred_engine_and_result();

            let error = finish_expansion(&mut engine, result, outcome).unwrap_err();

            assert!(error.retryable());
            assert!(engine
                .process_deferred(InputEvent::Text(" ".into()))
                .is_empty());
        }
    }

    #[test]
    fn non_acknowledged_output_discards_provisional_undo_state() {
        let undo_chord = wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap();
        let outcomes = [
            wayexpand_core::TransactionOutcome::NotApplied { source: failure() },
            wayexpand_core::TransactionOutcome::UnknownApplicationOutcome { source: failure() },
            wayexpand_core::TransactionOutcome::UnknownPartialFailure { source: failure() },
        ];
        for outcome in outcomes {
            let outcome_label = outcome.to_string();
            let config = wayexpand_core::Config::parse(
                "[settings]\nundo_chord = \"Ctrl+Z\"\n[[expansion]]\ntrigger = \":x\"\nreplacement = \"replacement\"",
            )
            .unwrap();
            let mut engine = ExpansionEngine::new(config).unwrap();
            let pending = engine
                .process_deferred(InputEvent::Text(":x".into()))
                .pop()
                .expect("trigger should be reserved");
            let result = match engine.dispatch_pending_with_policy(pending, 0).unwrap() {
                wayexpand_core::PendingExpansionDispatch::Ready(result) => result,
                wayexpand_core::PendingExpansionDispatch::Queued => {
                    panic!("static replacement must be ready")
                }
            };

            let failed = finish_expansion(&mut engine, result, outcome);

            assert!(failed.is_err());
            assert!(
                engine.prepare_undo(&undo_chord).is_none(),
                "non-acknowledged {outcome_label} must not leave undo for unverified text"
            );
        }
    }

    #[test]
    fn invalidated_context_discards_undo_after_known_not_applied_output() {
        let undo_chord = wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap();
        let config = wayexpand_core::Config::parse(
            "[settings]\nundo_chord = \"Ctrl+Z\"\n[[expansion]]\ntrigger = \":x\"\nreplacement = \"replacement\"",
        )
        .unwrap();
        let mut engine = ExpansionEngine::new(config).unwrap();
        let pending = engine
            .process_deferred(InputEvent::Text(":x".into()))
            .pop()
            .expect("trigger should be reserved");
        let result = match engine.dispatch_pending_with_policy(pending, 0).unwrap() {
            wayexpand_core::PendingExpansionDispatch::Ready(result) => result,
            wayexpand_core::PendingExpansionDispatch::Queued => {
                panic!("static replacement must be ready")
            }
        };
        engine.commit_applied_expansion(&result);
        let undo = engine
            .prepare_undo(&undo_chord)
            .expect("committed expansion should have undo state");
        engine.reset_with_unknown_preceding_text();

        let failed = finish_undo_with_retry_allowed(
            &mut engine,
            undo,
            wayexpand_core::TransactionOutcome::NotApplied { source: failure() },
            false,
        );

        assert!(failed.is_err());
        assert!(
            engine.prepare_undo(&undo_chord).is_none(),
            "undo state tied to an invalidated target must not survive"
        );
    }

    #[test]
    fn cursor_position_failure_reports_applied_text_and_invalidates_match_context() {
        let (mut engine, result) = deferred_engine_and_result();
        let error = finish_expansion(
            &mut engine,
            result,
            wayexpand_core::TransactionOutcome::AppliedWithCursorPositionFailure {
                source: failure(),
            },
        )
        .expect_err("cursor failure must stop synchronous batches");

        assert!(error.to_string().contains("cursor repositioning failed"));
        assert!(
            engine
                .process_deferred(InputEvent::Text(" ".into()))
                .is_empty(),
            "the already-applied trigger must not be restored after cursor failure"
        );
    }

    #[test]
    fn backend_acknowledgement_does_not_create_undo_without_application_verification() {
        let config = wayexpand_core::Config::parse(
            "[settings]\nundo_chord = \"Ctrl+Z\"\n[[expansion]]\ntrigger = \":x\"\nreplacement = \"replacement\"",
        )
        .unwrap();
        let mut engine = ExpansionEngine::new(config).unwrap();
        let pending = engine
            .process_deferred(InputEvent::Text(":x".into()))
            .pop()
            .expect("trigger should be reserved");
        let result = match engine.dispatch_pending_with_policy(pending, 0).unwrap() {
            wayexpand_core::PendingExpansionDispatch::Ready(result) => result,
            wayexpand_core::PendingExpansionDispatch::Queued => {
                panic!("static replacement must be ready")
            }
        };

        finish_expansion(
            &mut engine,
            result,
            wayexpand_core::TransactionOutcome::Applied,
        )
        .expect("backend acknowledged output");

        assert!(engine
            .prepare_undo(&wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap())
            .is_none());
    }

    #[test]
    fn undo_cursor_failure_consumes_undo_and_invalidates_match_context() {
        let config = wayexpand_core::Config::parse(
            r#"
            [settings]
            undo_chord = "Ctrl+Z"
            [[expansion]]
            trigger = ":x"
            replacement = "replacement"
            "#,
        )
        .unwrap();
        let mut engine = ExpansionEngine::new(config).unwrap();
        let result = ExpansionResult {
            snippet_id: "test".into(),
            trigger: ":x".into(),
            matched_text: ":x".into(),
            insert: "replacement".into(),
            cursor_offset: None,
            reinsert_after: None,
            command_backed: false,
            undoable: true,
            folded_suffix_chars: 0,
            reservation: None,
        };
        engine.commit_applied_expansion(&result);
        let undo_chord = wayexpand_core::KeyChord::parse("Ctrl+Z").unwrap();
        let undo = engine
            .prepare_undo(&undo_chord)
            .expect("applied expansion should have undo state");

        let error = finish_undo(
            &mut engine,
            undo,
            wayexpand_core::TransactionOutcome::AppliedWithCursorPositionFailure {
                source: failure(),
            },
        )
        .expect_err("cursor failure must stop this event batch");

        assert!(error.to_string().contains("cursor repositioning failed"));
        assert!(engine.prepare_undo(&undo_chord).is_none());
        assert!(
            engine
                .process_deferred(InputEvent::Text(" ".into()))
                .is_empty(),
            "matcher must not continue from the cursor position it expected"
        );
    }

    #[test]
    fn organization_policy_blocks_are_recorded_without_expansion_content() {
        let _history_guard = crate::failure_trace::history_test_guard();
        let config = wayexpand_core::Config::parse(
            r#"
            [[expansion]]
            trigger = ":x"
            replacement = "private replacement text"
            "#,
        )
        .unwrap();
        let mut engine = ExpansionEngine::new(config).unwrap();
        let pending = engine.process_deferred(InputEvent::Text(":x".into()));
        let policy = wayexpand_core::OrganizationPolicy {
            safe_mode: true,
            allowed_backends: vec!["allowed-route".into()],
            ..Default::default()
        };

        let results = dispatch_pending_results(&mut engine, pending, &policy, "trace-test-route");

        assert!(results.is_empty());
        let outcomes: serde_json::Value =
            serde_json::from_str(&crate::failure_trace::recent_outcomes_json()).unwrap();
        let refusal = outcomes
            .as_array()
            .unwrap()
            .iter()
            .find(|trace| {
                trace["backend"] == "trace-test-route"
                    && trace["completion"] == "blocked by organization policy"
            })
            .expect("the blocked matched expansion should be visible in diagnostics");
        assert_eq!(refusal["trigger_recognized"], "yes");
        assert_eq!(refusal["focus_admission"], "not reached");
        assert_eq!(refusal["erase_acknowledged"], "not attempted");
        assert_eq!(refusal["insertion_attempted"], false);
        let refusal_json = serde_json::to_string(refusal).unwrap();
        assert!(!refusal_json.contains(":x"));
        assert!(!refusal_json.contains("private replacement text"));
    }

    #[test]
    fn ready_result_dispatch_reuses_caller_capacity_across_expansions() {
        let config = wayexpand_core::Config::parse(
            "[[expansion]]\ntrigger = \":x\"\nreplacement = \"a sufficiently long replacement to allocate result storage\"\n",
        )
        .unwrap();
        let mut engine = ExpansionEngine::new(config).unwrap();
        let policy = wayexpand_core::OrganizationPolicy::default();
        let mut pending = Vec::new();
        let mut ready = Vec::new();
        let mut retained_capacity = None;

        for _ in 0..2 {
            process_event_with_pending_buffer(
                &mut engine,
                InputEvent::Text(":x".into()),
                None,
                &policy,
                "test-route",
                &mut pending,
                &mut ready,
            )
            .unwrap();
            assert!(ready.is_empty(), "application drains the dispatch buffer");
            assert!(ready.capacity() > 0, "a completed result allocates storage");
            if let Some(capacity) = retained_capacity {
                assert_eq!(ready.capacity(), capacity);
            } else {
                retained_capacity = Some(ready.capacity());
            }
            engine.process(InputEvent::Reset);
        }
    }
}
