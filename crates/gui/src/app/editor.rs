//! Snippet editor: the first-run screen, the edit form, Try Live, editor actions, previews, and app detection.

use crate::*;

fn raw_capture_scope_tracker_is_trustworthy(
    kind: wayexpand_backend_selection::WindowTrackerKind,
) -> bool {
    use wayexpand_backend_selection::WindowTrackerKind as K;
    matches!(kind, K::Kwin | K::Sway | K::Hyprland | K::Niri | K::X11)
}

fn detected_raw_capture_app_filter(
    window: &wayexpand_core::WindowContext,
    identity_source: wayexpand_core::WindowIdentitySource,
    tracker_is_trustworthy: bool,
) -> Option<String> {
    if !tracker_is_trustworthy || !identity_source.confirms_keyboard_target() {
        return None;
    }
    let app_id = window.app_id.as_deref()?;
    if app_id.is_empty()
        || app_id.starts_with(wayexpand_core::PROCESS_EXECUTABLE_APP_ID_PREFIX)
        || app_id.starts_with(wayexpand_core::PROCESS_NAME_APP_ID_PREFIX)
    {
        return None;
    }
    let filter = format!("app_id_exact:{app_id}");
    matches!(
        wayexpand_core::AppFilter::parse(&filter),
        Some(wayexpand_core::AppFilter::AppIdExact(_))
    )
    .then_some(filter)
}

impl GuiApp {
    fn reusable_snippet_choices(&mut self) -> Vec<(String, String)> {
        let query = self.reusable_snippet_filter.trim().to_lowercase();
        let cache_valid =
            self.reusable_snippet_choices
                .as_ref()
                .is_some_and(|(revision, cached_query, _)| {
                    *revision == self.library_revision && cached_query == &query
                });
        if !cache_valid {
            const MAX_CHOICES: usize = 24;
            let choices = self
                .config
                .expansion
                .iter()
                .filter(|expansion| {
                    expansion.is_keyboard_matchable()
                        && expansion.command.is_none()
                        && wayexpand_core::form_fields(&expansion.replacement)
                            .is_ok_and(|fields| fields.is_empty())
                })
                .filter(|expansion| {
                    query.is_empty()
                        || library::trigger_search_text(expansion)
                            .to_lowercase()
                            .contains(&query)
                        || expansion.description.to_lowercase().contains(&query)
                })
                .take(MAX_CHOICES)
                .map(|expansion| (expansion.trigger.clone(), expansion.description.clone()))
                .collect();
            self.reusable_snippet_choices = Some((self.library_revision, query, choices));
        }
        self.reusable_snippet_choices
            .as_ref()
            .map(|(_, _, choices)| choices.clone())
            .unwrap_or_default()
    }

    pub(crate) fn cancel_app_detection(&mut self) {
        if let Some(task) = self.app_detection.as_mut() {
            task.cancelled.store(true, Ordering::Release);
        }
    }

    /// A cancelled worker may finish after the editor has disappeared (for
    /// example after deleting the last snippet). Reap its result here so the
    /// task does not pin the receiver or block a future detection forever.
    pub(crate) fn reap_app_detection_without_editor(&mut self, ctx: &egui::Context) {
        let Some(task) = self.app_detection.as_ref() else {
            return;
        };
        if self.selected_index().is_some()
            || task.purpose == AppDetectionPurpose::RawCaptureApps && self.settings_open
        {
            return;
        }
        match task.receiver.try_recv() {
            Ok(_) | Err(mpsc::TryRecvError::Disconnected) => self.app_detection = None,
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
    }

    /// Whether the editor holds edits that are not yet in the configuration.
    ///
    /// Called several times per frame (toolbar badge, action bar, window
    /// title), so the comma-separated fields are compared in place instead of
    /// rebuilding a joined `String` -- and a `Vec` to join from -- on each
    /// call. The cheap scalar comparisons are ordered first so a draft that
    /// differs at all usually answers before touching a list at all.
    pub(crate) fn draft_is_dirty(&self) -> bool {
        if self.new_draft {
            return self.draft.is_some();
        }
        let (Some(index), Some(draft)) = (self.selected_index(), self.draft.as_ref()) else {
            return false;
        };
        let expansion = &self.config.expansion[index];
        draft.trigger != expansion.trigger
            || draft.committed_aliases() != expansion.aliases
            || draft.description != expansion.description
            || draft.category != expansion.category
            || draft.group.trim() != expansion.group
            || draft.replacement != expansion.replacement
            || draft.committed_html() != expansion.html.as_deref()
            || draft.committed_tags() != expansion.tags
            || draft.committed_app_filter() != expansion.app_filter
            || draft.enabled != expansion.enabled
            || draft.match_mode != expansion.match_mode
            || draft.propagate_case != expansion.propagate_case
            || draft.output_file.trim() != expansion.output_file.as_deref().unwrap_or_default()
            || draft.delivery != expansion.delivery
            || !draft.matches_command(expansion.command.as_ref())
    }

    /// Renders a live preview for a plain (non-command) draft. Must never be
    /// called for a command-backed draft: the engine could spawn the
    /// configured program continuously while the editor is simply open --
    /// including any side-effecting script the user has not even saved yet.
    /// Command previews are explicit and user-triggered instead; see
    /// `run_command_preview`.
    pub(crate) fn preview(&mut self) -> Result<String, String> {
        if self.preview_library_revision != self.config_revision {
            self.preview_library_snippets = self.config.includable_snippets();
            self.preview_library_revision = self.config_revision.clone();
        }
        let class = self.preview_export_class().unwrap_or_default();
        let source = if self.new_draft {
            if self.draft.is_none() {
                return Ok(self.strings.no_selection().into());
            }
            None
        } else {
            let Some(index) = self.selected_index() else {
                return Ok(self.strings.no_selection().into());
            };
            Some(&self.config.expansion[index])
        };
        if self.draft.is_none() {
            return Err("No snippet is selected".to_owned());
        }
        if !wayexpand_core::clipboard_action_allowed(
            &self.config.organization,
            class,
            wayexpand_core::ClipboardAction::Preview,
        ) {
            return Err(
                "Preview withheld because the template uses private or unclassified data".into(),
            );
        }
        if let Some((cached_revision, cached_input, cached_result)) = &self.preview_cache {
            if *cached_revision == self.preview_revision && cached_input == &self.preview_input {
                return cached_result.clone();
            }
        }
        let result = preview::render_with_library_snippets(
            source,
            &self.config.settings,
            &self.config.organization,
            self.draft.as_ref(),
            &self.preview_input,
            &self.preview_app,
            Some(Arc::clone(&self.preview_library_snippets)),
        );
        self.preview_cache = Some((
            self.preview_revision,
            self.preview_input.clone(),
            result.clone(),
        ));
        result
    }

    /// Build the matcher-test library with the current unsaved draft in place.
    /// This runs only when the playground engine is created or invalidated, so
    /// typing into the test field does not clone a large library per key.
    pub(crate) fn playground_config(&self) -> Result<Config, String> {
        let mut config = self.config.clone();
        if let Some(draft) = self.draft.as_ref() {
            let (index, id) = match self.selected_index() {
                Some(index) => (Some(index), config.expansion[index].id.clone()),
                None => (None, wayexpand_core::ExpansionConfig::new_id()),
            };
            let expansion = draft
                .to_expansion(id)
                .map_err(|_| "The current draft has invalid fields".to_owned())?;
            if let Some(index) = index {
                config.expansion[index] = expansion;
            } else {
                config.expansion.push(expansion);
            }
        }
        config.validate().map_err(|error| error.safe_summary())?;
        self.with_other_layers(config)
    }

    /// The library the daemon would serve with this draft: for the default
    /// library, `snippets.d`, organization snippets and installed packs are
    /// merged on top. Without them, typing a pack trigger in the playground
    /// matched a shorter trigger of the user's instead. Settings resolve
    /// from the saved file's exact text (WX-1228-09), and a library that
    /// does not load with its layers is reported, not silently tested alone.
    fn with_other_layers(&self, config: Config) -> Result<Config, String> {
        // The diagnostics snapshot may not have arrived yet; never test
        // against a more permissive policy than the daemon enforces.
        let loaded_policy;
        let policy = match self.administrator_policy.as_ref() {
            Some(policy) => policy,
            None => {
                loaded_policy = wayexpand_core::load_organization_policy().map_err(|error| {
                    wayexpand_core::EffectiveLibraryError::Policy(error).safe_summary()
                })?;
                &loaded_policy
            }
        };
        wayexpand_core::EffectiveLibrary::with_primary_revision(
            &self.path,
            policy,
            config,
            &self.config_revision,
        )
        .map(|library| library.config)
        .map_err(|error| error.safe_summary())
    }

    pub(crate) fn invalidate_preview(&mut self) {
        self.preview_revision = self.preview_revision.wrapping_add(1);
        self.preview_cache = None;
    }

    /// Runs the draft's configured command exactly once, on explicit user
    /// request (a button click), and caches the result for display. This is
    /// the only place a command-backed draft's program should ever run
    /// before it is saved.
    pub(crate) fn run_command_preview(&mut self) {
        self.clear_command_preview();
        let Some(draft) = self.draft.as_ref() else {
            return;
        };
        self.command_preview_key = Some(self.preview_revision);
        let command = match draft.command_config() {
            Ok(Some(command)) => command,
            Ok(None) => {
                self.command_preview_result =
                    Some(Err(self.strings.status_enable_command_first().into()));
                return;
            }
            Err(error) => {
                self.command_preview_result =
                    Some(Err(self.strings.status_command_invalid(error.to_string())));
                return;
            }
        };
        // Command previews are started by the desktop user's GUI, so they
        // must not become a policy escape hatch for managed deployments. Use
        // the same effective enforcement view as the daemon: audit-only policy
        // remains observable but does not block, while safe mode blocks before
        // any program is spawned.
        let sandbox_available = wayexpand_core::command_preview_sandboxed();
        if let Some(reason) = preview::command_preview_policy_violation(
            &self.config.organization,
            &command,
            sandbox_available,
        ) {
            self.command_preview_result = Some(Err(format!(
                "Command preview blocked by organization policy: {reason}"
            )));
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancelled);
        self.command_preview_result = None;
        self.command_preview_receiver = Some(receiver);
        self.command_preview_cancel = Some(cancelled);
        // `Strings` is a plain language tag, so the worker can phrase its own
        // failure in the user's language without borrowing the app.
        let strings = Strings::new(self.language);
        let spawned = thread::Builder::new()
            .name("wayexpand-command-preview".into())
            .spawn(move || {
                // Runs under the daemon's service sandbox when systemd is
                // available, so the preview behaves like the real expansion.
                let result = wayexpand_core::run_command_preview(&command, &worker_cancel)
                    .map_err(|error| strings.status_command_failed(error.to_string()));
                let _ = sender.send(result);
            });
        if let Err(error) = spawned {
            self.command_preview_receiver = None;
            self.command_preview_cancel = None;
            self.command_preview_result =
                Some(Err(format!("Could not start command preview: {error}")));
        }
    }

    pub(crate) fn poll_command_preview(&mut self, ctx: &egui::Context) {
        let Some(receiver) = &self.command_preview_receiver else {
            return;
        };
        match receiver.try_recv() {
            Ok(result) => {
                self.command_preview_receiver = None;
                self.command_preview_cancel = None;
                self.command_preview_result = Some(result);
            }
            Err(mpsc::TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.command_preview_receiver = None;
                self.command_preview_cancel = None;
                self.command_preview_result =
                    Some(Err(self.strings.status_command_preview_failed().into()));
            }
        }
    }

    pub(crate) fn clear_command_preview(&mut self) {
        if let Some(cancel) = self.command_preview_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        self.command_preview_result = None;
        self.command_preview_key = None;
        self.command_preview_receiver = None;
    }

    pub(crate) fn render_editor(&mut self, root: &mut egui::Ui, palette: &Palette) {
        // egui sends text/key/paste/click events only on frames where user
        // input can mutate an editor control. Advancing this scalar revision
        // avoids hashing the full draft (which may contain megabytes of text)
        // on every otherwise-idle repaint. Pointer movement is intentionally
        // excluded so moving the mouse does not invalidate the preview.
        let playground_has_text_focus = root
            .ctx()
            .memory(|memory| memory.has_focus(egui::Id::new("try_live_field")));
        let editor_input = root.ctx().input(|input| {
            input.events.iter().any(|event| {
                matches!(event, egui::Event::PointerButton { pressed: true, .. })
                    || (!playground_has_text_focus
                        && matches!(
                            event,
                            egui::Event::Text(_)
                                | egui::Event::Paste(_)
                                | egui::Event::Cut
                                | egui::Event::Key { pressed: true, .. }
                        ))
            })
        });
        if editor_input {
            self.invalidate_preview();
            self.playground.invalidate();
        }
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(palette.background)
                    .inner_margin(egui::Margin::symmetric(22, 18)),
            )
            .show(root, |ui| {
                if self.onboarding_visible && !self.new_draft {
                    self.render_first_run(ui, palette);
                    return;
                }
                if self.selected_index().is_none()
                    && !self.new_draft
                    && !self.config.expansion.is_empty()
                {
                    ui.centered_and_justified(|ui| {
                        ui.label(self.strings.select_snippet_prompt());
                    });
                    return;
                }
                let Some(index) = self
                    .selected_index()
                    .or_else(|| self.new_draft.then_some(self.config.expansion.len()))
                else {
                    ui.centered_and_justified(|ui| {
                        ui.vertical_centered(|ui| {
                            ui.label(self.strings.empty_library_prompt());
                            if theme::primary_button(ui, palette, self.strings.new_button())
                                .clicked()
                            {
                                self.request_action(PendingAction::New);
                            }
                            if ui.button(self.strings.import_espanso()).clicked() {
                                self.import_open = true;
                                self.import_preview = None;
                            }
                        });
                    });
                    return;
                };
                if index >= self.config.expansion.len() && !self.new_draft {
                    self.set_selected_index(None);
                    self.draft = None;
                    ui.label(self.strings.selection_stale());
                    return;
                }
                if self.draft.is_none() {
                    self.draft = self.config.expansion.get(index).map(Draft::from_expansion);
                }
                let command_backed = self
                    .draft
                    .as_ref()
                    .is_some_and(|draft| draft.command_enabled);
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .id_salt("editor_scroll")
                    .show(ui, |ui| {
                        self.render_edit_form(ui, palette, index, command_backed)
                    });
            });
    }

    /// The snippet edit form for the draft at `index` (an index equal to the
    /// library length is a new, unsaved snippet).
    fn render_edit_form(
        &mut self,
        ui: &mut egui::Ui,
        palette: &Palette,
        index: usize,
        command_backed: bool,
    ) {
        let mut detect_app_clicked = false;
        let mut variable_inserted = false;
        // Basic mode shows trigger, replacement, description and Enabled.
        // `editor_advanced` is the user's choice this session; without one,
        // advanced options open for a snippet that already uses them.
        let advanced_in_use = self
            .draft
            .as_ref()
            .is_some_and(crate::editor::Draft::uses_advanced_fields);
        let show_advanced = match self.experience {
            GuiExperience::Everyday => self.editor_advanced.unwrap_or(advanced_in_use),
            GuiExperience::Advanced | GuiExperience::DeveloperAdmin => {
                self.editor_advanced.unwrap_or(true)
            }
        };
        let mut toggle_advanced = false;
        let daemon_capabilities = self
            .daemon_capabilities
            .clone()
            .filter(|_| !self.control_only_service());
        // The pane itself is the surface: a card inside the pane inside the
        // window added a frame without adding meaning.
        egui::Frame::new()
            .inner_margin(egui::Margin::symmetric(4, 2))
            .show(ui, |ui| {
                let categories = self.categories().to_vec();
                let duplicate_trigger = self.draft.as_ref().is_some_and(|draft| {
                    !draft.trigger.is_empty()
                        && self
                            .search_index
                            .has_trigger_conflict(&draft.trigger, Some(index))
                });
                let trigger_suggestions = self
                    .draft
                    .as_ref()
                    .filter(|_| duplicate_trigger)
                    .map(|draft| {
                        self.search_index
                            .trigger_suggestions(&draft.trigger, Some(index))
                    })
                    .unwrap_or_default();
                let reusable_snippets = self.reusable_snippet_choices();
                let strings = &self.strings;
                let app_detecting = self
                    .app_detection
                    .as_ref()
                    .is_some_and(|task| !task.cancelled.load(Ordering::Acquire));
                let app_detection_busy = self.app_detection.is_some();
                let mut cancel_detection = false;
                let Some(draft) = self.draft.as_mut() else {
                    ui.label(strings.draft_unavailable());
                    return;
                };
                // Two aligned columns so every field starts at
                // the same x whatever the language's label
                // lengths. Rows are laid out in one pass by
                // `form_row` rather than by `egui::Grid`, which
                // sizes rows from the previous frame: wrapped
                // chips and hints overlapped the next row, and
                // one long hint pushed the card past the window.
                let body_font = egui::TextStyle::Body.resolve(ui.style());
                let label_width = [
                    strings.trigger(),
                    strings.aliases(),
                    strings.description(),
                    strings.tags(),
                    strings.category(),
                    strings.app_filter(),
                    strings.matching(),
                    strings.output_file(),
                    strings.replacement(),
                ]
                .iter()
                .map(|label| {
                    ui.painter()
                        .layout_no_wrap(
                            (*label).to_owned(),
                            body_font.clone(),
                            Color32::TRANSPARENT,
                        )
                        .size()
                        .x
                })
                .fold(0.0, f32::max)
                // Labels sit next to their fields: a column sized by its
                // longest label left short labels stranded far from their
                // inputs. Longer labels wrap instead.
                .min(150.0 * body_font.size / 14.5);
                let columns = FormColumns::new(ui, label_width);
                let field_width = columns.field_width;
                let hint = |ui: &mut egui::Ui, text: RichText| {
                    ui.add(egui::Label::new(text).wrap());
                };

                form_row(ui, strings.trigger(), columns, |ui| {
                    ui.add(
                        TextEdit::singleline(&mut draft.trigger)
                            .margin(theme::FIELD_MARGIN)
                            .hint_text(strings.trigger_hint())
                            .font(egui::TextStyle::Monospace)
                            .desired_width(field_width),
                    );
                    if duplicate_trigger {
                        hint(
                            ui,
                            RichText::new(strings.duplicate_trigger()).color(palette.danger),
                        );
                        ui.label(
                            RichText::new(strings.trigger_suggestions())
                                .small()
                                .color(palette.muted),
                        );
                        ui.horizontal_wrapped(|ui| {
                            for suggestion in &trigger_suggestions {
                                if ui.small_button(suggestion).clicked() {
                                    draft.trigger = suggestion.clone();
                                }
                            }
                        });
                    } else {
                        hint(
                            ui,
                            RichText::new(strings.trigger_tip())
                                .small()
                                .color(palette.muted),
                        );
                    }
                });

                // What the snippet types comes right after its trigger;
                // the rest of the form is metadata and matching rules.
                form_row(ui, strings.replacement(), columns, |ui| {
                    if command_backed {
                        hint(
                            ui,
                            RichText::new(strings.command_backed_help())
                                .small()
                                .color(palette.warning),
                        );
                    }
                    if let Some(limit) = daemon_capabilities
                        .as_ref()
                        .and_then(|capabilities| capabilities.injection_max_text_chars)
                    {
                        let count = draft.replacement.chars().count();
                        if limit > 0 && count > limit {
                            let mode = daemon_capabilities
                                .as_ref()
                                .and_then(|capabilities| capabilities.injection_mode)
                                .unwrap_or("active injection");
                            hint(
                                ui,
                                RichText::new(strings.insertion_limit_warning(count, limit, mode))
                                    .small()
                                    .color(palette.warning),
                            );
                        }
                    }
                    ui.add(
                        TextEdit::multiline(&mut draft.replacement)
                            .margin(theme::FIELD_MARGIN)
                            .id(egui::Id::new(REPLACEMENT_EDITOR_SALT))
                            .font(egui::TextStyle::Monospace)
                            .desired_rows(7)
                            .desired_width(field_width),
                    );
                    if show_advanced {
                        egui::CollapsingHeader::new(
                            RichText::new(strings.template_variables()).small(),
                        )
                        .id_salt("template_variables")
                        .show(ui, |ui| {
                            hint(
                                ui,
                                RichText::new(strings.template_help())
                                    .small()
                                    .color(palette.muted),
                            );
                            for (group, variables) in TEMPLATE_VARIABLE_GROUPS {
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(strings.template_variable_group(*group))
                                        .small()
                                        .strong(),
                                );
                                ui.horizontal_wrapped(|ui| {
                                    for variable in *variables {
                                        if theme::secondary_button(ui, palette, variable)
                                            .on_hover_text(
                                                strings.template_variable_description(variable),
                                            )
                                            .clicked()
                                        {
                                            insert_into_replacement_editor(
                                                ui.ctx(),
                                                &mut draft.replacement,
                                                variable,
                                            );
                                            variable_inserted = true;
                                        }
                                    }
                                });
                            }
                            if !reusable_snippets.is_empty()
                                || !self.reusable_snippet_filter.trim().is_empty()
                            {
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(strings.reusable_snippets()).small().strong(),
                                );
                                ui.add(
                                    TextEdit::singleline(&mut self.reusable_snippet_filter)
                                        .hint_text(strings.reusable_snippet_search_hint())
                                        .desired_width(field_width),
                                );
                                if reusable_snippets.is_empty() {
                                    ui.label(
                                        RichText::new(strings.no_reusable_snippet_matches())
                                            .small()
                                            .color(palette.muted),
                                    );
                                } else {
                                    ui.horizontal_wrapped(|ui| {
                                        for (trigger, description) in &reusable_snippets {
                                            let variable = format!("{{{{snippet:{trigger}}}}}");
                                            if theme::secondary_button(ui, palette, &variable)
                                                .on_hover_text(if description.is_empty() {
                                                    strings.reusable_snippet_tooltip(trigger)
                                                } else {
                                                    strings.reusable_snippet_description(
                                                        trigger,
                                                        description,
                                                    )
                                                })
                                                .clicked()
                                            {
                                                insert_into_replacement_editor(
                                                    ui.ctx(),
                                                    &mut draft.replacement,
                                                    &variable,
                                                );
                                                variable_inserted = true;
                                            }
                                        }
                                    });
                                }
                            }
                        });
                    }
                });

                form_row(ui, strings.description(), columns, |ui| {
                    ui.add(
                        TextEdit::singleline(&mut draft.description)
                            .margin(theme::FIELD_MARGIN)
                            .hint_text(strings.description_hint())
                            .desired_width(field_width),
                    );
                });

                form_row(ui, "", columns.with_label_offset(0.0), |ui| {
                    ui.checkbox(&mut draft.enabled, strings.enabled());
                });

                // Everything below is for advanced use. It opens on its own
                // for a snippet that already uses any of it.
                ui.add_space(4.0);
                let header = if advanced_in_use && !show_advanced {
                    strings.advanced_options_in_use()
                } else {
                    strings.advanced_options()
                };
                let arrow = if show_advanced { "⏷" } else { "⏵" };
                if ui
                    .add(
                        egui::Button::new(RichText::new(format!("{arrow}  {header}")).strong())
                            .frame(false),
                    )
                    .clicked()
                {
                    toggle_advanced = true;
                }
                if show_advanced {
                    form_row(ui, strings.aliases(), columns, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            theme::token_editor(
                                ui,
                                palette,
                                &mut draft.aliases,
                                &mut draft.pending_alias,
                                theme::TokenEditorText {
                                    add_hint: strings.add_alias(),
                                    remove_hint: strings.remove_alias(),
                                },
                                160.0,
                            );
                        });
                    });

                    form_row(ui, strings.tags(), columns, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            theme::token_editor(
                                ui,
                                palette,
                                &mut draft.tags,
                                &mut draft.pending_tag,
                                theme::TokenEditorText {
                                    add_hint: strings.add_tag(),
                                    remove_hint: strings.remove_tag(),
                                },
                                160.0,
                            );
                        });
                    });

                    form_row(ui, strings.category(), columns, |ui| {
                        // Right to left so the text field takes exactly the
                        // width the picker leaves; the shared top and padding
                        // give both the same height.
                        ui.allocate_ui_with_layout(
                            egui::vec2(field_width, 0.0),
                            egui::Layout::right_to_left(egui::Align::Min),
                            |ui| {
                                ui.spacing_mut().button_padding.y =
                                    f32::from(theme::FIELD_MARGIN.top);
                                if !categories.is_empty() {
                                    ui.menu_button(format!("{}  ⏷", strings.existing()), |ui| {
                                        for category in categories {
                                            if ui
                                                .selectable_label(
                                                    draft.category == category,
                                                    &category,
                                                )
                                                .clicked()
                                            {
                                                draft.category = category.clone();
                                                ui.close();
                                            }
                                        }
                                    });
                                }
                                ui.add(
                                    TextEdit::singleline(&mut draft.category)
                                        .margin(theme::FIELD_MARGIN)
                                        .hint_text(strings.category_hint())
                                        .desired_width(ui.available_width().max(120.0)),
                                );
                            },
                        );
                    });

                    form_row(ui, strings.snippet_group(), columns, |ui| {
                        ui.add(
                            TextEdit::singleline(&mut draft.group)
                                .margin(theme::FIELD_MARGIN)
                                .hint_text(strings.snippet_group_hint())
                                .desired_width(field_width),
                        );
                    });

                    form_row(ui, strings.formatted_html(), columns, |ui| {
                        ui.vertical(|ui| {
                            ui.add(
                                TextEdit::multiline(&mut draft.html)
                                    .margin(theme::FIELD_MARGIN)
                                    .hint_text(strings.formatted_html_hint())
                                    .desired_rows(2)
                                    .desired_width(field_width),
                            )
                            .on_hover_text(strings.formatted_html_tooltip());
                            if !draft.html.trim().is_empty()
                                && ui.button(strings.formatted_html_remove()).clicked()
                            {
                                draft.html.clear();
                            }
                        });
                    });

                    form_row(ui, strings.output_file(), columns, |ui| {
                        ui.add(
                            TextEdit::singleline(&mut draft.output_file)
                                .margin(theme::FIELD_MARGIN)
                                .hint_text(strings.output_file_hint())
                                .desired_width(field_width),
                        )
                        .on_hover_text(strings.output_file_tooltip());
                        let mut generate_only =
                            draft.delivery == wayexpand_core::ExpansionDelivery::GenerateOnly;
                        if ui
                            .checkbox(&mut generate_only, strings.generate_only())
                            .on_hover_text(strings.generate_only_hint())
                            .changed()
                        {
                            draft.delivery = if generate_only {
                                wayexpand_core::ExpansionDelivery::GenerateOnly
                            } else {
                                wayexpand_core::ExpansionDelivery::Insert
                            };
                        }
                        if generate_only {
                            hint(
                                ui,
                                RichText::new(strings.generate_only_hint())
                                    .small()
                                    .color(palette.muted),
                            );
                        }
                    });

                    form_row(ui, strings.app_filter(), columns, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            theme::token_editor(
                                ui,
                                palette,
                                &mut draft.app_filter,
                                &mut draft.pending_app,
                                theme::TokenEditorText {
                                    add_hint: strings.add_app(),
                                    remove_hint: strings.remove_app(),
                                },
                                180.0,
                            );
                            if app_detecting {
                                ui.spinner();
                                ui.label(strings.detecting_app())
                                    .on_hover_text(strings.detect_app_tooltip());
                                if ui.small_button(strings.cancel()).clicked() {
                                    // The spawned thread is not joined/cancelled --
                                    // it may itself be stuck in a hung D-Bus call --
                                    // just stop waiting on it and discard whatever
                                    // it eventually sends.
                                    cancel_detection = true;
                                }
                            } else if app_detection_busy {
                                ui.spinner();
                                ui.label(strings.stopping_app_detection())
                                    .on_hover_text(strings.detect_app_tooltip());
                            } else if ui
                                .button(strings.detect_app())
                                .on_hover_text(strings.detect_app_tooltip())
                                .clicked()
                            {
                                detect_app_clicked = true;
                            }
                        });
                        hint(
                            ui,
                            RichText::new(if draft.app_filter.is_empty() {
                                strings.app_filter_help()
                            } else {
                                strings.window_tracking_warning()
                            })
                            .small()
                            .color(palette.muted),
                        );
                        ui.collapsing(strings.app_filter_advanced(), |ui| {
                            ui.label(
                                RichText::new(strings.app_filter_advanced_help())
                                    .small()
                                    .color(palette.muted),
                            );
                        });
                    });

                    form_row(
                        ui,
                        strings.matching(),
                        columns.with_label_offset(0.0),
                        |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.radio_value(
                                    &mut draft.match_mode,
                                    MatchMode::Immediate,
                                    strings.immediate(),
                                );
                                ui.radio_value(
                                    &mut draft.match_mode,
                                    MatchMode::WordBoundary,
                                    strings.word_boundary(),
                                );
                                ui.radio_value(
                                    &mut draft.match_mode,
                                    MatchMode::Regex,
                                    strings.regex_mode(),
                                )
                                .on_hover_text(strings.regex_mode_tooltip());
                                ui.separator();
                                ui.checkbox(&mut draft.propagate_case, strings.propagate_case())
                                    .on_hover_text(strings.propagate_case_tooltip());
                            });
                        },
                    );
                }
                if cancel_detection {
                    if let Some(task) = self.app_detection.as_mut() {
                        task.cancelled.store(true, Ordering::Release);
                    }
                }
            });
        self.handle_app_detection(ui, detect_app_clicked, AppDetectionPurpose::SnippetFilter);
        if variable_inserted {
            self.invalidate_preview();
        }
        if toggle_advanced {
            self.editor_advanced = Some(!show_advanced);
        }
        if show_advanced {
            // An optional helper for the replacement above, so it follows the
            // details card instead of pushing the snippet's own fields down.
            ui.add_space(8.0);
            ui.collapsing(self.strings.form_builder_title(), |ui| {
                self.render_form_field_builder(ui, palette);
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(self.strings.preview_app());
                let app_changed = ui
                    .add(
                        TextEdit::singleline(&mut self.preview_app)
                            .margin(theme::FIELD_MARGIN)
                            .hint_text(self.strings.preview_app_hint())
                            .desired_width(300.0),
                    )
                    .changed();
                if app_changed {
                    // An app-filter preview is evidence only for the app
                    // context that was tested. Do not carry it across edits.
                    self.playground.invalidate();
                }
            });
            ui.add_space(4.0);
            self.render_command_editor(ui, palette);
        }
        // Save and Delete are a pinned action bar under this
        // scroll area (`render_editor_actions`): with a long
        // replacement open they used to scroll out of reach,
        // so the primary action of the window depended on
        // where the user happened to be scrolled to.
        // The Matcher preview below the editor is the simple preview; this
        // route-level insertion plan is for advanced use.
        if show_advanced {
            self.render_preview_section(ui, palette);
        }
        // The status line is a persistent bottom panel
        // (`render_status_bar`) rather than the tail of this
        // scroll area: a message about a failed save was
        // previously only visible after scrolling down to it.
        ui.add_space(4.0);
    }

    fn render_form_field_builder(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        theme::card(ui, palette, |ui| {
            ui.horizontal(|ui| {
                ui.label(self.strings.form_builder_name());
                ui.add(
                    TextEdit::singleline(&mut self.form_field_name)
                        .margin(theme::FIELD_MARGIN)
                        .desired_width(110.0)
                        .hint_text("incident_id"),
                );
                ui.checkbox(
                    &mut self.form_field_required,
                    self.strings.form_builder_required(),
                );
            });
            ui.horizontal(|ui| {
                ui.label(self.strings.form_builder_default());
                ui.add(
                    TextEdit::singleline(&mut self.form_field_default)
                        .margin(theme::FIELD_MARGIN)
                        .desired_width(180.0)
                        .hint_text(self.strings.form_builder_default_hint()),
                );
                ui.label(self.strings.form_builder_choices());
                ui.add(
                    TextEdit::singleline(&mut self.form_field_options)
                        .margin(theme::FIELD_MARGIN)
                        .desired_width(180.0)
                        .hint_text("Low,Medium,High"),
                );
            });
            ui.horizontal_wrapped(|ui| {
                for (label, kind) in [
                    (self.strings.form_builder_text(), FormBuilderKind::Text),
                    (self.strings.form_builder_choice(), FormBuilderKind::Choice),
                    (self.strings.form_builder_date(), FormBuilderKind::Date),
                ] {
                    if theme::secondary_button(ui, palette, label).clicked() {
                        match build_form_field_marker(
                            &self.form_field_name,
                            &self.form_field_default,
                            &self.form_field_options,
                            self.form_field_required,
                            kind,
                        ) {
                            Ok(marker) => {
                                if let Some(draft) = self.draft.as_mut() {
                                    insert_into_replacement_editor(
                                        ui.ctx(),
                                        &mut draft.replacement,
                                        &marker,
                                    );
                                    self.preview_revision = self.preview_revision.wrapping_add(1);
                                    self.preview_cache = None;
                                    self.playground.invalidate();
                                }
                            }
                            Err(error) => {
                                self.status = Status::error(self.strings.form_field_error(error));
                            }
                        }
                    }
                }
            });
            ui.label(
                RichText::new(self.strings.form_builder_help())
                    .small()
                    .color(palette.muted),
            );
        });
    }

    /// Start app-ID detection when requested and apply a finished detection.
    pub(crate) fn handle_app_detection(
        &mut self,
        ui: &mut egui::Ui,
        detect_app_clicked: bool,
        purpose: AppDetectionPurpose,
    ) {
        if detect_app_clicked && self.app_detection.is_none() {
            // Run entirely off the UI thread. Tracker setup has
            // bounded D-Bus calls and a total readiness deadline,
            // but a slow session bus can still consume several
            // seconds. The receiver is polled below on every frame.
            use wayexpand_backend_cosmic_window::CosmicWindowTracker;
            use wayexpand_backend_gnome_window::GnomeWindowTracker;
            use wayexpand_backend_ipc_window::{
                HyprlandWindowTracker, NiriWindowTracker, SwayWindowTracker,
            };
            use wayexpand_backend_kwin_window::KwinWindowTracker;
            use wayexpand_backend_selection::WindowTrackerKind;
            use wayexpand_backend_toplevel_window::ToplevelWindowTracker;
            use wayexpand_backend_x11::X11WindowTracker;
            use wayexpand_core::WindowTracker;
            fn detect_with<T: WindowTracker>(
                tracker: Result<T, impl std::fmt::Display>,
                cancelled: &AtomicBool,
                raw_capture_scope_safe: bool,
            ) -> AppDetection {
                match tracker {
                    Ok(mut tracker) => {
                        if cancelled.load(Ordering::Acquire) {
                            return AppDetection::Unavailable;
                        }
                        // The editor itself is focused when the button
                        // is clicked; wait for the user to click the app
                        // the snippet is for.
                        crate::dialogs::wait_for_other_app(
                            crate::dialogs::APP_DETECTION_WINDOW,
                            cancelled,
                            |wait| {
                                let update = tracker.next_window_timeout(wait)?;
                                Ok((update, tracker.identity_source()))
                            },
                            raw_capture_scope_safe,
                        )
                    }
                    Err(_) => AppDetection::Unavailable,
                }
            }
            let (sender, receiver) = mpsc::channel();
            let cancelled = Arc::new(AtomicBool::new(false));
            let worker_cancel = Arc::clone(&cancelled);
            self.app_detection = Some(AppDetectionTask {
                receiver,
                cancelled,
                purpose,
            });
            let spawned = thread::Builder::new()
                .name("wayexpand-app-detection".into())
                .spawn(move || {
                    // KWin on Plasma, the WayExpand extension on GNOME, the
                    // compositor's IPC socket on Sway, Hyprland and niri, and
                    // COSMIC's toplevel protocols on COSMIC, and the wlr
                    // foreign-toplevel protocol on labwc.
                    let kind = WindowTrackerKind::for_session();
                    let raw_capture_scope_safe =
                        kind.is_some_and(raw_capture_scope_tracker_is_trustworthy);
                    let detection = match kind {
                        Some(WindowTrackerKind::Kwin) => detect_with(
                            KwinWindowTracker::new_cancellable(Some(&worker_cancel)),
                            &worker_cancel,
                            raw_capture_scope_safe,
                        ),
                        Some(WindowTrackerKind::GnomeShell) => detect_with(
                            GnomeWindowTracker::new_cancellable(Some(&worker_cancel)),
                            &worker_cancel,
                            raw_capture_scope_safe,
                        ),
                        Some(WindowTrackerKind::Sway) => detect_with(
                            SwayWindowTracker::new_cancellable(Some(&worker_cancel)),
                            &worker_cancel,
                            raw_capture_scope_safe,
                        ),
                        Some(WindowTrackerKind::Hyprland) => detect_with(
                            HyprlandWindowTracker::new_cancellable(Some(&worker_cancel)),
                            &worker_cancel,
                            raw_capture_scope_safe,
                        ),
                        Some(WindowTrackerKind::X11) => detect_with(
                            X11WindowTracker::new_cancellable(Some(&worker_cancel)),
                            &worker_cancel,
                            raw_capture_scope_safe,
                        ),
                        Some(WindowTrackerKind::WlrToplevel) => detect_with(
                            ToplevelWindowTracker::new_cancellable(Some(&worker_cancel)),
                            &worker_cancel,
                            raw_capture_scope_safe,
                        ),
                        Some(WindowTrackerKind::Niri) => detect_with(
                            NiriWindowTracker::new_cancellable(Some(&worker_cancel)),
                            &worker_cancel,
                            raw_capture_scope_safe,
                        ),
                        Some(WindowTrackerKind::Cosmic) => detect_with(
                            CosmicWindowTracker::new_cancellable_with_titles(
                                Some(&worker_cancel),
                                false,
                            ),
                            &worker_cancel,
                            raw_capture_scope_safe,
                        ),
                        None => AppDetection::Unavailable,
                    };
                    // The GUI may have given up waiting (Cancel, or the
                    // window closed) by the time this send happens; that is
                    // not an error, there is simply nothing left to notify.
                    let _ = sender.send(detection);
                });
            if let Err(error) = spawned {
                self.app_detection = None;
                self.status = Status::error(format!("Could not start app detection: {error}"));
            }
        }
        let detection_cancelled = self
            .app_detection
            .as_ref()
            .is_some_and(|task| task.cancelled.load(Ordering::Acquire));
        let detection_purpose = self
            .app_detection
            .as_ref()
            .map(|task| task.purpose)
            .unwrap_or(purpose);
        let detection_result = self
            .app_detection
            .as_ref()
            .map(|task| task.receiver.try_recv());
        if let Some(detection_result) = detection_result {
            match detection_result {
                Ok(AppDetection::Found {
                    window,
                    identity_source,
                    raw_capture_scope_safe,
                }) => {
                    self.app_detection = None;
                    if !detection_cancelled {
                        match detection_purpose {
                            AppDetectionPurpose::SnippetFilter => {
                                let value = window.app_id.or(window.title).unwrap_or_default();
                                if value.is_empty() {
                                    self.status =
                                        Status::warning(self.strings.status_window_unidentified());
                                } else {
                                    if let Some(draft) = self.draft.as_mut() {
                                        if !draft.app_filter.contains(&value) {
                                            draft.app_filter.push(value.clone());
                                            self.invalidate_preview();
                                            self.playground.invalidate();
                                        }
                                    }
                                    self.status = Status::success(
                                        self.strings.status_app_filter_added(&value),
                                    );
                                }
                            }
                            AppDetectionPurpose::RawCaptureApps => {
                                let filter = detected_raw_capture_app_filter(
                                    &window,
                                    identity_source,
                                    raw_capture_scope_safe,
                                );
                                if let Some(filter) = filter {
                                    let mut filters = self
                                        .settings_raw_capture_apps
                                        .lines()
                                        .map(str::trim)
                                        .filter(|entry| !entry.is_empty())
                                        .map(str::to_owned)
                                        .collect::<Vec<_>>();
                                    if !filters.contains(&filter) {
                                        filters.push(filter.clone());
                                    }
                                    self.settings_raw_capture_apps = filters.join("\n");
                                    self.settings_raw_capture_apps_inherit = false;
                                    self.status = Status::success(
                                        self.strings.status_app_filter_added(&filter),
                                    );
                                } else {
                                    self.status =
                                        Status::warning(self.strings.status_capture_app_not_safe());
                                }
                            }
                        }
                    }
                }
                Ok(AppDetection::Unavailable) => {
                    self.app_detection = None;
                    if !detection_cancelled {
                        self.status = Status::warning(self.strings.status_detection_unavailable());
                    }
                }
                Ok(AppDetection::TimedOut) => {
                    self.app_detection = None;
                    if !detection_cancelled {
                        self.status = Status::warning(self.strings.status_detection_timed_out());
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {
                    // Still waiting: request another repaint soon so
                    // this gets polled promptly instead of only on the
                    // next user-driven event, without busy-looping.
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    // The sender was dropped without sending, which
                    // should not happen (the spawned thread always
                    // sends before exiting) -- treat it the same as an
                    // explicit Unavailable rather than waiting forever.
                    self.app_detection = None;
                    if !detection_cancelled {
                        self.status = Status::error(self.strings.status_detection_failed());
                    }
                }
            }
        }
    }

    /// Pinned under the editor (above Save) so the one thing that proves the
    /// library works is always in view, not below the snippet form.
    pub(crate) fn render_try_live_panel(&mut self, root: &mut egui::Ui, palette: &Palette) {
        if self.config.expansion.is_empty() && self.draft.is_none() {
            return;
        }
        egui::Panel::bottom("try_live")
            .show_separator_line(true)
            .frame(
                egui::Frame::new()
                    .fill(palette.background)
                    .inner_margin(egui::Margin::symmetric(22, 10))
                    .stroke(egui::Stroke::NONE),
            )
            .show(root, |ui| self.render_try_live(ui, palette));
    }

    /// "Matcher preview": exercise core matching and template rendering in
    /// an in-process field. This is not a desktop integration test.
    pub(crate) fn render_try_live(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        let backend = runtime::status_field(&self.daemon_status, "backend")
            .unwrap_or_else(|| "unknown".into());
        egui::Frame::new()
            .fill(theme::tint(palette.accent, 18))
            .stroke(egui::Stroke::new(1.0, theme::tint(palette.accent, 110)))
            .corner_radius(egui::CornerRadius::same(10))
            .inner_margin(egui::Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let arrow = if self.try_live_open { "⏷" } else { "⏵" };
                    let toggle = ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!(
                                    "{arrow}  {}",
                                    self.strings.try_live_title()
                                ))
                                .strong()
                                .color(palette.accent),
                            )
                            .frame(false),
                        )
                        .on_hover_text(self.strings.try_live_help());
                    if toggle.clicked() {
                        self.try_live_open = !self.try_live_open;
                    }
                    if self.playground.expansions > 0 {
                        theme::pill(
                            ui,
                            self.strings.try_live_stats(
                                self.playground.expansions,
                                self.playground.keystrokes_saved,
                            ),
                            palette.muted,
                            theme::tint(palette.muted, 34),
                        );
                    }
                    if self.try_live_open && self.draft_is_dirty() {
                        ui.label(
                            RichText::new(self.strings.try_live_draft())
                                .small()
                                .color(palette.warning),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.try_live_open
                            && !self.playground.text.is_empty()
                            && ui.small_button(self.strings.clear()).clicked()
                        {
                            self.playground.clear();
                        }
                        // Once something has expanded, the stats say it all.
                        if self.try_live_open && self.playground.expansions == 0 {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(self.strings.try_live_short())
                                        .small()
                                        .color(palette.muted),
                                )
                                .truncate(),
                            )
                            .on_hover_text(self.strings.try_live_help());
                        }
                    });
                });
                if !self.try_live_open {
                    return;
                }
                ui.add_space(4.0);
                if self.playground.form_detected {
                    ui.label(
                        RichText::new(self.strings.try_live_form_detected())
                            .small()
                            .color(palette.warning),
                    );
                }
                let id = egui::Id::new("try_live_field");
                let output = TextEdit::multiline(&mut self.playground.text)
                    .id(id)
                    .margin(theme::FIELD_MARGIN)
                    .hint_text(self.strings.try_live_hint())
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .show(ui);
                ui.label(
                    RichText::new(self.strings.try_live_delivery_notice())
                        .small()
                        .color(palette.muted),
                );
                if self.playground.expansions > 0 {
                    ui.label(
                        RichText::new(self.strings.try_live_cumulative_notice())
                            .small()
                            .color(palette.muted),
                    );
                }
                if output.response.response.changed() {
                    let text = self.playground.text.clone();
                    let caret_at_end = output
                        .cursor_range
                        .is_none_or(|range| range.primary.index.0 == text.chars().count());
                    let candidate = self
                        .playground
                        .needs_engine()
                        .then(|| self.playground_config());
                    let edit_result = match candidate {
                        Some(Err(error)) => {
                            self.playground.config_error = Some(error);
                            None
                        }
                        Some(Ok(config)) => {
                            self.playground.config_error = None;
                            self.playground.edit(
                                &config,
                                &self.preview_app,
                                &backend,
                                &text,
                                caret_at_end,
                            )
                        }
                        None => self.playground.edit(
                            &self.config,
                            &self.preview_app,
                            &backend,
                            &text,
                            caret_at_end,
                        ),
                    };
                    if let Some(rewrite) = edit_result {
                        let caret = rewrite
                            .caret
                            .unwrap_or_else(|| rewrite.text.chars().count());
                        self.playground.text = rewrite.text;
                        let mut state = output.state;
                        state
                            .cursor
                            .set_char_range(Some(egui::text::CCursorRange::one(
                                egui::text::CCursor::new(caret),
                            )));
                        state.store(ui.ctx(), id);
                    }
                }
                if let Some(error) = self.playground.config_error.as_ref() {
                    ui.colored_label(palette.danger, self.strings.template_error(error));
                }
                if let Some(explanation) = self.playground.explanation.as_ref() {
                    ui.collapsing(
                        self.strings.match_explanation(explanation.would_expand()),
                        |ui| {
                            for check in &explanation.checks {
                                let color = match check.status {
                                    wayexpand_core::CheckStatus::Pass => palette.success,
                                    wayexpand_core::CheckStatus::Fail => palette.danger,
                                    wayexpand_core::CheckStatus::Warn => palette.warning,
                                    wayexpand_core::CheckStatus::Info => palette.muted,
                                };
                                ui.horizontal_wrapped(|ui| {
                                    ui.colored_label(color, check.name);
                                    ui.label(RichText::new(&check.detail).small());
                                });
                            }
                        },
                    );
                }
            });
    }

    /// The editor's pinned action bar. It is a panel rather than the last
    /// row of the editor's scroll area so the primary action stays on screen
    /// however far the snippet's replacement text scrolls.
    pub(crate) fn render_editor_actions(&mut self, root: &mut egui::Ui, palette: &Palette) {
        // The first-run guide owns this workspace until the user continues.
        // Keep ordinary editing actions (especially Delete for the harmless
        // tutorial snippet) out of that flow, and give the guide more room.
        if self.onboarding_visible && !self.new_draft {
            return;
        }
        if self.selected_index().is_none() && !self.new_draft {
            return;
        }
        egui::Panel::bottom("editor_actions")
            // Without the rule the editor's content scrolls flush against the
            // buttons and the bar stops reading as a fixed surface.
            .show_separator_line(true)
            .frame(
                egui::Frame::new()
                    .fill(palette.surface)
                    .inner_margin(egui::Margin::symmetric(22, 10))
                    .stroke(egui::Stroke::NONE),
            )
            .show(root, |ui| {
                // Delete sits apart from Save, on the far side and as a quiet
                // text button, so the primary and the destructive action are
                // never one slip apart.
                ui.horizontal(|ui| {
                    let dirty = self.draft_is_dirty();
                    if !self.new_draft
                        && theme::quiet_danger_button(ui, palette, self.strings.delete()).clicked()
                    {
                        self.request_action(PendingAction::Delete);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled_ui(dirty, |ui| {
                                theme::primary_button(ui, palette, self.strings.save_changes())
                            })
                            .inner
                            .on_hover_text(self.strings.save_tooltip())
                            .on_disabled_hover_text(self.strings.no_changes_to_save())
                            .clicked()
                        {
                            self.save_selected();
                        }
                        if (self.new_draft || dirty)
                            && theme::secondary_button(ui, palette, self.strings.cancel()).clicked()
                        {
                            if self.new_draft {
                                self.abandon_new_draft();
                            } else {
                                self.discard_draft_changes();
                            }
                            self.status = Status::info(self.strings.ready());
                        }
                        if dirty {
                            theme::pill(
                                ui,
                                self.strings.unsaved_changes(),
                                palette.warning,
                                theme::tint(palette.warning, 38),
                            );
                        }
                    });
                });
            });
    }
}

#[derive(Clone, Copy)]
enum FormBuilderKind {
    Text,
    Choice,
    Date,
}

/// Why a form field marker could not be built; shown in the interface
/// language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FormFieldError {
    InvalidName,
    UnsafeDefault,
    InvalidChoices,
    DefaultNotAChoice,
}

fn build_form_field_marker(
    name: &str,
    default: &str,
    choice_source: &str,
    required: bool,
    kind: FormBuilderKind,
) -> Result<String, FormFieldError> {
    let name = name.trim();
    let mut bytes = name.bytes();
    if !bytes.next().is_some_and(|byte| byte.is_ascii_lowercase())
        || !bytes.all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        || name.len() > 64
    {
        return Err(FormFieldError::InvalidName);
    }
    let safe_component = |value: &str| {
        !value.chars().any(char::is_control)
            && !value.contains("}}")
            && !value.contains('|')
            && value.chars().count() <= 4096
    };
    if !safe_component(default) {
        return Err(FormFieldError::UnsafeDefault);
    }
    let required_suffix = if required { "|required" } else { "" };
    let marker = match kind {
        FormBuilderKind::Text => {
            let default = if default.is_empty() {
                String::new()
            } else {
                format!("={default}")
            };
            format!("{{{{field:{name}{default}{required_suffix}}}}}")
        }
        FormBuilderKind::Choice => {
            let options = choice_source
                .split(',')
                .map(str::trim)
                .filter(|option| !option.is_empty())
                .collect::<Vec<_>>();
            if !(2..=32).contains(&options.len())
                || options.iter().any(|option| {
                    !safe_component(option)
                        || option.contains(';')
                        || option.contains('=')
                        || option.chars().count() > 256
                })
            {
                return Err(FormFieldError::InvalidChoices);
            }
            let selected_default = if default.trim().is_empty() {
                options[0]
            } else {
                default.trim()
            };
            if !options.contains(&selected_default) {
                return Err(FormFieldError::DefaultNotAChoice);
            }
            format!(
                "{{{{choice:{name}={};default={selected_default}{}}}}}",
                options.join("|"),
                if required { ";required" } else { "" }
            )
        }
        FormBuilderKind::Date => {
            format!("{{{{datefield:{name}=today{required_suffix}}}}}")
        }
    };
    Ok(marker)
}

#[cfg(test)]
mod form_builder_tests {
    use super::{build_form_field_marker, FormBuilderKind};
    use wayexpand_core::{form_fields, FormFieldKind};

    #[test]
    fn form_builder_creates_markers_accepted_by_the_shared_template_parser() {
        let text = build_form_field_marker(
            "hostname",
            "node-01",
            "Low,Medium,High",
            true,
            FormBuilderKind::Text,
        )
        .unwrap();
        let choice = build_form_field_marker(
            "severity",
            "High",
            "Low,Medium,High",
            true,
            FormBuilderKind::Choice,
        )
        .unwrap();
        let date = build_form_field_marker(
            "reported_at",
            "",
            "Low,Medium,High",
            false,
            FormBuilderKind::Date,
        )
        .unwrap();

        let fields = form_fields(&format!("{text} {choice} {date}")).unwrap();
        assert_eq!(fields.len(), 3);
        assert_eq!(fields[0].key, "field:hostname");
        assert!(fields[0].required);
        assert_eq!(
            fields[0].kind,
            FormFieldKind::Text {
                default: "node-01".into()
            }
        );
        assert_eq!(fields[1].key, "choice:severity");
        assert!(fields[1].required);
        assert_eq!(fields[2].key, "date:reported_at");
        assert!(!fields[2].required);
    }

    #[test]
    fn form_builder_rejects_invalid_names_defaults_and_choice_schemas() {
        for name in ["", "1field", "field-name", "name}} {{command:x}}"] {
            assert!(
                build_form_field_marker(name, "", "Low,High", true, FormBuilderKind::Text,)
                    .is_err()
            );
        }
        assert!(build_form_field_marker(
            "summary",
            "unsafe|marker",
            "Low,High",
            true,
            FormBuilderKind::Text,
        )
        .is_err());
        assert!(build_form_field_marker(
            "severity",
            "Urgent",
            "Low,High",
            true,
            FormBuilderKind::Choice,
        )
        .is_err());
        assert!(build_form_field_marker(
            "severity",
            "Low",
            "Low;required,High",
            true,
            FormBuilderKind::Choice,
        )
        .is_err());
    }
}

#[cfg(test)]
mod raw_capture_detection_tests {
    use super::{detected_raw_capture_app_filter, raw_capture_scope_tracker_is_trustworthy};
    use wayexpand_backend_selection::WindowTrackerKind as Tracker;
    use wayexpand_core::{WindowContext, WindowIdentitySource as Identity};

    fn window(app_id: Option<&str>, title: Option<&str>) -> WindowContext {
        WindowContext {
            app_id: app_id.map(str::to_owned),
            title: title.map(str::to_owned),
            instance_id: Some("window-1".into()),
        }
    }

    #[test]
    fn raw_scope_detection_uses_only_stable_ids_from_keyboard_focus_trackers() {
        let browser = window(Some("org.mozilla.firefox"), Some("Browser"));
        assert_eq!(
            detected_raw_capture_app_filter(&browser, Identity::DesktopFileName, true).as_deref(),
            Some("app_id_exact:org.mozilla.firefox")
        );
        assert_eq!(
            detected_raw_capture_app_filter(
                &browser,
                Identity::ToplevelMayNotOwnKeyboardFocus,
                true,
            ),
            None
        );
        assert_eq!(
            detected_raw_capture_app_filter(&browser, Identity::DesktopFileName, false),
            None
        );
        assert_eq!(
            detected_raw_capture_app_filter(
                &window(None, Some("Browser")),
                Identity::DesktopFileName,
                true,
            ),
            None
        );
        assert_eq!(
            detected_raw_capture_app_filter(
                &window(Some("process-executable:/usr/bin/firefox"), None),
                Identity::ProcessExecutable,
                true,
            ),
            None
        );
    }

    #[test]
    fn launcher_ambiguous_trackers_are_not_used_to_expand_raw_capture_scope() {
        assert!(!raw_capture_scope_tracker_is_trustworthy(Tracker::Cosmic));
        assert!(!raw_capture_scope_tracker_is_trustworthy(
            Tracker::WlrToplevel
        ));
        for tracker in [
            Tracker::Kwin,
            Tracker::Sway,
            Tracker::Hyprland,
            Tracker::Niri,
            Tracker::X11,
        ] {
            assert!(raw_capture_scope_tracker_is_trustworthy(tracker));
        }
    }
}

/// Column geometry shared by the rows of the snippet form.
#[derive(Clone, Copy)]
pub(crate) struct FormColumns {
    label_width: f32,
    field_width: f32,
    /// Space above a label so its text lines up with the text inside the
    /// (padded) field beside it.
    label_offset: f32,
}

impl FormColumns {
    const GAP: f32 = 4.0;

    fn new(ui: &egui::Ui, label_width: f32) -> Self {
        let spacing = ui.spacing().item_spacing.x;
        Self {
            label_width,
            field_width: (ui.available_width() - label_width - spacing - Self::GAP).max(160.0),
            label_offset: f32::from(theme::FIELD_MARGIN.top),
        }
    }

    fn with_label_offset(self, label_offset: f32) -> Self {
        Self {
            label_offset,
            ..self
        }
    }
}

/// One label/field row of the snippet form. The field column is a bounded
/// vertical layout, so its content wraps inside the card and the row grows to
/// fit it in the same frame.
pub(crate) fn form_row(
    ui: &mut egui::Ui,
    label: &str,
    columns: FormColumns,
    add_field: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(columns.label_width, 0.0),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_min_width(columns.label_width);
                ui.add_space(columns.label_offset);
                ui.label(label);
            },
        );
        ui.add_space(FormColumns::GAP);
        ui.vertical(|ui| {
            ui.set_max_width(columns.field_width);
            add_field(ui);
        });
    });
}

/// Insert `text` at the replacement editor's caret (replacing any selection)
/// and leave the caret after it, so inserting `{{cursor}}` lands where the
/// user was typing rather than at the end of the snippet. Falls back to
/// appending when the editor has no remembered caret yet.
pub(crate) fn insert_into_replacement_editor(
    ctx: &egui::Context,
    replacement: &mut String,
    text: &str,
) {
    let id = egui::Id::new(REPLACEMENT_EDITOR_SALT);
    let mut state = egui::text_edit::TextEditState::load(ctx, id);
    let selection = state
        .as_ref()
        .and_then(|state| state.cursor.char_range())
        .map(|range| {
            let range = range.as_sorted_char_range();
            range.start.0..range.end.0
        });
    let caret = insert_at_char_range(replacement, selection, text);
    if let Some(state) = state.as_mut() {
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::one(
                egui::text::CCursor::new(caret),
            )));
    }
    if let Some(state) = state {
        state.store(ctx, id);
    }
    ctx.memory_mut(|memory| memory.request_focus(id));
}

/// Replace the characters in `selection` (a char-index range, clamped to the
/// text) with `insert`, or append when there is no selection. Returns the
/// char index just after the inserted text.
pub(crate) fn insert_at_char_range(
    text: &mut String,
    selection: Option<std::ops::Range<usize>>,
    insert: &str,
) -> usize {
    let length = text.chars().count();
    let range = selection.unwrap_or(length..length);
    let start = range.start.min(length);
    let end = range.end.clamp(start, length);
    let byte_at = |text: &str, index: usize| {
        text.char_indices()
            .nth(index)
            .map_or(text.len(), |(byte, _)| byte)
    };
    let (start_byte, end_byte) = (byte_at(text, start), byte_at(text, end));
    text.replace_range(start_byte..end_byte, insert);
    start + insert.chars().count()
}
