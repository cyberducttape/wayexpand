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
                self.recovery_instance = None;
                self.recovery_export_unavailable = None;
                self.recovery_export_temporary = None;
                return;
            }
            Err(error) => {
                self.status = Status::error(self.strings.snippet_recovery_unavailable(error));
                return;
            }
        };
        if command == "recovery-status" {
            self.recovery_items = value["items"].as_array().cloned().unwrap_or_default();
            self.recovery_instance = value["instance"].as_str().map(str::to_owned);
            self.recovery_status_at = Some(Instant::now());
            let export = &value["clipboard_export"];
            let reason = || export["reason"].as_str().unwrap_or("unknown").to_owned();
            // An older service sends only `available`; treat "not available"
            // without a state as unsupported, as it meant then.
            let state = export["state"]
                .as_str()
                .unwrap_or(match export["available"] {
                    serde_json::Value::Bool(false) => "unsupported",
                    _ => "available",
                });
            self.recovery_export_unavailable = (state == "unsupported").then(reason);
            self.recovery_export_temporary = (state == "temporarily-unavailable").then(reason);
            return;
        }
        if value["error"] == "stale-instance" {
            self.status = Status::warning(self.strings.snippet_recovery_stale());
        } else if command.starts_with("recovery-discard") {
            let discarded = value["discarded"].as_u64().unwrap_or(0);
            let unconfirmed = value["copies_unconfirmed"].as_u64().unwrap_or(0);
            // Copies stopped now, and copies that ended earlier.
            let offered = value["copies_already_offered"].as_u64().unwrap_or(0)
                + value["texts_offered_earlier"].as_u64().unwrap_or(0);
            // Both warnings can apply at once; neither hides the other.
            let mut warnings = Vec::new();
            if discarded == 0 {
                warnings.push(self.strings.snippet_recovery_discard_none().to_owned());
            }
            if unconfirmed > 0 {
                warnings.push(
                    self.strings
                        .snippet_recovery_discard_unconfirmed(unconfirmed),
                );
            }
            if offered > 0 {
                warnings.push(self.strings.snippet_recovery_discard_offered().to_owned());
            }
            self.status = if warnings.is_empty() {
                Status::success(self.strings.snippet_recovery_discarded())
            } else {
                Status::warning(warnings.join(" "))
            };
        } else if command.starts_with("recovery-copy") {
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
            self.recovery_refresh_at = None;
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
            if let Some(reason) = &self.recovery_export_temporary {
                ui.label(
                    RichText::new(self.strings.snippet_recovery_clipboard_temporary(reason))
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
                    if let Some(seconds) = self.recovery_seconds_left(item, Instant::now()) {
                        ui.label(
                            RichText::new(
                                self.strings
                                    .snippet_recovery_minutes_left(seconds.div_ceil(60)),
                            )
                            .color(palette.muted),
                        );
                    }
                    for (part, copy_label) in [
                        ("snippet", self.strings.snippet_recovery_copy_snippet()),
                        ("trigger", self.strings.snippet_recovery_copy_trigger()),
                    ] {
                        if !exportable || item[part] != true {
                            continue;
                        }
                        match item[format!("{part}_copy")].as_str().unwrap_or("idle") {
                            // One copy at a time per text: wait for this one.
                            "pending" => {
                                ui.add_enabled(
                                    false,
                                    egui::Button::new(self.strings.snippet_recovery_copy_pending()),
                                );
                            }
                            "failed" | "unconfirmed" => {
                                if ui.button(self.strings.snippet_recovery_retry()).clicked() {
                                    command = Some(format!("recovery-copy {part} {id}"));
                                }
                            }
                            _ => {
                                if ui.button(copy_label).clicked() {
                                    command = Some(format!("recovery-copy {part} {id}"));
                                }
                            }
                        }
                    }
                    if ui.button(self.strings.snippet_recovery_discard()).clicked() {
                        command = Some(format!("recovery-discard {id}"));
                    }
                });
                if let Some(failure) = item["copy_failure"].as_str() {
                    let unconfirmed = ["snippet_copy", "trigger_copy"]
                        .iter()
                        .any(|key| item[*key] == "unconfirmed");
                    let text = if unconfirmed {
                        self.strings.snippet_recovery_last_unconfirmed(failure)
                    } else {
                        self.strings.snippet_recovery_last_failed(failure)
                    };
                    ui.label(RichText::new(text).color(palette.muted));
                }
            }
        });
        ui.add_space(8.0);
        if let Some(command) = command {
            let command = match &self.recovery_instance {
                Some(instance) => format!("{command} instance={instance}"),
                None => command,
            };
            self.request_recovery(command);
        }
        // Ask the service again each second while a copy is pending, and
        // once an item's time is up, so the card shows outcomes and drops
        // expired items without the user doing anything.
        let now = Instant::now();
        let expired = self
            .recovery_items
            .iter()
            .any(|item| self.recovery_seconds_left(item, now) == Some(0));
        if self.recovery_copy_pending() || expired {
            if self.recovery_refresh_at.is_none_or(|at| now >= at) {
                self.recovery_refresh_at = Some(now + Duration::from_secs(1));
                self.request_recovery("recovery-status".into());
            }
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        } else {
            self.recovery_refresh_at = None;
            // Repaint when the shown minute count next changes, or an item
            // expires, whichever comes first.
            if let Some(next) = self
                .recovery_items
                .iter()
                .filter_map(|item| self.recovery_seconds_left(item, now))
                .map(|left| match left % 60 {
                    0 => 60,
                    rest => rest,
                })
                .min()
            {
                ui.ctx().request_repaint_after(Duration::from_secs(next));
            }
        }
    }

    /// An item's remaining lifetime now: what the service reported, less
    /// the time since that report on the local monotonic clock.
    pub(crate) fn recovery_seconds_left(
        &self,
        item: &serde_json::Value,
        now: Instant,
    ) -> Option<u64> {
        let reported = item["expires_in_seconds"].as_u64()?;
        let elapsed = self
            .recovery_status_at
            .map_or(0, |at| now.saturating_duration_since(at).as_secs());
        Some(reported.saturating_sub(elapsed))
    }

    /// Whether any recovery text has a copy awaiting confirmation.
    pub(crate) fn recovery_copy_pending(&self) -> bool {
        self.recovery_items
            .iter()
            .any(|item| item["snippet_copy"] == "pending" || item["trigger_copy"] == "pending")
    }
}
