# Getting Started with WayExpand

**Navigation:** [Home](../README.md) > **Getting Started**

---

Welcome! Start with the graphical setup guide. It checks the installed
integration, explains any choices that need your consent, and distinguishes
configuration from a verified real-application test.

## The short version

1. Install WayExpand and open it from your applications menu.
2. Select **Turn on WayExpand** and accept the permissions your desktop asks for.
3. Follow the guide's prompt to test the example in a plain text field. The
   result applies only to that application and session.

If automatic setup is unavailable, choose **Use Quick Picker (copy & paste)**
when the guide offers it. This copies a snippet for you to paste and needs no
input setup. If organization policy blocks copying, follow the direct-route
guidance in the guide or ask your administrator. The sections below explain
each step.

Prefer the terminal? The short path is:

```sh
wayexpand setup
```

Setup keeps your current route or recommends one, shows the changes, and asks
once before applying them. It then offers a harmless tutorial-snippet test in
a disposable text field. Confirm what appeared there. If setup or the test
does not work, run `wayexpand debug` for the single most useful finding and
next step; add `--details` for the full report. Run `wayexpand debug --test`
later when you want to repeat the insertion test.

## Graphical first run

### 1. Install and open WayExpand

Use a distribution package where one is available, then open **WayExpand**
from your applications menu. See the [packaging guide](PACKAGING.md) for
current availability: the Ubuntu daily package is experimental, and a Fedora
package channel is not currently published. If no package is available for
your distribution, the [release archive](../README.md#release-archive) or a
[per-user source install](../README.md#build-from-source) are also options.

If the application is already installed but has no launcher, run
`wayexpand-gui`. For release archives and per-user source installs, use
`"$HOME/.local/bin/wayexpand-gui"` when `~/.local/bin` is not on PATH.

### 2. Start with the example snippet

Every new library has one harmless example: the starter library's `;;hello`
greeting, or a `;hello` example the guide adds when the library has no
dedicated test example. The guide shows its trigger and expected text, so you
can use the example for the automatic expansion check. When policy allows
copying, Quick Picker can also copy it for manual paste. Existing snippets are
kept, and the guide does not use their replacement text as test output; it
reuses the starter greeting or a dedicated tutorial example when available.

To make your own, select **+ New**, enter a trigger such as `;;thanks` and a
replacement such as `Thanks for your help!`, then save. You can edit or remove
the example at any time.

### 3. Choose how to use it

When organization policy allows copying, Quick Picker can copy a snippet for
manual paste. The first-run guide can also set its optional **Ctrl+Alt+Space**
shortcut. For automatic expansion, follow the desktop route recommendation;
the guide checks capabilities and explains permissions before applying
changes, and does not enable raw keyboard capture automatically. The GUI
distinguishes **Installed**, **Configured**, and **Verified working**.

### 4. Verify automatic expansion in an application

Choose **Test in a real application** and follow the prompt in a disposable,
non-sensitive text field. Where the controlled test field is available and
the output transaction can be correlated, WayExpand reads back the exact
result without retaining its contents. In other applications or when the
route cannot correlate the result, inspect it and confirm only if it exactly
matches the expected replacement. WayExpand never presses Enter or retries an
insertion whose outcome is uncertain. The guide distinguishes **Configured,
awaiting test**, **Verified in the controlled test field**, and **Confirmed by
you in the tested application**. Each result applies only to the tested field
and session.

If no automatic route is available, or you prefer manual paste, and policy
allows copying, choose **Use Quick Picker (copy & paste)** in the guide. This
opens copy-only mode, closes first run, and records that choice without
claiming automatic expansion was verified. Choose a snippet, switch to the
target application, and paste it yourself. It does not enable raw capture or
attempt insertion. If policy blocks copying, follow the guide's direct-route
instructions or ask your administrator. You can reopen the guide later from
the menu.

### If setup does not work

Start with the diagnosis and one suggested next action:

```sh
wayexpand why
wayexpand why ';sig'    # also checks the trigger you typed
```

Use `wayexpand install-check` for missing or mismatched installed files, and
`wayexpand doctor` for desktop-session route readiness. With a per-user install
that is not on PATH, run these as `"$HOME/.local/bin/wayexpand" why`,
`"$HOME/.local/bin/wayexpand" install-check`, or
`"$HOME/.local/bin/wayexpand" doctor`. For details, see the
[troubleshooting guide](TROUBLESHOOTING.md). To share diagnostics, create a
redacted report with `wayexpand support-bundle --output wayexpand-support.json`
and review it before sharing. Without the per-user install directory on PATH,
run `"$HOME/.local/bin/wayexpand" support-bundle --output wayexpand-support.json`.

Some applications do not let WayExpand safely change the text around a
trigger. In those fields it leaves your typing alone. Try another ordinary
text field; if that works, use Quick Picker to copy a snippet and paste it into
the application. If you need automatic expansion in that specific application,
see the advanced route notes below. Do not weaken safety settings just to make
one field work.

## Advanced CLI setup and route diagnostics

Backend readiness and a matcher preview do not prove that desktop typing or
replacement works in a particular application. Check the
[support matrix](SUPPORT_MATRIX.md) for evidence about your compositor and
route.

### Check the session

```sh
wayexpand doctor
wayexpand explain-backend
```

Use the backend combination that `doctor` prints as usable. Backend support is
compositor-dependent; an `Implemented` line means the code exists, not that
your current session has advertised the protocol.

When the daemon is running, `doctor` reports the active session's capture,
injection, focus tracking, password-field signal, and replacement assurance
separately. Each entry includes what the daemon observed and a suggested next
step. These are live capability reports, not proof that every application
handles real typing correctly; `doctor --certify` is an isolated smoke test
and does not certify your active desktop session.

### Field support and raw keyboard capture

Some applications do not provide enough information to identify which text
WayExpand would replace, so the desktop-managed route refuses automatic
replacement there. An explicitly enabled, application-scoped raw keyboard
route can cover selected applications, including some fields that do not
provide this information. This is a separate privacy tradeoff: raw keyboard
capture can observe key events while active, cannot detect password fields,
and the application list limits matching rather than observation. Output is
still non-atomic and is not certified for every browser field. Review the
[sensitive-field limits](BACKENDS_SENSITIVE_FIELDS.md) before enabling it.
`wayexpand setup --backend evdev --evdev-apps` configures an explicitly
authorized standalone browser-scoped evdev route. It does not run beside IBus;
runtime ownership coordination is required before that fallback is offered. Browser and embedded-editor support
must be verified per client; success in one text field does not establish it.

Active IME/preedit composition is not handled: triggers are matched against
committed text. Triggers containing a dead-key or Compose character work on the
input-method route only. App-filtered snippets depend on the
specific route's focus tracker and fail closed when app identity is missing,
stale, or unbound to the active input context. The GNOME Shell extension
provides authenticated focus updates to subscribing WayExpand services; the
IBus service binds those updates to its active input context. That integration
is implemented but has not passed real-session certification. KWin, Sway,
Hyprland, niri, labwc, Wayfire and X11 have their own trackers, which the
daemon and the IBus service both use. COSMIC's tracker cannot tell which window
owns the keyboard, so WayExpand withholds application identity there; river and
Mir have no tracker. App-filtered snippets never expand on those three. A
tracker reports the active window, which is not proof of the actual keyboard
destination. See the [support matrix](SUPPORT_MATRIX.md) before relying on
app-scoped workflows.

### Check insertion compatibility in isolation

Before relying on a route, run the reproducible desktop smoke check:

```sh
wayexpand doctor --certify
```

It starts a private, headless KWin session and verifies what isolated Wayland
test clients actually receive. The report shows the negotiated injection
route and marks each scenario **Pass**, **Fail**, or **Not tested**. Save the
machine-readable report when sharing results:

```sh
wayexpand doctor --certify --json > wayexpand-compatibility.json
```

This test does not change the active desktop or configuration. It simulates
keyboard capture, so it does not certify physical key capture, password-field
behavior, suspend/resume, or your configured desktop session. An overall
“Partial certification” is expected for this smoke test; use the
[certification guide](CERTIFICATION.md) for real-session release evidence.

### Optional: configure raw evdev

The guided `wayexpand setup` command recommends a detected route and explains
its limits. Automatic mode intentionally leaves raw evdev disabled, even when
`/dev/input` is readable. If you explicitly choose evdev and accept its global
keyboard visibility/no-password-field-awareness tradeoff, install the
permission rule and start that service:

```sh
sudo ./scripts/install-evdev-permissions.sh --access=active-seat
systemctl --user enable --now wayexpand-evdev.service
wayexpand status --json
```

The status should report `state=connected`. Stdin is only a test harness, not
normal desktop capture. Input-method-v2 is an explicit experimental opt-in;
read its key pass-through and held-key/repeat limitations before enabling its
service. For any route, read the security tradeoffs in
[SECURITY.md](../SECURITY.md).

### CLI-based verification (optional)

```sh
wayexpand test ';;hello'
```

This is a matcher-only check: it confirms the saved configuration can match
the trigger and render the replacement. It does not send input to your desktop
or prove that an application will receive a replacement.

For the desktop check, use the GUI's **Test Expansion** action. It opens a
dedicated harmless test field when Python GTK 3 bindings are available. The
guide adds a dedicated harmless example when needed, unless you previously
removed it. If no example is available, create one from the guide; the test
does not substitute personal snippet text as output.
You can start the same controlled field from the CLI:

```sh
wayexpand debug --test ';hello' --controlled-client
```

The controlled field observes the expected input sequence and reads back whether
it contains the exact replacement; its contents are never logged. Automatic
verification also requires a new output transaction ID during the test window.
That ID is not bound directly to the trigger. If the route exposes only
aggregate counters, the GUI asks you to confirm the exact result before marking
the test complete. If the controlled field cannot start or the replacement is
multiline, the test falls back to visual confirmation. You can request the
controlled field from the CLI with that command. If the guide added a numbered
trigger because the base trigger was already in use, replace it with the
displayed one.

When the visual fallback is used, follow its prompt, type the trigger once,
inspect the resulting text, and confirm only if it exactly matches the expected
replacement. WayExpand never presses Enter or retries uncertain output. The GUI
offers this as **Test Expansion** during setup. A passing controlled field is
reported as **Verified in the controlled test field**. A visual result is
reported as **Confirmed by you in the tested application**. Both apply only to
the tested field and session, and do not
certify other applications or the compositor. If the
matcher check instead prints `no expansion matched`, inspect the trigger with
`wayexpand list` and `wayexpand validate` before debugging the backend.

If no automatic route is available, the first-run guide offers Quick Picker in
copy-only mode. It does not enable raw keyboard capture or attempt insertion;
choose a snippet, switch back to the target application, and paste it yourself.

### Add an app-filtered snippet (optional)

Add this in the TUI/GUI or to the TOML file:

```toml
[[expansion]]
trigger = ";;ticket"
replacement = "Investigating this now."
description = "Support response for the ticketing app"
app_filter = ["com.example.TicketApp"]
```

App filters only work when the current compositor has a working window tracker.
They fail closed when tracking is unavailable. Verify the exact application ID
with the desktop's window-inspection tools and confirm support in
[SUPPORT_MATRIX.md](SUPPORT_MATRIX.md); use a global snippet if the tracker is
experimental or unavailable.

A snippet limited to other applications never gets in the way of a global
one: with `;addr` global and `;address` limited to Kate, typing `;addr` in
Firefox expands at once, while in Kate WayExpand waits to see whether you
type `;address`.

For the output-driven recovery flow, go directly to the
[Troubleshooting guide](TROUBLESHOOTING.md).

### Architecture note: aarch64

The release workflow supports native `x86_64` and `aarch64` builds. Published
package and archive availability varies by version and architecture, and
current builds remain experimental until real-desktop certification. Check
the [packaging guide](PACKAGING.md) for the current installation matrix.

## Which Desktop Are You Using?

### KDE Plasma Wayland (KWin) — implementation candidate

Open WayExpand from the applications menu and follow its setup guide. This is
the most complete implementation path, but it still requires live session
testing and is not certified by the current support matrix. The KWin window
tracker is implemented for supported daemon routes; app-restricted snippets
must still be tested in the intended application. KWin 6.6 has live-session
observations in the backend notes, but newer releases are not assumed
compatible based on version alone.

Use `wayexpand doctor` only if the GUI identifies a setup problem. Raw evdev
is a separate opt-in compatibility route with global keyboard visibility and
no password-field signal; do not enable it merely because another route is
unavailable. See [SECURITY.md](../SECURITY.md) before selecting it.

---

### Sway / Hyprland / river — experimental

Wlroots-based compositor support has active development in progress. On Sway
and Hyprland, WayExpand follows the focused window over the compositor's own
IPC socket, so `app_filter` works there; river has no window tracking yet.

**Current status:**
- Text capture and injection paths are implemented (via input-method-v2 or
  evdev), but have not been certified on these compositors
- ✅ Window tracking (app_filter) on Sway (`$SWAYSOCK`) and Hyprland
  (`$HYPRLAND_INSTANCE_SIGNATURE`). The WayExpand service must see that
  variable: Sway's packaged `config.d/50-systemd-user.conf` and Hyprland's
  systemd integration (for example uwsm) export it. Setup, run inside the
  session, imports it for the current login and prints the line that keeps
  it: `systemctl --user import-environment SWAYSOCK` (or
  `HYPRLAND_INSTANCE_SIGNATURE`) in the compositor's startup config.
  Tracking is experimental and best-effort, not proof of the actual keyboard
  destination. On Hyprland versions/configurations exposing layer keyboard
  interactivity through the Lua REPL, keyboard-interactive layers temporarily
  clear tracked window identity while ordinary panels and wallpapers do not.
  Older Hyprland setups use a conservative fallback that treats any mapped
  layer as potentially interactive. When that suppresses app-scoped
  matching, `wayexpand debug --focused-app-id` reports the layer-specific
  refusal and suggests closing the overlay or using Quick Picker copy.
  Explicit `untracked-focus` consent keeps its separately documented
  behavior.
  Sway's tracker is exercised by a headless CI session, Hyprland's by a nested
  developer-run session (`scripts/test-hyprland-e2e.sh`).
- ⏳ river: no window tracking; app filters fail closed
- ⚠️ Password field detection requires input-method-v2

**Getting started:** Open the GUI and review the route it recommends. Do not
start the evdev daemon directly as a general fallback: it is opt-in, has no
password-field signal, and is not certified on these compositors. Developers
testing an experimental route should follow
[INTEGRATION_TESTING.md](INTEGRATION_TESTING.md).

**Known limitations:**
- Automatic mode leaves evdev disabled even when `/dev/input` is readable
- Input-method-v2 is explicit/experimental: non-text pass-through depends on
  the libei injector and remains uncertified for every compositor and shortcut
  combination
- Evdev uses active-seat/logind uaccess by default; the explicit
  `--access=input-group` fallback grants broader permanent input-group access.
  Both modes have no password-field signal and are best-effort under rapid typing

**Want to help test?**
- Run `wayexpand doctor` and share the output on our [GitHub issues](https://github.com/cyberducttape/wayexpand/issues)
- Test snippets and report what works/breaks
- See [INTEGRATION_TESTING.md](INTEGRATION_TESTING.md) for detailed testing

---

### COSMIC — experimental

On COSMIC (cosmic-comp), setup recommends input-method-v2. WayExpand types
into the focused text field through the input-method protocol and passes
other keys through its own virtual keyboard, which cosmic-comp exempts from
the input method's keyboard grab. Password and PIN fields are refused.

**Current status:**
- ✅ input-method-v2 capture and output, tested in a nested cosmic-comp
  (`scripts/test-cosmic-e2e.sh`); not certified on a physical COSMIC desktop
- ⚠️ COSMIC reports activated top-level windows but does not identify which
  surface owns keyboard focus. WayExpand therefore withholds application
  identity on this route and refuses `app_filter`-scoped snippets rather
  than risk matching the window under a launcher or panel popup. Unscoped
  snippets remain available; use Quick Picker copy and paste for scoped text.
- ⏳ evdev capture is not offered: WayExpand has no COSMIC keyboard layout
  source yet, so raw keys could not be translated

---

### niri — experimental

On niri, setup recommends input-method-v2, with other keys passed through
the input method's own virtual keyboard, as on Sway and Hyprland. Password
and PIN fields are refused.

**Current status:**
- ✅ input-method-v2 capture and output, tested in a nested niri
  (`scripts/test-niri-e2e.sh`); not certified on a physical niri desktop
- ✅ Window tracking (app_filter) over niri's IPC socket (`$NIRI_SOCKET`).
  `niri-session` exports it to user services; if you start niri another
  way, add `spawn-sh-at-startup "systemctl --user import-environment
  NIRI_SOCKET WAYLAND_DISPLAY XDG_CURRENT_DESKTOP"` to its config. A
  launcher or other layer surface with keyboard focus, and the overview,
  report no window, so app filters fail closed there.
- ⏳ evdev capture is available as an explicit fallback (`wayexpand setup
  --backend evdev`), with the layout read from niri's IPC and the keymap
  niri sends over Wayland. It has not been tested on a real niri session;
  keys fail closed when the two do not agree.

---

### labwc — experimental

On labwc, setup recommends input-method-v2, with other keys passed through
the input method's own virtual keyboard, as on Sway and Hyprland. Password
and PIN fields are refused.

**Current status:**
- ✅ input-method-v2 capture and output, tested in a nested labwc
  (`scripts/test-labwc-e2e.sh`); not certified on a physical labwc desktop
- ✅ Window tracking (app_filter) over `wlr-foreign-toplevel-management`.
  The service recognizes labwc by `LABWC_PID` or `XDG_CURRENT_DESKTOP`,
  which labwc exports to user services when it runs on a real display;
  `LABWC_PID` counts only if that labwc serves `WAYLAND_DISPLAY`.
- ⚠️ labwc keeps the window under a launcher or panel menu activated, so
  app-filtered snippets for that window can still expand while you type in
  the launcher
- ⏳ evdev capture is not offered: WayExpand has no labwc keyboard layout
  source yet, so raw keys could not be translated

---

### Wayfire — experimental

Wayfire turns input-method-v2 off by default. Run `wayexpand setup` in a
terminal: it shows the two settings below and, if you agree, adds them to
the `wayfire.ini` Wayfire loaded (after backing it up to `wayfire.ini.bak`).
Then restart Wayfire and run `wayexpand setup` again. To make the change
yourself, put this in `wayfire.ini` and restart Wayfire:

```ini
[workarounds]
enable_input_method_v2 = true
keep_last_toplevel_activated = false
```

Setup then recommends input-method-v2, with other keys passed through the
input method's own virtual keyboard, as on Sway and Hyprland. Password and
PIN fields are refused.

**Current status:**
- ✅ input-method-v2 capture and output, tested in a nested Wayfire
  (`scripts/test-wayfire-e2e.sh`); not certified on a physical Wayfire
  desktop
- ✅ Window tracking (app_filter) over `wlr-foreign-toplevel-management`
  (the `foreign-toplevel` plugin, loaded by default). Wayfire exports
  nothing to user services, so add
  `env = systemctl --user import-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP`
  under `[autostart]`.
- ⚠️ With `keep_last_toplevel_activated` on (Wayfire's default), a launcher
  leaves the window under it activated, and app-filtered snippets for that
  window can expand in the launcher. `wayexpand debug` reports this as
  `WX-WAYFIRE-FOCUS-001`.
- ⏳ evdev capture is not offered: WayExpand has no Wayfire keyboard layout
  source yet, so raw keys could not be translated

---

### Mir (miracle-wm) — not supported

WayExpand has no capture route on Mir yet, and setup offers none. Mir's
input-method keyboard grab takes every key, including those from the input
method's own virtual keyboard, and Mir has no EIS server, so the input
method could not pass keys on to applications. Raw evdev capture would
need a keyboard layout source WayExpand does not have for Mir. Use Quick
Picker copy-and-paste if policy permits.

---

### X11 — experimental

An X11 session is detected from `DISPLAY` without a Wayland display, whatever
the desktop is called. `wayexpand setup` recommends IBus there: install
`ibus`, select the WayExpand engine, and make sure applications use IBus
(`GTK_IM_MODULE=ibus`, `QT_IM_MODULE=ibus`, `XMODIFIERS=@im=ibus`). App
filters follow the focused window through EWMH, which needs a window manager
that publishes `_NET_ACTIVE_WINDOW` (all mainstream ones do).

The alternative is evdev capture with XTest output
(`wayexpand setup --backend evdev`, which picks XTest output on X11),
behind the same consent as raw capture elsewhere. The daemon runs as a systemd user service, so it
needs `DISPLAY` (and `XAUTHORITY` if your display manager uses one) in the
systemd user environment. Setup imports the current session's values before
starting the service. If you start it outside the graphical session, make
sure your display manager exports those values or run
`systemctl --user import-environment DISPLAY XAUTHORITY` from your session
startup. Setup only offers the XTest route after it can reach the X server,
verify XTEST/XKEYBOARD and the complete active XKB symbol map, and find the
EWMH active-window property. `{{clipboard}}` reads the X11 `CLIPBOARD`
selection.
Neither route has been tested on a physical X11 desktop yet.

---

### GNOME Shell Wayland — limited/uncertified

Limited, uncertified support. GNOME does not expose the window-tracking
protocol WayExpand needs, so WayExpand uses its GNOME Shell extension to
provide focus information to subscribing services.

**Current input routes:**
- Mutter does not currently advertise `zwp_input_method_manager_v2`, so
  WayExpand cannot use its input-method-v2 source on GNOME.
- The separate WayExpand IBus engine can be used: set it up with
  `wayexpand setup --backend ibus` and check it with `wayexpand ibus status`
  (see [IBUS_ENGINE.md](IBUS_ENGINE.md)).
  IBus content-purpose signals can suppress matching in sensitive fields,
  while trigger deletion is verified against surrounding text but is not
  atomic. This route is experimental and not production-certified.

**Window-specific snippets (`app_filter`):**
- `wayexpand setup` installs and enables the WayExpand GNOME Shell extension
  (runtime-gated GNOME Shell 46, 48, 50, and 51; Ubuntu 24.04, Debian 13,
  Ubuntu 26.04, and Fedora 45 in CI). Other Shell majors are not currently declared compatible.
  A new extension may
  require a GNOME logout/login before Shell loads it. Setup then pauses, the
  GUI offers **Log out now**, and WayExpand reopens once after the next login
  to finish setup. `wayexpand doctor --gnome` distinguishes that case from an
  unavailable Shell query or extension error.
- The extension sends authenticated focus updates to subscribing WayExpand
  services. The IBus service binds the focused GNOME window to the active
  IBus input context and clears app identity on tracker loss or focus change.
  This integration is implemented but has no real-session certification.
- The extension exposes app IDs and window titles only to authorized
  subscribers; it does not broadcast or persist them.

**What doesn't work:**
- ❌ Atomic replacement and production-certified password-field protection

**Recommendation:**
- Prefer global snippets unless you have verified the IBus app-filtered path
  in the intended application; both paths remain uncertified
- See [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) for compatibility status

---

## Snippet examples

The graphical editor is the recommended way to create and update snippets.
For configuration automation, the same library can be managed as TOML and
checked with the CLI. Common patterns:

**Email signature:**
```toml
[[expansion]]
trigger = ";;sig"
replacement = """Best,
Your Name"""
```

**One snippet, several triggers (aliases):**
```toml
[[expansion]]
trigger = ";;addr"
aliases = [";;address", ";;office"]
replacement = "1 Main Street"
```
Every alias uses the snippet's match mode and options, and an alias may not
collide with any other trigger.

**Local usage statistics:** `wayexpand stats` shows how many expansions you
used recently, keystrokes avoided, your most-used snippets, snippets unused for
90 days, identical static replacement text, and triggers likely to fire by
accident (for example plain words in immediate mode). Duplicate-content
groups exclude templates and command-backed snippets; they flag identical
text for review and do not imply that app-scoped entries conflict. The daemon
records only snippet IDs, counts, and dates, never
text, in `usage-stats.json` next to your configuration; nothing leaves your
machine. `wayexpand stats --clear` deletes it, and
`[settings] usage_stats = false` stops recording. If a daemon clear request
times out, its result is unknown; check `wayexpand stats` before retrying
because the queued clear may still complete. Statistics are asynchronous and
best-effort, so the file can lag recent expansions or omit events after a
reported writer failure or shutdown deadline; it is not an exact audit ledger. Check
`wayexpand status --json` for recorded, persisted, and dropped event counters.

See [TEMPLATES.md](TEMPLATES.md) for every variable, including snippet
includes, allowlisted environment variables, and the opt-in clipboard.

**Date (auto-generated):**
```toml
[[expansion]]
trigger = ";;date"
replacement = "{{local_date}}"  # Today's date in your time zone; {{date}} is UTC
```

**Code snippet:**
```toml
[[expansion]]
trigger = ";;func"
replacement = """def my_function(x):
    return x * 2"""
```

See [COMPATIBILITY.md](COMPATIBILITY.md) for the configuration format, and [FOR_SYSADMINS.md](FOR_SYSADMINS.md) for adaptable administration examples.

---

## Troubleshooting

**Snippets aren't expanding?**
1. Run `wayexpand why` for the most likely cause and one next step, or
   `wayexpand why ';sig'` to check that trigger too
2. Run `wayexpand doctor` for the full report
3. Run `wayexpand service status` to see which WayExpand service is active,
   then read its log: `journalctl --user -u <unit> -n 20`
4. Run the matcher check, then complete **Desktop Integration Test** in a
   disposable text field. Treat the route as working only in the application
   where you confirmed the exact result; see the support matrix for what has
   and has not been certified.

**Password field protection not working?**
- It needs the IBus or input-method-v2 route, and an application that reports
  its password fields; `wayexpand doctor` says which route is active
- evdev capture (`--source=evdev`) has no password detection
- input-method-v2 suppresses matching until it receives a content-purpose
  update and treats unknown purposes as sensitive; compositor support remains
  uncertified until validated in the certification matrix

**Keys are lost (Escape, arrows, F-keys)?**
- On input-method-v2, WayExpand passes keys it does not handle on to the
  application, through libei or, where the compositor offers no EIS server,
  through its own virtual keyboard. This is uncertified, so please report a
  lost key with the output of `wayexpand doctor`.
- On KDE Plasma, GNOME and X11, the IBus route is the recommended one:
  `wayexpand setup --backend ibus`
- evdev capture leaves your keys alone but sees everything you type, including
  passwords. Choose it only after reading
  [BACKENDS_SENSITIVE_FIELDS.md](BACKENDS_SENSITIVE_FIELDS.md):
  `wayexpand setup --backend evdev`

**See Also:**
- [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) - What's verified vs. experimental
- [TROUBLESHOOTING.md](TROUBLESHOOTING.md) - doctor output → fix
- [PERFORMANCE_TUNING.md](PERFORMANCE_TUNING.md) - matcher and large-library tuning
- [OPERATIONS.md](OPERATIONS.md) - Systemd management and troubleshooting
- [BACKENDS.md](BACKENDS.md) - Backend protocols and compatibility

---

## Next Steps

- **Learn the config format:** [Configuration Limits](CONFIGURATION_LIMITS.md) and [Compatibility](COMPATIBILITY.md)
- **Understand the architecture:** [BACKENDS.md](BACKENDS.md)
- **Report bugs:** See [SECURITY.md](../SECURITY.md#reporting-a-vulnerability) for security issues, or open a GitHub issue for bugs

Welcome to WayExpand! 🎉
