//! Snippet form window (`wayexpand-gui --form SPEC`).
//!
//! The daemon starts this when a snippet with `{{field:...}}` or
//! `{{choice:...}}` markers is triggered. Tab moves between fields, Enter
//! submits, Escape (or closing the window) cancels. Submitted values are
//! printed to stdout as a JSON object keyed by field key and the process
//! exits 0; a cancel exits 1, and the daemon leaves the typed trigger alone.

use std::{
    io::Write,
    ops::{Deref, DerefMut},
    sync::{Arc, Mutex},
};

use eframe::egui::{self, RichText};
use serde::Deserialize;
use wayexpand_core::{CompiledTemplate, FormField, FormFieldKind, FormValues, TemplateContext};

use crate::theme::{self, Palette};

#[derive(Debug, Deserialize)]
pub(crate) struct FormSpec {
    pub(crate) title: String,
    pub(crate) fields: Vec<FormField>,
    #[serde(default)]
    pub(crate) preview_template: Option<String>,
    /// How the trigger was typed, when that applies to the inserted text.
    #[serde(default)]
    pub(crate) case_style: Option<wayexpand_core::CaseStyle>,
    #[serde(default)]
    pub(crate) context_notice: Option<String>,
}

type Outcome = Arc<Mutex<Option<FormValues>>>;

/// The live form buffer owns user-entered values and wipes them on cancel,
/// window close, construction failure, or after submission.
struct SensitiveFormFields(Vec<String>);

impl Deref for SensitiveFormFields {
    type Target = [String];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl DerefMut for SensitiveFormFields {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl Drop for SensitiveFormFields {
    fn drop(&mut self) {
        zeroize_form_values(&mut self.0);
    }
}

fn zeroize_form_values(values: &mut [String]) {
    for value in values {
        zeroize::Zeroize::zeroize(value);
    }
}

fn encode_form_values(values: &FormValues) -> serde_json::Result<wayexpand_core::SensitiveText> {
    serde_json::to_string(&**values).map(wayexpand_core::SensitiveText::from)
}

/// egui keeps editable text snapshots in the widget's undo history. Form
/// fields may contain secrets, so discard that history immediately after
/// each frame instead of retaining extra plaintext copies for Ctrl+Z.
fn clear_sensitive_text_undoer(ctx: &egui::Context, id: egui::Id) {
    if let Some(mut state) = egui::text_edit::TextEditState::load(ctx, id) {
        state.clear_undoer();
        state.store(ctx, id);
    }
}

pub(crate) struct FormApp {
    spec: FormSpec,
    values: SensitiveFormFields,
    palette: Palette,
    outcome: Outcome,
    focused_once: bool,
    error: Option<String>,
    date_months: Vec<Option<(i32, u32)>>,
    preview_template: Option<CompiledTemplate>,
    /// Whether Cancel had the keyboard focus in the last frame.
    cancel_focused: bool,
}

impl FormApp {
    pub(crate) fn new(spec: FormSpec, palette: Palette, outcome: Outcome) -> anyhow::Result<Self> {
        let values = SensitiveFormFields(initial_values(
            &spec.fields,
            wayexpand_core::today_local_date,
        )?);
        let date_months =
            initial_date_months(&spec.fields, &values, wayexpand_core::today_local_date)?;
        let preview_template = spec
            .preview_template
            .as_deref()
            .map(CompiledTemplate::compile)
            .transpose()
            .map_err(|error| anyhow::anyhow!("invalid form preview template: {error}"))?;
        Ok(Self {
            spec,
            values,
            palette,
            outcome,
            focused_once: false,
            error: None,
            date_months,
            preview_template,
            cancel_focused: false,
        })
    }

    fn submit(&mut self, ctx: &egui::Context) {
        for (field, value) in self.spec.fields.iter().zip(self.values.iter()) {
            if let Err(error) = field.validate_value(value) {
                self.error = Some(format!("{}: {error}", field.label));
                return;
            }
        }
        self.error = None;
        let mut values = FormValues::default();
        for (field, value) in self.spec.fields.iter().zip(self.values.iter_mut()) {
            values.insert(field.key.clone(), std::mem::take(value));
        }
        if let Ok(mut outcome) = self.outcome.lock() {
            *outcome = Some(values);
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

fn initial_values(
    fields: &[FormField],
    resolve_today: impl FnOnce() -> Result<String, wayexpand_core::DateError>,
) -> Result<Vec<String>, wayexpand_core::DateError> {
    let needs_today = fields
        .iter()
        .any(|field| matches!(&field.kind, FormFieldKind::Date { default } if default == "today"));
    let today = if needs_today {
        Some(resolve_today()?)
    } else {
        None
    };
    Ok(fields
        .iter()
        .map(|field| match &field.kind {
            FormFieldKind::Text { default } => default.clone(),
            FormFieldKind::Choice { options, default } => default
                .clone()
                .or_else(|| options.first().cloned())
                .unwrap_or_default(),
            FormFieldKind::Date { default } if default == "today" => today.clone().unwrap(),
            FormFieldKind::Date { default } => default.clone(),
        })
        .collect())
}

fn initial_date_months(
    fields: &[FormField],
    values: &[String],
    resolve_today: impl FnOnce() -> Result<String, wayexpand_core::DateError>,
) -> Result<Vec<Option<(i32, u32)>>, wayexpand_core::DateError> {
    if !fields
        .iter()
        .any(|field| matches!(&field.kind, FormFieldKind::Date { .. }))
    {
        return Ok(vec![None; fields.len()]);
    }

    let needs_fallback = fields.iter().zip(values).any(|(field, value)| {
        matches!(&field.kind, FormFieldKind::Date { .. }) && parse_date(value).is_none()
    });
    let fallback_month = if needs_fallback {
        let today = resolve_today()?;
        Some(
            parse_date(&today)
                .map(|(year, month, _)| (year, month))
                .ok_or(wayexpand_core::DateError::Unrepresentable)?,
        )
    } else {
        None
    };
    Ok(fields
        .iter()
        .zip(values)
        .map(|(field, value)| match &field.kind {
            FormFieldKind::Date { .. } => Some(parse_date(value).map_or_else(
                || fallback_month.expect("invalid date initialized current-month fallback"),
                |(year, month, _)| (year, month),
            )),
            _ => None,
        })
        .collect())
}

impl eframe::App for FormApp {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.render(root);
    }
}

impl FormApp {
    pub(crate) fn render(&mut self, root: &mut egui::Ui) {
        let ctx = root.ctx().clone();
        let (enter, escape) = ctx.input(|input| {
            (
                input.key_pressed(egui::Key::Enter),
                input.key_pressed(egui::Key::Escape),
            )
        });
        // An open choice list or calendar takes these keys itself: Enter
        // picks the highlighted entry and Escape closes it. Handled here,
        // Enter would submit the value shown before the pick.
        let popup_open = egui::Popup::is_any_open(&ctx);
        if (escape && !popup_open) || (enter && self.cancel_focused) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if enter && !popup_open {
            self.submit(&ctx);
            return;
        }
        let palette = self.palette;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(palette.background)
                    .inner_margin(egui::Margin::symmetric(18, 14)),
            )
            .show(root, |ui| {
                ui.label(
                    RichText::new(format!("Fill in {}", self.spec.title))
                        .strong()
                        .size(16.0),
                );
                ui.add_space(10.0);
                egui::Grid::new("form_fields")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        for (index, field) in self.spec.fields.iter().enumerate() {
                            ui.label(&field.label);
                            let value = &mut self.values[index];
                            match &field.kind {
                                FormFieldKind::Text { .. } => {
                                    let response = ui.add(
                                        egui::TextEdit::singleline(value)
                                            .margin(theme::FIELD_MARGIN)
                                            .desired_width(320.0),
                                    );
                                    clear_sensitive_text_undoer(ui.ctx(), response.id);
                                    if index == 0 && !self.focused_once {
                                        response.request_focus();
                                        self.focused_once = true;
                                    }
                                }
                                FormFieldKind::Choice { options, .. } => {
                                    egui::ComboBox::from_id_salt(("choice", index))
                                        .selected_text(value.as_str())
                                        .width(320.0)
                                        .show_ui(ui, |ui| {
                                            for option in options {
                                                let picked = ui
                                                    .selectable_value(
                                                        value,
                                                        option.clone(),
                                                        option.as_str(),
                                                    )
                                                    .clicked();
                                                // egui closes the list only
                                                // for a mouse click.
                                                if picked {
                                                    ui.close();
                                                }
                                            }
                                        });
                                }
                                FormFieldKind::Date { .. } => {
                                    if let Some(month) = self.date_months[index].as_mut() {
                                        date_picker(ui, value, month, index);
                                    }
                                }
                            }
                            ui.end_row();
                        }
                    });
                if let Some(context_notice) = &self.spec.context_notice {
                    ui.add_space(6.0);
                    ui.label(RichText::new(context_notice).strong());
                }
                if let Some(preview_template) = &self.preview_template {
                    let values: FormValues = self
                        .spec
                        .fields
                        .iter()
                        .zip(self.values.iter())
                        .map(|(field, value)| (field.key.clone(), value.clone()))
                        .collect();
                    let preview = preview_template
                        .render_with_cursor(&TemplateContext {
                            fields: Arc::new(values),
                            ..TemplateContext::default()
                        })
                        .map(|(rendered, _)| match self.spec.case_style {
                            Some(style) => style.apply(rendered.into()).into_string(),
                            None => rendered,
                        })
                        .unwrap_or_else(|_| {
                            "Complete valid fields to show the command preview.".into()
                        });
                    ui.add_space(8.0);
                    ui.label(RichText::new("Command preview · inserted as text only").strong());
                    let mut preview = zeroize::Zeroizing::new(preview);
                    let response = ui.add(
                        egui::TextEdit::multiline(&mut *preview)
                            .code_editor()
                            .desired_rows(3)
                            .desired_width(f32::INFINITY)
                            .interactive(false),
                    );
                    clear_sensitive_text_undoer(ui.ctx(), response.id);
                }
                ui.add_space(12.0);
                if let Some(error) = &self.error {
                    ui.label(RichText::new(error).color(palette.danger));
                }
                ui.horizontal(|ui| {
                    if theme::primary_button(ui, &palette, "Insert").clicked() {
                        self.submit(&ctx);
                    }
                    let cancel = theme::secondary_button(ui, &palette, "Cancel");
                    self.cancel_focused = cancel.has_focus();
                    if cancel.clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    ui.label(
                        RichText::new("Tab moves between fields · Enter inserts · Esc cancels")
                            .small()
                            .color(palette.muted),
                    );
                });
            });
    }
}

fn date_picker(ui: &mut egui::Ui, value: &mut String, month: &mut (i32, u32), index: usize) {
    let mut parsed = *month;
    let mut selection = None;
    ui.menu_button(value.clone(), |ui| {
        ui.horizontal(|ui| {
            if ui.small_button("‹").clicked() {
                if parsed.1 == 1 {
                    parsed.0 -= 1;
                    parsed.1 = 12;
                } else {
                    parsed.1 -= 1;
                }
                *month = parsed;
            }
            ui.label(format!("{}-{:02}", parsed.0, parsed.1));
            if ui.small_button("›").clicked() {
                if parsed.1 == 12 {
                    parsed.0 += 1;
                    parsed.1 = 1;
                } else {
                    parsed.1 += 1;
                }
                *month = parsed;
            }
        });
        egui::Grid::new(("date_calendar", index)).show(ui, |ui| {
            for label in ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"] {
                ui.label(label);
            }
            ui.end_row();
            let offset = weekday_monday(parsed.0, parsed.1);
            let days = days_in_month(parsed.0, parsed.1);
            let mut cell = 0;
            for _ in 0..offset {
                ui.label("");
                cell += 1;
            }
            for day in 1..=days {
                if ui.button(day.to_string()).clicked() {
                    selection = Some(format!("{:04}-{:02}-{:02}", parsed.0, parsed.1, day));
                    ui.close();
                }
                cell += 1;
                if cell % 7 == 0 {
                    ui.end_row();
                }
            }
        });
    });
    if let Some(selected) = selection {
        *value = selected;
    }
}

#[cfg(test)]
mod sensitive_text_tests {
    use super::clear_sensitive_text_undoer;

    #[test]
    fn sensitive_text_widget_history_is_removed_from_egui_state() {
        let context = egui::Context::default();
        let id = egui::Id::new("sensitive-form-field");
        let mut state = egui::text_edit::TextEditState::default();
        let mut undoer = state.undoer();
        let cursor = egui::text::CCursorRange::one(egui::text::CCursor::new(0));
        undoer.feed_state(0.0, &(cursor, "first secret".to_owned()));
        undoer.feed_state(2.0, &(cursor, "second secret".to_owned()));
        state.set_undoer(undoer);
        state.store(&context, id);

        clear_sensitive_text_undoer(&context, id);

        let state = egui::text_edit::TextEditState::load(&context, id).unwrap();
        assert_eq!(
            format!("{:?}", state.undoer()),
            "Undoer { undo count: 0, redo count: 0 }"
        );
    }
}

fn parse_date(value: &str) -> Option<(i32, u32, u32)> {
    if value.len() != 10
        || value.as_bytes().get(4) != Some(&b'-')
        || value.as_bytes().get(7) != Some(&b'-')
    {
        return None;
    }
    let mut parts = value.split('-');
    let date = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    if parts.next().is_some()
        || !(1..=12).contains(&date.1)
        || !(1..=days_in_month(date.0, date.1)).contains(&date.2)
    {
        return None;
    }
    Some(date)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

fn weekday_monday(year: i32, month: u32) -> usize {
    let offsets = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let adjusted = year - i32::from(month < 3);
    ((adjusted + adjusted / 4 - adjusted / 100 + adjusted / 400 + offsets[(month - 1) as usize] + 1)
        .rem_euclid(7) as usize
        + 6)
        % 7
}

/// Show the form; print the values and exit 0, or exit 1 on cancel.
pub(crate) fn run(spec_json: &str) -> anyhow::Result<()> {
    let spec: FormSpec = serde_json::from_str(spec_json)
        .map_err(|error| anyhow::anyhow!("invalid form specification: {error}"))?;
    if spec.fields.is_empty() || spec.fields.len() > 32 {
        anyhow::bail!("a form needs 1 to 32 fields");
    }
    let prefs = crate::settings::load_gui_prefs();
    let outcome: Outcome = Arc::default();
    let app_outcome = Arc::clone(&outcome);
    let height = 120.0 + 40.0 * spec.fields.len() as f32;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("WayExpand — Fill in snippet")
            .with_app_id("io.github.cyberducttape.WayExpand.Form")
            .with_inner_size([520.0, height.min(720.0)])
            .with_icon(crate::app_icon()),
        ..Default::default()
    };
    eframe::run_native(
        "WayExpand form",
        options,
        Box::new(move |creation_context| {
            crate::fonts::install(&creation_context.egui_ctx);
            theme::install_pack(
                &creation_context.egui_ctx,
                prefs.colorpack,
                prefs.font_scale,
            );
            let dark = prefs
                .dark_mode
                .unwrap_or_else(|| creation_context.egui_ctx.theme() == egui::Theme::Dark);
            creation_context.egui_ctx.set_theme(if dark {
                egui::ThemePreference::Dark
            } else {
                egui::ThemePreference::Light
            });
            Ok(Box::new(FormApp::new(
                spec,
                Palette::for_pack(prefs.colorpack, dark),
                app_outcome,
            )?))
        }),
    )
    .map_err(|error| anyhow::anyhow!("form failed: {error}"))?;
    let values = outcome.lock().ok().and_then(|mut outcome| outcome.take());
    match values {
        Some(values) => {
            let encoded = encode_form_values(&values)?;
            let stdout = std::io::stdout();
            let mut stdout = stdout.lock();
            stdout.write_all(encoded.as_bytes())?;
            stdout.write_all(b"\n")?;
            Ok(())
        }
        None => std::process::exit(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_buffers_zeroize_values_in_place() {
        let mut values = vec!["synthetic form password".to_owned()];
        let pointer = values[0].as_ptr();
        let length = values[0].len();

        zeroize_form_values(&mut values);

        let residual = unsafe { std::slice::from_raw_parts(pointer, length) };
        assert!(residual.iter().all(|byte| *byte == 0));
        assert!(values[0].is_empty());
    }

    #[test]
    fn submitted_form_json_uses_redacted_sensitive_storage() {
        let mut values = FormValues::default();
        values.insert("password".into(), "synthetic password".into());

        let encoded = encode_form_values(&values).unwrap();

        assert_eq!(
            serde_json::from_str::<std::collections::HashMap<String, String>>(&encoded).unwrap()
                ["password"],
            "synthetic password"
        );
        assert_eq!(format!("{encoded:?}"), "[REDACTED]");
    }

    #[test]
    fn calendar_grid_uses_monday_first_and_leap_days() {
        // 2024-02-01 was a Thursday (Monday-first column 3).
        assert_eq!(weekday_monday(2024, 2), 3);
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2100, 2), 28);
        assert_eq!(days_in_month(2000, 2), 29);
    }

    #[test]
    fn date_parser_requires_three_numeric_components() {
        assert_eq!(parse_date("2026-10-27"), Some((2026, 10, 27)));
        assert_eq!(parse_date("2026-10"), None);
        assert_eq!(parse_date("today"), None);
        assert_eq!(parse_date("2026-13-01"), None);
        assert_eq!(parse_date("2025-02-29"), None);
    }

    #[test]
    fn today_default_failure_prevents_form_initialization() {
        let fields = wayexpand_core::form_fields("{{datefield:incident_date}}")
            .expect("date form field should parse");
        assert_eq!(
            initial_values(&fields, || Err(wayexpand_core::DateError::Unrepresentable)),
            Err(wayexpand_core::DateError::Unrepresentable)
        );
    }

    #[test]
    fn calendar_month_uses_local_current_month_only_for_date_fields() {
        let fields =
            wayexpand_core::form_fields("{{field:service=example}} {{datefield:incident_date}}")
                .expect("mixed form fields should parse");
        let values = vec!["example".to_owned(), "not-a-date".to_owned()];
        assert_eq!(
            initial_date_months(&fields, &values, || Ok("2031-07-18".into())).unwrap(),
            vec![None, Some((2031, 7))]
        );
    }

    #[test]
    fn valid_date_does_not_depend_on_current_date_resolution() {
        let fields = wayexpand_core::form_fields("{{datefield:incident_date=2031-07-18}}")
            .expect("date form field should parse");
        let values = vec!["2031-07-18".to_owned()];
        assert_eq!(
            initial_date_months(&fields, &values, || {
                panic!("valid supplied date should not need a fallback")
            })
            .unwrap(),
            vec![Some((2031, 7))]
        );
    }

    #[test]
    fn forms_without_date_fields_do_not_resolve_calendar_state() {
        let fields = wayexpand_core::form_fields("{{field:service=example}}")
            .expect("text form field should parse");
        let values = vec!["example".to_owned()];
        assert_eq!(
            initial_date_months(&fields, &values, || {
                panic!("date resolver should not be called for a text-only form")
            })
            .unwrap(),
            vec![None]
        );
    }
}
