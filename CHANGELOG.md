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

- `wayexpand upgrade --apply` and `--rollback` reload the user units before
  restarting the service. The installer rewrites the units with each
  payload, so the restart used the previously loaded unit and systemd
  warned that the unit file had changed on disk.
- Setup waits up to 5 minutes for the administrator authorization prompt
  when installing the IBus system integration. It gave up after 30 seconds,
  often before the user could find the prompt and type a password.
- The recovered-crash rule for the KDE IBus helper also accepts keys
  counted by an engine session that started after the crash. Retained field
  records age out, so a working route was flagged again once none of them
  showed recent keys.
- The GUI's IBus route summary no longer says "Not ready" forever on a
  working route. Its target-insertion check can never pass, so the summary
  always named it; per-field evidence is now listed without blocking the
  summary.
- The editor's insertion plan says a snippet will be pasted through the
  clipboard on the app-scoped evdev route with terminal paste on, instead
  of "copy and paste manually" for anything longer than the keystroke limit.
- The GUI treats an app-scoped evdev daemon beside an active IBus route as
  the IBus route, and no longer asks to inspect the text after every clean
  expansion once delivery has been verified in an application.
- The GUI no longer reports a matching daemon as an unverified build. Since
  1.3.6 it parsed the daemon status in the form it keeps for display, which
  hides every field, so the build check always failed. The same flaw also
  disabled permission health, portal reconnection, next-step advice and the
  recent-expansion diagnosis.
- Snippet badges and the editor preview no longer say "too long" for the
  app-scoped evdev companion when terminal paste is on. The daemon reports
  the keystroke limit whenever an app it does not serve has focus, but it
  pastes in every app it serves.
- `wayexpand doctor` no longer fails every working IBus route. Its target
  insertion check can never pass (IBus clients do not confirm the resulting
  text), and doctor counted its "not verified" states as route problems,
  against the documented `healthy` contract. Per-field evidence (no input
  yet, a field without surrounding text, unverified insertion) no longer
  fails host health; a recorded output failure still does. Doctor now says
  "IBus route: working" for a selected route without a route problem, and
  names the actual problem otherwise. `doctor --gnome` likewise keeps the
  unverified end-to-end result in its report without letting it block the
  snippet-insertion section.
- A recovered IBus Wayland helper crash no longer keeps the KDE IBus route
  in a warning state for the whole 7-day coredump window: once IBus has
  received field input after the crash, the check passes and keeps the
  crash in its detail.
- `wayexpand ibus status` no longer reports replacement context as unknown
  just because focus moved to the terminal running it; it judges the recent
  fields the user typed in when the focused field has seen no keys.
- The daemon no longer logs about 700 xkbcommon-rs keymap parser warnings
  each time it loads a keymap; `RUST_LOG` can still show them.
- A user install registered system-wide for IBus no longer keeps running an
  old engine after an upgrade. Setup copies the engine to
  `/usr/local/libexec/wayexpand/` once, and an upgrade did not touch that
  copy; re-running setup even preserved it. Setup now refreshes the copy
  when it differs from the installed engine, `setup --check` warns about it,
  and `upgrade` says to refresh it instead of suggesting an IBus restart
  that would start the old copy again. A running copy identical to the
  installed engine is no longer reported as stale or stopped by setup.
- `wayexpand setup` now treats an app-scoped evdev daemon running beside
  the selected WayExpand IBus engine as the IBus route. It used to report
  the companion as the selected evdev route, and a repair run of
  `setup --apply` would have reconfigured evdev as the typing route.
- A complete clipboard paste is logged at info level. Every successful
  terminal or browser paste used to log a warning to inspect the text.
- `wayexpand setup --backend ibus --terminals` and the `--evdev-apps` browser
  fallback now enable `terminal_paste = "multiline"` when they first set up
  the evdev handoff, so a fresh KDE setup pastes multi-line snippets in
  terminals and pastes into browsers without hand-editing the config. An
  existing paste mode, or a later explicit `"off"`, is left alone.
- Browsers and other apps in `raw_capture_apps` now receive replacements
  through the clipboard with Ctrl+V whenever `terminal_paste` is enabled,
  instead of synthetic typing. No extra setup is needed; if the clipboard is
  unusable, short replacements are typed as before.
- With `terminal_paste_allow_clipboard_loss = true`, terminal paste no longer
  refuses when a clipboard manager such as Klipper re-announces the selection
  while it is read, and plain-text clipboard contents are still restored
  after each paste instead of being cleared.
- The GNOME window tracker reports focus changes immediately instead of after
  the title debounce, so an IBus context is not briefly matched against the
  previously focused app.

- The GUI menu now opens Quick Picker in copy-only mode when clipboard use is
  allowed, so users can reopen it without first configuring a desktop shortcut.
- `scripts/wlroots-live-certification.sh` guides a reviewer through live
  certification of the input-method-v2 route on a real Sway or Hyprland
  desktop with a physical keyboard, as `scripts/kde-live-certification.sh`
  does for IBus on KDE. It checks that the installed CLI and the running
  daemon are the certified commit, the daemon is on input-method-v2 and the
  window tracker is connected, then reuses the live driver (renamed
  `scripts/live-certification-driver.sh`, now accepting either route).
- The IBus engine now serves the same snippet library as the daemon. It
  used to read only the primary configuration file, so snippets in
  `snippets.d/`, organization layers in `/etc/wayexpand/snippets.d/` and
  installed packs expanded in terminals (through the daemon) but not in
  applications on the IBus route. Like the daemon, it merges these layers
  only for the default configuration, watches them, and serves an edited,
  added or removed layer without a restart; a broken layer keeps the
  previous library. The IBus end-to-end test now covers a `snippets.d`
  snippet and a layer added while the engine runs.
- Sway and Hyprland now follow the focused window, so `app_filter` snippets
  work there instead of always failing closed. The new
  `wayexpand-backend-ipc-window` crate reads window and workspace events
  from Sway's i3-compatible IPC socket (`$SWAYSOCK`) and Hyprland's event
  socket (resolving each focus change with `j/activewindow`). Titles are
  read only when a `title_contains` filter needs them. The daemon, the
  IBus engine and the GUI's *Detect app* button use it; the evdev +
  wlroots route now also refuses output when focus moves during an
  expansion (`focus_checked_with_compatibility_consent`), as on KDE. The
  headless Sway CI session runs in `tracked-focus` mode with the
  `app-filter-follows-focus`, `focus-change-during-expansion` and
  `target-closes-during-expansion` scenarios. Hyprland, which cannot run
  headless without a GPU, gets `scripts/test-hyprland-e2e.sh`: a private
  Hyprland nested in the developer's Wayland session (it runs from an
  unpacked package too, via `HYPRLAND=`). On Hyprland 0.53.3 all 15
  tracked-focus scenarios and all 3 input-method scenarios pass. Sway sessions that leave `XDG_CURRENT_DESKTOP`
  unset are now recognized by `SWAYSOCK`. `doctor --json` adds a
  `compositor_ipc_window_tracker` probe, and `wayexpand debug` reports
  `WX-WINDOW-ENV-001` when the systemd user service cannot see the socket
  variable.
- Input-method-v2 capture now works on Sway and Hyprland. It used to start
  only with libei key pass-through, which neither compositor offers, so the
  route was unavailable there. The input method now passes unsupported keys
  (arrows, Escape, shortcuts) through a `zwp_virtual_keyboard_v1` on its own
  Wayland connection, which both compositors exempt from its keyboard grab,
  mirroring the grab's keymap and modifiers. The source refuses to register
  without that keyboard, so a grab never lacks a delivery path. Organization
  policy gates it as the `wlroots` backend. The route planner, `setup` and
  the GUI offer input-method-v2 on these desktops again, and the headless
  Sway CI job now also runs the input-method scenarios
  (`E2E_INPUT_SOURCE=input-method`), including a new
  `input-method-pass-through` check.
- The input-method source now applies surrounding text when the protocol
  batch ends (`done`), as the protocol specifies, instead of on arrival.
  wlroots compositors send surrounding text before the content type, so it
  was discarded as possibly sensitive, and the first replacement in a field
  was refused until the field had changed twice.
- Hyprland activates an input method only when a text field enables text
  input, so after the WayExpand input-method service restarts, the field
  that already has focus is not served until it is focused again.
  Troubleshooting describes this.
- First-time setup is simpler. The first-run guide highlights one action at a
  time: *Use Quick Picker (copy & paste)* is the primary button only when the
  desktop has no automatic route to set up, so it no longer competes with
  *Turn on WayExpand*. A starter library uses its `;;hello` greeting for the
  checks instead of gaining a second, nearly identical `;hello`, and an
  example the guide adds by itself is no longer offered as "Undo (1)". The
  optional picker shortcut button moved into its collapsed section, the
  workspace switcher waits until the guide is closed, and step 1 no longer
  says "Checking integration support" after the check has finished. Before
  WayExpand is turned on, the guide's headline reads "Automatic expansion is
  not turned on yet" instead of a warning that it "needs attention", step 1
  offers only *Turn on WayExpand*, and the setup dialog's *Continue setup* is
  the highlighted button. That dialog no longer asks for a separate
  "allow administrator approval" checkbox before registering the IBus
  component: the desktop's own password prompt confirms that step, so only
  the replacement-risk consent remains. The CLI's `--yes` still needs
  `--install-system-integration`. `scripts/gui-screenshot.sh` gains
  `WAYEXPAND_GUI_SCREENSHOT_INSTALLED=1` to render that fresh-install state.
  `wayexpand setup` shows full detail only for the route it asks you to
  accept (`explain-backend` lists the rest) and explains the compatibility
  modes only if you decline it. On KDE, `doctor`, `setup --check` and `why`
  now point to `wayexpand setup --apply --backend ibus`, which selects IBus
  Wayland for you without logging out, before the manual System Settings
  steps.
- `doctor` describes a running two-route setup accurately. With a daemon
  connected, "Capture readiness" now reports the live route (for example
  `ACTIVE ... evdev capture → libei injection connected`) instead of the
  setup-time guess "AUTHORIZATION REQUIRED (libei was detected
  heuristically)". When the evdev daemon is limited to terminals
  (`setup --backend ibus --terminals`), the password-field check says so:
  the route still cannot see password prompts inside those terminals, but
  other applications are left to IBus. The JSON status value is unchanged.
- Launchpad PPA builds pass again. Two configuration-store retry tests
  rewrote their file in place with contents of the same length, so on
  builders with coarse file timestamps the rewrite left every metadata field
  unchanged and the store correctly saw nothing to reload; the tests expected
  a reload and failed the Ubuntu 26.04 and 26.10 daily builds. The tests now
  replace the file, which always changes its inode. No program behavior
  changed.
- Commands that only inspect a configuration no longer rewrite it.
  Loading a file with legacy (ID-less) snippets migrated it in place,
  replacing its comments and formatting with canonical TOML and leaving a
  `.<name>.wayexpand.lock` beside it, so `config validate FILE`,
  `config show`, `config diff OLD NEW`, `check --all`, `restore BACKUP
  --check`, profile listing and switching, and sync's review of pulled
  snippets could all modify files the user had only asked to read. The
  diagnostics did the same to the active library: `doctor` (including
  `--json` and `--security`), `install-check`, `health` and
  `upgrade --check`. They now use a read-only load
  (`Config::load_read_only`) that assigns legacy IDs in memory only. The
  active library is still migrated when the GUI, daemon or IBus engine
  adopts it.
- `scripts/kde-live-certification.sh` runs a guided live certification of
  the IBus route in a real Plasma Wayland session. After checking that the
  running CLI and IBus engine are the exact checkout being certified, it adds
  three marked test snippets (restored on exit), opens real GTK 3, Qt 6 and
  password-field readback windows, tells the person at the physical keyboard
  what to type, and decides each cell from the text the toolkit received.
  The result is a compatibility-scope evidence file; IBus on KDE stays
  ineligible for production certification.
- `wayexpand sync` keeps the snippet library's Git history private. Under
  the usual 022 umask, Git stored every committed snippet (including deleted
  ones) as world-readable objects, so another local user who could traverse
  the home directory could read them despite `expansions.toml` being 0600.
  `sync init` and every `sync` now make the library directory 0700, remove
  group and other access from everything in `.git`, and set
  `core.sharedRepository=0600` so later objects are created private.
  Existing repositories are repaired on their next sync. The installers also
  create the configuration directory as 0700.
- Restoring a backup from the GUI recovery screen is crash-safe. It used to
  remove the broken configuration before renaming the backup into place, so
  a crash or kill in between left no configuration at all. The broken file is
  now kept under a `.broken-*` hard link and the backup is renamed over it in
  one atomic step, then the folder is synced. The backup's bytes are read
  once and validated at the moment of restoring, so a backup damaged after
  the screen opened is refused rather than installed. Each restore stages
  in its own uniquely named file under the library lock that
  `wayexpand sync` uses, so two recovery windows (or a sync) cannot delete
  or overwrite each other's work. Listing backups no longer rewrites them.
- A nightly Launchpad Builds workflow reads the PPA's public build records and
  fails, with the build log's failure lines, when the newest daily build of a
  supported Ubuntu series failed (`scripts/check-launchpad-builds.py`).
- Launchpad PPA builds pass again. The GUI's font-coverage test loaded
  whatever system fonts the build machine had, so DejaVu on developer and
  GitHub machines hid that the setup page's `✗` mark is not in egui's bundled
  fonts; Launchpad's minimal builders failed every daily build since it was
  added. The test now checks the bundled fonts only, and `✗` is listed with
  `✓` as a mark supplied by the system symbol font.
- 86 more GUI strings moved from Rust into the locale files: 80 with named
  placeholders, which translations may now reorder (`{count}`, `{app}`), and
  6 plain ones. Their output in English, German and Indonesian is unchanged.
- CI's headless KWin layout checks now include US International with dead
  keys (`us(intl)`): `` don't "say" ~^` `` and `äéñßøå ¡¿` are typed exactly.
- The lifecycle soak can keep one daemon running for the whole run
  (`E2E_SOAK_RESTART_EVERY=0`) and then fails on resident-memory growth
  beyond `E2E_SOAK_MAX_RSS_GROWTH_KIB`. Nightly CI runs it for 30 minutes
  under headless KWin.
- When the typing route refuses a snippet before typing it (too long, a
  character the layout cannot type, a cursor move it cannot make), the daemon
  now shows a desktop notification with the reason instead of silently leaving
  the trigger. It never shows the trigger or text. A **Copy snippet** button
  puts the text on the clipboard for you to paste; nothing is pasted
  automatically. New setting `refusal_notifications` (on by default), also in
  the GUI's Engine settings.
- The daemon now repairs an output route that stays connected but keeps
  refusing expansions because its keyboard state went stale. After three such
  refusals in a row (`layout-mismatch`, `active-layout-unavailable`,
  `keyboard-state-busy`) it reconnects the route once, at most once a minute,
  instead of refusing until it is restarted. Refused expansions are not
  replayed, and refusals caused by the snippet itself never trigger this.
  Status reports `output_last_disconnect_reason=route_state_stale`.
- Fixed: when the compositor closed or revoked the libei (EIS) connection, the
  daemon kept the dead connection and refused every later expansion until it
  was restarted. A transport failure found while checking the text is now
  retryable, so the daemon reconnects; nothing is typed for the failed
  attempt and it is not replayed.
- CI now runs a two-minute lifecycle soak under headless KWin and Sway.
- The GUI snippet list now marks snippets the current typing route will refuse
  ("too long", "won't type", "no cursor") or types only on some keyboard
  layouts ("layout"), with an explanation on hover and in the editor preview.
  It uses the same check as the service and `wayexpand explain`. Daemon status
  reports the new `inject_layout_checked_text` field.
- Keystroke output now types non-ASCII text the active keyboard layout
  produces directly, such as umlauts, accented letters, `ß`, `€` and Cyrillic,
  instead of refusing everything outside ASCII. A character the layout cannot
  type exactly (for example one available only through a dead key) is still
  refused before the trigger is erased. The wlroots virtual-keyboard route,
  which uploads its own keymap, now types any non-control character.
- Fixed: with several keyboard layouts configured on KDE, the libei keystroke
  route refused every expansion after the first layout switch until the
  daemon restarted. It now follows KWin's active layout after a switch, and
  still refuses when the compositor's own report disagrees.
- The headless KWin harness gained `--layout`, and CI now checks German,
  French, US AltGr-International, Russian, and runtime US/German switching.
- First-run now visibly labels active compatibility-mode replacement as non-atomic, limits a real-app test claim to that app and session, and points to Quick Picker copy/paste as the safer fallback.
- IBus diagnostics now retain recent normal-field input evidence after the field loses focus or closes. This reports historical input delivery without identifying the application or claiming the current field is working.
- The first-run Quick Picker shortcut instructions now distinguish direct insertion from copy-and-paste: direct insertion requires a verified destination and an atomic route; otherwise, copying is offered only when policy allows.
- `wayexpand why` now retains content-free IBus evidence for the most recent
  field that received input for up to five minutes. It remains useful after
  switching to a terminal to request help, labels the evidence as historical
  when focus changed, and never identifies the target application from it.
- Setup diagnostics now recommend the read-only `wayexpand upgrade --check`
  before any upgrade action when the daemon build is stale. Setup preflight
  will not jump directly to `upgrade --apply`.
- `wayexpand debug --focused-app-id` now verifies daemon build identity as well
  as the status schema before presenting a focused app ID or scope telemetry.
  Stale or unknown daemon identity is withheld and reported as `WX-VERSION-001`
  with an upgrade-check action.
- The first-run matcher-preview link now opens a visible preview for the same
  eligible snippet selected by the desktop typing test. It asks the user to
  save or discard an unsaved draft before changing snippet selection.
- `wayexpand why` now checks that the running daemon build matches the CLI
  before interpreting route telemetry. A stale or unverifiable daemon gets a
  version diagnosis and upgrade-check action instead of a potentially stale
  focus, match, or delivery conclusion.
- The GUI now requires a unique compatible daemon status schema and matching
  build identity before interpreting pause, focus, match, output status, or
  the daemon's control-only classification. Stale-daemon advice is aligned
  with `wayexpand why`, offers the version check before route-specific
  repairs, suppresses stale transaction history in the diagnostics card, and
  no longer labels a stale route as Ready in the header. A saved real-app
  verification is no longer considered current when the daemon's route
  identity cannot be trusted.
- First-run now labels a snippet as a saved matcher rule and points to the
  separate desktop insertion test, so a saved trigger/replacement is not
  described as already working in other applications.
- Matcher-preview evidence is cleared when the saved configuration or tested
  application changes, preventing an old local match from appearing current.
- `wayexpand why` and the GUI now report when the current daemon has zero
  enabled expansions, instead of directing users to inspect individual
  triggers; the finding is used only with a current, verified daemon status
  and observed input. The GUI no longer offers an empty Quick Picker fallback
  when the library has no enabled entries.
- Setup readiness now labels the selected test consistently in the CLI and
  GUI: the tutorial snippet, then `;;hello`, then another eligible global
  static snippet. The report marks matching and application insertion as
  separate untested stages until a real-app test is confirmed.
- `wayexpand setup --check --json` now reports the desktop insertion-test
  command in `first_run_test.command`; setup activation remains a separate
  command and is never presented as proof of application delivery. The text
  report prints the exact preview and test commands when a safe snippet is
  available. Activation and compatibility-consent state now reflect the live
  IBus or daemon route instead of static defaults.
- The next-step banner now keeps the diagnosis-specific repair as its primary
  action and offers a direct copy-only Quick Picker action alongside it. This
  gives users a safe way to continue when automatic matching or delivery is
  unavailable without presenting matcher success as application insertion.
- The failed snippet-action button now says it returns to the snippet library,
  matching its behavior. Its instructions ask the user to select the item they
  just used; the GUI does not claim it can identify that item from content-free
  outcome telemetry.
- `WX-EVDEV-FOCUS-006` no longer asks users to repeat the same focus check when
  KWin has already returned its compositor PID. CLI and GUI now state that no
  allowlist setting can make that identity trustworthy, keep terminal matching
  blocked, and provide copy-only Quick Picker as the immediate workaround.
- `wayexpand why --json` now annotates each recent output transaction with
  whether its trigger match was established and whether delivery was submitted,
  refused, partial, or uncertain. The application result remains explicitly
  unverified even when the backend recorded an applied output operation.
- `wayexpand setup --check --json` now exposes `route_available` for the
  existence of a selectable route candidate. The older `route_ready` field is
  retained as a compatibility alias, with documentation clarifying that
  integration and runtime checks establish actual readiness.
- The GUI now states that a confirmed real-app insertion covers only the
  application used for that test. When later field activity lacks a confirmed
  trigger match, it directs users to inspect the snippet and test delivery in
  the current application; matcher preview is not treated as insertion proof.
- A real-app test in one application no longer suppresses troubleshooting in
  another IBus field with no current input evidence. The GUI asks for a live
  test in the affected application instead of treating route-level success as
  universal application support.
- When a field reports no trigger match or a surrounding-text mismatch, the
  GUI now offers a real-application test alongside matcher review. GNOME's
  unselected-source guidance names Keyboard settings, asks for a live test in
  the affected app, and keeps copy-only Quick Picker available meanwhile.
- `wayexpand why` now distinguishes the IBus input watch from a real insertion
  test: selecting the source is followed by the GUI's test flow and visible
  confirmation in the affected app. The watch is described as capture-only.
- The README now distinguishes route-readiness diagnostics from a real-app
  insertion test; a successful matcher preview is never described as proof
  that desktop expansion works.
- The GUI no longer labels an unprobed desktop portal candidate as requiring
  permission. It points to the explicit injection test, which verifies EIS
  support and asks before inserting its harmless marker.
- GUI route verification now explicitly says it covers only the application
  used for the real test; other applications remain unverified.
- The GUI now checks GNOME setup-continuation markers with the same compositor
  and Wayland-session evidence as the CLI, so `XDG_CURRENT_DESKTOP` metadata
  cannot make the GUI hide a continuation that CLI setup would resume.
- The GNOME continuation card can now cancel its resume marker from the GUI.
  This clears only the pending continuation; it does not remove prepared
  extension files, snippets, or integration settings.
- When a private continuation marker is expired or belongs to another desktop
  session, the first-run guide now explains that it will not resume and offers
  to remove the stale marker without changing integration state.
- When terminal-only evdev is blocked by unknown KWin client identity and IBus
  is recommended, the GUI now offers an explicit IBus setup path beside the
  copy-only fallback. It starts with a read-only preflight and still requires
  review of administrator integration and non-atomic replacement consent.
- Setup preflight now distinguishes a passing synthetic terminal matcher check
  from live app-scope availability. When KWin reports its own process ID, it
  surfaces `WX-EVDEV-FOCUS-006` and recommends a focused-app diagnostic plus
  the copy-only picker instead of suggesting that terminal expansion is ready.
- First-run now keeps transport connection separate from operational matching:
  a daemon that explicitly reports matching unavailable is not marked ready,
  and the guide does not offer a desktop insertion test that the route will
  refuse.
- `wayexpand why` now keeps a terminal-only evdev focus failure scoped to
  terminals and also reports the separate IBus diagnosis for browser/editor
  fields when that route is available, without claiming that either route
  matched or delivered the user's text.
- KDE's recent IBus helper-crash guidance now gives the executable-based
  `coredumpctl info ibus-ui-gtk3` command directly, without a PID placeholder.
- Running setup preflight from a workspace build now points to the exact
  installed CLI executable when that is the version matching the active
  installation, rather than recommending the same check command again.
- The GUI no longer describes a previously verified route as unverified when
  current field telemetry cannot establish whether the intended trigger
  matched. It directs users to inspect the snippet, while an explicit recent
  no-match remains a distinct diagnosis. CLI `why` now reports the same
  no-match action in its field detail and overall diagnosis.
- Setup preflight now recommends repairing an IBus prerequisite only when
  its activation command will select IBus. If an existing route is preserved,
  the primary action targets that route and route switching remains explicit.
- The GUI now surfaces the daemon's `application_scope_unknown` refusal for
  terminal-only input as a focus-tracking problem. Its diagnosis points to a
  focused-app ID check and KWin tracking repair instead of blaming snippet
  matching or replacement. `wayexpand why` uses the same live refusal as its
  primary diagnosis and reports trigger matching as blocked, with text delivery
  not attempted. The GUI's two stage indicators use that same scope result
  instead of showing unrelated IBus field telemetry. When KWin returns its
  own process identity, both surfaces name that condition and warn against
  allowlisting `kwin_wayland` or using a window title as a substitute.
- The headless GNOME GTK Unicode acceptance case now uses an eight-character
  replacement, within the route's non-atomic safety ceiling. KWin E2E cases
  now assert that oversized output is rejected before changing the target,
  including when a larger configured limit is requested.
- The GUI's next-step adviser now treats a connected, consented input route as
  **not yet verified** until a user confirms an insertion in a real
  application. Its *Test in an app* action opens the existing desktop test;
  matcher previews and backend acknowledgements cannot mark delivery as
  verified. This check is scoped to the current desktop session, build, and
  route instance, and the Quick Picker remains the action for fields that
  refuse safe replacement.
- On GNOME, an unavailable live input-source bridge now points to guided
  setup for the Shell integration instead of asking the user to refresh a
  status that cannot become available until the integration is restored.
- The first-run headline now says **Checking setup** while route diagnostics
  are pending, stale, or reconnecting, rather than showing **Setup incomplete**
  before a blocker has been established.
- The GNOME and KDE IBus engine-unavailable diagnosis now explains that
  guided setup will reconnect the selected engine, and tells users to complete
  a requested GNOME logout/login before testing again.
- Guided setup now resumes GNOME or KDE IBus repair from the observed IBus
  route even when automatic route recommendation is unavailable, without
  overriding a configured non-IBus typing backend.
- `wayexpand why` now checks GNOME's live input-source selection and the KDE
  IBus selection when no other typing route is active, including when the
  control-only daemon runs alongside IBus. Reports separate recent trigger
  matches from output delivery and state explicitly that matcher previews and
  submitted output do not verify application text. The GUI's explanation uses
  fresh focused-field IBus match evidence when that is the active route, rather
  than unrelated control-daemon counters.
  The GUI now refreshes while GNOME readiness is unknown, treats unknown IBus
  replacement consent as not authorized (matching first-run), and labels a
  matcher result as a snippet check rather than a desktop success.
- When fresh IBus telemetry confirms that the latest input did not match an
  enabled trigger, the GUI now directs users to inspect that snippet in
  Matcher Preview. It does not infer which trigger they intended, and keeps
  matcher success separate from a real-application delivery test. The
  diagnosis button opens the preview directly.
- The GUI now distinguishes a selected IBus route with no focused-field input
  from a route that received input but has not verified delivery. Its live
  test action opens the real-application test without reopening first-run
  onboarding or clearing a prior setup confirmation.
- If troubleshooting finds no eligible saved snippet for a real-application
  test, the test dialog now offers to add a harmless static test snippet. This
  works without a special sample already existing and does not reopen
  onboarding.
- The GUI preserves the focused IBus field's content-free verdict, so a
  trigger/text mismatch, policy refusal, missing field-type report, and
  submitted-but-unverified output each have a distinct diagnosis and next
  step.
- `wayexpand why` now reports an explicit IBus `no_match` stage when the
  matcher evaluated input without finding a trigger, instead of conflating
  that result with missing match telemetry. The GUI notes that the intended
  trigger and field application identity are not recorded.
- `wayexpand why` now gives the IBus no-match result the same diagnosis as the
  GUI and directs users to inspect the exact trigger, enabled state, matching
  mode, and application filters. It keeps that pattern check separate from a
  real-application test of visible text delivery.
- IBus readiness diagnostics no longer assume the sample `;;hello` snippet
  exists. They direct users to run a real-application test with any enabled,
  harmless static trigger from their own library.
- `wayexpand debug --test` now selects only a known harmless tutorial snippet
  automatically, never an arbitrary personal expansion. Otherwise it directs
  users to create a dedicated test in the GUI or preview and explicitly choose
  a trigger. IBus status remedies and setup's no-sample result now share those
  instructions.
- `wayexpand why` now checks the active IBus route alongside a terminal-only
  capture daemon. Focused-field evidence can therefore diagnose browser and
  editor input instead of being hidden by a daemon that only handles terminal
  applications. Without a current IBus field, it asks for a short focused
  field capture check instead of inferring the target from older session
  counters. Its text output now keeps that IBus blocker as the single primary
  diagnosis and reports the terminal-only daemon only as route-scope context.
  It ends with the primary repair or verification action rather than appending
  a second generic trigger-debugging instruction.
- CLI and GUI IBus troubleshooting now evaluate an unsafe shared component
  manifest at the same stage, unless fresh focused-field evidence identifies
  a more immediate input or replacement problem. This keeps the primary
  diagnosis and action consistent across both entry points.
- KWin IBus route failures and recent helper crashes now direct users to the
  dedicated real-application test instead of asking them to invent a harmless
  trigger. The test remains separate from a matcher preview and reports when
  capture or visible insertion is unverified.
- `wayexpand setup --check` now reports the first evidence-backed repair
  command, distinguishes it from the backend activation command, and supplies
  an actual preview/test command for an eligible snippet instead of a trigger
  placeholder. JSON also provides an explicit recommended-route switch command
  when it differs from the configured route. Suggested trigger commands are
  shell-quoted, and setup tells users to preview the exact replacement first.
  A developer build that differs from the installed CLI points users back to
  the installed preflight before recommending an upgrade.
- KDE and GNOME setup guidance now treats an unsafe shared IBus manifest as
  an explicit repair step, even if an already-running engine appears active.
  The GUI and `wayexpand why` direct users to install the system-owned engine
  registration or use the distribution package.
- The GUI keeps KDE IBus readiness visible beside a terminal-only daemon, so
  terminal capture cannot mask an unsafe shared registration or a missing
  browser/editor input route. First-run now evaluates the IBus route for both
  KDE and GNOME in this configuration before reporting the desktop connected.
- First-run consent readiness now reads from the active IBus engine on KDE as
  well as GNOME, including when a terminal-only daemon runs beside IBus. The
  companion daemon's unrelated injection capabilities no longer make a
  consented KDE IBus route appear unauthorized.
- KDE IBus readiness now requires the engine's current live-status check as
  well as a selected source and running process. Unknown or stale engine state
  asks for a refresh; a confirmed unavailable engine leads to guided repair.
- KDE's diagnosed IBus Wayland route failure or recent helper crash now feeds
  the same primary next-step guidance as `wayexpand why`. A current focused
  field result takes precedence over historical crash and shared-manifest
  warnings, so input already observed is diagnosed at the matcher/output stage.
  A confirmed KWin route failure now opens guided setup, which can configure
  the IBus Wayland input method after review; manual settings remain the
  fallback if setup lacks the required KDE tool or component. The CLI diagnosis
  now recommends the same guided repair before its manual-settings fallback.
- GUI troubleshooting no longer lets a recent output transaction from a
  control-only or terminal-scoped daemon override the IBus diagnosis for a
  browser/editor field.
- GNOME GUI troubleshooting now prioritizes fresh field-specific evidence
  over the separate shared-manifest hardening warning, matching `wayexpand
  why`; first-run setup readiness still requires a verified shared manifest.
- The guided IBus setup checklist now shows the evidence and recommended
  action for failed or degraded checks, including why a shared manifest needs
  system-owned registration. It also shows the IBus manifest target, desktop
  routing, engine selection, and running-engine checks independently; GNOME
  also shows the live Shell-bridge check separately from source registration.
- KDE IBus readiness in the GUI now requires current diagnostics for the
  running engine and confirmation that WayExpand is the selected input
  method. A live but unselected engine points to guided setup; missing or
  stale selection evidence points to refresh instead of appearing ready.
- First-run now distinguishes a configured route awaiting its real-app test
  from a route where automatic replacement is unavailable and copy/paste is
  the fallback.
- Backend readiness now separates a required setup action from an actual
  permission grant. Missing IBus registration, source selection, or replacement
  consent no longer appears in Diagnostics as an operating-system permission
  failure.
- Setup completion now calls out IBus replacement consent directly instead
  of suggesting an operating-system permission is missing.
- An unknown GNOME active-source status now opens IBus diagnostics and leaves
  setup in a checking state. It no longer launches guided setup based only on
  an unavailable query.
- Unreadable or unknown IBus replacement-consent evidence now remains a
  checking state. Only an explicit consent refusal is described as needing
  setup.
- First-run now reuses a saved real-application confirmation when it still
  matches the current desktop session, build, route, and route instance. A GUI
  restart after verification no longer discards that setup progress.
- Quick Picker now supports validated form templates with editable fields and
  an exact rendered preview before copying. Organization policy, app scope,
  clipboard/secret variables, and field validators are enforced on the copy
  path. Command-backed entries open a read-only review screen and never execute
  from picker search or selection; generated-file templates are copied rather
  than sent as keyboard input.
- The GUI opens in an **Everyday** workspace centered on creating, finding,
  editing, enabling and testing text snippets. A visible workspace switcher
  exposes **Advanced** options for app rules, forms, variables, profiles and
  imports, and a **Developer / administrator** workspace for packs and
  diagnostics. The matcher test is open by default after onboarding, and the
  Quick Picker shortcut is available from the main actions menu.
- Automatic non-atomic replacements now default to an eight-character output
  limit. An explicitly raised `keystroke_max_chars` applies only after the
  existing compatibility and focus checks; longer output can still be
  interrupted and is not covered by physical-desktop certification. Partial
  and uncertain output remains quarantined and is never automatically replayed.
- The first-run route summary reports capture and insertion readiness
  independently. Unsupported protocols, unchecked capability evidence,
  IBus replacement consent, raw-device access, and portal authorization now
  have distinct explanations and corrective actions instead of all being
  labeled as a permission problem.
- The GUI no longer counts the control-only service (Quick Picker and
  hotkeys) as a connected typing route when the IBus engine is not active.
  The first-run guide ticked *Connect your desktop* and then asked for
  replacement consent; it now says nothing reads typing yet and offers guided
  setup, and the header shows *Needs setup*.
- On GNOME, the GUI identifies IBus as the active route only when the GNOME
  source check confirms it is selected, or when IBus is the recommendation
  and no other typing backend is running. An IBus process or default
  recommendation no longer overrides a user's active evdev or input-method
  route.
- The GUI waits for a daemon status response before treating an IBus
  recommendation as the GNOME setup route; an unknown daemon state is not
  treated as an idle desktop.
- `wayexpand setup` preserves a compatible daemon's configured evdev or
  input-method route by default. Switching to the automatic recommendation is
  explicit with `--mode recommended`; a running daemon with unknown route
  status is not treated as idle.
- The GUI setup flow follows a compatible configured evdev or input-method
  route directly, instead of showing IBus registration and replacement
  consent for a different backend.
- IBus readiness now respects the companion daemon's paused state on GNOME
  and KDE, and offers Resume instead of presenting a paused route as ready.
- On keystroke routes, the first-run consent action opens the Engine setting
  that controls compatibility replacement. Organization-policy refusals open
  diagnostics instead of suggesting that a user preference can override them.
- `wayexpand setup --check` reports the configured route, automatic
  recommendation, and the route setup will preserve, so operators can
  distinguish an existing path from a suggested one in JSON and text output.
- The generated HTTP 503 checklist validator now tokenizes and checks each
  complete shell command against its exact approved arguments, validates
  displayed target values, and rejects shell operators, substitutions,
  redirections, extra arguments, and unexpected code blocks.
- The IBus setup consent dialog shows shared-manifest executable scope
  separately from component registration, so a system-wide repair is not
  hidden behind a generic “component installed” pass.
- The read-only `wayexpand setup` plan explains that a missing or user-scoped
  shared IBus registration may require administrator authorization before
  setup applies changes.
- New `wayexpand why` says why the last trigger did not expand: matching is
  off (and why), no typing arrives, nothing matched, or what stopped the last
  expansion, with what to do. It combines the service's and the IBus engine's
  content-free history and never shows typed text. Diagnostics in the GUI
  opens with the same answer. `wayexpand help` shows it among its examples.
  It refuses to interpret daemon history when the status schema does not
  match this CLI and directs the user to `wayexpand upgrade --check`.
- The main window shows what the Quick Picker will do before you open it: a
  second header chip reads *Quick Picker: types*, *copies* or *off*, with the
  reason in its tooltip. It uses the picker's own rule (atomic replacement
  and an exact window identity, plus organization policy). The main chip's
  tooltip and screen-reader label now say it describes typed triggers.
- Documentation matches the current behaviour:
  - the Quick Picker types directly only on a route that is both atomic and
    able to identify the exact window, which no standard route combines
    today, so it often copies
  - unusable picker snippets stay listed with their reason
  - window tracking also covers GNOME 46, 48, 50 and 51
  - the header states and scoped verification are described
  - Copr builds go through `.copr/Makefile`
  - the bare `X.Y.Z` release tag is canonical
  - the minimum Rust (1.92) is separate from the pinned toolchain (1.96.0)
- In the Quick Picker, the arrow keys skip snippets that cannot be used here,
  and the first selection is the first usable match. Those snippets stay
  listed with their reason, or are hidden with *Show snippets that can't be
  used here*.
- The README leads with the prebuilt `.deb`, `.rpm` and archives published
  with 1.3.6, with install commands that check their checksums. The package
  availability text, generated from `packaging/release-status.json`, is
  re-audited against Launchpad: the Ubuntu 24.04 and 22.04 PPA packages are
  a stale 0.2.0, not missing. "One click to turn on" became "Guided setup",
  which says what the guide may still ask for.
- `wayexpand new --validate` accepts every output path the configuration
  accepts, such as `./site.yml`, and stages the file that will actually be
  written: the `-o` destination when given, otherwise `output_file`, taken
  literally rather than rendered as a template. `-o` alone is enough.
  Configuration and validation share one path rule (`relative_output_path`).
- The picker and the control protocol describe a reported `delivered` insert
  as what it is: the output backend acknowledged the text. That is not proof
  the application's document changed.
- The Quick Picker is now a per-session singleton. Repeated launches focus
  the existing window, and its private runtime socket is cleaned up with the
  picker so Wayland clipboard ownership lasts until the picker closes.
- Copr builds can no longer publish different code under one RPM version.
  A checkout at the release tag builds `X.Y.Z-1`. A later commit builds
  `X.Y.Z-1.N.gitSHA`, which upgrades the release, sorts before the next one,
  grows along `main` and names its commit. A checkout without the release
  tag is refused.

- A verification also expires when the typing route restarts: a new IBus
  engine instance, or the daemon reconnecting its input or output. A
  restarted service with the same route name has not been tested. A
  confirmation that could not be saved shows **Working (this session
  only)**, and the tooltip explains it is asked again after a restart.

## [1.3.6] - 2026-11-15

- **Working** in the header now means a user-confirmed insertion in a real
  application, scoped to the current compositor session, WayExpand build,
  typing route and desktop:
  - A saved confirmation stops counting after a new login or desktop
    restart, an update, or a route change. It stays visible as history
    ("last confirmed …"), with what changed.
  - A record missing any of those fields never counts.
  - The daemon's output acknowledgements no longer count either: they are
    process-wide and do not show the application's resulting text.
- Closing the Quick Picker window after it has sent an insert is refused.
  The picker stays (or comes back) until WayExpand reports the result,
  instead of disappearing with the outcome unknown. Unusable picker rows
  are no longer buttons (no pointer cursor, no click), and every picker
  message is translated into German and Indonesian.
- The Quick Picker lists snippets it cannot use, after the usable ones and
  greyed out, with the reason, instead of leaving them out so they seemed
  to have disappeared:
  - a snippet that runs a command works only when its trigger is typed
  - a snippet with input fields needs the editor or its trigger
  - in copy-only mode, an app-restricted snippet cannot be copied (the
    paste target cannot be checked)
  - in copy-only mode, a snippet that reads the clipboard is not copied
  Enter and clicks never act on these rows. Disabled and generate-only
  snippets stay out, since the user turned them off.
- The header's status chip uses the same readiness model as the banner and
  the first-run guide, so a live process is never shown as success:
  - **Working** (green): an expansion was confirmed in a real application,
    still valid for this typing route and desktop, or the output backend
    acknowledged delivered text
  - **Needs verification**: connected, with nothing wrong, but not yet
    confirmed
  - **Needs permission** or **Needs setup**: a step remains (permission,
    GNOME input source, an older service build, replacement consent)
  - **Limited**, **Copy-only** (the desktop cannot replace typed text) and
    **Disconnected** (a route that worked failed)
  Previously a running IBus engine showed Active before GNOME had selected
  the input source or anything had expanded.
- The outcome of first-run setup is saved in `gui-setup.toml`: a confirmed
  real-application test, with application, typing route, build, desktop
  session and date, or that the guide was skipped (which never overwrites a
  confirmation). The status tooltip shows when and where expansion was last
  confirmed. It says to test again once the typing route or desktop session
  changes, so an earlier success is not presented as proof for the current
  session.
- GUI tests no longer write the user's real `gui-prefs.toml`. Running the
  test suite could reset the "guide completed" flag.
- When expansion is not working, the GUI says why in one sentence and offers
  one action, in a banner under the header, in the status chip's tooltip,
  and in the first-run guide. Each case has its action:
  - the service is off: *Turn on*
  - expansion is paused: *Resume*
  - the desktop withheld or withdrew permission: guided setup
  - GNOME has not set up or selected the input source: setup or *Select
    WayExpand*
  - the running service is an older or unidentified build: *Restart
    WayExpand*, through the confirmation dialog
  - replacement needs approval: *Review and allow*
  - the typing route failed: guided setup
  - the desktop or the last app's field cannot have text replaced: *Open
    Quick Picker*
  The diagnostics report stays one click away under *Details*. The header no
  longer has its own *Turn on* button; the banner holds it.
- The README's editor screenshot shows the Basic editor.
- New `wayexpand shortcut [status|set [KEYS]|remove]` gives the Quick Picker
  a global keyboard shortcut on KDE Plasma (through KDE's global shortcut
  service, as System Settings does) and on GNOME (as a custom keybinding).
  The default is Ctrl+Alt+Space; Super+Period is Plasma's emoji selector. A
  combination another action already uses is refused, and its owner named,
  never taken over. Other desktops get the command to bind by hand.
- The first-run guide has an optional fourth step, *Open snippets from any
  app*, that sets this shortcut with one click and shows it afterwards. The
  Quick Picker is also how to insert in fields where a typed trigger cannot
  expand.
- `set-enabled` moved to the full command list (`wayexpand help --all`) to
  keep `wayexpand help` on one screen.
- The recovery screen validates backups until it finds the five newest valid
  ones. Previously it took the five newest files and validated only those, so
  five damaged recent backups hid an older good one. A broken configuration
  set aside during recovery is named `<name>.broken-<seconds>-<nanoseconds>`
  and claimed without overwriting, so two recoveries in the same second no
  longer fail.
- After the library file changes on disk and is reloaded, the sidebar's
  visible-snippet list and the reusable-snippet choices are rebuilt. The
  reload kept their old revision, so they could show stale rows.
- The real-application test dialog keeps a cached list of eligible snippets,
  updated when the library changes, instead of copying every eligible
  trigger and replacement on each repaint.
- Quick Picker fixes:
  - Pressing Escape, Cancel or closing the window while an insert waits for
    focus now cancels it. Previously the waiting worker kept running, and
    closing the picker returned focus to the original window, which is
    exactly when it inserted. If WayExpand has already accepted the insert,
    the picker says it is too late to cancel and reports the real result.
  - After you choose a snippet, the picker minimizes itself so focus returns
    to the window it was opened from. It no longer waits two seconds for you
    to switch back by hand. If the insert then fails, the picker asks to be
    shown again.
  - After a failed insert, *Copy instead* follows the copy-only rules: a
    snippet limited to specific applications, or one that reads the
    clipboard, is not offered for manual paste.
  - With a WayExpand service older than the picker, which cannot confirm
    delivery, the picker no longer sends an untracked insert and closes as if
    it had worked. It inserts nothing, explains why, and names
    `wayexpand service restart --yes`.
- `wayexpand new` lists templates in the 80-column layout of `wayexpand help`:
  your templates and the built-in ones under separate headings, each as
  `name  description → file`. Previously one long output path set the width
  of the whole file column and pushed every description far to the right.
  Placeholders in output paths are shortened (`roles/<role>`), and the usage
  notes at the end are a short list of commands.
- `wayexpand setup --check` and `wayexpand install-check` print every check
  with the same status column ("NOT TESTED", not "NOT_TESTED"). A row stays
  on one line when it fits in 80 columns; otherwise its detail wraps under
  the check name instead of running to several hundred characters. The
  closing summary aligns its values.
- The first-run guide has three steps: *Connect your desktop*, *Create a
  snippet* and *Test it*. Route, permission and certification notes moved
  into a collapsed *Troubleshooting details* section. Removed: the separate
  Matcher-preview step (it pointed at a panel that was hidden or collapsed
  and did not affect setup), and the status lines repeated in the banner and
  in two steps.
- First-run fixes:
  - Until the first status check returns, the guide shows "Checking this
    desktop…" instead of offering *Turn on* for a service that may already be
    running.
  - A daemon from an older build gets a *Restart WayExpand* button next to
    the restart command.
  - Saving a first snippet written with *+ New*, or importing an Espanso
    library, returns to the guide instead of closing it until the next
    launch.
  - The real-application test now says to switch to another app and type the
    trigger within 30 seconds. Its checkbox claimed the user was already
    focused on the test field, while they were still in WayExpand.
  - The first-run version of the test dialog drops the matcher test, the
    copied command and the route advice, which stay in Diagnostics.
  - "Safe fallback" now reads "Connected, not tested yet", and two setup
    messages that were English in every language are translated.
- The Quick Picker closes only after the daemon confirms that the snippet was
  typed. It used to close as soon as the daemon accepted the request, so an
  insert refused afterwards (focus moved, policy, typing started first, the
  output backend reconnecting or rejecting the text) vanished silently. The
  picker now stays open, says what happened, and offers Copy instead. The new
  control lines `insert-target-tracked` and `insert-result` are documented in
  `docs/COMPATIBILITY.md`.
- Support GNOME Shell 48 (Debian 13) with the WayExpand extension, backed by
  a new containerized runtime gate that runs the full GNOME acceptance test.
  GNOME 49 (Fedora 43, RHEL 10.2) passes everything except the German and
  French layout cases, where its RemoteDesktop virtual keyboard delivers US
  keysyms after a layout switch, so it is not declared compatible until layout
  tracking is confirmed on a real GNOME 49 session. GNOME 47 is no longer
  shipped by a supported distribution. The GNOME layout cases now type the
  layout's physical keys, as a real keyboard does. An unsupported Shell
  version is reported with the supported versions and what still works,
  instead of "GNOME 45 or newer is required".
- Rework the CLI help. `wayexpand help` fits one 80-column screen and groups
  commands by task, with examples; `wayexpand help --all` lists every command.
  Every command has its own help with usage, explanation, and examples through
  `wayexpand help <command>`, `<command> --help`, or `<command> -h`, which
  previously printed the whole overview (and `doctor -h` diagnosed a
  configuration file named `-h`). Mistyped commands suggest the closest one,
  usage errors say what was wrong and point at the command's help, and
  `support` is listed as an alias of `support-bundle`.
- Reject unknown options as usage errors (exit 2). Commands that take an
  optional `[config]` argument used to read an unknown option such as
  `--bogus` as a configuration path and fail with a configuration error.
  A configuration file whose name starts with `-` is still reachable as
  `./-name`.
- Add `wayexpand completions bash|zsh|fish`, generated from the same command
  registry as the help, and document the commands missing from the manual
  page; a test now fails when a command is not in the manual.

- Add `wayexpand ibus restart`, which restarts IBus the way the desktop that
  owns it expects. On KDE Plasma, KWin launches IBus as its Wayland input
  method: a plain `ibus restart` hangs waiting for a daemon KWin never
  relaunches, and `ibus restart --type=kde-wayland` waits without a timeout
  for a KWin signal that never comes when the setting is unchanged. The new
  command switches KWin's input method off and on, waits for the new daemon,
  and confirms WayExpand is selected again. Elsewhere it runs `ibus restart`.
  Setup uses the same method, and diagnostics and the update notice suggest
  the new command.
- Exit the IBus engine when its ibus-daemon goes away. Each IBus restart used
  to leave the previous `wayexpand-ibus` process running indefinitely beside
  the new one. Covered by the real-IBus end-to-end test.

## [1.3.5] - 2026-11-14

### Highlights

- **IBus route for KDE Plasma and GNOME.** The WayExpand IBus engine expands
  in native Wayland applications and browsers and replaces a trigger only
  when the field's surrounding text confirms it. `wayexpand ibus status`
  checks each link of the route and `wayexpand ibus watch` explains, per
  field, why triggers do or do not expand. Raw keyboard capture can be limited
  to terminals with `settings.terminal_apps`.
- **GNOME window tracking.** A bundled GNOME Shell extension (GNOME 45+)
  reports the focused window, so app-specific snippets work on GNOME;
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

### All changes

- Add `settings.terminal_paste` (`off` by default). On the libei route,
  replacements in `terminal_apps` are delivered with the clipboard and
  Ctrl+Shift+V instead of typed: `multiline` pastes text with a line break,
  over `keystroke_max_chars`, or with characters the layout cannot type, and
  `always` pastes everything. Bracketed paste keeps shells from running each
  line as it arrives. The trigger is erased only once the clipboard holds the
  replacement, Klipper is asked not to record it, and the previous clipboard
  text is restored. Without `ext-data-control-v1`, or when the clipboard holds
  non-text data, the replacement is typed. Covered by an opt-in KWin e2e
  scenario with Konsole (`terminal-paste-multiline`), which CI runs.
- Offer terminal paste under Settings > Engine in the GUI, and report the
  focused window's paste mode with content-free paste, fallback, and unread
  counters in daemon status (schema 44: `terminal_paste`,
  `terminal_paste_total`, `terminal_paste_fallbacks_total`,
  `terminal_paste_unread_total`).

- Discard client-supplied window app IDs that use the reserved
  `process-executable:` or `process-name:` namespaces (in any letter case)
  in the KWin and GNOME trackers, so a client cannot name itself
  `process-executable:/usr/bin/konsole` and satisfy an exact executable
  filter.
- Keep a KWin executable identity after a package upgrade replaces the
  running binary (`/proc/<pid>/exe` ends in ` (deleted)`) while an executable
  is installed at the same path again.
- Do not quarantine stdin-source input because the reader had already read a
  later line before the current one started; only lines that arrive while
  output runs count as concurrent input.
- Forward the start of each per-operation output transaction to the output
  worker, so its assurance guard validates against a fresh baseline.
- Advance the output guard's focus stamp even when applying a window change
  fails, instead of refusing all later output.
- Clear undo state when the backend policy blocks the active route.
- Warn when `undo_chord` is set: no current output route can verify the
  application text, so expansion undo is unavailable.
- Trust root-owned IBus install directories that are group-writable only by
  a system group, such as Debian's `/usr/local` (`root:staff 2775`).

- Reject KWin's own PID as a focused-application identity instead of falling
  back to the mutable `kwin_wayland` process name; report the compositor-surface
  case as `WX-EVDEV-FOCUS-006` in focused-app, health, and support diagnostics.
- Make the generated output-integrity sequence model preserve its first terminal
  result, so a late `Applied` notification cannot erase an earlier uncertain
  outcome or make the transaction appear replayable.
- Watch nested build-input files when computing embedded build identity so
  edits below top-level workspace directories rebuild version metadata and
  cannot make a stale daemon appear to match the current CLI.
- Expose a content-free KWin process-identity resolution category in daemon
  status and focused-app diagnostics. Distinguish missing process IDs,
  `/proc` metadata and executable-link failures, invalid executable identities,
  and PID changes without logging process names or paths.
- Separate route trigger preconditions, output transaction semantics, and
  application-result observability in backend and doctor JSON, GUI route
  summaries, and generated certification tables. Bump `backend list --json` to
  schema 2; no current backend can observe the target application's final
  document result.
- Recheck effective organization capability requirements whenever a validated
  configuration is promoted or an output route reconnects. If the active route
  cannot satisfy an enforced requirement, automatic expansion stays disabled
  until a compatible policy or route is active.
- Publish the effective backend-policy block in daemon status and report a
  distinct matching-unavailable reason, so health checks can distinguish an
  incompatible route from disconnected capture or missing injection.
- Include sanitized window-tracker context and app-ID availability in health
  output, and distinguish a connected KWin tracker with no app ID from a
  disconnected tracker when app-scoped evdev matching is suppressed.
- Treat a route as atomic only when both its atomic flag and replacement
  guarantee agree, including during transaction outcome classification, evdev
  overlap cancellation, and the machine-readable capability status.
- Record the content-free time from observing overlapping input until an
  interrupted output backend call returns, and show it separately from
  visible-text latency in recent diagnostics. The measure does not prove when
  the compositor or application stopped rendering output. Record one sample
  per transaction and keep per-transaction history enrichment nonblocking.
- Include the daemon's effective configuration state and generation in the
  security configuration-integrity gate, so a rejected fleet-layer reload
  cannot appear healthy because the base config file remains valid.
- Serialize control-request admission with daemon shutdown so requests arriving
  after the stop boundary are refused; add a Loom model for the close/admission
  ordering.
- Verify targeted Loom filters select at least one test before running them in
  CI, preventing a stale test name from silently skipping a concurrency model.
- Make `wayexpand doctor --security` derive the sensitive-field requirement
  from the same embedded-versus-administrator policy precedence used by the
  daemon, and report audit-only requirements separately from enforced ones.
- Clarify that verified surrounding text does not make a split erase/insert
  atomic, and cover the non-atomic route's consent and focus-loss boundary in
  the daemon assurance regression tests.
- Scope first-run's success state to the application used for the real test;
  do not summarize a single application confirmation as globally verified.
- Require organization atomic-replacement policy checks, runtime admission, and
  route diagnostics to agree on both atomic capability declarations.
- Carry an action-specific authorization permit to the broker's process-spawn
  boundary, and model authorization, shutdown, and irreversible launch order
  together so a missing or mismatched permit cannot start a command.
- Make `wayexpand debug --focused-app-id --json` report whether matching is
  allowed, suppressed by an unknown focus, outside the app allowlist, or
  unverified; distinguish a connected KWin tracker with no app ID from a
  disconnected tracker, and explain why terminal-only matching is suppressed.
- Allow terminal scope to opt into an exact Linux process name when KWin's
  executable lookup is denied, but keep that mutable identity in a reserved
  namespace that ordinary app-ID filters cannot match. Report it separately
  from app IDs and executable paths, warn that it is lower assurance, and
  require an explicit `process_name_exact:` filter. Bump daemon status schema
  to 42.
- Apply `allow_weak_app_filters` to terminal and raw-evdev capture allowlists
  as well as snippet app filters. Safe mode now rejects glob and mutable
  process-name identities in global input-capture scopes unless an administrator
  explicitly permits weak filters.
- Do not create undo transactions from output acknowledgments unless the
  target application result is verified. Current IBus and daemon output paths
  clear older undo state rather than risk targeting a document whose text is
  unverified.
- Explain in the GUI undo-shortcut help that current IBus and daemon routes
  cannot verify document changes and therefore cannot safely offer output undo.
- Deprecate the ambiguous `TransactionOutcome::is_applied()` alias in favor of
  `is_output_acknowledged()` and update internal callers to use the explicit
  output-layer meaning.
- Preserve the `application_result` distinction when newer CLI diagnostics read
  output histories from an older daemon; live debug now reports backend
  acknowledgement separately from application-level verification.
- Remove the misleading `expansions_applied_total` and
  `last_successful_insertion_unix` status aliases. Status schema 38 exposes
  backend acknowledgments only; it does not claim that the client document
  changed.
- Label the GUI's verified route assurance as an atomic route contract and
  state explicitly that route capability does not verify the text rendered by
  a specific application.
- Make insertion-plan previews distinguish an atomic route contract from a
  real-application result, and disclose non-atomic, unverified output in
  compatibility-mode plans.
- Keep the GUI's zero recent-failure count neutral; absence of a failed output
  acknowledgement does not establish that an application rendered the text.
- Separate exact window identity from application identity in `wayexpand health
  --json`. App-scoped routes now report an effective target identity only when
  both signals are available, preventing an exact compositor window token from
  overstating app-filter readiness.
- Align the support-matrix certification validator with schema-4 collector
  reports. Require every required scenario × layout × client cell exactly
  once and passing, complete client-version data, the declared production
  route, successful readiness probes, and agreement between matrix
  certification/sensitive-field status and its evidence. Reject stale-schema,
  incomplete, failed, or mismatched evidence.
- Bind compositor certification evidence to the declared Wayland session.
  Production collection now remains incomplete outside that session, and the
  release workflow checks the session before running a production matrix.
- Make the production-evidence validator reject matrices with no
  production-required compositor routes, so direct validation cannot report
  vacuous success.
- Exhaust every ordering of output checkpoint, send, focus, and consent events
  through six steps, alongside seeded long histories, to verify that focus or
  consent invalidation cannot reauthorize an in-flight replacement.
- Add a deterministic focus-identity state model that exercises 3,906 event
  histories and verifies buffered trigger state is discarded on uncertain
  target changes while same-window title updates preserve it.
- Parse `recent_expansion_outcomes` into the documented JSON array in `wayexpand
  status --json`, preserving `application_result` such as `unverified` or
  `unknown` for diagnostics and support tooling.
- Make `wayexpand upgrade-status` identify when the invoking CLI differs from
  the active user-local installation, avoiding incorrect restart advice from
  a source-built CLI inspecting an older installed daemon.
- Make shared upgrade diagnostics verify installation identity before
  recommending a service restart for status-schema or build mismatches.
- Make `wayexpand certify` distinguish daemon build identity from commit-only
  identity and check whether the invoking CLI matches the active user payload
  before recommending runtime recovery.
- Extend `wayexpand doctor --security --json` with a host probe that creates a
  user namespace and maps the caller's UID/GID, plus relevant kernel settings.
  When daemon mount isolation is absent,
  explain whether the host probe points toward a host restriction or a unit
  setup issue; keep this evidence explicitly separate from proof that systemd
  enforced the sandbox.
- Make the first-run IBus replacement consent and CLI setup prompt state that
  concurrent typing can interleave with non-atomic output, leave partial or
  corrupted text, and cannot be rolled back; clarify that uncertain output is
  never retried, that headless tests do not prove physical-session target
  integrity, and that no accepted physical-session certification exists for
  this route.
- Extend the active-route explanations in the toolbar, first-run view, and
  diagnostics with the same irreversible-output, no-retry, and physical
  certification limits in English, German, and Indonesian.
- Share a bounded process-wide command worker pool and a separate hotkey pool
  across IBus contexts instead of creating five threads per context. Keep
  per-context cancellation, completion routing, and bounded admission; hold
  admission slots until completions are drained so one stalled context cannot
  block shared workers on a full result channel. Close per-context job
  admission atomically before shutdown waits for active work, and model that
  admission race with Loom using the production state transition. Verify that
  another context still completes work while the first context's result channel
  is full. Add regression tests and before/after resource and latency
  measurements, including a 1/4/16-context concurrent command-load profile.
- Count trigger erasure, delimiter reinsertion, and cursor movement in the
  GUI's paced-output duration estimate. Paced typing remains bounded only by
  the explicit `keystroke_max_chars` setting; an interim fixed 100 ms budget
  that refused nearly every keysym expansion was removed before release.
- Report GNOME Shell extension runtime coverage as the exact tested majors
  (46, 50, and 51) instead of the ambiguous "45+" label; these are headless
  compatibility gates and do not imply physical desktop certification.
- Recheck physical input after an output worker completion is observed, then
  resolve the transaction through a monotonic integrity gate. Physical input,
  focus loss, or an uncertain result quarantines target context and prevents
  queued work from proceeding. Add bounded exhaustive event-order coverage;
  this is not a substitute for Loom or live physical-keyboard certification.
- Treat a known-applied replacement with failed cursor repositioning as a
  context-invalidating output result. Stop queued writes and quarantine
  follow-up input because the document cursor no longer matches engine state.
- Keep the daemon running after a non-retryable cursor-placement failure.
  The text was already applied, so the transaction is committed and never
  replayed; the matcher context is reset and later input can continue safely.
- Apply the same commit-and-invalidate rule to undo transactions whose text
  was restored but whose cursor repositioning failed.
- Add a Loom model for the output cancellation/checkpoint race and run it in CI
  under Rust 1.92; constrain the transitive generator version to preserve the
  project's MSRV. Exercise a physical-input monitor and paced-output worker
  concurrently, rather than setting cancellation before the modeled worker
  starts. Model the retired-worker/reconnect gate as well: reconnect must wait
  until the prior backend operation acknowledges shutdown.
- Add a Loom model for command completion publication racing with input-context
  invalidation. Reuse the production generation predicate in both worker
  preflight and engine postflight, and model target-window identity changing
  before the completion is drained.
- Route command and hotkey completion publication and reactor notification
  through one shared delivery transition. Hotkey completion now wakes the
  reactor that drains its bounded result queue. Loom covers enqueue/wake
  interleavings and shutdown release from a full queue; a dropped completion
  never emits a wakeup.
- Cancel a running direct expansion subprocess when its input generation goes
  stale, terminating its owned process group instead of only discarding its
  eventual output. Named broker actions continue to follow their explicit
  authorization and broker-shutdown lifecycle.
- Exercise broker shutdown racing with blocking client-read registration on
  real Unix sockets. Whether registration wins the registry lock before or
  after shutdown, the client connection is canceled and the tracked guard is
  released.
- Centralize reload-result admission in a production predicate and exhaustively
  test path, file-stamp, and fleet-signature mismatches for successful and
  failed loads. Stale results cannot replace the active configuration or
  report an obsolete load failure as current.
- Exercise every trigger split across a focus-update matrix: same-window title
  refresh preserves the typing context, while a different window/application,
  missing identity, or lost focus prevents cross-target matching.
- Document which existing performance percentiles describe daemon-side stages
  and which user-visible latency measures remain uncollected. Prioritize
  physical capture-to-match and interruption-to-output-stop evidence, real
  client integrity, and long soaks before further matcher micro-optimization.
- Generate README and packaging publication-status sections from one dated
  release manifest. Package CI now exercises installation of 1.3.3, upgrade to
  the candidate package, rollback, re-upgrade, reinstall, and removal; a live
  GNOME session after package upgrade remains a separate desktop gate.
- Clarify that active external IME preedit is not observed, distinguish it from
  route-specific local dead-key/Compose guards and committed-Unicode support,
  and show those limits with actionable guidance in CLI JSON and GUI
  diagnostics. Explain that unknown layouts cause a fail-closed refusal; the
  optional Fcitx5 bridge can provide Unicode output but does not add capture-
  side IME or layout awareness.
- Pin GNOME Shell extension compatibility claims to the runtime-tested Shell
  majors (46, 50, and 51). CI now asserts the actual Shell version and runs the
  GNOME input-source, engine-selection, layout, focus, extension-reload, and
  persistence acceptance checkpoints for each advertised major. Older and
  intermediate majors remain undeclared until their runtime gates exist.
- Cancel in-flight GNOME tracker authorization when a client unsubscribes or
  Shell disables the extension; cancel the active D-Bus identity lookup, ignore
  late replies, and test slow, disappearing, and rapidly resubscribing clients.
- Start KWin focus-tracker scripts with `Scripting.start()` instead of the
  `/Scripting/ScriptN` object: KWin can reuse a still-loaded script's ID, so
  `run()` reached the wrong script and the tracker never reported focus,
  silently disabling terminal and browser expansion on the evdev route.
- Do not treat KWin's `kwin_wayland`/`kwin_x11` resource class as the focused
  application. Resolve those windows through KWin's owning desktop-file ID,
  and keep app-scoped matching disabled if that identity is unavailable.
- Pace libei backspace and cursor-arrow key events like typed text. Unpaced
  bursts could lose a backspace and leave a trigger's first character (such
  as a leading `.`) in front of the replacement.
- Seed the Firefox snap's KWin app ID (`firefox_firefox`) in the default
  browser raw-capture list.
- GUI: lay the header out on one row only when its measured contents fit, and
  stop the compact header from claiming the whole window height.
- evdev: stop cutting long typed (terminal and browser) expansions off
  partway when an unrelated `/dev/input` node changes. A device change during
  paced output is rescanned at once, and output stops only if a new keyboard
  appeared; headphone jacks, HDMI audio, mice, removals and permission
  updates no longer interrupt it.

- Keep the KWin focus subscription alive when startup has no usable focus
  snapshot; retain fail-closed app matching while waiting for the next
  compositor focus event instead of repeatedly unloading and reconnecting.
- Place KWin focus-tracker scripts in the validated user runtime directory so
  the compositor can read them when systemd isolates a daemon's `/tmp`.
- Report sanitized evdev key and unavailable-layout activity in live debugging,
  including counters encoded as decimal strings.
- Recover the initial KWin focus snapshot from the uniquely active window in
  the compositor's stacking list when `workspace.activeWindow` is temporarily
  null; keep app-scoped matching unavailable if active-window state is
  ambiguous.
- Report a newly added KWin window immediately when the compositor already
  marks it active, covering sessions where the tracker starts before the first
  window and no later `activeChanged` signal is emitted.
- Recheck KWin's compositor-owned active-window property for up to three
  seconds after tracker startup, covering sessions where the initial snapshot
  arrives late without an activation signal; stop as soon as focus is known.
- Add the explicit `wayexpand debug --focused-app-id` diagnostic to show the
  sanitized focused application ID when terminal-only capture reports an
  allowlist mismatch; never include titles or typed content, and withhold the
  ID when control-socket privacy restrictions are active.
- Include the daemon's app-scope decision in `wayexpand debug
  --focused-app-id`, so terminal-only users can see directly when focus is
  outside the configured allowlist.
- Include Konsole's `konsole` WM_CLASS alongside its desktop-file ID in the
  terminal evdev allowlist, so KWin identity variants retain terminal
  matching without widening capture to other applications.
- Raise the bounded control-socket response limit to 16 KiB so saturated
  diagnostic status remains readable by CLI, TUI, and GUI clients.
- Mark app-scoped evdev health degraded when compositor focus identity is
  unavailable, with a sanitized live-debug remediation.
- Report when terminal-only evdev matching is blocked because the compositor
  has not supplied a focused application ID, separately from the synthetic
  terminal matcher self-test.
- Unload stale KWin focus-tracker scripts only after confirming their daemon
  process is gone and their generated script file is intact.
- Recognize Ubuntu's `chromium-browser` desktop ID in the opt-in
  browser-scoped evdev fallback. Upgrade only the exact previous built-in
  browser allowlist; preserve custom app scopes.
- Track KWin focus through both workspace activation and per-window active
  state changes, coalescing duplicate reports and removing closed windows from
  the bounded subscription set.
- Release GNOME Shell's stage key focus before each synthetic acceptance-test
  key, since Shell can reclaim it between characters; report how many key pairs
  Mutter accepted while keeping target-widget delivery as a separate check.
- Do not describe an app-scoped raw-capture route as terminal-only when daemon
  status reports configured fallback applications; preserve terminal-only
  guidance for terminal-scoped routes and older status snapshots.
- Show the configured raw-capture application count in GUI diagnostics and
  explain that app-scoped matching does not limit evdev's global observation,
  detect password fields, or verify browser insertion.
- Report whether the current focused application is accepted by the daemon's
  evdev app scope, without exposing its identity; use `unknown` when focus
  tracking cannot establish a trustworthy app ID.
- Extend `wayexpand debug --live` to report app-scope changes and content-free
  matcher/output counters, so browser capture, allowlist, matching, and output
  failures can be distinguished without logging app IDs or typed text.
- Let the KWin focus tracker fall back to the owning desktop-file ID when a
  Wayland window has no resource class; app-scoped evdev matching can then
  identify native Wayland applications without weakening its allowlist.
- Let the KWin focus tracker use the window resource name when both the
  resource class and desktop-file identity are unavailable, so app-scoped
  capture can still identify clients that expose only the other WM_CLASS field.
- Expose content-free focus tracker update and app-ID availability fields so
  diagnostics can distinguish missing focus reports from reports without an
  application identity.
- Distinguish evdev device activity from matcher input with sanitized raw-key
  and missing-layout counters; neither keycodes nor typed text are exposed.
- Include a validated IBus package name and version from the latest matching
  coredump in KWin crash diagnostics when the dump provides that metadata.
- Expose whether app-scoped raw-capture fallback is enabled and its configured
  application count in daemon status and `wayexpand health --json`. These
  content-free fields help distinguish an inactive fallback from absent input
  activity without disclosing application IDs or typed text.
- Add a Generate only delivery mode for reusable scripts and configuration
  artifacts. These entries do not participate in keyboard matching and can
  be rendered to a protected file or stdout with `wayexpand new`; WayExpand
  never executes generated content.
- Add an explicit app-scoped evdev fallback for browser input fields. The IBus engine now
  yields matching only in configured `settings.raw_capture_apps`, while the
  evdev companion is restricted to that same authenticated compositor focus
  scope. KWin and GNOME IBus contexts receive app identity from their existing
  authenticated focus bridges; unknown focus fails closed. The IBus-first
  path requires reviewing raw-input privacy and confirming a real IBus
  insertion with `wayexpand setup --backend ibus --evdev-apps`. If no app list
  exists, explicit setup seeds exact IDs for common browsers; custom lists are
  preserved. Existing evdev users can opt in directly with
  `wayexpand setup --backend evdev --evdev-apps --apply`; this does not require
  IBus registration. Raw keyboard observation is still global, password fields
  cannot be detected, and browser replacement remains non-atomic and uncertified.
- Downgrade a non-atomic output transaction to `partial_write` when physical
  input arrives before the daemon accepts its completion, even if the output
  worker has already finished sending. Keep the output actor alive, discard
  stale queued input, and retain a content-free correlated partial-write
  trace even when the worker's detailed diagnostic record was dropped.
- Version `wayexpand health --json` as schema 3 and expose operational and
  route-safety readiness separately, so a live matcher is not mistaken for a
  production-certified route by deployment automation.
- Mark a valid but empty active snippet library as `WX-CONFIG-002` in health
  checks, and report loaded enabled/disabled counts with an actionable reload
  instruction instead of claiming that an idle expander is ready.
- Map daemon configuration failures, paused matching, and refused replacements
  to configuration, input-state, and policy findings in health diagnostics,
  with repair guidance that matches the failing subsystem.
- Point daemon status-schema mismatches in `wayexpand health` to the
  non-mutating upgrade preflight and report them as CLI/daemon compatibility
  failures.
- Pin the `wayexpand health --json` error-object fields in the CLI contract
  fixture so monitoring consumers can rely on stable remediation data.
- Expose sanitized window-tracker connection state, reconnect/disconnect
  counters, failure category, last successful connection time, and retry
  backoff through daemon status schema 30, `doctor --json`, certification
  capabilities, Prometheus metrics, and the GUI diagnostics view. This makes
  compositor focus-tracker interruptions diagnosable without logging
  application identity or content. Restrict Prometheus state and failure
  labels to the documented categories so malformed status cannot leak titles,
  paths, or D-Bus error text.
- Make build-identity test repositories collision-safe under parallel test
  execution, avoiding intermittent CI failures from temporary path reuse.
- Report the count and relative age of recent KWin/IBus helper crashes. Tailor
  recovery to the observed helper state: test a recovered helper before
  recommending a desktop restart, recognize the known Wayland surrounding-
  text crash signature, and give an unavailable helper a direct recovery path.
- Label `setup --check --json` readiness as `ready_for_setup` so automation
  cannot mistake a successful preflight for verified application insertion.
- Publish the IBus factory connection before acquiring its well-known bus name,
  so IBus cannot request an engine during a startup window where the factory
  reports its connection unavailable.
- Cache Quick Picker snippet eligibility when it opens so each search edit
  avoids reparsing form fields and template variables across the library.
- Reuse Quick Picker's ranking scratch buffer between query edits, keeping
  large snippet libraries from reallocating the full candidate list on every
  keystroke.
- Honor each output route's advertised text limit before recommending atomic
  replacement or native text commit, so the GUI directs oversized output to
  manual paste instead of presenting an unavailable insertion plan.
- Keep Chromium startup diagnostics alive long enough to report DevTools and
  process state when the isolated browser acceptance page does not appear.
- Pin CI and compositor-certification checkouts to the immutable workflow SHA
  by default, so queued jobs cannot silently validate a newer PR merge ref.
- Report which invariant fails when the private KWin timeout contract test
  breaks, and assert that scenario output existed before the simulated timeout.
- Pass relative Debian archive paths to APT as local files during package
  smoke tests, rather than letting APT parse them as package release selectors.
- Use HTTPS Ubuntu archive URLs and bounded APT retries in disposable package
  and Ansible integration tests, avoiding runner environments that block
  outbound HTTP mirror traffic.
- Keep the certification workflow contract test aligned with immutable
  workflow-SHA checkouts.
- Pin the long-running GNOME Shell 51 extension runtime job to the immutable
  pull request head SHA so an auto-merge cannot remove its checkout ref while
  Fedora dependencies are installing.
- Show the configured application scope on Quick Picker rows for app-filtered
  snippets, explaining that automatic insertion is limited to any matching
  application while copy-only mode continues to hide those snippets.
- Apply the effective organization policy from both configuration and system
  policy before allowing Quick Picker clipboard fallback; embedded verified-
  target requirements now block manual-copy delivery too.
- Describe missing IBus surrounding-text support as a recent observation rather
  than a diagnosis of the currently focused field. Expand Quick Picker coverage
  for copy-only operation, secret-bearing templates, empty libraries, and
  clipboard handoff without a daemon. Keep the picker alive after copying so
  its Wayland clipboard ownership remains available for manual paste.
- Hide app-filtered snippets in copy-only Quick Picker mode because manual
  clipboard paste cannot preserve verified application identity. Honor
  enforced policy that requires a verified insert target across clipboard
  fallback paths.
- State explicitly that no compositor has accepted physical-session
  production certification; headless CI results are compatibility evidence,
  not a certified desktop route.
- Correct GNOME troubleshooting guidance to distinguish implemented IBus
  focus tracking from still-uncertified physical-session behavior.
- Clarify Quick Picker's copy-only flow when verified insertion is unavailable:
  switch to the target app and paste while the picker remains open to serve the
  clipboard. Avoid suggesting that Escape be sent to the target application.
- In Diagnostics, show when IBus received input but safely declined automatic
  replacement because the target did not provide verifiable surrounding text;
  offer Quick Picker's copy-and-paste path directly from that finding. Explain
  that browser and embedded-editor support depends on the client's text
  capability, without weakening replacement checks or attempting synthetic
  typing.
- Bound each private IBus engine-registry probe and use a monotonic deadline,
  so one stalled D-Bus request cannot defeat the startup readiness timeout.
  Test this against a Unix socket that accepts a real IBus client but never
  answers its D-Bus request.
- Declare the packaged GNOME Shell extension and distinguish package-owned IBus registration from source-install setup. `install-check` now verifies that a distribution package contains the exact bundled extension payload, and package smoke checks cover the extension for default and custom XDG users. The GUI continues through its resumable GNOME setup flow, including explicit authorization and session-restart guidance; setup commands now use the same active configuration path as the open GUI so custom-path installations resume correctly.
- Classify pull request changes so system integration and compositor acceptance
  jobs run when their code paths are affected, while push, scheduled, and
  release runs continue to execute the full matrix. Keep shared core and daemon
  changes connected to every relevant desktop regression suite.
- Reject conflicting Kubernetes context selections and visibly mark rendered
  cluster targets as unverified; validate explicit context names and ignore
  inactive terminal-session reports.
- Require a validated explicit cluster context in Kubernetes operations-pack
  commands instead of inheriting `kubectl`'s ambient default. Prefill that
  field from the opt-in shell report in CLI previews, show the selected target,
  and support an explicit `--kubernetes-context` override for offline review.
- Expand the developer pack's `;;git-review` shortcut to inspect branch state,
  staged and unstaged diff summaries, and whitespace errors without modifying
  the worktree.
- Wait for the private IBus daemon to answer registry requests and register
  WayExpand before starting engine-selection checks, avoiding a startup race
  that could report the daemon as unavailable.
- Disconnect GNOME window-title notifications when the extension is disabled.
  Track input-source activation retry sources and cancel pending calls during
  teardown so stale retries cannot reactivate an input source.
- Correct README compatibility guidance: focused-window tracking is
  implemented on GNOME as well as KWin, while GNOME still lacks real-session
  production certification.
- Add a Criterion workload for repeated IBus surrounding-text updates using
  large multilingual documents, so text-window changes can be evaluated with
  representative Unicode input rather than allocation assumptions alone.
- Preserve partially typed IBus triggers when Shift or an alternate-level
  modifier is pressed between characters, so triggers containing characters
  such as French AZERTY's shifted `2` can still match. Shortcut modifiers still
  reset matching.
- Make offline Markdown validation deterministic and independent of a release
  binary download. Check repository-local links, images, and heading anchors,
  including reference-style links; restore the Operations Guide target linked
  by the command-preview security guidance. Use the same `xdotool type` XTEST
  path for the GTK XKB baseline that the passing X11 terminal baseline uses.
- Verify XTEST delivery into an IBus-free X11 terminal and then ordinary US
  XKB-to-GTK key delivery through GtkIMContextSimple with a direct synthetic
  event before WayExpand-specific IBus insertion. Pin the GTK 3 baseline
  widget's IM module because a desktop-level setting can override the process
  environment. Keep that baseline disconnected from the private IBus daemon,
  validate separate GTK/XIM environment requirements, and record GDK's core
  device event setting in sanitized GTK failure diagnostics.
  Refresh XWayland focus once before the GTK baseline event. Count sanitized
  GDK-to-widget key events and report GTK's effective IM-module, X11 focus,
  active window, XTEST availability, and
  content-free IBus focus/key counters on failures. Force and validate a UTF-8
  locale for xdotool text injection so Unicode passthrough tests exercise the
  target client rather than failing during multibyte decoding. Exercise the
  expected Qt/XIM password-field pass-through checkpoint as well as GTK. Wait
  for Chromium's exact local acceptance page before inspecting its title or
  focusing the browser, avoiding a race with its startup tab.
- Verify GNOME IBus activation against the live IBus manager state and
  confirmed engine name instead of trusting Shell's optimistic current source.
  Report disconnected or sensitive-field-disabled IBus states explicitly, and
  keep password-purpose acceptance checks after layout and restart scenarios so
  they cannot leave the remaining GNOME tests in privacy mode. Register every
  XKB layout exercised by the acceptance matrix before asking Shell to switch
  to it. Add a CI check and update helper for the content-bound GNOME extension
  identity so bundled JS changes cannot leave stale metadata and break installs.
- Preserve both German and French keyboard sources when the GNOME acceptance
  test re-registers WayExpand, and assert that every source used by layout
  switching remains available.
- Record a content-free GTK key-event count on failed desktop insertion checks,
  so XTEST/widget delivery failures can be distinguished from IBus engine
  routing failures without logging key contents.
- Re-resolve XWayland's current display authorization after the simulated
  GNOME logout/login before running the final GTK insertion test.
- Require both an active GTK toplevel and actual focus within the test widget
  for the full stability interval before sending XTEST input. Cover focus loss,
  inactive windows, and the timing boundary with focused regression tests.
  Retry GTK focus requests at a bounded cadence after Mutter activation, while
  keeping the live readiness marker closed until GTK confirms stable focus.
  Re-activate the Wayland target after creating Mutter's virtual keyboard so
  compositor focus and GTK's active state are synchronized before input.
  Capture the active IBus engine before and after each GTK case alongside the
  existing content-free engine counters.
- Register the GNOME acceptance engine through the standard system IBus
  component directory and validate the generated XML before launching Shell.
  Exercise activation, layout-switch, and post-restart behavior through actual
  GTK text fields; keep the zbus-only protocol probe in the dedicated IBus CI
  job so it cannot perturb GNOME's session-managed engine. Refresh the live
  GNOME source list during bounded source activation retries after layout
  switches, and verify GTK insertion again after a Shell restart. Declare and
  check GNOME 51 compatibility for the test-only focus-controller extension;
  its missing version had prevented the headless acceptance test from focusing
  GTK clients on Fedora 45.
- Bind GNOME Shell tracker authorization to exact resolved executable paths
  instead of trusted basenames, remove the test helper from production's
  trusted-client list, and add negative tests for executable-name spoofing.
  This remains same-UID defense in depth, not isolation from malicious
  software running as the logged-in user. Serialize KWin availability probes
  through one bounded worker so a stalled D-Bus call cannot leak a thread per
  diagnostic timeout. Bound GNOME E2E D-Bus calls so an unresponsive IBus
  method cannot hold CI until job timeout, and synchronize the certification
  matrix contract test with current Fedora/Ubuntu, Firefox/Chromium, and
  lifecycle coverage. Keep generated Cargo vendor state outside CI checkouts,
  preserve relocatable vendor configuration in source archives, and let active
  GNOME acceptance runs complete instead of cancelling them on every push.
- Keep the exact test-client executable paths isolated to the headless GNOME
  test session, including the CLI and IBus engine binaries needed to exercise
  source repair and engine activation. Let Debian package builds consume the
  verified external Cargo vendor tree from `CARGO_HOME`, so package CI no
  longer needs to materialize generated vendor files in the Git checkout.
  Refresh the GNOME extension content identity and its metadata contract after
  changing the authorization helper.
- Authorize the same-UID `wayexpand-ibus` engine process for the GNOME
  Shell's existing authenticated input-source and keyboard-layout bridge.
  GNOME previously rejected the real IBus client while the test helper was
  allowed, so switching layouts removed WayExpand from the live source list.
  Add a regression test for the exact installed engine executable identity;
  retain UID and executable checks for every caller, and refresh the extension
  build identity so running-version diagnostics detect the authorization fix.
- Run the GNOME IBus headless client-acceptance suite on Fedora 45/GNOME 51 in
  addition to Ubuntu 24.04 and 26.04. This covers GTK 3/4 replacement and
  Unicode, password-field refusal, Qt/terminal safe pass-through, browser
  fail-safe behavior, keyboard-source switching, and Shell restart. These
  isolated-session results remain separate from physical desktop certification;
  Firefox, Electron, package upgrade/uninstall persistence, and physical
  keyboard scenarios still require dedicated evidence.
- Make the GNOME IBus acceptance test wait for a focused engine context before
  sending its harmless key probe, correlated to a new IBus focus sequence so a
  stale pre-restart context cannot satisfy readiness. Ubuntu 24.04 CI had shown
  the first key could be consumed during post-Shell-restart engine attachment.
  Filter the e2e client to D-Bus signals. Extend headless Ubuntu coverage to
  GTK 3/4 replacement and Unicode, password-purpose refusal, Qt/XIM and xterm
  exact pass-through, and US/German/French layout switches. Keep Firefox,
  Electron, and physical-session results uncertified until independently
  tested.
- Expand the GNOME IBus acceptance plan to Fedora 45/GNOME 51 and supported
  Ubuntu 24.04/26.04 releases, with independent GTK 3/4, Qt, Firefox,
  Chromium, Electron, and terminal cells for US, German, French, AltGr, and
  active layout switching. Require Unicode, password-field, focus-change,
  Shell restart, upgrade, and uninstall results. Require per-cell review
  artifacts and reject evidence from headless sessions.
  Validate evidence reports without promoting missing or unsupported cells;
  run the hosted headless GNOME acceptance suite on both Ubuntu releases and
  keep physical-session certification explicitly separate.
- Make first-run GNOME setup a guided path: show prerequisite and IBus checks,
  distinguish a registered source from an active one, and offer source
  activation/recheck actions directly in onboarding. An IBus connection alone
  no longer marks GNOME configured. Restart and replacement-authorization
  states stay in the guide instead of forcing users into advanced Diagnostics;
  the dedicated real-application test remains the only way to mark the route
  verified.
- Recover interrupted GNOME Shell extension installs from a private, fsynced
  transaction journal. The installer holds a per-extension flock, rolls back
  an uncommitted directory exchange on the next setup run, retains a committed
  build while cleaning its backup, and removes partial journal writes. Add
  regressions for interruption before/after the switch and after commit, plus
  explicit stale GNOME setup-marker coverage; stale markers remain visible for
  diagnostics but cannot resume and can be cancelled.
- Keep IBus async workers absent for text-only configurations and add a
  regression that verifies worker startup/removal follows configuration reloads.
  Replace the hotkey worker's timed channel wait with a wakeable bounded queue,
  avoiding an idle 50 ms shutdown wait during worker teardown. Add an IBus
  context benchmark for construction, reload, process thread count, RSS/PSS,
  and p50/p95/p99 key processing; the 16-context baseline shows 80 workers,
  establishing the need for a shared bounded pool.
- Rework Getting Started around the GUI-first onboarding flow, and document
  app-filter availability by route. GNOME focus updates are supplied by the
  Shell extension and bound to IBus contexts, but remain uncertified in
  real-session applications.
- Build release payloads against Ubuntu 24.04 LTS and pin distro package
  install smoke checks to Ubuntu 24.04/26.04 and Fedora 45. Clarify in
  packaging docs that CI coverage is not the same as published package
  channels; refresh publication status from current GitHub and Launchpad
  inventories.
- Keep GNOME extension readiness distinct when Shell status queries fail:
  session-bus failures and unknown state now produce targeted diagnostics,
  and logout/login is recommended only when the live Shell reports that the
  installed extension build is not loaded in this session. A missing
  `UserExtensionsEnabled` property is no longer treated as enabled.
- Strengthen release-archive validation for the optional PolicyKit action
  policy: assert the policy action and authentication defaults, regular-file
  type, and mode 0644. The binary packager includes the policy artifact.
- Limit first-run desktop verification to the dedicated harmless, global
  `:wayexpand-test` tutorial expansion. App-filtered snippets are excluded from
  desktop-test choices, and the dialog presents the exact trigger and expected
  text before asking the user to type; application type is a simple report
  choice rather than a technical class string.
- Treat IBus configuration-generation handoff failures as unhealthy and
  expose the requested/published generation mismatch in stable GNOME/IBus
  diagnostics. Keep async workers enabled for form-only libraries so field
  completion continues to work after skipping workers for text-only configs.
- Version GNOME setup continuations with their originating GNOME Wayland
  session and creation time. Resume only in a matching session, ignore expired
  or unsupported markers for route selection, and provide
  `wayexpand setup --cancel-resume` to discard abandoned setup state.
- Bind GNOME IBus engine contexts to the authenticated Shell window observed
  at IBus focus-in. Revalidate that window on key processing and clear
  application identity after focus changes or tracker loss, keeping
  app-filtered snippets fail-closed when the association is uncertain.
- Exercise the IBus service path with two independent input contexts across
  GNOME editor/terminal focus changes. Verify that app-filtered replacements
  are suppressed in the terminal and become available only after the context
  refocuses the authorized editor.
- Make the real-application insertion test an explicit onboarding stage and
  update Getting Started so matcher success is never described as desktop
  verification. The GUI now labels configured-but-untested routes and maps
  GNOME session restart and replacement-authorization failures to distinct
  next steps; only a user-confirmed exact insertion is shown as working.

- Defer GNOME extension setup until after backend selection, policy checks,
  IBus preflight, and replacement authorization. A rejected route no longer
  installs or enables the extension, and backend selection failures no longer
  initialize a configuration file. Interactive setup now presents the
  selected backend and planned changes for approval before applying them;
  `--apply` selects the recommended route and approves that plan. GNOME
  extension files and enablement settings remain in the IBus setup transaction
  until verification succeeds, and route-verification failures roll them back.
- Install GNOME Shell extension updates from a staged, fully verified directory
  and switch the complete payload atomically. Retain the prior directory and
  GNOME enablement settings until live activation, tracker protocol, and build
  identity checks pass; restore them on failure. Isolate GNOME's internal
  keyboard-manager calls behind a feature-detecting compatibility boundary
  with fail-closed tests.
- Include the optional Action Broker PolicyKit policy in binary release
  archives and assert its presence and action identity in release packaging
  tests.
- Compile the effective IBus configuration once per generation and share its
  validated snapshot and immutable matcher across engine contexts. Each IBus
  context retains its own mutable typing state. Add a Criterion benchmark for
  10,000-entry libraries with 1, 4, and 16 contexts.
- Publish IBus configuration reloads as one generation handoff: acquire the
  factory, instance registry, and every context lock before updating any
  engine. Poisoned locks retain the previous generation and surface
  `WX-IBUS-RELOAD-001`, published/requested generations, and stale-context
  counts through IBus, GNOME, and sanitized support diagnostics.
- Keep the per-user source installer focused on runtime binaries instead of
  building certification-only executables, and direct ordinary desktop users
  without Cargo to the package and release installation paths. Debian and RPM
  packages now recommend IBus and PolicyKit for the optional GNOME setup flow;
  release archive smoke tests also verify the desktop launcher is present.
- Make first-run GUI completion depend on confirming an exact desktop-test
  result in the selected application. Deferring the test keeps onboarding
  incomplete; any enabled static snippet can be selected, so `;;hello` is not
  required. Offer an explicit copy-only Quick Picker for manual paste without
  querying focus or enabling raw keyboard capture. Clarify that local matcher
  checks do not verify insertion in a desktop application.
- Make GNOME's first IBus setup resumable across the logout required to load a
  newly installed Shell extension. Setup saves only a fixed, private resume
  marker, stops before IBus activation with `WX-GNOME-SESSION-RESTART-001`, and
  the GUI offers to resume after login. Consent and administrator authorization
  are requested again through their normal explicit flows. Recommend distro
  packages for ordinary installs because they ship the shared IBus manifest
  and system-owned engine executable together; retain source/archive installs
  as developer paths. GNOME's live source is snapshotted only after the Shell
  bridge is verified, and refusal of non-atomic replacement stops before IBus
  registration or source activation.

- Declare the GNOME Shell tracker compatible with GNOME 51 and run an isolated
  test against Fedora 45's GNOME Shell 51 package. The test verifies extension
  loading, its live build identity, the exported tracker protocol, active
  input-source queries, and live US/German layout switching; this is runtime
  compatibility evidence, not desktop route certification.

- Give IBus normal-field input and target-insertion checks stable, distinct
  problem IDs in `wayexpand ibus status --json`. Output failures, emitted but
  unverified replacement actions, and no observed insertion now have separate
  diagnoses and safe manual verification guidance.

- Give missing or non-IBus KWin Virtual Keyboard configuration a stable
  `WX-KWIN-IBUS-001` finding and the same explicit selection, logout, and retest
  instructions used by other KWin input-routing failures.
- Require the GUI's IBus setup preflight to verify that a shared component is
  multi-user safe before skipping administrator integration consent. A legacy
  system manifest that points into one user's home now offers the repair path.
- Detect a stale or unverifiable daemon before requesting the terminal-only
  matcher self-test. Report `WX-VERSION-001` with the upgrade command instead
  of mislabeling an old daemon's unsupported response as invalid test data.
- Include compositor input-method routing, normal-field input, and observed
  expansion stages in setup readiness, including warnings for shared IBus
  manifests that point into one user's home. A registered and running IBus
  engine no longer obscures the case where KWin is not routing application
  input to IBus. Summarize integrated checks as degraded when warnings exist
  and incomplete when a prerequisite is failed or unknown.
- Add a machine-readable `route_safety` section to `wayexpand health --json`
  so an operationally connected route also reports missing sensitive-field
  detection, target-identity evidence, non-atomic compatibility overrides,
  and the lack of production certification. Operational health and security
  readiness remain separate.
- Make GNOME interactive diagnostics and setup preflight use any enabled static
  snippet for an optional real-app test. Prefer `;;hello` only when it is
  testable; exclude command-backed and templated snippets so existing custom
  libraries do not appear to lack a desktop test.
- Pass IBus key events through untouched when the client lacks advertised
  surrounding-text support. This prevents matching from consuming trigger
  characters that cannot be safely replaced; browser and real-daemon acceptance
  tests verify exact trigger preservation and content-free pass-through telemetry.
- Synchronize the GNOME browser acceptance test with an armed marker after its
  focus and telemetry baselines are recorded, so the shell sends the test trigger
  only after the correlated browser measurement is ready.
- Update the GNOME acceptance summary to require and describe browser pass-through
  safety when Chromium does not support IBus surrounding text.
- Correlate the Chromium IBus acceptance trigger with its new focused IBus
  context, and include content-free focus, key, and refusal counters when the
  acceptance run cannot verify insertion or safe pass-through. Failure
  diagnostics encode only the fixed test-field value as Unicode code points.
- Clarify that systemd AF_UNIX-only restrictions block direct IP sockets but
  do not prevent network access relayed through an authorized local Unix-socket
  service.
- Require a live WayExpand engine process before reporting GNOME IBus selection
  ready, so stale global-engine state cannot mask a stopped engine. Update the
  IBus acceptance client to bind an already-selected global engine to its
  focused diagnostic context, matching the toolkit focus path; otherwise the
  selected descriptor could pass while the test context remained unattached.
- Report `commit_matches` as false when a source-archive build identity is
  unverified, even if its placeholder commit string happens to match.
- Treat the GUI's `dirty-unknown` source-archive build identity as unverified
  in first-run guidance and build-state regression tests.
- Keep GNOME extension diagnostics useful across a Shell restart by verifying
  the live tracker identity when the Extensions manager query is temporarily
  unavailable. Treat matching `dirty-unknown` build labels as unverified in
  live daemon explanations.
- Let GNOME Shell's input-source manager select the IBus engine without a
  competing `ibus engine` request, which could cancel activation and leave the
  source selected without a live engine after a Shell restart.
- Report terminal-only coverage as a limit of the daemon route, not proof that
  browser fields are unsupported globally. Other input routes such as IBus may
  cover browsers; `wayexpand health` now leaves that combined coverage unknown
  unless it has been verified.
- Detect a shared IBus component that resolves its engine executable inside
  one user's home directory. Report `WX-IBUS-MULTIUSER-001` with the explicit
  system-integration repair path instead of treating the registration as
  fully healthy on multi-user workstations.
- Prevent package smoke CI from depending on uninstalled Python/account tools,
  and print the failing package-test stage on errors. Give the headless GNOME
  and KWin jobs enough time to install desktop dependencies before their
  acceptance tests run; install Xwayland for GNOME Shell's headless session and
  omit recommended packages from KWin's install.
- Wait until the Wayland clipboard selection's MIME types arrive before
  reading its data-control offer. Make the KWin clipboard acceptance fixture
  advertise UTF-8 plain text explicitly and preserve content-free daemon
  counters when the clipboard insertion case fails.
- Activate GNOME E2E extensions through GNOME Shell's extension manager after
  writing the enabled-extension setting, and stage them under GNOME's
  documented per-user extension directory before checking activation. Fail
  before changing dconf if the test escapes its private HOME/XDG directories.
- Correct the KWin/IBus crash guidance: a recent helper coredump is evidence
  of a crash, not proof that the current helper is still down or that a
  specific upstream patch fixes it. Direct users to the exact backtrace,
  current distribution package, and a real application retest.
- Require shell snippets in reviewed packs to quote untrusted environment,
  clipboard, and session-context values. Add `{{shellq:env:NAME}}` for
  allowlisted environment variables, using the explicitly reported shell.
- Count an IBus field as having delivered input when the engine observed keys
  and surrounding-text reports from a normal field, even if a later capability
  update says the client does not advertise surrounding text. Keep target
  insertion verification as a separate check.
- Require the GNOME Shell tracker to authenticate callers before returning
  active keyboard-source/layout data or switching the input source, using the
  same UID and executable checks as window subscriptions. Bound outstanding
  authorization calls and return pending calls when the extension is disabled.
- Normalize GNOME Shell's string user ID and D-Bus's numeric peer UID before
  comparing them. The tracker still requires the same UID and an approved
  WayExpand executable; diagnostics now distinguish a rejected daemon client
  from an unavailable extension.
- Read GNOME's live active input-source XKB map, model, and options from the
  exact Shell InputSourceManager settings source, then track changes for evdev
  matching. GNOME 45, whose session settings lack a model field, uses
  Mutter's `pc105` default. Unknown or unsupported sources continue to fail closed.
  `wayexpand doctor --gnome` reports the layout-provider state with a repair
  path.
- Reuse the GNOME layout snapshot between unchanged polls so the daemon only
  recompiles XKB state when the active source, map, model, or options change.
- Exercise the matcher's live validated snapshot under terminal-only admission
  during setup checks. The bounded self-test returns only status and detail,
  never trigger or replacement text, so a stale file on disk cannot mask a
  terminal app-scope or matching failure.
- Remove the legacy Plasma GTK/Qt IBus overrides previously written by setup.
  KWin's native IBus Wayland route is compositor-managed; setup and diagnostics
  now catch conflicting toolkit overrides instead of encouraging them.
- Make both human and JSON `doctor` health reflect stable blockers on the
  currently selected IBus route. An unselected optional IBus route and
  unknown per-field activity remain informational.
- Give IBus replacement refusal under `compatibility_mode = "off"` the stable
  `WX-POLICY-001` finding so setup, diagnostics, and support reports identify
  missing replacement authorization consistently.
- Attach the documented `WX-IBUS-001` and `WX-IBUS-002` IDs to generic engine
  registration and selection failures, and include available IDs in the human
  `doctor` route summary.
- Keep recent KWin/IBus Wayland helper crashes visible after the helper has
  restarted. Diagnostics now report a recovered bridge as unstable instead
  of treating its current process presence as a clean pass.
- Parse KWin's persisted `InputMethod[$e]` KConfig key as well as the plain
  key, so KDE IBus routing is not falsely reported as missing. Include an
  explicit terminal-only application scope in health output so `ready` does
  not imply browser coverage when evdev matching is restricted to terminals.
- Filter IBus Wayland crash history by the current user before applying the
  diagnostic result limit, so another account's crash volume cannot hide it.
- Require shell command pack fields to use shell quoting or a validator whose
  allowed characters are safe as an unquoted shell token. A semantic
  validator or `free_text=true` alone no longer clears shell-injection review.
- Resolve IBus and GNOME input-readiness finding IDs through
  `wayexpand help finding`, with the specific repair and retest steps for each.
- Report an unreachable IBus daemon as `WX-IBUS-004` in `wayexpand debug`,
  instead of treating a live engine process or remembered selection as enough
  to diagnose browser input readiness.
- Suppress the downstream “no field input” warning when a failed IBus daemon
  or KWin bridge already explains why client text cannot reach the engine.
- Inspect the running Plasma shell environment as well as the systemd manager
  for legacy GTK/Qt overrides that can conflict with native Wayland IBus.
  Setup removes its own recognized legacy override script and clears matching
  values from the user service manager.
- Make IBus's no-surrounding-text guidance app-agnostic. It no longer treats
  every unsupported field as a terminal or suggests terminal-only evdev for a
  browser; the status explicitly says that telemetry does not identify the app.
- Clarify that IBus `field-input` readiness is aggregate across recent fields
  and cannot verify input from a particular browser. Its recovery guidance now
  describes the safe counter-only watch as activity evidence, not replacement
  proof.
- Stamp dirty development builds with a deterministic digest of tracked and
  untracked Rust, extension, asset, systemd, and embedded manifest inputs;
  publish the exact daemon version in runtime status; and use it to detect
  same-commit CLI/daemon skew during upgrade and health checks. A dirty client
  no longer treats a legacy same-commit daemon as verified. If a dirty-tree
  digest cannot be computed, report the identity as unverifiable instead of
  reusing the bare commit identity; daemon status also reports unknown build
  metadata as unverifiable instead of mislabeling it as a build mismatch.
- Correct backend tradeoff documentation that implied browser insertion was
  supported, and add browser troubleshooting steps that distinguish missing
  IBus input from unavailable surrounding text without recommending evdev.
- Probe IBus liveness on the private bus address returned by `ibus`, avoiding
  a false daemon-down report when the engine is responsive but does not own
  `org.freedesktop.IBus` on the desktop's general session bus.
- Diagnose an unavailable KWin IBus Wayland bridge separately from toolkit
  environment settings. Native Wayland browser input depends on the compositor
  bridge, and the doctor now reports `WX-KWIN-IBUS-001` with a repair and
  retest path when that bridge is stopped or unavailable.
- Detect recent per-user `ibus-ui-gtk3` segmentation faults through bounded,
  sanitized `coredumpctl` metadata and report `WX-KWIN-IBUS-002` with the crash
  PID and a package-update/retest path. Preserve the same stable finding in
  `wayexpand debug --json` instead of dropping crash-specific IDs.
- Bound the IBus fake-broker test listener, preserve the caller's broker-socket
  environment across tests, and verify the request is received before checking
  asynchronous insertion delivery.
- Clean partial Git library checkouts explicitly and surface staging cleanup
  failures instead of silently ignoring failed removal.
- Parse the packaged IBus component XML in package smoke tests instead of
  matching an indentation-sensitive line, so valid Debian and RPM manifests
  pass the installation gate. Install Python and account-management tools
  explicitly in both distro containers, and report smoke-test stages in CI.
- Restrict the IBus action-collection helper that assumes emission succeeded
  to unit tests. Production hosts must use the acknowledged emission callback
  before expansion accounting or undo state is committed.
- Publish validated Git libraries with Linux `RENAME_NOREPLACE`, so concurrent
  add operations cannot replace a directory created after the initial check;
  report directory-sync failures as activated-but-durability-uncertain.
- Apply the aggregate Git library network budget across the initial clone and
  approved-revision fetch, so each transfer is limited to the remaining
  allowance instead of receiving a fresh full budget.
- Make IBus setup stop with a stable `ACTION REQUIRED` result when route
  diagnostics find a hard failure or a duplicate global capture route; a
  configured-but-unavailable route is no longer reported as setup success.
- Make the GNOME GTK insertion acceptance helper acknowledge window activation
  only after Mutter reports the target window focused, with bounded retries and
  a specific timeout error. This prevents the test from sending its IBus trigger
  to an unfocused GTK client. The GTK client waits for entry focus before sending
  input; it no longer blocks on GTK's top-level active flag, which remains false
  in the headless GNOME session even after Mutter confirms focus. The harness
  stops retrying after the controller's
  bounded focus timeout, preventing a five-second failure from being multiplied
  into a several-minute loop. The GTK client retries child-entry focus requests
  while waiting for Mutter's confirmed toplevel activation, since an early
  Wayland focus request can be ignored before Mutter activates the window.
- Use the current `wayexpand config validate` command in the package install
  smoke test so Debian and Fedora package checks reach the installation audit.
- Keep IBus's normal configuration engine enabled in the GNOME acceptance
  session, and wait for IBus itself to confirm WayExpand activation before the
  GTK insertion check. Preserve the system IBus component directory alongside
  the private test component so GNOME can resolve its configured keyboard
  layout engines.
- Preserve isolated IBus and GNOME end-to-end logs as short-retention CI
  artifacts, including on test failure, so input activation and GTK insertion
  regressions have actionable diagnostics tied to the tested commit.
- Do not read focused-window titles for app-ID-only tracker subscribers; title
  retrieval now occurs lazily only for an explicit title-filter subscription.
  The GNOME lifecycle acceptance test also verifies that the registered IBus
  source remains configured across a Shell restart before reactivating it and
  repeating GTK insertion.
- Drive the GNOME GTK insertion acceptance test through a CI-only uinput
  keyboard. Wayland correctly rejects GTK's in-process synthetic key helper;
  the virtual keyboard now sends the harmless trigger through Mutter, the
  active IBus source, and the GTK input-method context. Give the GTK test app
  a stable ID, present it, and activate it through the test Shell controller
  before input.
- Pin both GDK and GTK to version 3 in the GTK3 IBus acceptance client so
  newer runner images cannot load GDK4 before the GTK3 insertion test.
- Extend `wayexpand doctor --gnome` with a running daemon build/schema check and
  actionable per-stage findings: stable error IDs, observed evidence,
  remediation commands, and retest instructions. In GUI Diagnostics, show
  IBus configured, running, and user-verified-in-an-application as separate
  states; setup completion without a confirmed desktop insertion remains
  unverified.
- Keep distro-owned IBus component registrations intact when a per-user source
  install runs; distinguish the package engine path from the root-owned shared
  source-install engine path in the installation contract. Make `install-check`
  validate the staged engine independently from live IBus registration, use
  contract-declared package paths for the default config and IBus manifest, and
  resolve empty/invalid XDG roots consistently with the installers.
- Keep GNOME activation checks tied to the registered source and the live
  Shell `InputSourceManager` bridge. The deprecated `current` setting and
  `mru-sources` history cannot establish activation; support reports now use
  the same live evidence contract and tests cover legacy-setting readback.
- Let setup complete when `;;hello` is absent. It now offers a configured,
  enabled, non-command expansion for the optional real-app test, and reports
  `CONFIGURED, AWAITING TEST` when no suitable trigger exists instead of
  treating the missing sample as a backend failure.
- Bound GNOME Shell focus/title notification work: updates are coalesced, each
  subscriber has at most one in-flight D-Bus call plus one latest pending
  snapshot, and subscribers that time out are disconnected. A 100,000-update
  stress test covers stalled and delayed subscribers.
- Treat GNOME window-title access as a per-request opt-in: switching an active
  tracker connection back to the title-free subscription clears queued title
  snapshots, and test that title-free D-Bus snapshots contain no window title.
  Extend the isolated GNOME upgrade/logout test to re-activate the IBus source
  through GNOME Shell and verify GTK insertion after Shell reload.
- Perform GNOME tracker subscriber credential checks asynchronously so the
  Shell main loop does not block on session-bus replies. Bound and deduplicate
  pending authorization requests, and cancel pending subscriptions on client
  unsubscribe or extension shutdown. The headless GNOME session test verifies
  that a generic session-bus peer receives an explicit access-denied response.
- Reduce GNOME focus-data exposure: default tracker subscriptions return app
  and opaque instance IDs without window titles. Only verified WayExpand
  executables can subscribe. The daemon now requests titles only while an
  enabled `title_contains` snippet filter needs them, and reconnects the GNOME
  tracker when a config reload changes that requirement. The extension build
  identity covers every imported implementation module.
- Honor `XDG_DATA_HOME` consistently in source and release-archive installs,
  uninstall, and `install-check` for desktop entries, icons, metainfo, manuals,
  and GNOME integration. Reject relative data roots and test installations
  with a custom data directory.
- Extend the headless GNOME session test to register the IBus component,
  register and activate the GNOME IBus source through Shell, then verify that
  the already active WayExpand engine expands a trigger in a controlled IBus
  input context and a GTK 3 entry. It writes the deprecated `current` index
  and asserts CLI readiness still requires live Shell activation. It also
  simulates updating extension files while an older build is loaded and
  asserts diagnostics do not call that state current. The build-assessment
  unit test covers `logout-required`; the session test restarts Shell and
  verifies the newly loaded build matches. Physical-session certification
  remains explicitly unverified, and the test checks named lifecycle
  checkpoints instead of a hard-coded pass count.
- Simplify the GUI's IBus setup into a preflighted, single guided flow. It first
  checks whether the component registration is already valid, only presents
  administrator-registration consent when it is missing or invalid, and keeps
  non-atomic replacement consent as a separate explicit choice.
- Continue the GUI setup automatically after route preflight, explain the
  administrator registration step before consent, guide users to GNOME's
  input-source selector when WayExpand is registered but inactive, and offer
  an optional real-app expansion test using any eligible saved static snippet;
  setup does not depend on the `;;hello` sample.
- Expand `wayexpand doctor --gnome` into input-capture, snippet-insertion,
  and GNOME Shell window-tracking sections. Report extension installation,
  loaded state, live build identity, D-Bus handshake, and sanitized focus-event
  evidence; version the detailed JSON report as schema 2.
- Preserve both stdout and stderr from failed GUI setup tasks in a bounded,
  sanitized diagnostic report. The report identifies the last setup stage, a
  stable problem ID, a suggested remedy, and rollback status; Diagnostics now
  offers a “View diagnostic report” action and copyable full output.
- Give the GNOME Shell window tracker a content-bound build identity. The
  running Shell extension reports the build identity from its loaded metadata;
  `doctor` and setup compare it with the installed extension and distinguish
  `current`, `update-required`, and `logout-required`. The daemon refuses to
  use a tracker whose loaded build identity is missing or stale.
- Separate the bundled default-configuration template check from validation of
  the active user configuration in `wayexpand install-check`. Source and
  release-archive installers now include the template in each immutable
  payload, and installer tests verify both template and active-config files.
- Correct the shared installer contract to describe system-wide IBus
  registration and its system-owned executable paths. `install-check` no
  longer treats an ordinary per-user IBus component directory as registration
  evidence; contract tests guard this boundary.
- Register user-installed IBus engines through one root-owned executable at
  `/usr/local/libexec/wayexpand/wayexpand-ibus`; shared component XML no longer
  points into the installing user's home directory. Setup journals the shared
  executable and component together for rollback, verifies trusted ownership
  and permissions, and reuses the same registration for later users.
- Replace GNOME's deprecated, ignored `input-sources current` setting with a
  GNOME Shell `InputSourceManager` bridge. Setup activates through Shell and
  independently reads back the live source; diagnostics no longer infer
  activation from a gsettings write. Rollback restores the Shell-reported
  source while retaining unrelated user changes, and the headless GNOME E2E
  now exercises Shell activation and readback.
- Make interactive `wayexpand setup` finish with an explicit `WORKING`,
  `CONFIGURED, AWAITING TEST`, or `ACTION REQUIRED` result. A failed or
  unconfirmed real-app test no longer exits as a successful setup, and a
  verified result names the tested scope while preserving the distinction
  between that app and broader desktop certification. GNOME Wayland setup
  explains that existing keyboard sources/layout remain in place.
- Let bare `wayexpand setup` recommend IBus when its client and WayExpand engine
  are installed but the running IBus registry has not loaded the component
  yet. Keep route diagnostics grounded in actual installation/registration
  evidence and explain that setup will register the component itself.
- Preserve GNOME input-source identifiers faithfully when parsing and restoring
  GVariant escaped, Unicode, and control characters.
- Keep the GUI's first-run status aligned with the CLI's explicit setup result;
  activating an input route without a real insertion test now opens Diagnostics
  and reports “Configured, awaiting test” instead of generic success. A
  “Working” status is reserved for a user-confirmed real insertion.
- Run the Desktop Integration Test from the GUI after a target-field consent
  step. The GUI shows the expected static replacement, asks the user to type
  the trigger once, and requires a separate exact-result confirmation; it never
  sends Enter or retries an uncertain insertion. Its review dialog separates
  observed capture and output activity, states that trigger correlation is
  unverified, and keeps long replacements inside a scrollable preview.
- Add GNOME-specific `wayexpand doctor --gnome` conclusions and a guided
  `wayexpand debug --gnome --interactive` real-app test. The test distinguishes
  configured routing from uncorrelated activity and user-confirmed insertion;
  it never logs entered or replacement text. Add `wayexpand support --gnome`
  with GNOME/IBus source, sanitized component-location, service, policy, test,
  and stable error-ID data (support schema 3). Make terminal evdev coverage an
  optional follow-up offered only after the core IBus insertion is confirmed;
  `--yes` cannot implicitly enable raw keyboard capture.
- Make missing system IBus registration an explicit setup choice. User installs
  show the registration plan and ask separately before a one-time administrator
  authorization; `--yes` alone cannot invoke it, while
  `--install-system-integration` is the explicit scripted retry. The GUI also
  asks separately from non-atomic replacement consent. Explain alternatives
  when `pkexec` is unavailable and remove private staged manifests with an
  automatic cleanup guard on every exit path. Document GNOME IBus certification
  coverage by Fedora, Ubuntu LTS, GNOME Shell range, and GTK 3/GTK 4/Qt/browser/
  terminal clients; all remain untested pending real-session evidence.
- Journal the IBus component's original bytes, SHA-256, mode, and ownership
  before setup replaces it. On failed activation, restore the prior component
  or remove a newly installed one, restore setup-written consent and terminal
  configuration only when the config revision still matches, and restore the
  terminal service drop-in and any setup-created empty directories. The error
  now reports restored and remaining changes explicitly; an explicit
  replacement consent rollback is named instead of being silent.
- Replace the GUI's IBus setup consent dead end with a pre-setup explanation and
  explicit checkbox. The GUI passes `--accept-non-atomic-replacement` only
  after that choice; `--yes` alone still cannot authorize replacement. Setup
  completion now distinguishes route configuration from a verified real-app
  insertion, and first-run status shows Installed, Configured, and Verified
  working separately.
- Avoid restarting an already registered IBus session during setup. When a
  registry refresh is needed, check the restart command result, use a discovered
  systemd user unit only when its MainPID owns the IBus daemon, and verify the
  daemon, GNOME Shell session, and engine registry reconnect before activation.
  Report `WX-GNOME-IBUS-RESTART` with separate registry/session evidence and
  preserve or restore GNOME input-source state on failed activation. Recheck
  GNOME's active source and session state after setup to catch concurrent
  source changes.
- Register the WayExpand IBus engine in GNOME's typed input-source list while
  preserving existing keyboard sources and order. Setup selects the GNOME
  source, verifies the saved registration and active source, and restores the
  prior GNOME settings if activation later fails. IBus diagnostics now report
  GNOME source registration and selection separately from IBus preload state.
- Stop treating GNOME desktop detection as evidence that input reaches the
  engine. Report GNOME Wayland/Shell session, source registration, active
  source, normal-field input, and target insertion independently. Readiness
  now distinguishes configuration from operation; schema 2 leaves target
  insertion unknown until independently confirmed. Add
  `wayexpand repair --gnome-input-source` with rollback on activation failure.
- Continue permissive AutoKey imports when an individual nested directory or
  directory entry cannot be read. Preserve accessible phrases and report each
  skipped path with a remediation; strict imports still fail on the same
  errors. An import with only inaccessible entries now returns its skipped
  report instead of a generic no-phrases error.
- Add GNOME window tracking: a bundled GNOME Shell extension (GNOME 45+,
  `wayexpand-window-tracker@cyberducttape.github.io`) reports the focused
  window's app ID, title and Mutter window ID to subscribers only, and the new
  `wayexpand-backend-gnome-window` tracker accepts reports only from the
  process that owns `org.gnome.Shell`. The daemon, `wayexpand doctor`, backend
  selection and the GUI's app detection use it on GNOME, so `app_filter`
  snippets work there. `wayexpand setup` installs and enables the extension
  (packages ship it under `/usr/share/gnome-shell/extensions/`), and doctor
  reports its state with a fix (`gnome_window_tracker` in `doctor --json`).
  `doctor --json` reports `feature_support.app_filter.status` as
  `kwin_or_gnome_extension`. The support matrix lists GNOME app filters as
  implemented and awaiting real-session evidence. `scripts/test-gnome-e2e.sh`
  and the `gnome-e2e` CI job test the extension in a headless GNOME Shell.

- Offer the enabled `;;hello` desktop integration test immediately after
  interactive setup. Noninteractive setup reports activation separately and
  gives the explicit test command; setup diagnostics distinguish real-app
  confirmation from an unverified backend connection.
- Report installation methods for the running CLI, PATH-resolved executable,
  and daemon, including warnings when PATH or service payloads select a
  different installation.
- Add an explicit `--source=control` daemon mode for the control service. It
  starts no stdin reader and runs a dedicated control-only reactor path instead
  of treating closed stdin as the runtime's lifecycle mechanism.
- Make the release-mode IBus broker completion test wait for its correlated
  output rather than failing when CI scheduling exceeds a short quiet window.
- Give each interactive desktop test a generated content-independent diagnostic
  ID. Aggregate capture/output counters now report activity as uncorrelated and
  explicitly say the test trigger was not independently confirmed; any backend
  transaction ID is labeled as time-window evidence until the user verifies
  the target text.
- Allow root-run evdev permission previews without `SUDO_USER` when the
  selected active-seat preview does not need an account change. Add validated
  `--user USER` selection for group-membership operations and regression tests
  for userless dry runs, missing users, and input-group previews.
- Separate setup diagnostics into installed artifacts, desktop integration,
  and operational runtime checks. Probe loaded systemd units and their actual
  `ExecStart` executables, live IBus registration/manifest resolution, daemon
  schema/build/config/output health, and CLI/PATH/running-daemon installation
  identity. Keep target insertion explicitly `not_tested` until a real client
  test confirms it.
- Snapshot installed, enabled, and active state for every IBus-related user
  service. Setup now fails if a conflicting capture service cannot be stopped
  and verified inactive; rollback independently restores prior enablement and
  activity, then checks the resulting systemd state.
- Require companion service restart commands to succeed, then verify the
  serving daemon through its control status: build and schema identity, active
  config generation/path/state, expected source/backend, and live output
  readiness (plus evdev capture/matching readiness for terminal companions).
- Make IBus setup return stable incomplete status `WX-POLICY-001` when
  replacement remains disabled by `compatibility_mode = "off"`. The route can
  finish activation, but `--yes` no longer leaves a misleading configured
  success message when user authorization is still required.
- Update the support-bundle smoke test to validate report schema 2, including
  private file output. Pin the fuzz runner to cargo-fuzz 0.13.2 and retry its
  installation on transient registry/build failures.
- Make `wayexpand upgrade --apply` wait up to five seconds for the restarted
  daemon to publish status before failing its health check. When build identity
  remains unknown or mismatched, report the CLI and daemon revisions and give
  specific recovery guidance before/after automatic rollback.
- Report stale IBus-owned `wayexpand-ibus` processes after an upgrade by PID and
  executable path, including processes launched through wrappers whose kernel
  process name differs from the engine executable. Print the explicit
  `ibus restart` command needed to load the current engine, and include the same
  process inventory in `upgrade --check --json`.
- Run the headless GNOME E2E test in user session mode and support both GNOME
  Shell extension-management D-Bus object paths. Add path-fallback regression
  coverage and a test-only Shell extension that activates mapped test windows,
  allowing the tracker test to verify compositor-reported app-to-app focus
  transitions and focus loss deterministically. This does not certify physical
  activation behavior in a user session. Snapshot allowlisted broker
  environment values to keep concurrent action-broker tests from mutating
  process-global environment state.
- Add a regression test for failed IBus activation rollback across service state,
  compositor input-method selection, IBus preload engines, and active engine.
  Repair the daemon reload test fixture for expansion counts and make its
  status-field test consume the versioned contract fixture. Bump the status
  JSON fixture schema to 14 to include optional effective sandbox evidence.
  Serialize process-global trace assertions in test builds so parallel daemon
  stress tests cannot evict each other's bounded diagnostic history. Move the
  doctor integration fixture beneath HOME, avoiding a false permission failure
  when the checked-out workspace itself is group-writable.
- Add a GUI Test Expansion mode chooser that keeps local matcher preview
  separate from interactive desktop testing. The desktop path exposes the
  one-shot `wayexpand debug --test` command for a selected enabled static
  snippet, warns that insertion must be visually verified, and directs
  failures to backend diagnostics. Onboarding route labels now use support
  evidence from the live route plan rather than assuming a recommended route
  is available.
- Add config generation and reload diagnostics to daemon status (schemas 28–29): active config path/generation, successful activation timestamps, enabled/disabled counts, sanitized reload validation errors, per-route reconnect state/reason/backoff and connection timestamps, last successful insertion, bounded event counters/drop totals, and output queue p50/p95/p99. Invalid candidates preserve the previous active generation.

- Add `wayexpand check --all [--json]` for CI-oriented static configuration
  checks covering schema/TOML, triggers, templates, referenced library files,
  policy, disabled or unreachable expansions, and version acceptance. Dynamic
  command declarations are validated but never executed. Add `config show`,
  `config validate`, and content-free `config diff`, plus `service status` and
  confirmation-gated restart of only the active route.
- Add `wayexpand backend list [--json]` for a live, policy-aware route inventory
  with separate installation, support, authorization, connection, policy,
  certification, and limitation fields. The static self-test also reports
  disabled and application-filtered expansion counts without exposing triggers.
- Add `wayexpand compatibility-report [--json]` with a versioned, shareable
  desktop report. It records OS/session details and live IBus/service evidence,
  marks toolkit and Unicode insertion scenarios NOT TESTED unless separately
  certified, and never treats capability negotiation as proof of insertion.
- Add route-catalog-backed desktop profiles for GNOME, KDE, Sway, and Hyprland,
  exposed through `wayexpand backend profile`; current-session output keeps the
  live capability/policy recommendation distinct from static guidance.
- Add previewable `wayexpand reset --integration|--services|--preferences`
  scopes. Applying requires explicit confirmation; preferences are backed up,
  integration reset clears remembered consent, and no reset removes snippets.
- Add `wayexpand restore <backup>` review/apply flow with validation, trigger-
  level diff, current-config backup, revision-bound atomic replacement, and a
  GUI Backup / Restore preview. Add `wayexpand help finding <WX-ID>` quick
  guidance for stable diagnostic IDs and a GUI portal-help action.
- Add a GUI quick-action diagnostics panel that links installation/setup,
  configuration editing, matcher testing, desktop backend test instructions,
  capability-based route recommendations, version checks, and confirmed
  service restarts. Restarts verify that the selected user unit is already
  active and refuse to start another route implicitly.
- Add `wayexpand health [--json]` with a versioned operational-readiness report
  and stable monitoring exit codes. Readiness reflects live matching/output
  state and explicitly does not imply production certification. Setup commands
  now use operation-specific deadlines and distinguish start, monitor, timeout,
  cleanup, and nonzero-exit outcomes.
- Add `wayexpand backend test --capture` and `--injection` as separate,
  explicit checks for evdev and libei. Capture has a 15-second bound, requires
  confirmation, and discards event contents. Injection inserts only a fixed
  harmless marker after confirmation and requires operator verification;
  uncertain outcomes are never replayed.
- Add normalized per-route assessments shared by setup, doctor JSON, and GUI
  diagnostics, separating installation, compositor support, authorization,
  connection, policy, certification, user action, and limitations. Desktop
  names now identify only a possible portal provider; they do not count as
  EIS availability or readiness. Show portal/interface/authorization/EIS
  stages and plain-language Maximum compatibility tradeoffs.
- Upgrade `wayexpand support-bundle` to schema 2 with bounded service restart
  counts, exit codes, stable service error IDs, and content-free recent event
  counters. Route plans and protocol probes are now projected through
  field-level allowlists rather than copied as nested doctor JSON. Add a GUI
  support-report preview and owner-only, no-overwrite save flow.
- Add `wayexpand debug [--json]` with stable diagnostic finding IDs and
  `wayexpand debug --live`, a user-started session that expires within five
  minutes and emits only aggregate input counters and content-free output
  transaction states. Add daemon input-event totals and opaque transaction
  correlation IDs without storing key or snippet content; advance the status
  contract to schema 28.
- Add `wayexpand debug --trigger TEXT` for the non-rendering matcher explanation
  and `wayexpand debug --test TRIGGER` for an explicit, user-confirmed test in
  a real application using a static non-command snippet. The test never sends
  Enter and reports the specific application class tested.
- Add a shared `installer-components.toml` contract, package it through release,
  user, Debian, RPM and Arch installs, and check it in the distribution audit.
- Add `wayexpand install-check`, `wayexpand setup --check [--json]`, and
  `wayexpand repair --check|--apply`. Repair is limited to missing user-service
  unit links; it does not grant keyboard or portal access.
- Add `wayexpand upgrade --check|--apply|--rollback`. Installers preserve the
  prior content-addressed payload; apply restarts active managed services,
  verifies the daemon build and socket contract, and automatically restores
  the previous payload after failed health verification. IBus-owned engines remain separately
  restartable and are called out explicitly.
- Add `wayexpand-control.service`, a daemon unit without keyboard capture that
  serves the control socket, quick insert and hotkeys beside the IBus route.
  All installers and the deb, RPM and Arch packages ship it; IBus setup starts
  it (or the terminal-only evdev daemon with `--terminals`), and
  `wayexpand ibus status` warns when IBus runs without either.
- IBus setup runs in phases: preflight checks everything before changing the
  session, preparation makes only inert changes, and a failed activation or
  verification restores the previous input method, IBus input-method list,
  KWin Virtual Keyboard, and WayExpand services. IBus is restarted only when
  its registry lacks the engine, with a notice that input methods pause.
- Doctor recovery advice names the WayExpand unit that is actually installed
  and enabled (or failed, with the `journalctl` command), recommends
  `wayexpand setup` when none is enabled, and never recommends the stdin
  test-harness unit that ordinary installs do not ship.
- Use one evdev consent-marker path everywhere:
  `~/.config/wayexpand/evdev-sensitive-fields-ack`. With a custom
  `XDG_CONFIG_HOME`, the installers previously accepted (and pointed the unit
  at) a marker under that directory while `setup` and `doctor` checked
  `~/.config`; installers, setup, doctor and the unit now agree, and a marker
  left at the old location is reported with the command to move it.
- `wayexpand ibus status --json` and the GUI report IBus readiness as separate
  conditions: component installed, registered, IBus running, selected, engine
  running, text received, and expanded.

- GUI polish: header statuses use one chip style and a fixed row height, so
  the panels no longer shift when the service starts; every chip opens
  Diagnostics. The header recognizes a live IBus engine (`IBus: Active`)
  instead of showing a red stopped service and a `Turn on` button for a
  working IBus setup, and hides the typing-route chip while the service is
  not running. "Daemon" labels now read "Service". The compact header keeps
  the wide layout's order.
- GUI: Diagnostics includes the IBus route checks with copyable fixes and
  recent field verdicts, and opens at a readable size; Settings uses the
  window's height. One-click setup allows three minutes (it can wait for an
  administrator password) and opens Diagnostics when it fails.
- GUI: the snippet list elides long triggers, categories and descriptions to
  the available width with an ellipsis instead of clipping them mid-word, the
  search field lines up with the buttons above it, and `Up`/`Down` move the
  selection through the list.
- GUI: status chip text keeps its status hue at WCAG AA contrast on both
  themes (it previously fell back to plain black on the light theme), and
  typing-route and first-run route descriptions are translated into German
  and Indonesian.

- Add `wayexpand ibus status [--json]` and `wayexpand ibus watch`. Status checks
  each link of the IBus route (tools, ibus-daemon, desktop routing to IBus,
  the component in the running daemon's own component path, the component
  name and engine path, registry, selection, replacement consent, the engine
  process, and a second capture route that would expand twice) and prints the
  fix for each failure. Watch explains per focused field why triggers do or do
  not expand. `doctor` shows the first broken link, `doctor --json` adds
  `ibus.route`, and the support bundle includes check states and field
  verdicts.
- The IBus engine publishes content-free activity (counts and states, never
  text) to `$XDG_RUNTIME_DIR/wayexpand-ibus-status.json`, including why a
  matched trigger was refused (no surrounding text, mismatch, policy).
- `wayexpand setup --backend ibus` now configures the route end to end: it
  installs the component where the running IBus reads it (pkexec), sets KWin's
  Virtual Keyboard to IBus Wayland on Plasma, reloads the registry, adds and
  selects the engine, asks for the `compatibility_mode` consent IBus
  replacement needs, and stops capture daemons that would expand twice. It no
  longer enables the stdin harness service, which user installs do not ship.
- Add `settings.terminal_apps` and the daemon's `--terminal-apps-only` flag
  (`WAYEXPAND_TERMINAL_APPS_ONLY=1`): automatic expansion only while a listed
  app is focused, fail-closed otherwise. `wayexpand setup --backend ibus
  --terminals` uses it to cover terminals with evdev beside IBus. Bump the
  daemon status schema to 26 for the new `terminal_apps_only` field.
- User and release installers no longer link the IBus component into
  `~/.local/share/ibus/component`, which IBus never reads; they stage it and
  remove a stale link from older installs.
- Certification now checks the `ibus` entry of `allowed_backends` for the IBus
  route instead of `input-method-v2`.
- Add `scripts/test-ibus-e2e.sh` and the `ibus-e2e` CI job, which test the
  engine against a private, real ibus-daemon.

- Fix the IBus engine never expanding: IBus sets an engine's content type
  through the write-only `ContentType` property, which the engine did not
  implement, so capture never enabled. The engine now exposes that property and
  keeps the last content type across refocus, because ibus-daemon only sets it
  again when the focused field's type changes.
- Fix IBus engine selection timing out: the engine process now owns the bus
  name declared as the component name in `wayexpand-ibus.xml`, which
  ibus-daemon waits for before creating an engine.
- Report the IBus engine as available only when the running IBus registry lists
  it. A component manifest under `~/.local/share/ibus/component` is never read
  by ibus-daemon; setup now accepts only manifests in IBus' own component
  directories (or `IBUS_COMPONENT_PATH`) before restarting IBus, and confirms
  selection by reading the global engine back instead of trusting the
  `ibus engine` exit status.

- Report content-free reasons when libei refuses an expansion, including an
  unreachable character, an overlong paced fallback, or layout disagreement.
  Accept a compositor layout snapshot when ordered XKB layout groups match the
  EIS map, while retaining fail-closed behavior for missing or mismatched
  groups. Bump the daemon status schema to 25 and update its CLI, GUI, and
  documented JSON contract fixtures.
- Keep the GUI toolbar brand, status, and actions from overlapping at narrow
  window widths by switching to a compact wrapped layout; retain the direct
  profile selector inside More actions in compact mode.
- When the daemon status schema is stale, mark all daemon-derived sandbox,
  privacy, and target-integrity capabilities unavailable and hide the old route
  snapshot. Keep independent configuration and broker evidence available; bump
  the security report schema to 11.
- Give target-integrity failures a direct recovery instruction for disabling
  non-atomic compatibility output and restoring default refusal.
- Treat a stale or missing daemon status schema as unavailable security
  evidence, not a verified sandbox failure. Keep the required gate incomplete
  until the daemon is updated or restarted; bump the security report schema to
  10.
- Make `doctor --security` account for an enforced organization
  `require_sensitive_focus` policy when evaluating the input-privacy gate.
  Invalid or unreadable root policy now leaves privacy readiness incomplete,
  and policy ownership, permissions, size, and syntax are reported under
  configuration integrity. Identify the extended report as schema 9.
- Report each security gate's observed health separately from whether policy
  requires it, so an unavailable optional Action Broker remains visible to
  fleet inventory without making a host with no named actions unhealthy.
- Report required but unavailable Action Broker sandbox evidence as incomplete
  in the execution-sandbox gate, independently of the broker availability
  failure.
- Include the target-integrity gate in the stable doctor security JSON shape
  contract so automation can validate every emitted security gate.
- Clarify and test that surrounding-text verification does not make separate
  deletion and insertion atomic; non-atomic replacement remains opt-in.
- Include the daemon upgrade status and recovery action in security JSON so
  stale or protocol-incompatible runtimes are actionable to fleet automation.
- Require broker socket creation to remain private under permissive umasks and
  clarify that `deny_network` and the packaged broker policy block direct IP
  networking but do not prevent indirect egress through authorized local
  Unix-socket proxies.
- Make `wayexpand status` report when its CLI and daemon builds do not match;
  include the comparison and an actionable warning in JSON output.
- Place RPM build workspaces on disk-backed runner storage instead of the small
  `/tmp` tmpfs in CI and release package builds, preventing full-workspace tests
  from exhausting it.
- Avoid creating asynchronous command workers for text-only configurations;
  command and hotkey worker threads now start only when an enabled action
  requires them, reducing reload churn and background threads.
- Expand operational pack lint coverage to common IP route, socket, DNS,
  firewall, certificate, database, Kubernetes, systemd, cPanel/WHM, package
  manager, and cloud command families. Labeled shell and executable
  configuration blocks and each pack's declared tools also extend command
  detection. Tool names are matched in command position to avoid treating
  narrative words such as "service" as commands; detected operational fields
  need a validator or explicit free-text justification.
- Keep AutoKey migration counts distinct: unreadable phrase files and missing or
  malformed sidecars count as skipped entries needing review, while
  `unsupported` counts only phrase behavior WayExpand cannot represent. This
  makes permissive import summaries and JSON reports accurately reflect what
  was skipped and why.
- Keep permissive AutoKey imports going when an individual phrase fails
  configuration validation, and report the skipped path and remediation.
- Make the continuous setup-output fairness regression deterministic instead of
  relying on pipe scheduling and an external `yes` process.
- Add a stable `matching_unavailable_reason` status field so operators and
  automation can distinguish disconnected capture, unavailable evdev layout,
  unsupported replacement, pause, and invalid configuration. Derive
  `matching_available` from that same reason and bump daemon status schema to
  23.
- Include safety-guard admission in matching availability. A connected
  non-atomic route with compatibility mode disabled now reports
  `replacement_not_admitted` instead of appearing usable; bump daemon status
  schema to 24.
- Track confirmed erase and insertion progress for paced output. Report a
  distinct content-free `partial_write` outcome and counter, retain progress
  in transaction traces, and never automatically replay a partial write.
  Separate sandbox and input-privacy readiness; strict security profile now
  rejects evdev capture. Distinguish verified security failures from
  unavailable attestation evidence: hardened is degraded and strict is
  incomplete until unavailable controls can be independently verified.
  Retain timed-out backend-shutdown workers until their exit acknowledgement,
  expose shutdown lifecycle counters, and reap completed worker handles.
  Measure hotkey completion polling before changing it; two runs show roughly
  eight 5 ms polls and 4 ms additional p95 wait for a 25 ms child, too little
  evidence to trade away prompt cancellation for a more complex wait path.
  Reserve a bounded control worker for complete status
  and lifecycle requests so stalled clients cannot starve operator recovery.
  Bump the daemon status contract to schema 23.
- Split `wayexpand doctor --security --json` readiness into independent
  execution-sandbox, input-privacy, configuration-integrity, and Action Broker
  availability gates. Report applicability, required status, contributing
  checks, and per-gate unavailable evidence; retain `sandbox_readiness` as a
  compatibility alias. Keep broker confinement checks under execution
  sandboxing while broker service/socket and mandatory audit health remain in
  availability, so the results stay independently actionable. Require
  configured named actions to have a running broker and the healthy mandatory
  audit required by `Run Approved Action`. Include the input-privacy check in the same top-level
  check list as the other gates. Report observed broker availability even when
  the broker is optional. Require the running
  daemon to expose the CLI's expected status schema so stale runtimes cannot
  pass using incomplete security evidence, and include the daemon schema and
  commit in the report. Add a
  separate target-integrity gate that fails when compatibility mode enables
  uncertified non-atomic replacement and remains incomplete for uncertified
  atomic routes. Bump the security report schema to 8.
- Allow `wayexpand library add --approved-revision FULL_COMMIT` to pin a Git
  catalog checkout to the exact commit selected during review, independent of
  a moving branch head. Content signatures remain separately verified.
- Render shell-aware operational snippets from an opted-in fresh terminal
  context or an explicitly selected shell, SSH destination, and environment.
  Add validated `context:*` and `shellq:context:*` template values plus a
  read-only multi-line `;;ssh-health` example. `wayexpand context render`
  refuses command-backed snippets and only prints a review preview; it never
  inserts, pastes, or executes generated text.
- After an output failure with an uncertain target effect, quarantine queued input instead of replaying it; never continue a queued batch after a partial transaction. Expose confirmed partial insertions as a separate daemon status counter, GUI warning, and `wayexpand doctor --json` field. Bump the status contract to schema 18.
- Show the active route's live sensitive-field signal persistently in the GUI, distinguishing verified protection from unavailable and unknown status. Keep raw evdev consent local to each machine.
- Add a capability-based insertion strategy planner for verified atomic replacement, native text commit, short paced keys, and clipboard/manual paste. The editor preview shows the planned route and estimated paced latency. Set the default paced-keysym maximum to 8 characters (about 100 ms estimated); longer synthetic output requires an explicit setting change.
- Honor an explicitly raised `keystroke_max_chars` setting in the insertion planner. Keep the 8-character default fail-safe, while allowing users who opted into longer compatibility output to use their configured limit; exercise that explicit configuration in the headless compositor suites.
- Add a Linux regression proving GUI/CLI writers wait on the persistent sibling lock across an atomic configuration inode replacement.
- Bound background portal/output connection attempts to two workers process-wide and expose active, started, completed, cancelled, and rejected counts in daemon status (schema 19). Run a harmless child-containment self-test in both the daemon and Action Broker service contexts and report each result through `doctor --security`.

- Anchor Action Broker socket operations to validated directory descriptors.
  Publish sockets from private staging directories with atomic no-replace
  rename, and quarantine/recheck entries before stale-socket and shutdown
  cleanup. Add a deterministic rename/replacement race regression. Add an
  opt-in minimal Landlock runtime profile that omits shared runtime trees and
  `/proc`, requiring explicit dependency paths instead.
- Add `wayexpand doctor --security --profile workstation|hardened|strict` with
  machine-readable pass/degraded/fail readiness and per-check enforcement
  metadata. Document the hardened live sandbox check as a managed deployment
  gate. Make evdev's inability to detect sensitive fields explicit in GUI
  setup, diagnostics, fleet guidance, and the security readiness report. Include
  the active input route's replacement guarantee and compatibility override in
  security diagnostics so a degraded host shows when automatic replacement is
  experimental.
- Give the focused HTTP 503 one-command helpers a distinct `;503-*` prefix so they do not delay the flagship `;http503` trigger.

- Fix the reviewed-pack CI fixture harness to compare interactive-form output
  through validated `pack test` values instead of asking the CLI preview path
  to collect fields it cannot interactively request.
- Turn `;http503` into the flagship first-run sysadmin workflow. Collect an
  explicit local/remote SSH session declaration, expected host, service,
  proxy unit, and port; validate and generate a reviewable checklist with a
  built-in read-only command validator. Add one-command service, journal,
  sockets, and proxy forms, plus a documented CLI workflow to preview a file
  or copy a selected command without running it.
- Extend pack lint with an operational-field gate: command/config interpolations
  require a domain validator or explicit `free_text=true`, and JSON failures
  identify the exact pack file, trigger, and field. Add URL, URL path, duration,
  Git revision, SQL identifier, and container-name validators; apply them to
  maintained operations packs and shell-quote path and revision arguments.
- Confirm and document that libei negotiates native UTF-8 `ei_text` before
  keysym synthesis; paced keysym fallback stays visibly labeled and refuses
  output above the configured limit before trigger deletion. Long file content
  should use `wayexpand new` or manual clipboard insertion.
- Add CI-oriented `wayexpand pack lint` and `pack test` commands with stable
  JSON reports, exact output fixtures, optional required-signature checks, and
  organization-policy admission findings. `pack diff --json` now returns
  version, fingerprint, signature, permission, and changed-file data.
- Add `wayexpand policy check` for CI. It reports the configured and effective
  controls with the cause of audit-only or unsupported settings and exits
  nonzero when policy is not enforceable (unless audit-only review is explicitly
  allowed).
- Add `wayexpand workflow` with three explicit modes: verified Insert, Generate
  File with a staged validator, destination and diff review plus typed write
  confirmation, and Run Approved Action through the Action Broker. Broker
  execution requires an exact action approval, enabled and healthy mandatory
  audit, and an enabled named action in the active configuration; successful
  responses confirm the broker's required completion audit record.
- Expand the maintained operations catalog to 17 packs, adding networking,
  DNS/TLS, cPanel/WHM, database operations, Terraform, CI/CD, and incident
  response. Pack manifests now carry maintainer, shell/platform/tool
  compatibility, risk, review, and verification metadata. Each pack includes
  an example output and a CI fixture that checks the rendered result; pack
  review screens display maintainer, compatibility, and risk information.
- Add DNS subdomain validation and apply shell-quoted, typed fields to common
  Kubernetes, container, Nginx, and sysadmin diagnostic arguments.
- Reject terminal control characters in shell-quoted form fields, including
  carriage returns and escape sequences that could affect a pasted command or
  obscure its preview.
- Clear the explicit remote host from the terminal context when `wayexpand-ssh`
  returns, waiting for any in-flight context refresh before publishing the
  local shell context. This prevents a completed SSH target from being shown
  as the active destination after reconnecting locally.
- Move expansion transaction payloads into the serialized output worker and
  return them with completion, avoiding a second allocation of the full
  replacement text. Pending reactor state retains only the trigger needed for
  outcome bookkeeping.
- Make the effective security snapshot regression portable to CI hosts where
  `/tmp` shares the root mount; retain the live mount ID when one is available.
- Add `wayexpand doctor --security` to probe the running daemon and broker for
  active namespaces, seccomp/NoNewPrivs, address-family restrictions, effective
  filesystem protections, resource limits, config permissions, and broker
  health. Restrictions that cannot be verified without elevated inspection
  are reported as unverified.
- Add opt-in Bash, Zsh, and Fish terminal context reporting. Reports bind to
  the local terminal device and random shell session, expire quickly, and can
  include Git root, configured Kubernetes context, explicit environment and
  container labels, and an SSH destination supplied to `wayexpand-ssh`.
  Context is bound to a local terminal and random shell session, is
  informational, and never authorizes execution or guesses remote destinations
  from shell history or terminal contents.
- Preserve the preceding command's exit status in shell context prompt hooks so
  reporting does not change prompt indicators or conditional shell behavior.
- Install Zsh and Fish in CI and exercise their context hooks so supported
  shell integrations receive deterministic syntax and prompt-status coverage.
  Run ShellCheck over the Bash integration as well as standalone scripts.
- Add `;klogs`, a Kubernetes log form that shows the active kubectl context,
  validates and shell-quotes each value, and previews the exact insert-only
  command. Form dialogs now preview field-only output before insertion.
- Add Kubernetes validators for resource names and bounded log durations.
- Publish a dated, versioned desktop certification snapshot for KDE, GNOME,
  Sway, and Hyprland. It separates CI/headless results from physical-session
  evidence and lists the remaining lock, layout, suspend, portal, and soak
  gates; no route is promoted to production-safe without reviewed evidence.
- Connect the compositor's trusted active-layout snapshot to the libei
  keysym fallback and compare the full compiled XKB mapping against the EIS
  keymap before using it. KWin and Hyprland can supply layout groups when EIS
  omits them; missing or mismatched state still refuses insertion. A
  configured Fcitx5 direct Unicode commit is attempted without requiring the
  EIS layout group, and layout refusal diagnostics now explain why expansion
  is disabled.

- Resolve fleet settings per field with pack defaults, organization defaults, and user preferences in explicit precedence order; report each effective setting's source in `wayexpand fleet status`.
- Gate IBus replacement through the shared capability admission contract.
  Non-atomic replacement is refused by default, expansion accounting waits
  for successful signal emission. Outcomes distinguish fully emitted but
  unverified text from a possibly partial signal sequence.
- Split evdev polling and translation, template form validation and parsing,
  control protocol and diagnostics, and reload file watching into focused
  modules while keeping existing behavior and public APIs intact.
- Reduce evdev capture polling churn and layout background traffic, while
  retaining compositor layout-change notification with a slower fallback.
- Add insert-only sysadmin diagnostic templates for TLS, service, port, HTTP,
  filesystem, and SSH checks. Form values are validated and shell-quoted so
  the completed commands can be reviewed before an operator runs them.
- Fail closed on automatic text replacement unless the active route provides
  an atomic replacement contract. Quick Picker keeps clipboard/manual paste
  unless the target and route meet the atomic requirements; the explicit
  compatibility override remains experimental.
- Track evdev keyboard layouts on Hyprland using a bounded compositor-socket
  provider that cross-checks the active layout group with reported XKB
  settings. Evdev matching remains disabled on Sway when the effective XKB
  configuration cannot be verified.

- Daemon status reports `command_containment` (`cgroup`, `process-group`, or
  `invalid`), and `wayexpand doctor` prints it, so a daemon started by hand
  without cgroup containment is visible.

- Fix: the input-method backend panicked ("dest is out of bounds") when an
  expansion's replacement was longer than its trigger and the tracked
  surrounding text had spare capacity, which is the common case. The
  in-place edit added with surrounding-text zeroization shifted the suffix
  past the string's length; it now extends within capacity first.

- Hotkey actions now run in their own command cgroup too, like expansion
  commands and broker actions, so their `setsid` descendants are cleaned up.

- Fix: command snippets and broker actions failed in every bundled systemd
  service. The pre-exec probe that refused commands able to migrate out of
  their cgroup always fired, because a delegated subtree is writable by its
  user and `ReadWritePaths=/sys/fs/cgroup` exposes it to commands. The probe
  is removed. Instead, when the service cgroup holds only the daemon, command
  cleanup kills processes that moved themselves back into it (pinned with a
  pidfd and never the daemon's own direct children) and removes cgroups the
  daemon did not create. `scripts/test-process-cgroup-containment.sh` now runs
  under the units' sandbox properties and checks both an escaping `setsid`
  descendant and an ordinary command.

- The daemon control socket is usable again without an administrator policy:
  `disable_control_socket_mutations` and `require_verified_insert_target`
  default to `false`, as before, so `wayexpand pause/resume/reload/stop`,
  `wayexpand insert`, and picker inserts work out of the box. Administrators
  can still set either in `/etc/wayexpand/policy.toml`.
- `require_verified_insert_target` no longer hides focus tokens, which made
  verified inserts (the picker and `insert --verified`) impossible under that
  policy. Tokens are withheld only when socket mutations are disabled.
- Live `wayexpand explain` returns its detailed checks again (`typed`,
  `snippet`, `suppressed_by`, `checks`) alongside `matched`, `would_expand`,
  and `suppression_reason`. The minimal answer is kept for read-only sockets
  (`disable_control_socket_mutations = true`). Replacements are still never
  rendered for live explanations.
- Fix: `explain` right after `pause` or `resume` reported the previous state,
  because the diagnostics worker read a snapshot the reactor had not yet
  refreshed.
- Command snippets run again in a daemon started by hand. Cgroup containment
  is used, and fails closed, when `WAYEXPAND_PROCESS_CGROUP=required` (set by
  the bundled systemd units); otherwise commands fall back to process-group
  cleanup with a one-time log notice. Plain `cargo test` works again.
- Form values are wiped from memory when dropped: the form helper's parsed
  output, the checked values, normalized broker parameters, the broker
  request copy, and the template context now hold them in the new
  `FormValues` type, whose `Debug` output omits values.

- GUI polish: status pills never wrap mid-word (the diagnostics "Active
  route" badge rendered one character per line in narrow windows); the
  form-field builder now follows the snippet details card instead of sitting
  above it, with themed card and field styling; picker category pills blend
  with the highlighted row; picker insert states use the themed card.
- Refresh the README, GUI guide, and social-preview screenshots in the
  Terminal Blue color pack from a committed CyberDuctTape sample library
  (`docs/images/screenshot-library.toml`). `scripts/gui-screenshot.sh` can
  now capture the quick-insert picker (`WAYEXPAND_GUI_SCREENSHOT_PICKER=1`).
- Fix: a root policy that only sets control-socket fields no longer discards
  the user's embedded `[organization]` policy; the stricter value of each
  control-socket field wins.
- Fix: zeroizing text and command/form output buffers no longer leave unwiped
  copies in freed memory when they grow. Form helper output is now zeroized.
- Fix: one command cgroup that cannot be removed no longer starves the
  cleanup reaper or blocks the thread tearing down a command once the reaper
  queue is full.

- Zeroize captured command stdout on timeout, cancellation, output-limit,
  incomplete-output, process-I/O, nonzero-exit, and invalid-UTF-8 failures.
  The bounded stdout read buffer is now wiped on every exit, and trailing
  line endings are overwritten before the successful output allocation is
  transferred to its caller.
- Keep template output and owned variable values in zeroizing text storage
  through nested includes, preview/render failures, and diagnostic checks.
  Environment and form values are borrowed during rendering instead of copied.
- Allow up to four independent Action Broker polkit authorizations instead of
  holding a global lock while a user prompt is open. Limit each PID/start-time
  peer to one pending prompt, cap prompts at 30 seconds, and apply an
  exponential per-peer cooldown after failed authorization. Authorization
  remains per invocation and is never cached. Add a regression showing an
  unanswered prompt does not block another peer.
- Restrict live control-socket explanations to `matched`, `would_expand`, and
  a generic suppression reason. Omit typed text, canonical triggers, aliases,
  detailed checks, executable paths, broker action IDs, template-variable
  names, rendered lengths, and route-specific character diagnostics. Keep
  detailed configuration analysis in the explicit local/offline CLI path and
  update the compatibility and troubleshooting docs. Add redaction tests for
  synthetic secret-like values and command metadata.
- Move control-socket `explain` requests to a dedicated, bounded diagnostics
  worker that uses immutable validated-configuration and runtime snapshots.
  The keyboard reactor no longer scans snippets or renders replacements for
  diagnostics. Control explanations identify configured dynamic variables
  without resolving clipboard, environment, or random values, and enforce a
  cooperative 100 ms analysis deadline. Route-specific replacement
  compatibility is explicitly reported as unevaluated. Add regressions for
  queue saturation and clipboard-backed diagnostics.
- Fail closed before executing a configured command if the command process can
  migrate itself from its per-command cgroup back into the delegated service
  cgroup. The pre-exec check runs with the child PID and kernel credentials;
  successful migration probes abort before the configured executable starts.
  Add regression coverage for writable parent cgroups and for `setsid()` plus
  migration attempts where the host provides a restricted delegated cgroup.
- Require delegated cgroup v2 containment for commands by default, including
  manually started daemons and brokers. Process-group-only containment is now
  available only through the explicit `WAYEXPAND_PROCESS_CGROUP=disabled`
  compatibility opt-out. Track cgroup kill requests, empty confirmation, and
  directory removal separately; recursively remove empty nested cgroups and
  hand failed cleanup to a bounded background reaper with capped backoff.
  Regressions cover default policy, nested directory removal, injected kill,
  event-read, and directory-removal failures, and eventual retry.
- Wrap transient matched text, rendered replacements, cached command output,
  deferred results, output commands, IBus commits, and GUI preview cache values
  in a zeroizing `SensitiveText` type. Each clone has independent zeroizing
  ownership, and its `Debug` output is redacted. Protect transaction preflight
  strings as well. The output worker still clones a result where reactor-side
  completion bookkeeping requires ownership; both copies are wiped on drop.
  Persistent snippet configuration and text already delivered to the target
  application are outside this transient-buffer guarantee.
- Zeroize input-method-v2 surrounding text when it is replaced or discarded,
  suppress collection while content sensitivity is unknown or sensitive, and
  wipe queued text/scalar events before focus-change or overflow clears.
  Clear truncated bytes after shorter in-place surrounding-text edits and wipe
  local Compose fallback state on reset and drop.
- Deny daemon control-socket mutations by default while retaining read-only
  status, focus, and explain requests. Require exact focused-window validation
  for explicit inserts in audit and safe modes. Withhold focus tokens and
  generations from general-purpose clients whenever mutations are disabled
  or exact-target verification is required. The generic picker/CLI therefore
  cannot perform verified insertion while that policy is active; a separately
  authorized target channel remains future work. Enabling same-UID mutations
  is an explicit root-managed policy opt-in and does not provide
  per-application identity.
- Put direct commands and broker actions launched by the bundled systemd units
  into individual delegated cgroup v2 groups. Timeout, cancellation, normal
  completion, and worker teardown now kill descendants even after `setsid()`;
  process-group cleanup remains a secondary path. Before exec, probe whether
  the command could migrate itself back to the service cgroup; refuse to run
  configured code when that migration is allowed. Command execution fails
  closed by default when delegation, `cgroup.kill`, or migration isolation is
  unavailable. Add adversarial migration/`setsid()` regression coverage and
  update process-containment guidance.
- Require action-specific polkit authorization before every Action Broker
  execution. The broker binds authorization to the Unix peer's kernel-reported
  PID, process start time, and UID, requires fresh active-session
  authentication, and denies requests when authorization is unavailable or
  fails. The action ID shown in the prompt is restricted to safe ASCII
  characters. Debian, RPM, and Arch packages now install the polkit policy;
  manual installs must have an administrator install it or broker actions
  remain disabled. This is an explicit consent gate, not same-UID process
  isolation.
  Add tests for missing peer identity, process start-time parsing, safe action
  IDs, and package policy inclusion.
- Add the administrator policy `require_broker_actions`: in enforced safe mode,
  direct executable snippets and hotkeys are rejected during validation and
  again at expansion, hotkey queue, direct hotkey execution, and GUI preview
  boundaries. Named actions remain eligible for the configured Action Broker.
  Route named hotkeys through the broker with output capture disabled, instead
  of attempting to launch their empty direct-program field; report only a
  stable error category if the broker action fails.
  Regression coverage exercises both direct and queued broker-backed hotkey
  execution.
  Expose the policy in config schema and doctor output, and clarify that
  imported executable content must be reviewed and converted to a broker
  action rather than restored as a direct command. Regression tests cover
  validation, runtime bypass attempts, GUI preview, and audit-only behavior.
- Stop logging raw window tokens when an explicit insert is rejected after a
  focus change. Drain direct command stderr without retaining or formatting it
  into `CommandError`, preventing helper output from reaching normal logs or UI
  error messages.
- Best-effort zeroize engine-owned typed input, Unicode matching scratch,
  invalidated undo records, dropped command-cache entries, and prefetched
  clipboard values. Avoid retaining undo text when undo is not configured,
  and wipe owned text events after processing. Document remaining copies and
  the limits of memory erasure.
- Check Linux control-socket peer credentials against the daemon UID and add a
  root-managed `disable_control_socket_mutations` policy for deployments that
  need read-only socket access. The restriction denies inserts and lifecycle
  or statistics mutations while preserving status, focus, and explain. Focus
  tokens are withheld in restricted-mode focus diagnostics; same-UID
  application authorization is outside what Unix peer credentials can
  establish.
- Queue concurrent daemon `explain` requests independently instead of letting
  one request overwrite another. Bound the queue and return an explicit
  retryable busy response when it is full.
- Keep the declared Rust 1.92 MSRV buildable by using egui/eframe 0.35 and
  compatible accessibility and screenshot APIs. Replace interface emoji that
  are unavailable in this egui release with vector-drawn icons. Make the MSRV
  CI job invoke Rust 1.92 explicitly so the repository's Rust toolchain pin
  cannot silently run the newer development compiler instead.
- Allow the locked BSL-1.0 versions of egui-winit's Windows clipboard crates
  through version-specific license exceptions.
- Reuse the immutable validated configuration snapshot for engine filters,
  forms, hotkeys, undo settings, and trigger indexes instead of keeping
  duplicate metadata copies in each engine.
- Check `/dev/input` topology notifications before translating each retained
  evdev batch slice, so keyboard hotplug cannot wait behind a raw-event backlog
  while non-atomic replacement output continues. Add a dedicated required
  certification scenario for hotplug during replacement; headless KWin runs
  correctly report it unverified without physical input devices.
- Draw `{{random:…}}` and `{{uuid}}` bytes in batches: a 256-character random
  value now costs a handful of `getrandom` calls instead of one per character.
- Stop allocating on every input event to route application profiles; the
  daemon compares the active path component-wise and builds a new path only
  when focus actually requires a switch.
- Recover the IBus engine's connection slot from a poisoned lock instead of
  panicking at startup.

- Added a first-screen Wayland compatibility and reliability overview to GUI
  diagnostics, including the active compositor and route, reported capture,
  Unicode, replacement, focus, permission, and IME capabilities, p99 latency,
  and recent failure count. Missing evidence stays explicitly unknown, and
  runtime reports are clearly distinguished from application tests and
  production certification.

- Isolated the evdev SIGUSR1 polling regression test in its own subprocess so
  the temporary process-wide signal disposition cannot interfere with other
  parallel unit tests. Confirmed production scalar input paths use the
  existing char-specific engine API; owned text events remain for multi-scalar
  commits and composed text. Latency recorder tests now use private metric
  state, avoiding flaky assertions under parallel test execution.

- Preserved a current-source isolated KWin output/focus smoke report for
  commit `589d2682360f`. It is explicitly partial: keyboard capture, password
  fields, active Unicode on the keysym-only route, suspend/resume, and
  non-atomic concurrent-input certification remain unverified.

- Added process-supervisor regression coverage for child exit before supervisor
  setup, descendants ignoring SIGTERM, inherited output pipes, and the known
  `setsid()` escape from process-group cleanup. Documented that broker service
  cgroups clean up escaped processes on service stop but do not provide a
  per-action cgroup boundary.

- Make aggregate and per-route output latency recording nonblocking, matching
  the matcher recorder. Status readers also use nonblocking snapshots with
  last-known caches, so a metrics lock cannot stall the reactor. Expose skipped
  output samples in status, bump the status schema to 15, and allow the bounded
  status payload to use up to 12 KiB.

- Process daemon key events with a borrowed `KeyChord`, avoiding the owned
  chord clone and its string allocation while preserving key-state and undo
  invalidation behavior.
- Reuse the daemon's ready-expansion result buffer across deferred matching and
  synchronous dispatch, retaining capacity after each event. Async output paths
  still transfer result ownership to their output transaction.

- Exit with code 1 instead of panicking (exit 101) when the reader closes the
  CLI's standard output, as in `wayexpand doctor | head`.
- Extend the headless GNOME acceptance run to verify real GTK insertion and
  Chromium input handling over XWayland. The tested Chromium IBus field did not
  provide surrounding-text support, so the test verifies that WayExpand refuses
  replacement and preserves the trigger; this is not browser replacement
  certification.
- Accept Dependabot commits and GitHub web-UI merge commits on `main` only
  when they carry GitHub's pinned web-flow signature; the key is committed
  under `.github/keys/`. Dependabot commits on pull requests now need the same
  signature.
- Preserve a fresh private KWin 6.6.6 output/focus run for clean commit
  `4663ff4d4bcc`: all 15 scenarios passed, with 20 latency samples per size.
  The report explicitly records stdin-simulated capture and remains partial,
  not compositor certification.
- Preserve the matching `doctor --certify --json` report for `4663ff4d4bcc`,
  including the tested build identity, environment, route, latency profiles,
  and explicit untested scenarios.
- Remove `docs/archive/` and superseded, unreferenced `doctor --certify`
  evidence reports; they remain in Git history. Refresh the contributing
  guide, man page, `wayexpand help`, configuration limits, troubleshooting
  performance guidance, the German README, and the documentation index.

- Add an opt-in per-action broker sandbox rule that blocks IP-family socket
  creation and `io_uring` while preserving local Unix sockets; the packaged
  broker service continues to deny IP networking globally.
- Add an opt-in restricted device-access profile that blocks device `ioctl`,
  Unix-socket descriptor receipt, and device-node creation; refuse inherited
  log output when enabled. This is not a private device namespace.
- Normalize binary release archives with a fixed entry order, timestamp,
  ownership, and directory umask; `scripts/test-release.sh` verifies byte-for-
  byte archive reproducibility across differing caller umasks.
- Connect to explicit `LIBEI_SOCKET` endpoints with Tokio's nonblocking Unix
  socket API, honoring connection cancellation and a five-second deadline
  instead of blocking the EIS owner thread in `connect(2)`.
- Verify cancellation of an in-flight direct EIS connection drops its pending
  future promptly, in addition to covering pre-cancelled and completed socket
  attempts.
- Exercise direct socket connection followed by an unresponsive EIS handshake;
  session setup now has an explicit regression for enforcing the handshake
  deadline on an accepted socket.
- Exercise cancellation through `LibeiInjector::connect_with_cancellation`
  while its owner thread is blocked in EIS handshake startup; verify the caller
  gets the cancellation result promptly and the owner thread is joined.
- Validate the returned `SO_PEERCRED` structure length before reading its
  fields, with regression coverage for truncated, oversized, and valid lengths.
- Add fallible `Matcher::try_new` construction for arbitrary trigger iterators;
  excessive trigger counts return `MatcherBuildError`. Preserve the legacy
  `Matcher::new` API as deprecated for source compatibility.
- Let `Matcher::try_new` consume borrowed `AsRef<str>` trigger items, avoiding
  trigger-string clones when callers already hold validated strings.
- Build the engine matcher directly from validated trigger slices and expose
  reusable `process_into`, `process_text_into`, and `process_deferred_into`
  APIs. The daemon retains a pending-result buffer across input events, drains
  owned dispatch records before reuse, and tests capacity retention and result
  equivalence with the allocating API.
- Add single-character processing entry points for deferred and immediate
  matching. IBus now sends decoded characters directly to the deferred engine
  path instead of allocating a one-character `String`; the GUI playground
  reuses its immediate-result vector while replaying text.
- Carry ordinary single-scalar XKB text actions through `InputEvent::TextChar`
  for evdev and input-method routes, avoiding a temporary owned text string
  before matching. Multi-scalar text and composed commits retain the owned
  string path. The core event probe now measures this variant directly.
- Add a warmed input-path allocation regression example. On this host, the
  deferred nonmatching ASCII engine path performed zero allocator requests
  over 100,000 events; the measurement excludes backend input decoding and
  expansion-result construction. Run the assertion in the locked release CI
  job to catch regressions.
- Preserve a clean-source KWin 6.6.6 smoke report for commit `60315df9bf4c`:
  insertion, focus, reload, restart, refusal, and build identity passed; the
  report remains partial because physical capture, sensitive-field behavior,
  overlap, Unicode insertion, and suspend/resume were not tested.
- Preserve a machine-readable private KWin 6.6.6 smoke report with exact
  binary hashes and measured keysym-fallback latency. The report remains
  explicitly partial and non-certifying.
- Validate the command worker queue's capacity invariant before recovering a
  poisoned mutex. An over-capacity poisoned queue now refuses reads and writes
  instead of dispatching jobs from inconsistent state; diagnostics distinguish
  this unavailable queue from ordinary backpressure.
- Keep the libei event converter and session on the dedicated thread that
  creates them, replacing the manually asserted `Send` implementation with a
  bounded request/reply injector handle. Compile-time regression coverage
  verifies that both owner-thread types remain `!Send`.
- Remove the temporary `Vec<char>` allocation and repeated scans from
  case-propagation classification; lowercase, uppercase, title, and mixed-case
  shapes are now tracked in one pass.
- Preserve borrowed or already-owned replacement text through case propagation
  when no recasing is needed. Uppercase and title-case transformations still
  allocate their transformed output; tests verify unchanged Cow values retain
  their original buffer.
- Record matcher timing before metrics synchronization and skip a sample when
  a diagnostics snapshot owns the window lock. Expose skipped samples in the
  status contract (schema 14) so contention cannot stall input or silently
  reduce the reported measurement count.
- Process delimiter characters through the common borrowed-text scanner using
  stack UTF-8 storage, avoiding a per-delimiter `String` allocation and
  recursive event dispatch.
- Restore the process-wide signal disposition after evdev and libei
  signal-interruption tests. The tests verify the original handler and
  portable signal flags are back in place after completion.
- Bound Unicode backspace segmentation to a 64-scalar suffix on the common
  path, retaining a full-buffer correctness fallback when grapheme context
  crosses that window. Track the buffered UTF-8 length incrementally.
- Reuse evdev event-batch storage, identify held-key state by the active device
  slot instead of cloning its path per batch, and translate at most 128 raw
  events per scheduling slice without dropping the rest of a batch.
- Compile shared snippet IDs, triggers, and command metadata into each
  validated configuration generation. Match plans, pending results, and
  deferred output transactions retain those immutable values by `Arc`; form
  templates also remain shared until rendering. Command and form matches no
  longer copy unused replacement text.
- Keep ordinary evdev key events from opening the post-output quarantine when
  they produce no undo transaction. The old empty-batch path discarded each
  following translated text event and prevented typed triggers from matching;
  add an event-order regression covering a complete trigger.
- Add `wayexpand library add/list/path/search/remove` for private, offline
  Git catalog checkouts. Source intake rejects unsafe transports, embedded
  credentials, symlinks, submodules, and non-file Git entries; adding a source
  never installs its packs. Catalog search reuses signed-pack trust policy.
  Branch refresh and reviewed repository updates remain open.
- Preserve a fresh KWin 6.6.6 `doctor --certify` report for commit
  `dd8047c7c3e2`; 12 output/focus checks passed and the report keeps capture,
  Unicode insertion, suspend/resume, and non-atomic overlap explicitly
  unverified.
- Clean up private KWin certification clients even when KDE delegates them to
  the host `systemd --user` manager, and cover process matching with a focused
  regression test.
- Make the seeded concurrency/fault regression script assert that every exact
  selected test ran and passed. This fixes a stale daemon test filter that
  Cargo had treated as a successful zero-test run.
- Extract the compositor production-certification gate into a locally testable
  check. It rejects production releases when the matrix has no eligible route
  and distinguishes that state from compatibility-only runs.
- In the diagnostics route ranking, mark the route active in this session and
  show each route's replacement guarantee and focus-tracking capability. The
  active route uses its runtime guarantee when available, since focus tracking
  can refine the route's catalog baseline.
- Interrupt paced non-atomic output on any physical evdev key event, including
  modifier and lock keys that do not produce matcher input. This narrows one
  interleaving window; non-exclusive capture still cannot prevent already
  delivered input or guarantee atomic replacement.
- Add a `modifier-during-nonatomic-replacement` certification scenario. The
  headless KWin driver explicitly leaves it unverified because it does not
  exercise physical capture.
- Add a conservative AutoKey phrase importer for `.txt` files and JSON
  sidecars. It preserves aliases, supported trigger modes, cursor markers, and
  categories; reports unsupported modes, filters, macros, and matching rules
  without executing imported content. See
  [AutoKey migration guide](docs/MIGRATION_FROM_AUTOKEY.md).
- Preserve current-source private KWin smoke evidence for commit
  `9311e1e5be3f`: insertion, focus, target-close, command, reload, restart, and
  refusal checks passed; 20 latency samples per size were recorded. The report
  is partial: capture was simulated and overlap, Unicode, suspend/resume, and
  password-field behavior remain untested.
- Reproduce the non-atomic overlap failure on clean commit `afdcd03633df`:
  only 124 of 128 replacement characters remained, concurrent input was
  interleaved, and the stale second trigger expanded. Capture was stdin
  simulated, so this does not exercise the physical evdev interruption path;
  the target-integrity release gate remains open. See
  [preserved evidence](docs/evidence/kwin-overlap-reproduction-afdcd0363.json).
- Add a dedicated keyboard-layout assessment to the compatibility dashboard.
  It distinguishes supported, unsupported, and unreported layout tracking,
  explains the risk of switching layouts on a limited route, and gives a
  backend-specific recovery step. This does not claim active-layout
  certification where the route reports only general layout awareness.
- Reduce the evdev interruption-check interval to 2 ms while a non-atomic
  replacement is being paced. This narrows the period in which concurrent
  physical input can interleave before cancellation; non-exclusive keyboard
  injection remains best-effort and cannot provide atomic replacement.
- Add a delayed-input regression to verify that an event arriving during the
  short polling wait cancels the in-flight transaction before insertion or
  queued output continues. This exercises the reactor polling path with a
  simulated event source, not physical compositor input.
- Preserve current-source private KWin 6.6.6 E2E evidence for commit
  `6ddbfa854baa`: 14 real-client output/focus scenarios passed. Capture used
  stdin simulation; keysym-fallback p95 was 12.613 ms (small), 782.203 ms
  (medium), and 3.140 s (large). Password-field behavior, physical capture,
  suspend/resume, and concurrent physical-input integrity remain uncertified.
- Reproduce the non-atomic overlap failure on current commit `6ddbfa854baa`:
  concurrent input interleaved with the first replacement and the stale second
  trigger expanded. Capture was stdin-simulated, so this does not evaluate the
  physical evdev cancellation monitor; keep the target-integrity release gate
  open.
- Make the toolbar profile selector name the profile currently loaded for the
  focused application, while keeping manual switching tied to the base profile.
  The existing local workflow covers personal/work libraries and exact
  application defaults. Signed-pack review, version pinning and rollback,
  schema-bound form actions, and route compatibility diagnostics remain
  available through their existing GUI flows; none imply compositor
  certification unless the route has recorded certification evidence.
- Show the selected managed action's enum/text input contract in the snippet
  editor and compare it with form fields by name, including enum choices and
  known text-length limits. Action IDs and schemas come from one cached policy
  snapshot, avoiding mixed views during policy replacement. Standard and
  inline TOML tables are recognized. Missing or extra fields are identified
  before use; runtime values remain subject to broker validation. Regression
  coverage exercises both TOML table forms and nonblocking FIFO handling.
- Reproduced the non-atomic KWin overlap failure on clean source commit
  `ad8f169c4402`: concurrent input interleaved with output, four replacement
  characters were lost, and the stale trigger expanded. Preserve the negative
  report and keep this route's target-integrity gate open; stdin-simulated
  capture does not test physical evdev interruption.
- Document the end-to-end visual automation workflow in the GUI guide: static
  templates, reusable/date variables, form playground, file templates, and
  schema-validated broker actions, with links to profiles and signed offline
  packs. Correct pack documentation to distinguish supported lockfile pinning
  from intentionally manual catalog refresh and updates.
- Put profile switching directly in the main toolbar, showing the active profile
  and keeping automatic per-application profile selection visible. Profile
  management and application assignments remain available in the existing menu.
- Correct release documentation to state that the current certification matrix
  has no production-eligible route and blocks release before runner discovery;
  compatibility reports cannot satisfy that gate.
- Preserve current-source private-KWin smoke evidence and the current negative
  overlap reproduction separately. The smoke run passed 12 output/focus and
  lifecycle checks, but physical capture, Unicode insertion, suspend/resume, and
  concurrent-trigger safety remain unverified.
- Add a daemon regression for an observed physical-input interruption: cancel
  at the next output checkpoint, report an uncertain result, and drop queued
  output and follow-up events. The test does not certify real evdev timing or
  undo text already delivered to an application.
- During non-atomic evdev replacement, monitor for new physical input and
  cancel further simulated output at backend checkpoints. Treat the result as
  uncertain, quarantine captured input, and never replay or continue queued
  output. This limits additional damage but cannot undo text already delivered.
- Promote matcher and insertion p95 latency into the active-session dashboard,
  keeping input-processing cost distinct from backend output delay.
- Keep a visible toolbar alert after uncertain or partial output; it opens the
  route diagnostics and advises checking the affected text.
- Make the diagnostics dashboard show the active route's certification level
  and give prioritized recovery guidance for unavailable daemon/permissions,
  blocked or best-effort insertion, incomplete focus tracking, and unverified
  sensitive-field protection. Runtime capability reports remain clearly
  distinct from compositor certification.
- Expose usage-stat persistence health in GUI diagnostics: recorded and
  persisted events, dropped events, queue rejections, writer failures, and
  maximum flush time are shown separately, with the asynchronous best-effort
  durability limit stated explicitly.
- Warn that opting in to keystroke compatibility can let concurrent physical
  input interleave with non-atomic replacement; keep the risk visible in Engine
  settings whenever that mode is enabled. Preserve a current-source KWin
  negative overlap reproduction in the production acceptance checklist.
- Run and preserve the isolated KWin 6.6.6 output/focus smoke report for
  `ca98ac77f411`. Twelve checks passed; the 257-character libei keysym fallback
  measured 3.15 s p95 inside the injector. The report remains partial because
  it does not exercise physical capture, sensitive fields, suspend/resume, or
  overlapping physical input.
- Add exact, per-application local profile routing. Store private assignments in
  `profiles/applications.toml`, manage them with `wayexpand profile assign-app`
  and `unassign-app`, and pause matching while a selected profile validates and
  loads. Stale background loads cannot replace the profile for the newly focused
  application; unknown applications use the base library. The GUI Profiles menu
  now manages exact application assignments and shows the runtime-selected
  profile; daemon status reports the profile library currently in use.
- Report configuration reloads as `loading` until the requested profile build
  completes, keeping that distinct from a rejected configuration in daemon
  status and GUI profile controls.
- Keep automatic profile-switch pause active even if the user changes the
  separate pause preference while a profile is still loading.
- Add offline pack-catalog browsing to the GUI: search local catalogs by
  metadata, disclose signature identity and capabilities, and open candidates
  in the existing fingerprint-bound content and diff review before install.
- Make GUI pack installation and rollback review fail closed on incomplete or
  inconsistent CLI JSON: require every expansion, hotkey, command, policy, and
  signature field to be present and reconcile reported inventory counts
  before enabling an action.
- Show the verified pack signer and trust-file source in the GUI review. Require
  signer identity and verification details in the response before enabling
  install or rollback.
- Add offline pack-catalog browsing to the GUI: search local catalogs by
  metadata, disclose the signer list and pack capabilities, and open a candidate
  in the existing fingerprint-bound content and diff review before install.
- Preserve a current-source private-KWin report for `8d6a0ffe0614`. Output,
  focus, reload, restart, and refusal scenarios passed; physical capture,
  Unicode, suspend/resume, password-field behavior, and overlapping physical
  input remain untested. Keysym-fallback p95 was 12.6 ms for small, 782.6 ms
  for medium, and 3.14 s for large replacements, excluding capture and client
  paint.
- Add GUI rollback review for installed signed/community packs. Show the exact
  previous version, signer state, contents, and diff; bind confirmation to its
  fingerprint; separately require consent to restore commands or hotkeys.
  The CLI rechecks signer and organization policy and refuses changed backups.
- After serialized evdev output, clear matcher context and discard captured
  events until 40 ms of input quiet. This prevents keystrokes accumulated
  during slow keysym fallback from being replayed as stale triggers. The
  evdev route remains non-exclusive and cannot prevent physical input from
  interleaving in the target application.
- Expose the number of evdev events discarded by that quiet window in daemon
  status, `doctor --json`, and GUI diagnostics, with guidance to retry a
  trigger that was skipped. No input text is recorded.
- Clarify the KWin overlap release gate: an older failure report came from a
  dirty revision, while current clean-build evidence still requires a
  physical-capture target-integrity run before this route can be reconsidered.
- Preserve a fresh negative KWin overlap reproduction from clean commit
  `0803d915fe57`: the target still corrupted under concurrent typing with
  simulated capture. The result keeps evdev/libei blocked from production
  certification and does not test the evdev post-output quarantine.
- Record fresh private-KWin compatibility evidence for clean commit
  `fe4712d2a79e`: 12 output, focus, reload, restart, and refusal checks passed
  on KWin 6.6.6. The report preserves untested physical capture, Unicode,
  suspend/resume, and overlapping-input cases, and labels keysym-fallback
  latency as injector-only.
- Compile each replacement template once during validation and render
  expansions from the compiled form; one-shot renders and previews share
  the same variable parser and evaluator. A full render no longer scans the
  template a second time for newlines that only previews use.
- CI now installs the built `.deb` (Ubuntu 26.04) and `.rpm` (Fedora) in
  clean containers, checks the installed binaries, reinstalls, and removes
  them (`scripts/test-package-smoke.sh`).
- Fix the RPM spec requiring `wayland-libs`, which no Fedora package
  provides; the package now relies on rpmbuild's generated library
  dependencies.
- Add pack lockfiles and catalog updates: `pack lock [--check]` records and
  verifies the exact version and content fingerprint of installed packs,
  `pack outdated` and `pack update` move packs to newer catalog versions
  through the install trust gate, and `pack sync --lock FILE` installs exactly
  a team lockfile's pinned set after preflighting every entry.
- Read `{{clipboard}}` natively over `ext-data-control-v1` when the
  compositor offers it, falling back to `wl-paste` elsewhere. On KWin 6,
  wl-clipboard 2.2.1 cannot bind that protocol and maps a focus-taking window
  for every read, so the output guard refused every clipboard expansion.
- Fix the stdin capture source stopping the daemon when an expansion applied
  during an end-of-input flush was refused (nothing was typed).
- Add headless end-to-end scenarios for the clipboard variable (KWin and Sway)
  and for form focus return and fail-closed form completion (KWin
  input-method lane).

- Harden broker action parameters: free-text values may not begin with `-`
  (option injection), and the interpreter refusal now also covers versioned
  names, exec wrappers (`env`, `xargs`, `busybox`, `sudo`, `timeout`, ...) and
  symlinks that resolve to a shell or interpreter.
- Reject control characters in pack manifest metadata so `pack search` and
  `pack inspect` cannot print terminal escape sequences or forged lines from
  an untrusted catalog.
- Fix the GUI pack review reading the hotkey list as a count: it showed zero
  hotkeys and skipped its hotkey-policy gate (the CLI still refused the
  install).

- Add GUI review and installation for local signed/community packs. The review
  shows signer verification, publisher review metadata, capabilities, exact
  snippet contents, commands, hotkeys, and installed-version diffs. Installing
  commands or hotkeys requires explicit consent; the install is bound to the
  reviewed content fingerprint, and source changes during inspection or
  staging are rejected.
- Add offline `wayexpand pack search <catalog-directory> [query]` discovery for
  checked-out community and organization pack catalogs. Search skips invalid
  pack directories, rejects a symlinked catalog root, and reports signer
  verification, review metadata, capabilities, command/hotkey counts, and
  allowed broker actions in text or JSON. Installation remains an explicit
  separate step subject to the existing signature and policy checks.
- Add an asynchronous profile menu to the GUI. It shows which profiles validate,
  disables invalid profiles, supports creating and switching profiles, confirms
  unsaved editor changes first, and reloads the active library after a switch.
- Add a form-field builder to the snippet editor for required or optional text,
  dropdown, and date fields. It inserts markers at the replacement editor's
  current selection and validates names, defaults, choice counts, and defaults
  against the shared template parser before insertion.
- Allow required snippet forms to drive named Action Broker actions through
  strict per-action enum/text schemas. The broker validates field names and
  values, replaces only configured argv slots, bounds submitted data, and
  refuses interpreter programs for parameterized actions; no shell
  interpolation is used. Add protocol compatibility and end-to-end form/action
  tests.
- Add local pack update review with `wayexpand pack diff <id> <directory>` and
  rollback with `wayexpand pack rollback <id>`. Diffs show snippet changes and
  command/hotkey/capability disclosures; rollback validates the stored pack,
  applies current organization policy and signature requirements, and uses the
  existing staged install/backup path.
- Add named configuration profiles with create, list, switch, and remove
  commands. Switching checkpoints the outgoing profile, validates the incoming
  config against shared snippet layers, atomically replaces the active config,
  and requests a daemon reload.
- Expand Espanso migration to recursively import match directories and convert
  supported date, echo, choice, random, nested-match, cursor, and text/choice
  form syntax. Report
  unsupported executable and clipboard variables without enabling them.
- Add Criterion coverage for template substitutions, maximum-depth snippet
  includes, and full versus bounded rendering at the configured output limit.
- Add optional per-action Landlock filesystem profiles with canonicalized
  read/write path grants. Sandboxed actions are refused if the kernel cannot
  enforce their profile. Keep the packaged broker's network denial global;
  per-action network/device allowlists and seccomp profiles remain open.
- Return a date error when the local calendar date cannot be represented.
  Form initialization and CLI template creation propagate that failure instead
  of substituting the Unix epoch; add regressions for date-resolution failure.
- Isolate libei's `TextInjector` implementation in `backend-libei/src/injection.rs`
  and move initial EIS handshake/device negotiation into `lifecycle.rs`; move
  backend tests into a separate test module. This keeps connection lifecycle
  distinct from output sequencing.
- Retain an immutable validated configuration snapshot in the expansion engine
  and build daemon reload engines from the final post-policy configuration.
  The snapshot carries normalized IDs, resolved policy, trigger/filter/hotkey
  metadata, form fields, template variables, and the snippet library. Runtime
  host restrictions remain a separate overlay; compiled template rendering
  remains future work.
- Preserve fail-closed handling for unknown libei keyboard layout groups and
  clearly document that evdev has neither live layout tracking nor a
  sensitive-field signal.
- Add ordered, content-free transaction phases to recent expansion diagnostics:
  `prepared`, `validated`, `applying`, then `committed`, `failed`, or
  `uncertain`. Uncertain results remain terminal and are never automatically
  replayed.
- State explicitly in the support matrix that no route is currently eligible
  for the production release gate; compatibility smoke evidence cannot satisfy
  it.
- Add an adversarial KWin scenario for typing a second trigger during a long
  non-atomic libei replacement. It reproduces interleaved text and a stale
  trigger expansion on the current evdev/libei route; this is failure evidence
  and keeps that route blocked from production certification. The reproducer
  is opt-in so the ordinary compatibility smoke suite can still validate its
  passing scenarios. Preserve the negative run at
  [kwin-overlap-reproduction-2026-10-28.json](docs/evidence/kwin-overlap-reproduction-2026-10-28.json);
  it is explicitly marked uncertified and source-tree-dirty.
- Bind IBus form completions to the unique input-context identity and enable
  forms only with IBus's surrounding-text verification. Document that this
  route remains non-atomic and uncertified; evdev/libei continues to refuse
  forms when it cannot verify the trigger at the cursor.
- Preserve current-source private KWin 6.6.6 smoke evidence for commit
  `6638e14d2ec3`: output, focus, reload, restart, and refusal checks passed.
  Capture was simulated; Unicode insertion, overlap, suspend/resume, and
  physical capture remain untested. Record 20 latency samples per size; the
  measured p95 is 12.581 ms for small, 783.692 ms for medium, and 3.142 s
  for large keysym-fallback replacements. The route remains uncertified.
- Refresh private KWin compatibility evidence for `6ef29b72b7ea`: 12 output,
  focus, lifecycle, refusal, and build-identity checks passed, with 20 latency
  samples per size. Capture was simulated; Unicode, suspend/resume, and
  overlapping triggers remain untested. This is not production certification.
- Record expected failed and unverified compositor scenarios instead of
  aborting the private session, and wait for latency samples to reach the
  status snapshot before evaluating the measurement.
- Update the compositor certification matrix to point to the October 28
  compatibility report while retaining the production-uncertified status for
  every desktop route.
- Keep the daemon reactor startable when a restricted kernel or sandbox
  reports `ENOSYS` for `eventfd`: fall back to a nonblocking close-on-exec pipe
  with the same wakeup contract, and preserve other `eventfd` failures.
- Drain queued reactor wakes without issuing an invalid oversized read on
  `eventfd`; eventfd and pipe wake bursts are both consumed promptly.
- Add an organization-policy requirement for active external IME/preedit
  awareness, reported by diagnostics and enforced at backend startup when safe
  mode is enabled. Local dead-key/Compose support does not satisfy it; no
  currently shipped input source claims this capability.
- Preserve a clean-source private KWin 6.6.6 smoke report for commit
  `cdd4584673f6`: eleven output, focus, reload, restart, and refusal checks
  passed. Capture was simulated; overlap, Unicode insertion, suspend/resume,
  and physical capture remain untested. Record 20 latency samples per output
  size while keeping the route explicitly uncertified for production.
- Preserve a clean-source private KWin 6.6.6 smoke report for commit
  `0ba13e6fd4c2`: eleven output, focus, reload, restart, and refusal checks
  passed. Capture was simulated; overlap, Unicode insertion, suspend/resume,
  and physical capture remain untested. Record 20 latency samples per output
  size while keeping the route explicitly uncertified for production.
- Reuse a form field's declared rules wherever bare markers reference it,
  before or after the declaration, restoring imports for templates that
  interpolate one prompt value in multiple places while retaining rejection of
  explicit conflicts.
- Keep the daemon's recent failure traces separate from its recent outcomes;
  eight successful expansions evicted every failure from `status` and
  `doctor`.
- Pack IDs must start with a letter or digit. `.` and `..` were accepted, so
  `wayexpand pack remove ..` would recursively delete the parent of the local
  pack directory.
- `wayexpand-gui` and `wayexpand-ui` accept `--version` and reject unknown
  options instead of opening them as configuration paths (`wayexpand-gui
  --version` could create a file named `--version` in the working directory).
- Make the doctor-certification contract test require the overlapping-trigger
  scenario to remain explicitly untested in the stdin-only harness.
- Preserve a current-source private KWin smoke report with measured output
  latency and explicit untested capture, Unicode, suspend/resume, and overlap
  scenarios; it remains compatibility evidence, not production certification.
- Refuse to report a configuration backup as consistent if its source path is
  atomically replaced during the copy; reject symlink sources at open time.
- Record the 2026-10-28 GUI full-save benchmark follow-up, including the
  isolated 1,000-snippet slowdown signal for future like-for-like monitoring.
- Validate form-field definitions once, reject conflicting rules for repeated
  fields during configuration loading, and reuse the parsed definitions during
  trigger matching and route explanations.
- Declare input-method-v2 as the Sway and Hyprland certification candidate,
  with evdev plus wlroots retained as an explicitly experimental fallback.
  Automated evidence remains compatibility-only until real-session results
  satisfy the production gate.
- Allow manual and scheduled certification runs to gather compatibility
  evidence even while no production route is eligible; release calls still
  fail closed unless production evidence is explicitly required and present.
- Document the live certification prerequisites: an Administration-read
  runner token and labeled compositor runners. The repository currently has
  neither, so real-session jobs cannot yet run.
- Add a required real-session scenario for a second physical trigger arriving
  during a long non-atomic replacement. The private stdin-capture KWin driver
  reports it as `UNVERIFIED` instead of counting sequential typing as proof.
- Keep the certification matrix-size assertion in one contract test so adding
  scenarios does not leave a stale count in the CI workflow.
- Preserve headless KWin and Sway client-suite artifacts for 30 days on both
  passing and failing runs, labeled with the revision actually checked out.
- Preserve specific, content-free failure categories for helper and output
  preparation errors in the expansion reliability trace.
- Correct evdev and libei source-level safety descriptions: non-exclusive
  observation and libei insertion do not make the whole replacement
  transaction atomic or prevent unintended text changes.
- Block direct command previews in organization safe mode when the systemd
  service sandbox is unavailable; named actions continue through the broker.
- Keep onboarding tests accurate for source archives built without Git
  metadata: an unknown build identity remains fail-closed and cannot claim a
  successful real-app test.
- Stamp the CI RPM source archive with its checked-out commit so package builds
  without a `.git` directory retain a verifiable binary identity.
- Preserve current-source private KWin 6.6.6 smoke evidence for commit
  `a09536c13fa7`: eleven insertion/focus/reload/restart/refusal checks passed;
  capture was simulated, and Unicode and suspend/resume remain untested. The
  report records libei keysym-fallback latency by expansion size and is not
  production compositor certification.
- Clarify that GitHub binary releases are gated on a production-eligible real
  compositor certification route; Launchpad source-package synchronization
  does not satisfy that gate or publish GitHub release assets.
- Distinguish form-template rendering failures, invalid submissions, and
  incomplete form-helper output in the privacy-preserving expansion trace
  without recording field names or values.
- Keep the first-run real-app test unavailable until the daemon's build
  identity matches the GUI, and explain stale or unverifiable daemon builds
  with the matching service restart command when the capture route is known.
- Stamp Debian/Launchpad and RPM source builds with the originating Git
  revision so packaged CLI and daemon binaries can verify build identity
  instead of reporting `unknown` when the build environment omits `.git` metadata.
- Preserve the release version for clean, exact-tag Debian source archives;
  apply the same exact-tag identity to RPM builds, requiring a matching package
  version and valid commit ID while development snapshots keep a `-dev` version.
- Preserve a current-source private KWin 6.6.6 smoke report for commit
  `e91a694c417a`: 12 output/focus/reload checks passed; capture was simulated,
  and production compositor certification remains incomplete.
- Record a clean-source private KWin 6.6.6 smoke report for commit
  `9cf097e42fa2`: 11 insertion/focus/reload/restart checks passed; Unicode and
  physical capture were not tested, and production certification remains incomplete.
- Require `wayexpand explain` to verify the running daemon's status schema and
  build commit before trusting live matcher results. When the daemon is stale,
  explain falls back to a clearly marked local result, preventing older route
  safety behavior from being reported as current.
- Preserve the current-source KWin 6.6.6 isolated smoke report for commit
  `d5153cb7a2a3`: 12 output/focus checks passed; capture was simulated, and
  production compositor certification remains incomplete.
- Cancel obsolete background output connections when their owner is dropped.
  Portal waits now race cooperative cancellation against the existing deadline,
  and EIS handshake/device discovery checks cancellation between bounded reads.
- Make `wayexpand test` identify recognized interactive form snippets, explaining
  that their fields require the running GUI instead of reporting a misleading
  no-match result.
- Report interactive form preview matches only when the snippet is enabled and
  its app filter allows the requested preview application; identify recognized
  but disabled or filtered form triggers explicitly.
- Make the GUI playground's interactive-form warning follow the selected
  snippet's enabled state and app-filter result, so a form excluded from the
  preview application is not described as opening.
- Make matcher explanations enforce the same verified replacement-route gate
  as form dispatch, so `wayexpand explain` reports why a form is blocked on a
  best-effort route instead of claiming it would expand.
- Allow bounded scheduler time for form-helper descendants to close inherited
  stdout after process-group termination, avoiding premature cleanup failures
  under concurrent load.
- Preserve clean-source KWin 6.6.6 output/focus smoke evidence for
  `e4d0d11eb69b`: 12 checks passed, three areas were not tested, and keysym
  fallback measured p50/p95/p99 of 12.529/12.630/12.668 ms (small),
  781.704/785.215/785.405 ms (medium), and 3,141.102/3,150.865/3,151.163 ms
  (large). Capture was simulated; this remains partial compatibility evidence,
  not production certification.
- Keep the guided first-run workflow available until a user confirms a real
  insertion, with backend-specific recovery steps and an explicit distinction
  between local matcher preview and desktop verification. Explain that
  interactive `{{field:...}}` snippets require verified replacement assurance;
  `wayexpand preview` now identifies these forms instead of reporting a false
  no-match result.
- Add versioned, review-recorded offline packs for Linux administration,
  Docker/Podman, Kubernetes, Ansible, Nginx, Git, and customer support, alongside
  the existing developer and operations-triage libraries. Add local
  `pack install/list/path/remove` commands with strict semantic-version and
  manifest validation, protected staged copies, replacement backups, and an
  explicit downgrade opt-in. Packs remain editable TOML, work without network
  access, and refuse command or hotkey actions unless explicitly enabled.
  Honor `XDG_DATA_HOME` for the fleet pack layer and document the full local
  review, install, edit, validate, and removal workflow.
- Extend `wayexpand doctor` with a current-session breakdown for capture,
  injection, focus tracking, password-field signaling, and replacement
  assurance. Each capability explains its evidence and gives recovery steps;
  live route status remains distinct from end-to-end certification.
- Add validated snippet forms with required and length-constrained text fields,
  configurable dropdown defaults, and a calendar date picker. Include a
  documented `;incident` response template and apply the same validation in
  the GUI, renderer, daemon helper boundary, and `wayexpand new`.
- Distinguish unverified, focus-tracked best-effort, blocked, and unknown
  replacement guarantees in the GUI route summary; verified text and atomicity
  remain separate labels. Extend modifier and slow-client focus-interruption
  regressions for keystroke routes.
- Keep clipboard prefetch state unchanged when the bounded worker queue rejects
  a request, and cover rapid triggers against a slow single-flight read.
- Wait for action child output and Linux pidfd readiness instead of waking every
  5 ms. In a local 300 ms idle-child comparison, supervisor thread CPU fell
  from 5 ms to below the benchmark's 1 ms display resolution; cancellation and
  no-pidfd fallback waits remain bounded.
- Preserve GUI TOML comments and formatting only when an expansion can be
  matched by stable ID or legacy trigger; new or renamed-ID snippets no longer
  inherit metadata from an unrelated array position.
- Verify that an abandoned background backend connection drops a late
  successful injector instead of making its portal session available for
  installation. A synchronous portal request itself remains non-cancellable.
- Record isolated KWin 6.6.6 keysym pacing comparisons at 8, 10, and 12 ms.
  Faster variants reduced measured insertion latency and passed exact-text
  smoke samples, but physical capture and compositor-load reliability remain
  untested; the production 12 ms default is unchanged.
- Preserve the current-source `wayexpand doctor --certify --json` report for
  `70cdc0b4df6e`: 12 checks passed and three were not tested. KWin 6.6.6
  keysym-fallback injection measured p50/p95/p99 latency of 16.143/22.996/53.827
  ms (small), 782.128/861.873/883.794 ms (medium), and
  3128.571/3137.444/3143.177 ms (large). This remains partial evidence with
  stdin-simulated capture; it is not production certification.
- Saturate usage-report daily totals so large but valid persisted counters
  cannot panic debug builds or wrap in release builds.
- Preserve the current-source `wayexpand doctor --certify --json` report for
  `ebd561df25a7`: 12 checks passed and three were not tested. KWin 6.6.6
  keysym-fallback injection measured p50/p95/p99 latency of 8.538/8.587/8.629
  ms (small), 523.584/526.632/527.838 ms (medium), and
  2099.249/2104.039/2104.836 ms (large). This remains partial evidence with
  stdin-simulated capture; it is not production certification.
- Assert that a queued non-atomic output transaction does not reach the
  injector before the current transaction is acknowledged.
- Preserve a clean-source KWin 6.6.6 `doctor --certify` report for
  `dfec5c52555a`: 12 checks passed, three were not tested, and 20 injector
  samples per size bucket measured p50/p95/p99 latency. The result remains
  partial evidence with stdin-simulated capture.
- Correct upgrade guidance: a running daemon must be restarted after binary
  replacement, and `wayexpand upgrade-status` verifies the active build.
- Make daemon status republish coverage compare publisher-owned fields and
  remain deterministic while process-global diagnostic metrics change in
  concurrent tests.
- Make backend-allowlist setup tests exercise safe-mode enforcement; audit-mode
  policies intentionally report restrictions without applying them.
- Correct the README's Rust source-build minimum to match the declared Rust
  1.92 MSRV and its CI lane.
- Preserve the latest private-KWin smoke report, including size-segmented
  injector latency and explicit untested capture/Unicode/lifecycle scenarios.
- Record exploratory libei keysym pacing measurements for KWin 6.6.6; retain
  the production 12 ms interval pending repeated real-session reliability tests.
- Update packaging and administrator guides to record the successful Ubuntu
  26.04 Resolute amd64 Launchpad daily build while keeping its experimental
  status distinct from desktop certification; link the PPA install path from
  the README.
- Add a safe-mode policy requiring exclusive keyboard capture independently
  of atomic replacement, and apply it consistently to daemon startup,
  IBus, setup recommendations, and CLI diagnostics.
- Explain in the route dashboard that physical typing during best-effort
  keystroke replacement can corrupt surrounding text or leave a partial trigger.
- Mark connected non-exclusive capture as limited, and unknown exclusivity as
  unknown, in the route dashboard instead of presenting either as ready.
- Include exclusive keyboard capture as a separate production-readiness
  capability and blocker; it is not implied by atomic replacement.
- Ship the KWin E2E report helper beside the installed harness so
  `wayexpand doctor --certify` works from user, package, and release installs.
- Preserve current-source KWin 6.6.6 evidence for `5ec3122de9de`: 12 checks
  passed, three areas were not tested, and keysym-fallback injector latency
  measured 12.532 ms p50 and 12.579 ms p95/p99. Capture was simulated and the
  result remains partial compatibility evidence.
- Preserve a successful installed-build KWin 6.6.6 certification smoke report
  for `0d1b2138a8fd`: 12 checks passed, Unicode insertion, physical capture,
  and suspend/resume were not tested, and keysym fallback measured p50
  12.198 ms and p95/p99 12.220 ms. This remains partial compatibility evidence.
- Verify sequential `.ssl` and `.clarity` expansions through the daemon's
  serialized output worker. This does not cover physical typing during an
  in-flight replacement; that remains a desktop certification gate.
- Align the production release checklist with the 72-hour desktop soak,
  sensitive-field verification, and zero-corruption acceptance criteria.
- Measure headless KWin injector latency across small, medium, and large
  replacements, with separate percentiles for each negotiated output mode.
- Reject certification reports whose legacy small-size latency profile
  disagrees with the matching entry in the multi-size evidence.
- Preserve current-source KWin 6.6.6 report evidence for `ff6eeeac8d83`:
  12 checks passed and three areas were not tested. Keysym-fallback p95 was
  12.630 ms for small, 780.887 ms for medium, and 3.144 s for large
  replacements. Capture was simulated; the report remains partial evidence.
- Fix three literal-shell-pattern warnings in the Launchpad workflow contract
  test that failed CI ShellCheck validation.
- Report the requested capture route accurately in private KWin E2E summaries;
  input-method-v2 probes are no longer mislabeled as simulated capture.
- Made `wayexpand stats --clear` discard usage events that were still buffered
  in the engine when the clear began, while retaining expansions recorded
  after the clear boundary.
- Increased Launchpad SSH authorization retries to five and bounded ref-query
  retries to seven shorter attempts after observed intermittent SSH and path
  translation failures.
- Increased the vendored Launchpad publisher to five bounded attempts and
  aligned its job timeout with that retry budget after repeated remote errors.
- Preserved a current-source private KWin 6.6.6 real-client run for
  `71d6f1e4397c`: all 12 output and focus scenarios passed, including focus
  interruption, client closure, reload, and restart. Capture remained
  simulated, so the report is compatibility evidence rather than production
  certification.
- Preserved a current-build private KWin 6.6.6 smoke report for
  `f34ce2bdcdeb`: 12 checks passed, three were not tested, and twenty small
  keysym-fallback transactions measured p50 12.536 ms and p95/p99 12.646 ms.
  Capture remained simulated, so the report is partial compatibility evidence.
- Retry Linux `ETXTBSY` spawn failures for a short bounded window when launching
  a descriptor-pinned action. This handles transient filesystem contention
  before a child starts without retrying other spawn failures or duplicating
  an action.
- Increased Launchpad main-ref lookup and push retries to five bounded attempts
  with backoff after repeated Launchpad ref-permission timeouts.
- Clarified stale-daemon upgrade guidance so it covers manually launched and
  systemd-managed daemons, and tells users to verify the updated binary is used.
- Preserved a 1,800-cell KWin 6.6.6 private real-client compatibility run for
  build `e075ddda6ada`: 187 cells passed, 40 password-field cells were
  unsupported by design, 1,573 remained unverified, and none failed. The
  report remains incomplete and does not certify production capture. Updated
  the certification matrix to distinguish reviewed compatibility evidence
  from production certification.
- Kept snippet-checker errors and GitHub annotations actionable when Rust
  backtraces are enabled by extracting the primary validation error instead of
  the final stack frame.
- Corrected KWin certification client-close coverage: detached client processes
  are terminated and verified stopped before the focus-change safety assertion.
  Reduced AT-SPI polling retries in text-entry and expected-refusal checks.
- Exposed the shared ranked input-route plan in `wayexpand setup`, GUI
  diagnostics, and `wayexpand doctor --json`, including policy standing,
  availability rationale, capture/injection modes, and catalog certification.
  The report keeps route availability separate from certification and reuses
  one IBus availability probe per command.
- Made the certification matrix authoritative for workflow backend selection
  and production-required runner checks, so a route promoted after reviewed
  evidence cannot silently run as an optional compatibility job.
- Preserved current-source private KWin 6.6.6 smoke evidence for commit
  `2bac9c84aeb5`: 12 checks passed, three were not tested, and 20 small
  keysym-fallback transactions measured p95/p99 latency of 12.592 ms. The
  report is partial and records simulated capture and remaining limitations.
- Fixed the snippet-repository checker test when given a relative CLI path:
  it now resolves that path before switching into its temporary repository.
- Preserved a current-build KWin 6.6.6 smoke report for commit
  `bc3b5e1b88f8`: 12 checks passed, three were not tested, and 20 small
  keysym-fallback replacements measured p95/p99 latency of 12.619 ms. The
  report remains partial and records its capture and lifecycle limitations.
- Fixed a flaky parallel process-supervisor test by serializing assertions
  against its process-global cleanup-failure counter. This keeps the CI stress
  lane checking process cleanup rather than concurrent test bookkeeping.
- Fixed evdev consent checks for custom XDG configuration roots. The generated
  systemd drop-in now overrides the unit condition using the resolved config
  path, and the release installer checks and documents that same marker path.
- Added a backend text preflight before replacement starts. The libei keysym
  fallback now refreshes its active keyboard layout and validates the full
  replacement before deleting the trigger, so unknown multi-layout state is
  reported as not applied rather than an uncertain partial failure.
- Updated the production roadmap to reflect that multi-layout output refusal
  is now preflighted and leaves the trigger untouched.
- Preserved the current KWin 6.6.6 headless certification report, including
  the exact tested build identity and keysym-fallback latency measurements.
- Stabilized the asynchronous command metrics regression test: it now waits
  for both worker counters and delivered failure events, avoiding a timing
  race where counters advanced before completions reached the engine.
- Fixed deferred matching so an expansion whose output is still pending is
  restored as context, not matched a second time by the next keystroke. This
  prevents duplicate output for adjacent static snippets as well as rerunning
  stale or failed command triggers. A regression now covers two adjacent
  static snippets followed by a delimiter. Prometheus output also uses an
  exclusive, random sibling file, syncs the replacement, and safely replaces
  an existing symlink rather than following it.
- Added the `ops-triage` example pack: twelve insert-only snippets for
  read-only first response (TLS expiry, certificate files, disk, memory,
  listening sockets, DNS, HTTP timing, nginx and firewall checks, failed
  units) plus on-call timeline and handoff notes. CI now checks every bundled
  pack with `scripts/check-snippet-repo.sh --deny-risks packs`.
- Added CI checks for snippet repositories: `scripts/check-snippet-repo.sh`,
  a composite GitHub Action (`action.yml`), and pre-commit hooks
  (`.pre-commit-hooks.yaml`). They validate snippet files and packs, verify
  pack signatures with `--signers`, and report risky triggers as warnings or,
  with `--deny-risks`, failures, reject symlinked inputs or trees that could
  hide snippets, all without printing replacement text. See
  `docs/SNIPPET_REPOSITORIES.md`.
- `wayexpand validate` reports trigger risks, and `--deny-risks` makes them a
  configuration error. `validate --json` adds `trigger_risks` and
  `command_count`.
- Added `wayexpand metrics [--output FILE]`, which writes content-free
  Prometheus metrics for node_exporter's textfile collector: daemon liveness,
  build match, route, configuration and output health, queue and latency
  gauges, and every `*_total` status counter. The file is replaced
  atomically, and a stopped daemon is reported as `wayexpand_daemon_up 0`.
  See the monitoring section of `docs/OPERATIONS.md`.
- Fixed lost user text when typing continued while a command expansion was
  running. On the deferred matching path used by the daemon, the next event
  restored the running command's trigger into the matcher, and the next
  character (or the end of input) matched it a second time. That duplicate
  started a fresh command whose output was not stale, so it was typed after
  erasing the trigger's length of the user's newer text (`;slowx` became
  `;slow-output`). A timed-out or failed command had the same problem: the
  next trigger's first character reran it, and that trigger never expanded.
  A stale or failed reservation is now restored as context only and cannot
  complete a trigger again; known not-applied injections are still retried
  on the next keystroke. The stdin test source defers its per-line
  end-of-input flush while a command from that line is still running, which
  the duplicate match had been masking.
- Added a headless real-client KWin certification driver for the
  `evdev+libei` path. `scripts/kwin-certification-prepare.sh` runs twelve
  scenarios against GTK, Qt, Konsole, gedit and Kate in private KWin sessions
  for each layout profile, and `scripts/kwin-certification-driver.sh` answers
  `run-certification-driver.sh` cells from that build-bound store. Capture,
  hardware, session-lifecycle, browser and Electron cells stay `UNVERIFIED`,
  so the driver cannot certify KDE on its own.
- Matcher preview rebuilds no longer replay visible text as keystrokes. A
  partial trigger inside already-rendered output cannot be completed after an
  edit or config refresh and expand that output a second time. The preview
  retains the last observed text as its edit baseline and treats its preceding
  matcher context as unknown until new input arrives.
- Clarified that matcher preview replaces only the trigger and preserves
  surrounding text; its reset action is now explicitly labeled "Clear preview"
  in English, German, and Indonesian. After a match, an inline note explains
  that the preview accumulates text and recommends clearing it before a
  separate test.
- The installed KWin certification harness keeps its temporary configuration
  under a private runtime directory. Group-writable cache ancestors no longer
  make isolated daemon scenarios fail their secure configuration-path check.
- Preserved the clean-source `doctor --certify --json` report for commit
  `27b0a6c7db6b`. All 12 exercised checks passed on private headless KWin 6.6.6;
  keysym-fallback p95 latency was 12,581 µs. Keyboard capture, Unicode
  insertion, and suspend/resume remain untested, so this is partial
  compatibility evidence rather than production certification.
- Escaped control characters in the daemon's reported configuration path and
  made duplicate status fields unavailable to consumers. Custom filenames or
  malformed status can no longer spoof pause, health, or capability values in
  the line-oriented diagnostics protocol.
- Launchpad synchronization now retries its SSH authorization probe on
  transient failures before giving up, and retries remote branch and tag
  lookups so a temporary path-translation failure cannot bypass push retries.
- Shell validation now checks the workflow retry assertion without triggering
  ShellCheck's warning about intentional literal shell syntax.
- Backup creation now compares the copied bytes against the opened source, so
  same-size concurrent edits are detected even when filesystem timestamps
  have coarse resolution. This also removes a Launchpad test failure caused by
  both writes landing within one timestamp tick.
- Preserved a fresh isolated KWin report for commit `6e8d3b6ae321`: output,
  focus safety, reload, restart, and command completion passed; keysym-fallback
  latency measured 12,463 µs p50 and 12,562 µs p95/p99. Unicode, physical
  keyboard capture, and suspend/resume were not tested, so the report is
  partial compatibility evidence, not production certification.
- Configuration watcher events now reload only when they concern the
  configuration file, its `snippets.d` layers, or the fleet directories.
  Since watcher events started forcing a reload, any write in the
  configuration's directory (usage statistics, preferences, logs) rebuilt the
  engine and discarded running commands, so command-backed expansions could
  never complete; the headless KWin `command-expansion-completes` scenario
  caught it.
- Waiting for a command that closed its stdout or stderr while still running
  no longer busy-polls the hung-up pipe; the worker previously used a full CPU
  core until the command exited or timed out. A command-backed match dropped
  because the expansion queue was full is now reported in command failure
  diagnostics like the deferred path.
- Configuration watcher events from read-only access (opening or reading the
  file) no longer request a reload. Since watcher events started forcing a
  reload, the reload worker's own read of the configuration re-triggered the
  watcher, rebuilding the engine every debounce interval and discarding
  partially typed triggers.
- The action broker now accepts root-owned or user-owned sticky directories
  such as `/tmp` as protected ancestors of private configuration and audit
  paths. Its SIGTERM integration test places private fixtures under `/tmp`, so
  Debian package builds do not depend on ownership of `TMPDIR` or the builder's
  `$HOME`.
- Preserved a current-source, headless KWin smoke report for the broker-test
  fixture fix. The isolated insertion, focus, reload, restart, and refusal
  checks passed; keyboard capture, Unicode on the keysym fallback, and
  suspend/resume remain untested, so this is not compositor certification.
- Preserved a fresh `doctor --certify --json` report for commit
  `1a274fbd6fa7`. The isolated KWin clients passed 12 output/focus scenarios;
  20 small keysym-fallback insertions measured 12,375 µs p50 and 12,531 µs
  p95/p99 inside the injector. Keyboard capture, Unicode insertion, and
  suspend/resume remain untested. The report is partial compatibility evidence,
  not production certification.
- Made the nested fleet-file signature regression test replace files using the
  same atomic-rename pattern as configuration saves. It no longer depends on
  sub-second in-place timestamp updates from the build filesystem.
- Debounced configuration watcher events now start the background reload even
  when coarse filesystem timestamps leave the metadata signature unchanged.
  This preserves detection of same-size in-place edits without reading config
  contents on the keyboard reactor.
- Verified the KWin window tracker in a live Plasma Wayland session on KWin
  6.6.6: it received the focused window identity, rejected an untrusted D-Bus
  focus event, and detected removal of its temporary script. This component
  check does not certify keyboard capture or text insertion.
- The Diagnostics dashboard now gives explicit active-route assessments for
  capture availability, insertion safety, compositor/device permissions, and
  focus visibility. It also shows recent content-free expansion outcomes,
  including policy, command, and evdev safety-gate failures, acknowledged
  insertions, and the stage where blocked or uncertain output attempts stopped.
  The trace never records typed or inserted text, and distinguishes backend
  acknowledgement from proof of client display. It separates administrator
  policy blocks from command results discarded after sensitive focus or pause.
  Insertion readiness also stays unknown when the daemon omits its full-Unicode
  capability instead of treating missing evidence as support. The dashboard
  warns when the running daemon is stale or its build identity cannot be verified,
  and keeps its sensitive-field certification note translated in every GUI language.
- Removed KWin and Mutter from the input-method-v2 certification target list
  after live KWin probing and protocol-support checks showed those compositors
  do not advertise the required manager. No declared desktop currently has a
  production-eligible route, so the release certification workflow now fails
  explicitly before runner discovery instead of treating the impossible KWin
  target as a valid gate. Compatibility and headless evidence remain unable to
  satisfy production certification. Corrected the GNOME setup guide and
  certification regression fixture so neither advertises input-method-v2 on
  Mutter.
- Certification evidence schema 3 now labels compatibility and production
  scope separately. Release checks and support-table generation require a
  production-scoped report, a production-eligible route, and an explicitly
  required matrix target; a complete compatibility run cannot promote a
  desktop.
- Added current-source KWin 6.6.6 headless certification evidence. The
  supported output/focus scenarios passed, but keyboard capture, Unicode on
  the negotiated keysym route, suspend/resume, and production desktop
  certification remain unverified.
- The pinned matcher playground now tests the current unsaved draft against the
  rest of the library, including aliases, match rules, app filters, and reusable
  snippet includes. Command-backed snippets remain disabled there. Successful
  tests explain the trigger that fired; invalid previews show safe template
  validation errors instead of looking like replacement text.
- The template palette can insert references to reusable static snippets.
  Template validation summaries no longer echo user-provided variable names,
  formats, or random-choice values into GUI diagnostics.
- ConfigStore reload now retains full validation on the candidate snapshot and
  verifies its exact source revision with a second secure file read, without
  parsing and validating the same TOML a second time. A benchmark and regression
  test cover the revision check; exploratory 10,000-snippet measurements show
  a substantial reduction in reload validation time.
- Added a Criterion configuration reload group that measures the ConfigStore's
  stable two-read validation separately from file-load/validation plus matcher
  construction. Added a seeded concurrent snapshot-reader stress test, varied
  its seeds in the existing parallel CI lane, and added a dedicated CI suite
  for concurrency and injected storage, worker, output, and audit failures.
- Replacement assurance is now explicit in backend route recommendations,
  generated support tables, daemon status schema 13, `doctor`, and GUI/TUI
  status. Live status distinguishes verified target-text checks,
  focus-tracked best-effort replacement, unverified replacement, blocked
  replacement, and unavailable output. Strict mode refuses keystroke
  replacement before typing; regression coverage now includes hard-linked
  configuration lock files. Security documentation maps the boundary tests
  and states their real-desktop certification limits.
- Daemon soak reports and isolated KWin certification now share source-tree
  cleanliness checks scoped to build and harness inputs. Unrelated generated
  files no longer make their evidence appear to come from a dirty source tree.
- Added a script regression check proving unrelated reports are ignored while
  untracked source inputs still mark the checkout dirty.
- Fixed a POSIX shell compatibility issue in the isolated E2E latency scenario
  so the repository-wide ShellCheck CI step can validate it.
- Certification contract failures now print the captured machine-readable
  report, preserving the reason and scenario outcomes when the private KWin
  harness exits intermittently.
- Refreshed the preserved October 25 KWin smoke report with current-source
  evidence for all insertion/focus scenarios and backend-only latency samples;
  the report remains partial and explicitly records untested paths.
- Extended the GUI benchmark to measure one draft keystroke plus live-preview
  computation at 100, 1,000, 5,000, and 10,000 snippets; recorded methodology
  and host-specific measurements in `docs/BENCHMARKS.md`.
- The matcher now tracks non-ASCII scalars in its bounded input buffer and
  skips repeated NFC scans for all-ASCII input. Regression coverage exercises
  append, eviction, backspace, and reset; before/after benchmarks are recorded.
- Configuration stores now publish the validated configuration and generation
  as one coherent snapshot, with replacement notifications ordered alongside
  updates. The IBus service reads a single snapshot when applying reloads;
  separate configuration and generation accessors are deprecated to prevent
  callers from accidentally combining different versions. Full subscriber
  channels are documented and tested as coalesced invalidation signals.
- Strict-path Action Broker commands are opened and validated once, then
  launched through the pinned executable descriptor. This closes the
  validation-to-spawn path replacement race, including for shebang scripts.
- Daemon status now distinguishes usage events collected, persisted, and
  known dropped across the bounded engine buffer, writer queue, and final
  persistence retries, and reports writer-worker failures. Usage statistics
  are documented as best-effort aggregates rather than an exact audit ledger.
- IBus now retires an engine instance after an output signal fails, preventing
  further expansion while a delete/commit transaction may have left the
  client document partially changed. Only a new `FocusIn` clears retirement;
  an `Enable` callback alone cannot resume matching.
- Isolated KWin certification now determines source cleanliness from build and
  harness inputs, so unrelated untracked files do not invalidate otherwise
  matching CLI/daemon identity evidence.
- Exact-tag release version stamping now rejects staged changes and untracked
  files as well as unstaged edits, preventing modified source trees from being
  labeled as clean releases. Builds using an externally supplied commit
  identity also remain development builds, even on a tagged checkout.
- Git remote status and diagnostic output now redact the entire query string,
  avoiding credential leaks through vendor-specific parameter names or
  alternate query separators.
- `wayexpand doctor --certify` now reports p50/p95/p99 injector latency from
  20 verified small-text replacements in the isolated KWin harness. The sample
  excludes physical capture and client paint latency and is informational; it
  does not change backend pacing or claim an SLO pass.
- Isolated desktop certification now rejects duplicate or invalid scenario
  records, preventing malformed harness output from overwriting a failure with
  a later pass.
- Source-checkout certification reports whether the tested tree was clean;
  dirty-tree results no longer count as an identified build, and duplicate or
  missing build metadata cannot overwrite or satisfy the identity check.
- Added backend failure-injection coverage proving libei and wlroots key
  sequences stop immediately after a mid-replacement send failure.
- GUI command previews now refresh systemd user-manager availability instead
  of caching the startup result, so a later-started manager cannot leave
  preview execution on the stale unsandboxed path. Once detected, a transient
  socket failure keeps previews on the sandbox route and fails closed.
- Expansion failure traces now label the gate as output admission, avoiding
  the implication that a successful admission always verified focused-client
  identity; route-level focus assurance remains reported separately.
- Privacy-filtered `wayexpand support` summaries now retain the compositor
  protocol-probe statuses, so support diagnostics preserve why an integration
  route is unavailable without including raw daemon or configuration details.
- `wayexpand doctor --json` now includes bounded live protocol-probe results
  for input-method-v2, wlroots virtual keyboard, and the KWin window tracker.
  This separates compositor availability from static backend implementation
  status without requesting portal consent or implying certification.
- Added an opt-in KWin input-method E2E path with a text-input-v3 target and
  simulated key capture for replacement and password-field suppression. The
  current headless KWin setup does not expose input-method-v2, so these checks
  remain conditional and are not counted as certification or CI coverage.
- Certification harness reports now include bounded daemon readiness details
  on unverified startup cases, so archived results explain why a scenario
  could not run without requiring a separate log lookup.
- Daemon status schema 11 publishes a canonical `route_id`; the GUI now
  resolves route diagnostics from that stable ID instead of recombining source
  and injection fields.
- Preserved a current-head private KWin certification run: 12 output, focus,
  reload, restart, and refusal checks passed. The report remains partial because
  keysym fallback, physical keyboard capture, and suspend/resume leave required
  behavior untested; see `docs/evidence/doctor-certify-6551bb4b7.json`.
- Engine construction now reuses parsed app filters, hotkey chords, and undo
  chord from the same validation pass that builds effective triggers, removing
  separate runtime parsing of those validated fields.
- Configuration saves now distinguish a failed parent-directory sync after
  atomic replacement from a pre-commit failure, warning that the new file is
  visible but crash durability is uncertain and should be verified before retry.
- Configuration backups now report when a parent-directory sync fails after
  the complete backup has been created, so an error does not imply the backup
  file is absent.
- Portal-token persistence now identifies a directory-sync failure after token
  replacement as an uncertain durability outcome, rather than implying the
  restoration token was not installed.
- Snippet-pack signing now reports when the signature was replaced but the
  parent directory could not be synced, so callers can distinguish that
  uncertain durability outcome from a failed signature write.
- GUI preference saves use collision-resistant temporary names and sync their
  parent directory; post-replacement sync failures identify that preferences
  were saved with durability still uncertain.
- Configuration backups compare the opened source file's identity and change
  timestamps before and after copying, rejecting a same-size concurrent edit
  instead of preserving a potentially inconsistent backup.
- Snippet-pack signing no longer joins its stdin writer after the signing
  process times out, and bounds the writer completion handshake after exit.
- Preserved a current-build `doctor --certify` report for commit
  `bdf55e97993c`: 12 isolated KWin 6.6.6 output, focus, reload, restart, and
  refusal checks passed using libei keysym fallback. Unicode insertion,
  physical keyboard capture, and suspend/resume remain untested; the report is
  partial and does not certify the active desktop.
- Preserved the current-head `doctor --certify` report for commit
  `3e3ea129d7a5`: 12 isolated KWin 6.6.6 output, focus, reload, restart, and
  refusal checks passed using libei keysym fallback. Unicode insertion,
  physical keyboard capture, and suspend/resume remain untested; the report is
  partial and does not certify the active desktop.
- A timed-out daemon usage-statistics clear now says its outcome is unknown and
  directs the user to inspect statistics before retrying; the queued clear can
  still finish after the caller's response deadline.
- Mandatory Action Broker audit now applies bounded backpressure while the
  queue is full and uses one deadline for queue admission and durable-write
  confirmation; queue exhaustion remains visible as a counted, explicit audit
  failure.
- Mandatory audit now persists an action-start marker before executing a
  command and records the result afterward. If the start marker cannot be
  confirmed, the broker refuses to run the action.
- Certification report unit tests now use explicit build identities, so they
  remain meaningful for source archives without Git metadata; the KWin timeout
  harness now gives its fake CLI and daemon matching identities as required by
  the harness contract.
- Preserved a current-build `doctor --certify` report for commit
  `480206ce7d1f`: 12 required isolated KWin 6.6.6 output, focus, reload,
  restart, and refusal scenarios passed using libei keysym fallback. Unicode,
  physical keyboard capture, and suspend/resume remain untested; this evidence
  is partial and does not claim active-desktop certification.
- Process supervision now exposes child stdout without exposing raw `Child`
  lifecycle methods, preventing callers from reaping a leader before its group
  cleanup and invalidating the PID-reuse safety guarantee. Raw process-group
  killing by caller-supplied PID is no longer exported.
- Pack signing now refuses symlink/non-file signature targets and atomically
  replaces regular signatures with private, synced output.
- Added an Action Broker regression test proving continuous stderr output cannot
  starve the configured child-process deadline.
- The Action Broker now poisons its audit writer if a failed batch cannot be
  rolled back and synced, preventing later retries from reporting success over
  a log with uncertain contents.
- Mandatory Action Broker audit now syncs file creation and rotation directory
  entries before acknowledging persisted events.
- Preserved a current-build `doctor --certify` report for commit `611017a88cec`:
  11 isolated KWin 6.6.6 insertion, focus, reload, restart, and refusal checks
  passed using libei keysym fallback; Unicode insertion, physical keyboard
  capture, and suspend/resume remain untested. The report explicitly remains
  partial and does not claim active-desktop certification.
- `wayexpand new --gui` now bounds form-helper runtime and output, and kills
  the helper's process group on timeout or when a descendant keeps stdout
  open after the GUI exits.
- Preserved a build-identity-checked isolated KWin certification report from
  commit `552f1c1377eb`; all 12 executed insertion, focus, safety, and identity
  checks passed, with keyboard capture, Unicode insertion, and suspend/resume
  still untested.
- Isolated `doctor --certify` now records the commit of the CLI and daemon
  binaries it exercises, and rejects evidence produced by a different build
  than the reporting CLI.
- Process supervision now invalidates and cleans up the process group as part
  of `reap()`, preventing a later drop from signalling a recycled group ID
  when callers omit an explicit cleanup call; a regression test verifies a
  descendant is terminated when `reap()` is called directly.
- Preserved a current-source `doctor --certify` run from commit `2111dba66512`:
  11 isolated KWin insertion/focus checks passed using libei keysym fallback;
  Unicode insertion, physical keyboard capture, and suspend/resume remain
  untested. The artifact explicitly does not claim desktop certification.
- Audit rotation now replaces the previous backup atomically, preserving it if
  moving the active log fails.
- Clipboard worker startup and disconnected-job failures are now visible in
  diagnostics; a failed enqueue is counted and fails closed without waiting for
  the clipboard deadline.
- `doctor --certify` now validates its argument shape without removing user
  arguments during dispatch; CLI regression coverage confirms invalid
  positional arguments stop before the isolated compositor is started.
- Added input-method-v2 fault injection at the atomic replacement flush
  boundary, verifying the delete, commit, and `done` requests are queued before
  an acknowledgement error is returned. Its errors remain non-replayable.
- Preserved the current 12-scenario isolated KWin doctor-certification JSON
  report, including each verified result and its explicit headless-route limits.
- `wayexpand doctor --certify` now reports word-boundary, cursor, multiline,
  command completion, reload, and restart scenarios alongside its insertion
  and focus safety checks; missing scenario evidence keeps the report incomplete.
- The headless GUI screenshot runner now terminates its optional daemon and
  other private-session processes before removing temporary state.
- The daemon soak now enforces configurable peak RSS, descriptor, and thread
  growth limits after warmup, and records baseline, peak, and final counts.
- `wayexpand doctor --certify` now includes in-flight focus-change and target-
  close checks. The partial compatibility report requires these safety
  scenarios to pass before reporting a successful run.
- The GUI now flags a running daemon built from a different commit and explains
  that the user service must be restarted before relying on the editor's newer
  behavior; matching or unidentifiable build identities are kept distinct.
- Focus checkpoints now guard every libei text chunk and synthesized key, and
  every wlroots output key. The backends flush between chunks or key events so
  a focus change cannot send the remaining replacement into another window;
  regression tests cover interruption before the next output event. A daemon
  actor regression verifies partial output is not replayed and the worker
  remains usable after focus is refreshed. The checkpoint API and warning text
  now describe both bounded text chunks and synthetic keystrokes.
- `wayexpand doctor --certify` runs an isolated KWin test session and verifies
  received output from real Wayland test clients, reporting insertion, focus,
  and Unicode outcomes without claiming to certify the active desktop. The
  getting-started guide now explains how to run it and save its JSON report.
- Atomic input-method replacement errors after submission are now reported as
  an unknown application outcome. The daemon refuses automatic replay when a
  compositor may have applied the replacement but its acknowledgement was
  lost, and discards its deferred trigger reservation before the next input.
- Preserved a `doctor --certify --json` run from build `c9d9f3eac46c` on KWin
  6.6.6, including its partial outcomes and explicit keysym-fallback limits.
- Recorded an 11-scenario headless KWin run from `99b4bdc50`; output, focus,
  reload, and restart passed. Physical capture and Unicode remain outside the
  evidence. See `docs/evidence/kwin-headless-99b4bdc50.json`.
- The GUI diagnostics dashboard no longer reports permissions as available when
  environment probes say they are not applicable; granted, required, and
  unreported/not-applicable states are now distinct.
- GUI permission health now follows the validated live daemon route, including
  explicit permission-required and portal-revoked states.
- Backend diagnostics now report a grant only for permission-bearing routes;
  compositor protocol and window-tracker availability no longer imply an OS
  permission grant.
- Isolated desktop certification reports now identify the private session as
  headless KWin instead of KDE Plasma, so saved evidence cannot imply that the
  Plasma desktop shell was exercised.
- Release smoke testing now builds the binary archive, verifies its checksum,
  and checks that runtime binaries and certification helpers are present while
  excluded repository content stays out.
- Certification matrix drivers now reject unknown, duplicate, and unsafe
  keyboard-layout profile names before building per-cell log paths.
- The IBus availability probe now terminates command descendants before
  draining their inherited output pipe, keeping discovery bounded.
- GUI compositor-version probes now read output without blocking, cap retained
  data, enforce their deadline, and terminate descendants that inherit the
  probe pipe.
- Isolated `wayexpand doctor --certify` reports now include the exact
  WayExpand build version, commit, and run timestamp, making saved compatibility
  results traceable to the binary that produced them.
- Scoped KWin protocol-availability documentation to the tested headless
  session; a default-configured private compositor run is not a universal
  capability result for a user's configured virtual keyboard.
- GUI command-preview transient units now grant the same resolved XDG config
  and state paths as installed daemon units, with paths quoted against spaces
  and systemd specifier expansion.
- `doctor --json` now describes an unhealthy readiness or runtime result
  accurately instead of implying the configuration or control socket failed.
- In managed safe mode, snippet-pack imports can no longer replace the
  organization’s required signer list with a caller-supplied `--signers` file.
- Snippet-pack signature hashing now fails on directory enumeration errors and
  hashes non-UTF-8 filenames without lossy-name collisions.
- Compositor certification evidence now requires the exact declared keyboard
  layout profile set, rejecting duplicates and undeclared profiles.
- The GUI’s managed-action picker now bounds broker-policy reads, avoids
  blocking on special files, refreshes at most every two seconds, and shares
  cached action IDs without cloning the whole list on each frame.
- CLI help and the manual now list isolated `doctor --certify` separately and
  document pack operations and the reviewed-revision requirement for executable
  snippets during Git sync.
- The Debian/RPM packaging job frees Debian build outputs and its duplicate
  extracted source before running the RPM workspace tests, reducing peak
  temporary storage use.
- Fixed the wlroots virtual-keyboard output route typing the wrong keys. It
  sent XKB keycodes where the protocol expects evdev codes, so every client
  decoded each key 8 positions off: BackSpace never erased and replacements
  came out as wrong characters or nothing. The generated keymap now starts at
  XKB keycode 9 and keys go out as evdev codes.
- On desktops without KWin, the KWin window tracker's reprobes republished
  "no window" on every retry, and each republish cleared the partly typed
  trigger and discarded pending command results. A focus snapshot that names
  the same target (still no window, or the same exactly identified window
  with a new title) no longer resets the engine; a title-only change still
  updates `title_contains:` filters. Updates without an exact window instance
  still count as focus changes.
- Added a headless Sway end-to-end harness (`scripts/test-sway-e2e.sh`) and a
  CI job for it. It drives the production daemon and wlroots output into real
  Wayland windows in a private Sway, with capture simulated through stdin and
  focus untracked. The KWin and Sway harnesses now share their scenarios in
  `scripts/e2e-lib.sh`, which the certification packages install beside the
  KWin scripts.

- An installed `wayexpand doctor --certify` now tests the certification
  helpers installed beside it. Before, a binary built from a source checkout
  (such as a user install) preferred that checkout's script if it still
  existed, which built and tested a debug build of whatever commit the
  checkout was then at. A harness whose private KWin session times out is now
  reported as a timeout rather than as missing desktop dependencies.
- Force-stopping a form helper's transient unit no longer passes
  `--kill-whom=`, which systemd before 252 rejects; every process of the unit
  is already `systemctl kill`'s default target.
- The clipboard prefetch counted a read that expired before it started as two
  deadline misses.
- A daemon status test now fills every latency profile and the whole failure
  history, so the variable-length status fields are proven to fit the
  client's 8 KiB read limit.

- Git synchronization now writes large index updates through the supervised
  nonblocking stdin pipe, so a stalled Git process or inherited pipe cannot
  strand a writer-thread join beyond the command deadline.
- Added regression coverage for bounded input/output queues: overflow resets
  stale keyboard input, fresh input resumes afterward, and the output actor
  accepts new transactions once queued work drains. The production acceptance
  checklist now links to these exact scenarios.
- GUI latency diagnostics now label matcher and backend injection latency
  explicitly, and accessibility tests cover the keysym-fallback warning and
  the separate percentile rows.
- GUI command-preview warnings now distinguish direct programs run in a
  transient systemd unit with WayExpand's service sandbox from programs run
  locally when no user manager is available.
- Human `wayexpand doctor` output now includes latency percentiles by negotiated
  output mode and replacement-size bucket, making keysym-fallback costs for
  longer expansions visible without changing the configured pacing.
- Cancelling a form helper launched through `systemd-run` now force-stops all
  processes in its unique transient unit after stopping the wrapper, preventing
  late unit starts and GUI descendants in the separate systemd cgroup from
  surviving daemon cancellation or timeout.
- Configuration integrity polling now fingerprints file metadata rather than
  reading the primary file and every fleet layer on the keyboard reactor.
  Full contents are still read and validated by the background loader before
  a reload is promoted, avoiding synchronous disk reads during live input.
  Fleet signatures are captured before a build so a layer edited before the
  reactor applies that build is detected and reloaded instead of being hidden
  by a fresh post-build signature.
- The Action Broker shutdown integration test now keeps its Unix socket in a
  short private runtime path, so Debian package builds with deeply nested
  staging homes do not exceed the platform's socket-path limit.
- The headless KWin E2E runner now rejects a timed-out compositor session even
  when it already wrote passing scenario results, and includes the compositor
  log tail in the failure report. CI covers this timeout-after-results case.
- Human `wayexpand doctor` output now shows the active capture/output route,
  negotiated injection mode, keysym-fallback warning, sensitive-field signal,
  and separate backend-injection versus matcher latency percentiles. It also
  flags a stale or protocol-incompatible daemon with its restart guidance.
- The isolated `wayexpand doctor --certify` report now records the test
  daemon's negotiated insertion mode, backend detail, capture source, and
  sensitive-field signal alongside the observed scenario results.
- `wayexpand doctor --certify` now attempts real UTF-8 insertion in its isolated
  KWin test client when the negotiated libei route offers direct text input.
  The report marks Unicode as passed only after the client receives the exact
  accented and Japanese output; keysym-only routes show it as not tested.
  Human reports now identify the desktop without JSON quoting and use concise
  scenario labels. CI exercises the report contract separately from its
  mandatory E2E scenarios.
- A successful action whose required audit sync fails now returns an explicit
  “completed; verify before retrying” error instead of a generic broker error.
  Existing action failures remain visible, with the separate audit failure in
  broker health and the service journal. A required-audit acknowledgment
  timeout now marks audit health unhealthy as well.
- Headless KWin CI now preserves failure diagnostics and reports the EIS relay
  startup error, so compositor-specific integration failures can be diagnosed
  from the workflow artifact.
- Action Broker shutdown now cancels and reaps in-flight process groups, then
  audits the cancellation, instead of waiting for each action's full timeout.
- Action Broker shutdown bounds its audit-writer join and reports when a
  stalled filesystem sync prevents queued audit events from being flushed.
- Updated the locked Windows clipboard dependency from yanked `clipboard-win`
  5.4.1 to 5.4.3. The workspace suite passes with the new lockfile and
  `cargo audit` no longer reports a yanked package; it reports only the
  already-documented informational zbus 5 unmaintained notices.
- CI now treats yanked locked dependencies as a failing security-audit result,
  preventing a later lockfile update from silently reintroducing one.
- CI now runs the production-daemon KWin/libei output and focused-window E2E
  scenarios in a private headless compositor session on every change. Capture
  remains simulated, so this catches output/focus regressions without claiming
  real-session certification.

- Preserved the 11/11 production-daemon KWin 6.6.6 headless end-to-end run as
  a redacted machine-readable artifact. It records the source commit and
  explicitly marks simulated capture and headless-session limitations; it is
  supporting evidence, not compositor certification.

- Increased the daemon control response limit to 8 KiB so the expanded
  diagnostics status, including privacy-safe failure traces, fits without
  weakening the bounded IPC read. Updated the CLI and daemon status contract
  fixtures to include the new fields and use the shared schema version.

- Added `wayexpand doctor --certify`: it runs the isolated headless KWin
  end-to-end harness and reports observed insertion and focus checks, while
  marking keyboard capture, Unicode insertion, suspend/resume, and production
  certification as unverified. Release, user, Debian, RPM, and Arch packages
  now include its small test helpers. The harness runs correctly from outside
  the checkout with a relative `CARGO_TARGET_DIR`, and restricts permissions
  only on its temporary work directory. It uses a private session and does
  not alter the active desktop. See `docs/CERTIFICATION.md`.
- Certification reports now distinguish a timed-out/incomplete harness from a
  scenario failure, and reject a successful partial result if the harness
  exits unsuccessfully during teardown or evidence collection.
- Daemon soak cleanup now terminates every process carrying its private runtime
  environment, including an orphaned daemon after a control-check failure. Soak
  evidence no longer records the host's potentially sensitive hostname.
- Daemon soak resource samples now verify and record the actual daemon PID and
  executable; this prevents a background shell wrapper from being mistaken for
  the process whose memory, threads, descriptors, and CPU are measured.
- Compositor-certification runner preflight failures now write the missing
  token permission or runner labels to the GitHub Actions job summary; the
  workflow passes actionlint's embedded shell analysis.

- Diagnostics now show the active capture and injection routes, detected
  compositor/version, route permission health, and rolling average injection
  latency. They also report sensitive-field capability alongside the explicit
  compositor-certification state. The GUI includes a bounded, session-local
  expansion failure trace with lifecycle stages and no trigger, inserted
  text, clipboard data, or raw keystrokes. The daemon status contract is now
  schema 10.
- The snippet editor's matcher explanation and trigger suggestions now sit
  alongside a form test playground with editable field values, rendered
  output, and cursor-position preview. Form values remain in the editor
  session. New optional packs provide parameterized Linux operations,
  Kubernetes, container, developer, and support-reply snippets; see
  `docs/PACKS.md`.

- Clipboard template reads now share one bounded worker and a single 150 ms
  deadline; a timed-out prefetch returns unavailable instead of starting a
  concurrent fallback read. Worker, in-flight, failure, deadline, and duration
  metrics are included in daemon status (schema 9).
- Usage statistics now treat only a missing file as an empty history. Malformed,
  oversized, symlinked, or unreadable files are reported and preserved, and
  background merges refuse to replace them until explicitly cleared.
- GUI duplicate-trigger feedback now uses an indexed trigger/alias lookup
  rather than scanning the full library on each frame; full configuration
  validation remains mandatory before save. Added scale benchmarks for live
  feedback and the asynchronous save pipeline from 100 to 10,000 snippets.
- Headless KWin end-to-end harness: `scripts/test-kwin-e2e.sh` runs eleven
  scenarios against the production daemon, libei output, and KWin window
  tracker in a private `kwin_wayland --virtual` session, with text checked
  in real Wayland windows. They cover expansion, word boundaries, cursor
  placement, multi-line text, an untypeable character being refused,
  `app_filter` by focus, focus changes and window closes during an
  expansion, config reload, and daemon restart. The helpers live in the new,
  never-packaged `wayexpand-e2e` crate. Capture is simulated, so results are
  not compositor certification; see `docs/INTEGRATION_TESTING.md`.
- Fixed: with `XDG_CONFIG_HOME` set, the daemon (in its default fleet mode)
  and `validate --fleet` loaded user snippet layers from
  `~/.config/wayexpand/snippets.d`, while the configuration file and
  `wayexpand sync` used `$XDG_CONFIG_HOME/wayexpand/`. Layers kept in sync
  were never loaded, and layers under `~/.config` were loaded but not
  synchronized. The user layer is now the `snippets.d` next to the default
  configuration.
- Fixed: `wayexpand-daemon CONFIG` failed with "multiple configuration paths
  supplied" when `WAYEXPAND_CONFIG` was set. A path argument now overrides the
  variable, as it does for the CLI.
- A hotkey of only modifiers (for example `Ctrl+Shift`) now reports that it
  needs a key, instead of "key chord is empty".
- Fixed: `{{local_date}}`, `{{local_time}}`, `{{local_datetime}}` and
  local date formats kept the time zone the daemon started with. glibc's
  `localtime_r` reads the zone only once per process, so after the system
  zone changed (travel, `timedatectl set-timezone`) expansions used the old
  offset until a restart. The zone is now re-read when it changes.
- Fixed: `{{hostname}}` was read once from `/etc/hostname`. It stayed stale
  after a rename until the daemon restarted, and was empty when the name was
  set by DHCP or transiently. It now uses the kernel's current host name.
- Sync status and diagnostics now also redact signature query parameters
  (`sig=`, `X-Amz-Signature=`) in remote URLs.
- Fixed: editing a large replacement in `wayexpand-ui` froze it. Keeping
  the caret visible re-measured the text for every character it skipped,
  which is quadratic in the length: 50,000 characters took 5.7 seconds per
  keystroke in a debug build. It now measures only what fits on the line.
- `wayexpand stats` says "1 day" and "1 expansion" instead of "1 days" and
  "1 expansions".
- Fixed (review of the latest changes):
  - `wayexpand upgrade-status`, certification, and `doctor --json` treated
    two builds without Git metadata as the same build, since both report
    their commit as `unknown`. After a distribution-package upgrade, a stale
    daemon therefore showed as current. An unknown commit now never counts
    as a match, and `upgrade-status` reports the new `unverified` status.
    Its text output no longer prints the status with JSON quotes.
  - The Espanso importer failed the whole import when an option it ignores
    contained integer map keys or `.nan`/`.inf`, both of which the previous
    YAML parser accepted. Ignored option values are now skipped unparsed.
    Alias-expansion bombs are still rejected, and a test now covers them.
  - `fuzz/Cargo.lock` still pinned `serde_yaml` and `unsafe-libyaml`.
- Fixed: `wayexpand sync` could commit and push in the wrong repository.
  `git -C` does not override repository variables such as `GIT_DIR`,
  `GIT_WORK_TREE` and `GIT_INDEX_FILE`, and git exports them while it runs
  hooks. A sync started from a hook, or from a shell with `GIT_DIR` set,
  therefore acted on that other repository. Sync now removes git's
  repository-local variables before running git.
- The serialized output worker's acknowledgement deadline now counts every
  keystroke a transaction sends, including the cursor step back over a
  reinserted delimiter.
- A new test pins a focus-safety invariant: while a transaction types, the
  daemon applies no focus change, so a queued transaction cannot pass its
  focus check in a window that gained focus meanwhile.
- Replaced the deprecated `unsafe-libyaml` Espanso importer dependency with
  the safe Rust `serde-saphyr` parser, preserving the bounded import path.
- Daemon and Action Broker processes now establish a private umask before
  creating threads; socket creation no longer changes a process-wide umask
  while workers are running.
- GUI undo restoration now uses stable-ID maps instead of repeated vector
  searches, keeping large-library undo operations linear.
- GUI import merging now indexes existing IDs and effective triggers, avoiding
  repeated full-library scans when importing large snippet sets.
- Upgrade notes:
  - `wayexpand-evdev.service` now starts only when the consent marker
    `~/.config/wayexpand/evdev-sensitive-fields-ack` exists, so installing
    or enabling the package cannot silently turn on raw keyboard capture.
    Existing evdev users must create it after reading
    `docs/BACKENDS_SENSITIVE_FIELDS.md`; until then the unit is skipped.
    `wayexpand doctor` reports an enabled but inert evdev unit, and
    `wayexpand setup --backend evdev` and `install-release.sh --enable
    --service=wayexpand-evdev.service` refuse with instructions instead of
    reporting a service that never runs.
  - `wayexpand sync` refuses a library that contains command snippets or
    hotkeys. Pass `--allow-executable`; content pulled from the remote
    additionally needs `--approved-revision` with the full reviewed commit.
- Fixed: a GUI save queued while another was in flight lost an edit to a
  snippet that was no longer in the saved configuration, even though the
  newer local edit is meant to win.
- Fixed: the release ancestry check compared each release tag with itself,
  so it could never fail. It now requires descent from the previous
  release tag, and the release job fetches full history for it.
- Writing a file with `wayexpand new` no longer replaces a file created
  concurrently, and the file is private (0600). The broker client rejects
  oversized frames before buffering them.

- Terminal UI (`wayexpand-ui`) polish:
  - Fixed: rows no longer drift right ("staircase") and multi-line
    previews no longer scramble the screen. The UI drew each line ending in
    a bare newline, which in raw mode moves down without returning to the
    first column. Each frame now paints every row in place at full width,
    with no screen clear between frames.
  - The list scrolls to keep the selection on screen, and long text is cut
    with `…` instead of wrapping.
  - The selected snippet's details (status, matching, tags, category,
    apps, command, file) and its full rendered preview sit beside the list
    on wide terminals and below it on narrow ones.
  - A header shows the file and whether the daemon is running or paused.
    Messages are colored by outcome. The bottom line lists the keys that
    fit, and `?` lists every key.
  - New keys: `PgUp`/`PgDn`, `Home`/`End` (`g`/`G`), and caret editing in
    prompts. `Esc` clears an active search before it quits.
  - `NO_COLOR` turns colors off.
- Documentation and presentation:
  - The README is shorter and leads with what WayExpand does. It states
    each compatibility caveat once, and adds a section on file templates
    (`wayexpand new`). The German README gains the same section.
  - The README screenshots show the current GUI.
  - The planning documents moved out of the repository root:
    `PROFESSIONAL_ROADMAP.md` is now `docs/ROADMAP.md`,
    `RELEASE_PROMOTION_GUIDE.md` is now `docs/RELEASE_PROMOTION.md`, and
    the Claude Code notes are now `.claude/CLAUDE.md`.
  - The bundled example `:sig` signs as "Your Name".
  - `scripts/make-social-preview.sh` builds a GitHub social preview image.
    `scripts/gui-screenshot.sh` gains a `preview` view and options for the
    color pack and a sandboxed daemon.
- Fixed: the Ubuntu package's test run failed on Launchpad builders. The
  sync tests need `git`, and the input-method Compose tests need an XKB
  Compose table, so both are now test-only build dependencies and the tests
  run under `LC_ALL=C.UTF-8`. The command output-limit test made its output
  with `python3`, which builders lack, so it timed out instead; it now uses
  `head` and `tr`.
- Fixed: the snippet list kept widening until it filled the window. The
  search row sized its field from a guessed button width; with the
  editor's button padding the row was wider than the panel, so the
  resizable panel grew to fit it on every frame (about 2 px a frame, and
  17 px a frame while a search term showed the clear button). The field
  now takes exactly the width left after the buttons.
- GUI polish:
  - Search moved from the crowded header, where it shrank to "Se…", to the
    top of the snippet list it filters.
  - The replacement editor now sits right below the trigger, with the
    template variable buttons under it, instead of below every other field.
  - Labels, triggers and typed text use each color pack's own main text
    color; egui's dim baseline had made labels fainter than the hints
    beneath them.
  - Open dialogs dim the window behind them.
  - The Category picker lines up with its text field.
  - The two first-run cards share one width.
  - The Matcher preview caption no longer runs off the edge (the full
    explanation is on hover).
  - "Production readiness" in diagnostics no longer draws its value over
    its label.
  - The form-snippet note in the preview is translated.
- `scripts/gui-screenshot.sh` renders the GUI in a private headless
  compositor for checking its look.
- The editor's Template variables section groups its buttons (Date and
  time, Unique and random, Fill in when expanding, Text and system) and
  adds the new formatted date and time, UUID, random, field, choice and
  literal-brace markers, each with a hover description of what it does and
  how to change it.
- New template variables. `{{date:FORMAT}}` formats any clock variable, with
  or without an offset, using strftime codes with English names (for example
  `{{local_date+1w:%a %b %-d}}`). `{{uuid}}` gives a new version-4 UUID and
  `{{uuid:NAME}}` repeats one value wherever that name appears in the same
  expansion. `{{random:hex:16}}` and the `digits`, `lower`, `alpha`,
  `alnum` and `password` kinds draw from the system's cryptographic random
  source; `{{random:A|B|C}}` picks one option. A malformed format or kind is
  a configuration error.
- "Use current app" in the snippet editor no longer always adds WayExpand
  itself. It took the first window a new KWin tracker reported, which is
  the editor where the button was clicked. It now waits up to 15 seconds
  for you to click the target app's window, skipping WayExpand's own
  windows and the desktop.
- The KWin window tracker no longer drops and reloads its script every
  time KWin is slow to answer. Under memory pressure (out-of-memory kills)
  KWin stalls for seconds, and each 1-second health-check timeout caused a
  disconnect, a script reload and lost focus state, which then timed out
  again. Unanswered checks are now tolerated for 10 seconds; a definite
  "script not loaded" answer still reconnects at once.
- Command snippets and hotkey actions no longer stay disabled after one
  failed worker restart. A reload started the new engine's command threads
  while the old ones still ran, which could exceed the unit's
  `TasksMax=32`. When that happened, every later reload kept commands off
  until the daemon restarted. The old workers now stop first, a failed
  start is retried every 30 seconds and on the next reload, and the
  enforced command policy is applied separately from that state.
- `wayexpand explain` now checks whether the output route can type the
  replacement. It had said "would expand" for a snippet that libei's
  keysym fallback refuses, such as one containing a pasted no-break space,
  which can only be typed as ASCII. The explanation names an invisible or
  look-alike character (no-break space, zero-width space, curly quote) and
  its position; other characters are not revealed. Status gains
  `output_unsupported_total` and `output_last_unsupported` (`unicode`,
  `too-long`, `cursor`), because these refusals were not counted anywhere.
- File templates: `wayexpand new` fills in a snippet's fields and writes the
  result to a file, so Dockerfiles, Ansible playbooks, Compose files and
  Kubernetes manifests no longer have to be typed into an editor (which
  re-indents YAML). Values come from `--set NAME=VALUE`, terminal prompts or
  the form window (`--gui`), and an existing file is replaced only with
  `--force`. A snippet's new `output_file` setting (also in the editor as
  "Write to file") names the file. Twelve starter templates ship built in;
  `wayexpand new` lists them and `--show NAME` prints one to copy.
- Snippets can contain literal `{{` and `}}`, written `{{{{` and `}}}}`, so
  Jinja, Go template and GitHub Actions syntax no longer fails validation as
  an unknown variable. `{{choice:name=A|B}}` gives a drop-down a label, which
  `--set name=...` also uses.
- The Ubuntu PPA builds again. Every Launchpad build since September had
  failed because the daily recipe built plain `main`, which has no vendored
  crates. The Sync Launchpad workflow now republishes the
  `launchpad-vendored` branch on every push to `main`, and that branch now
  includes `debian/`, which `git archive` had been leaving out. The package
  tests also get a private `HOME`, because sbuild's `/sbuild-nonexistent`
  failed the action broker's tests. The recipe must point at
  `launchpad-vendored` (see docs/PACKAGING.md).
- A configuration reload no longer pauses typing. The new configuration
  was read, validated and turned into a matcher on the daemon's event
  loop, which at the 10,000-snippet limit held keystrokes, stop and status
  for about half a second; it is now built on a worker thread while the
  running configuration keeps expanding, and swapped in when ready (about
  5 ms on the loop to start it and 6 ms to swap it at that size). Pause,
  password-field and window state are carried over as of the swap, and a
  change made during a build is built after it.
- The daemon status (and `wayexpand status --json`) reports reliability
  counters and memory use: `output_reconnect_total`,
  `input_reconnect_total`, `input_overflow_total` (evdev input dropped
  because its queue filled), `control_rejected_total` (control requests
  answered busy), and `memory_rss_kib` / `memory_high_water_kib`. The
  fields are additive; the status schema stays 8.
- New benchmarks cover worst-case Unicode buffers (a 4,096-scalar single
  grapheme cluster, zalgo text, ZWJ emoji, regional indicators, Hangul
  jamo) and a full reload (parse, validate, build) at the 10,000-snippet
  limit.
- `wayexpand sync` handles large libraries. Git listings (the tree check,
  the outgoing-history check, staged paths and `sync status`) were read as
  one block capped at 128 KiB, so a library of a few hundred long-named
  `snippets.d` files failed to sync although it was valid. Listings are now
  checked entry by entry, bounded by the configuration model (at most
  10,002 library files, 4 KiB per entry), and the commit takes its paths
  on stdin instead of the argument list.
- A change the GUI could not save is kept instead of dropped. A failed
  write, a configuration lock that stayed busy, or a reload that failed
  after a save conflict used to discard the pending change (settings,
  imports, deletions and toggles are not kept in the editor). The status
  bar now offers Retry save and Discard change; a retry is merged onto the
  current configuration and reports, rather than overwrites, anything that
  was also changed elsewhere, and closing the window warns once first.
- A control-socket request must arrive in full within 2 seconds. The
  timeout applied to each read, so a client sending one byte at a time
  without a newline could hold one of the four control workers
  indefinitely; an oversized request is also refused as soon as it passes
  the 1 KiB limit instead of being read to its end.
- The libei output no longer lets a stream of server events stall typing.
  Server updates are applied before anything is typed, without a limit on
  how many; a bounded batch (512 events, 50 ms) is now applied per attempt,
  and an expansion is refused rather than typed while more are still
  queued.
- A signal no longer cuts a libei wait short. An interrupted poll was
  reported as the deadline expiring, failing the EIS handshake early; it
  now waits out the time that is left.
- The GUI no longer reports a save conflict when the configuration file
  was changed elsewhere to exactly the edit being saved.
- A libei portal session that fails or times out after it was created is
  closed instead of being left open on the shared D-Bus connection.
- The daemon's control socket kept accepting requests after a failed
  accept. One client resetting its connection before it was accepted, or a
  moment without free file descriptors, ended the listener and left
  `status`, `stop` and inserts unanswered until restart. The Action Broker
  no longer spins on accept when out of descriptors.
- A signal arriving during a poll no longer looks like a lost device or
  connection. evdev reopened every keyboard and reset key state, the
  input-method source and the libei output reconnected, and connect-time
  Wayland roundtrips failed, all on EINTR; an interrupted poll now counts
  as "nothing ready yet".
- Backspacing into an expanded replacement could make a word-boundary
  trigger typed before the expansion match again and erase text the user
  had typed (found by the matcher fuzzer). The matcher kept the text that
  preceded a consumed trigger although the replacement now sits between it
  and the cursor; it now drops that context and treats what precedes the
  cursor as unknown, so a word-boundary trigger typed directly against a
  replacement (`signaturebtw`) no longer expands either.
- Reconnecting no longer stalls the daemon. Output and input-method key
  pass-through reconnects (which can wait up to 30 seconds on the portal)
  run on a worker thread, and retry backoff waits on the reactor's waker
  instead of sleeping, so stop, reload, status, and inserts are handled
  throughout.
- The libei output route can reconnect inside a running daemon. Every
  reconnect through the RemoteDesktop portal used to stall for 30 seconds
  and end the daemon: ashpd caches one D-Bus connection per process, and
  its reader ran on a per-session Tokio runtime that closing the first
  session shut down. Portal sessions now share a runtime that lives as long
  as the process, and a session is closed on every exit path.
- The 250-character limit on replacements typed key by key (the libei
  keysym fallback used with xdg-desktop-portal-kde) is now the
  `[settings] keystroke_max_chars` setting (1–5000, default 250), also under
  Settings > Engine in the GUI. The refusal message names the setting.
  Typing takes about 12 ms per character.
- First-run configuration setup creates every missing directory (including
  a missing `~/.config`) with mode 0700. Under Ubuntu's default 0002 user
  umask it created group-writable ancestors and then refused to load the
  configuration it had just written as insecure. The insecure-parent error
  now also says how to fix it.
- The README and Packaging guide point to the experimental prebuilt
  packages, and the German README no longer tells users to install from the
  PPA, which publishes no WayExpand binaries.
- GNOME certification now runs on the IBus route and is optional, like Sway
  and Hyprland; KDE on input-method-v2 is the only production-required
  certification. GNOME's compositor does not offer input-method-v2, so the
  previous required GNOME job could never pass and would have blocked every
  release. IBus evidence can certify GNOME (only GNOME); certified evidence
  records `certification_limitations`: verified but non-atomic replacement,
  no application filters without a window tracker, and no external IME
  composition.
- The Action Broker re-validates an action's program immediately before
  each launch (owner, permissions, parent directories, and that the path
  still resolves to the validated file) instead of only when the policy
  loads, so a change made after loading is refused rather than executed.
- `wayexpand sync` no longer treats a failed remote query (authentication,
  DNS, connectivity) as "the remote has no branch", which skipped fetching
  and verifying the remote before pushing; it reports the redacted Git error.
- Release tarball checks could pass while an archive contained `.git`:
  `grep -q` closed the pipe, `tar` died of SIGPIPE, and `pipefail` turned
  the match into a non-match. Archives are now listed to a file and checked
  there, and the pattern also matches a bare `.git` entry.
- Compositor certification requires online runners only for
  production-required compositors. Optional ones (Sway, Hyprland) run when
  their runner is online instead of failing the preflight, or leaving a job
  queued with no runner and holding a release behind it.
- A running keystroke stream (the libei keysym fallback types one character
  every 12 ms) now stops before the next character when the window tracker
  reports a focus change, or when the daemon abandons the transaction after
  its deadline; cursor keys after the text are checked the same way. The
  result is reported as uncertain and is never retried. Previously the
  checks ran only before typing began, so later characters could reach a
  newly focused window or continue after a reported timeout.
- The core `TextInjector` implementation for `Box` now forwards `admit`,
  `set_output_checkpoint`, and `shutdown` instead of silently using their
  defaults.
- The release installer names each install by version and payload hash and
  reuses an existing directory only when its content matches, so a
  corrected archive with the same version no longer keeps the old binaries.
- GUI saves no longer lose or revert changes: a change queued behind a save
  in flight is replayed onto it by snippet ID (previously it was written
  from a stale snapshot and reverted the earlier save, and a third queued
  change replaced the second). After a revision conflict the change is kept,
  the disk version is reloaded, and the change is merged when it touches
  other snippets; when the same snippet changed on both sides, the external
  version is loaded, the editor keeps the user's draft, and the status says
  it was not saved. A busy configuration lock is retried instead of
  dropping the change.
- The experimental build workflow now builds only the branch or tag it is
  dispatched on, and release runs must name a `vX.Y.Z` tag of this
  repository before any job checks code out. A free-form ref could name a
  fork's pull-request commit and run it with the workflows' cache, release,
  secret, and attestation privileges (CodeQL alert 11).
- The daemon no longer starts one Tokio worker per CPU for D-Bus: zbus's
  blocking API (used by the KWin tracker) built a CPU-sized runtime, which
  took a 16-core KDE session to 31 of the units' 32 allowed tasks and would
  exceed the limit on larger machines. The Action Broker likewise sizes its
  runtime and blocking pool to its unit instead of the CPU count.
- Daemon shutdown no longer hangs when the control socket file has been
  removed (for example by a runtime-directory cleanup); the listener is
  woken through its own socket rather than by connecting to the path.
- **Insertion guarantees.** Keystroke routes (evdev capture with libei or
  wlroots output) no longer erase text they cannot verify unless the user
  opts in with the new `[settings] compatibility_mode`: `tracked-focus`
  (erase only while the KDE window tracker confirms the trigger's exact
  window, checked immediately before typing) or `untracked-focus` (also
  without a tracker). A focus change between matching and typing, or a
  tracker that stops, refuses the expansion in every mode. Refusals happen
  before the first keystroke, are never retried, and are counted.
  Curated packs cannot grant this consent. **Upgrade note:** evdev users must
  set `compatibility_mode` (or use Settings > Engine in the GUI); until then
  `doctor` reports insertion as blocked and typed expansions are refused.
  Verified routes (input-method-v2, IBus) are unchanged.
- Daemon status schema 8 adds `insertion_assurance`
  (`verified`/`compatibility`/`blocked`/`unavailable`), `compatibility_mode`,
  `focus_assurance`, `output_refused_total`, and `output_last_refusal`.
  `doctor` explains the active guarantee and flags a blocked route; the GUI
  toolbar, diagnostics, and Engine settings and the TUI header show whether
  insertion is verified or in compatibility mode, along with refused and
  uncertain expansions. The CLI status contract fixtures now also cover the
  schema 7 `output_*` fields they had missed.
- Added a manually triggered experimental build channel: uncertified x86_64
  and aarch64 archives plus `.deb` and `.rpm` packages from the dispatched branch or tag, with
  checksums and build provenance attestations. Artifacts are labeled with
  their commit and versioned so the next certified release upgrades them;
  publishing a GitHub prerelease is opt-in and never marked latest. Certified
  releases keep the compositor certification gate.
- Added `{{local_date}}`, `{{local_time}}`, and `{{local_datetime}}` (with UTC
  offset), which render in the system time zone and accept the same `+3d`-style
  offsets. `{{date}}`, `{{time}}`, and `{{datetime}}` remain UTC.
- Snippets using a backward date offset such as `{{date-1d}}` no longer fail
  validation; validation rendered templates at the Unix epoch, where the
  offset underflowed.
- The Ansible and Puppet fleet guides no longer restart every account's user
  service on snippet changes (running daemons reload fleet snippets on their
  own). They validate the merged configuration as each listed desktop user,
  restart only after a policy change and only where logind reports a running
  user manager, and deploy `policy.toml` as `0644`; the previous `0600`
  example made the policy unreadable to user services, which then refused
  to start. The self-restarting `:restart-daemon` example snippet is removed.
- An input event that exceeds the per-event expansion budget now treats its
  skipped text as unknown context, so a word-boundary trigger typed next no
  longer matches as if it began the input.
- Per-keystroke matching on long buffers is faster: an NFC quick check
  replaces full-buffer normalization, non-NFC text normalizes only the
  trailing graphemes the longest trigger can use, and Backspace after ASCII
  no longer segments the whole buffer (a full 4096-character buffer drops
  from about 160 µs to 7 µs per keystroke and Backspace).
- `wayexpand backup` now syncs the backup and its directory to disk, verifies
  the copied length, and removes an incomplete backup instead of reporting
  success.
- The snippet picker selects its visible results with a partial sort instead
  of sorting every match on each query change.
- The Indonesian GUI locale is now translated. It previously shared the
  English text for every string, so selecting Bahasa Indonesia showed
  English; a test now rejects shared English/Indonesian string arms.
- On the evdev + libei route, output transactions run on the output worker
  as pending reactor state instead of blocking the reactor. Stop, status,
  and `explain` stay responsive during slow or wedged output; input, focus,
  pause, reload, and further output still wait for the outcome, so ordering
  and undo bookkeeping are unchanged.
- GUI command previews run in a transient systemd user unit with the
  daemon's sandbox directives and minimal environment, so a preview fails
  where the real expansion would. Without a systemd user manager they run
  directly, as before. A test keeps the directives identical to the units.
- Documented that the units' filesystem directives (`ProtectHome=`,
  `ProtectSystem=`, `PrivateTmp=`, `ReadWritePaths=`) are silently skipped
  on hosts that restrict unprivileged user namespaces.
- Daemon status (schema 7) reports output-route health: `output_health`
  (`ok`, `recovering`, `stalled`), a count of transactions with an unknown
  outcome, and the number and age of retired output workers that block
  reconnection. `wayexpand doctor` shows them with restart guidance and
  treats a stalled route as unhealthy.
- `wayexpand insert --verified <trigger>` binds an insert to the window
  focused when the command runs and fails instead of falling back when that
  window cannot be identified exactly. The new organization policy
  `require_verified_insert_target` (safe mode) refuses unverified inserts.
- Git sync no longer accepts outgoing history whose file names contain
  newlines; such a name could pass the library-path check as two allowed
  paths and publish a file that was later deleted.
- Conditional config saves no longer fail with a spurious "busy" error when
  another tool has written legacy (ID-less) snippets back; this is now
  reported as a revision conflict.
- A legacy configuration that WayExpand cannot write (for example a
  root-managed file) now loads with snippet IDs assigned in memory instead
  of failing while trying to persist the migration.
- Espanso imports now support strict semantic filtering and JSON migration
  reports, so entries with unmapped behavior can be discarded before activation.
- Fixed Debian, RPM, and Arch packages pointing their user units at the
  user-installer path `~/.local/lib/wayexpand/current/bin`; packaged units are
  rewritten to `/usr/bin` again.
- Fixed daemon shutdown waiting out the full usage-writer deadline and
  skipping the final usage flush: the control server's clear handle kept the
  writer channel open, so the writer now receives an explicit shutdown request.
- `wayexpand stats --clear` now falls back to a locked local clear when the
  running daemon predates `stats-clear`, instead of reporting success without
  clearing; statistics discarded by a clear are no longer counted as queue
  rejections.
- Git sync diagnostics no longer panic while redacting URLs quoted with
  multi-byte characters (for example `»…«` in localized Git messages).
- The release installer now rolls back the `current` pointer on failure or
  interruption, matching the source installer; both installers remove partial
  staging directories and keep only the active and previous version payloads.
- Window-focus updates now use a bounded latest-snapshot channel, coalescing
  obsolete focus events during bursts while preserving unknown-focus and
  disconnect states instead of allowing an unbounded event backlog.
- Usage-stat clears and daemon flushes now share a bounded interprocess lock,
  preventing a concurrent flush from resurrecting cleared history; temporary
  stats files are created exclusively without following symlinks. When the
  daemon is running, clears are serialized through its writer and discard
  pre-clear queued counters without blocking input processing; a failed file
  clear retains both writer- and reactor-buffered counters for a later retry.
- Added `wayexpand support-bundle`, an allowlisted diagnostic summary that
  excludes configuration paths, snippet contents, credentials, and raw errors;
  optional output files are private and non-overwriting, while diagnostic
  subprocesses have bounded output and teardown.
- User installer version directories now use the built binary's full version
  identity plus a hash of the staged payload, so installs from newer commits or
  changed local assets cannot silently reuse stale files.
- Systemd unit CI now creates dummy executables at the versioned installer's
  active `current/bin` path, keeping service validation aligned with installs.
- GUI command previews now distinguish local direct execution (outside both
  service sandboxes and broker audit) from named actions executed through the
  broker, and clarify that broker auditing is optional and health-dependent.
- Managed-action previews no longer apply the direct executable absolute-path
  policy to their empty GUI-side program field; named-action policy remains
  enforced by the broker, while organization command-disable policy still
  blocks both modes.
- User installers now stage all six executables under a versioned library
  directory and atomically switch the `current` pointer; enabled upgrades
  preflight systemd availability, verify service activity, and restore the
  prior pointer if reload, enablement, or startup fails.
- Installer `--enable`/`--service` validation now runs before build or file
  changes, and both installers reject incomplete service selections early.
- Secure config saves now retain no-symlink directory traversal when `openat2`
  is unavailable or blocked, using descriptor-relative `openat` with
  `O_NOFOLLOW` rather than an unsafe path-based fallback.
- Git synchronization now tracks the configured primary filename, rejects a
  symlinked primary config, repairs that file's permissions after remote
  updates, and verifies outgoing tree modes as well as paths.
- Usage-stat persistence now runs on a dedicated bounded-queue worker rather
  than the input reactor, with failure/drop counters and maximum flush duration
  exposed in daemon status.
- Redacted credentials in Git synchronization status and diagnostics, and use
  the configured `origin` name for fetch/push operations instead of passing
  credential-bearing URLs through those commands.
- Generated user-service systemd drop-ins from the installer's resolved XDG
  paths so daemon token access, sandbox write permissions, and broker policy
  configuration stay aligned for custom configuration and state directories.
- Added regression coverage for atomic, private Action Broker health-file publication.
- Prevented GUI Git-sync timeouts from hanging on blocking output-reader joins.
- Installer upgrades now validate existing libraries before replacing installed files.
- Bounded pack-signature subprocess input and output teardown after timeout or inherited pipes.
- Bounded GUI setup subprocess teardown and removed its PID-reuse process-group race.
- Guided setup now fails closed if its input-method route catalog is inconsistent.
- Control-socket teardown now wakes and joins its listener thread instead of
  leaving an accept loop alive after the server is dropped.
- Window-tracker teardown now joins its reconnect supervisor instead of
  leaving a background tracker thread detached.
- Fleet reloads now verify that all layer files remain stable across the merge,
  preventing a mixed snippet snapshot from becoming active during an edit.
- Form-helper failures now stop their transient systemd unit, including
  inherited-pipe and malformed-output paths, preventing orphaned GUI helpers.
- Git synchronization now serializes the complete repository transaction,
  preventing concurrent callers from interleaving fetch, rebase, and rollback.
- Git sync lock acquisition now rejects symlinks, special files, foreign
  owners, and hard-linked targets before locking or changing permissions.
- Action Broker audit files are opened without following symlinks and must be
  private, user-owned regular files with a single hard link.
- User installation now restores the previous active version (or removes the
  first-install pointer) when a filesystem error or handled termination signal
  interrupts setup after the atomic version switch.
- Runtime diagnostics now distinguish a connected window tracker from an exact
  focused-window identity, preventing false app-filter readiness reports.
- Daemon startup now preserves an existing control socket when its ownership
  check fails for a non-stale error, instead of unlinking a potentially active
  endpoint.
- Synchronization and CLI validation now merge the portable base config with
  `snippets.d`, catching duplicate triggers and hotkeys before daemon reload.
- Daemon fleet composition now applies the same stable-ID update semantics when
  layering fleet snippets over the primary configuration.
- Fleet status statistics now count the primary configuration file even when it
  contains only settings, keeping loaded-file diagnostics accurate.
- Preserved the latest hosted engine-sequence fuzz input as a stable regression
  case so future engine changes replay the reported state sequence.
- Added concurrent Action Broker startup coverage to ensure only one process can
  own a socket and failed starters cannot replace the active endpoint.

- **Policy-safe GUI command previews:** explicit command previews now honor the
  effective organization policy before spawning a local program, preventing
  managed `safe_mode` deployments from bypassing command restrictions.
- **Release certification secret forwarding:** release builds now inherit the
  configured compositor-runner token when calling the reusable certification
  workflow, so tag releases can reach the runner-capacity preflight.
- **Bounded Launchpad synchronization:** the mirror job now has a workflow-level
  timeout in addition to its bounded SSH and push operations.
- **Fail-closed manual uninstall:** uninstall now detects running WayExpand
  processes even when the user systemd bus is unavailable, preventing active
  input capture or injection from surviving removal.
- **Source-independent evdev cleanup:** revoking raw-input permissions no
  longer requires the original source archive or package rule files to exist.
- **Crash-safe evdev state:** permission ownership state is now written to a
  temporary file and atomically renamed, preventing truncated cleanup records.
- **Immediate evdev revocation:** uninstall now triggers existing input devices
  after removing udev rules, so active-seat ACLs are reevaluated immediately.
- **Non-duplicating audit retries:** failed Action Broker audit batches now
  roll back partial appends before retrying, preserving one record per action.
- **Bounded audit shutdown:** broker teardown no longer blocks waiting for a
  flush sentinel when the audit queue is full; queued events still drain after
  the sender closes.
- **Private audit-file creation:** the broker requests mode `0600` while
  creating audit files, closing the permissive-umask exposure window.
- **Exclusive broker health publication:** health snapshots now use exclusive
  temporary files, preventing same-UID symlink races during atomic updates.
- **Reliable IBus setup probe:** the registry probe reads `ibus list-engine`
  output to EOF after the helper exits, so the engine line is not missed.
- **Broker responsiveness with mandatory audit:** waiting for a required audit
  event's fsync no longer blocks an async runtime worker.
- **Cheaper latency diagnostics:** status is rebuilt on every key event, so
  latency percentiles now refresh at most once a second instead of re-sorting
  the sample window each time; counts stay live. The GUI shows "no samples"
  for an empty window and recognizes the Fcitx5 direct-commit output mode.
- **Consistent snippet-layer validation:** the daemon no longer re-validates
  `snippets.d` outside fleet mode (where it never loads those files), and
  `wayexpand validate` follows layer symlinks like the fleet loader, so
  stow-style setups load again. `wayexpand sync` still requires plain files,
  and now fails closed if git's output did not complete.
- **Bounded busy-request drain:** the control socket's overload path discards
  at most 16 KiB of an unread request, so a client that keeps writing cannot
  hold the accept loop.
- **Rejected expansions no longer stop the evdev output worker:** a refusal such
  as a Fcitx5 password-field or trigger-mismatch response (or unrepresentable
  keysym text) now drops only that expansion. Previously it stopped the
  serialized output worker and the daemon exited with "output backend failed
  permanently". Fcitx5 bridge transport failures are now retryable, so the
  route reconnects and re-probes the bridge.
- **Safer Launchpad synchronization:** sync runs are serialized, and version-tag
  checkouts can no longer overwrite the Launchpad `main` branch.
- Launchpad vendored-branch publication now uses an explicit remote lease and
  refuses to overwrite a concurrent branch update.
- Launchpad mirroring retries bounded transient SSH push failures while
  preserving lease and divergence checks.
- Launchpad SSH authorization probes now have explicit connection and overall
  timeouts, preventing an unreachable service from hanging synchronization.
- Compositor certification now performs a hosted runner-capacity preflight and
  fails fast with the missing runner labels instead of remaining queued; the
  preflight uses the explicitly configured Administration-read runner token.
- **Fail-closed certification and rollback:** production input-method
  certification now requires a healthy doctor result, and uninstall refuses to
  remove binaries while any managed user service cannot be stopped or remains
  active.
- **Robust daemon overload handling:** busy control-socket responses are now
  recognized from their exact bounded payload even when the peer close produces
  different platform-specific transport errors.
- **Diagnostics clarity:** the GUI now highlights the negotiated output mode,
  warns when libei keysym fallback is active, separates matcher/preparation
  latency from output-backend latency, and visibly labels organization policy
  enforcement as audit-only when `safe_mode` is disabled.
- **Latency evidence:** daemon status and `status --json` now expose bounded
  p50/p95/p99 injection profiles by negotiated output mode and replacement-size
  bucket, so backend pacing can be evaluated without conflating it with
  matcher latency.
- **Audit and sync privacy:** managed Action Broker deployments can require
  audit confirmation before returning successful action results; failed audit
  writes are retried and surfaced as action errors. Git sync commit messages
  no longer disclose the workstation hostname.
- **Bounded Git supervision:** synchronization now drains Git output without
  blocking reader-thread joins when descendants retain inherited descriptors.
- **Command-worker scheduling:** expansion workers now share a bounded
  condition-variable queue that releases its lock while idle, avoiding
  serialized receiver timeouts without changing queue backpressure.
- **Bounded helper supervision:** action-broker output draining now yields to
  action deadlines, form cancellation terminates process groups and transient
  systemd units without an unbounded reader join, and IBus discovery drains
  registry output while monitoring the child process.
- **GUI polish:** localized the command editor's execution/action controls in
  German mode and added descriptive accessibility metadata to its move/remove
  buttons, so icon-only controls are understandable to assistive technology.
- **Project polish:** refreshed the public README with a concise status table
  and safer first-run commands, added repository-wide editor conventions,
  default code ownership, and privacy-aware feature/support issue forms.
- **Optional Fcitx5 integration:** the libei route can now use a compatible,
  exact-surrounding-text Fcitx5 bridge when explicitly enabled. Missing bridges
  preserve existing behavior; sensitive, mismatched, unknown, and uncertain
  bridge outcomes fail closed before any raw erase. Unicode replacements now
  reach the bridge even when the negotiated EIS device only provides the
  layout-dependent keysym fallback; the paced fallback limits still apply when
  the bridge declines because no Fcitx context is focused.
- **Authoring interoperability:** `wayexpand schema` exposes a versioned,
  machine-readable TOML configuration shape for editors and integrations while
  leaving semantic validation in the shared `validate` path.
- **Synchronization integrity:** `wayexpand sync` and daemon reloads now share
  full-library validation for `snippets.d/*.toml`, validate rebased remote
  content before promotion, reliably stage deletion of the final snippet, and
  reject malformed compatibility versions in pack manifests.
- **Broker singleton safety:** a second same-user action broker now refuses to
  start while the existing Unix socket is live; stale owned sockets remain
  recoverable without unlinking an active endpoint.
- Cache the editor preview's library snippet lookup by configuration revision, avoiding a full-library scan and clone after each edit while keeping dynamic template values fresh.
- Preserve production `{{snippet:...}}` include validation in single-snippet editor previews without rebuilding the full trigger matcher.
- **Production-readiness architecture:** split the Action Broker protocol and
  client from its server/executor implementation; the packaged broker is
  explicitly local-action-only because its systemd sandbox denies networking.
  Frontends now route daemon controls through typed shared operations, and
  daemon route status is parsed centrally by `wayexpand-core`.
- **Structured diagnostics:** command failures expose stable error categories
  for GUI, TUI, and doctor remediation without requiring display-string
  parsing.
- **Fail-closed daemon status:** ambiguous duplicate route-state fields are
  rejected instead of allowing a conflicting status response to appear
  connected or healthy.
- **Safer setup and maintainability:** experimental setup refuses unavailable
  backend routes; engine, backend-selection, daemon socket, fleet discovery,
  GUI localization, IBus installation discovery, text/action helpers, and
  policy enforcement were split along clearer boundaries.
- **CI and certification integrity:** concurrent stress coverage now includes
  evdev, wlroots, backend selection, the CLI, and process supervision. Release
  checks continue to require durable compositor evidence and do not claim
  production certification without it.
- **Failure containment:** secure libei portal-token persistence now reports a
  missing temporary file as an I/O error and cleans up instead of panicking in
  the desktop integration path.
- **Bounded discovery:** the IBus registry availability probe caps output from
  `ibus list-engine` before inspecting it, preventing an untrusted or broken
  helper from causing unbounded allocation during setup checks.
- **Pack-signing containment:** `ssh-keygen` used by pack signing and
  verification now has a bounded output budget, a deadline, and process-group
  cleanup on timeout or monitoring failure.
- **Sync containment:** Git operations used by `wayexpand sync` now have a
  bounded output budget, a 60-second deadline, and process-group cleanup so
  remote operations cannot hang the CLI indefinitely.
- **GUI setup cleanup:** cancelling or timing out the graphical setup flow now
  terminates the complete CLI process group, including any system setup helper
  descendants.
- **CLI setup containment:** direct `wayexpand setup` IBus and systemd helper
  calls now have 30-second deadlines and process-group cleanup as well.
- **Bounded broker diagnostics:** `wayexpand doctor` now uses the same deadline
  and process-group cleanup when checking the broker's systemd service.
- **GUI setup pipe cleanup:** when the setup CLI leader exits, inherited helper
  processes are terminated before GUI output collection, preventing a lingering
  descendant from keeping the worker blocked on `wait_with_output`.
- **Tracker shutdown:** the KWin window-tracker reconnect backoff is now
  interruptible, so daemon shutdown does not wait for the full 30-second retry
  interval.
- **GUI sync containment:** Library → Sync now bounds its child process,
  output capture, deadline, and process-group cleanup instead of bypassing the
  CLI Git safety controls.
- **Output worker retirement:** a timed-out serialized output worker is retired
  without joining it, and output recovery waits until that worker has stopped
  before reconnecting, so an uncertain operation never overlaps a new route.
- **Bounded reloads and control overload:** configuration reloads verify a
  stable source revision across atomic renames with bounded retries, reload
  notifications are coalesced, and an overloaded control socket answers
  `error=busy` (counted separately from the keyboard data plane).
- **Backend safety diagnostics:** the GUI diagnostics page states that checks
  verify protocol availability, not live typing, and warns when a route lacks
  sensitive-field protection or atomic output.
- **Bounded command stdout:** a command whose stdout is continuously readable
  can no longer starve its own deadline or cancellation checks.
- **Bounded fleet integrity scans:** the periodic fleet signature reads each
  layer through the configuration size limit.
- **Control busy responses delivered:** the daemon now drains fragmented and
  oversized requests before replying `error=busy`; previously Linux could
  report a connection reset and clients saw a generic read error instead of
  the typed `Busy` error.
- **Sync commit isolation (security):** `wayexpand sync` commits only the exact
  allowlisted library paths, leaving unrelated staged files untouched, and
  refuses to push when outgoing history touches anything outside the library.
- **Form cursor safety:** snippet forms are opened, and their results applied,
  only on output routes that verify the trigger is still at the cursor
  (`verified` or `atomic`). On best-effort routes (evdev with libei or wlroots)
  form snippets are refused and the trigger is left in place, since a click
  could have moved the caret while the form was open.
- **Evdev delimiter folding:** delimiters absorbed during the evdev quiet
  period keep a `{{cursor}}` marker at its intended position, and results with
  several folded delimiters release their deferred-match reservation instead
  of reviving an already-applied trigger.
- **Evdev output recovery:** a retryable injection failure on the evdev path
  (or while applying completed commands) now retires the output route and
  reconnects instead of ending the daemon's event loop.
- **Special-file safety in fleet scans:** fleet discovery ignores FIFOs,
  devices, and directories named `*.toml`, and integrity probes never open a
  non-regular file, so a FIFO can no longer block the keyboard loop.
- **Sync remote verification (security):** sync fetches and refuses a remote
  tree containing symlinks, submodules, or files outside the library before
  checking anything out, and permission repair never follows symlinks.

Changes not yet released.

- **GUI undo while saving:** pressing Undo again before the previous save
  finished could crash the editor or silently discard an in-flight edit.
  Undo is now disabled until pending saves complete.

- **Hotkey process cleanup:** hotkey actions now kill their process group
  before reaping the leader, like expansion commands, so a recycled PID can
  never receive the cleanup signal.

- **Action Broker:** actions no longer inherit the broker's stdin.

- **Action Broker hardening:** the packaged broker now denies all IP address
  traffic and high-risk syscall groups in addition to its AF_UNIX-only and
  read-only-home sandbox.

- **Signed organization packs:** packs can be signed with OpenSSH keys
  (`wayexpand pack sign`, `pack verify`); the signature covers a digest of
  the manifest and every snippet file. Manifests can declare
  `capabilities`, `allowed_actions`, and `min_wayexpand_version`, and packs
  using undeclared capabilities are rejected. In safe mode,
  `require_signed_packs` with a root-owned `pack_signers_file` gates
  `pack import` and manifest packs in the fleet pack layer, which load as
  managed snippets separate from the user's library.
- **Library sync:** `wayexpand sync init` / `wayexpand sync` keep the
  snippet library in Git with any remote, validating before commit and
  after merge and never committing private files; GUI Library → Sync.
- **Interactive form snippets:** `{{field:name}}`, `{{field:name=default}}`,
  and `{{choice:A|B}}` open a form when the snippet fires; the filled text is
  typed only if focus returns to the exact original toplevel. Backends without
  a bounded window identity refuse to open forms rather than risk inserting
  into a different window; `wayexpand explain` reports when the capability is
  unavailable.
- **Local usage statistics:** `wayexpand stats` reports expansions,
  keystrokes avoided, most-used and unused snippets, and risky triggers from
  a local, ID-only `usage-stats.json` (`settings.usage_stats = false` to
  disable).
- **Template variables:** `{{snippet:TRIGGER}}` includes, allowlisted
  `{{env:NAME}}`, and opt-in `{{clipboard}}`, each policy-controllable; see
  docs/TEMPLATES.md.
- **`wayexpand explain`:** explains, check by check, why typed text would or
  would not expand, using the daemon's live state.
- **Trigger aliases:** `aliases = [...]` gives one snippet several triggers;
  Espanso `triggers:` lists now import.
- **Matching:** canonically equivalent (NFC/NFD) triggers match.
- **Testing:** IBus failure-mode tests over real D-Bus dispatch, cargo-fuzz
  targets for every untrusted-input parser (CI and nightly), a reload
  concurrency test, and a daemon soak test.
- **Daemon status after reconnects:** the control socket no longer keeps
  serving a capability-less "connected" status after an output reconnect;
  `doctor` and the GUI previously reported every capability as false and
  `backend_mode=unknown` until something else changed.
- **Event-driven daemon wakeups:** finished command expansions,
  control-socket requests (pause, resume, reload, stop, insert), and
  shutdown signals wake the evdev and input-method reactor immediately
  through an eventfd. The 10 ms polling while commands ran is gone; the
  250 ms idle tick remains for reload debounce, output retries, and focus
  snapshots.
- **Maintainability:** the GUI, CLI, and daemon entry points were split into
  feature modules (GUI `main.rs` 6,168 → 549 lines, CLI 3,411 → 304, daemon
  2,805 → 516), the daemon reactor loop is now a sequence of named steps, and
  core configuration errors, organization policy, and secure storage live in
  their own modules. A `config_edit` benchmark records the cost of a GUI edit
  at library scale.
- **IBus safety and correctness:** Action Broker results now reach IBus
  clients. Command workers wake a completion thread that emits each result
  and records it as applied only after emission; previously queued results
  were never delivered. Capture fails closed until a field reports a known
  non-sensitive content type, and unknown purposes plus the `PRIVATE` and
  `HIDDEN_TEXT` hints are treated as sensitive. Replacements are refused
  unless the client's surrounding text confirms the trigger before a
  collapsed cursor. Immediate triggers no longer delete one extra
  character. The IBus route reports `atomic_replace = false`, is governed
  as `ibus` rather than `input-method-v2` in `allowed_backends`, and is
  checked against `require_atomic_replace`/`require_sensitive_focus`.
  Legacy X11 keysyms (Greek, Cyrillic, Arabic, Hebrew, keypad) now match.
  **Policy migration:** sites with a non-empty `allowed_backends` that rely
  on IBus must add `"ibus"`.
- **IBus service in packaged builds:** packages build the IBus service in
  the same Cargo invocation as the daemon, which enables zbus's tokio
  backend. In that mode `CreateEngine` made a blocking zbus call from inside
  its handler and panicked, so no engine could be created. D-Bus handlers
  now use the async API, and engine calls are handled serially in arrival
  order. A peer-to-peer D-Bus test now exercises the real factory, key
  events, and broker completion delivery.
- **Correctness fixes:** `app_id_glob:` filters once again let `*` match an
  empty string (`*foo` matches `foo`); broker-routed commands no longer fail
  when an action takes longer than 100 ms, and a broker hang-up mid-response
  is reported immediately instead of spinning until the deadline; output
  preflight counts a reinserted delimiter as one character and no longer
  rejects zero-length cursor moves; the serialized output worker's
  completion wait is bounded so a wedged backend triggers reconnect instead
  of stalling the daemon; a command flooding stderr can no longer delay its
  own timeout.
- **Daemon lifecycle:** hardened control-socket startup now remains compatible
  with systemd user sandboxes where `openat2` is unavailable, and libei portal
  shutdown constructs its Tokio timer inside the runtime instead of panicking
  during daemon exit.
- **Certification claim integrity:** route contracts now distinguish sensitive-
  field handling implemented by WayExpand, protocol signals, compositor
  observations, and reviewed certification. Generated support/certification
  tables expose those states separately, and GNOME input-method-v2 wording no
  longer incorrectly claims that detection is absent.
- **Production-readiness hardening:** Action Broker now drains and joins all
  in-flight connection tasks before shutdown so accepted audit events are
  flushed; systemd namespace ownership checks, audit sandbox coverage, and
  broker end-to-end shutdown tests were strengthened.
- **Certification integrity:** compositor certification tooling now validates
  client coverage by token boundary rather than loose substring matching, so
  an identifier such as `notgtk` cannot satisfy the required GTK coverage.
  Missing `jq` is reported before the certification contract is evaluated.
- **Documentation accuracy:** input-method-v2 and IBus/Fcitx documentation
  now consistently identify compositor certification and active IME/preedit
  support as incomplete. Documentation contracts prevent unsupported
  "fully tested" or universal-composition claims from returning.
- **Documentation accuracy:** first-run guidance now points users to a normal
  text field and Desktop details instead of implying universal application
  coverage; the capture trade-off guide no longer presents uncertified
  input-method paths as covering a fixed percentage of users or "just working."
- **CI reliability:** release smoke tests, GUI/UI help checks, and RPM
  packaging are bounded by explicit timeouts; the systemd lane uses resilient
  Cargo network settings for hosted runners.
- **Documentation sprint:** refreshed the threat model, operations guide,
  sysadmin audit guidance, backend caveats, documentation index, and
  sensitive-field wording to match the integrated Action Broker, XDG state
  directory handling, current audit-health behavior, and uncertified
  compositor/IME boundaries. Added contracts to prevent the old
  pre-integration claims from returning.
- **Output correctness:** serialized desktop injection now waits for a
  per-operation backend acknowledgement before the engine commits expansion
  and undo state. Late libei/wlroots failures therefore reach the transaction
  caller instead of being mistaken for successful queue admission; regression
  tests cover delayed completion and backend failure propagation.
- **Runtime safety:** configuration reloads now preserve active composition
  state, preventing matching from resuming during dead-key, Compose, or IME
  preedit. Action Broker IPC now observes the configured command deadline and
  shutdown cancellation instead of relying on longer fixed socket timeouts.
- **Output preflight:** injector capabilities are now enforced before any
  erase/insert operation. Unsupported replacement lengths, Unicode, and cursor
  placement fail closed before the target application is modified.
- **Efficiency:** application-ID glob matching no longer allocates a character
  vector per candidate, and bounded command stderr continues draining until
  the pipe is empty after the retention cap is reached.
- **GUI wording:** first-run daemon status now says “Not enabled” instead of
  presenting the expected pre-setup state as a failure. Case propagation is
  labeled by its actual behavior, and app-filter syntax is kept behind an
  advanced disclosure.

- UX: the active injector now publishes its insertion mode, character limit,
  and paced throughput estimate; the GUI warns when a snippet exceeds that
  live backend limit.

- UX: onboarding now leads with user-facing integration properties and keeps
  capture/output backend names in the expanded technical details.

- Fix: app-ID glob filters now match `?` against Unicode scalar values instead
  of UTF-8 bytes, so international application IDs are matched correctly.

- Fix: evdev now replays keys held on surviving keyboards when rebuilding its
  XKB state after another keyboard disconnects, keeping modifier handling and
  per-device pressed-key tracking consistent.

- Fix: paced libei keysym fallback output no longer blocks the daemon's
  non-exclusive evdev capture loop; replacements are serialized through a
  bounded output worker and worker failures trigger the normal reconnect path.

- **Breaking — app filters are exact by default:** a bare `app_filter` value
  now matches one normalized app ID exactly instead of any app ID containing
  it, so `["thunderbird"]` no longer matches `org.mozilla.thunderbird`. Use
  `app_id_exact:`, `app_id_glob:`, or `title_contains:` explicitly; safe mode
  rejects the weak forms unless `allow_weak_app_filters = true`. Snippets with
  old substring filters stop expanding (fail closed) until updated; see
  `docs/UPGRADING.md`.
- **Matcher preview:** a panel in the GUI expands your saved snippets as you
  type with the daemon's matching engine, with no setup or permissions, and
  counts the keystrokes saved. It does not exercise desktop capture or
  insertion.
- **Quick-insert picker:** `wayexpand-gui --picker` (also a *Quick Insert
  Snippet* desktop action) searches your snippets from a shortcut and has the
  running daemon type the chosen one into the previously focused app once
  focus verifiably returns to it, which needs focused-window tracking
  (currently KWin); otherwise it copies to the clipboard. `wayexpand insert <trigger>` and the
  `insert` control command do the same for scripts, under the typed-expansion
  safety rules.
- **One-click setup and a three-step first run:** *Turn on WayExpand* runs the
  safe Recommended setup from the GUI.
- Fix: the daemon, IBus engine, and action broker logged only errors unless
  `RUST_LOG` was set, so warnings such as policy violations never reached the
  journal; they now default to `info`, and no longer write colour codes to
  non-terminal output.
- Fix: the GUI showed a running daemon without a compositor session (stdin
  source) as disconnected.
- README and AppStream metadata now include real screenshots.
- input-method-v2 capture now refuses to start without libei key
  pass-through, so an exclusive keyboard grab can never swallow keys it cannot
  forward; IBus never runs command-backed snippets, in safe or audit mode.
- Injection failures distinguish "not applied" from "possibly partially
  applied": only the former keeps an undo record for retry. A lost libei or
  wlroots session still reconnects. A failed `{{cursor}}` move after a
  successful replacement is logged instead of failing the expansion.
- Snippet packs are read as hostile input: size, file-count, and aggregate
  limits, and symlinks or special files are rejected.
- Configuration writers give up with a "busy" error after two seconds instead
  of waiting forever on another writer's lock.
- libei's per-key fallback refuses replacements over 250 characters (about
  three seconds of synthetic typing) before erasing the trigger.
- GUI saves run in the background; a save that completes while the snippet is
  still being edited keeps the newer edits in the editor.

- TUI: accept plain comma-separated tags again (`ops, email`); a JSON array is
  still accepted for a tag containing a comma. The JSON-only prompt introduced
  in the previous change also broke `scripts/test-ui.sh`.
- TUI: hand replacements to `$VISUAL`/`$EDITOR` in the private
  `$XDG_RUNTIME_DIR` instead of the shared `/tmp`, and stop repainting the
  whole screen four times a second while idle.
- CLI: errors keep their cause (`creating configuration backup …: File
  exists` instead of only the first half), and repeated `wayexpand backup`
  runs create `.bak.2`, `.bak.3`, … instead of failing.
- Fleet and administrator-policy errors in the CLI and daemon reload log no
  longer echo trigger text, and the daemon reports fleet conflicts as such
  instead of "configuration could not be read consistently".
- GUI: the snippet list lays out only the visible rows, so very large
  libraries stay responsive.

- GUI: fix washed-out, disabled-looking text in every field and button (the
  theme painted idle widget text with the border colour); fix the light-theme
  status bar rendering near-black with unreadable text; stop the snippet
  editor overflowing the window and overlapping rows in narrow windows.
- GUI: the unsaved-changes and delete confirmations are now true modals, so
  clicking elsewhere can no longer replace the pending action, and Escape
  cancels them; Ctrl+S now saves a new snippet and no longer rewrites the file
  for an unchanged one.
- GUI: tags and app filters are edited as chips; template variables insert at
  the caret; Save, Duplicate, and Undo are disabled when they would do nothing;
  the toolbar is a single row; command-backed snippets show their own
  description in the list; new snippets no longer get a "New snippet"
  description; the status bar shows paths relative to `~`.
- GUI: translate the remaining English-only editor strings (tag, app, argument
  and environment controls, template variable descriptions) into German, and
  correct the command-backed note, which wrongly called the replacement a
  fallback.
- Accept `{{ cursor }}` with inner whitespace like every other template
  variable, and report a second `{{cursor}}` marker as its own error instead
  of "unknown template variable". Fix a documented release-tag example that
  used three markers and failed validation.
- Report configuration parse errors with their line and column (and the name
  of a missing required field) while still never echoing snippet content.
- CLI: a missing configuration file now names the path and how to create one;
  `wayexpand <command> --help` prints help instead of treating `--help` as an
  argument; invalid `set-enabled`/`set-mode` values exit with the documented
  usage code 2; the help screen is grouped and aligned and lists every command.
- Fix `wayexpand --version` reporting the previous commit in development
  builds: the build script now tracks the checked-out branch ref, not only
  `.git/HEAD`.
- Add the required `replacement = ""` to command-backed snippet examples in the
  Espanso migration, Ansible, and security documentation.

- Add typed injector capability contracts and organization requirements for
  atomic replacement and sensitive-field awareness. Safe-mode deployments now
  fail before capture starts when their selected source/backend cannot meet the
  requested guarantees; input-method-v2 is the current path satisfying both.
- Require a separate `--allow-evdev-sensitive-fields` acknowledgement before
  starting evdev capture. Raw keyboard permission alone is not a sufficient
  acknowledgement of evdev's inability to detect password fields; the shipped
  evdev service declares the risk explicitly.
- Protect deferred command reservations when an asynchronous command fails, so
  a failed or stale completion cannot leave its trigger missing from the
  matcher state.
- Run expansion commands through a bounded four-worker pool; one slow command
  no longer serializes unrelated expansion commands while hotkeys retain their
  separate worker and queue.
- Refuse to overwrite a configuration that changed outside the GUI since it
  was loaded or last saved; the GUI now reports the conflict and preserves the
  external edit until the user explicitly reloads it.
- Prevent repeated cancellation of GUI application detection from leaking
  detached D-Bus worker threads, and discard late detection results after the
  user switches snippets or cancels the request.
- Polish the GUI's shared visual language: controls now have consistent sizing,
  quieter hover states, visible keyboard focus rings, correctly composited
  status pills, and more deliberate spacing across the toolbar, library, and
  editor surfaces.
- Fix the daemon reporting an incomplete, partly fabricated status while the
  input-method source is reconnecting: that one transition formatted its own
  status line, omitting `backend_mode` and all nine command-metric fields from
  the documented control-socket contract and asserting `paused=false` and
  `config_state=ok` whatever the real state was. `ControlServer::set_status`
  now accepts only a `StatusBody` built by the shared writer, so the contract
  test that covered the builder can no longer be bypassed.
- Remove per-keystroke allocations from the expansion hot path. Continuation
  checks read the matched suffix straight out of the rolling buffer instead of
  collecting it into a `String`, and the byte budget measures the trigger the
  match plan already carries instead of cloning it out of the configuration.
- Stop deep-copying the match plan on every expansion. The preflight policy
  check borrowed nothing and returned the plan it was handed, so every match
  copied three strings and the command `Arc` only to drop the copy; the
  rendered replacement and the trigger now move into the result rather than
  being cloned beside it.
- Stop rebuilding a `MatchPlan` from the configuration for each completed
  asynchronous command. The postflight check reads only the input generation
  and the output, so the trigger, replacement, and command copies it forced
  are gone.
- Apply an expansion without copying the matched text and the replacement when
  no terminating character has to be carried through, and trim command output
  in place instead of copying up to a megabyte to drop a trailing newline.
- Unify the immediate and deferred event processors, which carried two copies
  of the same matching policy — a fix applied to one could silently miss the
  other, and the daemon runs the deferred one. Buffer maintenance, undo
  invalidation, the state-only events, and both match decisions are now shared,
  with a test asserting the two paths agree on what matches.
- Avoid re-filtering the whole GUI snippet library twice per frame, and search
  each field in turn instead of building a joined, lowercased copy of every
  snippet's searchable text on every frame.
- Compare the GUI's comma-separated tag and app-filter fields in place rather
  than rebuilding the joined strings on each of the several dirty checks per
  frame, and only parse the draft command once every cheaper field has matched.
- Remove two empty crate directories (`backend-clipboard`,
  `backend-wlroots-toplevel`) that no longer held any source and were not
  workspace members, and drop the two write-only snapshot fields from
  `MatchPlan`.
- Consolidate GUI preferences into one tabbed `Settings` window: an Appearance
  tab (theme, language, font scale, color pack) that applies and persists on
  click, and a Typing engine tab (buffer limit, undo chord) committed by an
  explicit Save. The separate `Language` and `Color pack` toolbar buttons and
  their standalone windows are gone; a light/dark toggle remains in the
  toolbar. Font scale no longer consumes an undo step.
- Give the GUI a pinned status line that reports the outcome of the last
  action and the configuration file in use. The outcome is now recorded
  explicitly by whatever performed the action instead of being guessed from
  English keywords in the rendered sentence, which silently mis-coloured every
  German message and any reworded English one. A failed daemon reload after a
  successful save now downgrades the line to a warning rather than reading as
  an unqualified success.
- Show the open configuration file, with an unsaved-changes marker, in the GUI
  window title, and pin `Save changes`/`Delete` to a bar below the editor so
  the primary action no longer scrolls out of reach behind a long replacement.
- Lay the GUI snippet form out on an aligned two-column grid, so fields no
  longer start at a different horizontal position depending on how long each
  label happens to be in the selected language.
- Translate the remaining hardcoded English in the GUI — status messages,
  settings and appearance chrome, command preview, window detection, sidebar
  placeholders, and diagnostics — so a German session is no longer half
  English. Backend states are shown as readable labels next to the verbatim
  `doctor` triple rather than as raw Rust debug output.
- Add GUI keyboard handling for `Ctrl+F` (focus search) and make `Esc` close
  the topmost dialog; editor accelerators are now suppressed behind every
  dialog, not just three of them.
- Fix GUI details that clipped or rendered twice: the category picker drew two
  dropdown arrows, and the search and app-filter placeholders were cut off
  mid-word.
- Improve GUI font coverage with validated platform fallbacks for symbols and
  CJK text, and use the shared card/secondary-control treatment in diagnostics.
- Fix Action Broker IPC parsing for valid UTF-8 frames whose characters are
  split across socket reads.
- Polish the GUI with a layered two-tier toolbar, consistent secondary
  controls, color-pack preview cards, font-scale-aware custom widgets, and
  responsive explicit command previews.
- Refresh GUI and broker documentation with a current screenshot, corrected
  implementation claims, and a CI documentation-contract check that catches
  version, color-pack, screenshot, service, and removed-setting drift.

- Refuse to prepare a release while an unprefixed tag with the same version
  exists, keeping public release references aligned with the `vX.Y.Z` workflow.

- Require release tarball generation to use the locked Cargo dependency graph
  when vendoring dependencies.

- Make Debian builds fail clearly when the required vendored source archive is
  missing instead of retrying unavailable crates.io network access.

- Make Launchpad synchronization use its decoded SSH key explicitly in the
  push step; GitHub Actions does not preserve an ssh-agent environment between
  steps.
- Harden the experimental Action Broker by validating and canonicalizing
  executable targets at startup and bounding concurrent action execution;
  distribution installers continue to omit the broker until routing and
  managed service deployment are implemented.
- Require Action Broker working directories to be absolute, private, existing
  directories and canonicalize them during policy loading.
- Validate canonical executable and working-directory ancestors so writable path
  components cannot replace or redirect broker targets after policy loading.
- Reconcile the professional roadmap with the Action Broker’s implemented
  foundation and keep sandboxing, audit, routing, and service certification
  explicitly open.
- Correct operational documentation to use the shipped sandboxed user-unit
  names and remove examples for nonexistent or unsandboxed daemon services.
- Add a non-secret Launchpad SSH preflight that reports the decoded key
  fingerprint and distinguishes authentication failure from push failure.
- Accept both SSH client exit statuses used for Launchpad's authenticated
  `No shells on this server.` response.
- Treat Launchpad's authenticated no-shell response as the stable SSH
  preflight signal regardless of the runner's transport exit status.
- Make Launchpad tag synchronization idempotent and fail closed on divergent
  existing tags instead of force-overwriting release history.
- Allow Launchpad synchronization to be rerun manually after an administrator
  resolves remote release-tag state.
- Make the headless capture-readiness regression test accept the documented
  `not-probed` state used by CI runners without a graphical session.
- Serialize CI test harnesses to avoid hosted-runner races in tests that
  exercise bounded worker resources and process-wide desktop state.
- Remove process-wide `HOME` mutation from the GUI import-path test so CI
  tests remain isolated under parallel execution and older Rust toolchains.
- Ensure explicit installer service enablement restarts the selected daemon,
  and warn when an ordinary upgrade leaves an existing service process running.
- Clean up a partially started async command worker when the hotkey worker
  cannot spawn, preventing thread leaks during bounded-resource fallback.
- Align human doctor output with JSON by labeling heuristic libei-only paths
  `AUTHORIZATION REQUIRED` instead of implying they are already available.
- Run the compositor certification matrix weekly as well as on manual
  dispatch; runner-provided GTK/Qt drivers remain mandatory and fail closed.
- Make explicit input-method-v2 selection fail closed when its live protocol
  probe is unavailable, keeping daemon startup aligned with shared capability
  diagnostics.
- Make setup recognize an installed IBus component before the IBus daemon has
  reloaded its engine registry, while still requiring the WayExpand IBus
  executable to be present.
- Require the IBus runtime client as well, so automatic setup never selects a
  path whose restart and engine-selection commands cannot run.
- Synchronize CLI and man-page command discovery for fleet status and portal
  token operations.
- Require certification evidence to identify GTK, Qt, and password/PIN-field
  clients before any compositor report can be marked complete.
- Make required certification client coverage declarative in the compositor
  matrix so the evidence tools share one source of truth.
- Record the matrix-derived client markers in each JSON certification report.
- Quote explicit certification CLI paths so binaries in directories containing
  spaces are probed exactly as requested.
- Require compositor evidence to include a healthy doctor result and a valid
  daemon-status snapshot before it can be certified, with regression coverage
  for unhealthy probes.
- Require the status snapshot to explicitly report a running daemon rather than
  accepting an arbitrary JSON object.
- Make certification backend-aware: IBus uses the healthy doctor/IBus probe,
  while daemon-backed paths require a matching running source/backend pair.
- Add certification coverage for matching daemon-backed source/backend metadata.
- Align input-method-v2 certification with the daemon’s actual status backend
  label and cover that status shape in the regression suite.
- Add a manual self-hosted certification workflow covering KDE, GNOME, Sway,
  and Hyprland without treating missing runner drivers as certification.
- Declare the certification runner labels for actionlint so the workflow’s
  self-hosted matrix is linted rather than silently skipped.
- Bind the self-hosted certification job to the exact debug binaries it builds
  before collecting doctor and evidence probes.
- Protect the four-desktop certification workflow with a matrix contract test
  that checks its driver, evidence, and runner-metadata requirements.
- Align human doctor capture readiness with JSON diagnostics when IBus is the
  only available, policy-allowed input path.
- Align human doctor exit status with JSON health: authorization-only, headless,
  and otherwise unverified paths remain visible but are not reported healthy.
- Clarify that `AVAILABLE TO TRY` is not a successful doctor result and does not
  authorize starting a backend service without reviewing its requirements.
- Quote CI workspace paths so actionlint's ShellCheck pass protects the workflow
  itself instead of failing on avoidable word-splitting warnings.
- Preserve per-scenario compositor-driver logs in certification artifacts so a
  passing result remains reviewable evidence rather than only an exit status.
- Keep human and JSON doctor health consistent when no graphical display session
  is active, including when the IBus component is installed.
- Scope release workflow write, OIDC, and attestation permissions to the
  publishing job; reusable verification CI remains read-only.
- Update the CI dependency audit tool to cargo-audit 0.22.2, which parses the
  current RustSec advisory database including CVSS 4.0 records.
- Align release documentation with the pinned release compiler and the
  AppStream/IBus metadata checks enforced by the workflow.
- Mark the daemon’s stdin-only fallback as unsupported in certification reports
  instead of presenting it as an available automatic keyboard path.
- Unify human and JSON doctor control-socket validation, including socket type,
  ownership, parent-directory trust, permissions, and missing configured sockets.
- Share the IBus installation probe with CLI and GUI diagnostics, and stop the
  GUI from coloring merely implemented-but-unverified backends as ready.
- Show shared organization-policy validity in GUI diagnostics so policy failures
  cannot be hidden behind backend availability rows.
- Bound IBus registry probing and prefer the installed component manifest so a
  broken IBus daemon cannot freeze GUI or CLI diagnostics.
- Update doctor’s configuration test to distinguish valid configuration from
  unavailable desktop backends.
- Document the backend-specific certification probe rules, including the IBus
  exception for the daemon control socket.
- Document the healthy-doctor and running-daemon prerequisites for certification
  evidence.
- Make workflow validation shellcheck-safe while checking every GitHub Actions
  workflow, and keep clean-build archive extraction explicitly quoted.
- Reject malformed, unknown, or duplicate compositor-certification results so
  evidence cannot pass because of a typo or conflicting entry.
- Mark the archived desktop-status snapshot as historical so superseded
  verification claims cannot be mistaken for current certification evidence.
- Clarify getting-started desktop labels so implementation status is not
  presented as compositor certification.
- Clarify setup’s Recommended label so detected availability is not described
  as end-to-end verification.
- Add a validated JSON output format to the compositor evidence collector,
  including session metadata, live probes, and per-scenario results.
- Clarify that river and other wlroots sessions have implementation paths but
  are outside the current four-desktop certification matrix.
- Document the JSON evidence workflow alongside the human-readable
  certification instructions.
- Require a valid doctor JSON snapshot before compositor evidence can claim
  certification, while preserving explicit backend health details in the
  record.
- Allow certification runs to bind doctor/status probes to an explicit
  WayExpand binary instead of an unrelated installation in `PATH`.
- Reject unknown IBus factory engine names instead of returning the root object
  path as if it were an engine instance.
- Add an explicit certification evidence status so automation can distinguish
  incomplete runs from runs with observed failures.
- Synchronize the installed man page with the complete CLI command surface.
- Align installer onboarding with compatibility-mode setup instead of telling
  users to choose an unverified production backend manually.
- Add a matrix-driven compositor certification driver contract so real GTK/Qt
  runners can execute every KDE, GNOME, Sway, and Hyprland scenario uniformly.
- Mark the audit checklist accurately: the runner contract is complete, while
  provisioning and executing real compositor drivers remains open.
- Add compatibility-mode setup (`recommended`, `maximum`, and `experimental`)
  so routine onboarding chooses a safe path without requiring protocol
  knowledge; retain `explain-backend` for expert diagnostics.
- Add `wayexpand certify [--json]` with explicit verified, available,
  unsupported, authorization-required, and not-run states. Certification
  refuses to claim desktop support until a real compositor/client harness has
  exercised typing, focus, password, restart, and reload scenarios.
- Expose backend limitations in human and JSON diagnostics and document the
  KDE, GNOME, Sway, and Hyprland certification matrix.
- Require compositor version/backend metadata and all scenarios to pass in
  certification evidence; explicit failures can no longer produce a passing
  evidence record.
- Validate certification backend/compositor combinations and check the KDE,
  GNOME, Sway, and Hyprland matrix contract in CI.
- Use a named IBus release-mask constant shared by the adapter and regression
  tests; the official ibus-rs binding was evaluated but rejected because it
  adds a mandatory native libdbus build dependency.

- Harden IBus integration: ignore key-release events, isolate engine instances
  per input context, and surface live configuration reload failures.
- Make libei portal-token persistence and token location explicit, including
  systemd/XDG-safe paths and tests for disabled persistence.
- Unify organization-policy parsing and trust validation across the daemon,
  CLI, and diagnostics; doctor health now reflects policy and backend state.
- Apply the same root-owned organization policy to IBus as to the daemon, and
  make setup/doctor refuse to recommend policy-disallowed input paths.
- Make certification selection policy-aware so reports cannot claim a blocked
  IBus or automatic output backend is the active safe mode.
- Make doctor readiness and human backend diagnostics hide policy-disallowed
  IBus paths instead of reporting them as available to try.
- Correct the daemon’s published organization-policy test fixture to use the
  authoritative `input-method-v2` backend name.
- Make release preparation update and verify AppStream and IBus component
  versions so SemVer tags satisfy the release workflow.
- Increase the bounded systemd task budget to leave room for the daemon’s
  command and hotkey workers; the previous limit could crash-loop services with
  `EAGAIN` while starting the hotkey worker.
- Make worker-thread startup fail closed to a synchronous fallback with a
  warning instead of panicking when an external task limit is too restrictive.
- Make optional KWin tracker probing and nonce generation return availability
  errors instead of panicking on thread or entropy resource failures.
- Apply organization-policy filtering to every doctor capture/output readiness
  path, not only IBus.
- Reconcile developer and roadmap documentation with the current automatic
  resolver, typed CLI exit categories, and uncertified compositor status.
- Make compositor certification paths and required scenarios derive from the
  checked-in matrix, preventing backend, scenario, and documentation drift.
- Make JSON doctor health reject automatic backend selections disallowed by
  organization policy.
- Mark policy-disallowed protocol paths as unsupported in certification output
  instead of reporting their session probes as available.
- Align the roadmap’s backend-selection strategy with the shared resolver and
  setup compatibility modes.
- Make `wayexpand certify --json` enumerate the same required scenarios as the
  checked-in compositor certification matrix.
- Add a CI contract test that rejects certification reports with missing
  scenarios or a false `certified` claim while checks remain unverified.
- Prevent setup from activating the libei service under a wlroots-only
  organization policy.
- Enforce organization backend policy at daemon startup so explicit and
  automatic selections cannot bypass the shared policy decision.
- Centralize resolved-source backend identity mapping in the core policy API so
  daemon, CLI, and diagnostics use the same canonical names.
- Include policy usability explicitly in JSON backend diagnostics instead of
  conflating detected protocol state with a selectable backend.
- Keep backend diagnostic policy names in the core backend contract rather than
  duplicating them in the CLI.
- Make JSON doctor derive policy reporting and backend filtering from one
  policy load, avoiding inconsistent snapshots during policy replacement.
- Reject relative XDG and portal-token paths so daemon file locations cannot
  depend on a working directory.
- Correct backend readiness reporting, CLI help, atomic backups, stable exit
  categories, and the `disable_title_matching` fail-closed contract.
- Ensure `doctor` never labels a non-invasive protocol probe as end-to-end
  `READY`; probe results are reported as available-to-try until live typing is
  certified.
- Share evdev's keyboard-capability probe with setup and doctor so readable
  non-keyboard event nodes cannot be presented as usable capture devices.
- Replace IBus' constant whole-file reload polling with parent-directory
  notifications, retaining a bounded polling fallback when watching is not
  available.
- Require keyboard-layout and target-client metadata in compositor evidence so
  certification records are reproducible rather than merely version-labeled.
- Require doctor JSON readiness to observe a complete capture/output pair;
  output-only protocol globals no longer imply a usable backend.
- Add the doctor JSON readiness and selection fields to the checked-in CLI
  contract fixture so integrations receive an explicit stability guard.
- Source CLI policy diagnostics from the core policy-path constant, removing
  another duplicated trust-boundary value.
- Add CI coverage for certification evidence acceptance and rejection rules,
  including missing scenarios, explicit failures, and missing metadata.
- Correct the doctor JSON example so its automatic-selection contract matches
  the conservative resolver rather than implying setup persisted a daemon
  backend selection.
- Harden CI and release workflows with complete actionlint coverage, pinned
  Syft artifacts, consistent MSRV/version validation, and corrected Launchpad
  synchronization YAML. The actionlint image is digest-pinned, and Launchpad
  synchronization uses the canonical SSH URL and refuses non-fast-forward
  branch or tag overwrites.
- Reconcile compatibility, setup, operations, and policy documentation with
  the currently implemented backend and certification boundaries.

- Add a shared generation-aware `ConfigStore` and live IBus configuration
  reloads, preserving pause, sensitive-focus, window-context, and command
  safety state across replacement.
- Make input-method-v2 opt-in visibly experimental through
  `wayexpand setup --experimental-input-method-v2`; document its exclusive
  capture and unsupported-key limitations alongside evdev and IME/preedit
  limitations.
- Simplify onboarding with `wayexpand setup`, `wayexpand status`, and
  `wayexpand edit`; stop packaging the stdin test harness as
  `wayexpand.service` while retaining expert backend services.
- Pin the CI cargo-audit version, validate GitHub Actions with actionlint, and
  document real KDE, GNOME, Sway, and Hyprland certification requirements.
- Fix portal-token persistence under systemd `ProtectHome=read-only` and make
  the Launchpad sync workflow validate its SSH key and use strict host-key
  handling.
- Forward evdev kernel auto-repeat into matcher state without repeating global
  hotkeys or changing physical held-key state.
- Track native Linux release archives for x86_64 and aarch64 as a packaging goal; only x86_64 is currently published by the release workflow.
- Run daemon command-backed expansions on a bounded background queue. Command
  output is applied only if no intervening input or focus-state change makes
  the original trigger location stale.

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
