//! Settings dialog and appearance/language/engine preference changes.

use crate::settings::save_gui_prefs;
use crate::*;

fn setting_is_explicit(document: &toml_edit::DocumentMut, key: wayexpand_core::SettingKey) -> bool {
    document
        .get("settings")
        .and_then(toml_edit::Item::as_table_like)
        .is_some_and(|settings| settings.get(key.as_toml_key()).is_some())
}

fn setting_preference_mutation(
    key: wayexpand_core::SettingKey,
    inherit: bool,
    value: toml::Value,
) -> wayexpand_core::ConfigMutation {
    if inherit {
        wayexpand_core::ConfigMutation::InheritSetting { key }
    } else {
        wayexpand_core::ConfigMutation::SetSetting { key, value }
    }
}

impl GuiApp {
    pub(crate) fn persist_gui_preferences(&mut self) -> Result<(), String> {
        save_gui_prefs(
            self.language,
            self.colorpack,
            self.settings_font_scale,
            self.dark_mode,
            self.legacy_onboarding_completed,
            self.legacy_onboarding_test_snippet_created_for.clone(),
        )?;
        Ok(())
    }

    pub(crate) fn persist_onboarding_state(
        &mut self,
        completion: Option<bool>,
        tutorial_created: bool,
        test_required: Option<bool>,
    ) -> Result<(), String> {
        let config_identity = crate::settings::config_identity(&self.path);
        let mut completed_for = self.onboarding_completed_for.clone();
        if let Some(completed) = completion {
            if completed {
                if !completed_for.contains(&config_identity) {
                    completed_for.push(config_identity.clone());
                }
            } else {
                completed_for.retain(|identity| identity != &config_identity);
            }
        }
        let mut tutorial_created_for = self.onboarding_test_snippet_created_for.clone();
        if tutorial_created
            && !tutorial_created_for
                .iter()
                .any(|identity| crate::settings::matches_config_identity(identity, &self.path))
        {
            tutorial_created_for.push(config_identity.clone());
        }
        let mut test_required_for = self.onboarding_test_required_for.clone();
        if let Some(required) = test_required {
            if required {
                if !test_required_for
                    .iter()
                    .any(|identity| crate::settings::matches_config_identity(identity, &self.path))
                {
                    test_required_for.push(config_identity);
                }
            } else {
                test_required_for.retain(|identity| {
                    !crate::settings::matches_config_identity(identity, &self.path)
                });
            }
        }
        crate::settings::save_onboarding_state(&crate::settings::OnboardingState {
            completed_for: completed_for.clone(),
            tutorial_created_for: tutorial_created_for.clone(),
            test_required_for: test_required_for.clone(),
            has_persisted_state: true,
        })?;
        self.onboarding_completed_for = completed_for;
        self.onboarding_test_snippet_created_for = tutorial_created_for;
        self.onboarding_test_required_for = test_required_for;
        if let Some(completion) = completion {
            self.onboarding_completed = completion;
        }
        Ok(())
    }

    /// Opens the settings window with the editable fields reset to what is
    /// currently persisted, so a previously abandoned edit never reappears.
    pub(crate) fn open_settings(&mut self) {
        self.settings_buffer = self.config.settings.max_buffer_chars.to_string();
        self.settings_buffer_inherit = !setting_is_explicit(
            &self.config_document,
            wayexpand_core::SettingKey::MaxBufferChars,
        );
        self.settings_undo_chord = self.config.settings.undo_chord.clone().unwrap_or_default();
        self.settings_undo_chord_inherit =
            !setting_is_explicit(&self.config_document, wayexpand_core::SettingKey::UndoChord);
        self.settings_compatibility_mode = self.config.settings.compatibility_mode;
        self.settings_compatibility_inherit = !setting_is_explicit(
            &self.config_document,
            wayexpand_core::SettingKey::CompatibilityMode,
        );
        if self.settings_compatibility_inherit {
            self.request_inherited_compatibility_summary();
        } else {
            self.settings_compatibility_effective_mode = Some(self.settings_compatibility_mode);
            self.settings_compatibility_effective = self
                .strings
                .compatibility_effective(self.settings_compatibility_mode, "primary configuration");
        }
        self.settings_keystroke_limit = self.config.settings.keystroke_max_chars.to_string();
        self.settings_keystroke_limit_inherit = !setting_is_explicit(
            &self.config_document,
            wayexpand_core::SettingKey::KeystrokeMaxChars,
        );
        self.settings_terminal_paste = self.config.settings.terminal_paste;
        self.settings_terminal_paste_inherit = !setting_is_explicit(
            &self.config_document,
            wayexpand_core::SettingKey::TerminalPaste,
        );
        self.settings_terminal_paste_allow_clipboard_loss =
            self.config.settings.terminal_paste_allow_clipboard_loss;
        self.settings_terminal_paste_allow_clipboard_loss_inherit = !setting_is_explicit(
            &self.config_document,
            wayexpand_core::SettingKey::TerminalPasteAllowClipboardLoss,
        );
        self.settings_terminal_paste_allow_multiline_typing =
            self.config.settings.terminal_paste_allow_multiline_typing;
        self.settings_terminal_paste_allow_multiline_typing_inherit = !setting_is_explicit(
            &self.config_document,
            wayexpand_core::SettingKey::TerminalPasteAllowMultilineTyping,
        );
        self.settings_refusal_notifications = self.config.settings.refusal_notifications;
        self.settings_refusal_notifications_inherit = !setting_is_explicit(
            &self.config_document,
            wayexpand_core::SettingKey::RefusalNotifications,
        );
        self.settings_ibus_terminal_preedit = self.config.settings.ibus_terminal_preedit;
        self.settings_ibus_terminal_preedit_inherit = !setting_is_explicit(
            &self.config_document,
            wayexpand_core::SettingKey::IbusTerminalPreedit,
        );
        self.settings_ibus_preedit_without_surrounding =
            self.config.settings.ibus_preedit_without_surrounding;
        self.settings_ibus_preedit_without_surrounding_inherit = !setting_is_explicit(
            &self.config_document,
            wayexpand_core::SettingKey::IbusPreeditWithoutSurrounding,
        );
        self.settings_raw_capture_apps = self.config.settings.raw_capture_apps.join("\n");
        self.settings_raw_capture_apps_inherit = !setting_is_explicit(
            &self.config_document,
            wayexpand_core::SettingKey::RawCaptureApps,
        );
        self.settings_error = None;
        self.settings_open = true;
    }

    fn request_inherited_compatibility_summary(&mut self) {
        self.settings_compatibility_generation = self
            .settings_compatibility_generation
            .wrapping_add(1)
            .max(1);
        self.settings_compatibility_effective_mode = None;
        self.settings_compatibility_effective = self.strings.compatibility_effective_unavailable();
        self.settings_compatibility_request_pending = true;
        self.try_send_pending_compatibility_summary();
    }

    pub(crate) fn retry_pending_compatibility_summary(&mut self, ctx: &egui::Context) {
        if !self.settings_compatibility_request_pending {
            return;
        }
        self.try_send_pending_compatibility_summary();
        if self.settings_compatibility_request_pending {
            // Keep the newest request alive until the bounded diagnostics
            // queue has room; the unavailable state remains conservative.
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
    }

    fn try_send_pending_compatibility_summary(&mut self) {
        if !self.settings_compatibility_request_pending {
            return;
        }
        let Some(sender) = self.diagnostics_sender.as_ref() else {
            return;
        };
        let request = runtime::Request::CompatibilitySummary {
            generation: self.settings_compatibility_generation,
            config_path: self.path.clone(),
            config: Box::new(self.config.clone()),
            source: self.config_document.to_string(),
        };
        match sender.try_send(request) {
            Ok(()) => self.settings_compatibility_request_pending = false,
            Err(mpsc::TrySendError::Full(_)) => {}
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.settings_compatibility_request_pending = false;
            }
        }
    }

    pub(crate) fn open_compatibility_settings(&mut self) {
        self.open_settings();
        self.settings_tab = SettingsTab::Engine;
    }

    pub(crate) fn set_dark_mode(&mut self, ctx: &egui::Context, dark: bool) {
        self.dark_mode = dark;
        ctx.set_theme(if dark {
            egui::ThemePreference::Dark
        } else {
            egui::ThemePreference::Light
        });
        if let Err(error) = self.persist_gui_preferences() {
            self.status = Status::warning(self.strings.status_appearance_save_failed(&error));
        }
    }

    pub(crate) fn set_language(&mut self, language: Language) {
        self.language = language;
        self.strings.set_language(language);
        if let Err(error) = self.persist_gui_preferences() {
            self.status = Status::warning(self.strings.status_appearance_save_failed(&error));
        }
    }

    pub(crate) fn set_colorpack(&mut self, ctx: &egui::Context, pack: ColorPack) {
        self.colorpack = pack;
        theme::install_pack(ctx, pack, self.settings_font_scale);
        if let Err(error) = self.persist_gui_preferences() {
            self.status = Status::warning(self.strings.status_appearance_save_failed(&error));
        }
    }

    /// Applies a font scale immediately and persists it, so it behaves like
    /// the rest of the appearance settings rather than waiting on a Save
    /// button sitting under a different tab. Unlike a library edit this does
    /// not push an undo entry: the undo stack exists to recover snippet
    /// content, and filling it with display-preference steps would bury the
    /// change the user actually wants back.
    pub(crate) fn apply_font_scale(&mut self, ctx: &egui::Context, scale: FontScale) {
        self.settings_font_scale = scale;
        // Apply the style first: the preference is visible even in the
        // unlikely case that persisting it fails, and the failure is
        // reported rather than silently producing a scale that resets on
        // the next launch.
        theme::install_pack(ctx, self.colorpack, scale);
        match self.persist_gui_preferences() {
            Ok(()) => self.status = Status::success(self.strings.status_font_size_saved()),
            Err(error) => {
                self.status = Status::warning(self.strings.status_appearance_save_failed(&error))
            }
        }
    }

    pub(crate) fn save_settings(&mut self, ctx: &egui::Context) {
        let max_buffer_chars = match self.settings_buffer.trim().parse::<usize>() {
            Ok(value) => value,
            Err(error) => {
                let detail = self
                    .strings
                    .status_buffer_limit_not_a_number(error.to_string());
                self.status = Status::error(self.strings.status_settings_invalid(&detail));
                self.settings_error = Some(detail);
                return;
            }
        };
        let keystroke_max_chars = match self.settings_keystroke_limit.trim().parse::<usize>() {
            Ok(value) => value,
            Err(error) => {
                let detail = self
                    .strings
                    .status_keystroke_limit_not_a_number(error.to_string());
                self.status = Status::error(self.strings.status_settings_invalid(&detail));
                self.settings_error = Some(detail);
                return;
            }
        };
        let mut candidate = self.config.clone();
        candidate.settings.max_buffer_chars = max_buffer_chars;
        candidate.settings.keystroke_max_chars = keystroke_max_chars;
        let undo_chord_input = self.settings_undo_chord.trim();
        candidate.settings.undo_chord =
            (!undo_chord_input.is_empty()).then(|| undo_chord_input.to_owned());
        candidate.settings.compatibility_mode = self.settings_compatibility_mode;
        candidate.settings.terminal_paste = self.settings_terminal_paste;
        candidate.settings.terminal_paste_allow_clipboard_loss =
            self.settings_terminal_paste_allow_clipboard_loss;
        candidate.settings.terminal_paste_allow_multiline_typing =
            self.settings_terminal_paste_allow_multiline_typing;
        candidate.settings.refusal_notifications = self.settings_refusal_notifications;
        candidate.settings.ibus_terminal_preedit = self.settings_ibus_terminal_preedit;
        candidate.settings.ibus_preedit_without_surrounding =
            self.settings_ibus_preedit_without_surrounding;
        let raw_capture_apps = self
            .settings_raw_capture_apps
            .lines()
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        candidate.settings.raw_capture_apps = raw_capture_apps.clone();
        if let Err(error) = candidate.validate_setting_ranges() {
            let detail = error.safe_summary();
            self.status = Status::error(self.strings.status_settings_invalid(&detail));
            self.settings_error = Some(detail);
            return;
        }
        let setting_mutation = wayexpand_core::ConfigMutation::Batch(vec![
            setting_preference_mutation(
                wayexpand_core::SettingKey::MaxBufferChars,
                self.settings_buffer_inherit,
                toml::Value::Integer(max_buffer_chars as i64),
            ),
            setting_preference_mutation(
                wayexpand_core::SettingKey::UndoChord,
                self.settings_undo_chord_inherit,
                toml::Value::String(if undo_chord_input.is_empty() {
                    "off".to_owned()
                } else {
                    undo_chord_input.to_owned()
                }),
            ),
            setting_preference_mutation(
                wayexpand_core::SettingKey::KeystrokeMaxChars,
                self.settings_keystroke_limit_inherit,
                toml::Value::Integer(keystroke_max_chars as i64),
            ),
            setting_preference_mutation(
                wayexpand_core::SettingKey::CompatibilityMode,
                self.settings_compatibility_inherit,
                toml::Value::String(self.settings_compatibility_mode.as_str().to_owned()),
            ),
            setting_preference_mutation(
                wayexpand_core::SettingKey::TerminalPaste,
                self.settings_terminal_paste_inherit,
                toml::Value::String(self.settings_terminal_paste.as_str().to_owned()),
            ),
            setting_preference_mutation(
                wayexpand_core::SettingKey::TerminalPasteAllowClipboardLoss,
                self.settings_terminal_paste_allow_clipboard_loss_inherit,
                toml::Value::Boolean(self.settings_terminal_paste_allow_clipboard_loss),
            ),
            setting_preference_mutation(
                wayexpand_core::SettingKey::TerminalPasteAllowMultilineTyping,
                self.settings_terminal_paste_allow_multiline_typing_inherit,
                toml::Value::Boolean(self.settings_terminal_paste_allow_multiline_typing),
            ),
            setting_preference_mutation(
                wayexpand_core::SettingKey::RefusalNotifications,
                self.settings_refusal_notifications_inherit,
                toml::Value::Boolean(self.settings_refusal_notifications),
            ),
            setting_preference_mutation(
                wayexpand_core::SettingKey::IbusTerminalPreedit,
                self.settings_ibus_terminal_preedit_inherit,
                toml::Value::Boolean(self.settings_ibus_terminal_preedit),
            ),
            setting_preference_mutation(
                wayexpand_core::SettingKey::IbusPreeditWithoutSurrounding,
                self.settings_ibus_preedit_without_surrounding_inherit,
                toml::Value::Boolean(self.settings_ibus_preedit_without_surrounding),
            ),
            setting_preference_mutation(
                wayexpand_core::SettingKey::RawCaptureApps,
                self.settings_raw_capture_apps_inherit,
                toml::Value::Array(
                    raw_capture_apps
                        .into_iter()
                        .map(toml::Value::String)
                        .collect(),
                ),
            ),
        ]);
        if self.queue_save_config_with_setting_mutation(
            candidate,
            SaveIntent::Settings,
            setting_mutation,
        ) {
            theme::install_pack(ctx, self.colorpack, self.settings_font_scale);
        }
    }

    pub(crate) fn render_settings_dialog(&mut self, ctx: &egui::Context, palette: &Palette) {
        if !self.settings_open {
            return;
        }
        let mut open = self.settings_open;
        let max_size = theme::dialog_max_size(ctx, 640.0);
        egui::Window::new(self.strings.settings_title())
            .order(egui::Order::Foreground)
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .min_width(520.0_f32.min(max_size.x))
            .max_size(max_size)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                let tabs = [SettingsTab::Appearance, SettingsTab::Engine];
                let selected = tabs
                    .iter()
                    .position(|tab| *tab == self.settings_tab)
                    .unwrap_or(0);
                if let Some(index) = theme::segmented(
                    ui,
                    palette,
                    &[self.strings.appearance(), self.strings.engine()],
                    selected,
                ) {
                    self.settings_tab = tabs[index];
                }
                ui.add_space(10.0);
                egui::ScrollArea::vertical()
                    .id_salt("settings_scroll")
                    .auto_shrink([false, true])
                    // Use the room the window has before scrolling; the
                    // default left the last option rows hidden.
                    .min_scrolled_height((max_size.y - 140.0).clamp(200.0, 520.0))
                    .show(ui, |ui| match self.settings_tab {
                        SettingsTab::Appearance => self.render_appearance_settings(ui, palette),
                        SettingsTab::Engine => self.render_engine_settings(ui, palette),
                    });
            });
        let was_open = self.settings_open;
        self.settings_open = open && self.settings_open;
        if was_open && !self.settings_open {
            if let Some(task) = self
                .app_detection
                .as_ref()
                .filter(|task| task.purpose == crate::dialogs::AppDetectionPurpose::RawCaptureApps)
            {
                task.cancelled
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        }
    }

    /// Display preferences. Everything here applies and persists on click:
    /// the theme, language, and color pack live in the GUI preferences file,
    /// and the font scale is written straight to the configuration.
    pub(crate) fn render_appearance_settings(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        ui.label(
            RichText::new(self.strings.appearance_note())
                .small()
                .color(palette.muted),
        );
        ui.add_space(10.0);

        theme::section_header(ui, "", self.strings.theme());
        if let Some(index) = theme::segmented(
            ui,
            palette,
            &[self.strings.theme_light(), self.strings.theme_dark()],
            usize::from(self.dark_mode),
        ) {
            self.set_dark_mode(ui.ctx(), index == 1);
        }

        ui.add_space(12.0);
        theme::section_header(ui, "", self.strings.language());
        let languages = [Language::English, Language::German, Language::Indonesian];
        let current = languages
            .iter()
            .position(|language| *language == self.language)
            .unwrap_or(0);
        if let Some(index) = theme::segmented(
            ui,
            palette,
            &["English", "Deutsch", "Bahasa Indonesia"],
            current,
        ) {
            self.set_language(languages[index]);
        }

        ui.add_space(12.0);
        theme::section_header(ui, "", self.strings.font_size());
        let mut chosen = None;
        egui::ComboBox::from_id_salt("font_scale")
            .width(220.0)
            .selected_text(self.strings.font_scale_label(self.settings_font_scale))
            .show_ui(ui, |ui| {
                for scale in FONT_SCALES {
                    if ui
                        .selectable_label(
                            *scale == self.settings_font_scale,
                            self.strings.font_scale_label(*scale),
                        )
                        .clicked()
                    {
                        chosen = Some(*scale);
                    }
                }
            });
        if let Some(scale) = chosen {
            self.apply_font_scale(ui.ctx(), scale);
        }
        ui.label(
            RichText::new(self.strings.font_size_help())
                .small()
                .color(palette.muted),
        );

        ui.add_space(12.0);
        theme::section_header(ui, "", self.strings.color_pack());
        ui.label(
            RichText::new(self.strings.color_pack_help())
                .small()
                .color(palette.muted),
        );
        ui.add_space(6.0);
        for pack in ColorPack::all() {
            let scheme = ColorScheme::for_pack(*pack, self.dark_mode);
            if theme::colorpack_card(
                ui,
                palette,
                pack.name(),
                pack.description(),
                scheme.accent,
                self.colorpack == *pack,
                self.settings_font_scale.multiplier(),
            )
            .clicked()
            {
                self.set_colorpack(ui.ctx(), *pack);
            }
            ui.add_space(6.0);
        }
    }

    /// Configuration values the daemon reads. These are validated as a whole
    /// and written by an explicit Save, so the dialog says so rather than
    /// leaving the user to discover that half the window commits instantly
    /// and half does not.
    pub(crate) fn render_engine_settings(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        ui.label(
            RichText::new(self.strings.engine_note())
                .small()
                .color(palette.muted),
        );
        ui.add_space(10.0);

        ui.label(self.strings.raw_capture_apps_label());
        ui.checkbox(
            &mut self.settings_raw_capture_apps_inherit,
            self.strings.compatibility_inherit_option(),
        );
        if ui
            .add(
                TextEdit::multiline(&mut self.settings_raw_capture_apps)
                    .desired_rows(4)
                    .desired_width(f32::INFINITY)
                    .hint_text("app_id_exact:org.mozilla.firefox"),
            )
            .changed()
        {
            self.settings_raw_capture_apps_inherit = false;
        }
        ui.add(
            egui::Label::new(
                RichText::new(self.strings.raw_capture_apps_help())
                    .small()
                    .color(palette.warning),
            )
            .wrap(),
        );
        let mut detect_raw_app = false;
        let mut cancel_detection = false;
        let raw_detection_running = self.app_detection.as_ref().is_some_and(|task| {
            task.purpose == crate::dialogs::AppDetectionPurpose::RawCaptureApps
                && !task.cancelled.load(std::sync::atomic::Ordering::Acquire)
        });
        ui.horizontal(|ui| {
            detect_raw_app = ui
                .add_enabled(
                    self.app_detection.is_none(),
                    egui::Button::new(self.strings.raw_capture_detect_button()),
                )
                .on_hover_text(self.strings.raw_capture_detect_help())
                .clicked();
            if raw_detection_running {
                cancel_detection =
                    theme::secondary_button(ui, palette, self.strings.cancel()).clicked();
            }
        });
        if raw_detection_running {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(self.strings.raw_capture_detect_help());
            });
        }
        if cancel_detection {
            if let Some(task) = self
                .app_detection
                .as_ref()
                .filter(|task| task.purpose == crate::dialogs::AppDetectionPurpose::RawCaptureApps)
            {
                task.cancelled
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        }
        self.handle_app_detection(
            ui,
            detect_raw_app,
            crate::dialogs::AppDetectionPurpose::RawCaptureApps,
        );

        ui.add_space(14.0);

        ui.label(self.strings.buffer_limit());
        ui.checkbox(
            &mut self.settings_buffer_inherit,
            self.strings.compatibility_inherit_option(),
        );
        if ui
            .add(
                TextEdit::singleline(&mut self.settings_buffer)
                    .margin(theme::FIELD_MARGIN)
                    .desired_width(120.0),
            )
            .changed()
        {
            self.settings_buffer_inherit = false;
        }
        ui.label(
            RichText::new(self.strings.buffer_limit_help())
                .small()
                .color(palette.muted),
        );

        ui.add_space(10.0);
        ui.label(self.strings.undo_chord());
        ui.checkbox(
            &mut self.settings_undo_chord_inherit,
            self.strings.compatibility_inherit_option(),
        );
        if ui
            .add(
                TextEdit::singleline(&mut self.settings_undo_chord)
                    .margin(theme::FIELD_MARGIN)
                    .hint_text("Ctrl+Z")
                    .desired_width(120.0),
            )
            .changed()
        {
            self.settings_undo_chord_inherit = false;
        }
        ui.label(
            RichText::new(self.strings.undo_chord_help())
                .small()
                .color(palette.muted),
        );

        ui.add_space(10.0);
        ui.label(self.strings.keystroke_limit());
        ui.checkbox(
            &mut self.settings_keystroke_limit_inherit,
            self.strings.compatibility_inherit_option(),
        );
        if ui
            .add(
                TextEdit::singleline(&mut self.settings_keystroke_limit)
                    .margin(theme::FIELD_MARGIN)
                    .desired_width(120.0),
            )
            .changed()
        {
            self.settings_keystroke_limit_inherit = false;
        }
        ui.add(
            egui::Label::new(
                RichText::new(self.strings.keystroke_limit_help())
                    .small()
                    .color(palette.muted),
            )
            .wrap(),
        );
        ui.add_space(10.0);
        ui.label(self.strings.compatibility_mode_label());
        ui.horizontal_wrapped(|ui| {
            if theme::chip_scaled(
                ui,
                palette,
                self.strings.compatibility_inherit_option(),
                self.settings_compatibility_inherit,
                self.settings_font_scale.multiplier(),
            )
            .clicked()
            {
                self.settings_compatibility_inherit = true;
                self.request_inherited_compatibility_summary();
            }
            for mode in [
                wayexpand_core::CompatibilityMode::Off,
                wayexpand_core::CompatibilityMode::TrackedFocus,
                wayexpand_core::CompatibilityMode::UntrackedFocus,
            ] {
                if theme::chip_scaled(
                    ui,
                    palette,
                    self.strings.compatibility_mode_option(mode),
                    !self.settings_compatibility_inherit
                        && self.settings_compatibility_mode == mode,
                    self.settings_font_scale.multiplier(),
                )
                .clicked()
                {
                    self.settings_compatibility_mode = mode;
                    self.settings_compatibility_inherit = false;
                    self.settings_compatibility_effective_mode = Some(mode);
                    self.settings_compatibility_effective = self
                        .strings
                        .compatibility_effective(mode, "primary configuration");
                }
            }
        });
        ui.add(
            egui::Label::new(
                RichText::new(&self.settings_compatibility_effective)
                    .small()
                    .color(palette.muted),
            )
            .wrap(),
        );
        ui.add(
            egui::Label::new(
                RichText::new(if self.settings_compatibility_inherit {
                    self.strings.compatibility_inherit_help()
                } else {
                    self.strings.compatibility_local_help()
                })
                .small()
                .color(palette.muted),
            )
            .wrap(),
        );
        ui.add(
            egui::Label::new(
                RichText::new(self.strings.compatibility_mode_help())
                    .small()
                    .color(palette.muted),
            )
            .wrap(),
        );
        let effective_compatibility_mode = if self.settings_compatibility_inherit {
            self.settings_compatibility_effective_mode
        } else {
            Some(self.settings_compatibility_mode)
        };
        if effective_compatibility_mode
            .is_none_or(|mode| mode != wayexpand_core::CompatibilityMode::Off)
        {
            egui::Frame::new()
                .fill(theme::tint(palette.danger, 24))
                .stroke(egui::Stroke::new(1.0, palette.danger))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.colored_label(palette.danger, self.strings.compatibility_mode_risk());
                });
        }

        ui.add_space(10.0);
        ui.label(self.strings.terminal_paste_label());
        ui.checkbox(
            &mut self.settings_terminal_paste_inherit,
            self.strings.compatibility_inherit_option(),
        );
        ui.horizontal_wrapped(|ui| {
            for mode in [
                wayexpand_core::TerminalPaste::Off,
                wayexpand_core::TerminalPaste::Multiline,
                wayexpand_core::TerminalPaste::Always,
            ] {
                if theme::chip_scaled(
                    ui,
                    palette,
                    self.strings.terminal_paste_option(mode),
                    !self.settings_terminal_paste_inherit && self.settings_terminal_paste == mode,
                    self.settings_font_scale.multiplier(),
                )
                .clicked()
                {
                    self.settings_terminal_paste = mode;
                    self.settings_terminal_paste_inherit = false;
                }
            }
        });
        ui.add(
            egui::Label::new(
                RichText::new(self.strings.terminal_paste_help())
                    .small()
                    .color(palette.muted),
            )
            .wrap(),
        );

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.checkbox(
                &mut self.settings_terminal_paste_allow_clipboard_loss_inherit,
                self.strings.compatibility_inherit_option(),
            );
            ui.add_enabled(
                !self.settings_terminal_paste_allow_clipboard_loss_inherit,
                egui::Checkbox::new(
                    &mut self.settings_terminal_paste_allow_clipboard_loss,
                    self.strings.terminal_paste_clipboard_loss_label(),
                ),
            );
        });
        ui.add(
            egui::Label::new(
                RichText::new(self.strings.terminal_paste_clipboard_loss_help())
                    .small()
                    .color(palette.danger),
            )
            .wrap(),
        );
        ui.horizontal(|ui| {
            ui.checkbox(
                &mut self.settings_terminal_paste_allow_multiline_typing_inherit,
                self.strings.compatibility_inherit_option(),
            );
            ui.add_enabled(
                !self.settings_terminal_paste_allow_multiline_typing_inherit,
                egui::Checkbox::new(
                    &mut self.settings_terminal_paste_allow_multiline_typing,
                    self.strings.terminal_paste_multiline_typing_label(),
                ),
            );
        });
        ui.add(
            egui::Label::new(
                RichText::new(self.strings.terminal_paste_multiline_typing_help())
                    .small()
                    .color(palette.danger),
            )
            .wrap(),
        );

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.checkbox(
                &mut self.settings_ibus_terminal_preedit_inherit,
                self.strings.compatibility_inherit_option(),
            );
            ui.add_enabled(
                !self.settings_ibus_terminal_preedit_inherit,
                egui::Checkbox::new(
                    &mut self.settings_ibus_terminal_preedit,
                    self.strings.ibus_terminal_preedit_label(),
                ),
            );
        });
        ui.add(
            egui::Label::new(
                RichText::new(self.strings.ibus_terminal_preedit_help())
                    .small()
                    .color(palette.danger),
            )
            .wrap(),
        );

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.checkbox(
                &mut self.settings_ibus_preedit_without_surrounding_inherit,
                self.strings.compatibility_inherit_option(),
            );
            ui.add_enabled(
                !self.settings_ibus_preedit_without_surrounding_inherit,
                egui::Checkbox::new(
                    &mut self.settings_ibus_preedit_without_surrounding,
                    self.strings.ibus_preedit_without_surrounding_label(),
                ),
            );
        });
        ui.add(
            egui::Label::new(
                RichText::new(self.strings.ibus_preedit_without_surrounding_help())
                    .small()
                    .color(palette.warning),
            )
            .wrap(),
        );

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.checkbox(
                &mut self.settings_refusal_notifications_inherit,
                self.strings.compatibility_inherit_option(),
            );
            ui.add_enabled(
                !self.settings_refusal_notifications_inherit,
                egui::Checkbox::new(
                    &mut self.settings_refusal_notifications,
                    self.strings.refusal_notifications_label(),
                ),
            );
        });
        ui.add(
            egui::Label::new(
                RichText::new(self.strings.refusal_notifications_help())
                    .small()
                    .color(palette.muted),
            )
            .wrap(),
        );

        if let Some(error) = self.settings_error.clone() {
            ui.add_space(8.0);
            egui::Frame::new()
                .fill(theme::tint(palette.danger, 26))
                .stroke(egui::Stroke::new(1.0, palette.danger))
                .corner_radius(egui::CornerRadius::same(8))
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.colored_label(palette.danger, error);
                });
        }

        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if theme::primary_button(ui, palette, self.strings.save_settings()).clicked() {
                let ctx = ui.ctx().clone();
                self.save_settings(&ctx);
            }
            if theme::secondary_button(ui, palette, self.strings.close()).clicked() {
                self.settings_open = false;
            }
        });
    }
}
