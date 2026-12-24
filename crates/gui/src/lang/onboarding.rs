//! First-run guide and guided-setup text.

use super::{Language, Strings};

impl Strings {
    pub(crate) fn background_runtime_unavailable(
        &self,
        clipboard_allowed: bool,
        picker_available: bool,
    ) -> &'static str {
        match (self.lang, clipboard_allowed, picker_available) {
            (Language::English, true, true) => {
                "Desktop checks are unavailable, so automatic typing cannot be assessed. Quick Picker is ready for copy and paste; use Retry desktop checks below to restore setup."
            }
            (Language::German, true, true) => {
                "Die Desktop-Prüfungen sind nicht verfügbar, daher kann die automatische Eingabe nicht beurteilt werden. Der Schnellwähler ist zum Kopieren und Einfügen bereit. Wählen Sie unten „Desktop-Prüfungen erneut versuchen“, um die Einrichtung fortzusetzen."
            }
            (Language::Indonesian, true, true) => {
                "Pemeriksaan desktop tidak tersedia, sehingga pengetikan otomatis tidak dapat dinilai. Quick Picker siap untuk menyalin dan menempel; pilih Coba lagi pemeriksaan desktop di bawah untuk memulihkan penyiapan."
            }
            (Language::English, true, false) => {
                "Desktop checks are unavailable, so automatic typing cannot be assessed. Copying is allowed; add an eligible snippet or retry desktop checks below."
            }
            (Language::German, true, false) => {
                "Die Desktop-Prüfungen sind nicht verfügbar, daher kann die automatische Eingabe nicht beurteilt werden. Das Kopieren ist erlaubt; fügen Sie ein geeignetes Snippet hinzu oder wiederholen Sie unten die Desktop-Prüfungen."
            }
            (Language::Indonesian, true, false) => {
                "Pemeriksaan desktop tidak tersedia, sehingga pengetikan otomatis tidak dapat dinilai. Penyalinan diizinkan; tambahkan cuplikan yang memenuhi syarat atau coba lagi pemeriksaan desktop di bawah."
            }
            (Language::English, false, _) => {
                "The current policy blocks copying and pasting, so Quick Picker is unavailable. Retry desktop checks below or ask your administrator."
            }
            (Language::German, false, _) => {
                "Die aktuelle Richtlinie verhindert das Kopieren und Einfügen, daher ist der Schnellwähler nicht verfügbar. Wählen Sie unten „Desktop-Prüfungen erneut versuchen“ oder wenden Sie sich an die Administration."
            }
            (Language::Indonesian, false, _) => {
                "Kebijakan saat ini melarang penyalinan dan penempelan, sehingga Quick Picker tidak tersedia. Pilih Coba lagi pemeriksaan desktop di bawah atau hubungi administrator."
            }
        }
    }

    pub(crate) fn first_run_retry_background(&self) -> &'static str {
        match self.lang {
            Language::English => "Retry desktop checks",
            Language::German => "Desktop-Prüfungen erneut versuchen",
            Language::Indonesian => "Coba lagi pemeriksaan desktop",
        }
    }

    pub(crate) fn onboarding_no_automatic_route_help(
        &self,
        quick_picker_available: bool,
        clipboard_allowed: bool,
    ) -> &'static str {
        match (self.lang, quick_picker_available, clipboard_allowed) {
            (Language::English, true, _) => {
                "Your snippet library and the rest of WayExpand remain available. Use Quick Picker above to copy and paste, or review desktop compatibility details below."
            }
            (Language::German, true, _) => {
                "Ihre Snippet-Bibliothek und die übrigen WayExpand-Funktionen bleiben verfügbar. Verwenden Sie oben den Schnellwähler zum Kopieren und Einfügen oder prüfen Sie unten die Desktop-Kompatibilitätsdetails."
            }
            (Language::Indonesian, true, _) => {
                "Pustaka cuplikan dan fitur WayExpand lainnya tetap tersedia. Gunakan Quick Picker di atas untuk menyalin dan menempel, atau periksa detail kompatibilitas desktop di bawah."
            }
            (Language::English, false, true) => {
                "Add or import a snippet, or review the desktop compatibility details below."
            }
            (Language::German, false, true) => {
                "Fügen Sie ein Snippet hinzu oder importieren Sie eines, oder prüfen Sie unten die Desktop-Kompatibilitätsdetails."
            }
            (Language::Indonesian, false, true) => {
                "Tambahkan atau impor cuplikan, atau periksa detail kompatibilitas desktop di bawah."
            }
            (Language::English, false, false) => {
                "Current policy blocks copying. Ask your administrator to enable an approved option; your snippet library remains available."
            }
            (Language::German, false, false) => {
                "Die aktuelle Richtlinie verhindert das Kopieren. Bitten Sie die Administration um eine genehmigte Option; Ihre Snippet-Bibliothek bleibt verfügbar."
            }
            (Language::Indonesian, false, false) => {
                "Kebijakan saat ini memblokir penyalinan. Minta administrator mengaktifkan opsi yang disetujui; pustaka cuplikan Anda tetap tersedia."
            }
        }
    }

    pub(crate) fn status_picker_focus_unconfirmed(&self) -> &'static str {
        match self.lang {
            Language::English => {
                "Quick Picker may be open in another window, but WayExpand could not confirm it came to the front. Switch to it before finishing copy-only setup."
            }
            Language::German => {
                "Der Schnellwähler ist möglicherweise in einem anderen Fenster geöffnet, aber WayExpand konnte nicht bestätigen, dass er in den Vordergrund kam. Wechseln Sie zu ihm, bevor Sie die Nur-Kopieren-Einrichtung abschließen."
            }
            Language::Indonesian => {
                "Quick Picker mungkin terbuka di jendela lain, tetapi WayExpand tidak dapat memastikan jendela tersebut tampil di depan. Beralihlah ke sana sebelum menyelesaikan penyiapan salin-saja."
            }
        }
    }

    pub(crate) fn setup_outcome_not_saved(&self) -> &'static str {
        match self.lang {
            Language::English => {
                "The setup outcome could not be saved and may be asked again after restart."
            }
            Language::German => {
                "Das Einrichtungsergebnis konnte nicht gespeichert werden und wird nach einem Neustart möglicherweise erneut abgefragt."
            }
            Language::Indonesian => {
                "Hasil penyiapan tidak dapat disimpan dan mungkin akan ditanyakan lagi setelah dimulai ulang."
            }
        }
    }

    pub(crate) fn onboarding_snippet_capacity_reached(&self) -> &'static str {
        match self.lang {
            Language::English => {
                "Your library has reached the 10,000 snippet limit. Remove one snippet to create the test example."
            }
            Language::German => {
                "Ihre Bibliothek hat das Limit von 10.000 Snippets erreicht. Entfernen Sie ein Snippet, um das Testbeispiel zu erstellen."
            }
            Language::Indonesian => {
                "Pustaka Anda telah mencapai batas 10.000 cuplikan. Hapus satu cuplikan untuk membuat contoh uji."
            }
        }
    }

    pub(crate) fn onboarding_snippet_no_free_trigger(&self) -> &'static str {
        match self.lang {
            Language::English => {
                "One of your snippets would expand part of the way through every test trigger WayExpand tried (;hello, ;wxtest, :wxtest and numbered variants). Disable the snippet that overlaps them to create the test example."
            }
            Language::German => {
                "Eines Ihrer Snippets würde jeden Test-Auslöser, den WayExpand versucht hat (;hello, ;wxtest, :wxtest und nummerierte Varianten), vorzeitig erweitern. Deaktivieren Sie das Snippet, das sich mit ihnen überschneidet, um das Testbeispiel zu erstellen."
            }
            Language::Indonesian => {
                "Salah satu cuplikan Anda akan berekspansi di tengah setiap pemicu uji yang dicoba WayExpand (;hello, ;wxtest, :wxtest, dan varian bernomornya). Nonaktifkan cuplikan yang tumpang tindih dengannya untuk membuat contoh uji."
            }
        }
    }

    /// Describe the actual persisted consent mode. In particular, do not
    /// label `untracked-focus` as `tracked-focus`: users need to know which
    /// non-atomic replacement policy is already active before continuing.
    pub(crate) fn setup_consent_already(&self, mode: wayexpand_core::CompatibilityMode) -> String {
        let mode = self.compatibility_mode_option(mode);
        match self.lang {
            Language::English => {
                format!("Non-atomic text replacement is already enabled. Focus mode: {mode}.")
            }
            Language::German => format!(
                "Die nicht atomare Textersetzung ist bereits aktiviert. Fokusmodus: {mode}."
            ),
            Language::Indonesian => {
                format!("Penggantian teks non-atomik sudah aktif. Mode fokus: {mode}.")
            }
        }
    }

    pub(crate) fn desktop_compatibility_heading(&self) -> &'static str {
        match self.lang {
            Language::English => "Desktop compatibility before setup",
            Language::German => "Desktop-Kompatibilität vor der Einrichtung",
            Language::Indonesian => "Kompatibilitas desktop sebelum penyiapan",
        }
    }

    /// Current likely routes and evidence, shown before setup can request
    /// desktop integration or permissions. Headless coverage is never labeled
    /// as real-session certification.
    pub(crate) fn desktop_compatibility_rows(&self) -> [(&'static str, &'static str); 5] {
        match self.lang {
            Language::English => [
                (
                    "GNOME 46, 48, 50, 51",
                    "IBus + WayExpand extension; headless-tested, not certified on a real desktop.",
                ),
                (
                    "GNOME 49",
                    "Extension support is undeclared; German/French layout switching is unverified in a real session. Quick Picker can copy for manual paste.",
                ),
                (
                    "Other GNOME Shell majors",
                    "Extension support is undeclared and compatibility is unknown. Check the setup guide before enabling an integration; Quick Picker can copy for manual paste.",
                ),
                (
                    "KDE Plasma / Wayland",
                    "IBus setup is available; verify in each target app. No route is production-certified.",
                ),
                (
                    "Sway, Hyprland, other desktops",
                    "Experimental or session-dependent. Setup checks what is available; Quick Picker can copy for manual paste.",
                ),
            ],
            Language::German => [
                (
                    "GNOME 46, 48, 50, 51",
                    "IBus + WayExpand-Erweiterung; headless getestet, nicht auf einem echten Desktop zertifiziert.",
                ),
                (
                    "GNOME 49",
                    "Erweiterungsunterstützung ist nicht deklariert; deutsche/französische Layoutwechsel sind in einer realen Sitzung ungeprüft. Der Schnellwähler kann zum manuellen Einfügen kopieren.",
                ),
                (
                    "Andere GNOME-Shell-Hauptversionen",
                    "Erweiterungsunterstützung ist nicht deklariert und die Kompatibilität unbekannt. Prüfen Sie die Einrichtungsanleitung, bevor Sie eine Integration aktivieren; der Schnellwähler kann zum manuellen Einfügen kopieren.",
                ),
                (
                    "KDE Plasma / Wayland",
                    "IBus-Einrichtung ist verfügbar; testen Sie jede Zielanwendung. Kein Eingabeweg ist produktionszertifiziert.",
                ),
                (
                    "Sway, Hyprland, andere Desktops",
                    "Experimentell oder sitzungsabhängig. Die Einrichtung prüft verfügbare Wege; der Schnellwähler kann zum manuellen Einfügen kopieren.",
                ),
            ],
            Language::Indonesian => [
                (
                    "GNOME 46, 48, 50, 51",
                    "IBus + ekstensi WayExpand; diuji headless, belum tersertifikasi pada desktop nyata.",
                ),
                (
                    "GNOME 49",
                    "Dukungan ekstensi belum dinyatakan; pergantian tata letak Jerman/Prancis belum terverifikasi pada sesi nyata. Quick Picker dapat menyalin untuk ditempel manual.",
                ),
                (
                    "Versi utama GNOME Shell lainnya",
                    "Dukungan ekstensi belum dinyatakan dan kompatibilitas belum diketahui. Periksa panduan penyiapan sebelum mengaktifkan integrasi; Quick Picker dapat menyalin untuk ditempel manual.",
                ),
                (
                    "KDE Plasma / Wayland",
                    "Penyiapan IBus tersedia; uji di setiap aplikasi tujuan. Belum ada rute yang tersertifikasi untuk produksi.",
                ),
                (
                    "Sway, Hyprland, desktop lain",
                    "Eksperimental atau bergantung pada sesi. Penyiapan memeriksa rute yang tersedia; Quick Picker dapat menyalin untuk ditempel manual.",
                ),
            ],
        }
    }

    pub(crate) fn desktop_compatibility_version_hint(&self) -> &'static str {
        match self.lang {
            Language::English => "To check your GNOME Shell version, run `gnome-shell --version`.",
            Language::German => "Ihre GNOME-Shell-Version prüfen Sie mit `gnome-shell --version`.",
            Language::Indonesian => {
                "Periksa versi GNOME Shell dengan menjalankan `gnome-shell --version`."
            }
        }
    }

    pub(crate) fn desktop_compatibility_detected_version(&self, version: &str) -> String {
        match self.lang {
            Language::English => format!("Detected GNOME Shell version: {version}."),
            Language::German => format!("Erkannte GNOME-Shell-Version: {version}."),
            Language::Indonesian => format!("Versi GNOME Shell terdeteksi: {version}."),
        }
    }
}

impl Strings {
    pub(crate) fn form_field_error(&self, error: crate::app::FormFieldError) -> &'static str {
        use crate::app::FormFieldError as E;
        match (self.lang, error) {
            (Language::English, E::InvalidName) => {
                "Use a field name beginning with a lowercase letter, followed by lowercase letters, digits, or underscores (up to 64 characters)."
            }
            (Language::German, E::InvalidName) => {
                "Verwenden Sie einen Feldnamen, der mit einem Kleinbuchstaben beginnt und danach nur Kleinbuchstaben, Ziffern oder Unterstriche enthält (bis zu 64 Zeichen)."
            }
            (Language::Indonesian, E::InvalidName) => {
                "Gunakan nama kolom yang diawali huruf kecil, diikuti huruf kecil, angka, atau garis bawah (hingga 64 karakter)."
            }
            (Language::English, E::UnsafeDefault) => {
                "The default contains characters that cannot be represented safely in a form marker."
            }
            (Language::German, E::UnsafeDefault) => {
                "Der Standardwert enthält Zeichen, die sich in einer Formularmarkierung nicht sicher darstellen lassen."
            }
            (Language::Indonesian, E::UnsafeDefault) => {
                "Nilai bawaan berisi karakter yang tidak dapat dinyatakan dengan aman dalam penanda formulir."
            }
            (Language::English, E::InvalidChoices) => {
                "Enter 2–32 safe dropdown choices separated by commas."
            }
            (Language::German, E::InvalidChoices) => {
                "Geben Sie 2–32 sichere Auswahlwerte ein, durch Kommas getrennt."
            }
            (Language::Indonesian, E::InvalidChoices) => {
                "Masukkan 2–32 pilihan dropdown yang aman, dipisahkan koma."
            }
            (Language::English, E::DefaultNotAChoice) => {
                "The dropdown default must exactly match one of its choices."
            }
            (Language::German, E::DefaultNotAChoice) => {
                "Der Standardwert muss genau einem der Auswahlwerte entsprechen."
            }
            (Language::Indonesian, E::DefaultNotAChoice) => {
                "Nilai bawaan dropdown harus sama persis dengan salah satu pilihannya."
            }
        }
    }
}

// The three-step first-run guide: connect, create, test.

// The optional Quick Picker shortcut step.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_recovery_messages_follow_clipboard_policy_in_every_language() {
        for language in [Language::English, Language::German, Language::Indonesian] {
            let strings = Strings::new(language);
            let blocked = strings.background_runtime_unavailable(false, false);
            let (policy_warning, copy_guidance) = match language {
                Language::English => ("blocks copying", "Quick Picker is ready for copy and paste"),
                Language::German => ("verhindert das Kopieren", "Kopieren und Einfügen bereit"),
                Language::Indonesian => ("melarang penyalinan", "menyalin dan menempel"),
            };
            assert!(blocked.contains(policy_warning), "{language:?}: {blocked}");
            assert!(
                !blocked.contains(copy_guidance),
                "policy-blocked recovery must not offer copy guidance ({language:?}): {blocked}"
            );

            let available = strings.background_runtime_unavailable(true, true);
            let allowed_copy_guidance = match language {
                Language::English => "Quick Picker is ready for copy and paste",
                Language::German => "Kopieren und Einfügen bereit",
                Language::Indonesian => "Quick Picker siap untuk menyalin dan menempel",
            };
            assert!(
                available.contains(allowed_copy_guidance),
                "{language:?}: {available}"
            );

            let no_eligible_snippet = strings.background_runtime_unavailable(true, false);
            let add_snippet_guidance = match language {
                Language::English => "add an eligible snippet",
                Language::German => "geeignetes Snippet",
                Language::Indonesian => "cuplikan yang memenuhi syarat",
            };
            assert!(
                no_eligible_snippet.contains(add_snippet_guidance),
                "{language:?}: {no_eligible_snippet}"
            );
        }
    }

    #[test]
    fn resumable_setup_guidance_avoids_backend_names() {
        for language in [Language::English, Language::German, Language::Indonesian] {
            let strings = Strings::new(language);
            let text = format!(
                "{} {} {} {}",
                strings.gnome_resume_body(),
                strings.gnome_select_help(),
                strings.logout_to_finish_body_reopens(),
                strings.logout_to_finish_body_manual()
            );
            for backend_term in [
                "IBus",
                "GNOME",
                "input-source",
                "Eingabequellen",
                "sumber input",
            ] {
                assert!(
                    !text.contains(backend_term),
                    "resumable setup copy leaked {backend_term} in {language:?}: {text}"
                );
            }
            for internal_name in ["extension", "Erweiterung", "Ekstensi"] {
                assert!(
                    !text.contains(internal_name),
                    "resumable setup copy leaked {internal_name} in {language:?}: {text}"
                );
            }
        }
    }
}
