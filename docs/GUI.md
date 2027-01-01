# WayExpand GUI

This guide covers the settings frontends, themes, languages, retro fonts, and GUI performance behavior.

## WayExpand settings UI

WayExpand ships two settings frontends: `wayexpand-ui` is dependency-light and
terminal-native, while `wayexpand-gui` is a graphical Wayland-capable editor.
Both use the same core model and revision-checked atomic-save path. A stale
GUI/TUI/CLI editor cannot silently overwrite a newer revision; reload and
reapply the edit after a conflict. The core serializes cooperating WayExpand
writers with a per-config advisory lock. Editors that do not participate in
that lock protocol (for example, a text editor) are handled as follows:

- The file is checked against the loaded revision immediately before it is
  replaced, then swapped in with `RENAME_EXCHANGE` so the file it displaced
  can be compared afterwards. If an editor saved in between, the editor's
  save is put back and the WayExpand save fails with a conflict.
- WayExpand deletes only its own staged file. If an editor's version is
  displaced and cannot be put back (another save raced the swap back, or the
  swap back failed), that version is kept beside the configuration as
  `expansions.toml.conflict-<time>-<pid>`, readable only by its owner, and
  the error names it. Compare it with the live file, merge, and delete it.
  The error also says if this save was applied, and if the kept file's
  permissions could not be restricted or the directory could not be synced.
  A kept file that is not a regular file owned by you (an editor replaced
  the configuration with a symlink, say) is left where the save found it,
  under its temporary name, and is never followed or moved.
- On filesystems without `RENAME_EXCHANGE` (some network and FUSE
  filesystems), the live file is renamed aside and the new one hard-linked
  into place, which never replaces a file that appeared in between. The set
  aside file is compared only afterwards, so an edit written into it in
  place is caught and put back too. For that instant the configuration path
  does not exist; a reader sees no file, never a wrong one. Where hard links
  are unsupported as well, revision-checked saves are refused (edit the file
  directly, or keep it on a local filesystem).
- One limit remains on every filesystem: an editor that keeps the old file
  open and writes to it after WayExpand compared it (and, finding it
  unchanged, removed it) writes to a file that is no longer at the path.
  Only editors that take the advisory lock can be coordinated with fully.

Start it with:

```sh
wayexpand-ui
wayexpand-ui /path/to/expansions.toml
wayexpand-gui /path/to/expansions.toml
```

If the requested configuration does not exist, the graphical frontend creates
an empty private configuration and opens the editor. Existing malformed,
insecure, or unreadable files are never replaced automatically; they remain a
visible startup error for safe recovery.

The terminal UI shows the snippet list with the selected snippet's details
and rendered preview: beside the list on terminals at least 100 columns
wide, below it otherwise. The header shows the file and whether the daemon is
running, and the bottom line lists the keys that fit; `?` shows all of them.
Set `NO_COLOR` to turn colors off.

Controls:

- `/` starts snippet search; `Enter` keeps the search, `Esc` clears it
- `j`/`k` or the arrow keys select a snippet; `PgUp`/`PgDn` move a page,
  `Home`/`End` (or `g`/`G`) jump to the first or last
- `n` creates a snippet, prompting for trigger and replacement
- `e` edits the selected replacement
- `D` edits the selected description
- `t` edits tags as comma-separated text (for example, `ops, email`); use a
  JSON string array such as `["ops", "customer, west"]` for a tag that itself
  contains a comma
- In a prompt, `←`/`→`, `Home`/`End` (or `Ctrl-A`/`Ctrl-E`), `Backspace` and
  `Delete` edit at the caret, and `Ctrl-U` clears the text
- `m` toggles immediate and Unicode-aware word-boundary matching
- `E` opens the selected replacement in `$VISUAL` or `$EDITOR` for multiline editing
  (the line break most editors end a file with is not saved)
- `d` then `d` again deletes the selected snippet (Esc cancels)
- `u` undoes the last saved change
- `Space` toggles the selected snippet and saves atomically
- `a` previews the snippet as if typed in a given app id
- `r` reloads the configuration from disk
- `p` pauses or resumes the running daemon
- `?` shows every key
- `q` or `Ctrl-C` exits; `Esc` exits too once no search is active

The UI uses the core `Config` model and conditional atomic saves; it does not
perform text-based edits or maintain a second configuration format. Preview
rendering therefore has the same validation and template behavior as the
daemon and CLI.

Each sidebar row shows the trigger, description (or command-backed marker),
category, and enabled state. The editor exposes matching mode and tags for the
selected snippet. Word-boundary snippets wait until a trailing boundary is
observed, preventing accidental expansion inside larger words. Command-backed
snippets use an explicit preview action. Managed actions run through the
configured Action Broker. Direct programs run in a transient systemd unit with
the daemon's sandbox directives when the user manager is available; otherwise
they run locally with GUI-process privileges. The preview label and warning
describe the selected mode. In organization safe mode, direct previews are
blocked when the service sandbox is unavailable; named broker actions continue
to use the broker's own policy. Direct programs are not recorded in the broker
audit. See the command security limits in the operations guide.

If the daemon is not running, editing and preview still work. Pause/resume is
reported in the status area as unavailable until the user session socket is
reachable.

The graphical frontend provides the same snippet workflow in a native window:
search, select, edit replacement/description/tags, choose matching mode,
toggle enablement, preview, create, delete, undo, reload, and pause/resume.
It marks drafts with unsaved changes and asks whether to save, discard, or
cancel before switching to another snippet.
The search-field menu lets you choose triggers, names/descriptions, tags, and
replacement content independently. Replacement bodies are normalized into an
index when the committed library changes, so long templates are not repeatedly
lowercased on each UI frame. Searching replacement content is off by default.
Triggers are editable in the graphical editor, so a newly created snippet can
be renamed without touching TOML. Empty, duplicate, oversized, or otherwise
invalid triggers are rejected by the same core validation used by the daemon.
`Duplicate` copies the selected snippet, including tags, match mode, templates,
and command settings, then assigns a collision-free trigger for quick editing.
Each snippet also has a persistent UUID `id`, independent of its trigger. Older
configuration files receive IDs when loaded, and the next save writes them;
the GUI uses these IDs to keep selection, undo snapshots, and TOML comments
attached to the same snippet through trigger edits and reordering. IDs normally
need no manual editing.
It can also create and edit bounded direct-program expansions. The command
editor explicitly selects either **Direct executable** or **Managed action**.
Managed actions preserve the action ID during load/save and offer IDs found in
the user's `broker.toml` policy as a picker; direct programs retain their
argument editor. Each argument
has its own editable row, so empty strings, whitespace, and embedded newlines
are preserved exactly; rows can be reordered or removed. The editor also
exposes the command environment policy and explicitly passed environment
variables. Shell syntax is never interpreted. Invalid command settings or
unsafe limits are rejected before the file is changed.
The `Template variables` palette inserts supported built-ins such as date,
time, hostname, username, newline, and tab at the replacement editor's caret
(replacing any selection); unknown template syntax is still rejected by core
validation. Its **Reusable snippets** section inserts a reference to any
enabled static snippet, so common text can be maintained once and included in
other replacements.

### Build a reusable automation

The editor's replacement area is the static-text block. From **Template
variables**, insert date/time values, cursor placement, or reusable snippet
references at the caret. The **Form field builder** adds required or optional
text, choice, and date inputs; the adjacent form playground lets you supply
sample values and inspect the rendered result before saving. Set **Output
file** when the expansion should create or update a project file from the same
template. For an approved operation, enable **Managed action**, choose a named
Action Broker entry, and describe its required inputs with form fields. The
broker validates those values against its enum/text schema and places them only
in configured argument slots; values are never interpolated into a shell
command. The editor displays the selected action's schema and checks form
field names, dropdown choices, and known text-length limits against it. It
identifies missing or extra fields and known constraint mismatches before use.
The action list and schema are read from one cached policy snapshot so the GUI
does not combine metadata from different policy revisions. User-entered values
are still checked by the broker at runtime. This is a read-only view of broker
policy; the broker remains the authority and rejects invalid requests. Review
the broker policy and action permissions before sharing that snippet.

Keep the preview distinction in mind: static templates and forms can be
previewed without running commands. A managed action runs only when the snippet
is triggered and is subject to broker policy. The editor's explicit command
preview is a separate, user-initiated execution path.

For separate personal, work, development, or support libraries, use
[`PROFILES.md`](PROFILES.md); exact application IDs can select a profile
automatically. To share reviewed templates offline, use the signed local pack
workflow in [`PACKS.md`](PACKS.md), including diffs, fingerprints, rollback,
and optional lockfile-based version pinning. The session dashboard and its
recovery guidance are described below under Diagnostics.

Tags and "Only in these apps" filters are edited as chips: type a value and
press Enter to add it, or click a chip's `×` to remove it. A value that has
been typed but not yet confirmed is still saved with the snippet.
`Save changes`, `Duplicate`, and `Undo` are disabled, with an explanation on
hover, while there is nothing for them to act on.
The preview input is editable, allowing a trigger to be tested inside larger
text and making word-boundary behavior visible before saving.

### Will this snippet type on my setup?

Once the running service reports its typing route, the snippet list marks
snippets that route will not type as written, using the same check the
service makes before typing (and `wayexpand explain` reports):

- **too long**: more characters than the route accepts (the keystroke limit
  is `keystroke_max_chars` in Settings);
- **won't type**: a character the route cannot produce;
- **no cursor**: a `{{cursor}}` move the route cannot make;
- **layout** (muted): characters typed only if the active keyboard layout has
  them; otherwise the snippet is refused before anything is erased.

Hovering a marked row explains it without repeating the snippet text, and the
editor preview shows the same note while you edit. Snippets that work, and
command or form snippets (whose text is only known when they run), carry no
mark. Nothing is marked while the route is unknown.

### Basic and advanced editing

The snippet editor opens in basic mode: trigger, replacement, description, and
Enabled. **Advanced options** holds aliases, tags, category, file output and
generate-only delivery, application targeting, matching options, template
variables, the form builder, the preview application, command settings, and
the route insertion plan. It opens by itself for a snippet that uses a
setting that changes its behavior (aliases, application targeting, file
output, matching or case options, a command, or a template); tags and category
alone keep basic mode. Opening or closing it applies for the rest of the
session.

### Matcher preview

A panel pinned under the editor provides an in-process preview of the library
and current unsaved draft. It tests snippet matching and template rendering,
including match rules, aliases, app filters, and reusable snippet references,
with command-backed snippets disabled. Invalid previews show a safe validation
reason. The match explanation identifies checks that passed or blocked the
current test input. It does not test desktop capture, focus changes, portals,
keyboard layouts, pass-through, sensitive-field detection, or insertion into a
real client. Use a separate harmless desktop integration check in a disposable
text field before relying on an input backend. The panel counts expansions and
keystrokes saved, and can be collapsed.

### Quick-insert picker

`wayexpand-gui --picker` opens a small search window. Type to filter (triggers
rank above descriptions, and scattered letters still match), move with the
arrow keys, and press Enter. The footer always says what Enter does in this
session: type into the application you came from, or copy.

**Typing directly** needs a route that is both atomic and able to identify the
exact window the picker was opened from (`focus_identity=exact` with an atomic
replacement). The picker then minimizes so focus returns to that window, and
the daemon types the snippet only into that exact window, under the same pause
and password-field rules as a typed trigger. If focus does not return within
two seconds, or returns elsewhere, nothing is typed. The picker waits for the
daemon to confirm delivery and stays open, with the reason and *Copy instead*,
if it does not. Esc or closing the window cancels an insert that has not been
sent yet; once WayExpand has it, the picker stays until the result is known.

**Copy and paste** is used otherwise, and that is the common case today: none
of the standard routes in the [support matrix](SUPPORT_MATRIX.md) currently
combines atomic output with exact window identity (KDE's evdev/libei route
tracks windows but types non-atomically; IBus commits text non-atomically, and
window identity is available only where a trusted compositor tracker is active).
So the picker is often copy-only even when the service and desktop
integration are running. Enter copies the snippet, and the window stays open so
the clipboard remains available; press Esc when done. An enforced organization
policy requiring a verified insertion target blocks this path.

The main window shows what the picker can do before you open it: its header
chip reads `Quick Picker: types`, `Quick Picker ready` (copy and paste), or
`Quick Picker unavailable` (policy forbids copying and typing is not possible).
The tooltip explains why, such as no running service, a typing route that
cannot replace text in one step, or no exact window identity. It applies the
same rule as the picker itself, using service status and organization policy.

**Snippets the picker cannot use** stay listed, greyed and after every usable
match, with the reason in place of the preview: a command-backed snippet
(type its trigger), a snippet with input fields (type its trigger or use the
editor), and in copy-only mode an app-restricted snippet (a paste cannot check
its destination) or one that reads the clipboard. They cannot be chosen, and
the arrow keys skip them. *Show snippets that can't be used here* hides them.
Disabled and generate-only snippets are not listed.

Give the picker a global shortcut with `wayexpand shortcut set` (KDE Plasma,
GNOME, Sway, Hyprland and niri; Ctrl+Alt+Space unless taken) or from the
first-run guide. On Sway, Hyprland and niri the binding goes in a
WayExpand-owned file (`wayexpand-shortcut.conf`, or `wayexpand-shortcut.kdl`
for niri) beside the main configuration, which gains one marked include line;
`wayexpand shortcut remove` takes out exactly those. A combination already
bound in the main configuration or any file it includes (nested, through
filename patterns, with variables carried across files) is refused; on
Hyprland the bindings the running compositor has loaded are checked too, and
a Hyprland that cannot be asked counts as a possible conflict.
If a conflict cannot be ruled out, for example because an included file is
unreadable or a keycode binding uses the same modifiers, nothing is written
and the binding is shown for you to add by hand. Sway and niri check the
edited configuration with `sway --validate` and `niri validate`; a failed
step or check restores every changed file, and the error says whether that
worked. Only one WayExpand shortcut edit runs at a time, and a file another
program changed during the edit is never overwritten, neither by the edit
nor by its rollback. Saved is reported apart from working: the guide and
`wayexpand shortcut set` (`--json` gives `state`: `active`, `registered`,
`saved_pending_reload` or `saved_unverified`, with a `reason`) say when the
compositor did not reload, or when nothing confirmed the running compositor
uses the shortcut. It counts as active when Hyprland lists the binding or
when the configuration Sway loaded has the include; niri reloads on its own
and cannot be asked, so it stays unverified. niri needs `include` support
(25.11 or newer). The main
configuration is never created, a `wayexpand-shortcut` file WayExpand did not
write is left alone, and the original is kept as
`<config>.wayexpand-backup`. The
`.desktop` entry also provides a *Quick Insert Snippet* action for any
desktop's shortcut settings.

### First run and one-click setup

Until it is finished, skipped, or completed with the copy-only workflow, the
editor shows three steps: *Prepare your desktop*, an example-snippet step, and
*Test it*. Step two says *Your example snippet is ready* when the harmless
example is available, and offers *Add an example snippet* if it was removed.
When policy allows copying and a snippet can be selected, the first-run header
gives immediate access to Quick Picker; it is the highlighted action only
when the desktop has no automatic route to set up, so it never competes with
*Turn on WayExpand*. If policy requires verified insertion, the guide instead
explains whether a direct picker route is available and what setup action is
needed. The optional shortcut sits in a
collapsed section below the three steps. On a starter library the guide uses
the `;;hello` greeting for its checks instead of adding a second example. Route, permission and certification notes sit in a
collapsed *Troubleshooting details* section.
*Turn on WayExpand* runs `wayexpand setup --yes` in the background, which
configures only the Recommended mode (the route planner's choice, which may be
an experimental route such as input-method-v2 and is labelled as such) and
never grants raw keyboard access. Setup may wait for an administrator password
(installing the IBus component) or for the desktop to start IBus, so it is
allowed three minutes. A completed setup reports the route as configured,
not verified; service readiness does not prove that a target application
received text. *Test it* runs a separate real-application test: switch to a
plain text field in another app within 30 seconds, type the trigger once, and
confirm whether the exact text appeared.

When something stops expansion, one sentence says what is wrong and one button
fixes it, in a banner under the toolbar (and in the guide's first step): turn
WayExpand on, resume, grant permission or select the GNOME input source through
guided setup, restart an older service, review replacement consent, check
again, or open the Quick Picker when the desktop or the app cannot have text
replaced. *Details* opens Diagnostics. When only `wayexpand-control.service`
runs (Quick Picker and hotkeys) and the IBus engine it pairs with is not
active, nothing reads typing: the guide's first step and the header say so
and offer guided setup, instead of counting the running service as connected.

The toolbar's main status chip uses the same model. It describes typed
triggers; the Quick Picker has its own chip beside it (see above), because
most routes expand triggers while the picker can only copy.

| State | Meaning |
|---|---|
| `Working` | An exact insertion was observed by the controlled test field or confirmed by the user in a real application in this login session, with this build, typing route and route instance. A result that could not be saved shows `Working (this session only)`. |
| `Needs verification` | Connected with nothing wrong, but no insertion has been observed or confirmed for what is running now. |
| `Needs permission` | An operating-system, device, or desktop-portal permission is explicitly required. |
| `Set up typing` | A setup step remains, such as IBus registration/source selection, a service restart, or explicit replacement consent. This does not imply an administrator permission is missing. |
| `Limited` | Some protection is unavailable, or the last app's field refused replacement. |
| `Copy-only` | The desktop cannot replace typed text. Quick Picker copies snippets when organization policy permits; otherwise, ask about an approved direct route. |
| `Disconnected` | A route that was available failed. |
| `Paused`, `Off`, `Not set up`, `Starting…`, `Reconnecting…`, `Stopped`, `Checking…` | As named. |

A running process alone is never shown as `Working`, and backend
acknowledgements do not count. The evidence source (controlled observation or
user confirmation) is saved in `gui-setup.toml` with the application, route,
build, desktop session and date, and stops counting after a new login, an update, a
route change or a restart of the input engine or service; the chip's tooltip
then shows when it was last confirmed and what changed. The tooltip, and the
accessible label for screen readers, lead with the current problem and its
action, then list the facts behind the state. Other chips appear only for the Quick Picker,
partial or uncertain output, and a service that must restart after an
update. The ☰ menu holds the remaining actions; the profile switcher appears in
the toolbar once profiles exist.

Diagnostics includes a collapsible **Local compatibility observations**
report. The real-application test asks for the application name and persists
confirmed checks in `gui-setup.toml`; the report marks checks from another
route, session, build, or configuration as needing a retest. Common desktop
applications remain listed as *Not checked* until the user tests them. The
report also shows route-reported password-field and layout capabilities
separately from application results. It stores no snippet trigger or
replacement text and is local evidence, not official certification.

The `Settings` window is the single place for preferences and has two tabs:

- **Appearance** — theme (light/dark), interface language, font scale, and
  color pack. Everything on this tab applies to the running window and is
  persisted the moment it is clicked. Theme, language, and color pack are
  stored in the GUI preferences file; the font scale is stored in the
  expansion configuration, and unlike a snippet edit it does not consume an
  undo step, because the undo history exists to recover snippet content.
- **Typing engine** — the bounded matcher buffer limit (1–4096 characters)
  and the undo chord. These are validated together and written by an explicit
  `Save`, using the same validation, atomic save, undo history, and daemon
  reload path as snippet edits. A rejected value is reported next to the
  fields and on the status line, and the window stays open for correction.

A light/dark toggle also remains in the ☰ menu, next to `Settings`, because
it is the one display preference people flip repeatedly during a day.

The window title names the configuration file being edited and marks unsaved
edits with a leading `•`, so a second editor opened on a different file is
not mistaken for the first. A status line is pinned along the bottom of the
window: it reports the outcome of the last action — colored by outcome rather
than by matching words in the sentence, so translated messages are classified
correctly — and shows the full path of the open configuration on the right.
`Save changes` and `Delete` sit in their own bar pinned below the editor, so
the primary action stays reachable with a long replacement open.

Keyboard shortcuts: `Ctrl+S` saves the selected snippet, `Ctrl+N` creates one,
`Ctrl+F` focuses the search field, `Up`/`Down` move through the snippet list
when no text field has focus, and `Esc` closes the topmost open dialog.
The editor accelerators are suppressed while a dialog is open. The first `Esc`
in the import dialog discards a loaded preview rather than the dialog itself,
so a library that took a moment to load is not lost to a stray keystroke.

The `Diagnostics` window reports daemon control-socket connectivity and the
currently discoverable input/output backends, including permission and
Wayland-session hints. When IBus is installed it also lists the IBus route
checks (the same as `wayexpand ibus status`), with a copyable fix for each
failed link, and what the engine saw in recently focused fields (counts and
verdicts only, never text). When a Wayland session is active, its refresh action
also performs non-mutating input-method-v2 and wlroots virtual-keyboard
protocol probes. It never opens a libei portal consent prompt from passive
diagnostics. The active-route assessment summarizes capture availability,
replacement guarantees, compositor/device permission state, and whether exact
focus identity is visible. Recent content-free expansion traces include
organization/command policy blocks, command failures, and evdev safety-gate
blocks, and show whether the output backend acknowledged insertion or where it
refused/stopped. An acknowledgement does not prove that the target application
displayed the text; unmatched typing and typed or inserted content are never
recorded. Use the editor's Matcher preview to explain a test input.
Above those traces, *Why didn't my trigger expand?* gives the plain answer
for the keyboard service, from its last two minutes, with what to do: the
same reasoning as `wayexpand why`.

If the active route is restricted to configured terminal applications, the
Diagnostics window calls that out explicitly: browser, editor, and other
desktop fields are not covered by that route. When organization policy allows
copying, use Quick Picker to copy and paste there; otherwise follow the approved
input-method setup or ask your administrator. The GUI does not silently
broaden keyboard capture.

`Import Espanso` accepts a YAML match file or an Espanso root/match directory,
validates it, and previews fully migrated snippets, semantic warnings, and
unsupported matches. It converts supported date, echo, choice, random, nested
match, cursor, and basic text/choice form syntax. Shell/script and clipboard
variables remain unsupported so import cannot grant execution or clipboard
access implicitly. Unmapped fields and top-level options are listed before
applying. The default merge action adds new triggers, ignores identical
duplicates, and keeps the current snippet on trigger conflicts; an explicit
replace action remains available. The current TOML is preserved in the bounded
undo history, and the daemon is asked to reload only after the new file is
durably saved.

It requires a Wayland-capable desktop session for window creation, but does
not require the global input-method backend to edit configuration.

## Color Packs in WayExpand GUI

WayExpand features a sophisticated color pack system with multiple themes including retro PC styles with authentic phosphor colors.

**Tip:** For enhanced authenticity with retro themes, see the [Retro fonts](#retro-fonts-for-wayexpand-themes) section below.

## Available Color Packs

### 🔵 Default
Modern minimalist design with a professional, contemporary aesthetic.
- **Dark mode**: Cool blues on dark backgrounds
- **Light mode**: Professional blues on light backgrounds
- Perfect for modern workflows and all-day use

### 🟢 Classic Green
VT220 terminal emulation style with authentic phosphor green glow.
- **Single color mode**: Bright green (RGB 0, 200, 0) on pure black
- Based on vintage CRT terminal phosphor chemistry
- Includes darker green accents and highlights
- Evokes nostalgia of 1980s-90s mainframe terminals

### 🟠 Classic Amber
Vintage Apple/Commodore amber monochrome monitor aesthetic.
- **Single color mode**: Warm amber (RGB 255, 191, 0) on black
- Inspired by classic 8-bit computer era displays
- Warm, eye-friendly color palette
- Historically accurate to 1970s-80s computer screens

### ⚪ Classic White
Monochrome white-on-black classic terminal style.
- **Single color mode**: Light gray on pure black
- Simple, high-contrast design
- Reminiscent of early digital displays
- Timeless and minimal aesthetic

### ⚡ Retro 80s Neon
Vibrant neon aesthetic inspired by 1980s cyberpunk design.
- **Dark mode**: Hot magenta, cyan-green, and bright yellow on dark purple-blue
- **Light mode**: Softer neon pastels
- Inspired by neon signs and retro synthwave aesthetics
- Energetic and fun for creative work

### ⚫ High Contrast
Maximum contrast for accessibility and clarity.
- **Dark mode**: Pure white on pure black
- **Light mode**: Pure black on white
- Highest possible visual distinction
- Recommended for users with visual sensitivity

### 🔷 Terminal Blue
IBM 3270-inspired mainframe styling with bright blue and cyan accents on deep
navy surfaces.

### 🟦 Commodore 64
1982 home-computer styling with a deep blue background and warm orange accents.

## Using Color Packs

### Switching in the GUI

1. Open `wayexpand-gui`
2. Click **Settings** in the toolbar and stay on the **Appearance** tab
3. Select a card showing the pack's live accent swatch and description
4. The colors update instantly and the preference is saved to the GUI
   preferences file

The selected color pack is loaded on subsequent launches. GUI display
preferences are stored separately from the expansion configuration, so a
preferences-file problem does not prevent editing expansions.

## Color Pack Features

All color packs include proper handling of:

- ✅ Status indicators (enabled/disabled snippets)
- ✅ Semantic colors (success, warning, danger)
- ✅ Text contrast (maintains WCAG compliance where possible)
- ✅ Hover states and interactive feedback
- ✅ Dark and light mode variants (except monochrome packs)

### Monochrome Packs

The **Classic Green**, **Classic Amber**, and **Classic White** packs are designed as authentic monochrome displays:

- Single accent color throughout the interface
- Muted secondary colors for distinction
- Complementary warning/danger colors for visibility
- Historical accuracy to original display technology

These packs ignore dark/light mode toggles and maintain their authentic appearance.

## Technical Details

### Implementation

Color packs are defined in `crates/gui/src/colorpack.rs`:

```rust
pub enum ColorPack {
    Default,
    ClassicGreen,
    ClassicAmber,
    ClassicWhite,
    Retro80sNeon,
    HighContrast,
    TerminalBlue,
    Commodore64,
}
```

Each pack provides a `ColorScheme` with these properties:

```rust
pub struct ColorScheme {
    pub accent: Color32,           // Primary brand color
    pub accent_weak: Color32,      // Muted accent
    pub accent_text: Color32,      // Text on accent
    pub success: Color32,          // Green feedback
    pub warning: Color32,          // Yellow/orange warnings
    pub danger: Color32,           // Red errors
    pub muted: Color32,            // Secondary text
    pub border: Color32,           // UI borders
    pub surface: Color32,          // Panel backgrounds
    pub surface_hover: Color32,    // Hover states
    pub background: Color32,       // Main background
    pub extreme_bg: Color32,       // Code/monospace area
}
```

### Adding New Color Packs

To add a new color pack:

1. Add a variant to the `ColorPack` enum
2. Implement the pack in `ColorScheme` (add a `fn new_pack_name()` method)
3. Add the pack to the `all()` method
4. No dialog change is needed: the Appearance tab renders every pack
   returned by `all()`

Example:

```rust
impl ColorScheme {
    fn solarized_dark() -> Self {
        Self {
            accent: Color32::from_rgb(0x26, 0x8B, 0xD2), // Solarized blue
            // ... other colors
        }
    }
}
```

## Color Authenticity

### Classic Green
The bright green (RGB 0, 200, 0) is based on the standard P4 phosphor used in VT220 terminals:
- CIE 1931 coordinates: x=0.29, y=0.60
- Perceived as "bright green" with slight yellow-green tint
- Caused less eye strain than pure green (0, 255, 0)
- Widely used in 1980s-90s mainframe environments

### Classic Amber
The warm amber (RGB 255, 191, 0) matches vintage monochrome displays:
- Used in Apple IIc, Commodore 64 amber monitors
- Warmer than "orange" but cooler than "gold"
- Required less power than bright white displays
- Historically easier on the eyes for extended viewing

## Accessibility Notes

- **High Contrast**, **Default**, and monochrome packs: Their semantic
  foreground colors are tested at WCAG AA (4.5:1) against every light/dark
  surface used by the GUI.
- The **Retro 80s Neon** pack follows the same executable contrast checks.
- Alpha-tinted status pills choose black or white text at runtime after
  compositing their background, so their small labels are also kept at AA
  contrast. This does not certify arbitrary user-authored colors or content.
- The native eframe build enables AccessKit. Custom snippet rows expose a
  selectable button and a separately named checkbox for their enabled state;
  category/theme choices expose radio-button semantics. The snippet toggle's
  hit target is at least 28 logical pixels, and the window can shrink to
  640×460 logical pixels.
- Headless tests inspect the generated AccessKit tree and render the GUI at
  narrow and standard widths in English and German. This is not a substitute
  for testing with Orca. A live Orca check on KDE could not complete in the
  current session because AT-SPI returned `Unknown object
  '/org/a11y/atspi/cache'`; do not treat Linux screen-reader support as
  release-certified until a working Orca session verifies keyboard navigation,
  control names/states, and the first-run flow.
- Release accessibility gate: complete the Orca check on one certified
  distro/desktop combination, including keyboard-only navigation, dialogs,
  error announcements, focus restoration, the picker, first-run setup, and
  200% scaling. Passing headless AccessKit tests alone is insufficient.
- A new library opens a guided first-run flow with three clear outcomes:
  snippets are ready, Quick Picker can copy snippets for manual paste when
  policy allows, and automatic expansion is either ready for a real-app test
  or needs attention.
  The guide covers installation, the active backend and replacement assurance,
  a harmless test snippet, and checking insertion in a real text field. Backend
  probes and user-reported success are not certification. A failure offers a
  next repair step and links to diagnostics; the flow can be reopened from
  **☰ menu → Getting started**.
- The editor's matcher preview tests the local draft and library only. It does
  not exercise keyboard capture, focus tracking, or desktop insertion. Form
  snippets containing `{{field:...}}` require verified replacement and a
  stable target identity. The IBus route binds a form to its unique IBus input
  context and checks the surrounding text before replacement; its delete and
  commit operations are still non-atomic and the route is not production
  certified. Best-effort evdev/libei routes refuse to open forms. If IBus is
  unavailable, remove the field marker for a static expansion.

### Manual Orca verification

In a Wayland desktop with Orca and AT-SPI functioning, enable the screen reader,
then launch `wayexpand-gui` and verify that the library rows, enabled checkboxes,
search field/options, editor controls, and dialogs are announced with useful
names and states. Navigate without a pointer, create the first-run test snippet,
and confirm the sample expansion in a normal text field. Never use a password
field for this test. Also verify both English and German and the largest font
scale.

## Release visual verification

The first-run screenshot below is a current development-build capture; it
documents the guide's layout but is not release visual verification. The
editor screenshot remains archived. Each release should capture the release
build and run the headless GUI rendering tests in English and German at
standard, narrow, and 200% scale, then attach the results to the release.

## Future Enhancements

Potential color packs for future releases:

- [ ] **Solarized** (dark and light variants)
- [ ] **Dracula** — Popular dark theme
- [ ] **Nord** — Arctic color scheme
- [ ] **Gruvbox** — Warm retro theme
- [ ] **One Dark** — Atom editor colors
- [ ] **Custom user themes** — User-defined color configurations
- [ ] **Time-based auto-switching** — Dark at night, light during day

## Screenshots

The first-run screen and the editor with the Matcher preview, both in the
Terminal Blue color pack. `scripts/gui-screenshot.sh` renders the same
screens from a debug build inside a private headless KWin. The sample library
is [`images/screenshot-library.toml`](images/screenshot-library.toml), with
CyberDuctTape as the example organization:

```sh
export WAYEXPAND_GUI_SCREENSHOT_PACK=terminal_blue
: > /tmp/wayexpand-first-run.toml && chmod 600 /tmp/wayexpand-first-run.toml
WAYEXPAND_GUI_SCREENSHOT_ONBOARDING=1 WAYEXPAND_GUI_SCREENSHOT_INSTALLED=1 \
    scripts/gui-screenshot.sh /tmp/wayexpand-first-run.toml \
    docs/images/wayexpand-first-run.png 1180x780
WAYEXPAND_GUI_SCREENSHOT_DAEMON=1 WAYEXPAND_GUI_SCREENSHOT_VIEW=preview \
    scripts/gui-screenshot.sh docs/images/screenshot-library.toml \
    docs/images/wayexpand-editor-try-it-live.png 1180x780
WAYEXPAND_GUI_SCREENSHOT_DAEMON=1 WAYEXPAND_GUI_SCREENSHOT_PICKER=1 \
    scripts/gui-screenshot.sh docs/images/screenshot-library.toml \
    docs/images/wayexpand-quick-insert-picker.png 1180x780
scripts/make-social-preview.sh
```

![WayExpand's first-run guide: Quick Picker is ready for copy and paste, safe automatic expansion is unavailable in this session, and the example snippet is ready](images/wayexpand-first-run.png)

![WayExpand's editor with the Matcher preview expanding a support reply](images/wayexpand-editor-try-it-live.png)

The Appearance tab of the current Settings window previews each of the eight
color packs with a live swatch.

## Retro Fonts for WayExpand Themes

The retro color themes (Classic Green, Classic Amber, Classic White, Terminal Blue, Commodore 64) benefit greatly from authentic period-appropriate fonts. While WayExpand uses system fonts by default, this guide shows how to install and use retro fonts to enhance theme authenticity.

## Recommended Fonts by Theme

### Classic Green (VT220 Terminal)
**Best match:** Courier New, Courier, or Courier 10 Pitch (monospace)
- CRT-era terminals used fixed-width fonts exclusively
- Install: Usually pre-installed; fallback to system default monospace
- Alt option: Liberation Mono (similar to Courier)

### Classic Amber (Vintage Monitor)
**Best match:** Courier New, Courier, or OCR-A
- Amber displays were common on 1980s word processors and terminals
- Install: Courier New is standard; OCR-A available from Google Fonts
- Alt option: IBM Courier (if available)

### Classic White (Monochrome Monitor)
**Best match:** Courier New or Courier
- White monochrome displays paired with Courier-style fonts
- Install: Usually pre-installed
- Alt option: Courier Prime (available from Google Fonts)

### Terminal Blue (IBM 3270 Mainframe)
**Best match:** IBM Courier, Courier New, or monospace
- IBM 3270 terminals used Courier-like fonts
- Install: Courier New; IBM Courier from Google Fonts
- Alt option: Courier Prime or Liberation Mono

### Commodore 64 (1982 Home Computer)
**Best match:** Courier, or C64 Truetype fonts
- C64 used a unique bitmap font, but Courier approximates the era
- Install: Courier New
- Alt option: "c64_pro" or "commodore64" fonts (from independent font sites)
- Modern: PragmaticaC64 (available on GitHub)

## Installing System Fonts (Linux)

### Ubuntu/Debian
```bash
# Courier (usually pre-installed, but ensure it's available)
sudo apt install fonts-liberation    # For Liberation Mono
sudo apt install fonts-noto-mono     # For Noto Mono
sudo apt install fonts-dejavu        # For DejaVu Sans Mono

# OCR-A for Amber theme (if desired)
sudo apt install fonts-ocraext
```

### Fedora/RHEL/CentOS
```bash
sudo dnf install liberation-fonts
sudo dnf install google-noto-mono-fonts
```

### Arch/Manjaro
```bash
pacman -S ttf-liberation
pacman -S noto-fonts-mono
```

### openSUSE
```bash
sudo zypper install liberation-fonts
sudo zypper install google-noto-mono-fonts
```

## Using Fonts with WayExpand

**Current limitation:** WayExpand uses your system's default monospace and proportional fonts. Per-theme font selection is not implemented in the current release.

**To use retro fonts with WayExpand:**

1. **KDE Plasma (Recommended):**
   - Settings → Appearance → Fonts
   - Change "Fixed width font" to Courier New or Liberation Mono
   - This affects WayExpand and all other applications

2. **GNOME (via gsettings):**
   ```bash
   gsettings set org.gnome.desktop.interface monospace-font-name "Courier New 10"
   # or
   gsettings set org.gnome.desktop.interface monospace-font-name "Liberation Mono 10"
   ```

3. **Manual (via fontconfig):**
   Edit `~/.config/fontconfig/fonts.conf` to set preferred monospace font globally

**Note:** Font changes apply system-wide, not just to WayExpand

## Font Pairing Recommendations

| Theme | Font | Fallback | Style |
|-------|------|----------|-------|
| **Default** | System Proportional | Sans-serif | Modern |
| **Classic Green** | Courier New | Liberation Mono | Monospace (CRT) |
| **Classic Amber** | Courier New | Liberation Mono | Monospace (Amber) |
| **Classic White** | Courier New | Liberation Mono | Monospace (Monochrome) |
| **Terminal Blue** | IBM Courier | Courier New | Monospace (Mainframe) |
| **Commodore 64** | C64 Truetype | Courier New | Bitmap-inspired |
| **Retro 80s Neon** | System Monospace | Courier | Monospace (Modern retro) |
| **High Contrast** | System Monospace | Courier | Monospace (Accessibility) |

## Font Installation Priority

For best visual accuracy, install fonts in this order:
1. **Liberation Mono** or **Courier** (essential for all retro themes)
2. **Google Noto Mono** (high-quality fallback)
3. **IBM Courier** or **Courier Prime** (theme-specific, optional)
4. **OCR-A** (Amber theme only, optional)

## Future: Per-Theme Fonts

Per-theme font support requires egui custom font loading and remains future work:

**Planned features:**
- Font selector in Settings panel
- Per-theme font configuration (e.g., Courier for Terminal Blue, Proportional for Default)
- Font preview in theme selector
- Automatic font detection (warn if selected font isn't installed)
- Custom .ttf/.otf font file support

**Technical note:** egui doesn't support per-theme FontFamily selection natively; a future implementation would need custom font loading.

## Linux Font Resources

- **Google Fonts:** https://fonts.google.com/ (Courier Prime, IBM Courier, open-source)
- **Noto Project:** https://fonts.google.com/noto (High-quality open-source fonts)
- **Liberation Fonts:** https://github.com/liberationfonts/ (Metric-compatible with MS fonts)
- **FontAwesome & community fonts via AUR** (Arch users): `yay -S courier-prime-fonts`

## Technical Notes

egui (the UI framework WayExpand uses) supports three font families:
- `Proportional` - Standard UI font (usually sans-serif)
- `Monospace` - Fixed-width font for code
- `Monospace` for code but Proportional for UI (current)

Future work may expand this to allow:
- Theme-specific font family selection
- Custom font loading from .ttf/.otf files
- Font fallback chains

## Accessibility Note

When using retro fonts, ensure adequate color contrast is maintained. WayExpand's
built-in High Contrast color pack improves color separation; it does not select
a different font. This document is not a substitute for a formal WCAG audit.

## Language Support in WayExpand

WayExpand GUI now supports multiple languages with automatic detection and manual selection.

## Supported Languages

- **English** (en) — Default
- **Deutsch** (de) — German
- **Bahasa Indonesia** (id) — Indonesian

## Using Different Languages

### GUI Language Selector

The easiest way to switch languages is to use the GUI:

1. Open `wayexpand-gui`
2. Click **Settings** in the toolbar and stay on the **Appearance** tab
3. Select your preferred language
4. The UI updates immediately, including the status line and dialogs

### Environment Variable

Set the `LANG` environment variable to choose the default language:

```bash
# Use German
export LANG=de_DE.UTF-8
wayexpand-gui

# Use English (default)
export LANG=en_US.UTF-8
wayexpand-gui

# Use Indonesian
export LANG=id_ID.UTF-8
wayexpand-gui
```

Or set it permanently in your shell configuration:

```bash
# ~/.bashrc or ~/.zshrc
export LANG=de_DE.UTF-8
```

## Architecture

### Translation System

Translated strings live in `crates/gui/locales/en.toml`, `de.toml` and
`id.toml`. Each key is the name of a `Strings` method (sections only group
keys for readers), and `crates/gui/build.rs` generates one method per key at
compile time:

- A string whose placeholders are all names, such as
  `"{count} snippets in {app}"`, becomes a method that takes those values in
  the order English first uses them and returns the filled `String`
  (`strings.key(count, app)`). Translations may put named placeholders in any
  order.
- Any other string becomes a `&'static str` method. Strings with unnamed
  `{}` or numbered `{0}` placeholders are filled in order with `lang::fill`,
  so their translations must keep that order.

The build fails if a language is missing a key, has an extra one, or uses
different placeholders than English, so a translation can never silently fall
back or drop a value. Strings chosen by other values (for example by
next-step problem) or assembled from several parts still live in
`crates/gui/src/lang/*.rs`.

The language type is in `crates/gui/src/lang.rs`:

```rust
pub enum Language {
    English,
    German,
    Indonesian,
}

pub struct Strings {
    lang: Language,
}
```

### Adding New Languages

To add a new language (e.g., French):

1. Add the language variant to the `Language` enum:
```rust
pub enum Language {
    English,
    German,
    French,
}
```

2. Update `Language::from_env()` to detect it:
```rust
pub fn from_env() -> Self {
    std::env::var("LANG")
        .ok()
        .and_then(|lang| {
            if lang.starts_with("fr") {
                Some(Language::French)
            } else if lang.starts_with("de") {
                Some(Language::German)
            } else {
                None
            }
        })
        .unwrap_or(Language::English)
}
```

3. Add `crates/gui/locales/fr.toml` with every key from `en.toml`, add it to
   `LANGUAGES` in `crates/gui/build.rs`, and add a `Language::French` arm to
   each function remaining in `crates/gui/src/lang/*.rs`. The build lists any
   key the new file lacks:
```toml
[status]
ready = "Prêt"
```

4. Update the language selector dialog in `main.rs`:
```rust
if ui.selectable_label(self.language == Language::French, "Français").clicked() {
    self.language = Language::French;
    self.strings.set_language(Language::French);
}
```

## Translation Coverage

### Implemented

The following UI elements are translated through the `Strings` catalog:

- ✅ Toolbar (title, buttons, search placeholder)
- ✅ Sidebar (snippets list, empty states, filters)
- ✅ Editor (form labels, descriptions, tooltips)
- ✅ Dialogs (diagnostics, settings, import, language selector)
- ✅ Status messages (success, error, action confirmations)
- ✅ Core buttons and labels used by the editor, dialogs, and status messages

### Not Yet Translated

- Hardcoded error messages from the core library (intentionally in English for debugging)
- System messages from Wayland protocol probes
- Daemon status output (from the backend daemons)
- A small number of presentation labels that are currently shared across
  languages, including color-pack names, font-size choices, and template
  variable names

These are intentionally left in English as they contain technical diagnostic information.

## German README

A comprehensive German README is available at `README.de.md`.

To link from other documentation:

```markdown
- English: [README.md](../README.md)
- Deutsch: [README.de.md](../README.de.md)
```

## Testing

To test language switching:

1. Build the GUI:
```bash
cargo build -p wayexpand-gui --release
```

2. Run with English:
```bash
LANG=en_US.UTF-8 ./target/release/wayexpand-gui
```

3. Run with German (via environment):
```bash
LANG=de_DE.UTF-8 ./target/release/wayexpand-gui
```

4. Run and switch in-app:
```bash
./target/release/wayexpand-gui
# Click Language in the toolbar to switch languages
```

## Future Enhancements

- [ ] Add more languages (French, Spanish, Japanese, etc.)
- [ ] Support for right-to-left languages (Arabic, Hebrew)
- [ ] Community translation crowdsourcing
- [ ] Translation memory for consistency

## Contributing Translations

Want to add your language? Please:

1. Open an issue or discussion on GitHub
2. Translate all strings in the `Strings` struct
3. Test with the GUI
4. Submit a PR with the changes

Thank you for helping make WayExpand accessible in your language!

## GUI Performance Analysis & Optimization Roadmap

## Overview

This document analyzes known performance bottlenecks in the WayExpand GUI
and tracks fixes for them.

---

## Resolved

### Explicit command previews no longer freeze the GUI

The command preview action executes in a background worker and reports
`Running…` while it waits. Managed actions are labelled **Run through broker**
and use the configured broker policy. Direct programs are labelled **Run in
service sandbox** when a systemd user manager is available, and then run in a
transient unit with the daemon's sandbox directives; otherwise they are
labelled **Run locally (advanced)** and run with GUI-process privileges. All
use the bounded timeout, and results are
associated with the draft that started them, so output from an older draft is
not displayed after the editor changes.

### "Use current app" Always Picked WayExpand

**Symptom:** the button added WayExpand's own app ID, whatever window the
user had used before. It took the first focus report from a freshly started
KWin tracker, and that is the window focused when the button is clicked:
the editor itself. A new tracker has no history of earlier windows.

**Fix:** after the click the editor waits up to 15 seconds for the user to
click a window of the target app ("Now click a window of the app…"). It
skips WayExpand's own windows (editor, picker, form) and the desktop, and
reports a timeout if no other app is clicked. See
`dialogs::wait_for_other_app`.

### "Use current app" Button Could Freeze the GUI Indefinitely

**Original symptom:** clicking "Use current app" in the Snippet Editor made
the GUI unresponsive, expected to last 1-2 seconds (KWin script
registration delay).

**Actual severity turned out to be worse than documented here:** the
button handler called `KwinWindowTracker::new()` synchronously on the UI
thread, and while the *window-wait* step inside it was bounded to 5
seconds, the D-Bus connection and KWin script registration steps before
that had **no bound at all**. A session bus or KWin left in a bad state
(observed in practice after a prior daemon instance was forcibly killed)
could hang that call indefinitely, freezing the entire window with no way
to recover short of killing the process.

**Fix:** the whole detection (connection, script load, window-wait) now
runs on a background thread; the UI polls a channel each frame, shows a
spinner while waiting, and offers a Cancel button that stops waiting on
the thread (without joining or killing it — it's simply abandoned if it
never answers). See `GuiApp::app_detection` in `crates/gui/src/main.rs`.

The daemon's `KwinWindowTracker::probe()` had the identical unbounded-hang
shape, called synchronously in `main()` before the event loop starts;
fixed the same way (bounded to 3 seconds on a detached thread) after it
caused a real production outage — a hung probe meant the daemon never
processed a single keystroke, with no log output explaining why.

---

## Other Known Issues

None currently tracked. If a new performance bottleneck is found, add it
here with a symptom, root cause, and severity before fixing it, so the fix
can be verified against a concrete description.
