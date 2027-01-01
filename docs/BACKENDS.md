# Backend plan

The core exposes two independent contracts:

```text
InputSource -> InputEvent -> ExpansionEngine -> TextInjector
```

The input-method-v2 contract is experimental; see the [protocol
definition](https://wayland.app/protocols/input-method-unstable-v2). The
portal-backed libei path follows the
[RemoteDesktop ConnectToEIS contract](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.RemoteDesktop.html).

The first production backend should be selected as a complete pair, not as an
isolated injector. A text expander needs both a source of input and a safe way
to erase and insert text.

Route planning keeps installation, compositor support, authorization,
connection, organization-policy permission, and certification as separate
assessment fields. A route can be a useful setup candidate while still being
unsupported, unauthorized, or unconnected in the current session. In
particular, KDE/GNOME desktop-name detection is only a portal-provider hint;
it does not establish that the portal interface exists, that consent was
granted, that EIS connected, or that injection was negotiated or verified.
Use `wayexpand setup --check --json` or `wayexpand doctor --json` to inspect
the normalized assessment.

Desktop guidance is also available in the checked-in integration profiles:
`wayexpand backend profile` lists profiles and `wayexpand backend profile
--current --json` combines the detected desktop profile with a separate live
capability- and policy-based route recommendation. A profile's catalog route
is guidance only. Its verified-applications list stays empty until accepted
real-session certification evidence exists.

For an explicit one-shot check of the two evdev+libei halves, run:

```sh
wayexpand backend test --capture
wayexpand backend test --injection
```

The capture check requires a confirmation, opens readable keyboard devices
for at most 15 seconds, and reports only whether sanitized activity arrived.
It does not print or store key values; physical typing still reaches the
focused application, so use a disposable text field. The injection check
connects and negotiates an EIS session, then inserts a fixed harmless marker
only after confirmation. It sends no Enter key, never retries an uncertain
write, and counts as target-verified only after the operator confirms the
marker appeared once. The one-shot check does not persist a new portal
restoration token. A passing capture check and a passing injection check
are separate evidence; neither certifies the combined route or other apps.

The route catalog reports three separate facts: `trigger_precondition` says
what is checked before erasing, `output_transaction` says whether erasure and
insertion are one protocol batch or separate operations, and
`application_result` says whether the backend can observe the resulting
document. Current routes report `unobservable`; an accepted backend request
does not prove that the target application applied the expected text. IBus
checks surrounding text against the trigger, but emits deletion and commit as
separate signals, so that precondition does not make its replacement atomic.
Input-method-v2 submits deletion and commit in one protocol batch, but still
cannot observe the target application's final document.
`wayexpand backend list --json` schema 2 exposes these as separate fields.

Keystroke injectors (libei, wlroots virtual keyboard) are wrapped by the
daemon's assurance gate when they connect: they erase only with the user's
`compatibility_mode` consent and a focus check immediately before typing, and
a refusal leaves the text untouched. See "Insertion guarantees" in
[SECURITY.md](../SECURITY.md#insertion-guarantees).

### IBus in terminals (experimental)

Terminals such as Ptyxis and GNOME Terminal (VTE) give IBus no text before
the cursor, so the IBus engine normally refuses to replace there. With

```toml
[settings]
ibus_terminal_preedit = true
```

(or "Expand in terminals through IBus (experimental)" in the GUI's
settings, or `wayexpand setup --backend ibus --terminals`) the engine expands
in fields that report the terminal input purpose, and in windows the
compositor's tracker identifies as one of `settings.terminal_apps`, for
terminals such as Konsole that report a normal purpose. An unknown app is not
treated as a terminal; holding text is safe in any field, so a lagging tracker
costs at most a missed expansion. While it is off, `wayexpand why` reports a terminal that refused
replacement as `terminal_preedit_off` (the terminal's limit, not a broken
installation), the GUI's next step offers the setting, and
`wayexpand setup --backend ibus` mentions this optional step when it
finishes. With it on, `why` reports `terminal_replacement_refused` when the
held text did not confirm a trigger, or `terminal_preedit_ready`; it reports
`terminal_preedit_unknown` for status from an engine that did not record
the setting. A
possible trigger is held as preedit, drawn at the cursor but not yet sent to
the terminal, and then committed either as the replacement or unchanged. The
trigger never reaches the terminal, so nothing has to be deleted. Any key the
engine cannot account for (Enter, Tab, arrows, shortcuts) first releases the
held text unchanged, and BackSpace edits the held text. At a reset or focus
change the engine forgets the held text, and ibus-daemon commits it, because
it was sent as commit-on-focus-out preedit. `scripts/test-ibus-e2e.sh` checks
this against a real ibus-daemon with a client that never commits preedit
itself, at FocusOut, at Reset, and when the input source is switched to
another IBus engine mid-trigger (verified with IBus 1.5.35 and CI's Ubuntu
IBus). Unit tests cover a configuration reload and a field turning into a
password field while text is held: the held text is committed before the
next key, in order. `scripts/test-gnome-e2e.sh` restarts ibus-daemon
(`ibus restart`) while a VTE terminal holds part of a trigger, through GTK's
IBus module and through GNOME's own input method: the held text reaches the
terminal unchanged, nothing expands, and typing continues through the new
engine (verified with GNOME Shell 51, IBus 1.5.35 and VTE 0.84). Other
toolkits, and an ibus-daemon that crashes instead of restarting, are not
covered.

Limits:

- Held characters are drawn even at a password prompt that does not echo
  (for example `sudo`), at most the length of your longest trigger.
- Command snippets and snippets that place the cursor are refused in
  terminals. Replacements containing line breaks or tabs are refused unless
  `terminal_paste_allow_multiline_typing = true`, because Enter can run a
  shell line. That setting covers only line breaks and tabs: a replacement
  with any other control character (such as Escape) is refused on every
  route, IBus included.
- Regex triggers never expand in terminal fields. Only literal-trigger
  prefixes are held, so the text a regex matches has already reached the
  terminal and cannot be replaced; it is left as typed.
- Only fields that report the terminal purpose are affected; other fields
  keep the surrounding-text check.

The GNOME acceptance test (`scripts/test-gnome-e2e.sh`, VTE cases) checks it
through GTK's IBus module and through GNOME's own input method. An engine
that instead deleted the trigger with forwarded BackSpace keys lost the keys
through GTK's IBus module and had them reordered with the commit through
GNOME's input method, which is why this mode holds text instead.

### IBus preedit for fields with unreliable surrounding text

Some normal text fields omit or provide stale IBus surrounding text, even
when neighboring browser fields work. Since this cannot be detected until a
trigger has already been typed, the opt-in setting
`ibus_preedit_without_surrounding = true` uses IBus preedit for literal
triggers in all normal IBus fields. It commits the replacement or original
text without raw keyboard capture or deleting existing client text. Password
and PIN fields and known selections remain excluded; regex triggers,
command-backed snippets, forms and `{{cursor}}` snippets are not supported in
this mode, in every normal field, including fields whose surrounding text
works. Regex triggers do not match in this mode; command and form snippets
are refused, and `wayexpand why` reports them as unsupported in preedit.
Possible trigger prefixes may briefly appear as
preedit, or be temporarily hidden if the client does not display preedit. A
terminal that reports a normal input purpose and is not listed in
`terminal_apps` cannot be told apart from an ordinary field in this mode, so
replacements containing line breaks or tabs are committed only with
`terminal_paste_allow_multiline_typing = true`, and typed trigger prefixes can
show as preedit at such a terminal's password prompt; add your terminals to
`terminal_apps` before enabling it.

## libei and the RemoteDesktop portal

This is the preferred cross-desktop direction. The portal creates a user-
approved remote desktop session, and `ConnectToEIS()` returns the file
descriptor used to establish the libei connection. The implementation must
handle consent denial, reconnect, compositor restart, and session revocation.

WayExpand now has an isolated `wayexpand-backend-libei` output backend. It
uses the pure-Rust `reis` implementation and can use either `LIBEI_SOCKET` or
the XDG RemoteDesktop portal; select it explicitly with `--backend=libei`. It
requests both `ei_text` for UTF-8 insertion and `ei_keyboard` for Backspace
erasure. Long replacements are split at Unicode boundaries to respect the
protocol's per-request text limit. When the EIS server resumes a keyboard
device without `ei_text` (observed with xdg-desktop-portal-kde on KWin 6.6),
the backend falls back to synthesizing individual key presses over
`ei_keyboard` using the keymap the server itself supplies. That fallback is
layout-dependent -- only characters the server's keymap can produce on the
active layout, unmodified or with that keymap's own Shift, AltGr (ISO Level3)
and Level5 keys, are typeable (so `@` is typed as AltGr+Q on a German
layout). Before every erase or insertion the backend applies the server's
`ei_keyboard.modifiers` reports: a layout switch or Caps Lock change rebuilds
the character map, a paused or removed device (a keymap change replaces the
device) refuses and reconnects. A keymap with several layouts uses the
server-reported group or the daemon's compositor layout provider. Provider
data is accepted only after compiling its XKB rules/model/layout/variant/
options and checking that its ordered layout groups match the EIS keymap.
The EIS keymap remains authoritative for actual key synthesis; requiring all
non-text keysyms to match would reject otherwise compatible maps (for example,
when media-key definitions differ). Missing, reordered, or ambiguous layout
state is refused rather than guessed. KWin's provider reads its
keyboard-layout service; Hyprland uses compositor-owned keyboard data; GNOME
uses the Shell extension's live `currentSource.xkbId` plus the model and
options from the exact settings source GNOME's InputSourceManager applies
(session GSettings or systemd-localed); GNOME 45's session settings lack a
model field, so the provider uses Mutter's `pc105` default for that case.
GNOME evdev matching remains disabled if the Shell extension cannot provide
that active state or XKB cannot compile the reported map. These paths still
require live certification. A
replacement
containing an unreachable character is rejected with an error before
anything is typed, rather than partially or incorrectly inserted. Portal use
is never automatic: selecting this backend may request desktop-control
consent and the portal session is retained for the injector's lifetime. A
restoration token is stored with user-only permissions after successful portal
authorization using an ownership-checked, no-follow, durable atomic write, so
normal reconnects can restore consent without another dialog. If the token
expires or is revoked, fresh consent is required; use `wayexpand portal reset`
to forget the local token.
The backend also caps direct text submissions at 1 MiB and validates them before
queuing erase events.
Handshake and initial device discovery use explicit bounded polling; an
unresponsive EIS endpoint cannot hold daemon startup indefinitely.

### Optional Fcitx5 direct commit

Set `settings.fcitx5_direct_commit = true` to let the libei injector use a
compatible Fcitx5 D-Bus bridge when one is already installed. The bridge
verifies the exact UTF-8 suffix at the input context cursor and performs the
delete/commit through Fcitx5; when surrounding text is unavailable it may use
only its short-lived, input-context-bound fallback permit. WayExpand does not
start, install, or compile the bridge, and silently keeps the ordinary libei
route when no bridge is present. `wayexpand doctor` reports whether Fcitx5 is
running, whether a compatible bridge answers, and whether the current setting
and output route actually use it.

Bridge refusals for selections, mismatches, password fields, sensitive hints,
unknown statuses, and transport failures are fail-closed. In particular,
WayExpand never follows an uncertain D-Bus result with raw backspaces. The
option is disabled by default and does not make libei claim atomic replacement
or sensitive-field awareness. When the EIS device only exposes its
layout-dependent keysym fallback, the bridge is tried before requiring an
active EIS layout group. Thus a verified Fcitx5 Unicode commit can still work
when KWin omits that group. If the bridge reports that no Fcitx input context
is focused, the ordinary fallback's layout, representability and pacing
checks are applied before any raw erase. A missing group never selects the
first configured layout.

**Character insertion latency (ei_keyboard fallback):**
When the EIS server provides only `ei_keyboard` (no `ei_text`), the backend
synthesizes individual key presses for each character. To ensure reliability
and prevent key merging at the compositor, a safe delay is added between each
synthesized character. This means:

- **Normal case** (ei_text available): Sub-millisecond insertion (fast)
- **Fallback case** (ei_keyboard only): about 12ms per character (slower)

For short snippets (signatures, small templates), this is imperceptible.
For long replacements (multi-paragraph code blocks, long administrative text),
the total insertion time becomes noticeable:

- An 8-character replacement payload alone is about 97ms at 83 events/sec;
  trigger erasure, delimiters, and cursor movement add to the transaction time.
- 100-character replacement payload: ~1.2 seconds, plus trigger erasure and any
  delimiter or cursor work

Longer insert-only keysym output is rejected before typing. The configured
ceiling is `[settings] keystroke_max_chars` (default 8, at most 5000; also
under Settings > Engine in the GUI):

```toml
[settings]
keystroke_max_chars = 1000   # explicit opt-in to longer paced output
```

Automatic non-atomic trigger replacement requires compatibility consent and is
bounded by `keystroke_max_chars` (8 characters by default). IBus uses
`ibus_commit_max_chars` (4096 by default) to bound the replacement text in its
`CommitText` signal. Trigger deletion and text commitment are separate D-Bus
signals, so this limit is not a typing-time budget and does not make IBus
replacement atomic or reversible. Raising it allows longer replacement output
only where the route and compatibility policy permit it. The planner previews
a route-native, manual-paste, or paced-key strategy from active daemon
capabilities and compatibility consent.
The GUI estimates the whole transaction, including trigger erasure,
replacement text, delimiter handling, and a conservative cursor-travel bound.
These estimates use advertised throughput; they are not certified latency
guarantees. For
long configuration files and runbooks, use the preview's Copy action or
`wayexpand new` to write a file instead of typing the content through the
virtual keyboard. This does not make an unverified or non-atomic route safe for
automatic replacement.

Raising it trades speed for reach: anything you type while a long
replacement is being typed stops it partway (the evdev route cancels the rest
when physical input arrives), and a focus change or the insertion timeout
stops it too. A changed limit applies to the running daemon on the next
configuration reload.

This is intentional: the delay prioritizes correctness and reliability over speed
when the fast path isn't available.

**When a snippet is refused.** A snippet the route cannot type here (too
long, a character the active layout lacks, a cursor move) is refused before
the trigger is erased, so the trigger stays where you typed it. The daemon
then shows a desktop notification naming the reason, never the trigger or
text. Its **Copy snippet** button puts the text on the clipboard for you to
paste; nothing is pasted automatically. The text is removed only after the
clipboard confirms the copy, so a failed copy can be retried. Turn the
notification off with `refusal_notifications = false` in `[settings]` or in
the GUI's Engine settings; the snippet stays recoverable either way with
`wayexpand recovery copy-snippet` or the GUI's **Recover a snippet** card,
which also work after the notification was dismissed or replaced. The daemon
keeps at most three such items for ten minutes, in memory only, so they are
gone after it restarts. They are wiped when the ten minutes are up even if
nothing reads them, and earlier when organization policy stops allowing
their export. If output stops after it started, for
example when clipboard ownership changes after the trigger was erased and
restoring the trigger would not be safe, the notification says the trigger
may be gone and offers **Copy trigger** next to **Copy snippet**, so you can
restore either by pasting. The expansion is never retried automatically,
because that could type into another window. Copying needs `ext-data-control-v1`
(KWin 6, Sway, Hyprland). GNOME's Mutter does not offer it, so on GNOME
snippet recovery is not available: the notification offers no copy button,
`wayexpand recovery status` and the GUI say why, and no text is kept. A replacement
containing a line break or tab that the route would have to type as Enter
or Tab keys is refused the same way, so a terminal never runs a half-typed
command.

**Formatted snippets.** A snippet with `html` (see
[TEMPLATES.md](TEMPLATES.md#formatted-rich-text-snippets)) is pasted with
Ctrl+V into any focused app that is not a listed terminal, offering
`text/html` beside the plain text, through the same clipboard transaction as
terminal paste: the trigger is erased only once the clipboard is known to be
usable, focus is rechecked before the paste key, and the previous selection
is restored. If the compositor has no `ext-data-control-v1`, nothing is
erased and the plain text is delivered as for any snippet. Only a window
whose application WayExpand knows is pasted into: in an unknown window,
perhaps an unlisted terminal, Ctrl+V may not paste, so the plain text is
typed there. List your terminals in `terminal_apps` as well, since a known
but unlisted terminal is treated as an ordinary app.

**Terminal paste mode.** In terminals, typing a multi-line replacement runs
each line in the shell as its Enter arrives. With `terminal_paste` set, the
libei and uinput routes paste replacements in `terminal_apps` instead:

```toml
[settings]
terminal_paste = "multiline"   # or "always"; "off" by default
```

The replacement is placed on the clipboard (with KDE's secret hint, so Klipper
does not keep it in history), the trigger is erased, and Ctrl+Shift+V is
pressed. A shell with bracketed paste then holds a multi-line replacement until
you press Enter. Pasted text is not limited by `keystroke_max_chars` or the
keyboard layout. WayExpand attempts to restore the previous clipboard
selection on a best-effort basis. It checks clipboard ownership immediately
before restoring, but Wayland has no atomic ownership-conditional restore, so
a user copy racing that final check can still be overwritten. Text, HTML,
images and copied files are saved and restored. Every format an image is
offered in is saved, since formats are not interchangeable (a GIF's
animation, an SVG's vectors). Everything saved together may be up to 16 MiB
and must be read within the one-second preparation budget. Temporary paste
is refused, without touching the selection, when it cannot be saved
completely: other rich data (an office document's native format, for
example), more than that limit, or an owner too slow to provide every
format. If the compositor lacks `ext-data-control-v1`,
only replacements within the configured
`keystroke_max_chars` limit can fall back to typing; longer ones are refused
before the trigger is erased. A
terminal whose paste shortcut is not Ctrl+Shift+V reports an uncertain outcome
instead.

Terminals that paste the primary selection with Shift+Insert (xterm, urxvt,
foot, and others whose Ctrl+Shift+V does something else) can use that instead:

```toml
[settings]
terminal_paste_selection = "primary"   # "clipboard" by default
```

The replacement then goes on the primary selection and Shift+Insert is
pressed; the clipboard is not touched. The previous primary selection is
snapshotted and restored under the same rules as the clipboard. This applies
only to `terminal_apps`; `raw_capture_apps` always use the clipboard and
Ctrl+V. A compositor without primary-selection support never announces one, so
the paste is reported unavailable and the usual typing fallback applies. Check
that your terminal's Shift+Insert pastes the primary selection, not the
clipboard, before turning this on. Konsole's Shift+Insert pastes the
clipboard, so WayExpand would insert whatever is on the clipboard instead of
the replacement; bind Shift+Insert to Konsole's "Paste Selection" action
first (Settings → Configure Keyboard Shortcuts).

Apps in `raw_capture_apps` on a standalone evdev route also use the clipboard once
`terminal_paste` is not `"off"`: every replacement there is pasted with Ctrl+V,
which is far more reliable in browsers than synthetic typing. If the clipboard
cannot be used, replacements within `keystroke_max_chars` are typed and longer
ones are refused before the trigger is erased.

By default the previous selection must be completely inspectable and
restorable. The optional `terminal_paste_allow_clipboard_loss = true` setting
allows a terminal paste to proceed when rich or otherwise unreadable data
cannot be restored, or when the selection changes while it is read (as KDE's
Klipper can cause). In that case the previous selection may be discarded and
the clipboard may be cleared after paste; readable plain text is still
restored. This setting is off by default; it
does not bypass offers whose MIME lists are incomplete. The GUI labels this
option as potentially discarding the clipboard. A selection a password manager
marked sensitive (`x-kde-passwordManagerHint`) is never read or restored,
whatever this setting says: paste replaces it and leaves the clipboard empty.
Terminal replacements containing Enter or Tab are never sent as synthetic
keys by default, even when terminal paste mode is off. Set
`terminal_paste_allow_multiline_typing = true` only if you accept that Enter
may execute shell commands and Tab may invoke completion; the GUI exposes this
as a separate explicit opt-in.

A complete clipboard text transfer is only evidence that some Wayland client
read all offered bytes. The protocol does not identify that reader as the
focused terminal or confirm that the terminal inserted the text. WayExpand
reports the transfer observation separately from verified application
insertion; a complete transfer is not reported as a partial-write failure.
Inspect the terminal before deciding whether to retry.

**When does this happen?** It has been observed with xdg-desktop-portal-kde on
KWin 6.6. Treat that as a recorded compatibility observation, not a guarantee
for every later KWin or portal build; use `wayexpand doctor` and compositor
certification evidence for the session being deployed. As KDE Portal support
matures, `ei_text` support may become more common and this fallback may become
rarer; WayExpand makes no universal compositor claim until the relevant
certification evidence exists.

**Workaround:** If latency is intolerable:
- Use input-method-v2 instead (if your compositor supports it)
- Use shorter snippets (split long ones into smaller, composable pieces)
- Accept the tradeoff as a known limitation of your deployment

The implementation is isolated behind an optional backend crate and is not a
dependency of the platform-independent core. Both direct-socket and portal
paths use the pure-Rust `reis` protocol implementation; portal revocation and
compositor restart are surfaced as injector errors. The daemon retries
transport failures during startup and reconnects established output sessions
with bounded backoff. Because a transport failure may be ambiguous after
queued events were sent, the current replacement is not replayed. Portal
authorization failures are not retried automatically, avoiding repeated
consent prompts after a user denial.

## Input method

Input-method protocols may provide a clean UTF-8 insertion path for committed
text, but they are
not a universal global keyboard capture mechanism. Input-method-v2 is an
experimental protocol and compositor support is uneven; a Wayland session or
desktop name is not evidence that the protocol is available. Always use the
runtime probe and test the target compositor. The protocol specifies that the
keyboard grab is exclusive while active, so unsupported-key handling must
remain fail-closed.

WayExpand now contains an isolated `wayexpand-backend-input-method` source. It
binds the input-method manager and seat, creates an input-method object, grabs
the keyboard on activation, decodes the compositor keymap with xkbcommon, and
normalizes pressed keys into `InputEvent`s. It forwards printable text with
`commit_string` and the required commit serial. Return and Tab are passed
through as keys, so the application still submits, completes, indents or moves
focus; the matcher sees them as delimiters, and the retained surrounding text
waits for the client's next report. Backspace uses the compositor's
surrounding-text byte offsets, including selections and multibyte UTF-8
characters, and updates the retained text to match; if that state is
unavailable or invalid, the physical Backspace is passed through and the
trigger in progress ends, rather than deleting a guessed byte range.

Modifier keys, including AltGr and the other XKB level selectors, are passed
through without ending a trigger. Printable keys typed while a pass-through
key is still waiting for the daemon follow it through the same keyboard, so
the application receives keys and text in typing order. In a sensitive or
not-yet-classified field, keys are not decoded into text at all: each physical
key is passed through unchanged. A replacement whose trigger no longer ends at
the cursor is refused without reconnecting the input method. Repeated
content-type updates end a trigger only when the field's sensitivity changes.
A held key that the input method commits or deletes itself repeats at the
grab's `repeat_info` rate and delay (passed-through keys are repeated by the
application); a held Backspace stops repeating once the retained text can no
longer verify the deletion.

**Key pass-through for unsupported keys:** Escape, arrows, F-keys, and
shortcut-like modified keys require a secondary libei injector. The daemon now
reattaches that injector when creating or reconnecting the input-method source.
Pass-through failures are reported as source errors and the daemon reconnects;
keys are not silently discarded. Modifier state is synthesized around the
passed-through key, but left/right modifier identity and compositor-specific
shortcut behavior are not yet certified.

**Held-key semantics:** Unsupported keys are passed through as lifecycle-aware
press/release events. Repeated compositor press notifications do not create
synthetic taps while a key is held; the virtual key remains down so the target
application can perform its normal key repeat. Held keys are released during
focus loss, deactivation, transport failure, and source teardown. If the
secondary injector is unavailable or fails, the source reports an error rather
than silently discarding the key.

Failed transitions remain in the pending queue until acknowledged by a
successful injector call. Teardown retries pending transitions and sends
compensating releases for keys whose delivery outcome is uncertain; queue
overflow preserves this safety ledger for the same cleanup path. This is a
best-effort process guarantee, not proof of compositor behavior: if the libei
transport is already unusable, release depends on the remote virtual-device
lifecycle and still requires real compositor testing.

This preserves key lifetimes in the source and injector, but
compositor-specific repeat rates, modifier identity, and shortcut behavior
still require real session certification. It is not evidence that every
compositor/client pair handles input-method-v2 identically.

Preedit handling and full compositor coverage remain open integration work,
so this source is opt-in and intentionally hidden behind `wayexpand setup --mode experimental`.
The daemon flag remains available for development and explicit automation, but
normal setup does not recommend or enable it. Replacements larger than the
protocol commit limit are rejected before any deletion is sent. Initial registry
discovery is deadline-bounded so a connected but unresponsive compositor cannot
hang one connection attempt indefinitely; retryable startup failures are retried
with bounded backoff until shutdown.

Activation starts with capture disabled until the compositor reports the
current content type. Password, hidden-text, sensitive-data, and unknown
content values remain disabled.

## Focused-window tracking (`app_filter`)

Expansions can be scoped to specific applications with `app_filter`. Bare
entries and `app_id_exact:<desktop-app-id>` entries are case-insensitive exact
matches against the focused window's normalized desktop app ID. For weaker,
explicitly opted-in behavior, use `app_id_glob:<pattern>` (`*` and `?`) or
`title_contains:<text>`. A title match is convenience matching, not a security
boundary. This needs to know which window is focused, and unlike
text capture and injection there is no Wayland protocol for that which
works across compositors: `wlr-foreign-toplevel-management-unstable-v1`
is implemented by many wlroots compositors, and WayExpand uses it on labwc
and Wayfire (see below). KDE Plasma's KWin implements
neither it nor the newer `ext-foreign-toplevel-list-v1` staging protocol.
KWin's authenticated window tracker can use the focused process's exact
same-user executable path when no desktop application ID is available. In
terminal-only mode, KWin resolves this fallback only for a focused window whose
compositor identity is not a usable app ID. The path is returned only by the
explicit `wayexpand debug --focused-app-id` command. Opt in to matching with
`process_executable_exact:/absolute/path` in `app_filter`,
`settings.terminal_apps`, or `settings.raw_capture_apps`; for example,
`process_executable_exact:/usr/bin/konsole`. This is an exact path comparison,
not a basename or title heuristic. It is currently KWin-specific. A process
whose executable was replaced by a package upgrade keeps its identity while an
executable is installed at the same path. A missing, cross-user, removed, or
changing process identity remains unknown and matching fails closed. An executable allowlist limits which app receives expansion; it
does not provide password-field detection or make raw evdev capture private.
Input-method and virtual-keyboard protocol availability must be checked in the
configured session: KWin lets users select a virtual keyboard, and a headless
run without that session configuration is not a universal KWin capability
result. Use `wayexpand doctor` (or `wayland-info`) after configuring the
intended input method before choosing a route. See
[KDE's Virtual Keyboard settings](https://docs.kde.org/stable_kf6/en/kwin/kcontrol/kwinvirtualkeyboard/).

On GNOME, the WayExpand Shell extension authorizes tracker subscriptions by
session UID and the resolved executable's exact installation path (system
package locations or the versioned user payload directory), not by basename.
The isolated headless acceptance test can add its exact temporary client paths
through `WAYEXPAND_GNOME_TEST_CLIENTS`; production sessions leave this variable
unset. The default D-Bus `Subscribe()` reply
contains the app ID and opaque window instance ID, but no title. WayExpand
explicitly requests titles only to support configured `title_contains` filters.
This is a privacy reduction for unrelated session-bus clients, not isolation
from malicious software running as the same user: same-UID processes remain
within the desktop session's trust boundary.

`wayexpand-backend-kwin-window` bridges this gap for KDE Plasma the only
way currently available: KWin's scripting engine, reached over the session
D-Bus (`org.kde.kwin.Scripting`). This is the same mechanism community
tools like `kdotool` rely on for the same reason. The daemon loads a small
bundled script (`src/window-tracker.js`) that watches
`workspace.windowActivated` and calls back into a private D-Bus service
this process hosts for exactly that purpose, named uniquely per tracker
instance so reconnect cleanup cannot collide with its replacement. `loadScript`
returns before the resulting
`/Scripting/ScriptN` object is reliably reachable -- observed directly
against a live KWin 6.6 session, where calling `run()` immediately after
`loadScript` failed with "No such object path" for roughly the first second.
The tracker therefore retries `run()` with a short bounded backoff instead of
treating any specific KWin version as a fixed-delay contract.
While connected, it checks KWin's `isScriptLoaded` state every 500 ms on the
tracker worker (not the daemon's input loop).
If the script unloads or the health check fails, the supervisor clears the
cached window context and reconnects; app-filtered expansions fail closed
until the new script reports its initial active window.
The tracker uses `resourceClass` when present and falls back to KWin's
`desktopFileName` for native Wayland windows that do not provide a resource
class. A full desktop-file path is reduced to its basename, with a trailing
`.desktop` suffix removed, so the result can match configured app IDs.

An `app_filter`-scoped expansion fails closed rather than matching
everywhere when window tracking is unavailable (no tracker for this
compositor, or the KWin bridge failed to start): `ExpansionEngine` only
allows the match once a `WindowChanged` event has reported a window matching
the selected operator. Unfiltered
expansions are entirely unaffected.

On COSMIC, `wayexpand-backend-cosmic-window` reads the compositor's own
Wayland protocols, available to every unsandboxed client:
`ext_foreign_toplevel_list_v1` names each window (app ID, title, stable
identifier) and `zcosmic_toplevel_info_v1` (version 2 or later, bindings
generated from the vendored, permissively licensed protocol XML) reports each
window's state. That protocol does not establish which surface owns keyboard
focus: cosmic-comp can keep a window activated beneath a launcher, app library
or applet popup. The tracker therefore withholds the application ID and
title, and app-filtered snippets fail closed on COSMIC. It still reports the
activated window's opaque identifier, which carries no application identity
but lets the daemon confirm the output target and stop output when focus
moves. Unfiltered snippets remain available. See the [certification matrix](CERTIFICATION_MATRIX.md).

On niri, `crates/backend-ipc-window` reads the newline-delimited JSON event
stream on `$NIRI_SOCKET` (implemented directly; the `niri-ipc` crate is
GPL-licensed). The stream begins with a replay of the window list, the
overview state and the configuration status, which marks the end of the
initial snapshot. niri reports no focused window while a layer-shell
surface has keyboard focus, and the tracker reports none while the overview
is open, so app filters fail closed in both cases.

On labwc and Wayfire, `crates/backend-toplevel-window` reads
`wlr-foreign-toplevel-management-unstable-v1`. It is selected only when
the session is one of them (`XDG_CURRENT_DESKTOP` naming labwc or Wayfire,
or `LABWC_PID` naming the labwc process that serves this session's Wayland
display; an inherited PID of another labwc does not count);
Sway, Hyprland, niri and COSMIC keep their own trackers. Each toplevel's
app ID and `activated` state take effect at its `done` event; the focused
window is the single activated toplevel, and none or more than one reports
no window. A handle is dropped and destroyed at its `closed` event, and
events for a handle the tracker no longer holds are ignored; all state
belongs to the tracker's own thread. The protocol has no identifier that
is stable across connections, so each handle gets an instance ID that is
unique in the process and never reused. That makes a focus move between
two windows of one application a change, but it rules out comparing with a
snapshot from a fresh connection, so there is no pre-output re-query: as
with KWin and GNOME, focus changes arrive through the event stream, and a
reconnect counts as a change. labwc keeps the window under a
keyboard-interactive layer surface (launcher, panel menu) activated, so the
tracker cannot see focus move to one; Wayfire does the same unless
`workarounds/keep_last_toplevel_activated` is off. See the
[certification matrix](CERTIFICATION_MATRIX.md).

GNOME (Mutter) exposes no Wayland protocol or public D-Bus API for the focused
window: `org.gnome.Shell.Introspect` answers only allowlisted callers and
`org.gnome.Shell.Eval` is disabled. WayExpand therefore ships a small GNOME
Shell extension (`gnome-extension/wayexpand-window-tracker@cyberducttape.github.io`,
currently runtime-gated on GNOME Shell 46, 48, 50, and 51) that runs inside GNOME
Shell. Other Shell majors are not declared compatible until they have a
version-pinned runtime gate. A tracker calls its
`Subscribe()` method and gets the focused window (app ID, title, Mutter window
ID) in the reply; later focus and title changes are pushed only to
subscribers, by calling `WindowChanged` on their private bus connection.
Nothing is broadcast on the session bus or stored. WayExpand accepts those
calls only from the process that owns `org.gnome.Shell`. The app ID is the
desktop-file ID (without `.desktop`), falling back to the Wayland app ID or
WM class for windows GNOME cannot match to an application; the Mutter window
ID is the exact window identity. When the overview or a Shell menu has focus,
no window is reported, so app filters fail closed.

`wayexpand setup` installs the extension for the user (or uses the system
copy that distribution packages install under
`/usr/share/gnome-shell/extensions/`), adds it to GNOME's enabled extensions,
and enables it at once when GNOME Shell already knows it. GNOME Shell on
Wayland loads a newly installed extension at the next login, which setup and
`wayexpand doctor` say explicitly. `scripts/test-gnome-e2e.sh` (CI's
`gnome-e2e`) runs the extension and tracker in a private, headless GNOME
Shell.

When setup switches GNOME's input source (for the IBus route), it asks the
extension to activate it. An extension that speaks the input-source switch
protocol (`InputSourceSwitchProtocol` 2, shipped with this release) is given
an absolute deadline, fixed when the activation starts, after which Shell
activates nothing. Every request goes to the unique bus name of the Shell
WayExpand verified, not to `org.gnome.Shell`. An older extension, still
loaded in a session that has not logged in again since an upgrade, offers
only an unconditional activation that Shell could still perform after
WayExpand stopped waiting. WayExpand therefore refuses to switch the source
through it, before requesting anything, and says to log out and back in so
the installed extension is loaded. An extension that speaks a newer switch
protocol than WayExpand is refused too, with advice to update WayExpand
instead. Setup verifies the Shell instance and extension build once, checks
them again immediately before it changes GNOME's input-source list, and
activates only through that same Shell, so a Shell or extension reload
during setup stops it before anything changes. If rollback cannot switch
back to the previous source, the error names that source and how to select
it by hand. `wayexpand doctor` also reports a loaded
extension that does not match the installed one.

Setup's activation context pins the GNOME Shell bus owner, the extension
build and the loaded extension instance. Every activation request through it
names that instance, and Shell checks it in the same main-loop turn as each
attempt: through `ActivateInputSourceIfUnchanged` when the extension can
vouch for user switches, otherwise through `ActivateInputSourceInInstance`.
An extension reloaded or replaced without Shell restarting therefore never
performs a stale activation.

The source-list update is best-effort conflict detection, not an atomic
compare-and-set: GSettings offers none. Setup writes only if the list is
unchanged just before the write and retries a detected change, but a change
landing between that check and the write can still be overwritten. If setup
fails, rollback undoes only the changes its journal records: it removes the
WayExpand source only if setup is known to have written it, and restores the
previous source only if setup requested activation. When a write failed but
may still have landed, rollback switches away from WayExpand and leaves the
inactive source installed, because removing a source WayExpand may not own
could undo someone else's change; it then says how to remove it under
Settings > Keyboard > Input Sources.

## uinput output (opt-in)

WayExpand can use Linux `/dev/uinput` as an output-only virtual keyboard by
selecting `--backend=uinput`. It translates text using the current compositor
XKB layout and fails closed when that layout is unavailable or a character
cannot be represented. The evdev capture source excludes WayExpand's own
virtual device to prevent feedback.

The setup planner exposes this route only when physical keyboards are
readable, `/dev/uinput` is writable, and the session has a supported layout
provider. Select it explicitly with `wayexpand setup --backend evdev-uinput
--apply`; setup keeps the output override in the evdev service's own
transactional systemd drop-in. It remains experimental and is never chosen by
recommended setup. This is **not** a GNOME input-method integration: evdev
observes raw keyboard events globally and cannot detect password fields, while
uinput key events are not an atomic text-commit operation. The route therefore
retains the existing sensitive-field acknowledgment and explicit compatibility
mode requirements. Do not enable it as a workaround for focus verification or
use it where raw capture is unacceptable. No udev permission is installed or
granted automatically; `/dev/uinput` must already be writable by the daemon.
The daemon refuses to report the route connected until it has a live active
layout snapshot. If a write may have partially reached the application, it is
not replayed automatically. The capture backend excludes WayExpand's virtual
keyboard by its device name to prevent feedback.

Other users may select the same output backend when their system grants access
to `/dev/uinput`. The default backend selection is unchanged.

## XTest output (X11, experimental)

`--backend=xtest` types through the X server's XTEST extension and is used
only in an X11 session, where it is the output for the `x11-evdev-xtest`
route. Keys are chosen from the keymap compiled from `_XKB_RULES_NAMES` and
the current XKB group; setup compares its symbols in every server XKB group
and level and checks the Shift/Level3 modifier assignments. If the published
names do not describe the live server keymap, setup and output refuse rather
than guessing. Characters not on the layout
are typed through up to eight spare keycodes, which WayExpand remaps for
further characters one second after their last use. Text with more than eight
different such characters therefore pauses for up to a second each time the
spares run out, and an application that stalls for longer than that can
receive a later character in place of an earlier one. Text that would pause
for more than a minute in all is refused before anything is erased. Before each remap it
checks, with the X server briefly grabbed, that the keycode is still empty or
still holds WayExpand's own mapping, so no other client can change it between
the check and the change; it remembers the original mapping and restores it
on shutdown, under the same check, only if the server still has the mapping
WayExpand assigned. A keycode another client has claimed is never used or
restored again. Without an available spare, such text is refused. The grab
does not cover typing: if another client remaps a spare after WayExpand
mapped it and before the X server delivers the key, the application can
receive that client's symbol. X11 offers no lock that closes this without
holding the server for the whole expansion, so the route stays
experimental.
Because the mapping is server-wide, a forced kill can bypass cleanup and
leave a temporary mapping until the X server resets. Replacement is best
effort: deleting the trigger and typing the text are separate key events, and
X11 lets any client observe them. XTEST request errors are checked in bounded
batches, each attributed to its own request; successful delivery to the X server still does not prove that the
focused application inserted the text.

Focus on X11 comes from `crates/backend-x11`'s EWMH tracker, which needs a
window manager that lists `_NET_ACTIVE_WINDOW` in `_NET_SUPPORTED`.

## wlroots virtual keyboard

These are fallback or compositor-specific mechanisms. Virtual-keyboard support
does not automatically provide global input capture. uinput requires explicit
permissions and is limited to characters represented by the active layout; it
refuses unsupported text rather than guessing a key sequence.

WayExpand now contains a real `wayexpand-backend-wlroots` output crate. It
connects through `wayland-client`, discovers `wl_seat` and
`zwp_virtual_keyboard_manager_v1`, uploads a per-operation XKB keymap, and sends
Unicode key events plus Backspace events. It intentionally does not claim to
capture input or support GNOME/KDE just because a Wayland session exists.

On multi-seat compositors, input-method-v2 and wlroots output resolve the same
seat name. Set `WAYEXPAND_SEAT` to an advertised `wl_seat.name` to select it
explicitly. Without that setting, WayExpand uses a sole seat; on multi-seat
compositors it selects `seat0` only when that seat advertises a keyboard and
otherwise fails closed. Evdev
capture defaults to `seat0` and honors `WAYEXPAND_SEAT` using udev `ID_SEAT`
metadata (devices without an explicit assignment belong to `seat0`). This
prevents an unset seat preference from capturing keyboards on other seats
while output targets the compositor's selected seat. For evdev paired with
wlroots output, the configured name must identify both the compositor's
`wl_seat.name` and the devices' udev `ID_SEAT`; if those names do not agree,
the route fails closed and needs an explicit seat mapping or another capture
backend.

The virtual-keyboard pass-through route is enabled by default only for
compositor families where same-client keys are known to bypass the
input-method grab. Mir is always excluded. Discovering
`zwp_virtual_keyboard_v1` on River or an unrecognized compositor does not
establish that property, so WayExpand does not select that route there by
default. If you have independently established that your compositor avoids
same-client feedback, explicitly opt into the unverified path before setup:

```sh
export WAYEXPAND_EXPERIMENTAL_VK_PASSTHROUGH=1
wayexpand setup --apply --mode experimental --backend input-method
```

This acknowledges compositor behavior; it does not certify it. The route
still requires successful input-method-v2 and virtual-keyboard protocol probes.
Use `wayexpand setup --clear-experimental-settings` to remove the saved
login preference and clear the systemd user-manager value. The current daemon
keeps the setting with which it started until restarted. A later login refresh
re-enables the opt-in only if that session exports it; remove any shell startup
export as well.
Never add a compositor to the default pass-through set based on protocol
availability alone; default support requires a controlled self-injection and
recursion test.

It can be exercised manually in a wlroots session with:

```sh
cargo run -p wayexpand-backend-wlroots --bin wlroots-type -- 'Hello 🙂'
```

This is an output diagnostic, not the daemon's automatic expansion path.
The daemon treats this route as paced synthetic keyboard output. The backend
does not advertise a measured throughput, so output deadlines use only the
base completion allowance.

UTF-8/Unicode-aware matching describes committed text only. WayExpand does not
support IME preedit/composition state; CJK, Fcitx, and IBus composition
workflows must complete before a trigger is expected to match. Characters typed
with dead keys or Compose can be part of a trigger on the input-method route;
the evdev and IBus routes do not see them.
The backend caps each generated replacement at 8192 characters because every
character becomes synthetic keyboard traffic; larger replacements are rejected
before the trigger is erased. There is also a separate XKB keycode limit: each
distinct output character needs its own generated keycode, and the available
range currently permits at most 245 unique characters in one operation. A
replacement with repeated characters can therefore be long while remaining
valid, but a replacement containing more than 245 distinct Unicode characters
is rejected before the trigger is erased. The current implementation does not
chunk such output across multiple keymaps; chunking is a future improvement.
Registry discovery is deadline-bounded at startup so an unresponsive
compositor cannot leave a daemon connection attempt hanging forever.

## evdev (direct kernel input capture)

The evdev backend reads keyboard events directly from `/dev/input/event*`
devices, bypassing Wayland protocols entirely. This is necessary for compositors
(including KWin/KDE Plasma configurations observed on 6.6) that do not
implement `zwp_input_method_manager_v2` or
`zwp_virtual_keyboard_manager_v1`. The tradeoff is significant: evdev has
**no way to detect password fields or sensitive inputs**, since field semantics
are not available at the kernel level.

**Requires:** Explicit raw input-event access and the daemon flag
`--allow-evdev-sensitive-fields`, which acknowledges that password fields
cannot be detected. The default installer mode is
`--access=active-seat`, using logind/uaccess ACLs for keyboard-class event
nodes (`ID_INPUT_KEYBOARD`) without permanent group membership. The explicit
`--access=input-group` mode is a broader legacy fallback and may expose
additional input event devices through system group policy. See SECURITY.md
for the full security model and [EVDEV_ACCESS_DESIGN.md](EVDEV_ACCESS_DESIGN.md)
for the access-mode tradeoffs.

### Known Limitations

**Auto-repeat (key hold) handling:**
Kernel repeat events (code value == 2) are forwarded to the matcher as repeated
text, backspace, or boundary actions without changing XKB's physical key state.
They do not emit repeated global-hotkey actions. This matches non-exclusive
capture: the focused application receives native repeats while WayExpand sees
the same repeated input for trigger matching. Real-device behavior remains part
of compositor certification.

**Password-field protection:**
Because the kernel provides no field-type information, the matcher **never**
suspends matching in password fields. Sensitive-field detection is unavailable.
For that reason the daemon refuses to start an evdev source unless the operator
also passes `--allow-evdev-sensitive-fields`. This flag is an explicit
acknowledgement that expansions may run in password fields; it is not a claim
that evdev has acquired field awareness. Use `--source=input-method` when
password-field protection is required.

**Keyboard-layout synchronization:**
The evdev source translates keys only when it has a current compositor layout
snapshot. KDE's provider reads the active group from KWin and cross-checks its
effective layout and variant list against `kxkbrc`, or systemd-localed keyboard
properties when no per-user KDE layout file exists. Hyprland uses its
compositor device socket and accepts a snapshot only when all keyboards report
the same complete XKB rules/model/layout/variant/options and active layout
name, and that name uniquely matches the compiled XKB keymap. Layout changes
rebuild XKB state, reset the matcher, and replay held modifiers. Both providers
report `capture_layout_state=tracked` only while this contract is available;
missing or inconsistent state disables layout-dependent matching and hotkeys.
Sway's input query reports layout names and the active index but not the
effective XKB rules/model/variant/options, so WayExpand does not infer them
from local configuration. It takes the compiled keymap from the compositor
instead: wlroots sends the seat keyboard's keymap to every `wl_keyboard` and
again whenever the seat switches keyboards. Each physical keyboard (a
`GET_INPUTS` entry with a `libinput` section) uses the received keymap whose
layout names equal its own, in its reported active group. Virtual keyboards,
including WayExpand's output keyboard, upload unnamed generated keymaps and are
never used. A keyboard whose keymap has not been received yet (for example,
one not typed on since the daemon started) fails closed until the compositor
sends it. Layout names do not identify a keymap: keyboards can share them
while their XKB options differ. When two different keymaps arrive under the
same names, nothing says which keyboard uses which, so every keyboard with
those names fails closed until Sway reports an `xkb_keymap` change (the most
recent keymap is then trusted again) or the Wayland connection is
re-established. Until the second keymap has been received, keyboards sharing
layout names are assumed to share the keymap. Keymaps and the device list
(`GET_SEATS`) come from the one Wayland seat chosen by the shared seat
selection (`WAYEXPAND_SEAT`, as for capture and output); with several seats
and none identifiable there is no snapshot. While the IPC input subscription
is down there is no snapshot either, since a layout switch could go unseen.

niri works the same way with one keymap for the seat: its event stream
reports the layout names and active index (`KeyboardLayoutsChanged`,
`KeyboardLayoutSwitched`), and the keymap niri sends to `wl_keyboard` whose
layout names are exactly those is used at that index. Until niri reports its
layouts, after a malformed report or an index outside the names, while the
IPC connection is down, and when no received keymap has niri's names, there
is no snapshot and keys fail closed. This is unit-tested only; it has not
been run against a real niri session.

Other Wayland compositors do not yet have a live layout provider. Their evdev
route remains unavailable by default. An operator who has verified that every
captured keyboard uses one fixed layout can opt into a static fallback before
running setup:

```sh
export WAYEXPAND_XKB_FALLBACK_LAYOUT=de
export WAYEXPAND_XKB_FALLBACK_VARIANT=nodeadkeys
export WAYEXPAND_XKB_FALLBACK_MODEL=pc105
wayexpand setup --apply --backend evdev
```

Only `WAYEXPAND_XKB_FALLBACK_LAYOUT` is required; the default model is `pc105`,
the XKB rules are `evdev`, and variant/options default to empty. The daemon
compiles the map and refuses it unless it resolves to exactly one layout
group. This is a manually asserted static map: it does not track compositor
layout switches or distinguish keyboards with different layouts. If either
condition applies, unset these variables in the shell and with
`systemctl --user unset-environment WAYEXPAND_XKB_FALLBACK_LAYOUT WAYEXPAND_XKB_FALLBACK_VARIANT WAYEXPAND_XKB_FALLBACK_MODEL WAYEXPAND_XKB_FALLBACK_OPTIONS`, then use a live-supported route instead. Setup passes the explicitly configured values to the systemd user manager. The route planner recognizes a syntactically valid fallback layout as explicit opt-in; runtime XKB compilation remains the final check.

**Non-exclusive capture and rapid typing:**
The focused application receives evdev key events independently of WayExpand.
For a match completed by a key-down event, the application can therefore see
the terminating character before WayExpand erases the matched text. The daemon
waits for held keys to be released and then requires a short quiet period; if
more input is observed while it is preparing the replacement, it abandons that
expansion rather than modifying a moving cursor. This bounds the common race,
but cannot make non-exclusive kernel capture atomic with application delivery.
Very high-speed typing can still produce an unexpanded trigger or overlapping
text. Use input-method-v2 where available for exclusive capture when this
correctness requirement is unacceptable.

This is the primary security limitation of the evdev backend. Before enabling
evdev, ensure your deployment model accepts this tradeoff (see SECURITY.md).
Evdev is also a best-effort timing backend: because capture is non-exclusive,
the application may receive the terminating key before WayExpand can erase and
replace the trigger. Serialized output can also take seconds on a keysym
fallback. Once that output finishes, WayExpand now clears matcher context and
discards captured evdev events until 40 ms of input quiet, preventing queued
keystrokes from being replayed as fresh triggers. During serialized,
non-atomic replacement the daemon also monitors evdev readiness and cancels
further synthetic output at the backend's next safety checkpoint when new
physical input arrives. The transaction is treated as uncertain, never
replayed, and captured input is quarantined. This can still leave a partial
replacement because already delivered physical keys and already injected
characters cannot be recalled. It therefore does not make replacement atomic
or guarantee that overlapping text is intact. See
[ADR 0001](adr/0001-evdev-best-effort-semantics.md) for the architectural
boundary and the risks of a future exclusive proxy.

**Keyboard layout handling:**
On KDE Plasma, evdev obtains the active XKB group from KWin's keyboard-layout
D-Bus interface and cross-checks KWin's effective layouts and variants
against `kxkbrc`, or systemd-localed keyboard properties when `kxkbrc` is
absent. Hyprland reports per-device keymap settings and active keymap names;
WayExpand matches those settings to each captured evdev keyboard by normalized
device name and keeps an independent XKB state per device. A different layout
on another keyboard, including WayExpand's own virtual keyboard, does not make
the captured keyboard ambiguous. Missing or duplicate device-name matches and
invalid compositor data fail closed for that device. Layout changes reset
matcher state and replay that device's held keys under its new group. Sway
uses the compiled keymap delivered over `wl_keyboard`, associating it with
physical keyboards by compositor-reported layout names and active group.
This path is implemented and unit-tested but still needs live session
certification; a keyboard without a matching received keymap fails closed.

**Hotplug and layout limitations:**
Device discovery refreshes every five seconds, so a newly attached keyboard
may take up to that long to enter the capture set. KWin and Hyprland layout
state is polled and the XKB keymap is rebuilt on an active-group or
configured-layout change. Compose
and dead-key sequences are not tracked by evdev. This is a fallback path, not an
authoritative desktop keyboard integration.

**Probe detection is deliberately conservative about device identity:**
The evdev backend's `doctor` probe counts readable `/dev/input/event*` devices
as a permission signal, while the evdev connection performs the authoritative
keyboard-capability check. A readable event node is therefore not itself a
claim that a usable keyboard was found:

- `doctor` reports an evdev permission/device candidate
- Daemon starts and tries to use the device
- Device is a mouse, touchpad, or other input device
- Daemon finds no keyboard and fails to capture text

**Workaround:** If `wayexpand doctor` shows an evdev candidate but typing doesn't
expand:
1. List input devices: `ls -la /dev/input/event*`
2. Check which ones are keyboards: `cat /proc/bus/input/devices`
3. Verify at least one keyboard event node is readable: `getfacl /dev/input/eventN` for active-seat mode, or `ls -l /dev/input/event* | grep $USER` for legacy input-group mode
4. Restart daemon: `systemctl --user restart wayexpand-evdev.service`

The authoritative `EvdevSource::connect` path does inspect keyboard key
capabilities before starting capture, so a failed connection remains fail-closed.

**Hotplug and device tracking:**
The evdev source refreshes its keyboard-device discovery on a five-second fallback
interval, independently of the latency-sensitive input poll. New readable
keyboards are opened automatically, and devices that disappear are removed from
the active set. This supports USB keyboard hotplug without a daemon restart,
with up to one refresh interval of detection latency. Device identity is still
limited to the discovered evdev nodes; there is no administrator-managed
per-device allowlist or seat isolation.

For more details on evdev implementation, architecture decisions, and integration
testing, see the evdev backend crate source code.
