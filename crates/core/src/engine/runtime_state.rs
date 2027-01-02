use super::*;

impl ExpansionEngine {
    /// The currently known focused window, if any. Used to carry window
    /// context across a config reload: reload replaces the whole engine
    /// (parse-then-swap), which would otherwise silently forget the last
    /// known window until the next real focus change -- wrongly
    /// fail-closing `app_filter`-scoped expansions for a window the user
    /// never actually left.
    pub fn current_window(&self) -> Option<&WindowContext> {
        self.current_window.as_ref()
    }

    /// Restores window context captured via `current_window` before this
    /// engine replaced a previous one. Does not clear the match buffer,
    /// matching `InputEvent::WindowChanged`'s own behavior (see its
    /// handler for why that clear is unnecessary).
    pub fn set_current_window(&mut self, window: Option<WindowContext>) {
        self.set_window_context(window);
    }

    pub(super) fn set_window_context(&mut self, window: Option<WindowContext>) {
        self.normalized_window = window.as_ref().map(|window| NormalizedWindowContext {
            app_id: window.app_id.as_ref().map(|value| {
                if value.starts_with(crate::PROCESS_EXECUTABLE_APP_ID_PREFIX) {
                    value.clone()
                } else {
                    value.to_lowercase()
                }
            }),
            title: window.title.as_ref().map(|value| value.to_lowercase()),
            instance_id: window.instance_id.clone(),
        });
        self.current_window = window;
        self.refresh_trigger_eligibility(false);
    }

    /// Whether snippet `index`'s application filter allows the window set
    /// last. For checks such as onboarding that pose a window and ask.
    pub(crate) fn snippet_allowed_in_current_window(&self, index: usize) -> bool {
        self.config
            .expansion
            .get(index)
            .is_some_and(|expansion| self.app_filter_allows(index, expansion))
    }

    /// Returns whether the user has manually paused text expansion.
    /// This must be preserved across config reloads to maintain pause state.
    pub fn is_user_paused(&self) -> bool {
        self.user_paused
    }

    /// Restores user pause state from a previous engine instance.
    /// Critical for config reloads to preserve pause state.
    pub fn set_user_paused(&mut self, paused: bool) {
        self.user_paused = paused;
    }

    /// Returns whether the focused field is sensitive (password, OTP, etc).
    /// This must be preserved across config reloads to maintain input protection.
    pub fn is_sensitive_focus(&self) -> bool {
        self.sensitive_focus
    }

    /// Returns whether an input method or keyboard compose sequence owns the
    /// current text stream. Expansion remains disabled until the backend
    /// reports that composition has ended.
    pub fn is_composition_active(&self) -> bool {
        self.composition_active
    }

    /// Restores composition state from a previous engine instance. Critical
    /// for config reloads so matching cannot resume during an active preedit.
    pub fn set_composition_active(&mut self, active: bool) {
        self.composition_active = active;
    }

    /// Restores sensitive field focus state from a previous engine instance.
    /// Critical for config reloads to preserve password-field protection.
    pub fn set_sensitive_focus(&mut self, sensitive: bool) {
        self.sensitive_focus = sensitive;
    }

    /// Synchronize the read-only diagnostics engine with form activity in the
    /// live engine. This does not start or cancel a form.
    pub fn set_form_open_for_diagnostics(&mut self, open: bool) {
        self.form_active = open;
    }

    /// Whether text expansion capture is currently enabled.
    /// Both user pause and sensitive field focus independently disable capture.
    pub(super) fn is_capture_enabled(&self) -> bool {
        !self.user_paused && !self.sensitive_focus && !self.composition_active && !self.form_active
    }

    #[cfg(any(test, feature = "fuzzing"))]
    pub(crate) fn buffer_len_for_checks(&self) -> usize {
        self.buffer.len()
    }

    #[cfg(any(test, feature = "fuzzing"))]
    pub(crate) fn max_buffer_chars_for_checks(&self) -> usize {
        self.max_buffer_chars
    }

    /// Carry runtime state across a configuration reload, from the engine
    /// this one replaces: pause, sensitive-field and composition gates,
    /// window identity, command and title-matching restrictions, terminator
    /// handling, and host hooks. Every host that reloads uses this one list,
    /// so a protection cannot be dropped by one host and kept by another.
    /// Asynchronous workers are not carried; hosts restart them.
    pub fn inherit_runtime_state(&mut self, previous: &ExpansionEngine) {
        self.set_user_paused(previous.is_user_paused());
        self.set_backend_policy_blocked(previous.backend_policy_blocked());
        self.set_sensitive_focus(previous.is_sensitive_focus());
        self.set_composition_active(previous.is_composition_active());
        self.set_current_window(previous.current_window().cloned());
        self.set_commands_disabled(previous.commands_disabled());
        self.set_direct_commands_disabled(previous.direct_commands_disabled());
        self.set_title_matching_disabled(previous.title_matching_disabled());
        self.set_reinsert_terminators(previous.reinserts_terminators());
        self.set_completion_notifier(previous.completion_notifier());
        self.set_clipboard_reader(previous.clipboard_reader());
        self.set_clipboard_prefetch(previous.clipboard_prefetch());
        self.set_form_replacement_guarantee(previous.form_replacement_guarantee());
        self.set_terminal_apps_only(previous.terminal_apps_only());
        // Output can be in flight across a reload.
        self.settled_matches = previous.settled_matches.clone();
    }

    /// Restrict automatic expansion to `settings.terminal_apps`, for a
    /// raw-input daemon that covers terminals next to an input-method route.
    /// Explicit inserts and hotkeys are unaffected.
    pub fn set_terminal_apps_only(&mut self, enabled: bool) {
        self.terminal_apps_only = enabled;
    }

    pub fn terminal_apps_only(&self) -> bool {
        self.terminal_apps_only
    }

    /// Whether the configured app-scoped raw-capture fallback is enabled.
    /// The status API reports this without exposing any configured app IDs.
    pub fn raw_capture_fallback_enabled(&self) -> bool {
        self.raw_capture_fallback_enabled
    }

    /// Number of app IDs assigned to the active raw-capture fallback.
    /// Returns zero when the fallback is disabled.
    pub fn raw_capture_app_count(&self) -> usize {
        if self.raw_capture_fallback_enabled {
            self.raw_capture_app_scope.len()
        } else {
            0
        }
    }

    /// Number of configured `settings.terminal_apps` entries.
    pub fn terminal_app_count(&self) -> usize {
        self.terminal_app_scope.len()
    }

    /// Whether the focused application is explicitly assigned to the
    /// configured raw evdev fallback. Unknown focus never counts as owned.
    pub fn raw_capture_app_owns_focus(&self) -> bool {
        if !self.raw_capture_fallback_enabled {
            return false;
        }
        let Some(app_id) = self
            .normalized_window
            .as_ref()
            .and_then(|window| window.app_id.as_deref())
        else {
            return false;
        };
        self.raw_capture_app_scope
            .iter()
            .any(|(filter, glob)| super::app_id_matches_scope(app_id, filter, glob.as_ref()))
    }

    /// Whether an explicitly configured app-scoped evdev companion owns the
    /// focused application. This includes terminal apps and the additional
    /// raw-capture app list. IBus uses the same predicate to yield matching
    /// ownership, even when a terminal happens to advertise surrounding text.
    /// Unknown focus never counts as owned.
    pub fn evdev_fallback_owns_focus(&self) -> bool {
        if !self.raw_capture_fallback_enabled {
            return false;
        }
        let Some(app_id) = self
            .normalized_window
            .as_ref()
            .and_then(|window| window.app_id.as_deref())
        else {
            return false;
        };
        self.terminal_app_scope
            .iter()
            .any(|(filter, glob)| super::app_id_matches_scope(app_id, filter, glob.as_ref()))
    }

    /// Whether the focused application is one of `settings.terminal_apps`,
    /// whatever the raw-capture settings say. IBus uses it to treat a
    /// terminal that does not report the terminal input purpose (Konsole,
    /// for example) as a terminal. Unknown focus never counts.
    pub fn terminal_app_owns_focus(&self) -> bool {
        // `terminal_app_scope` also holds `raw_capture_apps` when the
        // raw-capture fallback is on; those are not terminals.
        self.focused_app_is_listed_terminal()
    }

    /// Whether a snippet form is open (capture is suspended meanwhile).
    pub fn is_form_open(&self) -> bool {
        self.form_active
    }

    /// Whether the open form's result has arrived and waits to be drained:
    /// the user submitted (or cancelled) it, as opposed to still filling it
    /// in.
    pub fn form_result_ready(&self) -> bool {
        self.async_commands.as_ref().is_some_and(|runtime| {
            runtime
                .form_result_ready
                .load(std::sync::atomic::Ordering::Acquire)
        })
    }

    /// Invalidate pending asynchronous expansions by incrementing the generation
    /// counter. Called when any key event arrives, before processing the hotkey
    /// action. This ensures running commands are discarded when the user presses
    /// another key, preventing output injection at the wrong cursor position.
    ///
    /// Note: does not clear `last_expansion` (the undo transaction) because
    /// the undo chord itself arrives as a Key event, and clearing it would make
    /// undo impossible to trigger. Undo validity is checked separately.
    pub fn note_key_event(&mut self) {
        let _start_gate = self
            .command_start_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.input_generation = self.input_generation.wrapping_add(1);
        self.shared_input_generation
            .store(self.input_generation, Ordering::Release);
    }

    /// Check if a key chord is the configured undo chord. Used to preserve
    /// undo validity across the chord that triggers it.
    pub fn is_undo_chord(&self, chord: &KeyChord) -> bool {
        self.key_binding(chord).binding == Some(super::hotkeys::KeyBinding::Undo)
    }
}
