# WayExpand

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

**Text-Expansion für Wayland.**

*[English](README.md) | Deutsch*

WayExpand ersetzt kurze Trigger wie `;;hello` durch Snippets. Die Kern-Engine,
das TOML-Konfigurationsformat und die CLI/JSON-Verträge sind stabil. Die
Desktop-Backends hängen vom Compositor ab; mehrere Erfassungs- und
Injektionspfade sind experimentell und derzeit ist kein Compositor durch die
automatisierte End-to-End-Zertifizierung freigegeben. Prüfen Sie vor dem
produktiven Einsatz `wayexpand doctor` und die
[Support-Matrix](docs/SUPPORT_MATRIX.md).

![WayExpand-Editor im Farbschema „Terminal Blue“ mit Matcher-Vorschau: aus „Hi Jordan, ;ty …“ wird eine vollständige Support-Antwort](docs/images/wayexpand-editor-try-it-live.png)

### Das Besondere

- **Ausprobieren, bevor irgendetwas eingerichtet ist.** Die
  *Matcher-Vorschau* erweitert Ihre gespeicherten Snippets beim Tippen mit
  derselben Matching-Engine wie der Dienst – ohne Dienst oder Berechtigungen –
  und zählt die gesparten Tastenanschläge. Desktop-Erfassung und Einfügen
  prüft sie nicht; dafür gibt es `wayexpand doctor`.
- **Schnelleinfügen.** Strg+Alt+Leertaste öffnet den Schnellwähler
  (eingerichtet vom Einrichtungsassistenten oder mit `wayexpand shortcut set`
  unter KDE Plasma, GNOME, Sway, Hyprland und niri): ein paar Buchstaben tippen, Enter drücken.
  Direkt in die vorherige App getippt wird nur auf einem Eingabeweg, der atomar
  ersetzt und genau dieses Fenster erkennt; keiner der heutigen Standardwege
  vereint beides. Meist kopiert Enter das Snippet daher zum Einfügen, auch bei
  laufendem Dienst – die Fußzeile sagt, was passiert. Skripte nutzen
  `wayexpand insert ';sig'`.
- **Ganze Konfigurationsdateien ausfüllen.** `wayexpand new playbook` fragt
  Host-Gruppe und Paket ab und schreibt ein fertiges Ansible-Playbook.
  Dockerfiles, Compose, Kubernetes, systemd-Units, nginx und CI-Workflows
  sind eingebaut; eigene Vorlagen funktionieren genauso
  ([Templates](docs/TEMPLATES.md)).
- **Geführte Einrichtung.** Der Einrichtungsassistent erkennt Ihren Desktop,
  aktiviert den sichersten Eingabeweg und sagt, was fehlt, wenn es nicht
  geht: eine Berechtigung, die IBus-Registrierung oder eine Neuanmeldung unter
  GNOME. Rohen Tastaturzugriff gewährt er nie selbstständig.

## Schnellstart

### Experimentelle Pakete

Seit 1.3.6 hängen an jeder GitHub-Version Archive für x86_64 und aarch64,
ein `.deb` und ein `.rpm`, jeweils mit Prüfsumme
([neueste Version](https://github.com/cyberducttape/wayexpand/releases/latest)).

Unzertifizierte Builds können als GitHub-Vorabversionen *Experimental build …*
auf der [Release-Seite](https://github.com/cyberducttape/wayexpand/releases)
erscheinen. Sie bestehen die vollständige CI, aber keine Zertifizierung auf
einem echten Desktop. Jede enthält Archive für x86_64 und aarch64, ein `.deb`
und ein `.rpm` (jeweils mit `.sha256`-Prüfsumme und Build-Provenienz) und
benötigt keine Rust-Toolchain. Sobald eine solche Vorabversion vorliegt:

```bash
sha256sum --check wayexpand-*-linux-x86_64.tar.gz.sha256
tar -xzf wayexpand-*-linux-x86_64.tar.gz
./wayexpand-*-linux-x86_64/scripts/install-release.sh
"$HOME/.local/bin/wayexpand-gui"
```

Alternativ installieren Sie das `.deb` mit `sudo apt install ./wayexpand_*_amd64.deb`
oder das `.rpm` mit `sudo dnf install ./wayexpand-*.x86_64.rpm`. Starten Sie
WayExpand danach über das Anwendungsmenü. Release-Archive und Quellinstallationen
legen CLI und GUI unter `~/.local/bin` ab. Falls `wayexpand` im Terminal nicht
gefunden wird, verwenden Sie den vollständigen Pfad oder ergänzen Sie PATH für
dieses Terminal:

```bash
export PATH="$HOME/.local/bin:$PATH"
```

Die GUI führt durch die Einrichtung. Sie aktiviert den erkannten Eingabeweg,
zeigt fehlende Schritte an und bittet Sie, eine harmlose Ersetzung in einer
echten Anwendung zu bestätigen. Ohne bestätigte automatische Ersetzung kann
der Schnellwähler Snippets zum manuellen Einfügen kopieren.

Unter Ubuntu 26.04 (Resolute) und 26.10 (Stonking) gibt es außerdem ein
experimentelles tägliches Paket im [WayExpand-PPA](https://launchpad.net/~cyberducttape/+archive/ubuntu/ppa):

```bash
sudo add-apt-repository ppa:cyberducttape/ppa
sudo apt update
sudo apt install wayexpand
```

Es ist nicht für einen Compositor zertifiziert und kann hinter dem aktuellen
Stand zurückliegen, wenn neue Builds fehlschlagen. Den geprüften Paketstand
nennt die [Packaging-Seite](docs/PACKAGING.md).

Auf Tastenanschlag-Wegen (evdev) bleiben getippte Erweiterungen aus, bis Sie
sie mit `compatibility_mode` erlauben; `wayexpand doctor` erklärt, was der
aktive Weg garantiert.

### Aus Quellen

Benötigt Rust 1.92 oder neuer und die nativen Build-Werkzeuge:

```bash
# 1. Build-Werkzeuge (je nach Distribution)
sudo apt install build-essential pkg-config libwayland-dev libxkbcommon-dev git   # Debian, Ubuntu
sudo dnf install gcc pkgconf-pkg-config wayland-devel libxkbcommon-devel git    # Fedora, RHEL-Familie
sudo pacman -S --needed base-devel wayland libxkbcommon git                       # Arch
sudo zypper install gcc pkg-config wayland-devel libxkbcommon-devel git         # openSUSE
sudo apk add build-base pkgconf wayland-dev libxkbcommon-dev git                # Alpine

# 2. Rust 1.92+, falls `cargo --version` älter ist (Ubuntu 24.04 liefert 1.75)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh

# 3. Bauen und für den eigenen Benutzer installieren
git clone --depth 1 https://github.com/cyberducttape/wayexpand
cd wayexpand
./scripts/install-user.sh
"$HOME/.local/bin/wayexpand-gui"
```

Mindestens Rust 1.92 (`rust-version`, in der CI geprüft). Der Checkout legt
zusätzlich die Entwicklungs- und Release-Toolchain fest (`rust-toolchain.toml`,
derzeit 1.96.0); mit rustup lädt der erste Build sie herunter. Für Offline-Builds
vorher online `rustup toolchain install 1.96.0` ausführen oder mit einem
installierten Rust ab 1.92 über `cargo +<version> build` bauen.

Die Installer sind standardmäßig nicht-destruktiv und aktivieren keinen Dienst,
solange nicht ausdrücklich `--enable` verwendet wird. Die Installation als
root wird verweigert.

### Erster Test und Hilfe bei Problemen

Öffnen Sie WayExpand über das Anwendungsmenü oder bei einer Installation für
Ihren Benutzer mit `"$HOME/.local/bin/wayexpand-gui"`. Folgen Sie im
Einrichtungsassistenten diesen drei Schritten:

1. **Desktop verbinden:** WayExpand einschalten und angezeigte Berechtigungs-
   oder Eingabequellen-Schritte ausführen.
2. **Test-Snippet anlegen:** das harmlose Test-Snippet verwenden oder ein
   eigenes Snippet erstellen.
3. **In einer App testen:** ein normales Textfeld öffnen, den angezeigten
   Trigger eingeben und nur dann bestätigen, wenn genau der erwartete Text
   erscheint. Bis dahin kann der Schnellwähler den Text kopieren, damit Sie
   ihn manuell einfügen.

Wenn etwas nicht funktioniert, starten Sie mit der wahrscheinlichsten Ursache
und einem nächsten Schritt:

```bash
wayexpand why
wayexpand install-check
wayexpand doctor
```

Bei einer Installation für Ihren Benutzer können Sie die CLI ohne PATH-Änderung
direkt aufrufen:

```bash
"$HOME/.local/bin/wayexpand" why
"$HOME/.local/bin/wayexpand" install-check
"$HOME/.local/bin/wayexpand" doctor
"$HOME/.local/bin/wayexpand" support-bundle --output wayexpand-support.json
```

Prüfen Sie den bereinigten Diagnosebericht vor dem Weitergeben.

## Konfiguration

Ein einfaches Snippet:

```toml
[[expansion]]
trigger = ";hello"
replacement = "Hello, world!"
description = "A friendly greeting"
```

Benutzerkonfigurationen müssen den Modus `0600` haben:

```sh
install -m 600 /dev/null ~/.config/wayexpand/expansions.toml
```

Danach können Sie die Datei bearbeiten oder `wayexpand-gui` verwenden.
Templates unterstützen unter anderem `{{username}}`, `{{hostname}}`,
`{{date}}`, `{{time}}`, `{{datetime}}`, `{{newline}}` und
`{{cursor}}`. `{{date}}`, `{{time}}` und `{{datetime}}` verwenden UTC;
`{{local_date}}`, `{{local_time}}` und `{{local_datetime}}` die Systemzeitzone.

Weitere Felder, Limits, Befehle, App-Filter und Fleet-Konfiguration:
[docs/CONFIGURATION_LIMITS.md](docs/CONFIGURATION_LIMITS.md),
[docs/COMPATIBILITY.md](docs/COMPATIBILITY.md) und
[docs/FLEET_CONFIG.md](docs/FLEET_CONFIG.md).

## Backends und Sicherheit

Die automatische Auswahl bleibt konservativ. IBus bzw.
`input-method-v2` oder ein explizit gewählter Backend-Pfad kann je nach
Sitzung verfügbar sein. Evdev ist ein Kompatibilitäts-Fallback: Es liest
Tastaturereignisse direkt von `/dev/input`, besitzt kein Signal für
Passwortfelder und ist deshalb für sicherheitskritische Umgebungen sorgfältig
zu bewerten. Der Installer verwendet standardmäßig aktive-Sitzplatz-ACLs;
`--access=input-group` ist ein breiterer Legacy-Fallback.

```bash
sudo ./scripts/install-evdev-permissions.sh --dry-run
sudo ./scripts/install-evdev-permissions.sh
# Legacy-Fallback:
sudo ./scripts/install-evdev-permissions.sh --access=input-group
```

Systemd-Benutzerdienste stellen den Daemon-Lebenszyklus bereit, zertifizieren
aber nicht automatisch die Desktop-Funktionalität. Diese hängt vom gewählten
Backend und der Support-Matrix ab.

- [Support-Matrix](docs/SUPPORT_MATRIX.md)
- [Backend- und Sicherheitsdetails](docs/BACKENDS.md)
- [Bedrohungsmodell](THREAT_MODEL.md)
- [Troubleshooting](docs/TROUBLESHOOTING.md)
- [GUI-Handbuch](docs/GUI.md)

## CLI

```bash
wayexpand validate ~/.config/wayexpand/expansions.toml
wayexpand test ";hello"
wayexpand preview ";hello"
wayexpand doctor
wayexpand status
```

`test` und `preview` injizieren keinen Text in andere Anwendungen. Bei
befehlsgestützten Snippets kann `test` das konfigurierte Programm ausführen;
prüfen Sie `program` und `args` vor der Verwendung.

## Von Espanso oder AutoKey umsteigen

```bash
wayexpand import espanso ~/.config/espanso > imported.toml
wayexpand import autokey ~/.config/autokey/data > imported.toml
```

`--strict` lehnt Einträge ab, deren Verhalten nicht erhalten werden kann;
`--report-json` schreibt einen maschinenlesbaren Bericht nach stderr.
Unterstützte dynamische Variablen und einfache Formulare werden übernommen.
Shell-Befehle, Skripte und Zwischenablagezugriff werden nie stillschweigend
aktiviert und beim Import nie ausgeführt. Details:
[Migrating from Espanso](docs/MIGRATION_FROM_ESPANSO.md) und
[Migrating from AutoKey](docs/MIGRATION_FROM_AUTOKEY.md).

## Konfigurationsprofile

Getrennte Bibliotheken, etwa privat und beruflich:

```bash
wayexpand profile create personal
wayexpand profile create work
wayexpand profile switch personal
wayexpand profile assign-app org.kde.konsole work
```

Ein Wechsel sichert Änderungen im bisherigen Profil, validiert das neue,
ersetzt die aktive Konfiguration atomar und lädt den Dienst neu. Siehe den
[Profil-Leitfaden](docs/PROFILES.md).

## Konfigurationsdateien erzeugen

Jedes Snippet mit `output_file` ist eine Dateivorlage. `wayexpand new` listet
sie auf, fragt jedes `{{field:…}}` ab (im Terminal oder mit `--gui` als
Formular) und schreibt die Datei, ohne eine vorhandene zu überschreiben:

```bash
wayexpand new                              # verfügbare Vorlagen
wayexpand new compose --set service=web    # schreibt compose.yaml
wayexpand new --show playbook              # als Snippet zum Anpassen
```

## Entwicklung und weitere Dokumentation

Die technische Referenz ist bewusst zentral auf Englisch gepflegt:

- [Getting Started](docs/GETTING_STARTED.md)
- [Configuration and compatibility](docs/COMPATIBILITY.md)
- [Operations](docs/OPERATIONS.md)
- [Packaging](docs/PACKAGING.md)
- [Development](docs/DEVELOPMENT.md)
- [Migration from Espanso](docs/MIGRATION_FROM_ESPANSO.md)
- [Complete documentation index](docs/DOCUMENTATION_INDEX.md)

Beiträge und Fehlerberichte:
[CONTRIBUTING.md](CONTRIBUTING.md) und
[GitHub Issues](https://github.com/cyberducttape/wayexpand/issues).

## Lizenz

[MIT](LICENSE). WayExpand wird von
[CyberDuctTape](https://github.com/cyberducttape) entwickelt und gepflegt.
