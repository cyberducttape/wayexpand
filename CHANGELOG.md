# Changelog

All notable changes to WayExpand are documented here.

## [Unreleased]

- Trigger risk checks name an alias or case variant longer than
  `max_buffer_chars` while another spelling of the snippet fits (it never
  expands), and a word-boundary trigger exactly as long as the buffer (the
  character before it is never kept, so it expands only at the start of
  input), with the `max_buffer_chars` value that fixes each. Like other
  trigger risks, they make `wayexpand validate --deny-risks` fail.
- The headless Chromium paste test waits until the page has focus and its
  field is the focused, empty element before typing, and on failure records
  a bounded history of the page's focus, key and input events (synthetic test
  text only), so a failure shows which stage went wrong.
- A trigger no longer matches when it starts partway through a grapheme
  cluster, such as `💻` at the end of `👩‍💻`, a skin-tone modifier, half of
  a flag pair, or a combining mark. Previously the normalized matching
  path, taken after any decomposed accent, could erase the whole cluster
  for such a match. A shorter trigger that starts on a cluster boundary
  still matches. Regex triggers follow the same rule. Whether each typed character begins a cluster is decided as it is typed,
  so a cluster whose start the rolling buffer later evicts still counts as
  one cluster, and independent characters on either side of an eviction
  stay separate. Backspace deletes the cluster recorded while typing, so a
  deleted half of a flag pair no longer stays behind to complete a trigger. Flags pair
  by the parity of the whole run of regional indicators, counted as typed,
  so a long run of flags is segmented correctly after the buffer evicts its
  start.
- A trigger that was already typed when the window's title changed can now
  complete only if the window allowed it when it was typed, too. Before,
  with `;sig` waiting for a word boundary and `;;sig` limited to an
  "Inbox" title, a retitle to Inbox let `;;sig` take over on the next
  Space. End of input follows the same rule.
- Terminal preedit no longer holds back typing that could only become a
  trigger limited to another application.
- `wayexpand debug --trigger` and the control socket's explain request now
  type the text into the real matching engine, over the same sanitized
  configuration the onboarding check uses, in the focused window. Nothing
  is run, rendered or read. They report the snippet that actually fires,
  and a new `interrupted` check when another snippet fires before the text
  is complete. Regex triggers are recognized by matching, and their pattern
  is no longer compared as text. A longer trigger in a disabled group no
  longer takes the diagnosis from the active snippet that expands. A
  word-boundary trigger completed by punctuation is recognized. Text the
  engine refuses is never reported as expanding: a failing `engine check`
  says why (a letter or digit before a word-boundary trigger, or a trigger
  starting inside a larger character). A trigger still waiting gets a
  `result` warning saying so and is not reported as expanding: the result
  line says it is waiting, and the JSON answer has `would_expand: false`,
  a new `pending: true` field and `suppression_reason: "pending"`. The
  alias that fired is named even when several characters follow it. An
  immediate trigger followed by a space or punctuation counts as expanded,
  not interrupted. The sanitized engine is built at most once per
  configuration, never while holding the cache lock, and a diagnosis waits
  for that lock only until its deadline. The time budget is checked while
  tracing, and if the engine cannot be built the explanation says the
  result is unknown, without trying to build it again.
- `wayexpand sync` runs no Git hooks during its automatic commits,
  fetches and rebases (`core.hooksPath=/dev/null`). Your identity,
  credentials and remotes are still used.
- The Action Broker refuses an action whose `client_forward_env` names a
  variable that is also in `server_env`. Before, the client's value was
  applied last and replaced the server-owned one. At run time, a client
  value never replaces a server-owned name.

- The IBus engine now applies a field's content type in the order IBus
  sends it. IBus sets `ContentType` during FocusIn, before any key of the
  new field, but zbus's built-in property handler applied it in a
  separately spawned task. A key handled in order could therefore run
  first, with the previous field's type, leaving capture on for the first
  keystroke in a password field. Each engine object now has its own
  in-order `org.freedesktop.DBus.Properties` handler that accepts only the
  write-only `ContentType`.

- Opening a Kubernetes snippet's form no longer runs
  `kubectl config current-context`. That probe was not a configured
  command, so `disable_commands`, safe mode and
  `require_absolute_commands` never applied to it. It also contradicted
  the documentation, and its result never reached the form (it looked
  for a field named `context` instead of `field:context`). The form now
  shows a static notice that the context is not verified.

- A regex trigger must now be a valid pattern on its own. One such as
  `x)|(y` could close the group that anchors it to the end of what was
  typed and match in the middle of ordinary text, deleting from there to
  the end. Matches that do not end at the end of the buffer are also
  dropped. Regex triggers whose combined program is too large now refuse
  the configuration with `RegexTriggersTooLarge`, instead of silently
  disabling every regex trigger.

- Validation now refuses a snippet whose trigger and aliases are all longer
  than `max_buffer_chars`, since the rolling buffer evicts characters before
  such a trigger can be typed in full. The error names the snippet and how
  far to raise `max_buffer_chars`. Each spelling counts in its composed
  form, regex triggers are exempt, and snippets in disabled groups are
  checked too, so enabling a group cannot make the library invalid.
- Backspace in terminal preedit now removes a whole grapheme cluster from
  the held text, as the matching engine does, instead of one Unicode
  scalar. A decomposed accent or an emoji with a skin-tone modifier no
  longer leaves the visible preedit out of step with what can still match.
  The shared `remove_last_grapheme` helper in `wayexpand-core` wipes what it
  removes.
- The IBus engine no longer starts its evdev-handoff health worker while
  the handoff is switched off, so it no longer wakes twice a second to query
  the daemon for a result nothing reads.

- The onboarding check now types the trigger into the real matching engine
  (`OnboardingMatcher`) instead of a copy of its rules, over a sanitized
  configuration with no commands, templates, formatted text or output
  files, so nothing is run, rendered or typed. Application filters are kept,
  and the trigger must work with no known window and in a window for each
  filter that could affect it, so a continuation that exists only in Kate no
  longer hides a snippet that interrupts the test everywhere else; a filter
  no window can be posed for refuses the trigger. That makes it follow disabled
  groups: a greeting or tutorial in a disabled group is no longer offered
  for the setup test, and a longer trigger in a disabled group no longer
  counts as holding back a shorter snippet that would interrupt the test.
  The GUI and CLI desktop tests skip snippets in disabled groups too. The
  GUI screens new tutorial triggers against one engine instead of
  revalidating the library for each attempt, also tries `:wxtest`, and
  when screening refuses everything (a lone `;` trigger, which would wait
  once `;hello` exists) checks the first unused trigger of each base in
  full before giving up.
- Snippets in a disabled group no longer make the daemon request window
  titles or process identities, or start command workers.
- A trigger limited to other applications no longer holds back a global
  one. With `;addr` global and `;address` limited to Kate, typing `;addr` in
  Firefox waited for a `;address` that could never expand there; it now
  expands at once, and in Kate it still waits. Likewise, a longer trigger
  limited to another application no longer hides a shorter one that ends
  the typed text, and one it does not allow never discards what was typed
  of a global trigger (`he` limited to Kate inside `;hello` in Firefox). A
  trigger completed while the window did not allow it still cannot expand on
  the next keystroke if a retitle or reload makes it allowed. The engine
  recomputes which triggers the window allows only when some active snippet
  has an `app_filter`, and only when what those filters read changed (a
  retitle is ignored unless a `title_contains:` filter exists), so
  per-keystroke matching stays a trie walk. `wayexpand debug --trigger`
  explains the same decision: it no longer reports waiting for, or
  matching, a trigger limited to another application.
- The setup test also skips a snippet that another snippet would interrupt
  while its trigger is being typed: a shorter trigger inside it (`;he` while
  typing `;;hello`), a word-boundary trigger before punctuation, or a regex
  trigger matching part of the way. The new
  `Config::verify_onboarding_trigger` simulates the engine's matching
  without running, rendering or typing anything, and a test checks it
  against the engine itself. The GUI no longer creates a tutorial the setup
  test cannot use: it skips `;hello` beside `;hello-world` or an alias like
  it, tries `;wxtest` when a shorter trigger interrupts every `;hello`
  variant, and saves nothing (with a message saying why) when every attempt
  is interrupted. The first-run guide checks this once per library change
  instead of on every frame.
- `wayexpand setup` now uses the same rule as the GUI's first-run check and
  the argument-free desktop test when it picks a snippet to test with. It
  could pick a word-boundary tutorial or greeting, which does not expand when
  the trigger is typed once as instructed, and it ignored the greeting under
  an alias. All three now require an enabled, global, static, plain-text
  snippet that expands immediately; a formatted (`html`) snippet is no longer
  used for the test, nor one whose trigger a longer trigger or alias extends
  (`;;hello` beside `;;hello-world`), since typing it once leaves WayExpand
  waiting for the longer one.
- Status schema 48 reports formatted-snippet delivery apart from terminal
  paste: `formatted_paste_route` (whether the output route can paste),
  `formatted_paste_shortcut` (`ctrl_v` or `none` for the focused window,
  which can be `ctrl_v` while `terminal_paste_shortcut` is `none`), and
  `last_delivery_method` / `last_delivery_shortcut` for the most recent
  replacement that was delivered (a refused or uncertain attempt does not
  change them). All are content-free. The formatted-snippet docs now say that
  only libei and uinput output paste; the input-method and wlroots routes
  that wlroots compositors use type the plain text.
- A formatted snippet whose clipboard paste cannot start (no data control,
  or a selection that cannot be saved) now types its plain text directly,
  within the usual typing limits. It no longer prepares the clipboard a
  second time for the plain text first, which could happen in a
  `raw_capture_apps` window with `terminal_paste = "always"`.
- The GUI editor no longer marks a formatted snippet as modified when its
  saved HTML has leading or trailing whitespace, and it now notices an edit
  that only changes that whitespace.
- Formatted (rich-text) snippets: a snippet's new `html` field holds a
  formatted version of its `replacement`. Where the daemon can paste (a
  compositor with `ext-data-control-v1`: KDE Plasma, Sway, Hyprland, niri,
  COSMIC, labwc, Wayfire), apps that are not listed terminals receive it
  through the clipboard and Ctrl+V, with the plain text offered beside it,
  and the previous clipboard is restored. Elsewhere, including GNOME and the
  IBus engine, the plain `replacement` is typed as before. Formatted snippets
  must be static text.
- Paste mode now keeps an image or copied files on the clipboard. Previously
  it refused to paste, and typed or refused the replacement instead, whenever
  the clipboard held anything but text or HTML. Images (every format the
  owner offers) and file-manager file lists are now saved and restored like
  text, up to 16 MiB in all. A selection that cannot be saved completely
  (too large, too slow to read, or another rich format) is still refused
  unless `terminal_paste_allow_clipboard_loss` is set.
- Terminal paste can use the primary selection: with
  `terminal_paste_selection = "primary"`, a replacement in `terminal_apps`
  goes on the primary selection and Shift+Insert is pressed, for terminals
  such as xterm, urxvt and foot that paste it with that key. The clipboard is
  then left alone; the previous primary selection is snapshotted and restored
  like the clipboard. Other apps keep the clipboard and Ctrl+V. The default
  is unchanged. Status gains `terminal_paste_shortcut` (status schema 47),
  naming the key paste uses for the focused window (`ctrl_shift_v`,
  `shift_insert`, `ctrl_v` or `none`), and `wayexpand why` names
  primary-selection paste.
- Clipboard reading, temporary paste and clipboard restoration now use the
  same Wayland seat as capture and output (`WAYEXPAND_SEAT`, or the shared
  automatic choice) instead of the first seat the compositor advertises.
  With several seats and no clear choice, the clipboard is not used.
- Sway: a keymap change reported for one keyboard no longer makes WayExpand
  trust keymaps that two other keyboards disagree about. Only the entry for
  the changed keyboard's layout names is reconsidered, it is withheld until
  its new keymap arrives, and an existing disagreement between keyboards is
  kept.
- Enter and Tab no longer complete a waiting trigger (a word-boundary
  trigger, or an immediate one waiting for a longer trigger). Every capture
  route has already delivered those keys by then, so a terminal had run
  the line, a chat had sent the message, or Tab had moved focus before
  WayExpand erased anything. The trigger now stays as typed; Space and
  punctuation complete triggers as before. `wayexpand why` says so.
- The daemon now uses the systemd service watchdog. Once its main loop
  starts, it turns the watchdog on (30 s) and reports progress from each
  pass of that loop, so a daemon whose loop is stuck is aborted and
  restarted instead of silently doing nothing. Startup, which can wait on
  a portal consent dialog, is not timed. The daemon units gain
  `NotifyAccess=main` and stay `Type=simple`; a daemon started outside
  systemd is unaffected, and no pending replacement survives a restart.
- uinput output can type characters the layout offers only through a dead
  key: `ê`, `é`, `^` and `´` on German, `ê` and `â` on French, `ñ` and `ã`
  on US international, Portuguese and Spanish. Such a character is typed as
  the dead key and one more key, only when the session locale's Compose
  table gives exactly that character and it is what the dead key means
  (the letter with that accent, or the accent itself). Without a Compose
  table these characters are still refused before anything is erased.
  Focus, cancellation and the layout are checked again between the dead key
  and the key after it, so the second key never reaches another
  application; a stop there is reported as possibly leaving the dead key
  pending. The Compose table is the session locale's, which the receiving
  application may not share. Unit-tested only.
- `wayexpand doctor` no longer judges a GNOME/IBus setup by its control
  service. That service reads no keyboard and only types quick insert and
  hotkey output, but doctor reported capture as "simulated", replacement as
  "blocked" and exited with an error on a working IBus route. With IBus
  selected it now says expansions are captured and replaced by the IBus
  engine, and the control service's keystroke route no longer fails the
  check (`service_role: ibus-control-companion` in `--json`).
- Quick Picker shortcut setup on Sway, Hyprland and niri reports saved
  apart from working. `wayexpand shortcut set --json` gives a `state`
  (`active`, `registered`, `saved_pending_reload`, `saved_unverified`), and
  the first-run guide warns instead of claiming success when the compositor
  did not reload or nothing confirmed the shortcut. A Hyprland whose loaded
  bindings cannot be read now counts as a possible conflict, and Sway
  includes separated by a tab are followed. Edits are serialized with a
  lock, a file another program changed meanwhile is never overwritten, and
  a rollback leaves alone any file changed after WayExpand wrote it.
- Terminal paste can use the primary selection: with
  `terminal_paste_selection = "primary"`, a replacement in `terminal_apps`
  goes on the primary selection and Shift+Insert is pressed, for terminals
  such as xterm, urxvt and foot that paste it with that key. The clipboard is
  then left alone; the previous primary selection is snapshotted and restored
  like the clipboard. Other apps keep the clipboard and Ctrl+V. The default
  is unchanged. Status gains `terminal_paste_shortcut` (status schema 47),
  naming the key paste uses for the focused window (`ctrl_shift_v`,
  `shift_insert`, `ctrl_v` or `none`), and `wayexpand why` names
  primary-selection paste.
- Enter and Tab no longer complete a waiting trigger (a word-boundary
  trigger, or an immediate one waiting for a longer trigger). Every capture
  route has already delivered those keys by then, so a terminal had run
  the line, a chat had sent the message, or Tab had moved focus before
  WayExpand erased anything. The trigger now stays as typed; Space and
  punctuation complete triggers as before. `wayexpand why` says so.
- Sway's evdev layout source no longer assumes that keyboards sharing XKB
  layout names share a keymap. When two different keymaps arrive under the
  same names (for example one keyboard with Caps Lock as Escape), those
  keyboards fail closed until Sway reports a keymap change. Keymaps and
  devices now come only from the Wayland seat the shared seat selection
  picks (honouring `WAYEXPAND_SEAT`), not the first seat advertised, on
  niri too. The layout is withdrawn as soon as the Sway IPC subscription
  drops, and a refresh racing the disconnect cannot bring it back.
- `wayexpand shortcut set` and the first-run guide can give the Quick Picker
  a shortcut on Sway, Hyprland and niri. The binding goes in a WayExpand-owned
  file beside the main configuration, included once with a marked line. A
  combination already bound is refused: the check follows nested and
  pattern includes with variables carried across files, and on Hyprland
  also asks the running compositor. When a conflict cannot be ruled out
  (an unreadable file, an unresolvable include, a keycode binding with the
  same modifiers, malformed syntax), nothing is written and the binding is
  given for manual setup. The edit is a transaction: any failed step or
  failed validation (Sway and niri) restores every changed file, and the
  error says whether that worked and where the backup is. A WayExpand-named
  file WayExpand did not write is never overwritten or removed, and reload
  failures are reported. Unit-tested only on these compositors.
- niri gains a keyboard layout source for raw evdev capture: the layout
  names and active index from niri's event stream, paired with the keymap
  niri sends over Wayland whose layout names match, so the evdev fallback
  is now offered on niri. Keys fail closed while niri's layouts are unknown,
  malformed, disconnected or unmatched. Unit-tested only; not yet run on a
  real niri session.

- On Sway and niri, the evdev layout source forgets the keymaps it cached
  when its Wayland connection ends, and trusts one again only after the
  next connection receives it. Before, a keymap cached before a reconnect
  could be reused under the same layout names after its XKB options had
  changed.
- `{clipboard}` works on X11: the daemon reads the `CLIPBOARD` selection as
  UTF-8 text, including large ICCCM `INCR` transfers, and fails closed on an
  empty clipboard, a refused conversion, invalid UTF-8 or a timeout. The
  read runs on its own thread, so an X server that stops answering cannot
  hold it past its deadline, and at most two such threads exist at once.
  Answers to other requests and `INCR` transfers announcing more than the
  limit are refused. The X11 end-to-end harness gains clipboard scenarios,
  including owners that refuse, never answer, stall or disconnect partway
  through a transfer, serve invalid UTF-8, or exceed the limit.

- On GNOME, the daemon no longer polls the Shell extension for the keyboard
  layout twice a second while nothing needs it: the poll stops after 30 s
  without a layout request, and the first request after that waits for a
  fresh read. The control service, which only types for quick insert and
  hotkeys, measured 0.65% idle CPU with the old poll.
- A `regex_keystroke` benchmark measures the per-keystroke cost of regex
  triggers (about 1 µs at the default buffer with 64 regex triggers); results
  are in docs/BENCHMARKS.md.
- uinput output checks a replacement against the character map for the
  current Caps Lock state. Preflight checked the normal map while typing
  used the Caps Lock map, so with Caps Lock on, a layout whose two maps
  differ could erase the trigger and then stop at a character it could not
  type. The layout, Caps Lock and every character are now checked again
  immediately before the trigger is erased, which turns the text into the
  exact keystrokes for that layout and lock state. Typing stops if the
  layout changes before any keystroke, or Caps Lock does (checked before the
  first keystroke after the erase and every eighth one after). Raw key
  events cannot be atomic: a stop leaves the erased trigger and any typed
  text in place, and the error says so.
- On GNOME with IBus, the settings app no longer says it cannot verify the
  active input source: the GNOME Shell extension now answers
  `wayexpand-gui`, which it refused before, so the app's check always came
  back unknown while `wayexpand doctor --gnome` passed. Takes effect after
  the updated extension is installed and you log out and back in.
- The settings app no longer judges snippets by the control service's
  8-character keystroke limit. That service only types quick insert and
  hotkey output; automatic expansions go through IBus, which inserts whole
  text.

- Espanso Hub search results show how each package converts (snippets kept
  and left out, and the main reasons), worked out once when the hub copy is
  added. Hub import now drops all duplicate triggers in one pass, so packages
  with hundreds of duplicates (such as `air-codes`) convert, and adding a hub
  copy no longer spends minutes revalidating one package per duplicate.
- `scripts/test-ibus-e2e.sh` also switches input sources while a terminal
  trigger is held and checks that ibus-daemon commits the held text; unit
  tests cover configuration reloads and fields turning sensitive while text
  is held.

- The IBus engine now refuses replacements containing control characters
  other than line breaks and tabs, like every other output route. Before, an
  Escape in a replacement was committed as text, and in terminal preedit
  `terminal_paste_allow_multiline_typing` let it through.
- A libei worker that closes while a passed-through key is still pressed
  (for example after a timeout between a modifier's press and release) now
  releases it, instead of leaving it held until the compositor drops the
  device.
- The Espanso Hub conversion cleanup guard is disarmed instead of leaked
  with `mem::forget`.
- `scripts/test-ibus-e2e.sh` checks terminal preedit against a real
  ibus-daemon: a trigger expands, and held text is committed at FocusOut and
  Reset without the client's help.

- When the compositor withdraws the input method because another one (such as
  Fcitx5 on Omarchy) holds the seat, the daemon now records
  `input_method_unavailable` instead of `transport_lost`, and `wayexpand why`
  reports `WX-IM-TAKEN-001` with how to resolve it.

- `wayexpand doctor` reports the optional Fcitx5 direct-commit bridge:
  whether Fcitx5 runs, whether a compatible bridge answers, and whether the
  setting and the current output route use it (JSON: `fcitx5`).
- Fleet layers with more than about 2,000 snippet files failed to reload:
  loading creates a `.<file>.wayexpand.lock` beside each file, and those
  counted against the 4,096-entry directory limit. Lock files now have
  their own limit, so the documented 4,096 files load and reload.
- Espanso Hub packages: add an offline copy of the hub with `wayexpand
  library add https://github.com/espanso/hub --name espanso-hub`, then
  `wayexpand pack search`, `pack inspect espanso:<package>` and `pack install
  espanso:<package>[@<version>]`. Only each package's manifest and match file
  are checked out; matches go through the strict importer, so anything that
  would run a command or needs a feature WayExpand lacks is left out and
  listed. Converted packs are ordinary unsigned packs (`espanso.<package>`)
  that keep every install check, and converting a package twice gives the
  same fingerprint.
- Espanso import: `word: true` now converts to the word-boundary match mode
  instead of being reported as unmapped (and dropped under `--strict`);
  `search_terms`, and the `name` and `parent` labels of older hub packages,
  are accepted as metadata.

- libei: when an output request times out, the abandoned session worker
  now stops at its next key instead of finishing the expansion, which could
  otherwise land in the middle of a replacement session's output.
- GNOME: the daemon's keyboard-layout poller reuses one D-Bus connection
  instead of opening and authenticating a new one twice a second. That
  churn cost about 1.3% CPU while idle, plus work in GNOME Shell.
- The daemon no longer rebuilds its full status up to every 2 ms while
  non-atomic output is pending; after the first pending turn it refreshes
  at the ordinary once-a-second cadence.
- IBus can expand in terminals (experimental, opt-in): with
  `ibus_terminal_preedit = true`, a field that reports the terminal input
  purpose (Ptyxis, GNOME Terminal and other VTE terminals) holds a possible
  trigger as preedit and commits the replacement instead of deleting text the
  terminal never reports. Command and cursor-placing snippets are refused
  there; line breaks also need `terminal_paste_allow_multiline_typing`. The
  GNOME acceptance test checks it in a VTE terminal through both of GTK's
  input paths. `wayexpand ibus status` no longer suggests the refused
  `--terminals` route.
- `scripts/test-wayfire-e2e.sh` and `scripts/test-cosmic-e2e.sh` accept
  `E2E_HEADLESS=1`, so they run without a GPU or a desktop session (COSMIC
  nests in a private headless Weston). COSMIC's simulated-capture run now
  checks that keystroke output is refused while the focused surface cannot be
  identified, instead of waiting for a route that is blocked by design.
- Editor and coding-agent support (SE-007): `wayexpand schema --json-schema`
  prints a JSON Schema for `expansions.toml` (also shipped as
  `schemas/wayexpand-config.schema.json` and installed under
  `/usr/share/wayexpand/schemas/`), and tests keep it identical to the
  fields and enum values the parser accepts. `wayexpand agent-skill [--install
  DIR]` prints or installs a `SKILL.md` that teaches agents to edit,
  validate, import and diagnose snippets without typing text or running
  snippet commands. `wayexpand schema` now lists every settings field; its
  old list had fallen behind.
- Snippet groups (SE-006): snippets take a `group`, and `wayexpand group
  list|enable|disable|toggle` switches a whole group via
  `settings.disabled_groups`, independent of profiles. Switched-off snippets
  keep their own `enabled` state, are left out of the matcher and of
  `{{snippet:...}}` includes, and `wayexpand explain` names the group.
  Triggers stay unique across groups, so enabling one can never invalidate
  the library, and content packs cannot switch groups off. The GUI editor
  has a Group field.
- Regex triggers: with `match_mode = "regex"`, the trigger is a regular
  expression matched against the end of what was typed, and its named
  groups fill `{{capture:NAME}}` in the replacement (SE-005). Matching is
  linear-time and runs only when no literal trigger completes; a match that
  may begin in evicted text, or that several regex triggers share, fails
  closed. Patterns are bounded (64 per
  library, 512 bytes, 256 KiB compiled), and regex snippets stay static: no
  aliases, case propagation, commands or forms. The GUI editor, the TUI and
  `wayexpand set-mode` know the new mode.
- Date variables take an IANA time zone: `{{datetime@America/Denver}}`,
  `{{time+1d@Asia/Tokyo}}`, `{{date@Europe/Berlin:%H:%M}}` (SE-009). Zones
  come from the system tz database (`tzdata`, now a recommended package and a
  build dependency for the tests); an unknown zone is a validation error.
- Compositor detection checks the Sway, Hyprland, niri and miracle-wm IPC
  sockets, and a GNOME or KDE desktop name, against the process serving this
  session's Wayland display (WX-1218-02). An endpoint or label shown to
  belong to another compositor, as when a nested session inherits its
  parent's, no longer selects that compositor's window tracker or layout
  source. When either side cannot be identified, the earlier checks decide as
  before. KWin counts when its display socket comes from its wrapper process.
- `scripts/test-wayfire-e2e.sh` and `scripts/test-cosmic-e2e.sh` accept
  `E2E_HEADLESS=1`, so they run without a GPU or a desktop session (COSMIC
  nests in a private headless Weston). COSMIC's simulated-capture run now
  checks that keystroke output is refused while the focused surface cannot be
  identified, instead of waiting for a route that is blocked by design.
- Wayfire: `wayexpand setup` offers to turn on the two settings WayExpand
  needs under `[workarounds]` in the `wayfire.ini` Wayfire loaded
  (`enable_input_method_v2` and `keep_last_toplevel_activated = false`)
  (WX-1216-07). It changes the file only after you agree, at an interactive
  terminal, backs it up to `wayfire.ini.bak` first, changes only the values
  and lines it needs (line endings, comments and spacing are kept), does not
  overwrite a file edited meanwhile, and leaves a symbolic link alone with
  instructions. Nothing is offered when you choose a route that does not use
  the input method, and a non-interactive setup only prints the lines.
- evdev capture asks the kernel for `CLOCK_BOOTTIME` key timestamps, which
  keep counting through suspend, and does not match a key read more than a
  second after it was pressed, as after the daemon was stalled or the system
  resumed. Such a key still updates modifier state, and a stale press or
  autorepeat ends the trigger being typed, since the application received it.
  The new status counter `evdev_stale_key_events_total` (status schema 46)
  and `wayexpand debug` report them. Keyboards that refuse the clock are not
  judged.
- Date variables take an IANA time zone: `{{datetime@America/Denver}}`,
  `{{time+1d@Asia/Tokyo}}`, `{{date@Europe/Berlin:%H:%M}}` (SE-009). Zones
  come from the system tz database (`tzdata`, now a recommended package and a
  build dependency for the tests); an unknown zone is a validation error.
- Compositor detection asks which process serves the session's Wayland
  display (the socket's kernel peer credentials) before trusting another
  compositor's endpoint. An inherited `LABWC_PID` counts only if that labwc
  owns this display, so a nested session no longer follows its parent labwc
  (WE-1217-02). With no desktop metadata, KWin or GNOME Shell is chosen only
  if it serves this display; the IBus service used to take whichever of the
  two answered first (WE-1217-01). `Compositor::resolve` reports why a
  session is unresolved: missing metadata, conflicting endpoints, or an
  endpoint it could not confirm.
- niri: the last focus check before non-atomic output reads the window and
  overview state from one event-stream snapshot and refuses an incomplete or
  ambiguous one; separate requests could straddle a focus change.
- One parser in `wayexpand-core` (`DesktopName`) recognizes desktops from
  `XDG_CURRENT_DESKTOP` for backend selection, the IBus service, setup,
  `doctor` and the GUI (WE-1216-14). It compares whole components, so a name
  that only contains "wayfire" no longer selects Wayfire's tracker.
- The IBus service resolves its window tracker exactly as the daemon does, so
  a nested session with inherited compositor variables no longer follows its
  parent's windows (WE-1216-17). IBus checks use the shared desktop-name
  parser (WE-1216-16).
- niri focus checks reject a window list with a malformed or duplicate record,
  and malformed focus events, instead of skipping them (WX-1216-01).
- Window-tracker discovery names the Sway, Hyprland, niri, COSMIC, labwc and
  Wayfire trackers; it used to say only KDE and GNOME had one.
- The uinput route honours the configured layout fallback it is given on
  every desktop without a live layout provider.
- The backend explanation names the focused-window tracker in use instead of
  "not shipped" outside KDE (WE-1216-09).
- When maximum-compatibility setup finds no output, it names the explicit
  `evdev-uinput` route if this session and policy allow it (WE-1216-04). It
  never selects uinput itself.
- The niri and labwc end-to-end harnesses run headless (`E2E_HEADLESS=1`).
  niri's types into the compositor hosting it: niri 26.04 does not pass
  virtual keyboards through the input-method grab (WE-1216-02). That typist
  supports other XKB layouts, AltGr and dead keys, and `--layout` runs
  German, French and layout-switch capture scenarios (WE-1216-13). Sway and
  labwc run the same scenarios with `--layout` (WE-1216-20).
- A trigger may contain a character typed with a dead key or Compose sequence,
  such as `;rêve`, on the input-method route; composing used to discard the
  trigger typed so far (WE-1216-15). A cancelled sequence's leftover text
  ends the trigger instead of completing it, and a focus change discards the
  sequence (WE-1217-03). Composed text typed right behind a key still being
  passed through now reaches the application after that key, not before it
  (WE-1217-04).
- A dead key typed with AltGr or Shift (`~` on many layouts) composes when the
  modifier is released before the next letter; releasing AltGr used to cancel
  it, and Shift could stay held in the application.

- An unattended GNOME setup finish requires a complete preflight report
  (WX-1213-24). The checks a GNOME report contains, and what an unattended
  finish needs of each, are one table in `backend-ibus`
  (`GNOME_SETUP_CHECKS`) shared by the CLI and the GUI: a missing check, an
  unknown extra one, or a safety prerequisite (`tools`, `gnome-session`)
  that is not an explicit pass opens the review. The GNOME end-to-end test
  checks a live report lists exactly those checks.
- The one-time login entry is published with a single no-replace rename of
  the complete, synced file (WX-1213-25). The fallback that created it in
  place, visible half-written and deleted by path on a failed write, is
  gone; hard links are no longer used.
- Each setup pause is a transaction with a random id, recorded in its
  marker and login entry and passed as `--finish-setup CONFIG
  --transaction=ID` (WX-1213-26). A delayed launch from a cancelled pause's
  entry neither removes nor continues a newer pause of the same
  configuration.
- Setup continuation markers are read once (WX-1213-27): opened without
  following links, checked as a private user-owned regular file through the
  open file, size-bounded and parsed into one snapshot that supplies the
  pending state, transaction and plan.
- Setup continuations moved to `~/.local/state/wayexpand/setup-resume/`
  (marker v4), so a read-only configuration directory works, and a
  configuration keeps its identity when its file, a dangling link to it or
  its directories come into existence or disappear (WX-1213-28). v3 markers
  beside the configuration (unreleased) are not resumed.
- The GUI explains why it cannot reopen after login (another
  configuration's setup holds the entry, a filesystem that cannot hold it
  safely, a permissions problem) in a notice that stays until closed,
  instead of one generic warning (WX-1213-29).
- README install guidance is generated from the release-status manifest
  (WX-1213-35): the status row, the install table and the PPA section no
  longer recommend the PPA while its packages are behind.
  `scripts/check-ppa-revision.py` reports the commit compiled into each
  published PPA package and how far it is behind `main`; today both series
  serve `a97d37aede5d` (8 December), 191 commits behind.
- Fix the Ubuntu PPA build (WX-1213-08). Since 8 December the publisher's
  `git fetch` and `git push` ran in the project checkout instead of the
  vendored publication tree, so every sync pushed GitHub main to
  `launchpad-vendored` and Launchpad stopped at `debian/rules clean` with
  "missing or invalid build revision". The PPA kept serving the 8 December
  1.3.7 snapshot. The workflow test now publishes to a local repository and
  checks the branch carries `vendor/` and the revision stamp.
- GNOME setup continuations are bound to one configuration (WX-1213-07).
  The marker was shared by every configuration in a directory, so pausing
  setup for `work.toml` showed as pending for `personal.toml`, and
  cancelling one cleared the other. Each configuration now has its own
  marker, stored next to the configuration file with every symbolic link
  resolved, and named after and recording a SHA-256 of that resolved path,
  so a link in another directory, a chain of links or a relative path
  reaches the same continuation (WX-1213-17). Markers from earlier
  versions are not resumed.
- The one-time login entry records the same configuration identity, so
  cancelling or finishing setup through any path to a configuration
  removes its entry (WX-1213-18). Only one setup reopens WayExpand at
  login: setup for another configuration no longer replaces the entry of
  a setup that is still pending, and says which configuration holds it;
  an entry left by a finished or cancelled setup is replaced (WX-1213-19).
- On a filesystem without no-replace renames, the one-time login entry is
  not added, and an existing one is left in place with instructions,
  instead of being checked and deleted in a way that could remove a file
  swapped in meanwhile (WX-1213-09). When WayExpand cannot remove the
  entry, the GUI shows a notice that stays until closed, also on the
  library recovery screen and when the background runtime fails to start
  (WX-1213-21).
- The GUI validates a setup preflight report as a whole (current schema,
  well-formed checks, no repeated check ids) before reading anything from
  it; a malformed report opens diagnostics instead of the setup review
  (WX-1213-14, WX-1213-20).
- README and packaging docs: package availability refreshed for the 1.3.7
  release (WX-1213-15). The release-status manifest records each PPA
  series' source snapshot date and latest build result, and a series can
  be called current only while its builds succeed (WX-1213-22).
- Library intake runs git with automatic gc and maintenance off. git ran
  them detached after a fetch, beyond the process-group kill and resource
  limits, and a repack could delete a pack while intake measured it,
  failing the add with a bare "No such file or directory" (WX-1213-23;
  about 1 in 50 parallel test runs before, none in 300 after).
- Espanso import is pinned by golden fixtures covering YAML that parsers
  disagree on, so a YAML library upgrade cannot change imports unnoticed.
- The one-time GNOME login entry now reopens WayExpand with the
  configuration whose setup paused, so a custom configuration is resumed
  instead of the default one. Finishing, cancelling or opening another
  configuration leaves its entry alone. Paths that would need escaping in a
  desktop entry are refused (WX-1212-01). The entry is published only with operations
  that fail when a file exists (a hard link, or an exclusive create where
  the filesystem has no hard links), and removal moves whatever is there to
  a private name and deletes it only if it is the matching WayExpand
  entry, putting anything else back without replacing a newer file. A
  launch from the entry removes only its own configuration's entry, once.
- Finishing a paused setup after login skips the review only when the plan
  recorded with the pause (IBus route, `compatibility_mode`, `--terminals` /
  `--evdev-apps` coverage and exact build: version and commit, versioned
  format) matches what it would run and the setup check shows no problem setup cannot
  fix by itself; otherwise the review opens and names it (WX-1212-03). The
  check fails closed: a report that is not a GNOME report, is empty or
  malformed, has an unknown state, or lacks passing `tools` and
  `gnome-session` checks always shows the review. A build without a known
  commit never skips it.
- **Log out now** reports when `gnome-session-quit` fails and says how to
  log out from the system menu (WX-1212-04).
- IBus checks carry a typed `remediation`; `install_package` is read from it
  instead of comparing the human-readable fix text (WX-1212-05).
- The GUI detects the compositor once at start, and its tests pin it, so they
  give the same results under GNOME, KDE, Sway or headless CI (WX-1212-06).
- `wayexpand upgrade --check` on GNOME reports `not_installed` or
  `not_in_use` instead of `unknown` when no WayExpand extension is installed
  or loaded, and `update_required` (run `wayexpand setup`) when the
  installed per-user copy is an older build than the package bundles, which
  a logout alone would load again. In the GUI, **Check again** while
  another task runs keeps the review's findings instead of clearing them.
- `wayexpand ibus status --json` (and the IBus route in `doctor --json`)
  adds `install_package` to a failed `tools` check when the fix is
  installing `ibus`: the package manager, package and exact command. The
  GUI reads it instead of parsing the human-readable `fix`, offers
  **Check again** next to the copy button, and re-runs the setup checks by
  itself when you return to the window after copying the command.
- First-time GNOME setup no longer stalls at the required logout. When setup
  pauses so GNOME can load the WayExpand extension, the GUI shows a
  **Log out now** card instead of a setup failure report, and a one-time login
  entry reopens WayExpand after the next login to finish. The card's
  **Continue setup automatically after login** checkbox controls the entry,
  and **Remind me later** hides the card for now. The entry runs only in GNOME
  sessions, is added only for the first pause of a continuation, and is
  removed as soon as WayExpand opens (even on the recovery screen), setup
  finishes, or the continuation is cancelled. Only setup's exact pause line
  shows the logout card; a failure that merely suggests logging out still
  shows its report. Finishing skips the review dialog only
  when replacement consent was already saved before the logout and no
  administrator step is needed. The resume card, logout message and
  replacement-consent checkbox use plainer wording in English, German and
  Indonesian.
- GNOME rollback now reads the extension's user-switch counter before it
  checks the active source, and Shell enforces that counter on the
  activation, so a layout switch made at any moment after the check is kept.
  When the extension cannot vouch for user switches, rollback activates
  nothing and leaves recovery to the user (WX-1211-49).
- GNOME rollback re-reads the active input source just before it writes the
  restored source list, so switching back to WayExpand at that point stops
  the removal. That read comes before the final source-list comparison, so
  a list change made meanwhile is not overwritten either. GSettings has no
  conditional write: a change in the moment between that comparison and the
  write is still not caught, and manual recovery stays the fallback.
- Manual rollback instructions now follow the automatic order (switch away
  first, then remove WayExpand), name layouts as GNOME shows them (for
  example "German (no dead keys)") instead of `xkb:de+nodeadkeys`, and carry
  the stable ID `WX-GNOME-INPUT-SOURCE-MANUAL-001`. The GUI's setup report
  then offers **Open keyboard settings** (WX-1211-50).
- The GUI's version check reads `gnome_extension_runtime`: when GNOME Shell
  still runs the previous extension build it offers **Log out now** or
  **Later**, and an unreadable state is never reported as current
  (WX-UX-001).
- PR CI's concurrency lane now also triggers for the CLI, GUI, TUI, backend
  selection, GNOME window backend, action broker, broker crates and process
  supervisor, matching every package in the stress matrix; a test keeps the
  matrix and the classifier in step (WX-1211-51).
- GNOME rollback after a failed setup no longer overwrites layout changes
  made while it runs. It activates the previous source through its own
  freshly verified Shell context (owner, extension build and instance),
  only while the source it expects is still active. It then re-reads the
  source list, recalculates the removal against the latest list, and writes
  only if the list is unchanged, retrying up to three times. If it cannot
  finish, it names the previous source and how to restore it by hand.
- `wayexpand upgrade --check` reports whether GNOME Shell still runs an
  older build of the WayExpand extension (`gnome_extension_runtime` in
  JSON) and that a logout loads the new one. Expansion keeps working until
  then.
- CI runs the concurrent stress, seeded fault and daemon soak jobs on pull
  requests that touch the daemon, the core engine or the capture and output
  backends, not only on pushes.
- The GNOME window tracker now finds GNOME Shell's extension-management
  interface on GNOME Shell 50, which serves it only at `/org/gnome/Shell`.
  Before, `doctor`, `setup` and the daemon queried only
  `/org/gnome/Shell/Extensions`, so on GNOME 50 they could never confirm,
  enable or roll back the WayExpand extension, and `app_filter` snippets
  never matched. Both paths are now tried, in the same order as the
  end-to-end scripts.
- `wayexpand setup` on GNOME no longer rolls back a freshly installed
  extension when GNOME Shell refuses to enable it because the extension was
  installed after this login. Setup keeps the installed copy and reports
  `not-loaded-this-session`, asking for one logout and login, instead of
  removing the files the next login needs.
- GNOME setup's activation context now also pins the loaded extension
  instance. Activation checks the Shell owner, the extension build and that
  instance, so an extension reloaded or replaced without GNOME Shell
  restarting is refused before anything is activated. Every activation
  request made through the context names that instance, and GNOME Shell
  enforces it in the same main-loop turn as each attempt. This holds
  whether or not the extension can vouch for user switches: the new
  `ActivateInputSourceInInstance` method replaces the unfenced fallback,
  and the extension's `InputSourceSwitchProtocol` is now 2, so an
  extension still loaded from before the upgrade is refused until you log
  in again. Setup also revalidates the context just before activating,
  even when WayExpand was already registered.
- GNOME setup reads, modifies and writes the input-source list with no
  D-Bus round trip in between. It writes only if the list is unchanged
  since it was read, retries up to three times, and otherwise stops without
  writing. This is best-effort conflict detection, not an atomic update:
  GSettings has no compare-and-set, so a layout change that lands in the
  moment between setup's last check and its write can still be
  overwritten.
- Rollback after a failed GNOME setup undoes only what setup itself did. A
  journal records whether setup wrote the WayExpand source and whether it
  requested activation, each as not attempted, uncertain or applied. A
  WayExpand source you registered or activated yourself during setup is
  left alone; an uncertain change is undone like an applied one.
- `recovery_withdrawals_unconfirmed` now also counts copies withdrawn by
  `recovery-discard`, and copies kept on an item whose other text is still
  held, each once. Withdrawals count from the moment they are made: a
  discard's copies are watched before it waits on them, and the sweeper's
  batch stays visible while it waits. A discard also wakes the sweeper.
  `recovery_withdrawals_tracking` becomes `degraded` once
  any withdrawal went unwatched, so a zero count is not read as proof that
  every cancelled session ended.
- When organization policy drops one text of a recovery item, that text's
  pending copy is cancelled at once but stays on the item until it ends. A
  later discard of the remaining text still warns if that copy offered the
  text.
- Recovery copies withdrawn on expiry, eviction or a policy change that do
  not confirm stopping in time are now watched until they end, without being
  waited on again. `status` reports `recovery_withdrawals_unconfirmed` and
  `recovery_withdrawals_untracked_total`, and `wayexpand doctor --json`
  reports them under `daemon.recovery_withdrawals`.
- GNOME setup binds the input-source change to one verified Shell instance
  and extension build. It checks them again immediately before changing
  GNOME's source list, and activates only through that Shell. A failed
  rollback now names the source to restore by hand.
- An extension with a newer switch protocol than WayExpand now gets "update
  WayExpand" advice. Before, it got the "log out and back in" advice meant
  for an old extension.
- Setup now refuses to switch GNOME's input source through a loaded
  WayExpand extension that predates the switch protocol. That older
  extension can only activate unconditionally, with no deadline in Shell.
  Setup checks this before it registers anything, and the error says to log
  out and back in so the installed extension loads.
- A recovery copy's clipboard exposure is now read only after its session
  is seen to have ended, and before its ticket is forgotten. A copy that
  offers the text and ends at that moment is no longer missed.
- Documented what cancelling a recovery copy guarantees. A copy cancelled
  before it began publishing never sends its selection. One that had begun
  is always counted as possibly offered. Only `copies_withdrawn` means the
  copy has stopped.
- Fixed a race in a clipboard withdrawal test that failed CI's concurrent
  stress job.
- Withdrawing a recovery copy no longer waits for that copy, even while it
  is writing its clipboard selection. Cancellation and the copy's progress
  now share one atomic state, so a withdrawal returns within its time limit.
  A copy caught mid-write is reported as possibly offered, and as
  unconfirmed if it does not stop in time. The global recovery lock is never
  held while waiting for a copy.
- A selection write that fails part-way is recorded as uncertain, and such
  a copy never reports success. A copy reports success only if it confirms
  clipboard ownership before any withdrawal, so a withdrawn copy cannot
  report "copied".
- Discard replies add `texts_offered_earlier`. It counts discarded items
  whose text was offered by a copy that has since ended, so that earlier
  clipboard exposure is still reported. `copies_already_offered` now also
  counts ended copies. The CLI and GUI warn in both cases.
- `wayexpand recovery` warns on standard error when `--id` is given without
  `--instance`.
- A recovery copy now sets and sends its clipboard selection under the
  same lock that withdrawing takes. A withdrawal that returns first means no
  selection request was ever sent, so a discarded copy can no longer replace
  the clipboard afterwards. Copies track three stages separately: allowed to
  publish, request sent, and ownership confirmed.
- Retrying an unconfirmed recovery copy keeps the earlier copy's
  cancellation handle until that copy has stopped. A discard right after the
  retry withdraws and reports both copies.
- A text that expires, is evicted or is no longer allowed by policy has its
  pending copy cancelled at that moment. The background sweeper now only
  waits for the copy to confirm it stopped.
- `wayexpand recovery copy-*` and `discard` accept `--instance TOKEN`, the
  `instance` from `recovery status --json`. A request from before a daemon
  restart is then refused with a specific message instead of acting on a
  different item.
- The GUI now shows both discard warnings when both apply (a copy that did
  not confirm stopping, and text already offered on the clipboard). It no
  longer reports a discard that removed nothing as a success.
- Documented that a GNOME extension older than the switch protocol, still
  loaded before a new login, gets no Shell-side activation deadline.
- GNOME input-source activation fixes the deadline it gives GNOME Shell
  once, at the start, from the same deadline as WayExpand's own. Before,
  time spent connecting to the session bus was not deducted, so Shell could
  still switch the source after WayExpand had reported the activation as
  unconfirmed. Activation requests, and extension enable and disable, now
  go to the unique bus name of the Shell that WayExpand verified, not to
  `org.gnome.Shell`, so a service that takes over the name in between never
  receives them.
- A recovery copy and its withdrawal now decide atomically which came first.
  A withdrawn copy can no longer put the text on the clipboard after its
  last check, and a withdrawal that comes after the offer reports it in
  `copies_already_offered`.
- A recovery copy whose result never arrived is now `unconfirmed`, not
  `failed`. It keeps its cancellation handle until its clipboard session is
  known to have stopped, so a discard, expiry or retry still withdraws a
  session that might yet finish. A retry stops it before starting again.
- `recovery-status` reports a per-run `instance` token. The GUI sends it
  with copy and discard, and the daemon refuses (`stale-instance`) requests
  that name another run. Item IDs restart at 1 after a daemon restart, so a
  GUI left open could otherwise act on a different item with the same ID.
- Expiry, eviction and policy changes now withdraw all pending recovery
  copies at once, under one shared wait, as an explicit discard does.
- The GUI now shows the result of a recovery discard, including copies that
  did not confirm stopping and texts that had already been offered on the
  clipboard.
- Withdrawing a recovery copy (on discard, expiry or a policy change) no
  longer goes through the clipboard copy service. Before, a withdrawal could
  deadlock that service, and its 1-second limit did not bound waiting to
  submit the request. The copy's cancellation handle is now made and stored
  with the recovery item before the copy is dispatched. Cancelling sets it
  directly, and the copy checks it immediately before it offers the text.
  So a discard that races the start of a copy still stops it. `wayexpand
  recovery discard` reports copies that had already offered the text, which
  a clipboard manager may have kept.
- Refusal notices are sent to the notification service's verified unique
  bus name rather than its well-known name. A service that restarts between
  the check and the notice can no longer receive the old instance's
  replacement ID: WayExpand submits a fresh notice to the new instance.
- The setup lock is now released explicitly when setup, recovery or a login
  refresh finishes. An flock lock belongs to the open file description, and
  a process spawned at the same moment shares it until it starts its
  program, so the lock could stay held briefly after the holder finished and
  a following setup was told another one was running. Found by the
  concurrent stress job.
- Input method v2: a replacement now refuses when the input context changed
  after the trigger was matched (focus moved, the field was deactivated, or
  it became sensitive), even if the newly focused field also ends with the
  same trigger. Previously, a focus change and the new field's report
  arriving together while the input method settled its output or waited for
  a lagging report could delete the trigger text in the wrong field.
- GNOME: switching input sources (for example to WayExpand's IBus source
  during setup) is now confirmed by watching GNOME's active source rather
  than by a single read after the request: three reads in a row must show
  it. GNOME can reload its input-source manager just after activating a
  source, when the source list was changed or IBus became ready, and
  restore the previous one. WayExpand then requests the source again (up to
  three times) and, if GNOME keeps restoring it, says which source it ended
  on. It requests again only when the WayExpand GNOME Shell extension shows
  the user made no switch meanwhile (it counts the interactive switches
  from the keyboard shortcut and the panel menu, which GNOME's reload does
  not make). So a user who switches back to their previous layout during
  setup is not overridden; with an extension that cannot tell, WayExpand
  does not request again. The extension follows the same rule in its own
  retries while GNOME is still registering a source or starting IBus: a
  user switch stops them and is reported. Every request, retries included,
  carries the switch count WayExpand took before the first one, and GNOME
  Shell checks it in the same step as the activation, so a switch made
  between WayExpand's check and its next request is not undone either.
  Shell also gets WayExpand's deadline, as an absolute monotonic time: a
  request it handles late (its main loop was busy), or a retry that comes
  due late, activates nothing and is reported as expired. Shell's deadline
  ends 250 ms before WayExpand stops waiting, so nothing is switched after
  WayExpand gave up. The count only vouches for "no switch" while
  every source is watched; a source it cannot watch, or a replaced input
  source manager, makes it unavailable. Each count is tied to the
  extension instance that kept it, so a count from before the extension
  was reloaded never matches one from after. WayExpand uses the count only
  when the extension advertises the switch protocol
  (`InputSourceSwitchProtocol` = 1); without it, it makes one
  unconditional request and no retry. An extension that advertises the
  protocol but lacks the conditional method is reported as an error,
  never answered with an unconditional activation. A source someone else
  switched to meanwhile is left as chosen and reported, never overridden. The whole switch is
  bounded by one 12-second deadline, set before WayExpand looks for GNOME
  Shell, split between connecting and each call so neither can overrun it,
  and checked after every D-Bus call, so a result that arrives late,
  including the last confirming read, is reported as unconfirmed rather
  than as success.
  A source GNOME has not registered yet, or whose IBus engine is not ready,
  is reported as not available yet instead of as a failed activation.
- Input method v2: an expansion is no longer refused because the field's
  report lags behind characters the input method has just committed. When
  the field answered a commit later than the 50 ms pacing wait, an answer
  to an older commit could replace the tracked text, so the trigger seemed
  missing and the expansion was refused with the trigger left in place.
  Before refusing, the input method now keeps reading the field's reports
  for up to 500 ms after its last commit. It still refuses if the field
  never reports the trigger, focus changes, or newer typing follows it.
  Found by the focus-transition stress scenario on CI's Sway runner.
- Input method v2 on Sway and other wlroots compositors: typed keys and
  replacements are no longer silently dropped when several are sent in quick
  succession. Each `commit` must carry the serial of the compositor's latest
  `done`, and wlroots ignores a stale one. Previously, keys replayed after
  matching and the replacement that followed could all be sent on one
  serial, so the last characters of a trigger and the expansion were lost
  while the daemon counted them as delivered. Output is now held until the
  previous commit is answered (up to 50 ms for a client that never answers),
  coalesced, and discarded at focus boundaries.
- `wayexpand install-check` reports the ExecStart check for a systemd unit
  that is not loaded as `unavailable` instead of a second `fail`, so the
  real cause (the unit is not loaded) is the one reported. Carried over
  from the superseded PR #329.
- New shared e2e scenario `unicode-exact-or-refused` checks German umlauts,
  a combining accent, an emoji and CJK on every output route, and fails
  unless each replacement arrives exactly or is refused with the trigger
  intact. Unlike `unicode-insertion`, it is never reported as unverified on
  routes without full Unicode.
- `wayexpand doctor`, `wayexpand setup` and the GUI diagnostics now report
  a keyboard on the selected seat whose event device is inaccessible even
  when another keyboard is readable, for example an external keyboard next
  to a working laptop keyboard. An inaccessible device that cannot be
  identified next to a readable keyboard is reported as `partial_unverified`
  rather than full access. The warning appears only when the route reads
  `/dev/input` (the daemon captures through evdev, or the evdev service is
  enabled). The evdev capture loop's periodic rescan now takes the full
  inventory, so a keyboard plugged in later without access is reported too,
  through the new status field `evdev_keyboard_access`. Doctor JSON adds
  `capture_readiness.keyboard_access` (`available`, `partial`,
  `partial_unverified`, `permission_required`, `detection_incomplete` or
  `none`) and `capture_readiness.raw_capture_route_selected`. Capture keeps
  working on the readable keyboards.
- New e2e scenario `focus-transition-stress` (KWin, Sway, niri, Hyprland,
  labwc and Wayfire; a `-withheld-identity` variant on COSMIC) switches
  focus between two applications in seeded random rounds. Stable rounds
  type only after the compositor and WayExpand's tracker agree on focus,
  and must give the exact outcome: the unscoped snippet and the snippet in
  its own app expand, the scoped snippet in the other app does not.
  Transition rounds type 0–299 ms after the focus change and may fail
  closed; their counts are reported separately. Any round fails on output
  in the other field, partial text, or an acknowledged expansion with the
  trigger unchanged. `E2E_FOCUS_STRESS_SEED` replays a run's round plan
  (the seed is printed); `E2E_FOCUS_STRESS_ROUNDS` sets the round count
  (default 12).
- uinput output no longer pauses because a keyboard-like device without a
  Caps Lock indicator is attached next to a normal keyboard. A device that
  cannot send any key the active layout maps to a lock is ignored. On KDE
  Plasma and GNOME, which keep one keyboard state per seat and mirror it to
  every keyboard's LEDs, a lit or unlit Caps Lock LED is authoritative.
  Elsewhere, a lock-capable device without an indicator still pauses output.
  Devices that are not full keyboards but can hold a modifier or change a
  lock (a Shift pedal, a macro pad with Caps Lock) are now checked too, so a
  modifier held on one pauses output instead of being ignored.
- uinput output now honours `terminal_paste`: in listed terminals and
  `raw_capture_apps`, multi-line and long replacements are pasted through
  the clipboard instead of being refused. uinput presses the paste shortcut
  itself after checking that no physical modifier is held.
- Paste mode now switches to clipboard delivery only when the typing
  backend refused the text itself: a character the active layout cannot
  type, text over the keystroke limit, or a line break. Previously any
  preflight refusal did. A held physical modifier, a focus change, an
  unavailable layout or policy now refuses, and a lost connection
  reconnects. libei keeps clipboard delivery when its server omits the
  active layout group, because the paste shortcut uses fixed keycodes.
- A replacement refused because it contains a line break or tab (uinput,
  or a terminal with paste disabled), or a character the active layout
  cannot type on uinput, now shows the refusal notification with its
  "Copy snippet" action. Nothing is erased or typed. Status reports
  `output_last_unsupported: "control-characters"` for line breaks and tabs.
- When output stops after it started (for example, clipboard ownership
  changes after the trigger was erased and restoring the trigger is not
  safe), the daemon now shows a notification that the trigger may be gone
  and the snippet missing or incomplete. It offers **Copy snippet** and
  **Copy trigger**; each copies only when pressed, and nothing is replayed
  automatically. `refusal_notifications = false` turns the notification off.
- Refused and interrupted snippets stay recoverable without the
  notification: new `wayexpand recovery status|copy-snippet|copy-trigger|
  discard` and a **Recover a snippet** card in the GUI diagnostics. This also
  works when notifications are off, dismissed or replaced by a newer one. A
  copy removes the text only after the clipboard confirms it, so a failed
  copy can be retried; before, pressing the button consumed the text even
  when the copy failed. Up to three items are kept for ten minutes, in
  memory only, and a sweeper wipes them when they expire even if nothing
  reads them again (notifications off or unreachable, GUI closed, no later
  expansion). It also wipes held texts once organization policy stops
  allowing their export. A copy still unconfirmed when `wayexpand recovery`
  stops waiting is followed up: a later confirmation removes the text and
  a failure shows in `wayexpand recovery status`.
- Snippet recovery needs `ext-data-control-v1`, so it is **not available on
  GNOME** (Mutter does not offer it). There the notification shows no copy
  button, `wayexpand recovery status` and the GUI explain why, a copy request
  returns `unsupported` instead of a generic failure, and no text is kept.
  A clipboard that is only unreachable for now (the compositor did not
  answer) is reported as temporary: texts are kept until they expire and
  copies are still attempted.
- The GUI's **Recover a snippet** card shows each item's time left. A copy
  waiting for confirmation shows as pending and cannot be started again
  until it finishes. A failed copy shows its reason and a **Retry copy**
  button, and the card refreshes by itself while a copy is pending. The
  time left counts down locally, and expired items drop off on their own.
  Each copy has an operation ID, and only the latest copy of a text can
  change its state. The daemon runs one copy of a text at a time: a second
  request from the CLI, another GUI or a notification gets the pending
  operation instead of starting another.
- A notification's copy buttons now name the recovery item they copy, and
  a click copies only the item that notification currently shows. Before,
  a notification server that kept the ID when a newer refusal replaced the
  notice could make the button copy the older snippet. Clicks on replaced
  notices, or from before a notification-service restart, copy nothing.
  Actions also count only from the notification service instance (its
  unique bus name) that showed the notice. A service that restarts between
  two notices is noticed before the next one is shown, and its successor's
  reused IDs are never replaced.
- Discarding a recovery item cancels and erases it: a clipboard copy of it
  that has not finished is withdrawn, so its text is not offered on the
  clipboard afterwards, and `wayexpand recovery discard` reports whether
  that was confirmed. Texts that expire, or that organization policy stops
  allowing, have pending copies withdrawn the same way.
- Input-method emergency pass-through now starts at half of the bounded
  deferred-input queue, leaving half the queue for the rest of a compositor
  dispatch batch after matching is suspended. Activation and hard queue
  exhaustion have separate content-free counters in source logs; a batch up
  to the queue limit is forwarded without expansion rather than immediately
  retiring the input source.
- Input method v2: a key whose pass-through was still queued when focus
  moved is no longer pressed in the newly focused field or window, so Enter
  cannot submit the new form and a queued Ctrl or Super shortcut cannot act
  on the next application. Keys the old field already received are still
  released. Modifier state held back with deferred input is tied to the
  keymap it arrived under and is never applied to a later keymap.
- Source archive builds now carry a digest of their build inputs, and CLI
  readiness accepts the running daemon only when that source identity
  matches. The clean-source CI job checks the released CLI and daemon report
  the same identity.
- Terminal-paste diagnostics now name failures for unobserved, incomplete, and
  ownership-uncertain clipboard transfers instead of reporting `none`.
- `wayexpand setup` takes its per-user lock before its first change and
  holds it through configuration, IBus, browser scope and the route switch.
  The lock lives at one path per user (the runtime directory, or the home
  directory from the password database), whatever `XDG_STATE_HOME` a
  process was started with.
- Setup writes a durable "completed" record before reporting success. If
  that record cannot be written, setup rolls the switch back instead of
  reporting success. A completed record left behind is removed by the next
  run and never undone. Journal renames and removals also flush their
  directory, so the record survives a machine crash.
- A rollback restores persistent and runtime enablement exactly. A unit that
  was enabled only for this boot no longer stays enabled for good, and
  systemd's reported state is checked afterwards.
- The login refresh works from the route setup selected: Input Method,
  global evdev, application-scoped evdev, or IBus with its control
  companion. It no longer treats the stdin test harness as a route. It
  checks readiness with the same checks setup applies to that route, so a
  daemon serving a different route cannot satisfy it.
- A WayExpand source archive unpacked inside an unrelated Git repository no
  longer takes that repository's commit or cleanliness as its own.
- A cancellation that arrives after setup's route became ready but before it
  committed now rolls the change back. One that arrives while the commit is
  being written is reported as too late, and the GUI no longer says the
  change was undone when it stayed.
- The IBus companion service waits for a desktop permission prompt as long as
  the main setup path does (20 s for the service to start, up to 120 s while
  a prompt may be open), instead of failing after 8 seconds.
- `--session-integration-status` reports installed, executed, service ready
  after login, and expansion verified as separate states. A login run counts
  as verifying persistence only once it finds this build's daemon serving
  with its configuration and an output route, not merely because the
  command returned.
- Binaries built from an unpacked source archive without Git metadata are
  identified by a digest of the source tree, so `wayexpand setup` recognizes
  a CLI and daemon built together instead of reporting that the running
  daemon is another build. A daemon built from a different tree is still
  refused. Clean Source Build in CI checks that both report the same identity.
- Setup, `wayexpand setup --recover` and the login refresh hold a per-user
  lock, so two setup runs (two GUI windows, or a terminal beside the GUI) can
  no longer recover or overwrite each other's rollback journal; the second
  one stops with a message instead.
- Switching capture routes disables the routes it replaced once the new one
  is ready, so exactly one route starts at the next login. A failed switch
  enables them again.
- A setup rollback reports the previous route restored only when it is as
  ready to expand as before: same build and configuration file, and output,
  matching and configuration working again if they worked before.
- Quick insert's focus generation now advances whenever the core focus stamp
  moves, not only when the final window differs. A focus round trip (A → B →
  A), or a window losing and regaining keyboard confirmation, that the
  daemon sees as one coalesced update still invalidates insert targets
  issued before it.
- X11 output reports a typed character or erased grapheme as delivered only
  after the X server confirms that every XTEST request for it succeeded. When
  a request fails mid-batch, progress stops at the last confirmed unit
  instead of counting keys that were only sent. Each unit is recorded before
  the periodic batch sync can confirm it, so none confirmed at that sync is
  left uncounted.
- X11 output types more characters missing from the layout than it has spare
  keycodes again: it refused to remap the spares it had already mapped, so a
  snippet with a ninth such character, or later snippets, failed after the
  trigger was erased. Remapping and cleanup now check ownership with the X
  server briefly grabbed, and an XTEST request the server rejects is reported
  instead of being discarded as an event.
- The replacement guard counts a focused window as exact only when the
  tracker confirms it owns the keyboard, not merely because it has an
  instance ID. A window that keeps its identity but loses that confirmation
  (for example a COSMIC, labwc or Wayfire toplevel while a launcher holds
  the keyboard) is treated as a focus change, so a replacement already in
  progress is refused before its next erase.
- The daemon decides whether the focused window is a verified insertion
  target from the tracker event that reported it. The tracker used to
  publish its identity source separately from the window, and the daemon
  read the latest one, which could belong to the tracker's next event: a
  window reported under a launcher or layer could be classed as verified,
  or a verified one refused. Window and identity source now travel in one
  update. Which identity sources confirm the keyboard target is an
  explicit list that every new source must be added to, instead of
  everything but three known-weak ones.
- Setup checks that the service it starts actually works. After enabling
  `wayexpand-input-method.service` or `wayexpand-evdev.service`, setup
  restarts it and waits up to 20 seconds for the daemon to report this build,
  the requested capture source, a connected capture, an output route, no
  policy block, an admitted replacement and a loaded configuration. A
  restricted application scope is reported separately so setup can continue
  to its controlled test in a compatible application. Otherwise it reports
  `SETUP RESULT: ACTION REQUIRED` with the reason instead of "Enabled and
  started". The real-application test remains the step that verifies
  insertion.
- Setup gives the systemd user service this session's environment. Run
  inside a Wayland session, it imports `WAYLAND_DISPLAY`,
  `XDG_CURRENT_DESKTOP`, `XDG_SESSION_TYPE`, the compositor IPC variables and
  `WAYEXPAND_SEAT` and an explicitly configured `LIBEI_SOCKET` where the user
  manager lacks them or has other values, and removes stale compositor
  variables only after confirming there is one graphical session. It rolls
  back imports if a later environment update fails. Users can explicitly
  install or remove a reversible XDG login integration with
  `wayexpand setup --persist-session-environment` and
  `--remove-session-integration`, or from the GUI once the first expansion
  works. At login it restarts the route the person enabled if session
  variables changed, and starts it again if it had failed, without ever
  starting another route. Where the session does not appear to run XDG
  autostart entries (standalone compositors), setup prints the line for the
  compositor's own startup configuration instead of editing it, and
  `--session-integration-status` reports whether the integration has been
  seen running since it was installed. Before, setup could recommend
  input-method-v2 from its own environment while the service could not reach
  the same display.
- A route switch by setup is a journaled transaction. Setup records each
  change (the systemd user environment, the unit's enablement, its restart)
  before making it, and a failure or cancellation reverses exactly those
  changes: the attempted unit is stopped and its enablement restored, the
  previous environment is put back with its exact values, and only then is
  the previously active service started again and checked to serve its
  previous route. A failure before the first change touches nothing. The GUI
  asks setup to stop and waits for this rollback, on cancel and on timeout,
  instead of killing it; a run killed anyway is finished by the next setup
  run or `wayexpand setup --recover`. The manager environment is read over
  D-Bus, or decoded from `systemctl --user show-environment`, so values with
  spaces, quotes, backslashes or non-ASCII characters are restored exactly.
  Time spent answering a desktop permission prompt no longer counts against
  the GUI's setup deadline, and the GUI drops the permission message once
  the prompt is answered.
- COSMIC output that types or pastes (the virtual keyboard, uinput and
  paste routes) works again. Withholding COSMIC's app identity also dropped
  the window's opaque identifier, so the daemon saw no window at all: it
  could not confirm the output target and blocked every such expansion, and
  focus moving between windows went unseen. The tracker now reports that
  identifier, with no app ID or title. App-filtered snippets still fail
  closed on COSMIC, and output stops when focus moves. The nested COSMIC
  e2e checks a snippet scoped to the focused app stays unexpanded in place
  of the app-filter focus scenario.
- Setup and the GUI find WayExpand's own programs without relying on PATH.
  `wayexpand-ibus`, the CLI the GUI runs and the GUI the GNOME picker
  shortcut starts are now looked for beside the running program first, then
  in the per-user installation (`~/.local/lib/wayexpand/current/bin`), in
  `/usr/bin` and `/usr/local/bin`, and only then on PATH. A graphical session
  need not have `~/.local/bin` on PATH, so setup started from the GUI
  reported the IBus engine missing on a per-user install. The GNOME picker
  shortcut now names a per-user GUI by absolute path.
- The GUI and CLI now agree on whether IBus can be set up. IBus readiness is
  one of `unavailable`, `installable`, `needs_registration` or `registered`,
  and every route plan uses it: an engine that is installed but not yet
  registered stays the recommended setup route (setup registers it), and its
  route assessment reports `supported: requires_action` instead of claiming
  it is registered. The GUI used to offer IBus only once the running IBus
  had registered the engine, which on a fresh per-user install it had not.
- First-run setup and diagnostics have a shorter default path: `wayexpand
  setup` presents one route and one confirmation, while `wayexpand debug`
  reports the top issue and next step. Use `--details` for full assessments.
  COSMIC now withholds app identity because its toplevel protocols do not
  establish the keyboard target, so app-scoped snippets fail closed there.
  Hyprland layer-surface refusals have a specific debug explanation. Unknown
  wlroots compositors are not granted virtual-keyboard pass-through based on
  protocol discovery alone.

- The per-user installers (`scripts/install-user.sh` and the release
  archive's `install-release.sh`) now write the application-menu entry with
  the installed GUI's absolute path, for the main entry and the Quick Insert
  action. The entry used to run `wayexpand-gui` by name, which a graphical
  session whose PATH lacks `~/.local/bin` (a shell profile does not set it)
  could not find: WayExpand showed in the menu and opened nothing. System
  packages keep the unchanged entry. The install tests now check both
  actions with `~/.local/bin` off PATH.
- Organization policy now judges a whole route, as the daemon does. Setup,
  the route planner, doctor and the GUI checked raw evdev capture against
  `libei` even where its output is the wlroots virtual keyboard (Sway,
  Hyprland and the other compositors without an EIS server), and allowed
  input-method-v2 without its mandatory key pass-through backend (`wlroots`
  there, `libei` elsewhere). So an allowed evdev + wlroots route was refused,
  a disallowed one offered, and setup could recommend an input method the
  daemon then refused to start. Each route now resolves to its capture,
  output and pass-through backends for the session, and every one must be
  allowed.
- Fast typing no longer makes input-method-v2 expansions fail. One Wayland
  dispatch can carry several keys, and each printable key was committed to
  the application as it was read, so a trigger and the key typed after it
  could both reach the application before the matcher saw the trigger; the
  replacement then found the field ending in the later key and was refused
  as a target-text mismatch. Keyboard input that arrives while the matcher
  has an earlier event to process is now held back and handled one item at
  a time, so each key reaches the application after the expansion before it
  (Sway, Hyprland, COSMIC, niri, labwc, Wayfire). The surrounding-text check
  is unchanged.
- Experimental X11 support. An X11 session is now detected before any
  desktop name, so X11 GNOME or Plasma no longer selects Wayland routes.
  Setup recommends IBus there, with app filters following the focused
  window over EWMH (`_NET_ACTIVE_WINDOW`; `_GTK_APPLICATION_ID`, then
  `_KDE_NET_WM_DESKTOP_FILE`, then `WM_CLASS`). A raw-capture route,
  `x11-evdev-xtest`, types through a new XTEST output backend
  (`--backend=xtest`) whose keyboard layout comes from the X server and is
  refused when it disagrees with the server's key mapping. `wayexpand doctor`
  probes the X11 tracker. A headless harness, `scripts/test-x11-e2e.sh`
  (CI's `x11-e2e`), runs the shared scenarios in Xvfb. No physical X11
  session has been tested; `{clipboard}` fails closed on X11.

- miracle-wm and other Mir compositors are no longer taken for Sway.
  miracle-wm exports `SWAYSOCK` for its Sway-compatible IPC, so setup
  recommended input-method-v2 with key pass-through on the input method's
  own virtual keyboard. Mir's input-method keyboard grab takes every key,
  including that keyboard's, and in a nested Mir 2.25 session no typed key
  reached the focused application while WayExpand's input method ran. Mir
  is now detected (`MIRACLESOCK`, or `mir` / `miracle-wm` in
  `XDG_CURRENT_DESKTOP`) and offers no input-method or raw evdev route
  until a safe pass-through and a layout source exist.
- Wayfire support, on the same `wlr-foreign-toplevel-management` tracker as
  labwc and with input-method-v2 key pass-through on the input method's own
  virtual keyboard. Wayfire turns input-method-v2 off by default;
  `wayexpand debug` now reports that (`WX-WAYFIRE-IM-001`) and names the
  option. It also reports `WX-WAYFIRE-FOCUS-001` while
  `workarounds/keep_last_toplevel_activated` is on, Wayfire's default, which
  keeps the window under a launcher activated so app filters cannot fail
  closed there. A nested developer test, `scripts/test-wayfire-e2e.sh`,
  covers both routes. The `WX-WINDOW-ENV-001` explanation now covers niri,
  labwc and Wayfire.
- labwc support. Setup recommends input-method-v2 with key pass-through on
  the input method's own virtual keyboard. A new tracker over
  `wlr-foreign-toplevel-management` makes `app_filter` work on labwc. labwc
  keeps the window under a launcher or panel menu activated, so app filters
  cannot fail closed while one has keyboard focus. Raw evdev capture is not
  offered on labwc yet (no keyboard layout source). A nested developer
  test, `scripts/test-labwc-e2e.sh`, covers both routes.
- niri support. Setup recommends input-method-v2 with key pass-through on
  the input method's own virtual keyboard. A new niri tracker makes
  `app_filter` work over `$NIRI_SOCKET`; a launcher or other layer surface
  with keyboard focus, and the overview, report no window. Raw evdev
  capture is not offered on niri yet (no keyboard layout source). A nested
  developer test, `scripts/test-niri-e2e.sh`, covers both routes.
- COSMIC (cosmic-comp) support. Setup recommends input-method-v2, which
  passes other keys through the input method's own virtual keyboard. COSMIC's
  toplevel protocols do not identify the keyboard-focused surface, so
  app-scoped snippets now fail closed; unscoped snippets remain available.
  Raw evdev capture is not offered on COSMIC yet (no keyboard layout source).
  A nested developer test, `scripts/test-cosmic-e2e.sh`, covers the input and
  output route, but not physical desktop focus behavior.
- IBus no longer drops its surrounding-text model after a key the client
  applies itself. Space and punctuation are passed through to the client,
  so the first character of a trigger such as `;sig` or `:date` discarded
  the model, and the replacement was refused ("no surrounding text") unless
  the client reported its text again in time. The model now inserts passed
  through characters, and restarts empty after navigation and editing keys,
  but only for a client that has reported non-empty text in the field.
  Terminal-like clients that only report empty text are still refused.
- Input-method pass-through keys keep an empty known-suffix model only for
  clients that have reported surrounding text.
- Evdev keeps an expansion when typing continues before the replacement is
  injected. Evdev reports each key press as a key event followed by its
  text, and the fold of follow-up typing rejected those key events, so a
  single character typed after a trigger dropped the expansion. Shortcuts
  and editing keys after a trigger still drop it.
- The evdev service no longer hardcodes `--backend=libei`. Without a
  `--backend`, evdev capture uses the wlroots virtual keyboard on Sway and
  Hyprland (which have no EIS server) and libei elsewhere; maximum
  compatibility setup accepts that path too.
- `LIBEI_SOCKET` counts as a direct EIS socket only when it names a socket
  that exists. An empty or stale variable no longer suppresses the
  Sway/Hyprland virtual-keyboard path.
- The KWin keyboard-layout provider is used only on KDE Plasma. Other
  unrecognized desktops get no provider, and evdev matching reports the
  layout as unavailable.
- IBus replacements are limited by the new `ibus_commit_max_chars` setting
  (default 4096) instead of `keystroke_max_chars` (default 8). IBus commits a
  replacement in one request, so the keystroke typing budget refused every
  bundled sample snippet on a fresh install even after consent. Synchronous
  and asynchronously completed replacements now share one admission check.
- The IBus route refuses a snippet whose `{{cursor}}` needs the cursor
  moved back into the replacement, as the other routes without cursor
  placement do. It inserted the text and left the cursor at the end.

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

[Unreleased]: https://github.com/cyberducttape/wayexpand/compare/v1.3.7...HEAD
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
