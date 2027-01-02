# Upgrading WayExpand

This guide covers upgrading from one version of WayExpand to another, including breaking changes, data migration, and rollback procedures.

## Quick Summary

**Safe to upgrade:** Your snippets are kept, and the configuration format is stable across 1.x releases. An upgrade may add a stable ID to snippets that lack one.

**How to upgrade:**

```bash
# If installed via install-user.sh
cd wayexpand
git pull
./scripts/install-user.sh

# If you already have an Ubuntu PPA daily build installed
sudo apt update && sudo apt upgrade wayexpand

# If built from the repository PKGBUILD preview
git pull && makepkg -si
```

After upgrading, ask WayExpand which action the active installation needs:

```bash
wayexpand upgrade --check
wayexpand upgrade-status
wayexpand why
```

`upgrade --check` identifies a build mismatch and the exact restart or setup
action for the active route. Follow that action, then confirm `upgrade-status`
reports `current`. Finally, test one harmless expansion in the application
where you use WayExpand. Keep the previous release available until that test
works.

For a release archive or per-user source install, prefix these commands with
`"$HOME/.local/bin/wayexpand"` when `~/.local/bin` is not on PATH.

`wayexpand upgrade-status` must report `current` before relying on the new
build. A `restart-required` result means the responding daemon is still running
different code; restart the service corresponding to the active capture route.
For a manually launched daemon, stop and relaunch it with the updated binary.

---

## Version-Specific Upgrade Notes

### GNOME: upgrades that change the Shell extension

GNOME Shell on Wayland loads an updated extension only at the next login.
After an upgrade that changed the bundled extension (1.3.8 does, for
input-source switch protocol 2), `wayexpand upgrade --check` reports
`GNOME Shell extension: GNOME Shell still runs the previous build` (JSON:
`gnome_extension_runtime.state` = `logout_required`), and `wayexpand setup`
stops with `WX-GNOME-SESSION-RESTART-001` and resumes after login. Expansion
keeps working until then. Only switching GNOME input sources (setup, repair
and rollback) is refused through the old build, because it cannot enforce the
checks the new protocol requires. Log out of GNOME and back in, then confirm
`upgrade --check` reports `running the installed build`.

If setup installed a per-user copy of the extension (under
`~/.local/share/gnome-shell/extensions`), a package upgrade does not replace
it, and logging out would load the old copy again. `upgrade --check` then
reports `update_required`; run `wayexpand setup` first, then log out. When
no copy is installed, or GNOME Shell has not loaded it, the check reports
`not_installed` or `not_in_use` and needs nothing.

### Hotkeys naming the same key two ways (next release)

Hotkey chords now name `Return`/`KP_Enter` and `Enter`, `Escape` and `Esc`,
and `Page_Up`/`PageUp`/`PgUp` and `Prior` (likewise Page Down and `Next`) as
the same key, because that is how captured keys arrive. A configuration with
two hotkeys on such a pair, for example `Ctrl+Return` and `Ctrl+Enter`, used
to load although only one of them could ever fire; it is now rejected with
`duplicate hotkey in entries N and M`. Run `wayexpand validate` before
upgrading and remove the binding you do not use.

A literal punctuation or accented key in a chord now names the keysym that
types it, which is what the keyboard reports: `Ctrl+Shift+!` is
`Ctrl+Shift+exclam`, `Ctrl+/` is `Ctrl+slash`, `Ctrl+ä` is
`Ctrl+adiaeresis`. Such chords used to load but never fire; they work now,
and a configuration that also binds the keysym spelling is rejected as a
duplicate in the same way. The plus key is written `plus` (`Ctrl+plus`),
since `+` separates the parts of a chord; `Ctrl++` is rejected with that
hint.

A key carries two names when Shift changes its symbol (Shift+1 types `!`
on a US layout and is reported as `exclam` with `1` as its other name) or
when a non-Latin layout is active (C on a Russian layout is `Cyrillic_es`
with `C`). A hotkey or the undo chord may use either name. When both names
of one key are bound to different actions, only the binding naming the
symbol the key types runs, the undo chord included, so one key press never
runs two actions; the daemon logs the shadowed binding once.
`wayexpand validate` prints a `hotkey note` for a chord naming a key no
keyboard reports (`Ctrl+PrintScreen`; XKB calls it `Print`) and for Shift
bindings on a digit and a symbol, which share one key on some layouts.

### Application profile assignments (next release)

If you use `wayexpand profile assign-app`, the IBus engine now applies those
assignments too, so fields in an assigned application expand from that
profile instead of the base library. Both the daemon and IBus now pause
matching while the focused application cannot be identified, instead of
using the base library. If expansion stops in a window after upgrading, run
`wayexpand ibus status` (IBus) or `wayexpand doctor` (window tracking); with
no assignments nothing changes. Refresh the IBus engine after upgrading
(`wayexpand setup --backend ibus`) so it runs the new build.

### Which libraries get the shared snippet layers (next release)

The daemon and the IBus engine now decide like every other component whether
a library is served with the standard layers (`snippets.d`, organization
snippets, installed packs): exactly when it is the default library and
`WAYEXPAND_CONFIG` is unset. A daemon or engine started with an explicit
path to the default library (for example a custom unit that passes
`~/.config/wayexpand/expansions.toml`) now serves those layers too, as
`doctor` already reported. The bundled units pass no path, so they are
unaffected. To serve a library alone, set `WAYEXPAND_CONFIG` or use a file
other than the default. `wayexpand metrics` no longer counts layer snippets
for a custom library.

### IBus setup with a running evdev service (next release)

`wayexpand setup --backend ibus` now stops and checks any other WayExpand
capture service before it selects IBus (it used to ask after IBus was
already selected). If you answer no, setup is rolled back and IBus is never
selected. Settings that move terminals to IBus (`ibus_terminal_preedit`)
are written only after that service has stopped.

### Upgrading to v1.3.3 from an earlier 1.x release

**No breaking changes.** Existing configurations remain loadable. Writable
configurations receive persisted UUIDs for legacy expansions during migration,
so usage statistics remain attached to snippets across loads and edits. When a
read-only source cannot be migrated, WayExpand assigns compatibility IDs
deterministically from the canonical source path and trigger; duplicate
triggers are disambiguated by their source-order occurrence. These IDs are
stable while that source identity and ordering remain unchanged, but are not a
replacement for persisted UUIDs: moving a source or reordering duplicate
triggers can change them.

Review the active backend capabilities after upgrading. Raw evdev remains an
explicit expert fallback without sensitive-field or compositor-layout signals;
it is never selected automatically.

### Upgrading to v1.2.x from v1.0.x or v1.1.x

**No breaking changes.** Your configuration is compatible.

**New features (optional):**
- `{{cursor}}` placement marker in templates
- Date math: `{{date+3d}}`, `{{time-5h}}`, etc.
- `propagate_case` for automatic case preservation
- Undo last expansion with configurable hotkey
- `app_filter` improvements (see below)

**App-filter changes:**
- Bare filters now mean exact normalized desktop app-ID matches.
- Use `app_id_exact:<id>` for the security-strength form, `app_id_glob:<pattern>` for explicit glob matching, or `title_contains:<text>` for weak title matching.
- Safe mode rejects weak app-filter operators, including globs and mutable
  process names, unless `allow_weak_app_filters = true` is explicitly
  configured. This also applies to the global `terminal_apps` and
  `raw_capture_apps` input-capture allowlists.
- **Action:** Review app-filtered snippets after upgrade; convert old substring/title intent to an explicit operator.

**Example:** `app_filter = ["app_id_exact:org.mozilla.Thunderbird"]` matches only that desktop app. `app_filter = ["title_contains:thunderbird"]` is weaker and is not a security boundary.

**Sensitive field detection:**
- evdev backend still has no password-field detection (unchanged from v1.1.x)
- input-method-v2 backend continues to suspend matching in password fields

**Daemon restart:**
- Required after replacing binaries. A running daemon may reload its
  configuration, but it continues executing the old binary until restarted.
- Verify the running build with `wayexpand upgrade-status`; it should report
  `current`. For systemd-managed services, restart the active route's service;
  for manually launched daemons, stop and relaunch using the updated binary.

### Upgrading to v1.1.x from v1.0.x

**No breaking changes.** Your configuration is compatible.

**GUI enhancements only:**
- New color packs (retro terminal themes, high contrast)
- Font scaling (0.8x-2.0x)
- German language support with in-app switching
- Better keyboard focus indicators

No daemon behavior changes.

---

## Configuration Backups

### Before Upgrading

Back up your current configuration:

```bash
install -m 600 ~/.config/wayexpand/expansions.toml \
  ~/wayexpand-backup-$(date +%Y%m%d).toml
```

### After Upgrade (If Something Breaks)

Restore from backup:

```bash
install -m 600 ~/wayexpand-backup-20260918.toml \
  ~/.config/wayexpand/expansions.toml
wayexpand service restart --yes
```

### Manual Backup

`wayexpand backup [config] [destination]` writes a private copy and never
overwrites an existing file. `wayexpand restore <backup> --check` reviews a
restore before you apply it. The GUI's Backup / Restore panel does the same.

---

## Troubleshooting Upgrades

### Daemon won't start after upgrade

Find the active service, then check its journal for errors:

```bash
wayexpand service status
journalctl --user -u <unit> -n 20
```

**Common issues:**

1. **Configuration validation failed**
   - Your TOML has a syntax error
   - Check: `wayexpand validate ~/.config/wayexpand/expansions.toml`
   - Restore backup if validation fails

2. **Missing backend**
   - You upgraded but your systemd service points to an unavailable backend
   - Run `wayexpand why` and follow its suggested action for the active route
   - If the service is running an older build, run `wayexpand upgrade --check`

3. **Socket permission error**
   - Run `wayexpand doctor` and note the socket check and affected service
   - Inspect that service's recent log with `journalctl --user -u <unit> -n 20`

### Expansions not working after upgrade

1. Ask for the likely cause: `wayexpand why`
2. Check capture readiness: `wayexpand doctor`
3. Check the configuration: `wayexpand list ~/.config/wayexpand/expansions.toml`
4. Check the active service (`wayexpand service status`) and its log:
   `journalctl --user -u <unit> -f`

### GUI shows old settings after upgrade

Close the WayExpand window, then reopen it from the applications menu. For a
release archive or per-user source installation, launch it directly with
`"$HOME/.local/bin/wayexpand-gui"` if `wayexpand-gui` is not on PATH.

---

## Downgrading (Rollback)

If an upgrade causes issues, downgrade to the previous version:

### From Source

```bash
# Stop capture/injection before replacing the active binary. This example uses
# the input-method service; `wayexpand service status` names yours.
systemctl --user disable --now wayexpand-input-method.service
git checkout 1.3.7   # the release to go back to
./scripts/install-user.sh
wayexpand validate ~/.config/wayexpand/expansions.toml
systemctl --user enable --now wayexpand-input-method.service
systemctl --user is-active wayexpand-input-method.service
```

### From PPA (only if a previous PPA version is installed and still available)

```bash
apt list -a wayexpand            # versions still available
sudo apt install wayexpand=<VERSION>
sudo apt-mark hold wayexpand  # Prevent auto-upgrade
```

After a package downgrade, verify the selected user service is active and run
`wayexpand doctor --json` before resuming normal typing. If the service cannot
be stopped, do not remove or replace its binaries; resolve the systemd error
first.

To resume auto-updates: `sudo apt-mark unhold wayexpand`

### Future AUR publication

```bash
# Until an AUR package exists, build the older release from its tag
cd /tmp && git clone https://github.com/cyberducttape/wayexpand.git
cd wayexpand
git checkout 1.3.7   # the release to go back to
makepkg -si
```

---

## Breaking Changes (By Version)

### v1.0.0 (First Stable Release)

- CLI exit codes are now stable and guaranteed
- JSON output schema is now stable and guaranteed
- Configuration format is now stable (no breaking changes in 1.x)

**If upgrading from v0.2.x:** Configuration format is compatible. No migration needed.

### Future Versions (v2.0+)

Breaking changes will be announced in release notes with migration guides. None are planned for v1.x.

---

## Multi-System Upgrades (Fleet Deployment)

If managing WayExpand across multiple machines:

### Test on one machine first

```bash
# On test system
./scripts/install-user.sh
wayexpand doctor
# Test your snippets manually
```

### Roll out gradually

1. **Pilot group:** 10% of machines
2. **Monitor:** Check `journalctl` for errors across pilot group
3. **Gradual:** 25%, then 50%, then 100%
4. **Rollback plan:** Keep previous version available

### Automated fleet upgrades

Via configuration management (Ansible, Puppet, etc.):

```bash
#!/bin/bash
set -e

# Backup
install -m 600 ~/.config/wayexpand/expansions.toml \
  ~/wayexpand-backup.toml

# Upgrade
cd ~/wayexpand
git pull
./scripts/install-user.sh

# Verify
wayexpand validate ~/.config/wayexpand/expansions.toml || {
  # Restore backup if validation fails
  install -m 600 ~/wayexpand-backup.toml \
    ~/.config/wayexpand/expansions.toml
  exit 1
}

# Restart daemon
systemctl --user restart wayexpand-input-method.service

# Health check
sleep 2
systemctl --user is-active wayexpand-input-method.service
```

---

## Getting Help

- Check [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) for known issues
- Run `wayexpand doctor` for diagnostic information
- Check the active service's log: `journalctl --user -u <unit>`
- Open an issue on GitHub with your version and error logs

---

## Version History

| Version | Date | Major Changes |
|---------|--------------|---------------|
| 1.3.9 | 2027-01-02 | Safer replacements near other text, IBus terminals and application profiles, pause on every route, hotkeys and Caps Lock fixes, clearer status and setup, D-Bus security updates |
| 1.3.8 | 2026-12-24 | niri, COSMIC, labwc, Wayfire and experimental X11 support, formatted snippets, snippet recovery, regex triggers and snippet groups |
| 1.3.7 | 2026-12-03 | Clipboard paste for terminal and browser apps on KDE, clearer IBus diagnostics, and smoother setup and upgrades |
| 1.3.6 | 2026-11-15 | Scoped first-run insertion verification to the tested app, session, build, and route |
| 1.3.5 | 2026-11-14 | Added native IBus integration and expanded GNOME support |
| 1.3.4 | 2026-10-27 | Preserved the current KWin certification smoke evidence |
| 1.3.3 | 2026-10-03 | Release tag created; release binaries were not published |
| 1.2.0 | 2026-09-23 | Backend correctness, policy enforcement, and release hardening |
| 1.1.2 | 2026-09-18 | Security hardening (P0 fixes), diagnostics improvements |
| 1.1.1 | 2026-09-18 | GUI themes, font scaling, sysadmin examples |
| 1.1.0 | 2026-09-18 | Language support, color packs, date math, cursor placement |
| 1.0.0 | 2026-09-17 | **First stable release** — stability guarantees |
| 0.2.0 | 2026-09-16 | evdev backend, GUI redesign |
| 0.1.0 | 2026-09-10 | Initial release |

---

## Stability Guarantees

See [COMPATIBILITY.md](COMPATIBILITY.md) for detailed stability guarantees across versions. In summary:

- 🔒 **Stable:** Configuration format, CLI exit codes, JSON output schema
- 🟡 **Experimental:** Desktop backend support (varies by compositor)
- ⚠️ **Unstable:** Internal APIs (changes without notice)

Upgrades within 1.x are always safe for configuration. Backend behavior may change (documented in release notes).
