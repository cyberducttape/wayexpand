use crate::*;

#[cfg(test)]
pub(crate) fn estimated_key_event_latency_ms(chars: usize, chars_per_second: u32) -> Option<u128> {
    (chars_per_second > 0).then(|| (chars as u128 * 1_000).div_ceil(chars_per_second as u128))
}

impl GuiApp {
    pub(crate) fn preview_export_class(&mut self) -> Option<wayexpand_core::ClipboardContentClass> {
        if self.preview_library_revision != self.config_revision {
            self.preview_library_snippets = self.config.includable_snippets();
            self.preview_library_revision = self.config_revision.clone();
        }
        let draft = self.draft.as_ref()?;
        if let Some((library_revision, revision, replacement, command_backed, class)) =
            &self.preview_class_cache
        {
            if library_revision == &self.preview_library_revision
                && *revision == self.preview_revision
                && replacement == &draft.replacement
                && *command_backed == draft.command_enabled
            {
                return Some(*class);
            }
        }
        let class = wayexpand_core::classify_clipboard_content(
            &draft.replacement,
            &self.preview_library_snippets,
            draft.command_enabled,
        );
        self.preview_class_cache = Some((
            self.preview_library_revision.clone(),
            self.preview_revision,
            draft.replacement.clone(),
            draft.command_enabled,
            class,
        ));
        Some(class)
    }

    fn preview_export_allowed(&mut self, refresh_policy: bool) -> bool {
        let Some(class) = self.preview_export_class() else {
            return false;
        };
        let mut config = self.config.clone();
        if refresh_policy {
            let Ok(policy) = wayexpand_core::load_organization_policy() else {
                return false;
            };
            if config.apply_administrator_policy(&policy).is_err() {
                return false;
            }
        }
        wayexpand_core::clipboard_action_allowed(
            &config.organization,
            class,
            wayexpand_core::ClipboardAction::ManualSnippetExport {
                verified_focus: false,
            },
        )
    }

    pub(crate) fn refresh_form_fields_cache(&mut self) {
        let Some(replacement) = self.draft.as_ref().map(|draft| draft.replacement.as_str()) else {
            self.form_fields_cache = None;
            return;
        };
        if self
            .form_fields_cache
            .as_ref()
            .is_some_and(|(cached_template, _, _)| cached_template == replacement)
        {
            return;
        }
        let template = replacement.to_owned();
        let fields = wayexpand_core::form_fields(&template).unwrap_or_default();
        let compiled_template =
            wayexpand_core::CompiledTemplate::compile(&template).map_err(|error| error.to_string());
        self.form_fields_cache = Some((template, fields, compiled_template));
    }

    /// Live preview of the draft, including the command preview runner.
    pub(crate) fn render_preview_section(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        ui.add_space(14.0);
        theme::section_header(ui, "", self.strings.preview());
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(self.strings.input());
            ui.add(
                TextEdit::singleline(&mut self.preview_input)
                    .margin(theme::FIELD_MARGIN)
                    .hint_text(self.strings.input_hint())
                    .desired_width(420.0),
            );
            if theme::secondary_button(ui, palette, self.strings.use_trigger()).clicked() {
                self.preview_input = self
                    .draft
                    .as_ref()
                    .map(|draft| draft.trigger.clone())
                    .unwrap_or_default();
            }
        });
        ui.add_space(4.0);
        let command_backed = self
            .draft
            .as_ref()
            .is_some_and(|draft| draft.command_enabled);
        if command_backed {
            // Never auto-run a configured program from a render/repaint
            // path: unlike a template, this has real side effects and
            // this code runs every frame the editor is open. Running is
            // opt-in via the button below, and only ever once per click.
            egui::Frame::new()
                .fill(theme::tint(palette.warning, 20))
                .stroke(egui::Stroke::new(1.0, palette.warning))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    let managed_action = self
                        .draft
                        .as_ref()
                        .is_some_and(|draft| draft.command_action_mode);
                    let sandboxed_preview = wayexpand_core::command_preview_sandboxed();
                    ui.label(if managed_action {
                        self.strings.managed_command_preview_help()
                    } else if sandboxed_preview {
                        self.strings.sandboxed_direct_command_preview_help()
                    } else {
                        self.strings.direct_command_preview_help()
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let preview_is_current =
                            self.command_preview_key == Some(self.preview_revision);
                        if ui
                            .add_enabled(
                                self.command_preview_receiver.is_none(),
                                egui::Button::new(if self.command_preview_receiver.is_some() {
                                    self.strings.running()
                                } else if managed_action {
                                    self.strings.run_through_broker()
                                } else if sandboxed_preview {
                                    self.strings.run_in_service_sandbox()
                                } else {
                                    self.strings.run_once()
                                }),
                            )
                            .clicked()
                        {
                            self.run_command_preview();
                        }
                        match self
                            .command_preview_result
                            .as_ref()
                            .filter(|_| preview_is_current)
                        {
                            Some(Ok(output)) => {
                                let shown: String = if output.chars().count() > 200 {
                                    output.chars().take(199).collect::<String>() + "…"
                                } else {
                                    output.clone()
                                };
                                ui.label(RichText::new(shown).monospace());
                            }
                            Some(Err(message)) => {
                                ui.colored_label(palette.danger, message);
                            }
                            None => {}
                        }
                    });
                });
        } else {
            ui.label(
                RichText::new(self.strings.matcher_preview_scope())
                    .small()
                    .color(palette.muted),
            );
            let preview_result = self.preview();
            egui::Frame::new()
                .fill(palette.extreme_bg)
                .stroke(egui::Stroke::new(1.0, palette.accent))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| match preview_result {
                    Ok(preview_text) => {
                        if let Some(capabilities) = self.daemon_capabilities.as_ref() {
                            let plan = self.draft.as_ref().map_or_else(
                                || capabilities.insertion_plan(0, 0),
                                |draft| {
                                    let alias_chars = draft
                                        .committed_aliases()
                                        .iter()
                                        .map(|alias| alias.chars().count())
                                        .max()
                                        .unwrap_or(0);
                                    let trigger_chars = draft
                                        .trigger
                                        .chars()
                                        .count()
                                        .max(alias_chars)
                                        .max(self.preview_input.chars().count());
                                    let replacement_chars = preview_text.chars().count();
                                    let has_delimiter =
                                        draft.match_mode == wayexpand_core::MatchMode::WordBoundary;
                                    let output_chars = replacement_chars
                                        .saturating_add(usize::from(has_delimiter));
                                    // Without template evaluation metadata, use the
                                    // entire rendered output as an upper bound for
                                    // cursor travel when a cursor marker is present.
                                    let cursor_offset = draft
                                        .replacement
                                        .contains("{{cursor}}")
                                        .then_some(replacement_chars);
                                    let paced_events =
                                        wayexpand_core::paced_replacement_event_count(
                                            trigger_chars,
                                            replacement_chars,
                                            has_delimiter,
                                            cursor_offset,
                                        );
                                    capabilities.insertion_plan(output_chars, paced_events)
                                },
                            );
                            let color = match plan {
                                wayexpand_core::InsertionStrategy::VerifiedReplacement => {
                                    palette.success
                                }
                                wayexpand_core::InsertionStrategy::ClipboardAssistedPaste => {
                                    palette.warning
                                }
                                wayexpand_core::InsertionStrategy::NativeTextCommit
                                | wayexpand_core::InsertionStrategy::PacedSyntheticKeystrokes {
                                    ..
                                } => palette.danger,
                            };
                            if self.scoped_paste_route() {
                                ui.colored_label(
                                    palette.warning,
                                    self.strings.insertion_plan_scoped_paste(),
                                );
                            } else {
                                ui.colored_label(color, self.strings.insertion_plan_notice(plan));
                            }
                            // Command and form output is only known when the
                            // snippet runs; the daemon checks it then.
                            let static_draft = self.draft.as_ref().filter(|draft| {
                                !draft.command_enabled
                                    && draft.delivery
                                        != wayexpand_core::ExpansionDelivery::GenerateOnly
                                    && !draft.replacement.contains("{{field:")
                            });
                            if let (Some(draft), Some(output)) =
                                (static_draft, self.route_output_capabilities())
                            {
                                let delimiter = (draft.match_mode
                                    == wayexpand_core::MatchMode::WordBoundary)
                                    .then_some(' ');
                                let fit = crate::app::route_fit::rendered_route_fit(
                                    &output,
                                    &preview_text,
                                    delimiter,
                                    None,
                                );
                                if let Some(hint) = self.route_fit_hint(fit) {
                                    let color =
                                        if matches!(fit, wayexpand_core::RouteFit::Refused(_)) {
                                            palette.warning
                                        } else {
                                            palette.muted
                                        };
                                    ui.colored_label(color, hint);
                                }
                            }
                        }
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&preview_text).monospace());
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                                if ui
                                    .add_enabled(
                                        self.preview_export_allowed(false),
                                        egui::Button::new(self.strings.copy()),
                                    )
                                    .on_hover_text(self.strings.copy_tooltip())
                                    .clicked()
                                    && self.preview_export_allowed(true)
                                {
                                    ui.ctx().copy_text(preview_text.clone());
                                    self.status =
                                        Status::success(self.strings.status_preview_copied());
                                }
                            });
                        });
                    }
                    Err(error) => {
                        ui.colored_label(palette.danger, self.strings.template_error(&error));
                    }
                });
        }
        self.render_form_test(ui, palette);
    }

    fn render_form_test(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        if self.draft.is_none() {
            return;
        }
        self.refresh_form_fields_cache();
        let Some((_, fields, compiled_template)) = self.form_fields_cache.as_ref() else {
            return;
        };
        if fields.is_empty() {
            return;
        }
        let snippets = Arc::clone(&self.preview_library_snippets);
        ui.collapsing(self.strings.form_test_values(), |ui| {
            ui.label(
                RichText::new(self.strings.form_preview_privacy())
                    .small()
                    .color(palette.muted),
            );
            for (index, field) in fields.iter().enumerate() {
                let default = match &field.kind {
                    wayexpand_core::FormFieldKind::Text { default } => default.clone(),
                    wayexpand_core::FormFieldKind::Choice { options, default } => default
                        .clone()
                        .or_else(|| options.first().cloned())
                        .unwrap_or_default(),
                    wayexpand_core::FormFieldKind::Date { default } if default == "today" => {
                        match wayexpand_core::today_local_date() {
                            Ok(date) => date,
                            Err(error) => {
                                ui.colored_label(palette.danger, error.to_string());
                                String::new()
                            }
                        }
                    }
                    wayexpand_core::FormFieldKind::Date { default } => default.clone(),
                };
                if !self.form_preview_values.contains_key(&field.key) {
                    self.form_preview_values.insert(field.key.clone(), default);
                }
                let value = self.form_preview_values.get_mut_or_default(&field.key);
                ui.horizontal(|ui| {
                    ui.label(&field.label);
                    match &field.kind {
                        wayexpand_core::FormFieldKind::Text { .. } => {
                            ui.add(TextEdit::singleline(value).desired_width(260.0));
                        }
                        wayexpand_core::FormFieldKind::Choice { options, .. } => {
                            egui::ComboBox::from_id_salt(("form_test_choice", index))
                                .selected_text(value.as_str())
                                .show_ui(ui, |ui| {
                                    for option in options {
                                        ui.selectable_value(value, option.clone(), option);
                                    }
                                });
                        }
                        wayexpand_core::FormFieldKind::Date { .. } => {
                            ui.add(TextEdit::singleline(value).desired_width(260.0));
                        }
                    }
                });
            }
            let rendered = compiled_template
                .as_ref()
                .map_err(Clone::clone)
                .and_then(|compiled| {
                    preview::render_form_template(
                        compiled,
                        &self.form_preview_values,
                        Arc::clone(&snippets),
                    )
                });
            match rendered {
                Ok((rendered, cursor_offset)) => {
                    ui.label(self.strings.form_template_rendered());
                    egui::Frame::new()
                        .fill(palette.extreme_bg)
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(rendered.clone()).monospace())
                                    .wrap(),
                            );
                        });
                    if let Some(offset) = cursor_offset {
                        let position = rendered.chars().count().saturating_sub(offset);
                        ui.label(
                            RichText::new(self.strings.cursor_placement(position))
                                .small()
                                .color(palette.muted),
                        );
                    }
                }
                Err(error) => {
                    ui.colored_label(palette.danger, self.strings.template_error(&error));
                }
            }
        });
    }
}

#[cfg(test)]
mod paced_plan_tests {
    use wayexpand_core::paced_replacement_event_count;

    #[test]
    fn estimates_the_complete_paced_replacement_transaction() {
        assert_eq!(paced_replacement_event_count(3, 8, false, None), 11);
        assert_eq!(paced_replacement_event_count(3, 8, true, None), 13);
        assert_eq!(paced_replacement_event_count(3, 8, false, Some(8)), 19);
    }
}

#[cfg(test)]
mod tests {
    use super::estimated_key_event_latency_ms;

    #[test]
    fn fallback_latency_estimate_scales_with_rendered_characters() {
        assert_eq!(estimated_key_event_latency_ms(250, 83), Some(3_013));
        assert_eq!(estimated_key_event_latency_ms(5_000, 83), Some(60_241));
        assert_eq!(estimated_key_event_latency_ms(20, 0), None);
    }
}
