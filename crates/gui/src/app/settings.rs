//! Settings dialog and appearance/language/engine preference changes.

use crate::settings::save_gui_prefs;
use crate::*;

fn effective_compatibility_summary(
    config: &Config,
    source: &str,
    strings: &Strings,
) -> (String, Option<wayexpand_core::CompatibilityMode>) {
    let Ok(policy) = wayexpand_core::load_organization_policy() else {
        return (strings.compatibility_effective_unavailable(), None);
    };
    let Ok(fleet) = wayexpand_core::FleetConfig::load_standard_with_base_source_and_policy(
        config.clone(),
        source,
        &policy,
    ) else {
        return (strings.compatibility_effective_unavailable(), None);
    };
    let mode = fleet.config.settings.compatibility_mode;
    let source = fleet
        .effective_settings_sources
        .get("compatibility_mode")
        .map(|provenance| format!("{} ({})", provenance.file, provenance.layer))
        .unwrap_or_else(|| "default".to_owned());
    (strings.compatibility_effective(mode, &source), Some(mode))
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
        self.settings_undo_chord = self.config.settings.undo_chord.clone().unwrap_or_default();
        self.settings_compatibility_mode = self.config.settings.compatibility_mode;
        self.settings_compatibility_inherit = self
            .config_document
            .get("settings")
            .and_then(|settings| settings.get("compatibility_mode"))
            .is_none();
        let (summary, effective_mode) = effective_compatibility_summary(
            &self.config,
            &self.config_document.to_string(),
            &self.strings,
        );
        self.settings_compatibility_effective = summary;
        self.settings_compatibility_effective_mode = effective_mode;
        self.settings_keystroke_limit = self.config.settings.keystroke_max_chars.to_string();
        self.settings_terminal_paste = self.config.settings.terminal_paste;
        self.settings_refusal_notifications = self.config.settings.refusal_notifications;
        self.settings_error = None;
        self.settings_open = true;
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
        candidate.settings.refusal_notifications = self.settings_refusal_notifications;
        if let Err(error) = candidate.validate() {
            let detail = error.safe_summary();
            self.status = Status::error(self.strings.status_settings_rejected(&detail));
            self.settings_error = Some(detail);
            return;
        }
        let setting_mutation = if self.settings_compatibility_inherit {
            wayexpand_core::ConfigMutation::InheritSetting {
                key: wayexpand_core::SettingKey::CompatibilityMode,
            }
        } else {
            wayexpand_core::ConfigMutation::SetSetting {
                key: wayexpand_core::SettingKey::CompatibilityMode,
                value: toml::Value::String(self.settings_compatibility_mode.as_str().to_owned()),
            }
        };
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
        self.settings_open = open && self.settings_open;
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

        ui.label(self.strings.buffer_limit());
        ui.add(
            TextEdit::singleline(&mut self.settings_buffer)
                .margin(theme::FIELD_MARGIN)
                .desired_width(120.0),
        );
        ui.label(
            RichText::new(self.strings.buffer_limit_help())
                .small()
                .color(palette.muted),
        );

        ui.add_space(10.0);
        ui.label(self.strings.undo_chord());
        ui.add(
            TextEdit::singleline(&mut self.settings_undo_chord)
                .margin(theme::FIELD_MARGIN)
                .hint_text("Ctrl+Z")
                .desired_width(120.0),
        );
        ui.label(
            RichText::new(self.strings.undo_chord_help())
                .small()
                .color(palette.muted),
        );

        ui.add_space(10.0);
        ui.label(self.strings.keystroke_limit());
        ui.add(
            TextEdit::singleline(&mut self.settings_keystroke_limit)
                .margin(theme::FIELD_MARGIN)
                .desired_width(120.0),
        );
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
                // The committed effective value includes the current local
                // override. Until the inherited result is resolved for this
                // proposed state, don't reuse it as if it described the save.
                self.settings_compatibility_effective_mode = None;
                self.settings_compatibility_effective =
                    self.strings.compatibility_effective_unavailable();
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
                    self.settings_terminal_paste == mode,
                    self.settings_font_scale.multiplier(),
                )
                .clicked()
                {
                    self.settings_terminal_paste = mode;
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

        ui.add_space(10.0);
        ui.checkbox(
            &mut self.settings_refusal_notifications,
            self.strings.refusal_notifications_label(),
        );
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
