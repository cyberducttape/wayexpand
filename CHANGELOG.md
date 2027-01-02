# Changelog

All notable changes to WayExpand are documented here.

## [Unreleased]

- Fix: several ways an expansion could erase or misplace nearby text:
  - When the character that completed one trigger was a trigger itself
    (`brb` followed by `~`), both were replaced on the same key. If the
    first moved the cursor with `{{cursor}}`, ran a command or went through
    IBus, the second landed in the wrong place. One key now gives one
    replacement; the second trigger expands on the next key, and stays as
    typed after a replacement that moved the cursor.
  - With IBus, when a replacement was refused the trigger stayed in the text,
    but a word-boundary trigger typed straight after it still expanded, in
    the middle of a word. The same happened after a refused form result, and
    after Enter and Backspace with `ibus_preedit_without_surrounding`.
  - On the input-method route, deleting a selection with Backspace right
    after a trigger could expand the trigger, because the deletion was taken
    for the end of the word. It now ends the trigger.
  - The Delete key was read as typed text on the input-method and evdev
    routes. On the input-method route the application received a control
    character instead of the key. On evdev, Delete pressed right after a
    trigger made the replacement erase one character too many.
  - On the libei route, `{{cursor}}` was not placed after text inserted
    through Fcitx5 when several keyboard layouts were configured and the
    compositor did not report the active one.
  - After a word-boundary snippet with `{{cursor}}`, the delimiter typed
    after the trigger still counted as the text before the cursor, so
    typing on could complete a trigger that was not there.
  - When an expansion was refused or its command did not finish, the trigger
    was put back after its delimiter. The next delimiter could then match it
    again and erase one character too few, and another word-boundary trigger
    typed right after it did not expand.
  - Inserting a snippet with the picker or `wayexpand insert` in the middle
    of a typed trigger did not break the trigger, so finishing it erased the
    end of the inserted text.
  - Keys typed while a replacement waited for the trigger key's release were
    not remembered as the text before the cursor, so the next trigger could
    match without them and erase the wrong characters.
  - When one key typed several characters (a Compose sequence), a trigger in
    the middle of them was replaced although it no longer ended the text.
    Only a trigger at the end is replaced now.
  - A command that finished after its trigger had been typed again settled
    the new trigger instead of its own.
  - If the success of one replacement was reported twice, the second report
    could clear a newer, partly typed trigger, replace the newer undo record
    and count the use again. Each match is now settled once.
  - After Enter or Tab and then Backspace, the cursor is behind the earlier
    text again, but a word-boundary trigger typed there still expanded, even
    in the middle of a word. It now waits for a space or punctuation first.
  - On the evdev route, Enter or Tab pressed right after a trigger was
    erased and typed again with the replacement, although a terminal had
    already run the line or the focus had moved. The expansion is now
    dropped and the text stays as typed.
  - A key pressed on the evdev route just as the trigger key was released
    could still be down when the replacement was typed, which could lose or
    change characters. Output now waits for every key to be up, within the
    same 400 ms limit as before.
- Fix: in the GUI's matcher preview, deleting an emoji, a flag or an
  accented letter stored as two characters could make the matcher forget the
  start of a trigger, or treat the middle of a word as its start.
- Fix: `max_replacement_size` and the administrator's limit now apply to the
  text that is inserted. With `propagate_case`, upper-casing can lengthen
  some letters, and such text could exceed the limit.
- Fix: with `propagate_case`, `{{cursor}}` ended up one place off when
  upper-casing changed the length of the text (`ß` becomes `SS`), and
  snippets that open a form ignored the setting. The form's preview now
  shows the casing that is inserted.
- Fix: `d` and `w` offsets in local and named time zones (`{{local_date+1d}}`,
  `{{date+90d@Europe/Berlin}}`) were 24-hour steps, so around midnight a
  date across a daylight saving change could be one day off. They are now
  calendar days at the same clock time; `h` and `m` stay elapsed time. A
  clock time that is shown twice as clocks go back means the first, and one
  that is skipped as they go forward moves on by what was skipped.
- Fix: a snippet ending in `{{cursor}}` was refused on routes that cannot move
  the cursor even if the character typed after the trigger joined the one
  before the cursor, so that no move was needed.
- Fix: the GUI's matcher preview placed the cursor inside emoji made of
  several characters, and after the delimiter when `{{cursor}}` was last.
- Fix: while an interrupted profile switch needed `wayexpand profile
  recover`, or another library owned the profiles directory, the GUI still
  offered Switch, Create and the app assignments, which then failed, and
  `profile list` said the next change would settle the switch even when it
  would refuse. `profile list --json` now reports `changes` (`ready`,
  `settles_first`, `recover_required`, `not_owner` or `unknown`), judged without
  changing anything, its note says which applies, and the GUI disables
  profile changes while they would refuse, and after a listing that failed
  or could not be read (WX-1231G-03). If the profiles, the library or the
  snippet layers change while `list` reads them, every row is reported
  `unknown` with a note to list again, in the text output and the JSON,
  instead of a mix of states judged against different versions.
- Fix: on X11, a snippet with more than eight different characters that the
  keyboard layout lacks (CJK text, for example) could arrive with a wrong
  character, without an error, when the application stalled for over 250 ms:
  the keycode borrowed for an early character had already been given to a
  later one. A borrowed keycode now keeps its character for 1 second after
  its last use. Such a snippet pauses for up to 1 second each time the
  borrowed keycodes run out. The daemon waits for it as long as typing makes
  progress and gives up 5 seconds after that stops; text that would need more
  than a minute of such pauses is refused before the trigger is erased.
  Stopping the daemon within a second of typing such characters can
  take up to 1 second.
- Fix: pasting several lines into the terminal editor (`wayexpand-ui`) saved
  the first line and ran the rest as commands, so a pasted `dd` deleted a
  snippet. Pasted text now only ever goes into the open input.
- Fix: editing a snippet with `E` in the terminal editor saved the line break
  that vi and nano end a file with, so the snippet pressed Enter after its
  text. That line break is now removed unless the snippet already had one.
- Fix: in the snippet form, Enter inserted the snippet even while picking from
  an open choice list or calendar (with the old value) or with Cancel focused.
  Enter now picks or cancels there, and Escape closes an open list first.
- Fix: `wayexpand sync` said "pulled remote changes" (`"pulled": true` with
  `--json`) even when the remote had nothing new.
- Fix: `wayexpand backup`, `restore` and `import --add` failed with "Too many
  levels of symbolic links" when `expansions.toml` is a symlink, as dotfile
  managers make it. They now copy the file it points to.
- Fix: a profile, library or snippet layer whose permissions were repaired
  (`chmod 600`) right after they were broken could stay refused until its next
  edit, on systems whose filesystem clock is coarse. The change was noticed
  only through the file's change time, which the two steps then share. The
  mode and owner are now compared too. The test for this also failed on
  Launchpad's builders, which stopped the daily Ubuntu packages.
- Fix: an AutoKey phrase that presses keys (`user<tab>pass<enter>`) was
  reported as imported but typed those names as text. Such phrases are now
  left out with the reason. Phrases AutoKey pastes keep such text. The import
  summary also counted each phrase left out twice under "need review".
- An Espanso import that fails now names the match or the file to fix. It
  gave numbers of converted snippets ("expansions 1 and 2"), a random ID, or
  a line number without saying which file of a directory it was in.
- `wayexpand status`, `reload`, `stop` and `insert` now say when the background service
  is not running and what to do next, instead of only the socket error, and
  point to `wayexpand ibus status` when the IBus engine runs without it. The
  exit code is unchanged.
- Fix: with Git's `log.showSignature` set, `wayexpand sync` refused to push
  signed commits, naming the signature text as a file outside the library.
  With `log.showRoot=false`, a first push did not check the first commit's
  files. Sync's checks no longer depend on those settings.
- Fix: a profile switch (or `profile create`) replaced the outgoing
  profile's saved file with the current library even if a sync tool or a
  second editor had changed that file since it was activated, losing that
  edit. wayexpand now records what it last wrote or activated there, and
  keeps a version changed by something else as a new profile
  `<profile>-edited-<time>` before replacing it; if that copy cannot be
  saved, nothing is changed. A loader adding snippet IDs to the file is not
  taken for an edit (WX-1231G-02).
- Fix: `wayexpand profile list` (and the GUI's profile menu) could offer a
  profile as valid that `profile switch` then refused, because it checked
  the profile only with `snippets.d`. It now applies the switch's own checks,
  including installed packs and organization snippets, and names a conflict
  with those layers (WX-1230E-08). `list` and `switch` now share one check
  (member rule, carried installation settings, library validation, layers);
  `assign-app` uses it too. An unreadable primary library or organization
  policy lists profiles as `unknown` instead of `valid`, and the active
  profile is judged by its live copy (WX-1230F-06).
- Fix: a profile file replaced by a link to another library was written
  through when switching away from it, overwriting the library it pointed
  at. Profile libraries must now be regular files of the user in the
  profiles directory; `profile switch`, `assign-app` and the checkpoint
  refuse a link without touching its target, and `profile list` shows such
  a profile as invalid. The GUI now shows the warnings a successful profile
  command reports (for example a reload the daemon did not confirm) instead
  of a plain success (WX-1230E-09). The daemon and the IBus engine apply the
  same rule when they load a profile: a profile replaced by a symbolic link
  (or swapped for one while it is read) is refused and its applications
  pause, where it was previously served through the link. Hard links are
  not refused (WX-1230F-07).
- Fix: the GUI's profile warnings (a reload the daemon did not confirm) and
  the advice about an interrupted switch were replaced by the next status
  message within moments. They are now shown beside the profile controls
  until a later result resolves them, and the first profile row is no
  longer lost when it is not the active one (WX-1230F-05).
- Fix: a profile switch interrupted between replacing the primary library and
  updating `profiles/active` (a crash or power loss) left the marker naming
  the old profile while the library was the new one; the next switch then
  checkpointed the new library over the old profile, destroying its only
  copy. A switch now records its intent durably first, and the next profile
  change finishes or undoes it from the library's content; if the library
  was edited since, nothing is written until `wayexpand profile recover
  <name>` (or `--no-active`) says which profile it belongs to (WX-1230E-03).
  An activation error keeps the record unless the library is verifiably
  unchanged, the record is bound to its library, and recovery names only a
  real profile file (WX-1230F-02, WX-1230F-04).
- Fix: profiles were shared by every library in a directory, and which
  library the live profile belonged to was inferred from its name alone: a
  second library (`--config other.toml`) beside the first checkpointed its
  own snippets over the first's active profile. The profiles directory now
  records its owner library's file name in `profiles/active`; another
  library never changes those profiles, the active profile or the
  assignments, and the service serves it alone, without profiles. An
  unbound directory (an older release's name-only marker) is bound only by
  a library alone in its directory; beside another snippet library profile
  changes are refused (the service serves it as before) until
  `wayexpand profile claim` says whose it is. `claim` never displaces a
  live owner, and keeps the active profile only when the library holds
  exactly its saved content (WX-1231G-01).
- Fix: `profile assign-app` accepted a profile that a switch would accept
  because it fails no worse than the current library; an application
  assigned to it was paused. Assignment now requires that the profile
  loads with the other snippet layers (WX-1231G-03).
- Fix: the GUI read the human `profile list`, where a note holding a path
  with ` -> ` could add rows; it now reads `wayexpand profile list --json`
  (schema 1). A profile change waits until a save is settled, and a reload
  asked for while another is pending now runs after it. The interrupted-
  switch advice names a custom library in its `recover` command
  (WX-1231G-06).
- Fix: a switch with no active profile replaced the library, its only copy,
  without saving it. It is now saved first as a profile `unsaved-<time>`
  (WX-1231G-02).
- Fix: an IBus engine started with neither `WAYEXPAND_SOCKET` nor
  `XDG_RUNTIME_DIR` had no pause state to follow and expanded through
  `wayexpand pause`; it now stays paused and logs why. While this route's
  engine runs without a usable status, a recorded pause is reported as
  pending (`wayexpand health` no longer says ready). With nothing running,
  `wayexpand resume` now records the resume, so an earlier pause does not
  hold the next start paused; `pause` still records nothing then
  (WX-1231G-07).
- Fix: `wayexpand pause` could report success without waiting for a running
  IBus engine that follows the same pause, when the two environments spelled
  the route differently (for example an engine started with only
  `XDG_RUNTIME_DIR` and a client given the default socket in
  `WAYEXPAND_SOCKET`, or a trailing slash). Engines are now matched by the
  pause state file and status directory they resolve to; an engine for
  another socket in the same session is reported instead of being taken for
  "no engine"; and an empty `WAYEXPAND_SOCKET` counts as unset in the daemon
  and every client alike (WX-1230E-02). `wayexpand status` and `wayexpand
  health` on the IBus route take the pause only from the one engine serving
  the route, and say so when several engines run instead of reporting
  "paused everywhere" from one of them (WX-1230E-10).
- Fix: a broker request cut short right after its JSON body (the client's
  deadline passed before the terminator) could still be run by a broker
  from an earlier release, which runs a complete body at end of input,
  while the client reported that the action did not start. The body's
  closing brace now goes out with the terminator in one write, so a
  request cut short is never valid JSON for any broker. The size limit is
  checked before the request is buffered (WX-1231G-08).
- Fix: a snippet form opened before a pause could still insert after a
  resume once focus returned to its window, and, while paused, could still
  send its named action to the broker once the form was submitted. Form
  work now carries a form authorization that a pause revokes, separate from
  the keyboard generation that a form's own window legitimately changes; the
  action is refused at the moment it would start and the result before any
  output. An action that had already started before the pause is not undone;
  only its output is discarded (WX-1230E-01). The admission point is the
  broker request written while the form gate is held, which pause and input
  also take; that write is now bounded to 250 ms instead of the command's
  timeout, so a broker that stops reading delays a pause by at most that and
  the action fails (WX-1230F-08). A pause does not close a form dialog that
  is already open; submitting it afterwards is refused.
- Fix: the IBus engine could join another ibus-daemon of the session than
  the one that launched it (an inherited `IBUS_ADDRESS` or the address file
  naming a second daemon), where it looked ready but received no keys. It
  now connects to its launcher's own bus, escaping the address as D-Bus
  requires, and refuses to serve a bus that is known to belong to another
  process than its launcher, with a message saying to run `wayexpand ibus
  restart` (WX-1230-06, WX-1230E-04, WX-1230F-09). An engine started by
  hand, or whose bus process cannot be identified, connects as before.

- Fix: `wayexpand pause` did not stop expansion on the IBus route. There the
  daemon is only a control service and the IBus engine, a separate process,
  matches triggers, so the pause stayed in the daemon. The pause is now a
  private state file in the runtime directory that the daemon and the IBus
  engine both obey; the engine applies it to every field, keeps held terminal
  preedit intact, drops pending command results, publishes the pause it
  applied in its status, and an application-profile change no longer clears
  it. Each pause and resume is its own operation, confirmed only by the
  daemon's reactor and the running engine applying that very operation, never
  by another request's acknowledgement or by a missing engine status; a key
  or command result admitted after the pause changed is refused, and the
  pause is confirmed only after an edit already under way has finished
  (WX-1229D-01, WX-1230-02 to -05). A pause recorded while the service was
  not running is repeated through a service that started meanwhile, and is
  reported as unconfirmed if that service does not apply it; the TUI no
  longer lets a status sample taken before a pause overwrite it
  (WX-1230B-02, WX-1230B-06). Each pause or resume request has one deadline
  inside the client's timeout; a request that cannot get its turn in time is
  refused as busy and never recorded later (WX-1230B-07).
- The IBus engine checks, just before matching each key, that the profile
  generation and the primary configuration (with the installation's safety
  settings) it was routed with are still the published ones; a key that
  raced a reload is routed again instead of being matched against a
  superseded library (WX-1230B-01).
- `wayexpand setup --check` tells a route that was set up before but is not
  active now (a stopped service, another input source selected) or that
  waits for a logout from one never set up, using enabled services, the
  registered IBus engine and the logout continuation rather than only the
  running service. With IBus as the route, `wayexpand debug` reports a
  refused replacement consent and the engine's unreadable profile
  assignments as errors. `wayexpand status` explains an organization-policy
  refusal and shows a library still loading as loading, not as a rejected
  edit; the bare `wayexpand` line asks the running service even without the
  default configuration and, on the IBus route, does not present the
  service's pause as the engine's. `wayexpand why -- '-sig'` checks a trigger
  that starts with a dash; a trigger check has no `--json` form, and the
  help says the check shows the trigger given (WX-1229D-10..12).
- First setup and troubleshooting are simpler:
  - `wayexpand debug` no longer reports "the active capture route cannot
    currently match text" on the IBus route, where the running service
    captures no typing by design.
  - `wayexpand status` at a terminal says in a few lines whether WayExpand
    is expanding and, if not, why; scripts and `--raw` keep the full report.
  - A bare `wayexpand` at a terminal starts with one line saying where you
    stand (not set up, not running, paused, not expanding, or running) and
    the command to run next.
  - `wayexpand why ';sig'` checks the trigger in the same run, instead of a
    second `wayexpand explain` command.
  - `wayexpand setup --check` says "Not set up yet" and sends a first-time
    user to `wayexpand setup --apply` rather than to one of its repair
    steps, and says "Set up and running" once it is.
- A `wayexpand setup` run finishing a GNOME setup paused for logout lists,
  in its plan, every choice recorded before the logout that it does not
  repeat (a raw-keyboard fallback recorded by an earlier release, which is
  not repeated because app-scoped evdev beside IBus is currently
  unavailable; a changed compatibility mode; an updated build) instead of
  finishing silently with a different plan. Showing that plan reads the
  configuration without migrating it.
- Profiles (WX-1229D-02..07, 14): `profile reset-assignments` inspects the
  moved-aside file through one non-blocking, no-follow descriptor with a
  size limit (a FIFO, symlink or oversized file no longer blocks or misleads
  recovery) and also recognizes a hotkeys-only library. The `profiles/active`
  marker is read the same way; one naming the now-reserved `applications`
  no longer breaks every profile command: it is repaired under the profiles
  directory lock, including after an interrupted recovery, and no command
  writes the current library back to `applications.toml`. `profile create`
  saves the current library into the previously active profile first, and
  switching to the active profile no longer discards edits made since it was
  activated. Installation settings carried into an inline `settings = {...}`
  table keep the profile valid TOML. While a profile is served the daemon
  also watches the primary library, so its installation settings reach the
  profile without `wayexpand reload`, and the IBus engine pauses an assigned
  application rather than serve a profile built for an older primary. Status
  reports `matching_available=false` with reason
  `profile_assignments_unavailable` while the assignment file is unreadable,
  and `wayexpand why`, health, setup and the GUI explain it.
- The IBus engine reloads only the application profiles that changed;
  with 100 assigned profiles an edit to one now takes about 12 ms instead of
  rebuilding all of them (about 1.2 s).
- Application profiles no longer override installation settings. Capture
  and output routing, terminal handling (`ibus_terminal_preedit`,
  `terminal_apps`, `terminal_paste*`), `compatibility_mode` and front-end
  preferences always come from the primary library, both while an assigned
  application is served and after `profile switch`; a profile keeps its
  snippets and library settings. Previously, assigning Konsole to a profile
  written before IBus terminal support was set up turned that support off
  for Konsole. See docs/PROFILES.md.
- New opt-in setting `ibus_preedit_without_surrounding` (off by default): the
  IBus engine holds a possible trigger as preedit in ordinary, non-sensitive
  fields whose surrounding text is missing or unreliable, such as some
  browser fields, and deletes no client text. A trigger typed over a known
  selection is committed unchanged, never replaced (WX-1230E-05). A
  replacement with line breaks or tabs needs
  `terminal_paste_allow_multiline_typing` in this mode too, because a
  terminal that is not recognised as one looks like an ordinary field. A snippet
  form whose helper returns before its field has focus again now waits for
  that field and its text instead of being dropped, and only that wait (not
  a busy or reloading context) uses up the form's two seconds (WX-1230E-06).
- IBus readiness counts a terminal using IBus terminal preedit as a
  replacement context, though terminals share no surrounding text, so
  `wayexpand ibus status` no longer fails such a terminal; a terminal whose
  latest preedit replacement was refused still does not pass, matching
  `wayexpand why`, and browsers stay fail-closed. Actual insertion remains
  unverified.
- `wayexpand ibus status` names the application profile each recent field
  served, or why profile selection paused it, and `--json` (also in doctor
  and the support bundle) includes the engine's profile state: counts,
  publication generation, and whether every field pauses because the
  assignment file is unavailable or the profile files keep changing.
  A field the primary library served says so, while status from an engine
  without profile support names no library; `wayexpand ibus watch` notices
  an engine restart instead of comparing the new engine's fields with the old one's.
  The GUI's IBus diagnostics show the same profile or pause for each field,
  including paused fields that have not counted a key.
- Security: zbus is updated to 5.19.2 and 6.11.0 and zvariant to 5.15.2
  (RUSTSEC-2026-0740, RUSTSEC-2026-0741: a single D-Bus message could cut a
  program off from the bus, exhaust its memory, or panic it). The
  RUSTSEC-2026-0724 exception is dropped from deny.toml now that the
  advisory's patched ranges (`^5.19.1` and `>= 6.9.0`) cover both zbus
  versions in use.
- An edit to an application profile of the default library is checked
  against the shared snippet layers, as the default library is; it was
  checked alone although the daemon and the IBus engine serve profiles with
  those layers, so a save could make the profile fail to load and pause its
  applications.
- Finishing a GNOME IBus setup after the required logout keeps the
  `--terminals` choice made before it; the finishing run (the GUI's Finish
  setup or a bare `wayexpand setup`) used to drop it.
- A failed IBus setup no longer restarts a terminal-scoped evdev service
  without its scope while IBus stays selected, when the scope file could
  not be restored.
- The daemon no longer refuses to start when the application profile
  assignment file cannot be read. It pauses matching in every application,
  keeps its control socket and status available, reports
  `profile_assignments_unavailable` (status schema 49) and a
  `WX-IBUS-PROFILES-001` health finding, and resumes after the file is
  repaired and reloaded.
- The profile name `applications` is reserved: `profiles/applications.toml`
  holds the application assignments, and `profile create applications`
  could overwrite it with a snippet library. `profile list` no longer shows
  the assignment file, and `profile reset-assignments` keeps a library an
  older version wrote there and says how to restore it as a profile.
- Profile operations (create, switch, remove, assign-app, unassign-app,
  reset-assignments, from the CLI or the GUI) run one at a time, so an
  application can no longer be assigned to a profile that another command
  is removing, and two creates or switches can no longer interleave.
- `wayexpand profile reset-assignments` recovers from a profile assignment
  file the other profile commands cannot load: it names the permission
  repair, or moves an unusable file aside (kept, never deleted) after
  confirmation. Errors about that file and `WX-IBUS-PROFILES-001` now point
  to it instead of to commands that fail for the same reason.
- The IBus engine publishes application profiles only from a build whose
  sources (the assignment file, each profile, the snippet layers) did not
  change while it ran; if they keep changing, every field pauses and the
  `application-profiles` check says so, instead of serving a possibly
  mismatched profile. Each publication has a generation, and an asynchronous
  expansion is emitted only after its context has adopted the latest one,
  so a command snippet that finishes after its application was moved to
  another profile is discarded.
- `wayexpand setup --backend ibus` hands expansion to IBus with one owner at
  every point: it stops and verifies competing WayExpand capture services
  before it selects IBus or turns on terminal preedit (previously the evdev
  service kept running, and could expand beside IBus, until its stop prompt
  was answered). The fallback, its terminal scope and terminal preedit are
  changed only after that, so a setup paused for a GNOME logout changes none
  of them. Rollback deactivates IBus and restores those settings before it
  restarts a stopped service, and leaves a capture service stopped (and says
  so) if the previous input method could not be selected again.
- A legacy configuration whose snippet IDs would push it past the size limit
  is no longer rewritten into a file WayExpand cannot load; it is left
  unchanged and served with the same IDs a later migration would write.
- The legacy snippet ID migration writes the same IDs that read-only loads
  already use, so a picker or editor opened before the daemon activates a
  library keeps finding its snippets afterwards.
- The IBus engine clears a cached profile-assignment failure after a repair
  that changes no file, such as `chmod 700` on the profiles directory.
- A failed `application-profiles` check reports `WX-IBUS-PROFILES-001`, so
  `wayexpand doctor` no longer calls an IBus route working while assigned
  applications cannot expand.
- `wayexpand setup --backend ibus --terminals` now does what it says: it turns
  on terminal expansion through IBus (`ibus_terminal_preedit`) and fills an
  empty `terminal_apps`. The option reached setup as off, so it changed
  nothing.
- IBus no longer treats a `raw_capture_apps` application (a browser, say) as
  a terminal when the raw-capture fallback is on, which moved it to terminal
  preedit and lost its surrounding-text matching.
- The IBus engine reloads an application profile after a permission repair
  (`chmod 600`) or an edit to a symlinked profile's target, picks up an
  assignment edit made while it was loading, and retries a build whose files
  kept changing instead of keeping it as current.
- The `application-profiles` check reports failed profiles even when the
  assignment file was also rejected, and never repeats application IDs from
  an invalid assignment file.
- The `daemon-identity` check ignores IBus address files of other machines
  (a synced home directory), reports a stale address even when another
  display's address is current, and no longer warns about an engine started
  by hand.
- `wayexpand profile assign-app` names an insecure lock file as the problem
  instead of blaming the assignment file.
- Pack snippets without an `id` get the same ID on every load, so their usage
  statistics survive daemon reloads.
- Opening the snippet picker no longer writes migrated snippet IDs into the
  library.
- A hotkey or `undo_chord` written as `Ctrl++` reports how to write the plus
  key (`Ctrl+plus`) instead of a generic error.
- Hotkeys on unnamed characters outside the Basic Multilingual Plane (`😀`,
  `U1F600`) use the name capture reports (`U0001F600`), so they fire.
- `wayexpand profile assign-app` warns when the running daemon has no window
  tracking: while any assignment exists, an application that cannot be
  identified pauses matching, so such a route would stop expanding in every
  window. On the IBus route it points to `wayexpand ibus status`.
- Every component decides the same way whether a library is served with
  the standard snippet layers (`snippets.d`, organization snippets and
  installed packs): exactly when it is the default library and
  `WAYEXPAND_CONFIG` is unset. The daemon and the IBus engine used to serve
  an explicitly passed path to the default library without its layers,
  while `doctor`, `health` and the GUI inspected it with them, and
  `wayexpand metrics` merged the standard layers into any library, a custom
  path included.
- The IBus engine now applies application profile assignments
  (`wayexpand profile assign-app`): each input field serves the profile
  assigned to its application, using the desktop's authenticated window
  identity, with the same snippet layers and organization policy as the
  base library. Previously an assignment was saved but IBus kept expanding
  from the base library. While assignments exist, a field (or, for the
  daemon, a focus) whose application cannot be identified pauses matching
  instead of using the base library, and a profile that cannot be loaded
  pauses only its applications. `wayexpand ibus status` reports the new
  `application-profiles` check (WX-1229-02).
- The IBus engine now records which ibus-daemon its connection actually
  reaches (`ibus_daemon_pid`, from the socket's peer credentials) and
  which process launched it (`parent_pid`) in its status file, and
  `wayexpand ibus status` reports a new `daemon-identity` check that tells
  competing daemons, stale bus addresses, and an engine connected to a
  daemon other than its launcher apart. GNOME 48 can leave two
  ibus-daemons running after a Shell restart with the address file naming
  the one that does not serve the desktop's input method; the GNOME
  acceptance harness now verifies the engine against the daemon it is
  actually connected to instead of the address file, and logs competing
  daemons explicitly (WX-1229-01). WayExpand never stops IBus processes
  itself.
- Inspecting a library no longer writes to it. `doctor`, `validate`,
  `list`, `search`, `fleet status`, `metrics`, the GUI's compatibility
  summary and fleet status, the picker, and editor/import validation used
  to migrate legacy snippet IDs into `snippets.d` layer files and writable
  installed packs (and `validate`, `list`, `search`, `fleet status` and
  `metrics` also into the primary file), changing their bytes and
  modification times. Layered loads now take an explicit
  `LibraryLoadMode` (`Inspect`, `ValidateCandidate`, `Activate`); only the
  daemon and the IBus engine activate, and only activation persists IDs
  (WX-1229-03).
- Importing snippets next to a pack or `snippets.d` layer that overrides
  one of your snippets by its stable ID and gives it a new trigger now
  skips an imported snippet with that new trigger as a conflict. Before,
  the import missed the clash and the whole import was then refused by the
  final library check. `wayexpand import --add` now uses the same merge as
  the GUI's import screen (WX-1229-04).
- Assigning or unassigning application profiles from two places at once
  (two `wayexpand profile assign-app` runs, or the GUI and the CLI) no
  longer loses one of the changes: updates to
  `profiles/applications.toml` now hold the same private write lock as
  configuration edits, a file replaced by another program during an update
  is reported as a conflict instead of overwritten, the success message is
  printed only after the save, and a failed save no longer leaves a
  temporary file behind (WX-1229-09).
- The GUI's settings no longer show a compatibility mode inherited from
  `snippets.d`, organization layers or packs while you edit a library the
  daemon serves alone (an explicit path or `WAYEXPAND_CONFIG`). The
  inherited value is now resolved for the library being edited, with the
  daemon's own layering rule (WX-1229-08).
- Hotkeys written with literal punctuation or accented keys
  (`Ctrl+Shift+!`, `Ctrl+/`, `Ctrl+ä`) now fire: the key is read as the
  keysym that types it, which is what the keyboard reports. The plus key is
  written `plus`. When a key's two names (its symbol and its unshifted or
  Latin name) are bound to different actions, only the one naming the
  symbol runs, the undo chord included, so one key press can no longer run
  both a hotkey and undo; the daemon logs the shadowed binding.
  `wayexpand validate` notes chords naming unknown keys and Shift
  digit/symbol pairs that share a key on some layouts (`hotkey_notes` in
  `--json`) (WX-1229-06, WX-1229-07).
- Terminals now expand beside IBus with one setup command:
  `wayexpand setup --backend ibus --terminals` turns on
  `ibus_terminal_preedit` and lists the common terminals in `terminal_apps`
  when the list is empty, instead of refusing with
  `WX-IBUS-FALLBACK-OWNERSHIP-001`. IBus stays the only expansion owner: a
  possible trigger is held at the cursor and committed as the replacement,
  so nothing is deleted and no second process has to be coordinated.
  Terminal preedit also covers windows the compositor's tracker identifies
  as one of `terminal_apps`, so Konsole and other terminals that report a
  normal input purpose expand too; an unknown app is not treated as a
  terminal. When setup retires an app-scoped evdev companion that served
  `terminal_apps`, it turns terminal preedit on in the same reversible step,
  so terminals keep working. `--evdev-apps` beside IBus is still refused.
- A hotkey that adds Shift to a digit or punctuation key, such as
  `Ctrl+Shift+1` or `Shift+Tab`, now fires, and so does a hotkey such as
  `Ctrl+C` while a non-Latin layout (Russian, Greek, …) is active, when
  the keymap also has a Latin layout. An `undo_chord` written that way is
  now recognized. Captured keys arrived as their shifted or non-Latin
  symbol (`exclam`, `ISO_Left_Tab`, `Cyrillic_es`), so such a chord passed
  validation but never matched; the old spellings keep working.
- A hotkey naming its key `Return`, `KP_Enter`, `Escape`, `Page_Up` or
  `Page_Down` (or `PageUp`, `PgUp`, `PageDown`, `PgDn`) now fires, and an
  `undo_chord` written that way is now recognized. Captured keys report
  those as `Enter`, `Esc`, `Prior` and `Next`, so such a chord passed
  validation but never matched. A configuration with two hotkeys on one such
  pair (say `Ctrl+Return` and `Ctrl+Enter`) is now rejected as a duplicate;
  see `UPGRADING.md`.
- `wayexpand validate` notes triggers containing letters with combining
  signs in Arabic, Hebrew, Armenian, Indic, Thai, Lao, Tibetan, Myanmar,
  Khmer or Hangul jamo. Pango (GTK) deletes those one code point per
  Backspace while WayExpand erases one whole letter, so part of such a
  trigger can stay in front of the expansion. Documented in
  `SUPPORT_MATRIX.md`.
- `wayexpand profile switch` and `profile assign-app` refuse a profile
  whose triggers clash with an installed pack or organization snippet. The
  daemon merges those layers on top of a profile too, so such a profile
  left it unable to load the library (or, for an assigned application,
  paused matching whenever that application had focus). `assign-app` and
  `profile create` no longer print a clashing trigger in their errors.
- Security: with `require_signed_packs`, a pack is loaded only from the
  directory named after its signed manifest `id`. `allowed_packs` matched
  the directory name, which the signature does not cover, so any pack a
  trusted signer had signed could be copied under an allowed pack's name.
- The GUI's Espanso import merge skips a snippet whose trigger a pack,
  `snippets.d` or an organization layer already defines, as
  `wayexpand import --add` does. Before, one such clash made the save
  refuse the whole import.
- The GUI quick-insert picker and the diagnostics library summary follow
  the daemon's rule for snippet layers. With `WAYEXPAND_CONFIG` set, the
  daemon serves that file alone, but the picker also offered snippets from
  `snippets.d`, installed packs and organization layers.
- `wayexpand doctor`, `health` and `diagnostics` check the library the
  daemon serves, not only the primary file. When a trigger was defined in
  two layers (for example `snippets.d` and an installed pack), the daemon
  could not load the library, yet doctor reported the configuration as
  valid and health blamed an unreachable daemon.
- `wayexpand shortcut` releases its edit lock explicitly. A process
  started while the lock was held could keep it until that process ran
  its program, so the next shortcut change was briefly refused as "in
  progress". This also failed a Launchpad build.
- `wayexpand stats` reports on the library the daemon serves. Snippets
  from `snippets.d`, installed packs and organization layers were counted
  but never shown among the most used or unused snippets, and trigger
  overlap warnings ignored them.
- Terminal paste no longer reports a delivered expansion as "may have
  partially applied" when the terminal reads the clipboard before the
  post-dispatch barrier. A dispatch-window read now counts as the paste
  only when the clipboard manager already declined the offer (it read
  KDE's secret hint, and no text, before the paste key) and no other read
  came first; every other case stays unattributed.
- `wayexpand sync` combines and validates pulled changes in a private
  staging worktree and moves the live library only to an already validated
  commit, with `git reset --keep`, which refuses rather than overwrite an
  edit saved during the sync. A rejected pull no longer hard-resets the
  library, and the check against installed packs and organization snippets
  runs on the staged result (read-only), and still runs when the library
  already had an unrelated error: only a new or different error is refused.
- `wayexpand pack install` checks the library a pack would produce, with the
  staged copy in place of the installed one, before activating it, so a pack
  that breaks the library is never visible to the daemon or IBus engine. If
  a layer changes meanwhile and the check after activation fails, the
  previous version is restored before the rejected copy is deleted, and a
  failed restore, deactivation or directory sync is reported with where each
  copy is and how to recover, instead of being ignored. The check no longer
  writes the configuration (it used a migrating load).
- `wayexpand pack install` (and pack update, rollback and lock sync) now
  checks that the combined library still loads with the new pack, and undoes
  the install if it doesn't, restoring a replaced version. A pack whose
  trigger or hotkey clashed with another layer used to install successfully
  and then stop the daemon from starting.
- `wayexpand explain` (without a running daemon), `test-hotkey` and the
  diagnostics trigger explanation use the library the daemon serves. A
  snippet or hotkey from `snippets.d`, organization snippets or a pack was
  reported as not existing, and a longer pack trigger was said to be cut off
  by a shorter one of yours.
- `wayexpand setup --check`'s terminal matching self-test (without a
  running terminal-only daemon) reads `terminal_apps` from every snippet
  layer. Terminals listed only in `snippets.d` were ignored and the test
  reported "not applicable".
- `wayexpand test`, `preview`, `context render` and the `debug` desktop
  test use the library the daemon serves: the default configuration with
  `snippets.d`, organization snippets and installed packs, plus
  administrator policy. They used to read the primary file alone, so a
  snippet from a layer was reported as missing, or a shorter trigger from
  the primary file was shown as the match instead.
- The GUI's test playground includes the other snippet layers when editing
  the default library, so a pack trigger typed there shows the pack's
  expansion instead of a shorter trigger of yours.
- `wayexpand doctor` (text and `--json`) reports the `fcitx5_direct_commit`
  value the daemon actually uses, resolved across snippet layers. A value set
  in `snippets.d` or the organization layer was reported as off.
- `wayexpand ibus status` (and the doctor's IBus chain) reports the
  `compatibility_mode` the engine actually uses, resolved across snippet
  layers and organization policy. A mode set in `snippets.d` or the
  organization layer was ignored, and the check wrongly failed with "every
  IBus replacement is refused".
- `wayexpand sync` on the default library also checks that pulled changes
  still load together with installed packs and organization snippets, and
  keeps the local library if they don't. A synced trigger that a pack also
  defined used to be applied, and the daemon then failed to load.
- Saving the default library from the GUI, the TUI or a CLI command is
  refused when the edit would stop it loading together with its other layers
  (for example a trigger an installed pack already uses). Such a save used to
  succeed, and the daemon then failed to start.
- `wayexpand import ... --add` into the default library now skips imported
  snippets whose trigger another layer (an installed pack, `snippets.d`, or
  organization snippets) already uses, and reports them as conflicts. They
  used to be added, and the daemon then failed to load the combined library.
- CLI error messages no longer repeat a cause. Errors whose message
  already includes their cause (for example "could not parse Espanso
  YAML: …") printed that cause a second time.
- `wayexpand setup` paths for the evdev, uinput and IBus routes now report
  an invalid configuration through its safe summary with the configuration
  exit code, as other commands do. Before, they printed the raw parse
  error, which quotes the offending line of the file, and exited with 1.
  The GUI's configuration status does the same for layered configuration
  errors.
- `wayexpand import … --add` and `wayexpand setup --verify-unverified` do
  the same. A destination library that did not parse printed its
  offending line, and a merge that failed validation could quote
  template text.
- `wayexpand import … --add` no longer adds an imported snippet that
  includes (`{{snippet:...}}`) a trigger the library already defines
  differently. The library's definition is kept, so the imported snippet
  would have expanded the library's text instead of the text it was
  imported with. It is now counted as a conflict, as is anything that
  includes it. The GUI's import screen had its own copy of the merge with
  the same flaw; both now use one shared merge in `wayexpand-core`.
- The GUI's "Replace current library" import no longer resets settings,
  removes hotkeys, or clears the `[organization]` section. It replaced the
  whole configuration with the import, which carries only defaults for
  those; it now replaces the snippets only, as the dialog describes.
- The layered library is validated with the settings every layer resolves
  to. When the primary configuration was added on top, only its own settings
  were used, so any pack relying on its own `template_env` or
  `allow_clipboard` made the whole library fail to load, even when the user
  had set neither. These permissions still resolve by precedence: a pack
  cannot widen an allow-list or clipboard choice a higher layer made.
- A picker insert that fails with an uncertain outcome (it may have partly
  reached the application) clears the previous expansion's undo record, as
  a typed expansion's failure already did; the undo chord could otherwise
  erase unrelated text. A clean refusal keeps it.
- Applying an output that cannot be undone, such as a `{{cursor}}` snippet
  inserted from the picker or `wayexpand insert`, now clears the previous
  expansion's undo record. With no typed key to invalidate it, the undo
  chord could afterwards erase text around the moved caret.
- Snippets in a switched-off group (`settings.disabled_groups`) are no
  longer offered by the quick-insert picker, inserted by `wayexpand insert`,
  or copied by the picker's clipboard fallback. They already stopped
  expanding when typed and could not be included by other snippets.
- Security: the IBus engine no longer writes the whole configuration file
  to its log when the file does not parse. It returned the error from
  `main`, which prints its debug form, and a TOML parse error carries the
  entire document, so every snippet replacement reached the journal. It
  now prints the error's location only and exits with status 1 (it
  exited 0 before).
- Espanso import no longer fails a whole file over one `random` or
  `choice` variable that WayExpand's templates cannot hold. A `random`
  with a single choice now imports as that text. A `random` with more
  than 32 choices, or a list with an empty value, leaves just that
  snippet out and says why. Before, the import stopped with an error
  about template text the user never wrote.
- Espanso import also leaves out, on their own, matches whose converted
  replacement WayExpand cannot parse (for example `{{{v}}`, which Espanso
  reads as a literal `{` before `{{v}}`), and nested matches that include
  a snippet with a cursor marker. A nested match is now also left out when
  the match it includes was itself left out; before, such a chain failed
  the whole import.
- An Espanso import that is still invalid (for example, snippets that
  include each other in a cycle) reports the problem without quoting
  snippet text, and no longer repeats the same message three times.
  A malformed Espanso YAML file is reported by line and column only;
  before, the error printed the surrounding lines of the file twice.
- AutoKey import reports a phrase it cannot import, and an invalid
  result, by the configuration error's safe summary instead of quoting
  the phrase.
- Stopping the daemon while the remote-desktop portal's consent dialog is
  open at startup now cancels the portal request at once. Before, the
  daemon waited up to 30 s for the portal, so systemd's stop timeout
  killed it and marked the unit failed.
- A panic in the daemon's event loop no longer skips backend teardown.
  Like a fatal error, it now restores X11 spare keycodes and closes the
  portal session (within the shutdown budget) before the panic ends the
  process.
- Clicking a refusal notice's copy action while earlier copies are still
  stopping now shows "Snippet copy rejected: earlier copies are still
  stopping; try again in a moment", as `wayexpand recovery` already
  reports, instead of silently doing nothing.
- The action broker rejects more code-injecting environment names in
  `server_env` and `client_forward_env` unless `allow_dangerous_env` is
  set. The list named `LD_PRELOAD` and `LD_LIBRARY_PATH` but not
  `LD_AUDIT`, which loads code the same way, nor exported shell functions
  (`BASH_FUNC_*`), `SHELLOPTS`, `GCONV_PATH` or the option variables of
  Perl, Node.js, Java and Git. A configuration that forwards one of these
  now fails to load; add `allow_dangerous_env = true` to that action if
  it is intended.
- Broker actions with `deny_devices` or `deny_network` can no longer take a
  descriptor from another process (`pidfd_getfd`, `ptrace`,
  `process_vm_readv`/`process_vm_writev`). Where Yama's `ptrace_scope` is 0,
  an action could otherwise copy a device descriptor or a connected socket
  from a same-user process.
- A broker action with `deny_devices` can no longer receive a file
  descriptor through io_uring. The profile blocked `recvmsg` and
  `recvmmsg`, but io_uring's `IORING_OP_RECVMSG` receives descriptors
  without either, and io_uring was blocked only by `deny_network`.
- Sandboxed broker actions can reach local Unix sockets again on recent
  kernels. On a kernel whose Landlock mediates connections to named Unix
  sockets (Landlock ABI 9 and later), the sandbox handled that right but
  granted it nowhere, so every such connection was refused, contrary to
  `deny_network`'s documented local `AF_UNIX` access. A read path now also
  allows connecting to sockets beneath it; sockets elsewhere stay refused.
- `wayexpand profile switch` no longer loses an edit saved while it runs.
  It read the library, saved that copy into the outgoing profile, then
  wrote the selected profile over the library unconditionally; an edit
  saved in between (by the GUI or an editor) ended up in neither. The
  switch now refuses with a conflict and leaves the edit in place, and its
  rollback after a failure no longer overwrites a newer save.
- Edits in a snippet layer directory created after WayExpand started, or
  one removed and recreated (a package upgrade can do that), are picked up
  immediately again. Such a directory had no filesystem watch, so its edits
  waited for the periodic check: up to 60 s in the daemon (fleet mode),
  until the daemon restarted, and up to 30 s in the IBus engine. One
  example is the user's `snippets.d` after the first `wayexpand sync`
  creates it. Both now notice the directory and watch it. Likewise, when a
  symlinked library is re-pointed into another directory (by a dotfile
  manager, say), the daemon now watches the new directory, not the old one.
  The IBus engine watched only the symlink's own directory, so an edit to
  the real file waited up to 30 s while its watcher read as active; it now
  watches the real file's directory too, following a re-point.

- Security: zbus is updated to 5.19.1 and 6.9.0 for RUSTSEC-2026-0724. Older
  zbus stopped reading from D-Bus when a message carried a header field it
  did not know. On a bus that passes such fields on (dbus-broker, or
  dbus-daemon before 1.13), any peer that could message WayExpand could
  silently cut it off: the IBus engine, the GNOME, KWin and session
  integrations, and the libei portal connection would stop answering
  without exiting.
- GNOME rollback no longer removes the WayExpand input source when setup
  cannot tell whether it added it (a failed write that may still have
  landed). It switches away from WayExpand, leaves the inactive source
  installed, and says how to remove it by hand, so it never removes a
  source someone else added.
- Retrying a snippet-recovery copy while earlier copies are still stopping
  is refused, with "try again in a moment", once four earlier sessions of
  that text have not ended, or once 24 copy sessions in all have not ended
  (stalled sessions of evicted items count too). Every session stays
  tracked for exposure, so a stalled clipboard can no longer make the
  retained list grow without bound or drop one from tracking.
- CI runs every desktop integration lane when `Cargo.toml`, `Cargo.lock` or
  `rust-toolchain.toml` changes, and the concurrency lanes when a window tracker or the X11
  backend changes.
- The evdev route follows Caps Lock and Num Lock changes it did not see as
  key presses: a toggle lost when the kernel dropped events, or a lock the
  compositor set itself. It read the keyboard LEDs only once, so such a
  change made it match the wrong case until the next layout change. It now
  takes the lock from the latest LED the compositor wrote, as an absolute
  state, before the next key press. The comparison waits half a second after
  a lock key that state tracked itself, because that key's LED update may
  still be coming, and it catches up afterwards. Keyboards with their own
  layout state (Sway) wait for their own lock keys only, each lock waits
  on its own, an LED write from before a newer lock key is discarded, and
  key repeats are reconciled like presses. A Caps Lock or
  Num Lock LED that the keymap uses for something else, such as the layout
  group with `grp_led:caps`, is ignored.
- Saving the snippet library can no longer delete an editor's save. When
  an editor saved during a WayExpand save, WayExpand swapped the editor's
  version back, and if yet another save raced that swap it swapped again
  and deleted the version left over; a newer editor save could be lost that
  way. WayExpand now swaps back at most once, deletes only its own file, and
  keeps any other displaced version as `expansions.toml.conflict-*` beside
  the configuration, naming it in the error and saying whether this save
  was applied. A daemon reload whose legacy-ID migration races an editor
  retries on the newer file a few times before reporting the conflict. On
  filesystems without rename-exchange, an editor that rewrote the file in
  place after WayExpand checked it was still overwritten; the live file is
  now set aside and the new one hard-linked in, so neither kind of edit is
  lost, and such filesystems without hard links refuse the save instead.
  The error says when a kept file's permissions could not be restricted or
  the directory could not be synced, and never moves a kept file that is
  not a regular file owned by you.
- `wayexpand why` and the GUI's next step now share one diagnosis of the
  latest IBus field, so they no longer disagree. Before, for a terminal
  whose terminal support state was unknown, or a field of unknown type,
  whose latest input matched no trigger, `wayexpand why` pointed at the
  trigger while the GUI pointed at the field.
- Saving the snippet library no longer overwrites an editor's save that
  lands at the same moment. WayExpand rechecked the file before replacing
  it, but an editor that saved between that check and the replacement
  lost its save; under load the gap was milliseconds. The daemon hits this
  without any GUI involved: on reload it writes IDs into snippets that lack
  them, so saving such a library quickly in an editor could put an older
  version back. The replacement is now swapped in atomically and checked
  afterwards, and an edit that landed in between is restored. This was
  also the cause of the intermittent configuration reload test failure.
- The daemon's configuration watcher now reports `partial` (in
  `wayexpand status`, `doctor` and `doctor --json`) when it runs but could
  not watch every configuration directory, such as a symlinked library's
  real directory or a fleet layer directory with the inotify watch limit
  reached, and tries again every 30 seconds until a watcher covers all of
  them. Before, it reported `active` and never retried, so edits there
  waited for the 60-second integrity check for as long as the daemon ran.
- Raw keyboard capture (evdev) now reads Caps Lock and Num Lock from the
  keyboard LEDs when it first sets up a keyboard. Before, a lock already on
  when the daemon started (or a keyboard was plugged in) was unknown to it:
  every letter was read in the wrong case, and since each later toggle
  flipped both views, it stayed inverted for the session. With
  `propagate_case`, typing `;sig` with Caps Lock visibly off could produce
  `SIGNATURE`. Keypad digits with Num Lock on were not recognized either.
  Each lock comes from whichever keyboard has its LED, so a numeric keypad
  supplies Num Lock beside a laptop keyboard without one. A lock whose LED
  could not be read is read again at the next layout change or when a
  keyboard with that LED lit is connected.
- `wayexpand ibus status` no longer loses a context mismatch. Every
  30-second configuration check that found nothing new reset the IBus
  engine's count of contexts using an outdated configuration to zero, so
  the `config-generation` check could pass while a context still ran an
  old configuration. An unchanged check now keeps the count.
- The IBus engine now tries again every 30 seconds to start its
  configuration file watcher when it could not start one. Before, it fell
  back to checking the files every 250 ms until it was restarted, even
  after the cause (such as an exhausted inotify instance limit) went away.
  The retry runs on the engine's configuration thread only, so typing and
  expansions in progress are not affected. When the watcher starts, the
  configuration is checked at once, so an edit saved just before is not
  left waiting another 30 seconds. A snippet layer directory that could not
  be watched is also retried every 30 seconds; before, it was left to the
  30-second check for good. `wayexpand ibus status` reports
  `config_watcher` (`active`, `partial` while a layer directory is not
  watched, or `polling`) and prints a line when it is not `active`.
- A configuration file watcher that could not be started is now tried
  again every 30 seconds. Before, a temporary failure (such as an
  exhausted inotify instance limit) left the daemon picking up edits only
  through its 60-second integrity poll until it was restarted. Whenever a
  watcher attaches, after a recovery or after switching snippet libraries,
  the daemon rescans at once, so an edit saved before it attached is not
  left for the poll. `wayexpand status` reports `config_watcher` (`active`,
  `polling`, or `starting` while a switched library's watcher is
  installed), and `wayexpand doctor` says so while it is `polling`,
  without marking the machine unhealthy.
- Terminal diagnostics no longer blame terminal support for an older
  refusal. Turning `ibus_terminal_preedit` on while a terminal kept focus
  left the earlier refusal (recorded with the option off) on the field, so
  `wayexpand why` and the GUI reported `terminal_replacement_refused`, as if
  terminal support had failed. A change in a field's terminal state now
  clears its previous key outcome, and an earlier expansion in the same
  field no longer stands in for it (that fallback is kept only for status
  written by older engines), so turning terminal support off after an
  expansion is reported too. And with terminal support off, a trigger
  that did not match no longer sends you to check the snippet: no trigger
  can be replaced in a terminal until the option is on, so both `wayexpand
  why` and the GUI say that first. With it on, a non-matching trigger still
  gets trigger guidance, now in the GUI too.
- End-to-end test integrity:
  - The compositor test runners now also reject a session that recorded no
    planned scenarios. Before, results plus a completion marker were enough
    to pass when the plan was missing or empty.
  - `E2E_REQUIRE_VTE=1` makes `scripts/test-gnome-e2e.sh` fail unless its
    VTE terminal checks ran and passed: expansion through GTK's IBus module
    and through its Wayland module, and a new check that the terminal gets
    the trigger unchanged when terminal preedit is off. Without it, those
    checks are still skipped when GTK 4 VTE introspection data is missing.
    The standalone `WX_GNOME_E2E_ONLY=vte-probe` mode applies the same rule
    and exits nonzero on any failure. Terminal bytes are compared exactly,
    so a stray trailing newline fails. The preedit-off case waits for the
    IBus engine to report the new configuration generation in every
    context, runs once, and requires that the engine saw the typed keys.
  - The KWin `terminal-paste-shortcut` scenario failed intermittently in CI
    (Konsole received `^V`). It now confirms its preconditions instead of
    sleeping: Konsole's recorder is running, the clipboard holds the seeded
    text (read over ext-data-control, which does not take focus), and a
    plain key reaches the terminal before the shortcut is sent. A failure
    reports the received bytes and the clipboard's types.
  - `scripts/test-e2e-scenario-results.sh` checks that every scenario a
    session script, suite list or CI runner command names has a
    `scenario_*` function, so a deleted scenario fails there instead of
    only as "unknown scenario" in one compositor's run.
  - Strict VTE mode requires every planned repetition by its exact name;
    one passing round no longer stands in for the others.
  - A zero `WX_GNOME_VTE_PROBE_ROUNDS` or `E2E_SPARE_RESTARTS` is rejected
    instead of passing without running the cases it counts.
  - The GNOME suite restarts ibus-daemon while a VTE terminal holds part of
    a trigger, through GTK's IBus module and GNOME's own input method, and
    requires exactly the typed text afterwards: the held prefix is kept,
    nothing expands, and typing continues through a new engine process.
- X11 layout verification now also checks the X server's key types. Before
  typing, WayExpand compared the server's symbols and modifier maps with the
  layout it compiles from `_XKB_RULES_NAMES`, but not which modifiers select
  each level. Two keymaps can hold the same symbols and still differ there,
  so the injector could type a different character than it planned. The
  check now works out, from the server's key types, the keysym each key
  produces in the active group. It does this for every combination the
  injector types with (none, Shift, Level3/AltGr, Shift+Level3), with Caps
  Lock both off and on. Without Caps Lock it requires the same result as
  the compiled layout. Differences on keys that type no character are still
  ignored. A difference that appears only with Caps Lock does not reject the
  layout: the X server and libxkbcommon assign some keys different automatic
  types. French AltGr+s, for example, gives `ß` in libxkbcommon and `ẞ` on
  the X server under Caps Lock. While Caps Lock is on, XTEST output avoids
  those keystrokes and types the characters through a spare keycode instead.
  Each layout group is verified and cached on its own, so switching between
  layouts never reuses another group's result. Modifier maps now look up
  virtual modifiers through the server's compact table; they used to index
  it by modifier bit, which rejected valid keymaps with sparse virtual
  modifiers. A new check against a real X server verifies both groups of
  `us,de`, `de,us` and `fr,us`.

- **X11 output typed lowercase letters in upper case under Caps Lock in two
  cases.** On a key whose type does not consume Caps Lock (French `é 2`),
  applications upper-case the symbol, so `é` arrived as `É`; and a letter
  typed through a spare keycode came out in upper case for the same reason.
  The injector now plans keys with the Caps Lock transformation applied, and
  under Caps Lock maps a spare for a lowercase letter as a lower/upper pair
  typed with Shift. The X11 end-to-end harness now types the shared layout
  texts on `de`, `fr`, `us(intl)`, `us(altgr-intl)` and `ru`, `ẞ` and French
  ligatures, French text with Caps Lock on, and eight switches between the
  groups of `us,de`. Its stand-in application now decodes keys as an
  XKB-aware client does (group, AltGr level and Caps Lock from the server's
  XKB map); it used to read group 2 as AltGr and ignore Caps Lock.
  XTEST output also stops, before the next character, when Caps Lock
  changes during an expansion: its keystrokes were planned for the earlier
  state. The injector reads Caps Lock changes from XKB state events it
  already received, so no character costs an extra round trip to the X
  server.
- Terminal expansion on the IBus route is easier to find. Terminals give
  IBus no text before the cursor, so WayExpand works in an editor but not in
  a terminal until experimental terminal support (`ibus_terminal_preedit`)
  is on, and nothing said so. Now:
  - The GUI settings have an "Expand in terminals through IBus
    (experimental)" option, with its limits explained.
  - `wayexpand setup --backend ibus` ends with this optional step while the
    option is off.
  - `wayexpand why` answers `terminal_preedit_off` for a terminal that
    refused replacement while terminal support is off, instead of the
    generic "no surrounding text". It says this is the terminal's limit,
    not a broken installation, and how to opt in. With terminal support
    on, it never suggests enabling it: it reports
    `terminal_replacement_refused` (the held text did not confirm the
    trigger) or `terminal_preedit_ready`, and `terminal_preedit_unknown`
    when the engine's status does not say.
  - The GUI agrees: its next step and the Diagnostics field list offer the
    terminal setting when it is off, instead of the Quick Picker.
  - The IBus engine's status now records `terminal_purpose` and
    `terminal_preedit_active` for each field, and updates the latter when a
    configuration reload turns terminal support on or off while the
    terminal stays focused. Older status files read them as false and
    unknown.

- The daemon now lets its output backend finish shutting down before it
  exits. With stdin or evdev capture, output runs on a worker thread, and
  stopping the daemon only asked that worker to stop, so the process ended
  before the backend cleaned up. On X11 this left the spare keycodes that
  XTEST output borrows (for characters the layout cannot type) mapped on
  the X server. They were then no longer spare: after a few daemon restarts
  with such characters, X11 output had no spare keycodes left and refused
  those characters. The libei portal session was not closed cleanly either.
  The daemon now waits for its output workers to stop. This teardown also
  runs when the daemon stops because of a fatal error, which used to skip
  it entirely. All shutdown steps (usage statistics, backend shutdown,
  worker teardown) now share one 8-second deadline, so a worker stuck
  inside a compositor or portal call cannot hold up the exit beyond it.
  The shipped daemon units (`wayexpand`, `wayexpand-evdev`,
  `wayexpand-input-method`, `wayexpand-control`) now allow 15 seconds to
  stop instead of 5, so systemd no longer kills the daemon mid-cleanup.
  The X11 end-to-end scenario `unicode-spare-keys-are-reused` now checks
  that the spares are restored after the daemon exits. A startup step that
  fails after the output backend has started (an organization policy
  rejection, the stdin reader) now also tears that backend down.
  `profiles/applications.toml` is validated before any backend starts.
  The X11 end-to-end scenario `unicode-spare-keys-survive-restarts` restarts
  the daemon repeatedly (`E2E_SPARE_RESTARTS`, default 10), each time with a
  snippet that needs more characters than there are spare keycodes, and
  checks after every stop that no spare stays mapped.

- `scripts/test-gnome-e2e.sh` now checks which engine IBus actually runs,
  both in the first session and again after the simulated logout and login.
  The engine must be a child of the session's own `ibus-daemon` (found
  through the session's IBus address file), and its executable must be the
  one named by the first `wayexpand.xml` on the session's IBus component
  path. The test-only probe engine must also be registered. After the
  restart, the registration wait now also requires the probe engine, so a
  daemon that loaded an installed WayExpand instead of the private
  components can no longer pass.
- The compositor end-to-end runners (`scripts/test-{x11,sway,kwin,hyprland,niri,cosmic,labwc,wayfire}-e2e.sh`)
  no longer report success when their private session ends part-way. Before,
  only a timeout or an empty results file failed the run, so a session that
  crashed or exited after a few passing scenarios could pass. Sessions now
  record each scenario before running it and mark the run complete only on a
  clean exit. Each runner rejects a run (exit 2) when the session exits with
  a nonzero status, the completion marker is missing, or a scenario has no
  result or more than one. KWin's runner, which sees `kwin_wayland`'s status
  rather than the session's, relies on the marker and the per-scenario check.
- X11 output works on Fedora 45. WayExpand checks that the X server's key
  map matches its layout names before typing, and two harmless differences
  made that check fail, which stopped X11 output: the X server maps the
  BassBoost media key (`<I217>`) where libxkbcommon leaves it empty, and a
  spare key WayExpand borrows for a character the layout cannot type
  (keycode 248) came back with no group after being restored, so output
  stopped after the first such expansion. Keys that type no character, and
  keys the layout leaves without symbols, no longer count as a mismatch; a
  changed character key still does.

- `scripts/test-gnome-e2e.sh` now tests the WayExpand build it was given
  even when WayExpand is installed system-wide. GNOME Shell starts
  ibus-daemon without a cache option, and ibus-daemon then prefers the
  system registry cache and never reads the test's private component path,
  so the session silently ran the installed IBus engine (and could not load
  the VTE probe engine). The test now puts an `ibus-daemon` wrapper with
  `--cache=refresh` first on GNOME Shell's `PATH`, and its registration
  check requires the test-only probe engine as proof the private path was
  read. An installed `wayexpand.xml` is also left out of the IBus component
  path, so it cannot register a second `wayexpand` engine. After the
  simulated logout and login, the test waits for the IBus daemon to come
  back before it activates WayExpand. It also waits for the daemon GNOME
  starts in place of the old one when XWayland starts, before it types into
  GTK, so the GTK client no longer starts while IBus is down.

- IBus setup no longer fails and rolls back because of the window it was
  run from. Right after activating WayExpand, setup judged the focused field,
  which is the terminal or settings window you typed the command in; when
  that window does not report its text to IBus, setup stopped with
  "Replacement context observed" even though expansions worked in real text
  fields. The checks about recent fields (keys received, surrounding text,
  last replacement result) no longer decide whether setup succeeded; the
  first-run test still checks a real text field.

- `wayexpand validate` prints a `trigger note` (and `--json` lists
  `trigger_notes`) for a word-boundary trigger exactly one character
  shorter than `max_buffer_chars`: it expands normally, but not right after
  an apostrophe, which needs one more character of context. Notes do not
  fail `--deny-risks`.
- IBus can confirm matches longer than 128 characters. It kept only the
  129 characters before the cursor, so with a larger `max_buffer_chars` a
  regex trigger such as `a{150}x` matched but its replacement was always
  refused. IBus now keeps as much as the configured buffer allows (plus one
  boundary character, at most 4,097), and a configuration reload applies
  the new size at once, without waiting for the application to report its
  text again. Each input context also reserves half the memory it did.
- Fix: pasting a long text into the terminal interface (`wayexpand-ui`)
  could freeze it: the time grew with the square of the length. Text that
  would exceed 1 MiB, the most a replacement may hold, is now refused as a
  whole with a message.
- Regex triggers no longer match in IBus terminal-preedit fields
  (`ibus_terminal_preedit`). They were meant to be refused there, but the
  check relied on the held text confirming the match, which a
  single-character regex such as `[0-9]` (nothing to confirm) or a regex
  matching text held for a literal trigger passed. Literal triggers that
  a regex would have matched first now expand in terminals as intended.
- Enter, Tab and carriage return now end what the engine matches against.
  Since 1.3.8 they complete no trigger, but they stayed in the matching
  buffer, so a regex such as `hello\sworld` could match `hello`, Enter,
  `world` across a line the application had already run or sent, and
  Backspace after Enter could bring the earlier text back into a trigger.
  Triggers typed right after the key, word-boundary ones included, still
  expand.
- Security: `wayexpand sync` pushes exactly the commit it checked. It pushed
  the branch by name and compared with `FETCH_HEAD`, so a commit made, or
  another Git command run, during a sync could publish history the check had
  not seen; `git replace` could hide such history too. It also no longer
  pushes tags when `push.followTags` is set, checks the committed library
  before the first push, and refuses a library that is not on a branch.
- Security: `wayexpand sync` fixes the addresses of `origin` at its start and
  checks history against the repository it publishes to. With a separate
  `pushurl` or a `pushInsteadOf` rule it compared with the repository it reads
  from, so history that one already had went out unchecked. It now refuses
  when the library's branch differs between the two, when `origin` has several
  push addresses, and when a shallow clone or the remote's branch moving back
  leaves part of the history unseen; grafts no longer hide any.
- Fix: `wayexpand sync` could move the wrong branch if another program checked
  one out just as pulled changes were applied. Git now holds the library's
  branch while its files change, so such a checkout or commit is either
  noticed or refused. Everything that can refuse a sync is checked before the
  library changes.
- `wayexpand sync` no longer reports failure when the push succeeded but the
  branch's upstream could not be saved; `--json` has `upstream_recorded`. When
  the push fails after a pull, the error says that the pull took effect.
- Fix: `wayexpand sync` failed if the remote lacked the library's branch but
  had one whose name ended the same way, such as `team/main`.
- A word-boundary trigger after an apostrophe no longer expands when the
  character before the apostrophe was evicted from the rolling buffer: with
  a small `max_buffer_chars`, `foo'bar` could expand `bar` because only
  `'bar` was left. An apostrophe at the real start of input still counts as
  a boundary.

## [1.3.8] - 2026-12-24

### Highlights

- **More desktops.** Setup and window tracking for niri, COSMIC, labwc and
  Wayfire, experimental X11 support, and miracle-wm no longer taken for Sway.
  Compositor detection checks which process actually serves the session.
- **Terminals on GNOME (experimental).** With `ibus_terminal_preedit = true`,
  IBus can expand in terminal fields. IBus replacements get their own limit,
  `ibus_commit_max_chars` (default 4096).
- **Formatted snippets.** A snippet's new `html` field is pasted as rich text
  where the daemon can paste, and as plain text elsewhere. Paste mode keeps an
  image or copied files on the clipboard, and terminal paste can use the
  primary selection.
- **Snippet recovery.** A refused or interrupted expansion stays recoverable
  through `wayexpand recovery` and the GUI's **Recover a snippet** card (needs
  `ext-data-control-v1`, so not on GNOME).
- **New snippet features.** Regex triggers, snippet groups
  (`wayexpand group`), IANA time zones in date variables, a JSON Schema for
  `expansions.toml`, and Espanso Hub packages from an offline copy of the hub.
- **More correct matching.** Triggers respect grapheme clusters (emoji, flags,
  combining marks), dead keys and Compose sequences, and Backspace removes
  whole clusters. Enter and Tab no longer complete a waiting trigger. A
  trigger limited to another app no longer holds back a global one.
  `wayexpand debug --trigger` and onboarding use the real matching engine.
- **Setup you can trust.** Setup holds a per-user lock, journals each route
  change, checks that the service it started really works, and rolls back
  exactly what it did. First-time GNOME setup no longer stalls at the
  required logout, and GNOME input-source switching is confirmed and
  race-free.
- **Reliability.** Fast typing no longer breaks input-method-v2 expansions,
  the daemon uses the systemd watchdog, uinput types dead-key characters and
  respects Caps Lock, and GNOME no longer polls the Shell extension twice a
  second.
- **Safer by default.** `wayexpand sync` and library intake run no Git hooks
  or background maintenance, the Kubernetes form no longer runs `kubectl`
  without permission, and the Action Broker refuses conflicting environment
  variables.

### Upgrade notes

- `wayexpand validate` now refuses a snippet whose trigger and aliases are
  all longer than `max_buffer_chars`, and a regex trigger that is not a valid
  pattern on its own. New trigger risks also make `--deny-risks` fail when a
  word-boundary trigger fills the buffer.
- Enter and Tab no longer complete a waiting trigger; type a space or
  punctuation instead.
- The status schema is now 48, and `debug --trigger --json` adds `pending`.

Full notes: `CHANGELOG.md` at commit `dc73a943`.

## [1.3.7] - 2026-12-03

### Highlights

- **Clipboard paste on KDE.** Terminals and browsers listed in
  `raw_capture_apps` receive replacements through the clipboard and the
  app's paste key, and the previous clipboard is restored.
- **Sway and Hyprland.** Window tracking through compositor IPC, so
  `app_filter` snippets work there, and input-method-v2 capture that works.
- **IBus.** The engine serves the same snippet library as the daemon,
  including `snippets.d` layers, and recovers from a crashed IBus Wayland
  helper on KDE.
- **Keyboard layouts.** Keystroke output types non-ASCII text in the active
  layout, several layouts on KDE work with libei, and CI checks German and US
  International layouts.
- **Diagnosis.** New `wayexpand why` says why the last trigger did not
  expand. `setup --check` and the GUI report the first evidence-backed
  repair, with much more precise IBus diagnostics on KDE and GNOME.
- **GUI.** An Everyday workspace, form templates in the Quick Picker, a
  preview of what the Quick Picker will do, a simpler first-run guide, and
  snippets the current typing route would refuse marked in the list.
- **Safer output.** Automatic non-atomic replacements default to an
  eight-character limit, and the daemon repairs an output route that stays
  connected but stops working.
- **Upgrades and packaging.** `upgrade --apply` and `--rollback` reload the
  user units, setup waits for the administrator prompt, Launchpad PPA builds
  pass again, and `wayexpand sync` keeps library history private.

Full notes: `CHANGELOG.md` at tag `1.3.7`.

## [1.3.6] - 2026-11-15

### Highlights

- **"Working" means a confirmed insertion.** The header says Working only
  after you confirm an insertion in a real application, scoped to the
  current session, build, typing route and desktop.
- **Quick Picker.** One per session, closes only after the daemon confirms
  the insertion, lists snippets it cannot use after the usable ones, and can
  get a global shortcut with `wayexpand shortcut`.
- **GUI.** When expansion is not working, the GUI says why in one sentence
  and offers the fix. The first-run guide has three steps, plus an optional
  fourth for the Quick Picker shortcut.
- **GNOME Shell 48** (Debian 13) is supported by the extension.
- **CLI.** `wayexpand help` fits one screen, unknown options are usage
  errors (exit 2), shell completions with `wayexpand completions`, and
  `wayexpand ibus restart`. The IBus engine exits when its ibus-daemon does.

Full notes: `CHANGELOG.md` at tag `1.3.6`.

## [1.3.5] - 2026-11-14

### Highlights

- **IBus route for KDE Plasma and GNOME.** The WayExpand IBus engine expands
  in native Wayland applications and browsers and replaces a trigger only
  when the field's surrounding text confirms it. `wayexpand ibus status`
  checks each link of the route and `wayexpand ibus watch` explains, per
  field, why triggers do or do not expand. Raw keyboard capture can be limited
  to terminals with `settings.terminal_apps`.
- **GNOME window tracking.** A bundled GNOME Shell extension (GNOME 46 and
  later) reports the focused window, so app-specific snippets work on GNOME;
  `wayexpand doctor --gnome` checks it.
- **Terminal paste mode.** `settings.terminal_paste` delivers multi-line or
  long replacements in terminals through the clipboard and the terminal's
  paste key, then restores the previous clipboard text.
- **Setup, diagnosis, and recovery.** `setup --check|--apply`,
  `install-check`, `repair`, `reset`, `restore`, `upgrade
  --check|--apply|--rollback`, `health`, and `debug` with stable finding IDs
  explained by `wayexpand help finding <ID>`.
- **Forms and file templates.** Validated form fields (text, dropdown, date),
  Generate-only templates written with `wayexpand new`, and
  `wayexpand workflow` for explicit insertion, file generation, or approved
  broker actions.
- **Packs, profiles, and libraries.** Signed and community snippet packs with
  lint, test, diff, lock, update, and rollback, reviewable in the GUI; named
  configuration profiles with per-application assignment; offline Git
  snippet catalogs with `wayexpand library`.
- **Hardened command execution.** Per-action broker sandboxes (Landlock
  filesystem profiles, network and `io_uring` restrictions), the
  `require_broker_actions` policy, and `wayexpand doctor --security`.
- **Organization policy.** `wayexpand policy check` fails CI when restrictions
  are not enforced, and safe-mode requirements apply consistently to the
  daemon, IBus, and setup.
- **AutoKey import** alongside Espanso.
- **Safer output.** Expansions are cancelled when input or focus changes during
  output, and recent-expansion diagnostics record content-free transaction
  phases.

Full notes, including every individual change: `CHANGELOG.md` at tag
`1.3.5`.

## [1.3.3] - 2026-10-03

Tagged while the release pipeline was being repaired; no GitHub release
binaries were published. Changes after it are listed under 1.3.5.

## [1.3.2] - 2026-10-03

Tagged while the release pipeline was being repaired; no GitHub release
binaries were published. Changes after it are listed under 1.3.5.

## [1.3.1] - 2026-10-03

Tagged while the release pipeline was being repaired; no GitHub release
binaries were published. Changes after it are listed under 1.3.5.

- Restrict the packaged Action Broker and its child actions to Unix-domain
  sockets and document the required no-network service sandbox.

## [1.3.0] - 2026-10-03

Tagged while the release pipeline was being repaired; no GitHub release
binaries were published. Changes after it are listed under 1.3.5.

## [1.2.0] - 2026-09-23

### Backend & Keyboard Correctness
- Configure libei token storage for input-method service with secure systemd hardening
- Add CI contract test to verify all libei-using units have proper token persistence
- Make libei key pass-through optional and non-blocking during input-method startup
- Implement automatic graceful degradation when libei is unavailable
- Fix child process cleanup to work on all error paths (OutputTooLarge, read errors, fd setup)
- Add RAII guard to ensure process reaping regardless of return path
- Add regression test verifying child process killed when output exceeds 1MiB limit

### Quality & Testing
- Add comprehensive pass-through contract tests (9 new regression tests)
- Implement bounded pending_key_pass_through queue (MAX_PENDING_KEY_PASS_THROUGH=512)
- Add queue overflow detection with retryable error reporting
- Derive Debug and PartialEq for KeyAction to enable test assertions

### User Experience
- Parse EDITOR and VISUAL environment variables safely using shlex
- Fix broken external editor integration for commands with arguments (e.g., `code --wait`)
- Handle both single-word and multi-argument editor specifications

### Documentation
- Resolve contradictions in key pass-through capability documentation
- Make conservative language authoritative: document as experimental pending certification
- Update SUPPORT_MATRIX.md with explicit validation gaps
- Update AUDIT_FINDINGS.md to clarify certification requirements
- Update source code module docs and user-facing messages for consistency

### Release Infrastructure
- Reorder release workflow to generate SBOMs from actual artifacts, not CI workspace
- Extract source tarballs before scanning for accurate supply chain attestation
- Fix vendor SBOM generation to scan extracted tarball, not CI workspace vendor/
- Improve supply chain story through accurate Software Bill of Materials

### Deprecated
- Delete v1.2 tag (non-SemVer, divergent from main branch history)

## [1.1.2] - 2026-09-18

This is a security and correctness hardening release with 170+ new regression tests covering P0 fixes and stability improvements.

### Added

- `docs/GUI.md`: font recommendations and installation instructions (Ubuntu, Fedora, Arch, openSUSE) for pairing the retro color packs with period-appropriate fonts.

### Fixed

**Security & Correctness (P0):**
- **Cross-window buffer isolation**: Matcher buffer was not cleared when switching windows, allowing text typed in one application to be deleted in another. Buffer now clears on `WindowChanged` event, preventing cross-application interference.
- **Pause/sensitive-field state conflation**: Resume could re-enable expansion capture while still in a password field. Now uses independent `user_paused` and `sensitive_focus` booleans so pause state cannot bypass password-field protection.
- **Ancestor path validation**: Incomplete validation allowed world-writable non-sticky ancestors to permit config path replacement. Now walks complete path to root, validating owner and permissions on every ancestor up to the mount point. (Future: improve with `openat2(RESOLVE_BENEATH)` once fd-based path validation is standardized.)
- **Silent clipboard fallback**: Multiline expansions silently switched from Wayland injection to X11/XWayland, potentially targeting wrong windows. Fallback is now explicit and controlled, never silent.
- **input-method-v2 key loss**: Unsupported keys (Escape, arrows, F-keys) were silently discarded without warning. Documentation now clearly warns this is a known limitation requiring workaround for affected compositors.

**Reliability & Data Loss:**
- **KWin window-tracker D-Bus hang**: `KwinWindowTracker::probe()` called blocking D-Bus in daemon `main()` before event loop with no timeout, causing indefinite hangs with no diagnostic output. Now bounded to 3 seconds on detached thread.
- **GUI "Use current app" hang**: Same unbounded-hang exposure in window-tracker GUI button. Moved to background thread with spinner and Cancel button.
- **Clipboard backend timeouts**: Every spawned process (`xclip`, `xsel`, `xdotool`, `which`) had no timeout, allowing hung X server to stall the entire daemon. Now bounded to 3 seconds per call.
- **Undo discarding edits**: Undo bypassed unsaved-draft confirmation that other destructive actions enforced. Also fixed transactional bug where failed disk write still consumed undo-history and changed state.
- **Window close without save confirmation**: Closing GUI with unsaved draft had no confirmation. Now routed through Save/Discard/Cancel dialog.
- **Command-backed expansions in preview**: GUI's live snippet preview executed command-backed expansions on every repaint, running unconfigured programs. Preview now never auto-executes commands; explicit "Run once" button does with cached result.

**Correctness:**
- **Daemon reload after edit**: Create, Duplicate, Delete, and Undo saved to disk but never reloaded the daemon, allowing deleted snippets to still expand. Now surfaces reload request status in UI.
- **propagate_case validation**: Case propagation could silently collide with unrelated snippets. Validation now checks effective triggers, not just literal configured ones.
- **xdotool exit status**: Clipboard backend ignored `xdotool` failures, allowing failed erases to leave the trigger typed after the replacement. Now checks exit status.
- **Pause/Resume state**: GUI's Pause/Resume button assumed daemon was running on startup. Now queries actual daemon state first.
- **Clipboard fallback detection**: `xsel` fallback was skipped when `xclip` binary was entirely absent. Now properly handles `xsel`-only installs.
- **Clipboard X11 requirement**: Clipboard backend now refuses to initialize when no `DISPLAY` is available, avoiding silent failure on every operation.

**Stability:**
- **Mutex poisoning in window-tracker**: D-Bus callback could panic on every window-focus event, permanently breaking `app_filter` until restart. Now handles without panicking.
- **TUI panic recovery**: `wayexpand-ui` panic during main loop (running in raw/alternate-screen mode) left terminal stuck. Now restored via RAII guard that runs even during panic.

**Documentation & Packaging:**
- Default theme's muted-text and border colors brightened for WCAG AA contrast compliance.
- Application icons now included in all install paths (PKGBUILD, RPM spec, `install-user.sh`, `install-release.sh`).
- `docs/COMPATIBILITY.md` corrected: `status --json` section documented non-existent fields. Now documents actual fields with contract tests to prevent future drift.
- README.md and README.de.md rewritten with architecture diagram and accurate backend compatibility claims.
- Resolved GNOME window-tracking contradictions between roadmaps and docs.
- Release workflow now verifies `debian/changelog`, `PKGBUILD`, and `wayexpand.spec` versions against git tag, preventing stale package metadata.

## [1.1.1] - 2026-09-18

### Added

- `docs/SYSADMIN_EXAMPLES.md`: 30+ production-ready snippet templates (SSL certificates, logrotate, systemd units, firewall rules, Docker, deployment scripts).

### Fixed

- Color contrast in the Classic White, Terminal Blue, and Commodore 64 themes, which were hard to read against their backgrounds.

## [1.1.0] - 2026-09-18

### Added

- **GUI language support**: English and German, with in-app switching (🌐 button), `LANG` environment auto-detection, and persisted preference. See [docs/GUI.md](docs/GUI.md).
- **GUI color packs**: eight selectable themes, including retro monochrome terminal styles (Classic Green, Classic Amber, Classic White), Retro 80s Neon, a High Contrast accessibility theme, and two new additions this release — Terminal Blue (IBM 3270) and Commodore 64 — alongside the Default theme. Preference persists across restarts. See [docs/GUI.md](docs/GUI.md).
- **GUI font scaling**: 0.8x-2.0x, for accessibility and high-DPI displays, with a 5-option selector in Settings.
- **Keyboard focus indicators, typography hierarchy, and hover-state polish** across the GUI.
- **German README** (`README.de.md`).
- `ExpansionConfig::propagate_case`: opt-in case propagation — typing a trigger in `UPPERCASE` or `Capitalized` form applies the same casing to the replacement. Exposed as a checkbox in the GUI editor. See [docs/COMPATIBILITY.md](docs/COMPATIBILITY.md).
- **Date math in templates**: `{{date}}`, `{{time}}`, and `{{datetime}}` accept a relative offset, e.g. `{{date+3d}}`, `{{date-1w}}`, `{{time+5h}}`, `{{datetime+90m}}`.
- **`{{cursor}}` placement marker**: positions the cursor after typing the replacement instead of leaving it at the end (e.g. `replacement = "(){{cursor}}"`). Implemented on the libei and wlroots backends (both synthesize a Left key); has no effect on input-method-v2, which has no protocol-level way to move the cursor after committing text. Exposed in the GUI's template-variable picker; `wayexpand test/preview --json` report it as `cursor_offset`.
- **Undo last expansion**: `settings.undo_chord` (e.g. `"Ctrl+Z"`) reverts the most recent expansion — erasing the replacement and typing the original trigger back — if pressed with no other keystroke in between. Disabled unless configured; exposed in the GUI Settings dialog.

### Fixed

- **Correctness**: word-boundary matching could silently fail open and expand an embedded trigger (e.g. `hello:sig`) when `max_buffer_chars` was small enough that the character preceding the trigger had already been evicted from the matcher's rolling buffer. Now fails closed when that context is unknown rather than assuming no boundary violation.
- **Reliability**: the daemon's own shutdown could hang and be forcibly `SIGKILL`ed by systemd when using the libei backend against some desktop-portal implementations, because dropping the injector's Tokio runtime can block until its background tasks reach a safe stopping point. The injector's drop is now moved to a detached thread so a hang there can no longer delay the daemon's own exit or the control-socket cleanup that a clean restart depends on.
- **Security**: the KWin window-tracker backend wrote its helper script to a predictable `/tmp` path derived only from the process PID, which a local attacker able to guess the upcoming PID could pre-empt with a symlink to overwrite an arbitrary file the user owns. The path now includes a random component and is created with `O_CREAT|O_EXCL` semantics, refusing to write through anything already present at that path.
- **Correctness**: the clipboard backend's `get_clipboard` skipped its `xsel` fallback whenever the `xclip` binary was entirely absent (rather than merely failing), silently defeating clipboard restoration on `xsel`-only installs.
- **Correctness**: the clipboard backend now refuses to initialize when no X11 `DISPLAY` is available, rather than constructing successfully and then silently failing (or misdirecting keystrokes via XWayland) on every paste/erase — this backend synthesizes input via `xdotool`/XTest and has no Wayland-native equivalent.
- GUI: the color-pack selector previously had no effect on the toolbar, sidebar, snippet list, or any other custom-painted widget, because the frame's palette was still hardcoded to the Default pack regardless of the selected color pack.
- GUI: the Diagnostics, Import, Settings, and unsaved-changes dialogs were left entirely untranslated when switching to German.
- README.de.md: fixed stray non-German text in the dynamic-command section.

### Changed

- README.md: updated version badge and release banner from the stale v0.2.1 to v1.0.0, and linked the new customization and German documentation.
- `TextInjector` now requires `Send`, needed for the shutdown-hang fix above; all existing backends already satisfied this.
- `TextInjector` gained a `move_cursor_left` method (default no-op; non-breaking for any external implementation) for `{{cursor}}` support.

## [1.0.0] - 2026-09-17

This is the first stable release. WayExpand is now recommended for production use on Wayland desktops. The API and configuration format are stable within 1.x versions. See [COMPATIBILITY.md](docs/COMPATIBILITY.md) for stability guarantees.

### Added

- **Stability guarantees** for CLI exit codes, JSON output shapes, and TOML config schema (see [COMPATIBILITY.md](docs/COMPATIBILITY.md))
- **Security audit** with verification of command execution, config permissions, socket security, and D-Bus integration
- **CI build hardening**: Vendor all dependencies for offline Launchpad builds; explicit Rust toolchain configuration for modified HOME environments
- **Comprehensive documentation**: COMPATIBILITY.md for third-party integrations, SECURITY_AUDIT.md for compliance verification

### Fixed

- GitHub Actions CI: Set `RUSTUP_TOOLCHAIN=stable` in installer for isolated HOME environments
- Launchpad Debian builds: Restored `CARGO_NET_OFFLINE=true` and added vendored dependency support
- Debian packaging: Added debian/source/format and debian/cargo-checksum.json for dh-cargo compatibility

### Changed

- Release tagging: v0.2.1 build/CI hardening → ready for 1.0.0 certification
- Compositor support status moved from "Experimental" to "Supported" for tested backends per [INTEGRATION_TESTING.md](docs/INTEGRATION_TESTING.md) protocol
- Control socket and daemon security model formally documented in [SECURITY.md](SECURITY.md)

### Known Limitations

- **Window tracking (app_filter)**: KDE Plasma only. wlroots (`wlr-foreign-toplevel-management`) implementation planned for 1.1
- **Sensitive field detection**: Not available with `--source=evdev` backend; see [SECURITY.md](SECURITY.md) for tradeoff documentation
- **Preedit/IME composition**: Not supported; tracked as future enhancement per [INTEGRATION_TESTING.md](docs/INTEGRATION_TESTING.md)

## [0.2.0] - 2026-09-16

### Added

- Experimental `--source=evdev` capture backend (`wayexpand-backend-evdev`),
  a compositor-agnostic fallback that reads keyboard events directly from
  `/dev/input` for compositors without `zwp_input_method_manager_v2` or
  `zwp_virtual_keyboard_manager_v1` support (for example KWin/KDE Plasma).
  It has no sensitive-field signal and requires `input` group membership;
  see `docs/SECURITY.md` and `docs/SUPPORT_MATRIX.md`.
- `scripts/install-evdev-permissions.sh` and `udev/71-wayexpand-evdev.rules`,
  a separate, explicit, root-requiring step to grant `--source=evdev`
  permission (never run automatically by the user installers).
- `systemd/wayexpand-evdev.service` for running `--source=evdev` with a
  `--backend=libei` output as a user service, installed and removed by the
  user installers and uninstaller. It deliberately does not auto-restart:
  the libei backend requests desktop-control consent per connection, and
  restarting on failure re-shows that portal dialog faster than a person can
  answer it.
- `ei_keyboard` fallback in the libei output backend for EIS servers that
  never offer `ei_text` (observed with xdg-desktop-portal-kde on KWin 6.6).
  Characters are looked up in the keymap the server itself supplies, so the
  fallback is layout-dependent; a replacement containing a character the
  current layout cannot produce is rejected before anything is typed rather
  than partially inserted.
- Refreshed GUI visual design: layered surfaces, a typographic scale,
  custom-painted snippet rows with status and command badges, primary and
  destructive button styles, status-colored messages, and a light/dark theme
  toggle.

### Fixed

- User services no longer fail to start with `218/CAPABILITIES`.
  `CapabilityBoundingSet=`, `PrivateDevices=`, `ProtectClock=`,
  `ProtectKernelLogs=`, and `ProtectKernelModules=` each try to shrink the
  capability bounding set, which requires `CAP_SETPCAP` that a
  `systemctl --user` service never has.
- Configuration and control-socket directory trust checks stop walking
  ancestors once a directory owned by the current user is confirmed, instead
  of continuing to `/`. Under a systemd sandbox the real root owner of `/` is
  remapped to the overflow uid and was rejected as untrusted.
- Expansions no longer lose the characters matching the trigger's final
  keys (`:hello` produced "Hell from Wayland!", `:sig` produced "Reards,").
  evdev capture is non-exclusive and a match fires on key-down, so those
  keys are still physically held when injection starts; the compositor read
  our duplicate press as auto-repeat and our release as cancelling the
  physical one. `EvdevSource` now tracks held keys and the daemon waits
  (bounded) for them to be released before injecting. This also prevents a
  replacement being uppercased when the trigger needed Shift.
- Synthesized keystrokes in the libei `ei_keyboard` fallback are paced and
  flushed per character, and the trigger erase is flushed before typing
  begins, matching what other synthetic-input tools do. Note this was not
  what caused the dropped characters above.
- Replaced GUI glyphs that egui's bundled fonts do not cover and which
  rendered as missing-glyph boxes, including the `＋` on the New and Create
  snippet buttons.

### Changed

- Repositioned the project description and Cargo keywords around
  Wayland-native text expansion rather than accessibility tooling.

## [0.1.0] - 2026-09-10

### Added

- Published support matrix, contribution policy, pull request checklist, and
  privacy-safe bug-report template.
- Continuous dependency advisory auditing in CI.
- JSON output for safe expansion simulation through `test --json`.
- Optional installer service activation with explicit `--enable` and
  `--service` controls, plus clear `sudo` and dependency guidance.
- Installer now rejects all root execution and prints the GUI as an explicit
  post-install next step.
- `doctor` now reports capture readiness separately from backend implementation
  status and fails clearly when a Wayland session has no usable input source.
- Isolated release smoke test covering clean installation, validation, preview,
  hotkey resolution, diagnostics, and configuration permissions.
- Tagged Linux x86_64 release workflow with bundled deployment files and
  SHA256 checksums.
- A clearer GUI empty state, filtered-search state, library counts, and
  contextual editor guidance.
- Explicit delete confirmation in the GUI while retaining undo recovery.
- `wayexpand test-hotkey` to resolve configured hotkeys without executing
  actions or requiring a compositor.
- `wayexpand backup` to create a private, non-overwriting configuration
  backup.
- Hotkeys in `list --json` output for inventory and deployment tooling.
- Normalized key-chord parsing for `Ctrl`, `Alt`, `Shift`, and `Super`
  bindings, including common modifier aliases.
- Validated hotkey action configuration with duplicate detection and bounded
  command arguments and timeouts.
- Wayland input-method key normalization with modifier detection.
- Direct hotkey action execution without shell interpolation.
- `wayexpand doctor --json` for service checks, monitoring, and fleet
  diagnostics.

### Changed

- The GUI now surfaces unsaved work, runtime controls, and command-backed
  expansion risk closer to the relevant workflow.
- Hotkey actions are disabled automatically while sensitive input is focused.
- Hotkey action failures are isolated and logged without terminating the
  daemon.
- Operations documentation now describes machine-readable health checks and
  service monitoring.

### Security

- Hotkey programs receive no stdin and discard stdout and stderr.
- Hotkey execution is bounded by the configured timeout.
- Systemd services validate configuration before startup and write logs to the
  journal with stable service identifiers.

### Reliability

- User services now treat SIGTERM as a clean stop and retain bounded restart
  behavior.
- Installer idempotence, workspace tests, Clippy, systemd verification, and
  systemd security analysis remain covered by the release checks.

[Unreleased]: https://github.com/cyberducttape/wayexpand/compare/v1.3.8...HEAD
[1.3.8]: https://github.com/cyberducttape/wayexpand/compare/v1.3.7...v1.3.8
[1.3.7]: https://github.com/cyberducttape/wayexpand/compare/v1.3.6...v1.3.7
[1.3.6]: https://github.com/cyberducttape/wayexpand/compare/v1.3.5...v1.3.6
[1.3.5]: https://github.com/cyberducttape/wayexpand/compare/1.3.3...1.3.5
[1.3.3]: https://github.com/cyberducttape/wayexpand/releases/tag/1.3.3
- Require GTK and Qt acceptance clients to report stable active-field focus
  before XTEST sends the first key. This prevents window activation from being
  mistaken for a ready input context and keeps the result check tied to the
  actual focused text widget.
- Give each GTK and Qt desktop acceptance window a unique identity so Mutter's
  focus controller cannot select a stale window from a previous case. Require
  GTK 4 password-field focus before sending test input and verify exact
  pass-through text.
- Run GTK 3/4 acceptance widgets in plain GTK toplevels instead of an
  application-managed GTK 4 window, leaving focus management to the focused
  widget and Mutter test controller.
- Focus the field itself with XTEST after Mutter confirms the uniquely named
  GTK/Qt test window. This exercises the application text widget instead of
  relying only on toplevel activation.
- Exercise GTK 4 password handling with `Gtk.PasswordEntry`, the toolkit's
  dedicated password widget, while retaining exact focus and text checks.
- Recognize GTK 4 composite password controls as focused when their internal
  text child owns focus; exact contents remain the pass criterion.
- Run Qt XIM's Unicode pass-through case with German-layout characters that
  the XTEST keyboard driver can generate, while keeping broad Unicode commit
  coverage in the GTK IBus cases.
- Pass GNOME's private XWayland display, authorization file, and IBus address
  into the xterm acceptance client so terminal scenarios run in the isolated
  desktop session.
- Teach the pinned Actionlint validator about the Ubuntu 26.04 hosted-runner
  label used by the GNOME acceptance matrix.
- Run the terminal Unicode XIM pass-through scenario under the German layout
  so the synthetic XTEST keyboard uses available keysyms.
- Avoid reloading GNOME's live input-source manager when the target source is
  already registered. Reloading during a layout-to-IBus switch cancelled the
  pending engine activation in the Ubuntu 26.04 headless acceptance run.
- Run Qt and xterm XIM pass-through cases only after GNOME IBus layout,
  GTK-replacement, and relogin checks. The first XIM client can restart the
  session IBus daemon and otherwise invalidate those GNOME scenarios.
- Wait briefly for GNOME's asynchronously registered IBus source after a
  source-manager refresh, while retaining a bounded failure when it never
  appears.
- Give the explicit GNOME input-source activation call a bounded five-second
  D-Bus deadline so the extension's asynchronous IBus registration wait can
  finish without expiring the caller first.
- Include the currently visible source IDs in an explicit source-activation
  refusal, making a missing IBus registration distinguishable from delayed
  GNOME source discovery.
