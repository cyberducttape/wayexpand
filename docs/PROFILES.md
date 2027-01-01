# Local profiles and application defaults

Profiles are independent, validated snippet libraries stored under the
configuration directory's `profiles/` directory. They work offline and do not
require a hosted account.

```sh
wayexpand profile create personal
wayexpand profile create work
wayexpand profile list
wayexpand profile switch work
```

`switch` activates a profile as the primary configuration. The current active
library is checkpointed back to its profile before switching. If no profile is
active, the library belongs to no profile; it is saved first as a new profile
named `unsaved-<time>` (unless a profile already holds exactly the same
content), so its only copy is never replaced.

The checkpoint replaces the profile's file in `profiles/`. wayexpand records
what that file held when it last wrote or activated it
(`profiles/.checkpoint-base`). If something else changed the file since (a
sync tool, a second editor), that version is kept first as a new profile
named `<profile>-edited-<time>`, and `switch` or `create` says so; nothing
is merged, so compare the two and copy across what you want. If that copy
cannot be saved, nothing is changed. A profile activated by an older release
has no record, so an outside edit to its file is not recognised until it is
activated again.

The profiles directory belongs to one library: the one whose profiles they are.
`profiles/active` records that library's file name (the name beside
`profiles/`, not a link's target, so a symlinked library that an editor
replaces keeps its profiles) along with the active profile. Another library
beside it (`wayexpand --config other.toml profile ...`) never changes these
profiles, their assignments or the active profile, and the running service
serves that library alone, without profiles; `profile list` with it says
whose they are. Keep each library in its own directory if you use more than
one. A directory that records no owner (set up by an older release, which
records only a profile name) is bound by the next profile change of a library
alone in its directory. If another snippet library (a `.toml` file with
snippets or hotkeys) is beside it, whose the profiles are cannot be told:
profile changes are refused until you say which library they belong to with
`wayexpand profile claim` run with it, and the service meanwhile serves them as
the older release did.

`wayexpand profile claim` gives the profiles to the library it runs with: one
that records no owner, or one whose owner's file is gone (you renamed or
deleted that library). A live owner is never displaced. The active profile
stays active only if the library holds exactly that profile's saved content;
otherwise none is active, and the next switch saves the library as a profile
first. An interrupted switch goes with the profiles and is settled from the
library's content, or dropped with `--no-active` (which also replaces an
unreadable `profiles/active`); nothing is written over a profile. Claiming
profiles the library already owns changes nothing.

`profile list` marks a profile `[valid]` only when `switch` would accept it:
with the installation settings of the primary library and the snippet layers
served on top of it (installed packs, organization snippets, `snippets.d`). A
profile that is fine on its own but defines a trigger one of those layers
also defines is listed as `[invalid: conflicts with the other snippet
layers]`. When the primary library (or the organization policy) cannot
be read, a profile is listed as `[unknown: …]` with the reason, never as
valid. The active profile is judged by the primary library, which is its live
copy; its file in `profiles/` is only the last checkpoint. A switch lets
through a failure the current library already has, so such a failure is not
counted against any one profile: if the served library does not load, `list`
says so once, in a `note:` line, naming the profiles listed as valid whose
switch would load (or that none would).
`list` never writes anything.

A switch writes two files: the primary library, then `profiles/active`. It
records its intent in `profiles/switch-journal` first, so a switch cut short
(a crash or power loss between the two) is settled by the next profile
change: if the primary library is still the old one the switch is undone, if
it is already the new one the switch is finished. If the library was edited
after the interruption, which profile those edits belong to cannot be told;
nothing is written until you say so with `wayexpand profile recover <name>`
(one of the two sides of that switch, `--no-active` standing for no profile),
which changes only the marker. While the library still holds one side's
content unchanged, `recover` accepts only that profile. When a profile that
may own the library is gone, the library may be its only copy: `recover` then
accepts only that profile and saves the library as it, never replacing
anything at its path (move a link or other file there aside first). An
activation that reports an error is treated the same way unless the library
is verifiably the old one. The record belongs to the library that owns the
profiles; if that library was renamed or deleted, `profile claim` (above)
hands it over with them. An unreadable record is discarded only with
`wayexpand profile recover <name> --discard-unreadable-record`. `profile
list` reports an interrupted switch and changes nothing.

Each profile must be a regular file owned by you in the `profiles` directory.
A profile that is a symbolic link (to a library elsewhere) or another kind of
file is refused everywhere: `profile switch`, `assign-app`, `recover` and the
checkpoint never read or write through it, `profile list` shows it as
invalid, and the daemon and IBus engine do not serve it, so the applications
assigned to it pause until it is replaced by a copy of the library. Hard links
are not refused. The primary library itself may still be a symbolic link.

### Which settings a profile controls

A profile is a snippet library. Its snippets and its library settings are its
own: `max_buffer_chars`, `undo_chord`, `template_env`, `allow_clipboard`,
`clipboard_mode` and `disabled_groups`.

The other settings describe the installation rather than a library: how keys
are captured and output (`libei_token_persistence`, `fcitx5_direct_commit`,
`raw_capture_apps`, `raw_capture_fallback_enabled`), which applications are
terminals and how text reaches them (`terminal_apps`, `terminal_paste*`,
`ibus_terminal_preedit`, `keystroke_max_chars`, `ibus_commit_max_chars`), the
`compatibility_mode`, and preferences (`font_scale`, `usage_stats`,
`refusal_notifications`). `wayexpand setup` writes them to the primary
library, and they always come from there:

- an application assigned to a profile is served with the primary library's
  values, whatever the profile file says, and the profile follows when they
  change;
- `profile switch` replaces them in the activated text with the primary's
  values (a key the primary leaves unset is removed), so switching to a
  profile written before a setup does not undo it.

So assigning Konsole to a profile created before IBus terminal support was set
up keeps that support, and a profile cannot lower the compatibility mode or
widen raw capture.

## Application defaults

Use an exact desktop application ID to select a profile automatically:

```sh
wayexpand profile assign-app org.kde.konsole work
wayexpand profile unassign-app org.kde.konsole
wayexpand profile list
```

Switch profiles from the profile selector in the main GUI toolbar. The toolbar
label follows the profile currently loaded by the daemon, so an
application-selected profile is visible without opening the menu. The menu
also lists current assignments and lets you add or remove them. Manual profile
selection continues to target the base profile; an exact application
assignment takes effect again when that application is focused.

The daemon uses the focused window's application ID. Assignments are exact and
case-insensitive; wildcard patterns and window titles are not used. When no
assignment matches, WayExpand returns to the base configuration. The mapping
is saved in `profiles/applications.toml` with private file permissions.

When focus changes to an assigned application, matching pauses while its
profile is loaded and validated. If loading fails, matching remains paused
rather than silently using another application's snippets. Correct the profile
or assignment, then run `wayexpand reload` (or restart the daemon) to retry.

If `profiles/applications.toml` itself is rejected, the commands that change
it cannot load it either. `wayexpand profile reset-assignments` recovers
without loading it: for a file or directory with the wrong owner or
permissions it prints the exact `chmod`/`chown` to run and moves nothing; a
file that is invalid, too large or not a regular file is moved aside to
`applications.toml.broken-<time>` beside it (after confirmation, or with
`--yes`), leaving no assignments. Nothing is deleted, so the old assignments
can be copied back by hand. If the moved file holds snippets or hotkeys (an
older release let `profile create applications` write a library there), the
command says so and names where to copy it to keep it as a profile.

An older release could also leave `profiles/active` naming `applications`.
Every profile command now repairs that marker under the profiles directory
lock: the current library, which that profile served, is left unchanged, no
profile is marked active, and no command ever writes the current library
back to `applications.toml`. `reset-assignments` repairs it too, including
after an earlier recovery that moved the file aside but was interrupted
before the marker was fixed.

A daemon that starts while the assignment file cannot be read keeps running
with matching paused in every application, rather than refusing to start or
serving an application the wrong library; `wayexpand health` and `wayexpand
status` say so (`matching_available=false` with
`matching_unavailable_reason=profile_assignments_unavailable`, unless the
user's pause or a configuration failure explains more). After the file is
repaired, a reload resumes matching. When `reset-assignments` moves a file
aside for the default configuration it requests that reload itself; after a
permission repair (the `chmod`/`chown` it prints), a manual fix, or when
WayExpand runs with a custom configuration, run `wayexpand reload` yourself,
with the same `WAYEXPAND_CONFIG` and `WAYEXPAND_SOCKET` as the daemon that
serves that configuration so the reload reaches the right service. A file that breaks after
a successful start keeps the last valid assignments, as the IBus engine
does.
The GUI shows the runtime-selected profile and distinguishes an in-progress
load from a completed validation failure.

Application IDs vary by compositor and application packaging. The assignment
matches the ID reported by the active window tracker. While any assignment
exists and the focused application cannot be identified (no window tracker,
or a window the tracker does not name), matching pauses: an assigned
application must never be served the base library by mistake. With no
assignments, an unidentified application uses the base library as before.

## IBus

The IBus engine applies the same assignments, per input field. Each field
serves the profile assigned to the application that owns it, identified by
the desktop's authenticated window tracking at focus and rechecked on every
key; two applications open side by side each keep their own library. An
assigned profile is loaded with the same shared `snippets.d` layers and
organization policy as the base library, off the typing path, and is
reloaded when its file, the assignment file or a layer changes. A profile
that fails to load pauses matching only in its applications' fields. A
rejected assignment file keeps the last valid assignments; if none was ever
valid, every field pauses until it is fixed.

`wayexpand ibus status` reports this as the `application-profiles` check
(`WX-IBUS-PROFILES-001` when it fails, which `wayexpand doctor` counts as a
route problem), and
the engine's status file records, per recent field, the profile it served or
why matching paused (`paused-unknown-application`,
`paused-profile-unavailable`). Application IDs are not recorded there. The
profile name of each recent field is also shown by `wayexpand ibus status
--json` and `wayexpand doctor --json`; to share diagnostics, use the redacted
support report (`wayexpand support-bundle`, or **Diagnostics → Export
support report**), which leaves profile names out.
