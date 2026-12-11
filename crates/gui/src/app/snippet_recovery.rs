//! Diagnostics card for snippets the service kept after refusing them or
//! after output stopped part-way (`wayexpand recovery`). The service never
//! sends the texts here; the buttons ask it to copy one to the clipboard.

use crate::*;

impl GuiApp {
    /// Ask the service for a `recovery-*` action on the control worker.
    pub(crate) fn request_recovery(&mut self, command: String) {
        if let Some(sender) = self.runtime_sender.as_ref() {
            if sender
                .try_send(runtime::Request::Recovery { command })
                .is_err()
            {
                self.status = Status::warning(self.strings.background_queue_full());
            }
        }
    }

    pub(crate) fn finish_recovery(
        &mut self,
        command: &str,
        result: Result<serde_json::Value, String>,
    ) {
        let value = match result {
            Ok(value) => value,
            Err(_) if command == "recovery-status" => {
                // An older or stopped service: show nothing rather than a
                // stale list.
                self.recovery_items.clear();
                self.recovery_export_unavailable = None;
                return;
            }
            Err(error) => {
                self.status = Status::error(self.strings.snippet_recovery_unavailable(error));
                return;
            }
        };
        if command == "recovery-status" {
            self.recovery_items = value["items"].as_array().cloned().unwrap_or_default();
            let export = &value["clipboard_export"];
            self.recovery_export_unavailable = (export["available"] == false)
                .then(|| export["reason"].as_str().unwrap_or("unknown").to_owned());
            return;
        }
        if command.starts_with("recovery-copy") {
            self.status = match value["result"].as_str() {
                Some("copied") => Status::success(self.strings.snippet_recovery_copied()),
                Some("pending") => Status::warning(self.strings.snippet_recovery_pending()),
                Some("unsupported") => {
                    Status::warning(self.strings.snippet_recovery_no_clipboard())
                }
                Some("unavailable") => Status::warning(self.strings.snippet_recovery_gone()),
                _ => Status::error(self.strings.snippet_recovery_copy_failed(
                    value["reason"].as_str().unwrap_or("unknown").to_owned(),
                )),
            };
        }
        self.request_recovery("recovery-status".into());
    }

    pub(crate) fn render_recovery_card(&mut self, ui: &mut egui::Ui, palette: &Palette) {
        if self.recovery_items.is_empty() && self.recovery_export_unavailable.is_none() {
            return;
        }
        let exportable = self.recovery_export_unavailable.is_none();
        let mut command = None;
        theme::card(ui, palette, |ui| {
            ui.label(RichText::new(self.strings.snippet_recovery_title()).strong());
            if exportable {
                ui.label(RichText::new(self.strings.snippet_recovery_hint()).color(palette.muted));
            } else {
                ui.label(
                    RichText::new(self.strings.snippet_recovery_no_clipboard())
                        .color(palette.muted),
                );
            }
            for item in &self.recovery_items {
                let Some(id) = item["id"].as_u64() else {
                    continue;
                };
                ui.horizontal_wrapped(|ui| {
                    let reason = item["reason"].as_str().unwrap_or("");
                    let label = if reason == "interrupted" {
                        self.strings.snippet_recovery_reason_interrupted()
                    } else {
                        self.strings.snippet_recovery_reason_refused()
                    };
                    ui.label(format!("#{id} · {label}"));
                    if exportable
                        && item["snippet"] == true
                        && ui
                            .button(self.strings.snippet_recovery_copy_snippet())
                            .clicked()
                    {
                        command = Some(format!("recovery-copy snippet {id}"));
                    }
                    if exportable
                        && item["trigger"] == true
                        && ui
                            .button(self.strings.snippet_recovery_copy_trigger())
                            .clicked()
                    {
                        command = Some(format!("recovery-copy trigger {id}"));
                    }
                    if ui.button(self.strings.snippet_recovery_discard()).clicked() {
                        command = Some(format!("recovery-discard {id}"));
                    }
                });
            }
        });
        ui.add_space(8.0);
        if let Some(command) = command {
            self.request_recovery(command);
        }
    }
}
