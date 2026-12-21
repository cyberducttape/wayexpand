use super::{Language, Strings};

impl Strings {
    pub fn formatted_html(&self) -> &'static str {
        match self.lang {
            Language::English => "Formatted version (HTML)",
            Language::Indonesian => "Versi berformat (HTML)",
            Language::German => "Formatierte Fassung (HTML)",
        }
    }

    pub fn formatted_html_hint(&self) -> &'static str {
        match self.lang {
            Language::English => "<b>Best</b> regards (optional)",
            Language::Indonesian => "<b>Salam</b> hangat (opsional)",
            Language::German => "<b>Viele</b> Grüße (optional)",
        }
    }

    pub fn formatted_html_tooltip(&self) -> &'static str {
        match self.lang {
            Language::English => {
                "Pasted with Ctrl+V into apps that accept formatting, where WayExpand can paste; everywhere else the replacement above is typed. Both must be plain text without {{…}} variables."
            }
            Language::Indonesian => {
                "Ditempel dengan Ctrl+V ke aplikasi yang menerima format, bila WayExpand dapat menempel; di tempat lain teks pengganti di atas diketik. Keduanya harus teks biasa tanpa variabel {{…}}."
            }
            Language::German => {
                "Wird mit Strg+V in Apps eingefügt, die Formatierung annehmen, wo WayExpand einfügen kann; sonst wird der Ersetzungstext oben getippt. Beide müssen fester Text ohne {{…}}-Variablen sein."
            }
        }
    }

    pub fn formatted_html_remove(&self) -> &'static str {
        match self.lang {
            Language::English => "Remove formatting",
            Language::Indonesian => "Hapus format",
            Language::German => "Formatierung entfernen",
        }
    }

    pub fn generate_only_hint(&self) -> &'static str {
        match self.lang {
            Language::English => {
                "Typing the trigger does nothing; the snippet only fills in the file above."
            }
            Language::Indonesian => {
                "Mengetik pemicu tidak melakukan apa pun; cuplikan hanya mengisi berkas di atas."
            }
            Language::German => {
                "Das Kürzel wird beim Tippen nicht ersetzt; das Snippet füllt nur die Datei oben."
            }
        }
    }

    pub fn output_file_tooltip(&self) -> &'static str {
        match self.lang {
            Language::English => {
                "`wayexpand new` fills in this snippet's fields and writes it to this file in the current directory"
            }
            Language::Indonesian => {
                "`wayexpand new` mengisi kolom cuplikan ini dan menulisnya ke berkas ini di direktori saat ini"
            }
            Language::German => {
                "`wayexpand new` füllt die Felder dieses Snippets aus und schreibt es in diese Datei im aktuellen Verzeichnis"
            }
        }
    }

    pub fn propagate_case_tooltip(&self) -> &'static str {
        match self.lang {
            Language::English => {
                "Typing the trigger in UPPERCASE or Capitalized form applies the same casing to the replacement"
            }
            Language::Indonesian => {
                "Mengetik pemicu dalam HURUF BESAR atau Berawalan Kapital menerapkan kapitalisasi yang sama pada teks pengganti"
            }
            Language::German => {
                "Wird der Auslöser in GROSSBUCHSTABEN oder Großschreibung eingegeben, erhält der Ersatztext dieselbe Schreibweise"
            }
        }
    }

    pub fn insertion_limit_warning(&self, count: usize, limit: usize, mode: &str) -> String {
        match self.lang {
            Language::English => format!(
                "This snippet has {count} characters, but the active {mode} mode supports at most {limit}. It may be refused before insertion."
            ),
            Language::Indonesian => format!(
                "Cuplikan ini memiliki {count} karakter, tetapi mode {mode} yang aktif mendukung paling banyak {limit}. Cuplikan ini mungkin ditolak sebelum disisipkan."
            ),
            Language::German => format!(
                "Dieses Snippet hat {count} Zeichen, aber der aktive Modus {mode} unterstützt höchstens {limit}. Die Einfügung wird möglicherweise abgelehnt."
            ),
        }
    }

    pub fn broker_action_unlisted(&self) -> &'static str {
        match self.lang {
            Language::English => {
                "This action is not listed in the broker policy visible to this GUI."
            }
            Language::Indonesian => {
                "Aksi ini tidak tercantum dalam kebijakan broker yang terlihat oleh GUI."
            }
            Language::German => {
                "Diese Aktion ist nicht in der für die GUI sichtbaren Broker-Richtlinie aufgeführt."
            }
        }
    }

    pub fn broker_schema_match(&self) -> &'static str {
        match self.lang {
            Language::English => "Form fields match the broker schema by name.",
            Language::Indonesian => "Nama kolom formulir cocok dengan skema broker.",
            Language::German => {
                "Die Formularfelder stimmen anhand ihrer Namen mit dem Broker-Schema überein."
            }
        }
    }

    pub fn command_warning(&self) -> &'static str {
        match self.lang {
            Language::English => "Warning: this runs a local executable when the trigger matches.",
            Language::Indonesian => {
                "Peringatan: ini menjalankan program lokal saat pemicunya cocok."
            }
            Language::German => {
                "Warnung: Dieses Programm wird ausgeführt, wenn der Auslöser passt."
            }
        }
    }

    pub fn command_backed_help(&self) -> &'static str {
        match self.lang {
            Language::English => {
                "The typed text comes from the command below. This replacement is kept but not used while the command is enabled, including when the command fails."
            }
            Language::Indonesian => {
                "Teks yang diketik berasal dari perintah di bawah. Teks pengganti ini disimpan tetapi tidak digunakan selama perintah aktif, termasuk saat perintah gagal."
            }
            Language::German => {
                "Der eingefügte Text stammt vom Befehl unten. Dieser Ersatztext bleibt erhalten, wird aber nicht verwendet, solange der Befehl aktiv ist – auch nicht, wenn der Befehl fehlschlägt."
            }
        }
    }
}
