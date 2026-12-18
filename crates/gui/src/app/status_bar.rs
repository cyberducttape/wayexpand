//! Status bar and window title.

use crate::*;

impl GuiApp {
    /// Lasting notices above the status line: each stays, whatever the
    /// status line shows later, until the user closes it.
    pub(crate) fn render_notices(&mut self, root: &mut egui::Ui, palette: &Palette) {
        if self.notices.is_empty() {
            return;
        }
        let warning = Status::warning(String::new());
        let (text_color, _) = warning.colors(palette);
        let mut closed = None;
        egui::Panel::bottom("notices")
            .show_separator_line(true)
            .frame(
                egui::Frame::new()
                    .fill(warning.background(palette))
                    .inner_margin(egui::Margin::symmetric(18, 8))
                    .stroke(egui::Stroke::NONE),
            )
            .show(root, |ui| {
                for (index, notice) in self.notices.iter().enumerate() {
                    ui.horizontal(|ui| {
                        if ui.button(self.strings.close()).clicked() {
                            closed = Some(index);
                        }
                        ui.add(egui::Label::new(RichText::new(notice).color(text_color)).wrap());
                    });
                }
            });
        if let Some(index) = closed {
            self.notices.remove(index);
        }
    }

    /// The always-visible status line: the outcome of the last action on
    /// the left, and which configuration file this window is editing on the
    /// right, so a second instance opened on a different file is never
    /// mistaken for the first.
    pub(crate) fn render_status_bar(&mut self, root: &mut egui::Ui, palette: &Palette) {
        let (text_color, accent) = self.status.colors(palette);
        egui::Panel::bottom("status")
            .show_separator_line(true)
            .frame(
                egui::Frame::new()
                    .fill(self.status.background(palette))
                    .inner_margin(egui::Margin::symmetric(18, 8))
                    .stroke(egui::Stroke::NONE),
            )
            .show(root, |ui| {
                ui.horizontal(|ui| {
                    let (bar, _) = ui.allocate_exact_size(
                        egui::Vec2::new(3.0, ui.text_style_height(&egui::TextStyle::Body)),
                        egui::Sense::hover(),
                    );
                    if let Some(accent) = accent {
                        ui.painter()
                            .rect_filled(bar, egui::CornerRadius::same(2), accent);
                    }
                    // The idle message says something useful: whether the
                    // library on disk matches what is on screen.
                    let idle_text = (self.status.text() == self.strings.ready()).then(|| {
                        if self.draft_is_dirty() || self.failed_save.is_some() {
                            self.strings.unsaved_changes()
                        } else {
                            self.strings.all_changes_saved()
                        }
                    });
                    ui.label(
                        RichText::new(idle_text.unwrap_or_else(|| self.status.text()))
                            .color(text_color),
                    );
                    if self.diagnostics_running || self.pending_control > 0 {
                        ui.spinner();
                    }
                    if self.failed_save.is_some() {
                        ui.separator();
                        ui.label(
                            RichText::new(self.strings.unsaved_change_kept()).color(text_color),
                        );
                        let idle = !self.save_in_flight();
                        if ui
                            .add_enabled(idle, egui::Button::new(self.strings.retry_save()))
                            .clicked()
                        {
                            self.retry_failed_save();
                        }
                        if ui
                            .add_enabled(
                                idle,
                                egui::Button::new(self.strings.discard_unsaved_change()),
                            )
                            .clicked()
                        {
                            self.discard_failed_save();
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let full_path = self.path.display().to_string();
                        ui.add(
                            egui::Label::new(
                                RichText::new(home_relative_path(
                                    &self.path,
                                    env::var_os("HOME").as_deref(),
                                ))
                                .monospace()
                                .small()
                                .color(palette.muted),
                            )
                            .truncate(),
                        )
                        .on_hover_text(format!(
                            "{}\n{full_path}",
                            self.strings.configuration_file()
                        ));
                    });
                });
            });
    }

    /// Keeps the window title in step with which file is open and whether it
    /// has unsaved edits, the way any other editor does, instead of showing
    /// a constant application name.
    pub(crate) fn sync_window_title(&mut self, ctx: &egui::Context) {
        let name = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string());
        let title = if self.draft_is_dirty() {
            format!("• {name} — WayExpand")
        } else {
            format!("{name} — WayExpand")
        };
        if title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
    }
}
