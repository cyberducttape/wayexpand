//! One plain-language problem and one action (see `app::next_step`).

use super::{Language, Strings};
use crate::app::{NextAction as Action, Problem};

impl Strings {
    pub(crate) fn why_focus_scope_pattern(&self) -> &'static str {
        use Language::{English as En, German as De, Indonesian as Id};
        match self.lang {
            En => "Trigger match: blocked because focused-app identity is unknown.",
            De => {
                "Trigger-Abgleich: gesperrt, weil die Identität der fokussierten Anwendung unbekannt ist."
            }
            Id => "Pencocokan pemicu: diblokir karena identitas aplikasi aktif tidak diketahui.",
        }
    }

    pub(crate) fn why_app_scope_pattern(&self) -> &'static str {
        use Language::{English as En, German as De, Indonesian as Id};
        match self.lang {
            En => {
                "Trigger match: blocked because this app is outside the active capture allowlist."
            }
            De => {
                "Trigger-Abgleich: gesperrt, weil diese App nicht in der aktiven Erfassungsliste steht."
            }
            Id => {
                "Pencocokan pemicu: diblokir karena aplikasi ini tidak ada dalam daftar izin penangkapan aktif."
            }
        }
    }

    pub(crate) fn why_app_scope_delivery(&self) -> &'static str {
        use Language::{English as En, German as De, Indonesian as Id};
        match self.lang {
            En => "Application text: no replacement output was attempted in this app.",
            De => "Anwendungstext: In dieser App wurde keine Ersetzung ausgegeben.",
            Id => "Teks aplikasi: tidak ada keluaran pengganti yang dicoba di aplikasi ini.",
        }
    }

    pub(crate) fn why_focus_scope_delivery(&self) -> &'static str {
        use Language::{English as En, German as De, Indonesian as Id};
        match self.lang {
            En => "Application text: no replacement output was attempted.",
            De => "Anwendungstext: Es wurde keine Ersetzung ausgegeben.",
            Id => "Teks aplikasi: tidak ada keluaran pengganti yang dicoba.",
        }
    }

    /// Evidence labels for a route that cannot currently deliver keystrokes.
    /// A prior real-app test or stale field event must not look like evidence
    /// that the currently blocked route is working.
    pub(crate) fn why_route_blocked_pattern(&self) -> &'static str {
        use Language::{English as En, German as De, Indonesian as Id};
        match self.lang {
            En => "Trigger match: not evaluated because the input route is not confirmed ready.",
            De => {
                "Trigger-Abgleich: nicht geprüft, weil der Eingabeweg nicht als bereit bestätigt ist."
            }
            Id => "Pencocokan pemicu: belum diperiksa karena rute input belum dipastikan siap.",
        }
    }

    pub(crate) fn why_route_blocked_delivery(&self) -> &'static str {
        use Language::{English as En, German as De, Indonesian as Id};
        match self.lang {
            En => "Application text: this diagnosis has no replacement attempt to verify.",
            De => {
                "Anwendungstext: Diese Diagnose enthält keinen Ersetzungsversuch zur Überprüfung."
            }
            Id => {
                "Teks aplikasi: diagnosis ini tidak memiliki percobaan penggantian untuk diverifikasi."
            }
        }
    }

    /// Content-free evidence for recent route activity. Matcher previews are
    /// intentionally excluded because they do not exercise application output.
    pub(crate) fn why_pattern_status(
        &self,
        ibus_route: bool,
        ibus_latest_match: Option<wayexpand_backend_ibus::telemetry::IbusLatestMatch>,
        recent_outcome: Option<wayexpand_core::OutcomeKind>,
    ) -> &'static str {
        use wayexpand_backend_ibus::telemetry::IbusLatestMatch as M;
        use Language::{English as En, German as De, Indonesian as Id};
        if ibus_route && ibus_latest_match == Some(M::NoMatch) {
            return match self.lang {
                En => "Trigger match: no trigger matched the latest input in this field.",
                De => "Trigger: im zuletzt geprüften Feld passte kein Trigger zur Eingabe.",
                Id => "Pemicu: tidak ada pemicu yang cocok dengan masukan terakhir di kolom ini.",
            };
        }
        if ibus_route && matches!(ibus_latest_match, Some(M::OutputSubmitted | M::Refused)) {
            return match self.lang {
                En => "Trigger match: WayExpand recognized a trigger in the focused IBus field.",
                De => "Trigger: WayExpand hat im fokussierten IBus-Feld einen Trigger erkannt.",
                Id => "Pemicu: WayExpand mengenali pemicu di kolom IBus yang aktif.",
            };
        }
        let matched = !ibus_route && recent_outcome.is_some();
        match (matched, self.lang) {
            (true, En) => "Trigger match: confirmed for a recent output transaction.",
            (true, De) => "Trigger: für einen kürzlichen Ausgabevorgang erkannt.",
            (true, Id) => "Pemicu: terkonfirmasi pada transaksi keluaran terbaru.",
            (false, En) => "Trigger match: not confirmed by recent typing evidence.",
            (false, De) => "Trigger: durch aktuelle Eingaben nicht bestätigt.",
            (false, Id) => "Pemicu: belum terkonfirmasi dari aktivitas mengetik terbaru.",
        }
    }

    pub(crate) fn why_delivery_status(
        &self,
        ibus_route: bool,
        ibus_latest_match: Option<wayexpand_backend_ibus::telemetry::IbusLatestMatch>,
        recent_outcome: Option<wayexpand_core::OutcomeKind>,
        application_delivery_verified: bool,
    ) -> &'static str {
        use wayexpand_backend_ibus::telemetry::IbusLatestMatch as M;
        use wayexpand_core::OutcomeKind as O;
        use Language::{English as En, German as De, Indonesian as Id};
        if ibus_route {
            match ibus_latest_match {
                Some(M::OutputSubmitted) => {
                    return match self.lang {
                        En => {
                            "Application text: output was submitted, but the result is unverified."
                        }
                        De => "Anwendungstext: Ausgabe gesendet, Ergebnis aber nicht bestätigt.",
                        Id => {
                            "Teks aplikasi: keluaran dikirim, tetapi hasilnya belum terverifikasi."
                        }
                    };
                }
                Some(M::Refused) => {
                    return match self.lang {
                        En => "Application text: replacement was refused before output.",
                        De => "Anwendungstext: Ersetzung vor der Ausgabe abgelehnt.",
                        Id => "Teks aplikasi: penggantian ditolak sebelum keluaran.",
                    };
                }
                Some(M::NoMatch) => {
                    return match self.lang {
                        En => "Application text: no output was attempted for the latest input.",
                        De => {
                            "Anwendungstext: für die letzte Eingabe wurde keine Ausgabe versucht."
                        }
                        Id => "Teks aplikasi: tidak ada keluaran untuk masukan terakhir.",
                    };
                }
                Some(M::Unknown) | None => {}
            }
        }
        let recent_outcome = if ibus_route { None } else { recent_outcome };
        if application_delivery_verified && recent_outcome.is_none() {
            return match self.lang {
                En => {
                    "This route: verified only in the application used for the real test; other apps are not verified."
                }
                De => {
                    "Dieser Eingabeweg: in dieser Sitzung nur in der getesteten Anwendung bestätigt; andere Apps sind nicht verifiziert."
                }
                Id => {
                    "Rute ini: sesi ini hanya terverifikasi di aplikasi yang diuji; aplikasi lain belum terverifikasi."
                }
            };
        }
        match (recent_outcome, self.lang) {
            (Some(O::Expanded | O::ExpandedCursorMisplaced), En) => {
                "Application text: output was submitted, but the result is unverified."
            }
            (Some(O::Expanded | O::ExpandedCursorMisplaced), De) => {
                "Anwendungstext: Ausgabe gesendet, Ergebnis aber nicht bestätigt."
            }
            (Some(O::Expanded | O::ExpandedCursorMisplaced), Id) => {
                "Teks aplikasi: keluaran dikirim, tetapi hasilnya belum terverifikasi."
            }
            (Some(O::ClipboardTransferObserved), En) => {
                "Application text: clipboard transfer completed, but the receiving application is unverified. Inspect before retrying."
            }
            (Some(O::ClipboardTransferObserved), De) => {
                "Anwendungstext: Zwischenablageübertragung abgeschlossen, empfangende Anwendung aber ungeprüft. Vor einem erneuten Versuch prüfen."
            }
            (Some(O::ClipboardTransferObserved), Id) => {
                "Teks aplikasi: transfer clipboard selesai, tetapi aplikasi penerima belum diketahui. Periksa sebelum mencoba lagi."
            }
            (Some(O::ClipboardTransferObservedCursorUnplaced), En) => {
                "Clipboard transfer completed, but cursor placement was skipped because the receiving application is unverified. Inspect before continuing."
            }
            (Some(O::ClipboardTransferObservedCursorUnplaced), De) => {
                "Zwischenablageübertragung abgeschlossen, aber die Cursorposition wurde übersprungen, da die empfangende Anwendung ungeprüft ist. Vor dem Weitermachen prüfen."
            }
            (Some(O::ClipboardTransferObservedCursorUnplaced), Id) => {
                "Transfer clipboard selesai, tetapi penempatan kursor dilewati karena aplikasi penerima belum diketahui. Periksa sebelum melanjutkan."
            }
            (Some(O::Unknown | O::Other), En) => {
                "Application text: delivery is uncertain; inspect it and do not retry."
            }
            (Some(O::Unknown | O::Other), De) => {
                "Anwendungstext: Ausgabe ungewiss; prüfen und nicht wiederholen."
            }
            (Some(O::Unknown | O::Other), Id) => {
                "Teks aplikasi: pengiriman tidak pasti; periksa dan jangan ulangi."
            }
            (Some(O::Partial), En) => {
                "Application text: possibly partial; inspect it and do not retry."
            }
            (Some(O::Partial), De) => {
                "Anwendungstext: möglicherweise unvollständig; prüfen und nicht wiederholen."
            }
            (Some(O::Partial), Id) => {
                "Teks aplikasi: mungkin tidak lengkap; periksa dan jangan ulangi."
            }
            (
                Some(
                    O::NotApplied
                    | O::BlockedByPolicy
                    | O::InterruptedByTyping
                    | O::SnippetActionFailed,
                ),
                En,
            ) => "Application text: replacement was not delivered.",
            (
                Some(
                    O::NotApplied
                    | O::BlockedByPolicy
                    | O::InterruptedByTyping
                    | O::SnippetActionFailed,
                ),
                De,
            ) => "Anwendungstext: Ersetzung wurde nicht gesendet.",
            (
                Some(
                    O::NotApplied
                    | O::BlockedByPolicy
                    | O::InterruptedByTyping
                    | O::SnippetActionFailed,
                ),
                Id,
            ) => "Teks aplikasi: penggantian tidak dikirim.",
            (None, En) => "Application text: no recent delivery is verified.",
            (None, De) => "Anwendungstext: keine aktuelle Ausgabe ist bestätigt.",
            (None, Id) => "Teks aplikasi: tidak ada keluaran terbaru yang terverifikasi.",
        }
    }

    pub fn problem_text(&self, problem: Problem) -> &'static str {
        use Language::{English as En, German as De, Indonesian as Id};
        match (problem, self.lang) {
            (Problem::InstallationIncomplete, En) => {
                "WayExpand found an installation or version mismatch that needs attention."
            }
            (Problem::InstallationIncomplete, De) => {
                "WayExpand hat eine Installations- oder Versionsabweichung gefunden, die geprüft werden muss."
            }
            (Problem::InstallationIncomplete, Id) => {
                "WayExpand menemukan masalah instalasi atau ketidakcocokan versi yang perlu diperiksa."
            }
            (Problem::ServiceOff, En) => "WayExpand is off, so snippets do not expand.",
            (Problem::ServiceOff, De) => {
                "WayExpand ist aus, deshalb werden Snippets nicht ersetzt."
            }
            (Problem::ServiceOff, Id) => "WayExpand mati, jadi cuplikan tidak diperluas.",
            (Problem::NoTypingRoute, En) => {
                "Only the Quick Picker and hotkeys are on: nothing reads what you type yet."
            }
            (Problem::NoTypingRoute, De) => {
                "Nur Schnellwähler und Tastenkürzel sind aktiv: Noch liest nichts mit, was Sie tippen."
            }
            (Problem::NoTypingRoute, Id) => {
                "Hanya Picker dan pintasan yang aktif: belum ada yang membaca ketikan Anda."
            }
            (Problem::NoEnabledExpansions, En) => {
                "WayExpand is receiving input, but the loaded configuration has no enabled keyboard expansions."
            }
            (Problem::NoEnabledExpansions, De) => {
                "WayExpand empfängt Eingaben, aber die geladene Konfiguration enthält keine aktivierten Tastatur-Erweiterungen."
            }
            (Problem::NoEnabledExpansions, Id) => {
                "WayExpand menerima input, tetapi konfigurasi yang dimuat tidak memiliki ekspansi keyboard yang aktif."
            }
            (Problem::Paused, En) => "Expansion is paused.",
            (Problem::Paused, De) => "Die Ersetzung ist pausiert.",
            (Problem::Paused, Id) => "Ekspansi dijeda.",
            (Problem::PermissionNeeded, En) => {
                "Your desktop has not yet allowed WayExpand to read and type text."
            }
            (Problem::PermissionNeeded, De) => {
                "Ihr Desktop hat WayExpand noch nicht erlaubt, Text zu lesen und zu tippen."
            }
            (Problem::PermissionNeeded, Id) => {
                "Desktop Anda belum mengizinkan WayExpand membaca dan mengetik teks."
            }
            (Problem::PermissionRevoked, En) => {
                "Your desktop withdrew WayExpand's permission to type."
            }
            (Problem::PermissionRevoked, De) => {
                "Ihr Desktop hat WayExpand die Erlaubnis zum Tippen entzogen."
            }
            (Problem::PermissionRevoked, Id) => {
                "Desktop Anda mencabut izin WayExpand untuk mengetik."
            }
            (Problem::RestartNeeded, En) => {
                "The running WayExpand service is from an older version."
            }
            (Problem::RestartNeeded, De) => {
                "Der laufende WayExpand-Dienst stammt aus einer älteren Version."
            }
            (Problem::RestartNeeded, Id) => {
                "Layanan WayExpand yang berjalan berasal dari versi lama."
            }
            (Problem::BuildUnknown, En) => {
                "WayExpand cannot verify the running service's version or status format."
            }
            (Problem::BuildUnknown, De) => {
                "WayExpand kann die Version oder das Statusformat des laufenden Dienstes nicht verifizieren."
            }
            (Problem::BuildUnknown, Id) => {
                "WayExpand tidak dapat memverifikasi versi atau format status layanan yang berjalan."
            }
            (Problem::InputSourceNotSetUp, En) => {
                "WayExpand is not set up as a GNOME input source yet."
            }
            (Problem::InputSourceNotSetUp, De) => {
                "WayExpand ist noch nicht als GNOME-Eingabequelle eingerichtet."
            }
            (Problem::InputSourceNotSetUp, Id) => {
                "WayExpand belum disiapkan sebagai sumber masukan GNOME."
            }
            (Problem::GnomeSourceStatusUnavailable, En) => {
                "WayExpand cannot verify GNOME's active input source; the source-status check is unavailable."
            }
            (Problem::GnomeSourceStatusUnavailable, De) => {
                "WayExpand kann GNOMEs aktive Eingabequelle nicht überprüfen; die Quellenstatusprüfung ist nicht verfügbar."
            }
            (Problem::GnomeSourceStatusUnavailable, Id) => {
                "WayExpand tidak dapat memverifikasi sumber input GNOME yang aktif; pemeriksaan status sumber tidak tersedia."
            }
            (Problem::IbusEngineNotRegistered, En) => {
                "IBus cannot find WayExpand's engine, so it cannot start the input method."
            }
            (Problem::IbusEngineNotRegistered, De) => {
                "IBus findet die WayExpand-Engine nicht und kann die Eingabemethode daher nicht starten."
            }
            (Problem::IbusEngineNotRegistered, Id) => {
                "IBus tidak menemukan mesin WayExpand, jadi metode input tidak dapat dimulai."
            }
            (Problem::IbusManifestScopeInvalid, En) => {
                "WayExpand's desktop integration is not installed safely: it points to a program in a personal folder, or other accounts could change its files. It needs a protected shared installation before WayExpand treats it as ready."
            }
            (Problem::IbusManifestScopeInvalid, De) => {
                "Die WayExpand-Desktopintegration ist nicht sicher installiert: Sie verweist auf ein Programm in einem persönlichen Ordner, oder andere Konten könnten ihre Dateien ändern. Sie benötigt eine geschützte gemeinsame Installation, bevor WayExpand sie als bereit betrachtet."
            }
            (Problem::IbusManifestScopeInvalid, Id) => {
                "Integrasi desktop WayExpand tidak terpasang dengan aman: integrasi ini menunjuk ke program di folder pribadi, atau akun lain dapat mengubah berkasnya. Integrasi ini perlu dipasang secara bersama dan terlindungi sebelum WayExpand menganggapnya siap."
            }
            (Problem::IbusDesktopRouteUnavailable, En) => {
                "KWin is not routing keyboard input through IBus, so WayExpand cannot receive typing on this route."
            }
            (Problem::IbusDesktopRouteUnavailable, De) => {
                "KWin leitet Tastatureingaben nicht über IBus weiter, daher kann WayExpand sie über diesen Weg nicht empfangen."
            }
            (Problem::IbusDesktopRouteUnavailable, Id) => {
                "KWin tidak mengarahkan input keyboard melalui IBus, jadi WayExpand tidak dapat menerima ketikan melalui rute ini."
            }
            (Problem::IbusDesktopRouteRecentlyCrashed, En) => {
                "KWin's IBus Wayland helper has crashed recently, although it is running now. Input delivery needs a live test."
            }
            (Problem::IbusDesktopRouteRecentlyCrashed, De) => {
                "KWins IBus-Wayland-Hilfsprogramm ist kürzlich abgestürzt, läuft jetzt aber wieder. Die Eingabe muss live getestet werden."
            }
            (Problem::IbusDesktopRouteRecentlyCrashed, Id) => {
                "Helper IBus Wayland milik KWin baru-baru ini mengalami crash, meski sekarang berjalan. Pengiriman input perlu diuji langsung."
            }
            (Problem::InputSourceNotSelected, En) => {
                "Text expansion is unavailable because WayExpand is not the selected input source."
            }
            (Problem::InputSourceNotSelected, De) => {
                "Texterweiterungen sind nicht verfügbar, weil WayExpand nicht als Eingabequelle ausgewählt ist."
            }
            (Problem::InputSourceNotSelected, Id) => {
                "Ekspansi teks tidak tersedia karena WayExpand bukan sumber input yang dipilih."
            }
            (Problem::InputStatusPending, En) => {
                "WayExpand cannot confirm the current input-method setup yet."
            }
            (Problem::InputStatusPending, De) => {
                "WayExpand kann die aktuelle Einrichtung der Eingabemethode noch nicht bestätigen."
            }
            (Problem::InputStatusPending, Id) => {
                "WayExpand belum dapat memastikan penyiapan metode input saat ini."
            }
            (Problem::IbusEngineUnavailable, En) => {
                "The selected WayExpand input source has no running engine."
            }
            (Problem::IbusEngineUnavailable, De) => {
                "Für die ausgewählte WayExpand-Eingabequelle läuft keine Engine."
            }
            (Problem::IbusEngineUnavailable, Id) => {
                "Sumber masukan WayExpand yang dipilih tidak memiliki mesin aktif."
            }
            (Problem::IbusInputNotObserved, En) => {
                "WayExpand is selected, but no focused IBus field has sent it typing to evaluate yet."
            }
            (Problem::IbusInputNotObserved, De) => {
                "WayExpand ist ausgewählt, aber noch kein fokussiertes IBus-Feld hat Eingaben zur Prüfung gesendet."
            }
            (Problem::IbusInputNotObserved, Id) => {
                "WayExpand dipilih, tetapi belum ada kolom IBus aktif yang mengirim ketikan untuk diperiksa."
            }
            (Problem::InputStatusStale, En) => "GNOME input status changed or is out of date.",
            (Problem::InputStatusStale, De) => {
                "Der GNOME-Eingabestatus hat sich geändert oder ist veraltet."
            }
            (Problem::InputStatusStale, Id) => {
                "Status masukan GNOME berubah atau sudah kedaluwarsa."
            }
            (Problem::ReplacementNotAllowed, En) => {
                "Replacing typed text on this desktop needs your approval first."
            }
            (Problem::ReplacementNotAllowed, De) => {
                "Das Ersetzen getippten Texts braucht auf diesem Desktop zuerst Ihre Zustimmung."
            }
            (Problem::ReplacementNotAllowed, Id) => {
                "Mengganti teks yang diketik di desktop ini perlu persetujuan Anda dulu."
            }
            (Problem::ReplacementConsentUnknown, En) => {
                "WayExpand could not confirm whether replacement is allowed."
            }
            (Problem::ReplacementConsentUnknown, De) => {
                "WayExpand konnte nicht bestätigen, ob Ersetzungen erlaubt sind."
            }
            (Problem::ReplacementConsentUnknown, Id) => {
                "WayExpand tidak dapat memastikan apakah penggantian diizinkan."
            }
            (Problem::Connecting, En) => "WayExpand is connecting to your desktop.",
            (Problem::Connecting, De) => "WayExpand verbindet sich mit Ihrem Desktop.",
            (Problem::Connecting, Id) => "WayExpand sedang terhubung ke desktop Anda.",
            (Problem::RouteFailed, En) => "WayExpand's selected typing route is not ready.",
            (Problem::RouteFailed, De) => {
                "Der ausgewählte Texteingabeweg von WayExpand ist nicht bereit."
            }
            (Problem::RouteFailed, Id) => "Rute pengetikan WayExpand yang dipilih belum siap.",
            (Problem::Unsupported, En) => {
                "This desktop does not let WayExpand replace typed text. You can still insert snippets with the Quick Picker."
            }
            (Problem::Unsupported, De) => {
                "Dieser Desktop erlaubt WayExpand nicht, getippten Text zu ersetzen. Snippets lassen sich weiter mit dem Schnellwähler einfügen."
            }
            (Problem::Unsupported, Id) => {
                "Desktop ini tidak mengizinkan WayExpand mengganti teks yang diketik. Anda tetap bisa menyisipkan cuplikan dengan Quick Picker."
            }
            (Problem::TerminalPreeditOff, En) => {
                "The focused field is a terminal. Terminals give WayExpand no text before the cursor, so it does not expand there unless experimental terminal support is on. This is a limit of the terminal, not a broken installation."
            }
            (Problem::TerminalPreeditOff, De) => {
                "Das fokussierte Feld ist ein Terminal. Terminals geben WayExpand keinen Text vor dem Cursor, daher ersetzt es dort nur mit der experimentellen Terminal-Unterstützung. Das ist eine Grenze des Terminals, keine fehlerhafte Installation."
            }
            (Problem::TerminalPreeditOff, Id) => {
                "Kolom yang difokuskan adalah terminal. Terminal tidak memberi WayExpand teks sebelum kursor, jadi WayExpand tidak mengganti teks di sana kecuali dukungan terminal eksperimental diaktifkan. Ini batasan terminal, bukan instalasi yang rusak."
            }
            (Problem::FieldCannotReplace, En) => {
                "In the most recently checked field, the application did not share enough nearby text for WayExpand to verify what a replacement would change. Automatic replacement is unavailable in that field. Use Quick Picker to copy a snippet, then paste it yourself."
            }
            (Problem::FieldCannotReplace, De) => {
                "Im zuletzt geprüften Feld hat die Anwendung WayExpand nicht genug Umgebungstext bereitgestellt, um die Änderung einer Ersetzung zu prüfen. Die automatische Ersetzung ist in diesem Feld nicht verfügbar. Kopieren Sie ein Snippet mit dem Schnellwähler und fügen Sie es selbst ein."
            }
            (Problem::FieldCannotReplace, Id) => {
                "Pada kolom yang terakhir diperiksa, aplikasi tidak memberikan cukup teks sekitar agar WayExpand dapat memeriksa perubahan penggantian. Penggantian otomatis tidak tersedia di kolom itu. Salin cuplikan dengan Quick Picker, lalu tempel sendiri."
            }
            (Problem::FieldTextMismatch, En) => {
                "WayExpand recognized a trigger, but the focused text or cursor did not match it, so replacement was refused."
            }
            (Problem::FieldTextMismatch, De) => {
                "WayExpand hat einen Trigger erkannt, aber Text oder Cursorposition passten nicht dazu. Die Ersetzung wurde abgelehnt."
            }
            (Problem::FieldTextMismatch, Id) => {
                "WayExpand mengenali pemicu, tetapi teks atau posisi kursor tidak cocok, jadi penggantian ditolak."
            }
            (Problem::FieldPolicyRefusal, En) => {
                "A policy or replacement limit refused this field's output; WayExpand did not submit it."
            }
            (Problem::FieldPolicyRefusal, De) => {
                "Eine Richtlinie oder Ersetzungsgrenze hat die Ausgabe für dieses Feld abgelehnt; WayExpand hat sie nicht gesendet."
            }
            (Problem::FieldPolicyRefusal, Id) => {
                "Kebijakan atau batas penggantian menolak keluaran untuk kolom ini; WayExpand tidak mengirimkannya."
            }
            (Problem::MultilineConsentRequired, En) => {
                "This snippet has line breaks or tabs, which WayExpand types through IBus preedit only after you allow multiline typing; the trigger was left as typed."
            }
            (Problem::MultilineConsentRequired, De) => {
                "Dieser Textbaustein enthält Zeilenumbrüche oder Tabulatoren, die WayExpand über die IBus-Vorbearbeitung erst eingibt, wenn Sie mehrzeiliges Tippen erlauben; der Auslöser blieb wie getippt."
            }
            (Problem::MultilineConsentRequired, Id) => {
                "Cuplikan ini berisi baris baru atau tab, yang hanya diketik WayExpand melalui praedit IBus setelah Anda mengizinkan pengetikan multibaris; pemicu dibiarkan seperti yang diketik."
            }
            (Problem::SnippetUnsupportedInPreedit, En) => {
                "This snippet runs a command, opens a form or uses a regex trigger, which WayExpand cannot apply through IBus preedit in this field; the trigger was left as typed."
            }
            (Problem::SnippetUnsupportedInPreedit, De) => {
                "Dieser Textbaustein führt einen Befehl aus, öffnet ein Formular oder nutzt einen Regex-Auslöser; das kann WayExpand in diesem Feld nicht über die IBus-Vorbearbeitung anwenden. Der Auslöser blieb wie getippt."
            }
            (Problem::SnippetUnsupportedInPreedit, Id) => {
                "Cuplikan ini menjalankan perintah, membuka formulir, atau memakai pemicu regex, yang tidak dapat diterapkan WayExpand melalui praedit IBus di kolom ini; pemicu dibiarkan seperti yang diketik."
            }
            (Problem::IbusFieldTypeUnknown, En) => {
                "IBus did not identify this as a normal text field, so WayExpand left capture off."
            }
            (Problem::IbusFieldTypeUnknown, De) => {
                "IBus hat dieses Feld nicht als normales Textfeld erkannt, deshalb blieb die Erfassung durch WayExpand ausgeschaltet."
            }
            (Problem::IbusFieldTypeUnknown, Id) => {
                "IBus tidak mengenali ini sebagai kolom teks biasa, jadi WayExpand tidak mengaktifkan penangkapan input."
            }
            (Problem::SensitiveField, En) => {
                "The last field was marked sensitive, so WayExpand intentionally did not capture or expand its typing."
            }
            (Problem::SensitiveField, De) => {
                "Das letzte Feld wurde als sensibel markiert. WayExpand hat dort absichtlich keine Eingaben erfasst oder erweitert."
            }
            (Problem::SensitiveField, Id) => {
                "Kolom terakhir ditandai sensitif, jadi WayExpand sengaja tidak menangkap atau memperluas ketikan di sana."
            }
            (Problem::TriggerNotMatched, En) => {
                "WayExpand received input, but no trigger matched the latest input in this field."
            }
            (Problem::TriggerNotMatched, De) => {
                "WayExpand hat Eingaben empfangen, aber im zuletzt geprüften Feld passte kein Trigger zur Eingabe."
            }
            (Problem::TriggerNotMatched, Id) => {
                "WayExpand menerima masukan, tetapi tidak ada pemicu yang cocok dengan masukan terakhir di kolom ini."
            }
            (Problem::TriggerMatchUnknown, En) => {
                "A real insertion was confirmed only in the application named by the earlier test. Recent activity in this field does not show whether your intended trigger matched. Check the snippet here, then test delivery in this application; a matcher preview cannot verify it."
            }
            (Problem::TriggerMatchUnknown, De) => {
                "Eine echte Einfügung wurde nur in der Anwendung bestätigt, die beim vorherigen Test genannt wurde. Die letzten Eingaben in diesem Feld zeigen nicht, ob Ihr gewünschter Trigger erkannt wurde. Prüfen Sie das Snippet und testen Sie die Ausgabe in dieser Anwendung; eine Matcher-Vorschau kann das nicht bestätigen."
            }
            (Problem::TriggerMatchUnknown, Id) => {
                "Penyisipan nyata hanya dikonfirmasi pada aplikasi yang disebut dalam tes sebelumnya. Aktivitas terbaru di kolom ini tidak menunjukkan apakah pemicu yang Anda maksud cocok. Periksa cuplikan lalu uji pengiriman di aplikasi ini; pratinjau matcher tidak dapat memverifikasinya."
            }
            (Problem::TerminalFocusUnknown, En) => {
                "The terminal-only route is failing closed because WayExpand cannot identify the currently focused application."
            }
            (Problem::TerminalFocusUnknown, De) => {
                "Der nur für Terminals konfigurierte Eingabeweg bleibt gesperrt, weil WayExpand die aktuell fokussierte Anwendung nicht erkennen kann."
            }
            (Problem::TerminalFocusUnknown, Id) => {
                "Rute khusus terminal ditutup dengan aman karena WayExpand tidak dapat mengenali aplikasi yang sedang aktif."
            }
            (Problem::ApplicationOutsideScope, En) => {
                "Automatic expansion is not enabled for this app on the current typing route."
            }
            (Problem::ApplicationOutsideScope, De) => {
                "Automatische Textersetzung ist für diese App über den aktuellen Eingabeweg nicht aktiviert."
            }
            (Problem::ApplicationOutsideScope, Id) => {
                "Ekspansi otomatis untuk aplikasi ini tidak diaktifkan pada rute pengetikan saat ini."
            }
            (Problem::ApplicationIdentityUnavailable, En) => {
                "This route cannot identify the focused app, so app-scoped expansion is paused."
            }
            (Problem::ApplicationIdentityUnavailable, De) => {
                "Dieser Eingabeweg kann die aktive App nicht erkennen. App-bezogene Erweiterungen sind deshalb pausiert."
            }
            (Problem::ApplicationIdentityUnavailable, Id) => {
                "Rute ini tidak dapat mengenali aplikasi yang aktif, jadi ekspansi khusus aplikasi dijeda."
            }
            (Problem::TerminalCompositorIdentity, En) => {
                "WayExpand cannot verify this terminal, so automatic expansion is paused here."
            }
            (Problem::TerminalCompositorIdentity, De) => {
                "WayExpand kann dieses Terminal nicht verifizieren. Automatische Textersetzung ist hier pausiert."
            }
            (Problem::TerminalCompositorIdentity, Id) => {
                "WayExpand tidak dapat memverifikasi terminal ini, jadi ekspansi otomatis dijeda di sini."
            }
            (Problem::ApplicationDeliveryUnverified, En) => {
                "The route is connected, but WayExpand has not verified that replacement text appears in an application."
            }
            (Problem::ApplicationDeliveryUnverified, De) => {
                "Die Verbindung steht, aber WayExpand hat nicht geprüft, ob Ersetzungstext in einer Anwendung erscheint."
            }
            (Problem::ApplicationDeliveryUnverified, Id) => {
                "Rute terhubung, tetapi WayExpand belum memverifikasi teks pengganti muncul di aplikasi."
            }
            (Problem::TerminalRouteNoInput, En) => {
                "No typing has reached WayExpand since this service started. It only handles your terminal apps."
            }
            (Problem::TerminalRouteNoInput, De) => {
                "Seit dem Start dieses Dienstes hat WayExpand keine Eingabe erhalten. Diese Route funktioniert nur in Ihren Terminal-Apps."
            }
            (Problem::TerminalRouteNoInput, Id) => {
                "Sejak layanan ini dimulai, WayExpand belum menerima ketikan. Rute ini hanya berfungsi di aplikasi terminal Anda."
            }
            (Problem::OutputUnverified, En) => {
                "WayExpand recognized the trigger and sent replacement output, but the application’s text was not verified."
            }
            (Problem::OutputUnverified, De) => {
                "WayExpand hat den Trigger erkannt und Ersatztext gesendet, aber der Anwendungstext wurde nicht geprüft."
            }
            (Problem::OutputUnverified, Id) => {
                "WayExpand mengenali pemicu dan mengirim teks pengganti, tetapi teks di aplikasi belum diverifikasi."
            }
            (Problem::PartialOutput, En) => {
                "WayExpand reports that only part of the replacement may have been written."
            }
            (Problem::PartialOutput, De) => {
                "WayExpand meldet, dass möglicherweise nur ein Teil der Ersetzung geschrieben wurde."
            }
            (Problem::PartialOutput, Id) => {
                "WayExpand melaporkan bahwa hanya sebagian teks pengganti yang mungkin tertulis."
            }
            (Problem::OutputNotApplied, En) => {
                "WayExpand refused the most recent expansion before it changed the field."
            }
            (Problem::OutputNotApplied, De) => {
                "WayExpand hat die letzte Ersetzung abgelehnt, bevor das Feld geändert wurde."
            }
            (Problem::OutputNotApplied, Id) => {
                "WayExpand menolak ekspansi terakhir sebelum mengubah kolom."
            }
            (Problem::OutputBlockedByPolicy, En) => {
                "A policy stopped the most recent expansion before output was sent."
            }
            (Problem::OutputBlockedByPolicy, De) => {
                "Eine Richtlinie hat die letzte Ersetzung gestoppt, bevor Text gesendet wurde."
            }
            (Problem::OutputBlockedByPolicy, Id) => {
                "Kebijakan menghentikan ekspansi terakhir sebelum teks dikirim."
            }
            (Problem::OutputInterrupted, En) => {
                "WayExpand stopped the most recent expansion because more typing arrived."
            }
            (Problem::OutputInterrupted, De) => {
                "WayExpand hat die letzte Ersetzung abgebrochen, weil weitere Eingaben ankamen."
            }
            (Problem::OutputInterrupted, Id) => {
                "WayExpand menghentikan ekspansi terakhir karena ada ketikan tambahan."
            }
            (Problem::SnippetActionFailed, En) => {
                "The most recent snippet's form or command failed before output was delivered."
            }
            (Problem::SnippetActionFailed, De) => {
                "Das Formular oder der Befehl des letzten Snippets ist vor der Ausgabe fehlgeschlagen."
            }
            (Problem::SnippetActionFailed, Id) => {
                "Formulir atau perintah cuplikan terakhir gagal sebelum keluaran dikirim."
            }
            (Problem::OutputStatusUnknown, En) => {
                "WayExpand recorded a recent output result that this version cannot classify."
            }
            (Problem::OutputStatusUnknown, De) => {
                "WayExpand hat ein aktuelles Ausgabeergebnis aufgezeichnet, das diese Version nicht einordnen kann."
            }
            (Problem::OutputStatusUnknown, Id) => {
                "WayExpand mencatat hasil keluaran terbaru yang tidak dapat diklasifikasikan versi ini."
            }
            (Problem::StatusUnknown, En) => {
                "WayExpand could not read the current service status, so it cannot tell whether typing is reaching it."
            }
            (Problem::StatusUnknown, De) => {
                "WayExpand konnte den aktuellen Dienststatus nicht lesen und kann daher nicht feststellen, ob Eingaben ankommen."
            }
            (Problem::StatusUnknown, Id) => {
                "WayExpand tidak dapat membaca status layanan saat ini, jadi belum dapat memastikan apakah ketikan diterima."
            }
            (Problem::RouteStatusUnknown, En) => {
                "The service is running, but the active typing route could not be identified."
            }
            (Problem::RouteStatusUnknown, De) => {
                "Der Dienst läuft, aber der aktive Eingabeweg konnte nicht ermittelt werden."
            }
            (Problem::RouteStatusUnknown, Id) => {
                "Layanan berjalan, tetapi rute pengetikan aktif tidak dapat diketahui."
            }
            (Problem::ProfileAssignmentsUnavailable, En) => {
                "The application profile assignment file cannot be read, so expansion is paused in every application."
            }
            (Problem::ProfileAssignmentsUnavailable, De) => {
                "Die Datei mit den Anwendungsprofil-Zuordnungen ist nicht lesbar, daher ist die Ersetzung in jeder Anwendung pausiert."
            }
            (Problem::ProfileAssignmentsUnavailable, Id) => {
                "Berkas penetapan profil aplikasi tidak dapat dibaca, jadi ekspansi dijeda di setiap aplikasi."
            }
        }
    }

    pub fn action_label(&self, action: Action) -> &'static str {
        use Language::{English as En, German as De, Indonesian as Id};
        match (action, self.lang) {
            (Action::RepairInstallation, En) => "Review safe repairs",
            (Action::RepairInstallation, De) => "Installationsreparatur prüfen",
            (Action::RepairInstallation, Id) => "Tinjau perbaikan instalasi",
            (Action::TurnOn, En) => "Turn on",
            (Action::TurnOn, De) => "Einschalten",
            (Action::TurnOn, Id) => "Aktifkan",
            (Action::Resume, En) => "Resume",
            (Action::Resume, De) => "Fortsetzen",
            (Action::Resume, Id) => "Lanjutkan",
            (Action::RunSetup, En) => "Fix with guided setup",
            (Action::RunSetup, De) => "Mit geführter Einrichtung beheben",
            (Action::RunSetup, Id) => "Perbaiki dengan penyiapan terpandu",
            (Action::ReconnectPortal, En) => "Reconnect desktop permission",
            (Action::ReconnectPortal, De) => "Desktop-Berechtigung erneut verbinden",
            (Action::ReconnectPortal, Id) => "Sambungkan kembali izin desktop",
            (Action::CheckUpgrade, En) => "Check versions and restart safely",
            (Action::CheckUpgrade, De) => "Versionen prüfen und sicher neu starten",
            (Action::CheckUpgrade, Id) => "Periksa versi dan mulai ulang dengan aman",
            (Action::SelectInputSource, En) => "Select WayExpand",
            (Action::SelectInputSource, De) => "WayExpand auswählen",
            (Action::SelectInputSource, Id) => "Pilih WayExpand",
            (Action::ReviewConsent, En) => "Review and allow",
            (Action::ReviewConsent, De) => "Prüfen und erlauben",
            (Action::ReviewConsent, Id) => "Tinjau dan izinkan",
            (Action::CheckAgain, En) => "Check again",
            (Action::CheckAgain, De) => "Erneut prüfen",
            (Action::CheckAgain, Id) => "Periksa lagi",
            (Action::QuickPicker, En) => "Copy a snippet…",
            (Action::QuickPicker, De) => "Snippet kopieren…",
            (Action::QuickPicker, Id) => "Salin cuplikan…",
            (Action::EditRawCaptureApps, En) => "Change allowed apps",
            (Action::EditRawCaptureApps, De) => "Zugelassene Apps ändern",
            (Action::EditRawCaptureApps, Id) => "Ubah aplikasi yang diizinkan",
            (Action::OpenMatcherPreview, En) => "Open Matcher Preview",
            (Action::OpenMatcherPreview, De) => "Matcher-Vorschau öffnen",
            (Action::OpenMatcherPreview, Id) => "Buka Pratinjau Matcher",
            (Action::TestInApplication, En) => "Test in an app",
            (Action::TestInApplication, De) => "In einer App testen",
            (Action::TestInApplication, Id) => "Uji di aplikasi",
            (Action::InspectText, En) => "Refresh diagnostics",
            (Action::InspectText, De) => "Diagnose aktualisieren",
            (Action::InspectText, Id) => "Perbarui diagnostik",
            (Action::OpenTerminalSetting, En) => "Terminal settings…",
            (Action::OpenTerminalSetting, De) => "Terminal-Einstellungen…",
            (Action::OpenTerminalSetting, Id) => "Pengaturan terminal…",
            (Action::ReviewSnippet, En) => "Back to snippets",
            (Action::ReviewSnippet, De) => "Zurück zu den Snippets",
            (Action::ReviewSnippet, Id) => "Kembali ke cuplikan",
        }
    }

    /// Short descriptions for the first-run guide and the main status banner.
    /// Keep backend and protocol names in Diagnostics, where users can get
    /// the exact repair details without making the primary screen harder to
    /// understand.
    pub(crate) fn user_problem_text(&self, problem: Problem) -> &'static str {
        use Language::{English as En, German as De, Indonesian as Id};
        match (problem, self.lang) {
            (Problem::InputSourceNotSetUp, En) => "Add WayExpand to your desktop's typing options.",
            (Problem::InputSourceNotSetUp, De) => {
                "Fügen Sie WayExpand zu den Eingabeoptionen Ihres Desktops hinzu."
            }
            (Problem::InputSourceNotSetUp, Id) => {
                "Tambahkan WayExpand ke opsi pengetikan desktop Anda."
            }
            (Problem::GnomeSourceStatusUnavailable, En) => {
                "WayExpand cannot check which typing option your desktop is using yet."
            }
            (Problem::GnomeSourceStatusUnavailable, De) => {
                "WayExpand kann noch nicht prüfen, welche Eingabeoption Ihr Desktop verwendet."
            }
            (Problem::GnomeSourceStatusUnavailable, Id) => {
                "WayExpand belum dapat memeriksa opsi pengetikan yang digunakan desktop Anda."
            }
            (Problem::IbusManifestScopeInvalid, En) => {
                "The desktop typing component needs a protected installation before it can be used."
            }
            (Problem::IbusManifestScopeInvalid, De) => {
                "Die Desktop-Texteingabe benötigt eine geschützte Installation, bevor sie verwendet werden kann."
            }
            (Problem::IbusManifestScopeInvalid, Id) => {
                "Komponen pengetikan desktop perlu dipasang dengan perlindungan sebelum digunakan."
            }
            (Problem::IbusDesktopRouteUnavailable, En) => {
                "This desktop is not sending keyboard input to WayExpand yet."
            }
            (Problem::IbusDesktopRouteUnavailable, De) => {
                "Dieser Desktop leitet Tastatureingaben noch nicht an WayExpand weiter."
            }
            (Problem::IbusDesktopRouteUnavailable, Id) => {
                "Desktop ini belum mengirim ketikan ke WayExpand."
            }
            (Problem::IbusDesktopRouteRecentlyCrashed, En) => {
                "The desktop typing component stopped recently. Test it before relying on expansion."
            }
            (Problem::IbusDesktopRouteRecentlyCrashed, De) => {
                "Die Desktop-Texteingabe wurde kürzlich unterbrochen. Testen Sie sie, bevor Sie sich auf Erweiterungen verlassen."
            }
            (Problem::IbusDesktopRouteRecentlyCrashed, Id) => {
                "Komponen pengetikan desktop sempat berhenti. Uji lagi sebelum mengandalkan ekspansi."
            }
            (Problem::IbusEngineNotRegistered, En) => {
                "Your desktop cannot find WayExpand's typing component yet."
            }
            (Problem::IbusEngineNotRegistered, De) => {
                "Ihr Desktop findet WayExpands Texteingabe noch nicht."
            }
            (Problem::IbusEngineNotRegistered, Id) => {
                "Desktop Anda belum menemukan komponen pengetikan WayExpand."
            }
            (Problem::InputSourceNotSelected, En) => {
                "Choose WayExpand in your desktop's typing options to use automatic expansion."
            }
            (Problem::InputSourceNotSelected, De) => {
                "Wählen Sie WayExpand in den Eingabeoptionen Ihres Desktops, um automatische Erweiterungen zu verwenden."
            }
            (Problem::InputSourceNotSelected, Id) => {
                "Pilih WayExpand di opsi pengetikan desktop untuk menggunakan ekspansi otomatis."
            }
            (Problem::InputStatusPending, En) => {
                "WayExpand is checking whether desktop typing is ready."
            }
            (Problem::InputStatusPending, De) => {
                "WayExpand prüft, ob die Desktop-Texteingabe bereit ist."
            }
            (Problem::InputStatusPending, Id) => {
                "WayExpand sedang memeriksa apakah pengetikan desktop siap."
            }
            (Problem::IbusEngineUnavailable, En) => {
                "WayExpand's desktop typing component is not running."
            }
            (Problem::IbusEngineUnavailable, De) => {
                "Die Desktop-Texteingabe von WayExpand läuft nicht."
            }
            (Problem::IbusEngineUnavailable, Id) => {
                "Komponen pengetikan desktop WayExpand tidak berjalan."
            }
            (Problem::IbusInputNotObserved, En) => {
                "WayExpand has not received typing from the current text field yet."
            }
            (Problem::IbusInputNotObserved, De) => {
                "WayExpand hat noch keine Eingabe aus dem aktuellen Textfeld erhalten."
            }
            (Problem::IbusInputNotObserved, Id) => {
                "WayExpand belum menerima ketikan dari kolom teks ini."
            }
            (Problem::InputStatusStale, En) => {
                "The desktop typing check is out of date. Run it again."
            }
            (Problem::InputStatusStale, De) => {
                "Die Prüfung der Desktop-Texteingabe ist veraltet. Führen Sie sie erneut aus."
            }
            (Problem::InputStatusStale, Id) => {
                "Pemeriksaan pengetikan desktop sudah usang. Jalankan lagi."
            }
            (Problem::IbusFieldTypeUnknown, En) => {
                "WayExpand cannot confirm this is a regular text field, so it left typing capture off."
            }
            (Problem::IbusFieldTypeUnknown, De) => {
                "WayExpand kann dieses Feld nicht als normales Textfeld bestätigen und hat die Eingabeerfassung ausgeschaltet."
            }
            (Problem::IbusFieldTypeUnknown, Id) => {
                "WayExpand tidak dapat memastikan kolom ini adalah kolom teks biasa, jadi penangkapan ketikan tetap mati."
            }
            (Problem::TerminalFocusUnknown, En) => {
                "WayExpand cannot confirm which app is active, so automatic expansion is paused. Use Quick Picker to copy and paste."
            }
            (Problem::TerminalFocusUnknown, De) => {
                "WayExpand kann die aktive App nicht bestätigen. Automatische Erweiterungen sind pausiert; verwenden Sie den Schnellwähler zum Kopieren und Einfügen."
            }
            (Problem::TerminalFocusUnknown, Id) => {
                "WayExpand tidak dapat memastikan aplikasi yang aktif, jadi ekspansi otomatis dijeda. Gunakan Quick Picker untuk menyalin dan menempel."
            }
            (Problem::ApplicationIdentityUnavailable, En) => {
                "WayExpand cannot identify the focused app. Automatic expansion stays paused to protect app-specific rules."
            }
            (Problem::ApplicationIdentityUnavailable, De) => {
                "WayExpand kann die aktive App nicht erkennen. Automatische Erweiterungen bleiben zum Schutz der App-Regeln pausiert."
            }
            (Problem::ApplicationIdentityUnavailable, Id) => {
                "WayExpand tidak dapat mengenali aplikasi yang aktif. Ekspansi otomatis tetap dijeda untuk melindungi aturan aplikasi."
            }
            (Problem::TerminalCompositorIdentity, En) => {
                "WayExpand cannot confirm which app is active, so automatic expansion is paused in this window."
            }
            (Problem::TerminalCompositorIdentity, De) => {
                "WayExpand kann die aktive App nicht bestätigen. Automatische Erweiterungen sind in diesem Fenster pausiert."
            }
            (Problem::TerminalCompositorIdentity, Id) => {
                "WayExpand tidak dapat memastikan aplikasi yang aktif, jadi ekspansi otomatis dijeda di jendela ini."
            }
            (Problem::RouteStatusUnknown, En) => {
                "WayExpand is running, but cannot identify the desktop typing option in use."
            }
            (Problem::RouteStatusUnknown, De) => {
                "WayExpand läuft, kann aber die verwendete Desktop-Texteingabe nicht erkennen."
            }
            (Problem::RouteStatusUnknown, Id) => {
                "WayExpand berjalan, tetapi tidak dapat mengenali opsi pengetikan desktop yang digunakan."
            }
            _ => self.problem_text(problem),
        }
    }

    /// Concise directions for the primary status banner. Detailed protocol
    /// and command-line steps remain in Diagnostics.
    pub(crate) fn user_next_step_instruction(
        &self,
        problem: Problem,
        gnome_ibus: bool,
    ) -> &'static str {
        use Language::{English as En, German as De, Indonesian as Id};
        match (problem, self.lang) {
            (Problem::InputSourceNotSetUp, En) => {
                "Use guided setup to add WayExpand to your desktop's typing options."
            }
            (Problem::InputSourceNotSetUp, De) => {
                "Fügen Sie WayExpand mit der geführten Einrichtung zu den Eingabeoptionen Ihres Desktops hinzu."
            }
            (Problem::InputSourceNotSetUp, Id) => {
                "Gunakan penyiapan terpandu untuk menambahkan WayExpand ke opsi pengetikan desktop."
            }
            (Problem::InputStatusPending, En) => {
                "Refresh desktop checks. Open Diagnostics for details if the status stays unknown."
            }
            (Problem::InputStatusPending, De) => {
                "Aktualisieren Sie die Desktop-Prüfungen. Bleibt der Status unbekannt, öffnen Sie die Diagnose."
            }
            (Problem::InputStatusPending, Id) => {
                "Perbarui pemeriksaan desktop. Buka Diagnostik jika status tetap tidak diketahui."
            }
            (Problem::InputStatusStale, En) => {
                "Refresh desktop checks before using automatic expansion."
            }
            (Problem::InputStatusStale, De) => {
                "Aktualisieren Sie die Desktop-Prüfungen, bevor Sie automatische Erweiterungen verwenden."
            }
            (Problem::InputStatusStale, Id) => {
                "Perbarui pemeriksaan desktop sebelum menggunakan ekspansi otomatis."
            }
            (Problem::ReplacementConsentUnknown, En) => {
                "Review the setup checks and refresh them before allowing automatic replacement."
            }
            (Problem::ReplacementConsentUnknown, De) => {
                "Prüfen und aktualisieren Sie die Einrichtung, bevor Sie automatische Ersetzungen erlauben."
            }
            (Problem::ReplacementConsentUnknown, Id) => {
                "Tinjau dan perbarui pemeriksaan penyiapan sebelum mengizinkan penggantian otomatis."
            }
            (Problem::IbusInputNotObserved, En) => {
                "Run the test below in a regular text field to check whether typing reaches WayExpand."
            }
            (Problem::IbusInputNotObserved, De) => {
                "Führen Sie den Test unten in einem normalen Textfeld aus, um zu prüfen, ob Eingaben WayExpand erreichen."
            }
            (Problem::IbusInputNotObserved, Id) => {
                "Jalankan tes di bawah pada kolom teks biasa untuk memeriksa apakah ketikan mencapai WayExpand."
            }
            (Problem::IbusFieldTypeUnknown, En) => {
                "Try the test in a regular text field. WayExpand left typing capture off because it could not confirm this field's type."
            }
            (Problem::IbusFieldTypeUnknown, De) => {
                "Testen Sie in einem normalen Textfeld. WayExpand hat die Eingabeerfassung ausgeschaltet, weil der Feldtyp nicht bestätigt werden konnte."
            }
            (Problem::IbusFieldTypeUnknown, Id) => {
                "Coba tes di kolom teks biasa. WayExpand membiarkan penangkapan ketikan mati karena jenis kolom ini tidak dapat dipastikan."
            }
            (Problem::TerminalFocusUnknown, En) => {
                "Use Quick Picker to copy and paste for now. Open Diagnostics for help restoring automatic expansion."
            }
            (Problem::TerminalFocusUnknown, De) => {
                "Verwenden Sie vorerst den Schnellwähler zum Kopieren und Einfügen. Die Diagnose hilft, automatische Erweiterungen wiederherzustellen."
            }
            (Problem::TerminalFocusUnknown, Id) => {
                "Untuk sementara, gunakan Quick Picker untuk menyalin dan menempel. Buka Diagnostik untuk memulihkan ekspansi otomatis."
            }
            (Problem::ApplicationOutsideScope, En) => {
                "Use Quick Picker to copy and paste here. Automatic expansion is limited to the apps you selected."
            }
            (Problem::ApplicationOutsideScope, De) => {
                "Verwenden Sie hier den Schnellwähler zum Kopieren und Einfügen. Automatische Erweiterungen gelten nur für ausgewählte Apps."
            }
            (Problem::ApplicationOutsideScope, Id) => {
                "Gunakan Quick Picker untuk menyalin dan menempel di sini. Ekspansi otomatis hanya berlaku pada aplikasi yang dipilih."
            }
            (Problem::ApplicationIdentityUnavailable, En) => {
                "Open an app in your allowed list, then run the real-app test there. If WayExpand still cannot identify it, use Quick Picker to copy and paste and open Diagnostics."
            }
            (Problem::ApplicationIdentityUnavailable, De) => {
                "Öffnen Sie eine App aus Ihrer Zulassungsliste und führen Sie dort den Anwendungstest aus. Erkennt WayExpand sie weiterhin nicht, verwenden Sie den Schnellwähler zum Kopieren und Einfügen und öffnen Sie die Diagnose."
            }
            (Problem::ApplicationIdentityUnavailable, Id) => {
                "Buka aplikasi yang ada dalam daftar izin, lalu jalankan tes aplikasi nyata di sana. Jika WayExpand tetap tidak mengenalinya, gunakan Quick Picker untuk menyalin dan menempel serta buka Diagnostik."
            }
            (Problem::InputSourceNotSelected, En) => {
                "Choose WayExpand in your desktop's typing settings, then run the test again."
            }
            (Problem::InputSourceNotSelected, De) => {
                "Wählen Sie WayExpand in den Eingabeeinstellungen Ihres Desktops und führen Sie den Test erneut aus."
            }
            (Problem::InputSourceNotSelected, Id) => {
                "Pilih WayExpand di pengaturan pengetikan desktop, lalu jalankan tes lagi."
            }
            (Problem::GnomeSourceStatusUnavailable, En) => {
                "Refresh desktop checks. Open Diagnostics for the detailed status error."
            }
            (Problem::GnomeSourceStatusUnavailable, De) => {
                "Aktualisieren Sie die Desktop-Prüfungen. Die Diagnose zeigt den genauen Statusfehler."
            }
            (Problem::GnomeSourceStatusUnavailable, Id) => {
                "Perbarui pemeriksaan desktop. Diagnostik menampilkan kesalahan status secara rinci."
            }
            (Problem::IbusManifestScopeInvalid, En) => {
                "Use guided setup to repair the desktop component's installation."
            }
            (Problem::IbusManifestScopeInvalid, De) => {
                "Reparieren Sie die Installation der Desktop-Komponente mit der geführten Einrichtung."
            }
            (Problem::IbusManifestScopeInvalid, Id) => {
                "Gunakan penyiapan terpandu untuk memperbaiki pemasangan komponen desktop."
            }
            (Problem::IbusDesktopRouteUnavailable, En) => {
                "Use guided setup to connect WayExpand to desktop typing, then test it."
            }
            (Problem::IbusDesktopRouteUnavailable, De) => {
                "Verbinden Sie WayExpand mit der Desktop-Texteingabe und testen Sie es anschließend."
            }
            (Problem::IbusDesktopRouteUnavailable, Id) => {
                "Hubungkan WayExpand ke pengetikan desktop dengan penyiapan terpandu, lalu uji."
            }
            (Problem::IbusDesktopRouteRecentlyCrashed, En) => {
                "Run the test below. If typing still does not arrive, open Diagnostics for recovery steps."
            }
            (Problem::IbusDesktopRouteRecentlyCrashed, De) => {
                "Führen Sie den Test unten aus. Wenn keine Eingabe ankommt, öffnen Sie die Diagnose für Wiederherstellungsschritte."
            }
            (Problem::IbusDesktopRouteRecentlyCrashed, Id) => {
                "Jalankan tes di bawah. Jika ketikan tetap tidak diterima, buka Diagnostik untuk langkah pemulihan."
            }
            (Problem::IbusEngineNotRegistered, En) => {
                "Use guided setup to finish installing the desktop typing component."
            }
            (Problem::IbusEngineNotRegistered, De) => {
                "Schließen Sie die Installation der Desktop-Texteingabe mit der geführten Einrichtung ab."
            }
            (Problem::IbusEngineNotRegistered, Id) => {
                "Selesaikan pemasangan komponen pengetikan desktop dengan penyiapan terpandu."
            }
            (Problem::IbusEngineUnavailable, En) => {
                "Use guided setup to reconnect desktop typing, then run the test again."
            }
            (Problem::IbusEngineUnavailable, De) => {
                "Verbinden Sie die Desktop-Texteingabe mit der geführten Einrichtung erneut und testen Sie sie."
            }
            (Problem::IbusEngineUnavailable, Id) => {
                "Sambungkan kembali pengetikan desktop dengan penyiapan terpandu, lalu uji lagi."
            }
            (Problem::TerminalCompositorIdentity, En) => {
                "Use Quick Picker to copy and paste in this terminal. Open Diagnostics for details."
            }
            (Problem::TerminalCompositorIdentity, De) => {
                "Verwenden Sie in diesem Terminal den Schnellwähler zum Kopieren und Einfügen. Details finden Sie in der Diagnose."
            }
            (Problem::TerminalCompositorIdentity, Id) => {
                "Gunakan Quick Picker untuk menyalin dan menempel di terminal ini. Buka Diagnostik untuk detailnya."
            }
            (Problem::RouteStatusUnknown, En) => {
                "Refresh desktop checks. Open Diagnostics to see why the active typing option is unknown."
            }
            (Problem::RouteStatusUnknown, De) => {
                "Aktualisieren Sie die Desktop-Prüfungen. Die Diagnose erklärt, warum die aktive Eingabeoption unbekannt ist."
            }
            (Problem::RouteStatusUnknown, Id) => {
                "Perbarui pemeriksaan desktop. Buka Diagnostik untuk mengetahui opsi pengetikan aktif yang belum diketahui."
            }
            _ => self.next_step_instruction(problem, gnome_ibus),
        }
    }

    /// The concrete follow-up for the one prioritized diagnosis. Keep this
    /// separate from the button label: some problems need a user action in
    /// the desktop before the button's live test can be meaningful.
    pub fn next_step_instruction(&self, problem: Problem, gnome_ibus: bool) -> &'static str {
        use Language::{English as En, German as De, Indonesian as Id};
        match (problem, self.lang) {
            (Problem::InstallationIncomplete, En) => {
                "Run the read-only installation and version check. It identifies missing components or a CLI/daemon mismatch before offering a repair."
            }
            (Problem::InstallationIncomplete, De) => {
                "Führen Sie die schreibgeschützte Installations- und Versionsprüfung aus. Sie erkennt fehlende Komponenten oder eine CLI/Dienst-Abweichung, bevor sie eine Reparatur anbietet."
            }
            (Problem::InstallationIncomplete, Id) => {
                "Jalankan pemeriksaan instalasi dan versi yang hanya membaca. Laporan menunjukkan komponen yang hilang atau ketidakcocokan CLI/daemon sebelum menawarkan perbaikan."
            }
            (Problem::RestartNeeded, En) => {
                "Run the read-only version check first. It verifies which installation owns the daemon and only offers a restart when it identifies the matching user service."
            }
            (Problem::RestartNeeded, De) => {
                "Führen Sie zuerst die schreibgeschützte Versionsprüfung aus. Sie ermittelt die zuständige Installation und bietet einen Neustart nur für den passenden Benutzerdienst an."
            }
            (Problem::RestartNeeded, Id) => {
                "Jalankan pemeriksaan versi hanya-baca terlebih dahulu. Pemeriksaan ini memastikan instalasi yang memiliki daemon dan hanya menawarkan mulai ulang jika layanan pengguna yang tepat ditemukan."
            }
            (Problem::BuildUnknown, En) => {
                "The daemon build cannot be verified. Run the read-only version check and follow its installation-specific next step; do not restart an unidentified service."
            }
            (Problem::BuildUnknown, De) => {
                "Der Daemon-Build kann nicht verifiziert werden. Führen Sie die schreibgeschützte Versionsprüfung aus und folgen Sie dem installationsspezifischen Hinweis. Starten Sie keinen nicht zugeordneten Dienst neu."
            }
            (Problem::BuildUnknown, Id) => {
                "Build daemon tidak dapat diverifikasi. Jalankan pemeriksaan versi hanya-baca dan ikuti langkah sesuai instalasi; jangan mulai ulang layanan yang tidak teridentifikasi."
            }
            (Problem::Paused, En) => {
                "Select Resume in the menu at the top of the window, then retry your trigger. Quick Picker remains available for copy and paste."
            }
            (Problem::Paused, De) => {
                "Wählen Sie oben im Fenstermenü „Fortsetzen“ und versuchen Sie den Trigger erneut. Der Schnellwähler bleibt zum Kopieren und Einfügen verfügbar."
            }
            (Problem::Paused, Id) => {
                "Pilih Lanjutkan di menu bagian atas jendela, lalu coba pemicu lagi. Quick Picker tetap tersedia untuk menyalin dan menempel."
            }
            (Problem::InputStatusPending, En) => {
                "Refresh this check. If it remains unknown, open Diagnostics → IBus to see which registration, selection, engine, or consent check needs attention. Quick Picker can copy a snippet for manual paste meanwhile."
            }
            (Problem::InputStatusPending, De) => {
                "Aktualisieren Sie diese Prüfung. Bleibt der Status unbekannt, öffnen Sie Diagnose → IBus, um zu sehen, ob Registrierung, Auswahl, Engine oder Zustimmung betroffen ist. Bis dahin kann der Schnellwähler ein Snippet zum manuellen Einfügen kopieren."
            }
            (Problem::InputStatusPending, Id) => {
                "Perbarui pemeriksaan ini. Jika tetap tidak diketahui, buka Diagnostik → IBus untuk melihat pemeriksaan pendaftaran, pemilihan, mesin, atau izin yang perlu ditangani. Sementara itu, Quick Picker dapat menyalin cuplikan untuk ditempel manual."
            }
            (Problem::ReplacementConsentUnknown, En) => {
                "Open Diagnostics → IBus and run `wayexpand validate` to resolve the unreadable configuration or policy check. Refresh this diagnosis before enabling replacement."
            }
            (Problem::ReplacementConsentUnknown, De) => {
                "Öffnen Sie Diagnose → IBus und führen Sie `wayexpand validate` aus, um die nicht lesbare Konfigurations- oder Richtlinienprüfung zu beheben. Aktualisieren Sie die Diagnose, bevor Sie Ersetzungen erlauben."
            }
            (Problem::ReplacementConsentUnknown, Id) => {
                "Buka Diagnostik → IBus dan jalankan `wayexpand validate` untuk memperbaiki pemeriksaan konfigurasi atau kebijakan yang tidak terbaca. Perbarui diagnosis sebelum mengaktifkan penggantian."
            }
            (Problem::IbusInputNotObserved, En) => {
                "Run the real-application test below in a normal text field. It reports input capture separately from trigger matching and visible replacement, so you can see which stage failed."
            }
            (Problem::IbusInputNotObserved, De) => {
                "Führen Sie unten den Anwendungstest in einem normalen Textfeld aus. Er zeigt Eingabeerfassung, Trigger-Erkennung und sichtbare Ersetzung getrennt, damit die fehlerhafte Stufe erkennbar ist."
            }
            (Problem::IbusInputNotObserved, Id) => {
                "Jalankan tes aplikasi nyata di bawah dalam kolom teks biasa. Hasilnya memisahkan penangkapan input, pencocokan pemicu, dan penggantian yang terlihat agar tahap yang gagal jelas."
            }
            (Problem::TriggerNotMatched, En) => {
                "Telemetry does not record which trigger you intended or this field's app identity. If that input was part of your trigger, select the snippet and check its exact trigger, enabled state, match mode, and app filters in Matcher Preview. A preview match still needs a real-app typing test to verify delivery."
            }
            (Problem::TriggerNotMatched, De) => {
                "Die Diagnose speichert weder Ihren beabsichtigten Trigger noch die App-Identität dieses Felds. Falls diese Eingabe Teil Ihres Triggers war, prüfen Sie im Snippet den exakten Trigger, Aktivierungsstatus, Abgleichmodus und App-Filter. Ein Vorschau-Treffer muss anschließend in einer echten Anwendung getestet werden."
            }
            (Problem::TriggerNotMatched, Id) => {
                "Telemetri tidak menyimpan pemicu yang Anda maksud atau identitas aplikasi kolom ini. Jika masukan itu bagian dari pemicu, periksa pemicu persis, status aktif, mode pencocokan, dan filter aplikasi di cuplikan. Kecocokan pratinjau tetap perlu diuji di aplikasi nyata untuk memastikan teks terkirim."
            }
            (Problem::NoEnabledExpansions, En) => {
                "Open Snippets, enable a keyboard expansion or create a text expansion, and save. WayExpand reloads after saving; follow any reload warning, then type its trigger in the affected app and verify the visible replacement."
            }
            (Problem::NoEnabledExpansions, De) => {
                "Öffnen Sie Snippets, aktivieren oder erstellen Sie eine Tastatur-Erweiterung und speichern Sie. WayExpand lädt danach neu. Folgen Sie einem angezeigten Ladefehler, geben Sie anschließend den Trigger in der betroffenen App ein und prüfen Sie den sichtbaren Ersatz."
            }
            (Problem::NoEnabledExpansions, Id) => {
                "Buka Cuplikan, aktifkan ekspansi keyboard atau buat ekspansi teks, lalu simpan. WayExpand akan memuat ulang setelah disimpan; ikuti peringatan jika pemuatan gagal, lalu ketik pemicunya di aplikasi terkait dan pastikan teks penggantinya terlihat."
            }
            (Problem::TriggerMatchUnknown, En) => {
                "Select the intended snippet and check its exact trigger, enabled state, match mode, and app filters in Matcher Preview. If it matches, type that trigger in this app; the preview does not prove text delivery."
            }
            (Problem::TriggerMatchUnknown, De) => {
                "Wählen Sie das gewünschte Snippet und prüfen Sie Trigger, Aktivierung, Abgleichmodus und App-Filter in der Matcher-Vorschau. Geben Sie den Trigger anschließend in dieser App ein; die Vorschau bestätigt keine Textübertragung."
            }
            (Problem::TriggerMatchUnknown, Id) => {
                "Pilih cuplikan yang dimaksud dan periksa pemicu, status aktif, mode pencocokan, serta filter aplikasi di Pratinjau Matcher. Jika cocok, ketik pemicu itu di aplikasi ini; pratinjau tidak membuktikan teks terkirim."
            }
            (Problem::TerminalFocusUnknown, En) => {
                "Immediate workaround: open Quick Picker, copy the snippet, and paste it in the terminal. Automatic matching is blocked until WayExpand can identify the focused app. To diagnose that, focus the terminal and run `wayexpand debug --focused-app-id --json`; if `focused_app_id` is null, follow its problem ID and suggested action. Do not allowlist a compositor or window title. Retest once a verified terminal app ID is available."
            }
            (Problem::TerminalFocusUnknown, De) => {
                "Sofortige Umgehung: Öffnen Sie den Schnellwähler, kopieren Sie das Snippet und fügen Sie es im Terminal ein. Der automatische Abgleich bleibt gesperrt, bis WayExpand die fokussierte Anwendung erkennt. Zur Diagnose fokussieren Sie das Terminal und führen `wayexpand debug --focused-app-id --json` aus. Ist `focused_app_id` null, folgen Sie der Problem-ID und Handlungsempfehlung. Nehmen Sie weder einen Compositor noch einen Fenstertitel in die Zulassungsliste auf. Testen Sie erneut, sobald eine verifizierte Terminal-App-ID verfügbar ist."
            }
            (Problem::TerminalFocusUnknown, Id) => {
                "Solusi sementara: buka Quick Picker, salin cuplikan, lalu tempelkan di terminal. Pencocokan otomatis diblokir sampai WayExpand dapat mengenali aplikasi yang aktif. Untuk mendiagnosisnya, fokuskan terminal dan jalankan `wayexpand debug --focused-app-id --json`; jika `focused_app_id` bernilai null, ikuti ID masalah dan saran tindakannya. Jangan izinkan compositor atau judul jendela. Uji kembali setelah ID aplikasi terminal terverifikasi tersedia."
            }
            (Problem::ApplicationIdentityUnavailable, En) => {
                "Open an application selected in the route's allowlist and use Test in Application. If matching remains paused, Quick Picker can copy a snippet for manual paste; open Diagnostics → Focus to inspect the identity result. Do not add a compositor or window title as an app rule."
            }
            (Problem::ApplicationIdentityUnavailable, De) => {
                "Öffnen Sie eine Anwendung aus der Zulassungsliste und verwenden Sie Anwendung testen. Bleibt der Abgleich pausiert, können Sie ein Snippet mit dem Schnellwähler kopieren; Diagnose → Fokus zeigt das Erkennungsergebnis. Nehmen Sie weder Compositor noch Fenstertitel als App-Regel auf."
            }
            (Problem::ApplicationIdentityUnavailable, Id) => {
                "Buka aplikasi dalam daftar izin rute dan pilih Uji di Aplikasi. Jika pencocokan tetap dijeda, Quick Picker dapat menyalin cuplikan untuk ditempel manual; Diagnostik → Fokus menunjukkan hasil identitas. Jangan menambahkan compositor atau judul jendela sebagai aturan aplikasi."
            }
            (Problem::ApplicationOutsideScope, En) => {
                "Copy a snippet with Quick Picker and paste it here. The current route only matches apps in its allowlist; raw keyboard capture can still observe keys in other apps, including password fields. If IBus is offered below, guided setup can test whether this app supports safe replacement."
            }
            (Problem::ApplicationOutsideScope, De) => {
                "Kopieren Sie ein Snippet mit dem Schnellwähler und fügen Sie es hier ein. Der aktuelle Eingabeweg gleicht nur Apps in seiner Zulassungsliste ab; die rohe Tastaturerfassung kann trotzdem Eingaben in anderen Apps sehen, auch in Passwortfeldern. Wenn unten IBus angeboten wird, können Sie mit der geführten Einrichtung testen, ob diese App sichere Ersetzungen unterstützt."
            }
            (Problem::ApplicationOutsideScope, Id) => {
                "Salin cuplikan dengan Quick Picker lalu tempel di sini. Rute saat ini hanya mencocokkan aplikasi dalam daftar izinnya; penangkapan keyboard mentah tetap dapat melihat ketikan di aplikasi lain, termasuk kolom sandi. Jika IBus ditawarkan di bawah, penyiapan terpandu dapat menguji apakah aplikasi ini mendukung penggantian yang aman."
            }
            (Problem::TerminalCompositorIdentity, En) => {
                "Use Quick Picker to copy a snippet and paste it in this terminal. Open Diagnostics for the detailed explanation."
            }
            (Problem::TerminalCompositorIdentity, De) => {
                "Kopieren Sie das Snippet mit dem Schnellwähler und fügen Sie es in diesem Terminal ein. Die Diagnose enthält eine ausführliche Erklärung."
            }
            (Problem::TerminalCompositorIdentity, Id) => {
                "Gunakan Quick Picker untuk menyalin cuplikan lalu tempel di terminal ini. Buka Diagnostik untuk penjelasan lengkap."
            }
            (Problem::FieldTextMismatch, En) => {
                "Check the exact trigger in Matcher Preview, then place the cursor immediately after it with no selection or autocorrect change. Inspect the field before trying again; use Quick Picker to paste if the mismatch continues."
            }
            (Problem::FieldTextMismatch, De) => {
                "Prüfen Sie den exakten Trigger in der Matcher-Vorschau. Setzen Sie den Cursor direkt dahinter, ohne Auswahl oder Autokorrektur. Prüfen Sie das Feld vor einem neuen Versuch; bei weiterem Konflikt nutzen Sie den Schnellwähler."
            }
            (Problem::FieldTextMismatch, Id) => {
                "Periksa pemicu persisnya di Pratinjau Matcher, lalu tempatkan kursor tepat setelah pemicu tanpa seleksi atau perubahan koreksi otomatis. Periksa kolom sebelum mencoba lagi; gunakan Quick Picker jika tetap tidak cocok."
            }
            (Problem::FieldPolicyRefusal, En) => {
                "Open Diagnostics → Policy to see the refusing rule or output limit. Ask the policy administrator before changing an enforced rule; use Quick Picker only if copying is allowed."
            }
            (Problem::FieldPolicyRefusal, De) => {
                "Öffnen Sie Diagnose → Richtlinie und prüfen Sie die ablehnende Regel oder Ausgabebegrenzung. Fragen Sie vor Änderungen an erzwungenen Regeln die Administration; nutzen Sie den Schnellwähler nur, wenn Kopieren erlaubt ist."
            }
            (Problem::FieldPolicyRefusal, Id) => {
                "Buka Diagnostik → Kebijakan untuk melihat aturan atau batas keluaran yang menolak. Tanyakan kepada administrator sebelum mengubah aturan wajib; gunakan Quick Picker hanya jika penyalinan diizinkan."
            }
            (Problem::MultilineConsentRequired, En) => {
                "Set `terminal_paste_allow_multiline_typing = true` only if a newline may be typed into every field this mode serves, terminals included (a newline in a terminal can run a command); add your terminals to `terminal_apps`. Otherwise keep the snippet on one line."
            }
            (Problem::MultilineConsentRequired, De) => {
                "Setzen Sie `terminal_paste_allow_multiline_typing = true` nur, wenn in jedes Feld dieses Modus ein Zeilenumbruch getippt werden darf, auch in Terminals (dort kann ein Zeilenumbruch einen Befehl ausführen); tragen Sie Ihre Terminals in `terminal_apps` ein. Sonst halten Sie den Baustein einzeilig."
            }
            (Problem::MultilineConsentRequired, Id) => {
                "Setel `terminal_paste_allow_multiline_typing = true` hanya jika baris baru boleh diketik ke setiap kolom yang dilayani mode ini, termasuk terminal (baris baru di terminal dapat menjalankan perintah); tambahkan terminal Anda ke `terminal_apps`. Jika tidak, pertahankan cuplikan dalam satu baris."
            }
            (Problem::SnippetUnsupportedInPreedit, En) => {
                "Use a literal trigger with a plain-text replacement in this field, or open Quick Picker to copy the snippet. Command, form and regex snippets work only where the application reports the text around the cursor."
            }
            (Problem::SnippetUnsupportedInPreedit, De) => {
                "Nutzen Sie in diesem Feld einen wörtlichen Auslöser mit reinem Text, oder kopieren Sie den Baustein über den Schnellwähler. Befehls-, Formular- und Regex-Bausteine funktionieren nur, wo die Anwendung den Text um den Cursor meldet."
            }
            (Problem::SnippetUnsupportedInPreedit, Id) => {
                "Gunakan pemicu literal dengan pengganti teks biasa di kolom ini, atau buka Quick Picker untuk menyalin cuplikan. Cuplikan perintah, formulir, dan regex hanya berfungsi jika aplikasi melaporkan teks di sekitar kursor."
            }
            (Problem::IbusFieldTypeUnknown, En) => {
                "Run the real-application test in a normal text field. If capture remains unavailable, switch away from WayExpand and back, then retry; field-type checks stay enabled to protect sensitive inputs."
            }
            (Problem::IbusFieldTypeUnknown, De) => {
                "Führen Sie den Anwendungstest in einem normalen Textfeld aus. Falls die Erfassung weiter fehlt, wechseln Sie kurz von WayExpand weg und zurück. Die Feldtypprüfung bleibt zum Schutz sensibler Eingaben aktiv."
            }
            (Problem::IbusFieldTypeUnknown, Id) => {
                "Jalankan tes aplikasi nyata di kolom teks biasa. Jika input tetap tidak tertangkap, alihkan metode input dari WayExpand lalu pilih kembali. Pemeriksaan jenis kolom tetap aktif untuk melindungi input sensitif."
            }
            (Problem::InputSourceNotSelected, En) if gnome_ibus => {
                "Text expansion is unavailable because GNOME has not selected WayExpand. Use Select WayExpand below; if it remains unavailable, choose WayExpand in Settings → Keyboard or the input-source menu. Then run a live typing test in the affected app. Quick Picker can copy a snippet for you to paste meanwhile."
            }
            (Problem::InputSourceNotSelected, De) if gnome_ibus => {
                "Texterweiterungen sind nicht verfügbar, weil GNOME WayExpand nicht ausgewählt hat. Nutzen Sie unten „WayExpand auswählen“. Falls WayExpand danach nicht aktiv ist, wählen Sie es unter Einstellungen → Tastatur oder im Eingabequellen-Menü aus. Führen Sie anschließend einen Live-Tipptest in der betroffenen App durch. Bis dahin können Sie ein Snippet mit dem Schnellwähler kopieren und einfügen."
            }
            (Problem::InputSourceNotSelected, Id) if gnome_ibus => {
                "Ekspansi teks tidak tersedia karena GNOME belum memilih WayExpand. Gunakan tombol Pilih WayExpand di bawah; jika WayExpand tetap belum aktif, pilih di Pengaturan → Keyboard atau menu sumber input. Lalu jalankan tes mengetik langsung di aplikasi yang bermasalah. Sementara itu, Quick Picker dapat menyalin cuplikan untuk ditempel."
            }
            (Problem::GnomeSourceStatusUnavailable, En) => {
                "WayExpand could not verify GNOME's active input source. Open Diagnostics → IBus to inspect the source-status error, then run `wayexpand doctor --gnome`. Use guided setup only if those checks identify a missing component. Quick Picker can copy a snippet for manual paste meanwhile."
            }
            (Problem::GnomeSourceStatusUnavailable, De) => {
                "WayExpand konnte GNOMEs aktive Eingabequelle nicht überprüfen. Öffnen Sie Diagnose → IBus, prüfen Sie den Fehler zum Quellenstatus und führen Sie `wayexpand doctor --gnome` aus. Nutzen Sie die geführte Einrichtung nur, wenn diese Prüfungen eine fehlende Komponente feststellen. Bis dahin kann der Schnellwähler ein Snippet kopieren."
            }
            (Problem::GnomeSourceStatusUnavailable, Id) => {
                "WayExpand tidak dapat memverifikasi sumber input GNOME yang aktif. Buka Diagnostik → IBus untuk memeriksa kesalahan status sumber, lalu jalankan `wayexpand doctor --gnome`. Gunakan penyiapan terpandu hanya jika pemeriksaan menunjukkan komponen yang hilang. Sementara itu, Quick Picker dapat menyalin cuplikan untuk ditempel manual."
            }
            (Problem::IbusEngineNotRegistered, En) => {
                "Run `wayexpand ibus status --json` to confirm the missing engine registration, then run `wayexpand setup --backend ibus` and check the status again. Quick Picker can copy a snippet for manual paste meanwhile."
            }
            (Problem::IbusEngineNotRegistered, De) => {
                "Führen Sie `wayexpand ibus status --json` aus, um die fehlende Engine-Registrierung zu bestätigen. Starten Sie danach `wayexpand setup --backend ibus` und prüfen Sie den Status erneut. Bis dahin kann der Schnellwähler ein Snippet zum manuellen Einfügen kopieren."
            }
            (Problem::IbusEngineNotRegistered, Id) => {
                "Jalankan `wayexpand ibus status --json` untuk memastikan pendaftaran mesin belum ada, lalu jalankan `wayexpand setup --backend ibus` dan periksa status lagi. Sementara itu, Quick Picker dapat menyalin cuplikan untuk ditempel manual."
            }
            (Problem::IbusManifestScopeInvalid, En) => {
                "Choose Fix in guided setup and approve the one-time system installation if requested, or install WayExpand from your distribution's package. Then retry the typing test in your text editor."
            }
            (Problem::IbusManifestScopeInvalid, De) => {
                "Wählen Sie in der geführten Einrichtung „Reparieren“ und erlauben Sie bei Bedarf die einmalige Systeminstallation. Alternativ installieren Sie WayExpand über Ihr Distributionspaket. Testen Sie danach die Eingabe erneut in Ihrem Texteditor."
            }
            (Problem::IbusManifestScopeInvalid, Id) => {
                "Pilih Perbaiki dalam penyiapan terpandu dan setujui pemasangan sistem satu kali jika diminta, atau pasang WayExpand dari paket distribusi Anda. Setelah itu, coba lagi mengetik di editor teks."
            }
            (Problem::IbusDesktopRouteUnavailable, En) => {
                "Use guided setup to configure KWin's IBus Wayland route, then run a harmless live typing test. If setup cannot apply the change, select IBus Wayland in KDE System Settings → Keyboard → Virtual Keyboard and check again. Quick Picker can copy a snippet meanwhile."
            }
            (Problem::IbusDesktopRouteUnavailable, De) => {
                "Nutzen Sie die geführte Einrichtung, um KWin für IBus Wayland zu konfigurieren, und testen Sie danach harmlose Eingaben live. Falls die Einrichtung die Änderung nicht anwenden kann, wählen Sie „IBus Wayland“ in den KDE-Systemeinstellungen unter Tastatur → Virtuelle Tastatur und prüfen Sie erneut. Bis dahin kann der Schnellwähler ein Snippet kopieren."
            }
            (Problem::IbusDesktopRouteUnavailable, Id) => {
                "Gunakan penyiapan terpandu untuk mengatur rute IBus Wayland KWin, lalu jalankan tes mengetik langsung yang aman. Jika penyiapan tidak dapat menerapkan perubahan, pilih IBus Wayland di Pengaturan Sistem KDE → Keyboard → Virtual Keyboard, lalu periksa lagi. Sementara itu, Quick Picker dapat menyalin cuplikan."
            }
            (Problem::IbusDesktopRouteRecentlyCrashed, En) => {
                "Run the real-app test in the affected field. If it receives no input, run `wayexpand ibus watch --seconds 30`, then `coredumpctl info ibus-ui-gtk3` and check for an IBus package update. Quick Picker can copy a snippet meanwhile."
            }
            (Problem::IbusDesktopRouteRecentlyCrashed, De) => {
                "Führen Sie den Anwendungstest im betroffenen Feld aus. Wenn keine Eingabe ankommt, starten Sie `wayexpand ibus watch --seconds 30`, dann `coredumpctl info ibus-ui-gtk3`, und suchen Sie nach einer IBus-Paketaktualisierung. Bis dahin kann der Schnellwähler ein Snippet kopieren."
            }
            (Problem::IbusDesktopRouteRecentlyCrashed, Id) => {
                "Jalankan tes aplikasi nyata pada kolom yang bermasalah. Jika input tidak diterima, jalankan `wayexpand ibus watch --seconds 30`, lalu `coredumpctl info ibus-ui-gtk3` dan periksa pembaruan paket IBus. Sementara itu, Quick Picker dapat menyalin cuplikan."
            }
            (Problem::IbusEngineUnavailable, En) => {
                "Use guided setup below to reconnect the selected IBus engine, then run a live typing test. If setup asks for a GNOME logout/login, complete that first. Quick Picker can copy a snippet for manual paste meanwhile."
            }
            (Problem::IbusEngineUnavailable, De) => {
                "Nutzen Sie unten die geführte Einrichtung, um die ausgewählte IBus-Engine erneut zu verbinden, und führen Sie danach einen Live-Tipptest durch. Falls die Einrichtung eine Ab- und Anmeldung bei GNOME verlangt, erledigen Sie dies zuerst. Bis dahin kann der Schnellwähler ein Snippet zum manuellen Einfügen kopieren."
            }
            (Problem::IbusEngineUnavailable, Id) => {
                "Gunakan penyiapan terpandu di bawah untuk menyambungkan kembali mesin IBus yang dipilih, lalu lakukan tes mengetik langsung. Jika penyiapan meminta logout/login GNOME, lakukan itu terlebih dahulu. Sementara itu, Quick Picker dapat menyalin cuplikan untuk ditempel manual."
            }
            (Problem::InputSourceNotSelected, En) => {
                "Run guided IBus setup to select WayExpand, then run a live typing test. Quick Picker can copy a snippet for you to paste meanwhile."
            }
            (Problem::InputSourceNotSelected, De) => {
                "Führen Sie die geführte IBus-Einrichtung aus, um WayExpand auszuwählen, und starten Sie danach einen Live-Tipptest. Bis dahin können Sie ein Snippet mit dem Schnellwähler kopieren und einfügen."
            }
            (Problem::InputSourceNotSelected, Id) => {
                "Jalankan penyiapan IBus terpandu untuk memilih WayExpand, lalu lakukan tes mengetik langsung. Sementara itu, Quick Picker dapat menyalin cuplikan untuk ditempel."
            }
            (Problem::ApplicationDeliveryUnverified, En) => {
                "Run a real typing test in the affected app. Matcher preview checks only whether the rule matches; it does not prove that the app received the replacement."
            }
            (Problem::ApplicationDeliveryUnverified, De) => {
                "Führen Sie einen echten Tipptest in der betroffenen App durch. Die Matcher-Vorschau prüft nur die Regel, nicht ob die App den Ersatztext erhalten hat."
            }
            (Problem::ApplicationDeliveryUnverified, Id) => {
                "Jalankan tes mengetik sungguhan di aplikasi yang bermasalah. Pratinjau matcher hanya memeriksa kecocokan aturan, bukan apakah aplikasi menerima teks pengganti."
            }
            (Problem::TerminalRouteNoInput, En) => {
                "Type the test trigger in a configured terminal and confirm the replacement. Browser and editor fields are outside this route; use Quick Picker to copy and paste there."
            }
            (Problem::TerminalRouteNoInput, De) => {
                "Geben Sie den Test-Trigger in einem konfigurierten Terminal ein und prüfen Sie den Ersatz. Browser- und Editorfelder liegen außerhalb dieser Route; nutzen Sie dort den Schnellwähler zum Kopieren und Einfügen."
            }
            (Problem::TerminalRouteNoInput, Id) => {
                "Ketik pemicu uji di terminal yang dikonfigurasi dan pastikan teks pengganti muncul. Kolom browser dan editor tidak tercakup; gunakan Quick Picker untuk menyalin dan menempel di sana."
            }
            (Problem::OutputUnverified, En) => {
                "Inspect the target field and cursor now. Output was submitted but may not have appeared; do not retry it automatically. Then run one harmless real-application test."
            }
            (Problem::OutputUnverified, De) => {
                "Prüfen Sie jetzt das Zielfeld und den Cursor. Die Ausgabe wurde gesendet, ist aber möglicherweise nicht angekommen; nicht automatisch wiederholen. Führen Sie danach einen unkritischen Anwendungstest durch."
            }
            (Problem::OutputUnverified, Id) => {
                "Periksa kolom tujuan dan posisi kursor sekarang. Keluaran telah dikirim tetapi mungkin belum muncul; jangan ulangi otomatis. Lalu jalankan satu tes aman di aplikasi nyata."
            }
            (Problem::PartialOutput, En) => {
                "Inspect the target field before typing anything else. Correct partial text manually; WayExpand will not replay this insertion. Then run a harmless real-application test."
            }
            (Problem::PartialOutput, De) => {
                "Prüfen Sie das Zielfeld, bevor Sie weitertippen. Korrigieren Sie unvollständigen Text von Hand; WayExpand wiederholt diese Eingabe nicht. Führen Sie danach einen unkritischen Anwendungstest durch."
            }
            (Problem::PartialOutput, Id) => {
                "Periksa kolom tujuan sebelum mengetik lagi. Perbaiki teks yang tidak lengkap secara manual; WayExpand tidak akan mengulang penyisipan ini. Lalu jalankan tes aman di aplikasi nyata."
            }
            (Problem::OutputNotApplied, En) => {
                "No replacement was sent; check whether the original trigger is still there. Refresh diagnostics and follow the specific output refusal."
            }
            (Problem::OutputNotApplied, De) => {
                "Es wurde kein Ersatz gesendet; prüfen Sie, ob der ursprüngliche Trigger noch vorhanden ist. Aktualisieren Sie die Diagnose und folgen Sie dem konkreten Ablehnungsgrund."
            }
            (Problem::OutputNotApplied, Id) => {
                "Teks pengganti tidak dikirim; periksa apakah pemicu asli masih ada. Perbarui diagnostik dan ikuti alasan penolakan keluaran yang ditampilkan."
            }
            (Problem::OutputBlockedByPolicy, En) => {
                "Open Diagnostics → Policy to identify the refusing rule. Ask your policy administrator to change it if appropriate; use Quick Picker only if policy permits copying."
            }
            (Problem::OutputBlockedByPolicy, De) => {
                "Öffnen Sie Diagnose → Richtlinie, um die ablehnende Regel zu finden. Bitten Sie gegebenenfalls die Richtlinienverwaltung um eine Änderung; nutzen Sie den Schnellwähler nur, wenn Kopieren erlaubt ist."
            }
            (Problem::OutputBlockedByPolicy, Id) => {
                "Buka Diagnostik → Kebijakan untuk melihat aturan yang menolak. Minta administrator mengubahnya jika sesuai; gunakan Quick Picker hanya jika kebijakan mengizinkan penyalinan."
            }
            (Problem::OutputInterrupted, En) => {
                "Inspect the target field before continuing. Pause briefly after the trigger, then run one harmless test in the affected app. If replacement text may have appeared, do not repeat it."
            }
            (Problem::OutputInterrupted, De) => {
                "Prüfen Sie das Zielfeld, bevor Sie fortfahren. Warten Sie nach dem Trigger kurz und testen Sie dann einmal mit harmlosem Text in der betroffenen App. Falls Ersatztext erschienen sein könnte, wiederholen Sie ihn nicht."
            }
            (Problem::OutputInterrupted, Id) => {
                "Periksa kolom tujuan sebelum melanjutkan. Berhenti sejenak setelah pemicu, lalu lakukan satu tes aman di aplikasi terkait. Jika teks pengganti mungkin sudah muncul, jangan ulangi."
            }
            (Problem::SnippetActionFailed, En) => {
                "Return to the snippet library and select the item you just used to review its form fields or command result. WayExpand does not rerun a failed command automatically."
            }
            (Problem::SnippetActionFailed, De) => {
                "Kehren Sie zur Snippet-Bibliothek zurück und wählen Sie das gerade verwendete Element aus, um Formularfelder oder Befehlsausgabe zu prüfen. WayExpand führt einen fehlgeschlagenen Befehl nicht automatisch erneut aus."
            }
            (Problem::SnippetActionFailed, Id) => {
                "Kembali ke pustaka cuplikan dan pilih item yang baru digunakan untuk memeriksa kolom formulir atau hasil perintah. WayExpand tidak menjalankan ulang perintah yang gagal secara otomatis."
            }
            (Problem::OutputStatusUnknown, En) => {
                "Refresh diagnostics and inspect the latest outcome. Check the target field before retrying anything; use Quick Picker for copy and paste meanwhile."
            }
            (Problem::OutputStatusUnknown, De) => {
                "Aktualisieren Sie die Diagnose und prüfen Sie das letzte Ergebnis. Kontrollieren Sie das Zielfeld, bevor Sie etwas wiederholen; nutzen Sie bis dahin den Schnellwähler zum Kopieren und Einfügen."
            }
            (Problem::OutputStatusUnknown, Id) => {
                "Perbarui diagnostik dan periksa hasil terakhir. Periksa kolom tujuan sebelum mencoba lagi; sementara itu gunakan Quick Picker untuk salin dan tempel."
            }
            (Problem::StatusUnknown | Problem::RouteStatusUnknown, En) => {
                "Refresh this diagnosis. If status remains unavailable, open Diagnostics → Services and use Quick Picker in copy-only mode meanwhile."
            }
            (Problem::StatusUnknown | Problem::RouteStatusUnknown, De) => {
                "Aktualisieren Sie die Diagnose. Bleibt der Status unbekannt, öffnen Sie Diagnose → Dienste und verwenden Sie bis dahin den Schnellwähler im Kopiermodus."
            }
            (Problem::StatusUnknown | Problem::RouteStatusUnknown, Id) => {
                "Perbarui diagnosis ini. Jika status tetap tidak tersedia, buka Diagnostik → Layanan dan gunakan Quick Picker dalam mode salin saja sementara itu."
            }
            (Problem::TerminalPreeditOff, En) => {
                "To expand in terminals, turn on \"Expand in terminals through IBus (experimental)\" in Settings, then type a harmless trigger in the terminal. Characters of a trigger are held back while you type it, even at a password prompt that does not echo, and regular-expression triggers never match in terminals."
            }
            (Problem::TerminalPreeditOff, De) => {
                "Um in Terminals zu ersetzen, aktivieren Sie in den Einstellungen „In Terminals über IBus erweitern (experimentell)“ und tippen Sie dann einen harmlosen Trigger im Terminal. Die Zeichen eines Triggers werden beim Tippen zurückgehalten, auch an einer Passwortabfrage ohne Echo, und Trigger mit regulären Ausdrücken greifen in Terminals nie."
            }
            (Problem::TerminalPreeditOff, Id) => {
                "Untuk mengganti teks di terminal, aktifkan \"Ekspansi di terminal melalui IBus (eksperimental)\" di Pengaturan, lalu ketik pemicu yang aman di terminal. Karakter pemicu ditahan saat Anda mengetiknya, bahkan di prompt kata sandi yang tidak menampilkan input, dan pemicu ekspresi reguler tidak pernah cocok di terminal."
            }
            (Problem::FieldCannotReplace, En) => {
                "WayExpand received typing in the most recently checked field, but the application did not provide enough nearby text to verify replacement. No automatic replacement was submitted. Open Quick Picker in copy-only mode and paste the snippet there."
            }
            (Problem::FieldCannotReplace, De) => {
                "WayExpand hat Eingaben im zuletzt geprüften Feld erkannt, aber die Anwendung hat nicht genug Umgebungstext bereitgestellt, um die Ersetzung zu prüfen. Es wurde keine automatische Ersetzung gesendet. Öffnen Sie den Schnellwähler im Kopiermodus und fügen Sie das Snippet dort ein."
            }
            (Problem::FieldCannotReplace, Id) => {
                "WayExpand menerima pengetikan di kolom yang terakhir diperiksa, tetapi aplikasi tidak memberikan cukup teks sekitar untuk memeriksa penggantian. Tidak ada penggantian otomatis yang dikirim. Buka Quick Picker dalam mode salin saja dan tempel cuplikan di sana."
            }
            (Problem::SensitiveField, En) => {
                "Test only in a normal, non-sensitive text field. Choose Desktop Integration Test and confirm only if the exact replacement appears."
            }
            (Problem::SensitiveField, De) => {
                "Testen Sie nur in einem normalen, nicht sensiblen Textfeld. Wählen Sie den Desktop-Integrationstest und bestätigen Sie nur, wenn genau die Ersetzung erscheint."
            }
            (Problem::SensitiveField, Id) => {
                "Uji hanya di kolom teks biasa yang tidak sensitif. Pilih Uji Integrasi Desktop dan konfirmasi hanya jika teks pengganti yang tepat muncul."
            }
            (Problem::Unsupported, En) => {
                "This route cannot replace typed text here. Use Quick Picker in copy-only mode and paste the snippet."
            }
            (Problem::Unsupported, De) => {
                "Dieser Eingabeweg kann hier keinen getippten Text ersetzen. Nutzen Sie den Schnellwähler im Kopiermodus und fügen Sie das Snippet ein."
            }
            (Problem::Unsupported, Id) => {
                "Rute ini tidak dapat mengganti teks yang diketik di sini. Gunakan Quick Picker dalam mode salin saja, lalu tempel cuplikannya."
            }
            (Problem::NoTypingRoute, En) => {
                "Configure an input route with guided setup. Quick Picker remains available for copy and paste."
            }
            (Problem::NoTypingRoute, De) => {
                "Richten Sie mit der geführten Einrichtung einen Eingabeweg ein. Der Schnellwähler bleibt zum Kopieren und Einfügen verfügbar."
            }
            (Problem::NoTypingRoute, Id) => {
                "Siapkan rute input melalui penyiapan terpandu. Quick Picker tetap tersedia untuk salin dan tempel."
            }
            (Problem::ProfileAssignmentsUnavailable, En) => {
                "Run `wayexpand profile reset-assignments` in a terminal (add the library's path if the service uses a custom one). It explains the problem, names a permission repair, or moves the file aside and keeps it. After a permission repair, a manual fix or with a custom library, run `wayexpand reload` with the service's `WAYEXPAND_CONFIG` and `WAYEXPAND_SOCKET`. Then check again."
            }
            (Problem::ProfileAssignmentsUnavailable, De) => {
                "Führen Sie `wayexpand profile reset-assignments` in einem Terminal aus (mit dem Pfad der Bibliothek, wenn der Dienst eine eigene nutzt). Es erklärt das Problem, nennt eine Rechtekorrektur oder legt die Datei beiseite und behält sie. Nach einer Rechtekorrektur, einer Korrektur von Hand oder mit eigener Bibliothek führen Sie `wayexpand reload` mit `WAYEXPAND_CONFIG` und `WAYEXPAND_SOCKET` des Dienstes aus. Prüfen Sie dann erneut."
            }
            (Problem::ProfileAssignmentsUnavailable, Id) => {
                "Jalankan `wayexpand profile reset-assignments` di terminal (tambahkan jalur pustaka jika layanan memakai pustaka khusus). Perintah itu menjelaskan masalahnya, menyebut perbaikan izin, atau memindahkan berkas dan menyimpannya. Setelah perbaikan izin, perbaikan manual, atau dengan pustaka khusus, jalankan `wayexpand reload` dengan `WAYEXPAND_CONFIG` dan `WAYEXPAND_SOCKET` milik layanan. Lalu periksa lagi."
            }
            (_, En) => {
                "Follow the action shown here, then refresh this diagnosis. Quick Picker can copy a snippet for manual paste while expansion is unavailable."
            }
            (_, De) => {
                "Führen Sie die angezeigte Aktion aus und aktualisieren Sie danach diese Diagnose. Solange die Ersetzung nicht verfügbar ist, können Sie ein Snippet mit dem Schnellwähler kopieren und einfügen."
            }
            (_, Id) => {
                "Ikuti tindakan yang ditampilkan, lalu perbarui diagnosis ini. Quick Picker dapat menyalin cuplikan untuk ditempel secara manual selama ekspansi belum tersedia."
            }
        }
    }
}

impl Strings {
    pub fn last_test_result(
        &self,
        application: &str,
        date: &str,
        machine_observed: bool,
    ) -> String {
        match (self.lang, machine_observed) {
            (Language::English, true) => {
                format!("WayExpand last observed exact output in {application} on {date}.")
            }
            (Language::German, true) => {
                format!(
                    "WayExpand hat zuletzt am {date} die exakte Ausgabe in {application} beobachtet."
                )
            }
            (Language::Indonesian, true) => {
                format!(
                    "WayExpand terakhir mengamati hasil yang tepat di {application} pada {date}."
                )
            }
            (Language::English, false) => {
                format!("You last confirmed the exact result in {application} on {date}.")
            }
            (Language::German, false) => {
                format!(
                    "Sie haben zuletzt am {date} das exakte Ergebnis in {application} bestätigt."
                )
            }
            (Language::Indonesian, false) => {
                format!(
                    "Anda terakhir mengonfirmasi hasil yang tepat di {application} pada {date}."
                )
            }
        }
    }

    pub fn setup_change(&self, change: &crate::setup_record::Staleness) -> String {
        use crate::setup_record::Staleness;
        match (change, self.lang) {
            (Staleness::RouteChanged { was }, Language::English) => {
                format!("the typing route was {was}")
            }
            (Staleness::RouteChanged { was }, Language::German) => {
                format!("der Eingabeweg war {was}")
            }
            (Staleness::RouteChanged { was }, Language::Indonesian) => {
                format!("jalur pengetikan sebelumnya {was}")
            }
            (Staleness::DesktopChanged { was }, Language::English) => {
                format!("the desktop was {was}")
            }
            (Staleness::DesktopChanged { was }, Language::German) => {
                format!("der Desktop war {was}")
            }
            (Staleness::DesktopChanged { was }, Language::Indonesian) => {
                format!("desktop sebelumnya {was}")
            }
            (Staleness::SessionChanged, Language::English) => {
                "you logged in again or the desktop restarted".into()
            }
            (Staleness::SessionChanged, Language::German) => {
                "Sie haben sich neu angemeldet oder der Desktop wurde neu gestartet".into()
            }
            (Staleness::SessionChanged, Language::Indonesian) => {
                "Anda masuk lagi atau desktop dimulai ulang".into()
            }
            (Staleness::BuildChanged { was }, Language::English) => {
                format!("WayExpand was updated from {was}")
            }
            (Staleness::BuildChanged { was }, Language::German) => {
                format!("WayExpand wurde von {was} aktualisiert")
            }
            (Staleness::BuildChanged { was }, Language::Indonesian) => {
                format!("WayExpand diperbarui dari {was}")
            }
            (Staleness::ConfigurationChanged, Language::English) => {
                "the snippet configuration changed since the test".into()
            }
            (Staleness::ConfigurationChanged, Language::German) => {
                "die Snippet-Konfiguration wurde seit dem Test geändert".into()
            }
            (Staleness::ConfigurationChanged, Language::Indonesian) => {
                "konfigurasi cuplikan berubah sejak pengujian".into()
            }
            (Staleness::RouteRestarted, Language::English) => {
                "the input engine or service restarted".into()
            }
            (Staleness::RouteRestarted, Language::German) => {
                "die Eingabe-Engine oder der Dienst wurde neu gestartet".into()
            }
            (Staleness::RouteRestarted, Language::Indonesian) => {
                "mesin masukan atau layanan dimulai ulang".into()
            }
            (Staleness::Incomplete, Language::English) => {
                "the saved test does not say what it covered".into()
            }
            (Staleness::Incomplete, Language::German) => {
                "der gespeicherte Test sagt nicht, was er abdeckte".into()
            }
            (Staleness::Incomplete, Language::Indonesian) => {
                "uji tersimpan tidak menyebut apa yang dicakupnya".into()
            }
        }
    }
}

impl Strings {
    pub(crate) fn upgrade_cli_mismatch(&self, active_cli: Option<&str>) -> String {
        let path = active_cli.unwrap_or("the active installation CLI");
        match self.lang {
            Language::English => format!(
                "This GUI's CLI does not match the active installation. Run `{path} upgrade --check` and follow that report; no service was restarted."
            ),
            Language::German => format!(
                "Die CLI dieser GUI gehört nicht zur aktiven Installation. Führen Sie `{path} upgrade --check` aus und folgen Sie dem Bericht. Es wurde kein Dienst neu gestartet."
            ),
            Language::Indonesian => format!(
                "CLI GUI ini tidak cocok dengan instalasi aktif. Jalankan `{path} upgrade --check` dan ikuti laporannya; tidak ada layanan yang dimulai ulang."
            ),
        }
    }

    pub fn verification_not_saved(&self) -> &'static str {
        match self.lang {
            Language::English => {
                "Your confirmation could not be saved, so it counts for this session only; WayExpand asks again after a restart."
            }
            Language::German => {
                "Ihre Bestätigung konnte nicht gespeichert werden und gilt daher nur für diese Sitzung; WayExpand fragt nach einem Neustart erneut."
            }
            Language::Indonesian => {
                "Konfirmasi Anda tidak dapat disimpan, jadi hanya berlaku untuk sesi ini; WayExpand akan bertanya lagi setelah dimulai ulang."
            }
        }
    }
}

#[cfg(test)]
mod user_problem_text_tests {
    use super::{Language, Problem, Strings};

    #[test]
    fn primary_desktop_guidance_uses_capability_language() {
        let technical_problems = [
            Problem::InputSourceNotSetUp,
            Problem::GnomeSourceStatusUnavailable,
            Problem::IbusManifestScopeInvalid,
            Problem::IbusDesktopRouteUnavailable,
            Problem::IbusDesktopRouteRecentlyCrashed,
            Problem::IbusEngineNotRegistered,
            Problem::InputSourceNotSelected,
            Problem::InputStatusPending,
            Problem::IbusEngineUnavailable,
            Problem::IbusInputNotObserved,
            Problem::InputStatusStale,
            Problem::IbusFieldTypeUnknown,
            Problem::TerminalFocusUnknown,
            Problem::TerminalCompositorIdentity,
            Problem::RouteStatusUnknown,
        ];
        for language in [Language::English, Language::German, Language::Indonesian] {
            let strings = Strings::new(language);
            for problem in technical_problems {
                let user_text = format!(
                    "{} {}",
                    strings.user_problem_text(problem),
                    strings.user_next_step_instruction(problem, false)
                );
                for technical_term in ["IBus", "GNOME", "KWin", "compositor"] {
                    assert!(
                        !user_text.contains(technical_term),
                        "primary guidance leaked {technical_term} for {problem:?} in {language:?}: {user_text}"
                    );
                }
            }
        }

        let english = Strings::new(Language::English);
        assert!(english
            .problem_text(Problem::IbusEngineNotRegistered)
            .contains("IBus"));
        assert!(!english
            .user_problem_text(Problem::IbusEngineNotRegistered)
            .contains("IBus"));
    }
}
