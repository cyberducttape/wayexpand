//! Snippet lifecycle actions: create, test snippet, duplicate, delete, enable toggle, and save.

use crate::*;

impl GuiApp {
    pub(crate) fn save_selected(&mut self) {
        let Some(draft) = self.draft.as_ref().cloned() else {
            self.status = Status::warning(self.strings.no_selection());
            return;
        };
        let is_new = self.new_draft;
        let Some(index) = self
            .selected_index()
            .or_else(|| is_new.then_some(self.config.expansion.len()))
        else {
            self.status = Status::warning(self.strings.no_selection());
            return;
        };
        let mut candidate = self.config.clone();
        let id = if is_new {
            ExpansionConfig::new_id()
        } else {
            candidate.expansion[index].id.clone()
        };
        let expansion = match draft.to_expansion(id) {
            Ok(expansion) => expansion,
            Err(error) => {
                self.status = Status::error(self.strings.status_command_invalid(error.to_string()));
                return;
            }
        };
        if is_new {
            if expansion.replacement.is_empty() {
                self.status = Status::error(
                    self.strings
                        .status_save_rejected(self.strings.new_snippet_replacement_required()),
                );
                return;
            }
            candidate.expansion.push(expansion);
        } else {
            candidate.expansion[index] = expansion;
        }
        // Whole-library validation runs on the save worker immediately before
        // serialization and the revision-checked atomic write. Avoid doing
        // the same O(n) pass on the GUI thread for a single-snippet edit.
        self.queue_save_config(candidate, SaveIntent::Snippet { is_new, index });
    }

    /// Ctrl+S: the same rule as the Save button. `draft_is_dirty` is also
    /// true for a new, not yet saved snippet, which an earlier `selected`
    /// check skipped, so Ctrl+S did nothing while writing a new snippet; a
    /// clean draft is reported instead of being rewritten to disk.
    pub(crate) fn save_shortcut(&mut self) {
        if self.draft_is_dirty() {
            self.save_selected();
        } else if self.draft.is_some() {
            self.status = Status::info(self.strings.no_changes_to_save());
        }
    }

    pub(crate) fn create_new_snippet(&mut self) {
        let mut trigger = ":new".to_owned();
        let mut suffix = 2;
        while self
            .config
            .expansion
            .iter()
            .any(|item| item.answers_to(&trigger))
        {
            trigger = format!(":new-{suffix}");
            suffix += 1;
        }
        let draft_expansion = ExpansionConfig {
            id: ExpansionConfig::new_id(),
            trigger,
            replacement: String::new(),
            delivery: wayexpand_core::ExpansionDelivery::Insert,
            description: String::new(),
            tags: Vec::new(),
            category: String::new(),
            app_filter: Vec::new(),
            match_mode: MatchMode::Immediate,
            command: None,
            enabled: true,
            propagate_case: false,
            aliases: Vec::new(),
            output_file: None,
        };
        self.new_draft_origin = self.selected_id.clone();
        self.new_draft = true;
        self.set_selected_index(None);
        self.draft = Some(Draft::from_expansion(&draft_expansion));
        self.form_preview_values.clear();
        self.preview_input = draft_expansion.trigger;
        self.clear_command_preview();
        self.status = Status::info(self.strings.new_snippet_draft());
    }

    pub(crate) fn create_test_snippet(&mut self) -> bool {
        self.create_test_snippet_with_onboarding(true, true)
    }

    /// Add the example the first-run guide needs without an explicit user
    /// action, so it is not offered as something to undo.
    pub(crate) fn add_onboarding_example(&mut self) -> bool {
        self.create_test_snippet_with_onboarding(true, false)
    }

    pub(crate) fn create_diagnostic_test_snippet(&mut self) -> bool {
        self.create_test_snippet_with_onboarding(false, true)
    }

    fn create_test_snippet_with_onboarding(
        &mut self,
        show_onboarding: bool,
        record_undo: bool,
    ) -> bool {
        // Startup may already be saving the guide's example while the first
        // frame is being drawn. Refuse a second copy so queued saves cannot
        // combine two snippets with the same trigger and fail validation.
        if show_onboarding && self.onboarding_test_snippet_exists_or_queued() {
            return false;
        }
        if show_onboarding && self.config.expansion.len() >= wayexpand_core::limits::MAX_EXPANSIONS
        {
            self.status = Status::warning(self.strings.onboarding_snippet_capacity_reached());
            return false;
        }
        let base_trigger = ";hello";
        let mut trigger = base_trigger.to_owned();
        let mut suffix = 2;
        while self
            .config
            .expansion
            .iter()
            .any(|expansion| expansion.answers_to(&trigger))
        {
            trigger = format!("{base_trigger}-{suffix}");
            suffix += 1;
        }
        let mut candidate = self.config.clone();
        candidate.expansion.push(ExpansionConfig {
            id: ExpansionConfig::new_id(),
            trigger,
            replacement: "WayExpand is working!".into(),
            delivery: wayexpand_core::ExpansionDelivery::Insert,
            description: self.strings.onboarding_sample_description().into(),
            tags: vec!["tutorial".into()],
            category: self.strings.onboarding_sample_category().into(),
            app_filter: Vec::new(),
            match_mode: MatchMode::Immediate,
            command: None,
            enabled: true,
            propagate_case: false,
            aliases: Vec::new(),
            output_file: None,
        });
        self.onboarding_visible = show_onboarding;
        self.queue_save_config(candidate, SaveIntent::Created { record_undo })
    }

    pub(crate) fn duplicate_selected(&mut self) {
        let Some(index) = self.selected_index() else {
            self.status = Status::warning(self.strings.no_selection());
            return;
        };
        let mut duplicate = self.config.expansion[index].clone();
        let base = format!("{}-copy", duplicate.trigger);
        let mut trigger = base.clone();
        let mut suffix = 2;
        while self
            .config
            .expansion
            .iter()
            .any(|item| item.answers_to(&trigger))
        {
            trigger = format!("{base}-{suffix}");
            suffix += 1;
        }
        duplicate.trigger = trigger;
        // The original keeps its aliases; a copy answering to the same ones
        // would be rejected as a duplicate trigger, so it starts without any.
        duplicate.aliases.clear();
        duplicate.id = ExpansionConfig::new_id();
        if !duplicate.description.is_empty() {
            duplicate.description.push_str(" (copy)");
        }
        let mut candidate = self.config.clone();
        candidate.expansion.push(duplicate);
        self.queue_save_config(candidate, SaveIntent::Duplicated);
    }

    pub(crate) fn perform_delete_selected(&mut self) {
        let Some(index) = self.selected_index() else {
            self.status = Status::warning(self.strings.no_selection());
            return;
        };
        let mut candidate = self.config.clone();
        let trigger = candidate.expansion[index].trigger.clone();
        candidate.expansion.remove(index);
        self.queue_save_config(candidate, SaveIntent::Deleted { index, trigger });
    }

    /// Flips a snippet's enabled flag directly from the sidebar dot and
    /// saves immediately, independent of selection or any in-progress
    /// unsaved draft. If the toggled row is the one currently being edited,
    /// only its `enabled` field is synced so other unsaved edits survive.
    pub(crate) fn toggle_enabled(&mut self, index: usize) {
        if index >= self.config.expansion.len() {
            self.status = Status::warning(self.strings.no_selection());
            return;
        }
        let mut candidate = self.config.clone();
        candidate.expansion[index].enabled = !candidate.expansion[index].enabled;
        let now_enabled = candidate.expansion[index].enabled;
        let trigger = candidate.expansion[index].trigger.clone();
        self.queue_save_config(
            candidate,
            SaveIntent::Toggled {
                index,
                enabled: now_enabled,
                trigger,
            },
        );
    }
}
