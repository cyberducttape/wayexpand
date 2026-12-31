use super::*;

impl ExpansionEngine {
    pub fn async_commands_enabled(&self) -> bool {
        self.async_commands.is_some()
    }

    /// Snapshot command execution counters for diagnostics and status output.
    pub fn command_metrics(&self) -> CommandMetrics {
        let expansion_command_queue_depth =
            self.expansion_metrics.queue_depth.load(Ordering::Relaxed);
        let expansion_command_in_flight = self.expansion_metrics.in_flight.load(Ordering::Relaxed);
        let hotkey_queue_depth = self.hotkey_metrics.queue_depth.load(Ordering::Relaxed);
        let hotkey_in_flight = self.hotkey_metrics.in_flight.load(Ordering::Relaxed);
        CommandMetrics {
            command_worker_threads: self
                .async_commands
                .as_ref()
                .map_or(0, |runtime| runtime.command_worker_threads()),
            hotkey_worker_threads: self
                .async_commands
                .as_ref()
                .map_or(0, |runtime| runtime.hotkey_worker_threads()),
            command_queue_depth: expansion_command_queue_depth + hotkey_queue_depth,
            command_in_flight: expansion_command_in_flight + hotkey_in_flight,
            expansion_command_queue_depth,
            expansion_command_in_flight,
            hotkey_queue_depth,
            hotkey_in_flight,
            command_queue_rejected_total: self
                .expansion_metrics
                .queue_rejected_total
                .load(Ordering::Relaxed)
                + self
                    .hotkey_metrics
                    .queue_rejected_total
                    .load(Ordering::Relaxed),
            command_timeout_total: self.expansion_metrics.timeout_total.load(Ordering::Relaxed)
                + self.hotkey_metrics.timeout_total.load(Ordering::Relaxed),
            command_cancelled_total: self
                .expansion_metrics
                .cancelled_total
                .load(Ordering::Relaxed)
                + self.hotkey_metrics.cancelled_total.load(Ordering::Relaxed),
            command_failure_total: self.expansion_metrics.failure_total.load(Ordering::Relaxed)
                + self.hotkey_metrics.failure_total.load(Ordering::Relaxed),
        }
    }

    /// Whether libei portal restoration tokens may be read and persisted.
    /// Longest replacement a paced keystroke route will type.
    pub fn keystroke_max_chars(&self) -> usize {
        self.config.settings.keystroke_max_chars
    }

    pub fn ibus_commit_max_chars(&self) -> usize {
        self.config.settings.ibus_commit_max_chars
    }

    /// When replacements in terminal apps are pasted instead of typed.
    pub fn terminal_paste(&self) -> crate::TerminalPaste {
        self.config.settings.terminal_paste
    }

    /// Whether terminal paste may discard a prior selection it cannot fully
    /// snapshot and restore. Sensitive metadata and incomplete offers remain
    /// blocked regardless of this opt-in.
    pub fn terminal_paste_allow_clipboard_loss(&self) -> bool {
        self.config.settings.terminal_paste_allow_clipboard_loss
    }

    /// Whether terminal replacements may synthesize Enter or Tab for multiline text.
    pub fn terminal_paste_allow_multiline_typing(&self) -> bool {
        self.config.settings.terminal_paste_allow_multiline_typing
    }

    pub fn terminal_paste_selection(&self) -> crate::PasteSelection {
        self.config.settings.terminal_paste_selection
    }

    /// Whether refused snippets are announced with a desktop notification.
    /// Whether the IBus engine may hold triggers as preedit in terminal
    /// fields (`ibus_terminal_preedit`).
    pub fn ibus_terminal_preedit(&self) -> bool {
        self.config.settings.ibus_terminal_preedit
    }

    /// Whether ordinary, non-sensitive IBus fields without a usable
    /// surrounding-text report may hold possible literal triggers as
    /// preedit. The IBus adapter still refuses regex triggers in this mode.
    pub fn ibus_preedit_without_surrounding(&self) -> bool {
        self.config.settings.ibus_preedit_without_surrounding
    }

    pub fn refusal_notifications(&self) -> bool {
        self.config.settings.refusal_notifications
    }

    /// Whether keystroke routes may erase text they cannot verify.
    pub fn compatibility_mode(&self) -> crate::CompatibilityMode {
        self.compatibility_mode_override
            .unwrap_or(self.config.settings.compatibility_mode)
    }

    /// Set the runtime replacement compatibility decision. Configuration
    /// reloads replace this value with the newly validated setting.
    pub fn set_compatibility_mode(&mut self, mode: crate::CompatibilityMode) {
        self.compatibility_mode_override = Some(mode);
    }

    pub fn libei_token_persistence(&self) -> bool {
        self.config.settings.libei_token_persistence
    }

    /// Whether the optional Fcitx5 surrounding-text bridge may be used by
    /// the libei output route.
    pub fn fcitx5_direct_commit(&self) -> bool {
        self.config.settings.fcitx5_direct_commit
    }

    /// Applies the administrator's command-execution decision before command
    /// jobs are queued. This is separate from the config-owned organization
    /// policy because the daemon also loads `/etc/wayexpand/policy.toml`.
    pub fn set_commands_disabled(&mut self, disabled: bool) {
        self.runtime_policy.disable_commands = disabled;
    }

    pub fn commands_disabled(&self) -> bool {
        self.runtime_policy.disable_commands
    }

    /// Disable only direct executable commands while retaining managed broker
    /// actions. Backends outside the daemon sandbox, such as IBus, use this
    /// to preserve the broker isolation boundary.
    pub fn set_direct_commands_disabled(&mut self, disabled: bool) {
        self.direct_commands_disabled = disabled;
    }

    pub fn direct_commands_disabled(&self) -> bool {
        self.direct_commands_disabled
    }

    pub(super) fn command_execution_disabled(&self, command: &CommandConfig) -> bool {
        self.runtime_policy.disable_commands
            || (self.runtime_policy.safe_mode
                && self.runtime_policy.require_broker_actions
                && command.action.is_none())
            || (self.direct_commands_disabled && command.action.is_none())
    }

    /// Check the active, enforcement-mode backend requirements against the
    /// connected injector and input source. Keeping this decision in the
    /// engine's policy snapshot ensures reloads and fleet policy cannot drift
    /// from startup validation.
    pub fn capability_violation(
        &self,
        injector: InjectorCapabilities,
        sensitive_focus: bool,
    ) -> Option<String> {
        self.runtime_policy
            .effective_enforcement_policy()
            .capability_violation(injector, sensitive_focus)
    }

    /// Check the active enforcement policy against the negotiated capture
    /// and injection guarantees.
    pub fn capability_violation_for_source(
        &self,
        injector: InjectorCapabilities,
        source: crate::InputSourceCapabilities,
    ) -> Option<String> {
        self.runtime_policy
            .effective_enforcement_policy()
            .capability_violation_for_source(injector, source)
    }

    pub fn set_title_matching_disabled(&mut self, disabled: bool) {
        self.runtime_policy.disable_title_matching = disabled;
        self.refresh_trigger_eligibility(true);
    }

    pub fn title_matching_disabled(&self) -> bool {
        self.runtime_policy.disable_title_matching
    }
}
