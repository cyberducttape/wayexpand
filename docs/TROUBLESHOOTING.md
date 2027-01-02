# Troubleshooting WayExpand

**Navigation:** [Home](../README.md) > [Getting Started](GETTING_STARTED.md) > **Troubleshooting**

---

## Start with the symptom

| What is wrong? | First step |
| --- | --- |
| `wayexpand` is not found in this terminal | For a per-user install, run `"$HOME/.local/bin/wayexpand"` directly; if that works, add `~/.local/bin` to `PATH`. For a distro package, verify the package installed. |
| The installer failed or its CLI file is missing | Repeat the selected method from [Install](../README.md#install). Per-user installs place the CLI in `~/.local/bin`; distro packages provide `wayexpand` on `PATH`. `install-check` needs an installed CLI. |
| Installed components are missing or an update failed | Run `wayexpand install-check` to see which files need repair. |
| Desktop integration or route is not ready | Run `wayexpand setup --check` for the next action; add `--details` to inspect the desktop checks. It does not change setup. |
| WayExpand opens, but a trigger does not expand | Type the trigger once in the affected field, then run `wayexpand why`. |
| You need help from someone else | Open **Diagnostics → Export support report**, preview it, then save and review the redacted report before sharing. |

For a release archive or per-user source install, prefix the other commands in
this guide with `"$HOME/.local/bin/wayexpand"` when `~/.local/bin` is not on
`PATH`.

Start with the direct answer to **“Why didn't my expansion work?”**:

```sh
wayexpand why
```

It reports one prioritized cause and what to do next. For example, if GNOME
has not selected WayExpand, the next step is to select it in **Settings →
Keyboard** or the input-source menu, then run a live typing test in the
affected application. When organization policy allows copying, Quick Picker
remains available to copy a snippet and paste it manually while automatic
expansion is unavailable. `wayexpand why
--json` provides the same diagnosis and next action for scripts.

The report keeps the stages distinct: a local matcher preview can show that a
rule matches, but only a real application test can verify that replacement
text appeared in that application's field. Even an acknowledged output
operation does not prove the application changed its text.

To share diagnostics, open **Diagnostics → Export support report** and preview
the redacted report before saving. GNOME sessions automatically include GNOME
Shell, IBus source, and extension checks. From a terminal, run
`wayexpand support-bundle --output wayexpand-support.json`; GNOME sessions
include GNOME-specific checks automatically. Use `--gnome` to request those
checks on another desktop. Current source builds include a `first_step`
diagnosis with the likely cause and one suggested action, alongside detailed
route evidence and a redacted installation audit. Older installed versions
may only include the detailed sections; check `wayexpand --version` if the
`first_step` field is missing. Component names and states are included, while
installation paths are omitted. Inspect the report before sending it to anyone.

For the single leading finding and next step, use `wayexpand debug`. To expand
all content-free installation, input, output, and route details, use:

```sh
wayexpand debug --details
wayexpand debug --json
wayexpand debug --trigger ';http503'
wayexpand debug --test
```

`wayexpand why` first checks that the running daemon build matches the CLI;
when they differ, it asks you to resolve the installation or restart mismatch
before trusting route telemetry. On a terminal-only route,
`terminal_focus_unknown` means the
route is currently failing closed because the compositor supplied no focused
application ID. Keep the intended terminal focused and run
`wayexpand debug --focused-app-id --json`, then follow its suggested action.
`WX-EVDEV-FOCUS-006` means KWin returned its own process ID instead of the
client application ID; do not allowlist `kwin_wayland` or use a window title
as a substitute. Matching must remain blocked until client identity is
available. Use Quick Picker copy-and-paste meanwhile when organization policy
allows copying; otherwise ask your administrator about an approved route.

For a short live session, explicitly enable sanitized event counters and let
the session expire automatically (60 seconds by default, at most 300 seconds):

```sh
wayexpand debug --live
wayexpand debug --live --seconds 120
```

For app-scoped evdev routes, the live trace reports whether the focused
application is allowed, outside the allowlist, or unknown. It also reports
sanitized input, matcher, and output counter changes; it never prints
application IDs, triggers, replacement text, or clipboard contents. An
`unknown` scope means the compositor focus tracker did not provide an app ID,
so matching remains disabled for that focus until identity is available.

When scope is `outside_allowlist`, focus the affected terminal and run
`wayexpand debug --focused-app-id`. This explicit diagnostic prints only the
bounded application ID or, when KWin cannot provide one, the authenticated
focused process's exact executable path if the host permits that lookup (never
the window title or typed text), and the daemon's current app-scope decision.
When it succeeds, JSON reports `focused_app_id: null` and
`focused_process_executable`; use the path only in an explicit
`process_executable_exact:` allowlist entry. If the host denies executable
inspection but permits reading `/proc/<pid>/comm`, the command reports a
`focused_process_name` separately. That kernel task name is mutable and is a
lower-assurance identity; matching requires an explicit
`process_name_exact:<name>` filter and is never inferred from an application
ID or executable-path filter. Do not use it when policy requires a stable
executable identity. If neither identity is available, the command reports
that limitation and no identity. Its JSON
`matching_status` is one of `allowed`,
`suppressed_unknown_focus`, `suppressed_outside_allowlist`,
`scope_unverified`, `unrestricted`, or `unknown`. If it reports
`outside_allowlist`, automatic matching is suppressed for the reported focus;
compare the ID with `settings.terminal_apps` and `settings.raw_capture_apps`.
`suppressed_unknown_focus` means terminal-scoped matching is refused because
the tracker supplied no safe app ID. Check `wayexpand status --json` for
window-tracker health, then use `wayexpand debug --live` to see whether scope
becomes available. The command reports `unavailable` if the tracker has no
safe application ID or policy withholds focus identity. If the running daemon
reports an unsupported command, update and restart it before retrying.

`wayexpand debug --json` reports `WX-EVDEV-FOCUS-001` when terminal-only
matching is suppressed because focus identity is unknown, and
`WX-EVDEV-FOCUS-002` when the focused app is outside the explicit allowlist.
`WX-EVDEV-FOCUS-003` means KWin supplied a process ID but the host denied
WayExpand permission to verify its executable. In that case, adding an exact
executable-path filter cannot help until the host provides a trustworthy
identity. Do not weaken `/proc` permissions or use a title/wildcard; use an
application-ID-capable route or, when policy permits copying, the manual
copy-and-paste picker. The finding
contains no application ID, executable path, or window title.
`WX-EVDEV-FOCUS-004` means the focused process is outside the allowlist and
only a mutable process name is available. It explains the lower-assurance
`process_name_exact:` option; this is opt-in and should not be used to satisfy
a policy that requires stable application identity.
`WX-EVDEV-FOCUS-006` means KWin reported its own PID for a compositor-owned
surface, not a client process. Focus the actual application and rerun the
diagnostic. Never allowlist `kwin_wayland` to make this state appear supported.

Live output reports route-state changes, aggregate input-event counts, IBus
activity counters, and output transaction IDs/states. It never records key
values, triggers, replacement text, or clipboard contents. JSON live output is
newline-delimited event records. A debug report does not certify insertion in
an application; test a harmless expansion in each application class you rely
on. A successful GTK test does not certify Qt, Electron, terminal, browser,
remote-desktop, or sandboxed-app behavior.

`debug --test` is an interactive desktop integration check that chooses a
known harmless tutorial snippet, if one is configured. It never picks an
arbitrary personal snippet automatically. If no tutorial is available, create
one in the GUI or replace `TRIGGER` with the exact trigger (keep the quotes for
punctuation) and review a snippet with `wayexpand preview 'TRIGGER'`. Pass
that same trigger explicitly. Review the expected text first with
`wayexpand preview`, select the target application class, and confirm before
typing the trigger. It waits for sanitized capture/output evidence and then
asks you to confirm exact visible text. It never presses Enter, never retries
an uncertain output, and does not claim coverage beyond the one test session.
The GUI's **Test Expansion → Desktop Test** runs the same observation in a
disposable field after explicit consent, then displays the expected text for a
separate user confirmation. Activity counters are not correlated to the test
trigger, so the GUI labels them as observed activity and never treats them as
proof of insertion by themselves.

Finding IDs such as `WX-CONFIG-001`, `WX-GNOME-IM-001`, `WX-IBUS-002`,
`WX-IBUS-RELOAD-001`, `WX-INPUT-001`, `WX-OUTPUT-001`, `WX-POLICY-001`,
`WX-SERVICE-002`, `WX-VERSION-001`, `WX-WAYFIRE-FOCUS-001`, `WX-WAYFIRE-IM-001`,
and `WX-WINDOW-ENV-001` are stable references
for support reports and automation.

### Browser text fields do not expand

Browser and Electron clients are not certified as a general WayExpand route.
On Plasma, native Wayland browsers use KWin's IBus Wayland bridge. Do not set
`GTK_IM_MODULE=ibus` or `QT_IM_MODULE=ibus` globally in a Plasma Wayland
session; those legacy toolkit overrides can conflict with KWin's compositor-
managed IBus integration. Check
`wayexpand ibus status --json` for the `desktop` check. If it reports
`WX-KWIN-IBUS-001`, select **IBus Wayland** in System Settings → Keyboard →
Virtual Keyboard, then log out of Plasma and back in. If KWin repeatedly
crashes `ibus-ui-gtk3`, update or repair the system IBus package and inspect
`coredumpctl info ibus-ui-gtk3` before retesting.

If the diagnostic reports `WX-KWIN-IBUS-002`, it found a recent IBus helper
segmentation fault for the current user. The finding includes the number of
matching crashes in its bounded seven-day sample and the latest crash age when
the journal provides a timestamp. When available, it also reports the package
name and version recorded for the process that crashed. This is the crashed
process's package metadata, not proof of the currently installed version or
that a distribution fix is present. When
the latest dump has both `g_utf8_pointer_to_offset` and Wayland-dispatch
frames, the diagnostic reports that it resembles Fedora bug 2444787, a
Wayland surrounding-text anchor crash. This signature is evidence about the
IBus helper, not proof that every crash has the same cause. Inspect the
recorded PID with `coredumpctl info <PID>` and check whether your
distribution's IBus package includes the corresponding fix. If the helper is
running again, first run
`wayexpand ibus watch --seconds 30` and test a harmless trigger in the affected
application; a historical crash alone is not a reason to restart the desktop
session. If input still does not arrive, update the IBus package supported by
your distribution and log out of Plasma and back in. If the helper is not
running, inspect the coredump, update the IBus package, select **IBus Wayland**
in Virtual Keyboard settings, and log out and back in. If the crash recurs,
report the backtrace and exact package version to your distribution or IBus
maintainers.

If `wayexpand ibus status` reports `WX-IBUS-TOOLKIT-001`, remove the legacy
variables from Plasma login files, run
`systemctl --user unset-environment GTK_IM_MODULE QT_IM_MODULE`, then log out
and back in so the session bus and compositor start with clean environment.

If `wayexpand debug --json` reports `WX-IBUS-004`, the IBus daemon process is
not answering on its private D-Bus. A running process or a remembered engine
selection does not establish that the desktop can deliver browser input to
WayExpand. Restore the desktop-managed IBus session, then confirm the daemon
check passes in `wayexpand ibus status --json` before testing a browser field.

An older WayExpand CLI may instead say that `org.freedesktop.IBus` has no
owner on the desktop session bus. IBus normally serves clients on the private
address returned by `ibus address`, so that message alone does not show that
the daemon is down. Update WayExpand and rerun `wayexpand ibus status --json`;
the current diagnostic probes IBus's private bus and checks KWin's Wayland
bridge separately. Do not restart IBus solely because the old session-bus
check failed.

Check the capture scope with `wayexpand status --json`. If `source` is `evdev`
and `terminal_apps_only` is `true`, the daemon matches only its configured app
allowlist. For the terminal-only setup that means terminal IDs; the explicit
browser fallback may add `raw_capture_apps` to the same allowlist. `wayexpand
ibus status` reports the IBus route separately. Do not broaden capture to
every application to work around an inactive IBus path.

To observe whether the browser sends input to IBus, run
`wayexpand ibus watch --seconds 30`, switch to the browser, and type harmless
text. The watch reports counts and field capabilities only, not the typed text.
If it reports no new keys, the browser is not routing this field through the
WayExpand IBus engine. If it reports `no-surrounding-text`, IBus cannot safely
replace a trigger in that field. The telemetry does not identify the app, so
do not treat this result as proof about every browser field. Do not add a
browser to `terminal_apps`. If you explicitly accept global raw keyboard
observation and the absence of password-field detection, configure
`settings.raw_capture_apps` and follow the standalone browser-scoped evdev setup in
`docs/IBUS_ENGINE.md`. IBus and evdev cannot currently be enabled together;
the runtime has no atomic ownership transfer. Select IBus alone, or configure
a standalone evdev route with explicit raw-capture consent. If no app list
exists, standalone evdev setup seeds known browser app IDs; replace them if
your browser uses a different ID. This remains non-atomic and cannot detect
password fields. Otherwise use the Quick Picker's reviewed copy-and-paste path
when organization policy allows copying.

### WX-POLICY-001

IBus is active, but replacement is disabled because `compatibility_mode` is
`"off"`. This is the default because IBus trigger deletion and replacement
commit are separate operations. If you choose to accept that non-atomic route,
run `wayexpand setup --backend ibus` interactively and review its replacement
authorization prompt. Do not use `--yes` to grant consent. Managed systems
should change this setting only through an approved policy. Then rerun
`wayexpand ibus status` and test a harmless expansion in the intended app.

### WX-GNOME-IM-001

The GNOME IBus session, source registration, or active source could not be
verified. Active-source status comes from the live GNOME Shell
`InputSourceManager`; the deprecated `org.gnome.desktop.input-sources current`
key is ignored and does not prove activation. If the active-source check is
unknown, update/enable the WayExpand GNOME Shell extension and log out and back
in so its Shell bridge is loaded.
Inspect the individual GNOME session, source-registration, and active-source
checks with `wayexpand ibus status --json`. Run
`wayexpand repair --gnome-input-source` to register and select the source
through GNOME Shell, then independently verify the IBus engine.
Configuration readiness does not prove that a text field receives input or
that an application applied a replacement. Run `wayexpand debug --test` to
use the harmless tutorial snippet when configured. If it is unavailable,
replace `TRIGGER` with the exact trigger (keep the quotes for punctuation),
review it with `wayexpand preview 'TRIGGER'`, then pass that trigger to
`wayexpand debug --test 'TRIGGER'`. Confirm the visible
result in the affected application.

### GNOME setup continuation

If setup installed the Shell extension and asked for a logout/login, its
continuation is valid only in a GNOME Wayland session and expires after 14
days. On another desktop, ordinary `wayexpand setup` uses that desktop's
normal backend recommendation and leaves the continuation untouched. Each
configuration has its own continuation, kept privately in
`~/.local/state/wayexpand/setup-resume/` (never beside the configuration,
so a read-only configuration directory works) and bound to the
configuration file with every symbolic link resolved, also one that does
not exist yet. Pausing, finishing or cancelling setup for one configuration
does not affect another, and every path to one configuration reaches the
same continuation. Each pause is a separate transaction with a random id:
a login entry left from a cancelled pause neither removes nor continues a
newer pause of the same configuration. To discard an abandoned or
unsupported continuation, run `wayexpand setup --cancel-resume`. A
continuation saved by an earlier version, beside the configuration, is not
resumed; run setup again.

While the continuation is pending, setup also writes a one-time login entry,
`~/.config/autostart/wayexpand-finish-setup.desktop`, which runs
`wayexpand-gui --finish-setup CONFIG --transaction=ID` in GNOME sessions only, with the
absolute path of the configuration whose setup paused, so a custom
configuration is the one resumed. WayExpand removes the entry when it starts
from it, and when that configuration's setup finishes or its continuation is
cancelled, so it never starts WayExpand at every login. Finishing or
cancelling another configuration's setup leaves the entry alone. Paths that
would need escaping in a desktop entry (control characters, `"`, `` ` ``,
`$` or `\`) are not written; setup then asks you to reopen WayExpand
yourself. WayExpand writes the entry only with operations that fail when a
file is already there, and deletes only an entry it has moved to a private
name and checked, so a file with that name that it did not write is not
replaced or deleted. If another program writes there while WayExpand is
putting a file back, the newer file stays and the error says where the
older one was kept. On a home filesystem without hard links the entry is
created directly. On one without no-replace renames no entry is added,
because it could not be removed safely; an entry already there is left in
place, and WayExpand says so and how to delete it by hand. If the entry
cannot be written, setup says so: after logging back in, open WayExpand and
choose **Finish setup**. Only one setup reopens WayExpand at login: while
one configuration's setup is pending, setup for another configuration does
not take over the entry and says which configuration holds it; finish or
cancel that setup first, or open WayExpand by hand after logging in. Only the first pause
of a continuation adds it: if setup pauses again after a login, open WayExpand
and choose **Finish setup**, and run `wayexpand doctor --gnome` to see why
GNOME has not loaded the extension. The GUI's logout card has a
**Continue setup automatically after login** checkbox that adds or removes the
entry. Launched this way, the GUI continues setup without another click only
when the replacement consent was already saved, the setup plan recorded
when setup paused (the IBus route, the `compatibility_mode`, any
`--terminals` or `--evdev-apps` coverage, and the exact WayExpand build) matches
what it would run now, no administrator step is needed, and the setup check finds no problem that setup cannot fix by itself
(such as IBus having been uninstalled meanwhile); otherwise it shows the
review with the new problem. If GNOME does not start logging out when you
choose **Log out now**, WayExpand says so; log out from the system menu
instead.

### WX-PORTAL-001

**Portal authorization required.**

WayExpand has not established the requested RemoteDesktop/EIS session. Review
the portal prompt and approve only when you intentionally started a libei test
or selected a route that needs it. To request a fresh session, run
`wayexpand backend test --injection`; to clear a saved restoration token, run
`wayexpand portal reset`. This permission does not grant evdev access.

### WX-INPUT-001

**Input route unavailable.**

The active route cannot currently provide usable matching input. Run
`wayexpand debug`, `wayexpand backend profile --current`, and
`wayexpand setup --check --json`. Review the reported live capabilities and
policy separately from the desktop profile; a profile is guidance, not proof
that a protocol is available or certified.

### WX-OUTPUT-001

**Output route unavailable.**

Inspect `wayexpand status` and `wayexpand debug`. If an earlier insertion is
reported partial or uncertain, inspect the target application's text before
retrying. Never replay an output whose effects are uncertain.

For detailed backend and service snapshots:

```sh
wayexpand --version
wayexpand doctor
wayexpand status --json
systemctl --user status wayexpand-input-method.service --no-pager
journalctl --user -u wayexpand-input-method.service -n 80 --no-pager
```

## Common Issues

### Configuration invalid

**Error:** `wayexpand: configuration invalid`

**Solutions:**
1. Run `wayexpand doctor` to see the specific error
2. Validate TOML syntax: `wayexpand validate ~/.config/wayexpand/expansions.toml`
3. Check file permissions: `ls -la ~/.config/wayexpand/expansions.toml` (should be 0600)

**Common causes:**
- Malformed TOML (missing quotes, commas, brackets)
- Duplicate triggers in the same config file
- File writable by group or other users (use `chmod 600`)
- Untrusted parent directory or symlink
- Non-regular file (directory instead of file)

**Never bypass security checks with `chmod 777`** — fix the actual issue.

### Service is active but snippets do not expand

**Symptoms:** Daemon is running, but triggers don't work

**Diagnosis:** start with `wayexpand explain`, which asks the running daemon
why a specific trigger would or would not expand right now: whether the trigger
or an alias is recognized, the match mode, the focused application against the
snippet's app filter, pause, password-field and composition state, organization
policy, and whether the output backend is connected. It ends with the first
check that blocks the expansion. (Where administrator policy makes the control
socket read-only, live answers give only a generic reason; use `--offline` for
detailed configuration checks.)

```sh
wayexpand explain ';sig'           # Live answer from the daemon
wayexpand explain ';sig' --json    # The same, for scripts
wayexpand explain ';sig' --app org.kde.konsole --offline  # From the config alone
```

```sh
wayexpand status           # Check connection state
wayexpand doctor           # Verify backend selection
echo "$WAYLAND_DISPLAY"    # Confirm Wayland session
```

**Common causes:**
- Using stdin harness instead of input-method-v2
- Daemon is reconnecting to compositor
- Compositor doesn't support input-method-v2 (try `wayexpand doctor` to see what's available)
- Wrong backend selected (check `wayexpand status`)

### Form snippet is recognized but no form opens

Form fields such as `{{field:hostname}}` need the route to verify the trigger
at the text cursor and identify the same input target after the form closes.
The IBus route uses the IBus input-context identity and checks surrounding
text; its replacement is not atomic and the route is not production certified.
The evdev/libei route cannot verify the trigger at the cursor, so it refuses
forms even when ordinary static snippets work.

```sh
wayexpand status --json
wayexpand explain '.incident' --json
```

Check `replacement_assurance` in status and the `replacement assurance` check
in the explanation. On a best-effort route, remove `{{field:...}}` to make the
snippet static, or switch to IBus if it is available and its limitations are
acceptable. Do not disable replacement checks to make a form open.

**Solution:** Verify `state=connected` and that the input-method unit (not the harness) is enabled:
```sh
systemctl --user status wayexpand-input-method.service
systemctl --user enable wayexpand-input-method.service  # if needed
systemctl --user restart wayexpand-input-method.service
```

### Setup was cancelled or stopped part-way

When setup switches the service route, it records each change in
`~/.local/state/wayexpand/setup-route-transaction.json` before making it. If
the new route fails, or you cancel setup in the GUI or with Ctrl+C, setup
undoes exactly what it changed: it stops the new unit, restores its
enablement and the systemd user environment, then starts the previous
service again and checks that it serves its previous route. If setup was
killed before it could finish, the next `wayexpand setup` finishes the undo
first; to do only that, run:

```sh
wayexpand setup --recover
```

If setup completed service checks but you skipped the first real expansion,
WayExpand keeps the previous-route snapshot. After a harmless expansion
works, confirm it with `wayexpand setup --accept-unverified`. If it fails,
restore the previous route with:

```sh
wayexpand setup --rollback-unverified
```

If the daemon or its configuration changed since that test, run
`wayexpand setup --verify-unverified` to perform a fresh test against the
current route before clearing the snapshot. It uses only a known harmless
tutorial expansion and keeps the rollback available if the test fails or the
route changes during the test.

The GUI clears this snapshot after its controlled test succeeds. A later
route change is blocked until the unverified route is accepted or rolled
back.

### Service does not reconnect after signing in

The service runs under the systemd user manager, which does not always have
the new session's display variables at login. `wayexpand setup
--persist-session-environment` (or "Start WayExpand automatically at login"
in the GUI after the first expansion works) installs a reversible login
entry that refreshes them and restarts, or recovers, the route you enabled.
Check whether it has run since it was installed:

```sh
wayexpand setup --session-integration-status
```

It reports four things separately. `Installed` means the entry exists, and
`Executed` names the outcome of its last run. `Service ready after login:
verified` means a run after installation found this build serving, with the
configuration loaded and an output route available. `Expansion verified` is
never claimed at login, because nothing types into an application then. Type
a snippet, or run `wayexpand doctor --certify`. If the service is still
unverified after a new login, `Executed` says whether the entry did not run,
found no enabled route, or started a service that did not become ready.
Standalone compositors such as Sway, Hyprland, niri, labwc and Wayfire do not
run XDG autostart entries by themselves; setup prints the line to add to the
compositor's startup configuration. Remove the entry with
`wayexpand setup --remove-session-integration`.

### Control socket unavailable

**Error:** `control socket unavailable`

**Solutions:**
1. Ensure `XDG_RUNTIME_DIR` is set: `echo $XDG_RUNTIME_DIR`
2. Verify it's user-owned: `ls -la $XDG_RUNTIME_DIR`
3. Check permissions (should not be group/world-writable): `stat $XDG_RUNTIME_DIR`

**If using custom socket path with `WAYEXPAND_SOCKET`:**
- Parent directory must exist and be a directory
- Parent must not be group or world-writable
- Current user must own the directory

**Cleanup stale socket (only if owned by you):**
```sh
rm $XDG_RUNTIME_DIR/wayexpand.sock  # or $WAYEXPAND_SOCKET
systemctl --user restart wayexpand-input-method.service
```

### Reload was rejected

**Situation:** Changed config file, but reload failed

**Why this is safe:** The daemon keeps the previous working configuration by design. Bad configs never become active.

**Fix it:**
```sh
wayexpand validate                              # Find the error
# Edit the file to fix the problem
wayexpand reload                                # Try again
wayexpand status                                # Verify it worked
```

**Tip:** If your editor saves repeatedly, wait for atomic writes to finish before retrying.

### GUI will not start

**Error:** `wayexpand-gui` crashes or doesn't appear

**Diagnosis:**
```sh
wayexpand-ui              # Try the terminal UI instead
wayexpand doctor          # Check if graphics are the issue
echo $WAYLAND_DISPLAY     # Confirm Wayland session
```

**Common causes:**
- Graphics/rendering issues (try `wayexpand-ui` as fallback)
- Wrong session environment
- Headless machine (no display)
- Missing font or theme data

**Solutions:**
- Use the terminal UI (`wayexpand-ui`) as a workaround
- Ensure you're running in the graphical session: `echo $WAYLAND_DISPLAY` should be set
- Check journal for graphics errors: `journalctl --user -n 50`

### Output backend reconnects

**Situation:** Replacements are being re-injected or connection keeps breaking

**Why this happens:** Transport failures are retried with bounded backoff. Failed replacements are NOT replayed because the compositor may have partially accepted them.

**What to do:**
1. Wait for `state=connected` to return:
```sh
wayexpand doctor  # Checks connection status
```
2. Type a fresh trigger (don't retry the same one)
3. If it keeps reconnecting, check the logs:
```sh
journalctl --user -u wayexpand-input-method.service -f
```

**Permanent errors** (validation or protocol problems) require operator action and are not retried indefinitely. Check `wayexpand doctor` output for what's wrong.

### Output route stalled

**Situation:** `wayexpand doctor` prints `Output route: stalled`, or
`wayexpand status` shows `output_health=stalled`; nothing expands.

**Why this happens:** an output operation did not finish within its deadline
and the backend is still inside a compositor or portal call. WayExpand will
not open a new output connection until that call returns, because a late
operation could otherwise type into whichever window is now focused. Some
backends never return from a wedged call.

**What to do:**
1. Restart the daemon; this is the controlled reset and discards the stuck
   call. `doctor` names the unit, for example:
```sh
systemctl --user restart wayexpand-evdev.service
```
2. Check the text you were editing. `output_uncertain_total` counts
   transactions whose target effect is unknown; they are never retried.
   `output_partial_total` specifically counts failures after insertion began.
   The GUI raises a separate partial-insertion warning, and the recent outcome
   trace identifies the transaction without retaining its text.
3. If it recurs, capture `journalctl --user -u <unit>` around the stall for a
   bug report.

## Compositor-Specific Issues

### GNOME Shell extension readiness

`wayexpand doctor --gnome --json` reports extension readiness independently
from the extension files on disk:

- `not-loaded-this-session` means GNOME answered the status query, the enabled
  extension matches the installed build, and Shell has not loaded it this
  session. Log out and back in, then rerun the doctor.
- `session-bus-unavailable` means the Shell status query could not establish a
  usable session-bus connection. Run the doctor from the active GNOME session
  and inspect the D-Bus/extension evidence; this state alone is not a reason to
  log out.
- `extension-failed` means GNOME reported a load error or the tracker protocol
  failed. Inspect the reported extension error and handshake before reinstalling
  or restarting anything.
- `unknown` means there is not enough evidence to choose one of those causes.
  Follow the targeted command in the report; do not assume a desktop restart is
  required.

### KDE Plasma (KWin) — app_filter / window tracking issues

#### Window tracking unavailable

**Symptoms:**
- `wayexpand doctor` reports "window tracker not reachable"
- App filters are silently ignored (fail-closed)

**Causes:**
- KWin < 6.0 or built without scripting support
- D-Bus session bus connectivity issues
- KWin scripting engine crashed or was reloaded

**Fix:**
1. Check KWin version: `kwin_wayland --version` (should be 6.0+)
2. Test D-Bus connectivity:
```sh
dbus-send --session --print-reply --dest=org.kde.KWin /Scripting \
  org.freedesktop.DBus.Introspectable.Introspect
```
3. If that fails, restart KWin: log out and back in

#### KWin script registration delay

**Symptom:** When enabling app filters, a 1–2 second delay may appear while the
GUI waits for KWin to identify the focused application.

**Why it happens:** The `loadScript()` call returns before the D-Bus object is fully registered

**This is expected and no longer blocks the window.** Detection runs in a
background worker; the GUI shows a spinner and offers **Cancel** while the
first KWin script registration completes. Subsequent calls are usually faster.

**Advanced:** To adjust retry behavior, rebuild with different constants in `crates/backend-kwin-window/src/lib.rs`:
```rust
const LOAD_RETRY_ATTEMPTS: u32 = 15;                          // Number of attempts
const LOAD_RETRY_DELAY: Duration = Duration::from_millis(150); // Delay between attempts
```

#### Stale KWin scripts after daemon crash

**What can happen:** If the daemon is killed with `kill -9`, KWin scripts may remain

**Impact:** Low — script filenames use random nonces to prevent collisions

**Automatic cleanup:** Normal daemon shutdown cleans these up automatically

**Manual cleanup (if concerned):**
```sh
ls "$XDG_RUNTIME_DIR"/wayexpand-window-tracker-*.js 2>/dev/null || echo "None found"
# Stop the WayExpand service before removing stale tracker scripts.
```

### Wlroots Compositors (Sway, Hyprland, labwc, Wayfire, river) and niri

#### App_filter never matches on a wlroots or niri desktop

**Why:** WayExpand reads the focused window from the compositor's IPC socket,
found through `SWAYSOCK` (Sway), `HYPRLAND_INSTANCE_SIGNATURE` (Hyprland) or
`NIRI_SOCKET` (niri). On labwc and Wayfire it reads a Wayland protocol, but
recognizes the desktop by `LABWC_PID` (only if that labwc serves the
display named by `WAYLAND_DISPLAY`) or `XDG_CURRENT_DESKTOP`. A systemd
user service only sees those variables if the session exported them
(`WX-WINDOW-ENV-001`). Check with `wayexpand doctor`, or:

```sh
systemctl --user show-environment | grep -E 'SWAYSOCK|HYPRLAND_INSTANCE_SIGNATURE|NIRI_SOCKET|LABWC_PID|XDG_CURRENT_DESKTOP|WAYEXPAND_SEAT'
```

`wayexpand setup --backend input-method` (or `evdev`), run from a terminal
inside the desktop session, gives the service this session's variables for
the current login, including `DISPLAY` and `XAUTHORITY` in X11 sessions, and
removes stale display, desktop-identity and compositor variables from another
session. It prints what it changed. To keep compositor IPC variables after you log in
again, add one line to the compositor config:

```sh
# Sway (~/.config/sway/config); many distributions ship this already
exec systemctl --user import-environment SWAYSOCK WAYLAND_DISPLAY XDG_CURRENT_DESKTOP
# Hyprland (~/.config/hypr/hyprland.conf)
exec-once = systemctl --user import-environment HYPRLAND_INSTANCE_SIGNATURE WAYLAND_DISPLAY XDG_CURRENT_DESKTOP
# niri (config.kdl); niri-session already does this
spawn-sh-at-startup "systemctl --user import-environment NIRI_SOCKET WAYLAND_DISPLAY XDG_CURRENT_DESKTOP"
# labwc (~/.config/labwc/autostart); labwc does this itself on a real display
systemctl --user import-environment LABWC_PID WAYLAND_DISPLAY XDG_CURRENT_DESKTOP
# Wayfire (wayfire.ini, under [autostart])
env = systemctl --user import-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP
```

For a non-default multi-seat setup, also export the intended seat name to the
user service manager (for example, `systemctl --user set-environment
WAYEXPAND_SEAT=seat1`) and restart WayExpand. The value must match the
compositor's `wl_seat.name`; evdev capture additionally requires the same
value in udev `ID_SEAT`. With no setting, evdev capture is limited to `seat0`.

On Hyprland, a keyboard-interactive layer makes the focused application
unavailable when the compositor exposes layer keyboard interactivity through
its Lua REPL API. Older/legacy configurations use a conservative fallback that
treats any mapped layer as potentially interactive. App-filtered expansions
resume after a fresh snapshot confirms a usable window context. This tracking
remains best-effort; it does not prove which surface receives keyboard input.

Then restart the active service with `wayexpand service restart --yes`. Use the
app ID that
`swaymsg -t get_tree` (`app_id`, or `window_properties.class` for Xwayland
windows) or `hyprctl activewindow` (`class`) reports.

river has no window tracking; app filters fail closed (never match) there.

#### WX-WAYFIRE-IM-001

Wayfire turns input-method-v2 off by default, so the recommended route is
unavailable. Run `wayexpand setup` in a terminal and accept its offer to
add the setting (it backs up `wayfire.ini` first, and refuses a symlinked
file), or add it yourself. Restart Wayfire (the protocol is set up only at
startup), then run `wayexpand setup` again:

```ini
[workarounds]
enable_input_method_v2 = true
```

#### WX-WAYFIRE-FOCUS-001

With `keep_last_toplevel_activated` on, Wayfire's default, a launcher or
other layer-shell surface with keyboard focus leaves the window under it
activated. WayExpand cannot tell that you are typing in the launcher, so
snippets filtered to that window can expand there. Turn it off in
`wayfire.ini` (`wayexpand setup` offers to); Wayfire applies the change
without a restart:

```ini
[workarounds]
keep_last_toplevel_activated = false
```

#### Hyprland: the focused field stops expanding after WayExpand restarts

Hyprland connects an input method to a text field only when the field turns
text input on, which happens when it gains focus. After the WayExpand
input-method service starts or restarts, the field that already had focus
is not connected, so typing there is not seen. Click another window and
back (or another field), and expansion works again. Logging in starts the
service before any field has focus, so this does not happen at login.

### Another input method holds the seat (Fcitx5, Omarchy)

On wlroots compositors and niri, only one client can hold the
input-method interface for a seat. If Fcitx5, IBus, or an on-screen keyboard
already holds it, the compositor withdraws WayExpand's grab: the daemon keeps
retrying, `wayexpand status` shows `input_last_disconnect_reason=input_method_unavailable`,
and `wayexpand why` reports `WX-IM-TAKEN-001`.

Omarchy (Hyprland under uwsm) sets Fcitx5's environment variables in
`~/.config/environment.d/fcitx.conf`. If Fcitx5 is running there, choose one:

- Stop Fcitx5 and keep it from starting, if you do not use it, then
  `wayexpand service restart --yes`.
- Keep Fcitx5 and use the evdev route instead:
  `wayexpand setup --mode maximum` (read
  [BACKENDS_SENSITIVE_FIELDS.md](BACKENDS_SENSITIVE_FIELDS.md) first).

Omarchy expects your own autostart entries in `~/.config/hypr/autostart.conf`,
in the form `exec-once = uwsm-app -- <command>`. WayExpand itself runs as a
systemd user service, so it does not need an entry there. Omarchy has not been
tested with WayExpand; this section is based on Omarchy's shipped
configuration.

### GNOME

#### App_filter never matches on GNOME

**Why:** Mutter has no window-tracking protocol, so WayExpand learns the focused
application from its own GNOME Shell extension. Without the extension, or on a
Shell version it does not declare (it declares 46, 48, 50 and 51), app-filtered
snippets fail closed.

**Fix:** Run `wayexpand doctor --gnome`. It says whether the extension is
missing, disabled, in error, or waiting for you to log out and back in.
`wayexpand setup` installs and enables it. See also
[GNOME Shell extension readiness](#gnome-shell-extension-readiness).

## Network and Permissions

### Evdev permissions issues

**Symptom:** Snippets don't expand when using `--source=evdev`

Evdev is a best-effort compatibility backend. Because it observes keyboard
events non-exclusively, very fast typing can race with trigger replacement and
produce an unexpanded trigger or overlapping text. The quiet period reduces
this risk but cannot make replacement atomic; use an interception-capable
protocol when that guarantee is required.

**Check the active-seat ACL (default):**
```sh
getfacl /dev/input/eventN  # Look for an ACL entry for the active user
wayexpand doctor
```

**Fix (default active-seat mode):**
```sh
sudo ./scripts/install-evdev-permissions.sh --access=active-seat
systemctl --user restart wayexpand-evdev.service
```

If active-seat/logind is unavailable, explicitly choose the legacy fallback:
```sh
sudo ./scripts/install-evdev-permissions.sh --access=input-group
# Log out and back in if the installer changed group membership.
systemctl --user restart wayexpand-evdev.service
```

### Portal connection issues (libei)

**Symptom:** `wayexpand doctor` shows libei unavailable or keeps reconnecting

**Diagnosis:**
```sh
wayexpand doctor --json | grep -A5 portal_session
```

**Common causes:**
- xdg-desktop-portal not running
- Portal session expired or revoked
- Permission token corrupted

**Fix:**
```sh
# Reset the portal token
wayexpand portal reset

# Restart the daemon
systemctl --user restart wayexpand-input-method.service

# Daemon will re-prompt for permission on next use
```

## Performance Issues

### Slow matches with many snippets

Matching itself measured about 3 µs per input event at 10,000 snippets
([BENCHMARKS.md](BENCHMARKS.md)). Visible delays usually come from output
pacing (the libei keysym fallback types about one character per 12 ms) or
from command-backed snippets.

**If experiencing slowness:**
1. Check snippet count: `wayexpand validate --json` (`expansion_count`)
2. Compare matcher and injection latency: `wayexpand status --json`
   (`matcher_latency_p95_us`, `injection_latency_p95_us`, and
   `injection_latency_profiles` by output mode and size)
3. Check the output mode: `wayexpand doctor` reports whether text is
   inserted directly or typed key by key
4. Check for slow commands: `grep -E '^\[\[expansion' ~/.config/wayexpand/*.toml | grep -A5 program`

**Optimize:**
- Remove unused snippets
- Limit command timeouts to 1-2 seconds
- Use specific triggers instead of very short ones

### Daemon memory usage

The daemon reports its own resident memory in `wayexpand status --json`
(`memory_rss_kib` and `memory_high_water_kib`). The 10,000-snippet benchmark
process peaked at 125,304 KiB (about 122 MiB) RSS, including the benchmark harness; see
[BENCHMARKS.md](BENCHMARKS.md).

**Check current usage:**
```sh
systemctl --user status wayexpand-input-method.service
ps aux | grep wayexpand
```

**If using significant memory:**
- Reduce snippet count
- Check for commands with large output (limited to 1 MiB anyway)
- Restart daemon to reset any accumulated state: `systemctl --user restart wayexpand-input-method.service`

## Debugging

### Enable debug logging

View full daemon logs:
```sh
journalctl --user -u wayexpand-input-method.service -f
```

Filter by level:
```sh
journalctl --user -u wayexpand-input-method.service --priority=debug
journalctl --user -u wayexpand-input-method.service --priority=err
```

### Reproduce an issue

1. Gather diagnostic info:
```sh
wayexpand --version
wayexpand doctor --json > /tmp/wayexpand-diagnostic.json
journalctl --user -u wayexpand-input-method.service -n 100 > /tmp/wayexpand-logs.txt
```

2. Describe the steps to reproduce
3. Share the diagnostic info when reporting an issue

### Test with simple config

Create a minimal test config:
```sh
umask 077
cat > /tmp/test-expansions.toml << 'EOF'
[[expansion]]
trigger = ";hello"
replacement = "Hello, World!"
EOF

wayexpand validate /tmp/test-expansions.toml
wayexpand-daemon /tmp/test-expansions.toml  # Test without installing
```

## Getting Help

**Before reporting an issue:**
1. Start with `wayexpand why` and follow its next action
2. Try the result once in a harmless text field
3. Preview and save **Diagnostics → Export support report**, or create one with
   `wayexpand support-bundle --output wayexpand-support.json`
4. Search existing issues: https://github.com/cyberducttape/wayexpand/issues

**When reporting:**
- Review the redacted support report before attaching it
- Include your desktop/compositor version
- Describe the exact steps to reproduce and what appeared in the test field

Do not attach raw journal output or configuration files unless a maintainer
asks for them; they can contain paths or other information that the support
report deliberately omits.

**Resources:**
- [GETTING_STARTED.md](GETTING_STARTED.md) — Installation and first steps
- [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) — What's tested vs. experimental
- [FOR_SYSADMINS.md](FOR_SYSADMINS.md) — Enterprise deployment and diagnostics
- [OPERATIONS.md](OPERATIONS.md) — Daemon management and monitoring
- GitHub Issues: https://github.com/cyberducttape/wayexpand/issues

## Troubleshooting Checklist

**Navigation:** [Home](../README.md) > [Getting Started](GETTING_STARTED.md) > [Troubleshooting](TROUBLESHOOTING.md) > **Checklist**

Use this page when WayExpand is installed but a snippet does not expand. The
flow is intentionally output-driven: collect the diagnostic line, apply the
matching fix, and then retest with a harmless snippet.

## 1. Capture a diagnostic snapshot

Run these commands as the same user who runs the daemon:

```sh
wayexpand --version
wayexpand doctor
wayexpand status --json
systemctl --user status wayexpand-input-method.service --no-pager
journalctl --user -u wayexpand-input-method.service -n 80 --no-pager
```

Do not paste snippet contents, passwords, portal tokens, or full environment
dumps into an issue. `wayexpand doctor --json` is useful for automation, but
the human-readable output explains the remediation more clearly.

## 2. Read the result from top to bottom

### `Config validation: OK`

Continue to the control socket and backend lines. If it says `FAILED`, or the
file is `not found`/`unreadable`, fix the configuration before investigating
the compositor.

```sh
wayexpand validate ~/.config/wayexpand/expansions.toml
stat -c '%a %U:%G %n' ~/.config/wayexpand/expansions.toml
chmod 600 ~/.config/wayexpand/expansions.toml
```

The file must be a regular file owned by you (or root), and its parent
directories must not be writable by another user. Fix a reported parent with
the exact path printed by `doctor`, for example:

```sh
chmod go-w ~/.config ~/.config/wayexpand
```

Do not use `chmod 777`; it disables the security property the check is
protecting. After editing, run `wayexpand validate` again, then:

```sh
wayexpand reload
wayexpand status --json
```

### `Control socket: disabled` or `control socket unavailable`

The daemon and CLI cannot coordinate without a private runtime directory.

```sh
printf 'XDG_RUNTIME_DIR=%s\n' "$XDG_RUNTIME_DIR"
stat -c '%a %U:%G %n' "$XDG_RUNTIME_DIR"
systemctl --user restart wayexpand-input-method.service
```

If `XDG_RUNTIME_DIR` is empty, start the command from the graphical user
session rather than a root shell, cron job, or unrelated SSH environment. If
you intentionally use `WAYEXPAND_SOCKET`, its parent must exist, be owned by
you or root, and not be group/world-writable.

### Backend line says `Implemented` but no usable combination is printed

`Implemented` means code exists; it does not mean that the current compositor
has advertised the protocol. The probe lines are the decision:

| Doctor output | Meaning | Next action |
| --- | --- | --- |
| `input-method-v2 probe: manager and seat connection succeeded` | Experimental direct Wayland path is available | Use only with explicit opt-in if accepting possible loss of Escape, arrows, or function keys |
| `wlroots probe: virtual keyboard globals available` | A wlroots output path was detected | Use `--source=evdev --backend=wlroots` only when doctor lists it as usable |
| `RequiresPermission` / `permission=Required` | The device or portal needs explicit access | Apply the evdev or portal remediation below; raw evdev is never automatic |
| `ActionRequired` / `permission=NotApplicable` | A setup step such as IBus registration, input-source selection, or replacement consent remains | Follow the named guided setup action; no operating-system permission is implied |
| `Unavailable` / `NotImplemented` | The path cannot be used in this session | Choose another path or compositor |
| `Capture readiness: NOT READY` | No complete source + output pair was found | Resolve the first unavailable probe; do not keep restarting the daemon |
| `Capture readiness: RAW KEYBOARD PERMISSION REQUIRED` | Input event nodes are inaccessible; they may include a keyboard, but WayExpand cannot verify that yet | Only if you deliberately choose maximum compatibility, inspect the active-seat rule with `sudo wayexpand-install-evdev-access --dry-run`; apply it only after reviewing the global keyboard-observation and sensitive-field tradeoffs, then log out and back in |
| `Capture readiness: AUTHORIZATION REQUIRED` | A backend such as libei was detected heuristically but requires interactive portal consent; doctor remains unhealthy | Start it deliberately only after reviewing the authorization requirements; treat connection failure as unresolved |
| `Capture readiness: AVAILABLE TO TRY` | A non-invasive protocol or component probe succeeded, but client typing is not end-to-end verified | Start it deliberately only after reviewing the backend limitations; run certification before treating it as supported |

Inspect the conservative selection explanation before choosing a backend:

```sh
wayexpand explain-backend
```

For an explicit input-method-v2 setup, first acknowledge the intentionally
obnoxious warning (experimental; non-text pass-through still requires
compositor/client certification):

```sh
wayexpand setup --mode experimental
wayexpand-daemon --source=input-method ~/.config/wayexpand/expansions.toml
wayexpand doctor
```

For an explicit evdev setup (acknowledges global keyboard visibility and has no
password-field signal):

```sh
sudo ./scripts/install-evdev-permissions.sh --access=active-seat
systemctl --user enable --now wayexpand-evdev.service
wayexpand doctor
```

Evdev has broader keyboard visibility and cannot report password-field focus.
The installer uses active-seat/logind ACLs by default and does not change
permanent group membership. If that mode is unavailable, explicitly choose the
broader legacy fallback with `--access=input-group` (and log out/in if group
membership changes). For libei, the first connection
may ask for portal consent; if a stored consent token is stale:

```sh
wayexpand portal status
wayexpand portal reset
systemctl --user restart wayexpand-evdev.service
```

## 3. Separate service, backend, and snippet failures

### Service is inactive or repeatedly exits

```sh
systemctl --user status wayexpand-input-method.service --no-pager
journalctl --user -u wayexpand-input-method.service -n 100 --no-pager
```

Interpret the first failure, not the final systemd summary:

- `configuration invalid` → repair the file and run `wayexpand validate`.
- `XDG_RUNTIME_DIR ... required` → launch from the user session or set a
  private runtime environment.
- `input-method ... unavailable` → choose a supported source/backend shown by
  `doctor`; this is not fixed by restarting the same unit.
- `reconnecting` → the compositor or portal disconnected; wait for
  `state=connected`, then try a fresh trigger.

### Service is active and `state=connected`, but a trigger does not match

First prove the config and matcher independently of the compositor:

```sh
wayexpand list
wayexpand search 'hello'
wayexpand test ';;hello'
```

If `wayexpand test` says `no expansion matched`, check the exact trigger,
whether it is disabled, and whether `match_mode = "word-boundary"` is waiting
for a boundary. Enter and Tab never complete a trigger: the application has
already acted on them (a terminal ran the line, a chat sent the message), so
WayExpand leaves the trigger as typed. End it with Space or punctuation. If the one-shot test matches but typing does not, the remaining
problem is input capture/output or the focused application.

### An app-filtered snippet never matches

Test the unfiltered snippet first. Then check the current support boundary:

- KDE/KWin: run `wayexpand doctor`; window tracking is implemented but still
  best-effort and awaiting broader independent certification.
- Sway, Hyprland, niri, labwc and Wayfire: the service needs the
  variable that identifies the desktop (see "App_filter never matches on a
  wlroots or niri desktop").
- X11: the window manager must publish `_NET_ACTIVE_WINDOW`, and the service
  needs `DISPLAY` (and `XAUTHORITY` if your session uses one).
- COSMIC: the compositor does not say which window owns the keyboard, so
  WayExpand withholds application identity and filters never match.
- river and Mir: window tracking is not shipped; filters fail closed and
  therefore do not match.
- GNOME/Mutter: the WayExpand Shell extension provides focus tracking to the
  IBus service, but this path has no accepted physical-session certification.
  If tracking is unavailable or disconnected, app-filtered snippets fail
  closed; use a global expansion or hotkey until the target path is verified.

An unavailable tracker should produce no expansion, not an expansion in the
wrong application. See [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) before relying
on filtering for sensitive workflows.

## 4. Final retest

After remediation, verify in this order:

```sh
wayexpand doctor
wayexpand status --json
wayexpand test ';;hello'
```

Then type a simple, non-sensitive trigger in a plain text editor. If it still
fails, report the version, compositor and version, the relevant `doctor`
lines, `status --json`, and a short journal excerpt.
