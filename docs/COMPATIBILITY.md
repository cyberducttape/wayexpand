# Compatibility & Stability Guarantees

This document defines the stability guarantees for WayExpand 1.x. Third-party tools, automation, and integrations can rely on these surfaces remaining stable across minor versions.

**Stability levels:**
- 🔒 **Stable** — guaranteed backward-compatible within 1.x; breaking changes require major version
- 🟡 **Experimental** — may change between 1.x releases; changes documented in release notes
- ⚠️ **Unstable** — subject to change without notice; not intended for external consumption

---

## Build Identity

Every CLI build reports both its display version and the source commit:

```text
wayexpand <VERSION>-dev+<short-sha> (commit <short-sha>)
```

An exact clean release tag reports its tag version (`<VERSION>`). A build from
an unreleased Git revision reports `-dev+<commit>` so bug reports can be tied to
the source revision; dirty development builds append a deterministic digest
of build inputs. If Git marks the worktree dirty but that digest cannot be
computed, the version ends in `.dirty-unknown` and runtime matching remains
unverified. `wayexpand doctor --json` exposes the same values as
`wayexpand_version` and `wayexpand_commit`; certification evidence records them
as well. Builds made from source archives without Git metadata cannot be
compared with a commit, so they are identified by a digest of every build
input: `<VERSION>-src+<digest>` with the commit reported as `unknown`, or
`<VERSION>-dev+<short-sha>.src.<digest>` when the packaging source carries an
explicit source revision (Debian, Launchpad, and RPM packaging paths do). A
CLI and daemon built from the same unpacked tree report the same digest, so
`wayexpand setup` accepts the pair; a daemon built from a different or edited
tree reports a different one and is treated as another build. An exact release
build with a verified commit stamp reports `<VERSION>`.
Clean vendored archives created from an exact `v<version>` release tag also
carry the release version; development snapshots retain the `-dev+<commit>`
suffix.

### `wayexpand upgrade-status [--json]`

This read-only diagnostic compares the running daemon with the CLI binary
invoking it. A healthy control socket does not prove that both processes came
from the same installation: after an upgrade, the old daemon can continue
running until its user service is restarted.

The command reports one of these statuses:

- `current`: the daemon status schema and build commit match the CLI.
- `restart-required`: the daemon is compatible but came from another build.
- `unverified`: the daemon is compatible, but this CLI or the daemon was
  built without a commit ID (`unknown`, as source-archive builds report unless
  the package sets `WAYEXPAND_BUILD_SHA`), so a
  match cannot be shown. Restart the user service after every upgrade.
- `incompatible`: the daemon status schema is missing or unsupported.
- `unavailable`: no daemon responded.

Use the JSON form in deployment checks:

```bash
wayexpand upgrade-status --json | jq -e '.status == "current"'
```

For `restart-required`, `incompatible` or `unverified`, restart the appropriate user
service, then rerun the command before relying on desktop-wide capture or
insertion diagnostics. This command never restarts or mutates the service.

**Stability:** 🔒 **Stable** — the top-level fields `status`, `action`, `cli`,
`daemon`, `compatible`, and `commit_matches` are guaranteed within 1.x.

---

## CLI Exit Codes

All WayExpand commands use standardized exit codes, enabling reliable automation and service monitoring.

| Code | Category | Meaning | Examples |
|------|----------|---------|----------|
| **0** | Success | Command completed successfully | Any successful command |
| **1** | Generic Error | I/O, network, or other transient failure | File not found, socket timeout |
| **2** | Usage Error | Invalid command or arguments | Unknown command or option, missing required arg, malformed hotkey chord |
| **3** | Configuration Error | Invalid or malformed configuration | Syntax error in TOML, invalid expansion trigger, missing required field |
| **4** | Daemon Error | Daemon communication failure | Cannot connect to control socket, daemon unresponsive, non-UTF-8 response |

**Stability:** 🔒 **Stable** — guaranteed stable across 1.x

If the reader of standard output closes it early (for example
`wayexpand doctor | head`), the command stops quietly with exit code 1 rather
than panicking.

**Usage example (CI/monitoring):**
```bash
#!/bin/bash
wayexpand validate "$CONFIG_PATH"
case $? in
  0) echo "Config OK" ;;
  3) echo "Config invalid (exit 3)" >&2; exit 1 ;;
  *) echo "Unexpected error" >&2; exit 1 ;;
esac
```

---

## JSON Output Formats

Commands with `--json` flag produce structured output suitable for parsing by external tools. Each command's JSON shape is stable within 1.x.

### `wayexpand test --json [config]`

Tests a text input against the expansion engine and returns matching results.

**Output shape:**
```json
{
  "matched": true,
  "results": [
    {
      "trigger_characters": 5,
      "erase_characters": 5,
      "replacement_bytes": 23,
      "replacement": "example@example.com",
      "cursor_offset": null
    }
  ]
}
```

**Field stability:**
- `matched` (bool): Always present; true if one or more results
- `results` (array): Always present; empty if no matches
  - `trigger_characters` (int): Number of characters in trigger (Unicode grapheme count)
  - `erase_characters` (int): Number of characters to erase (may differ from trigger for multi-char sequences)
  - `replacement_bytes` (int): Byte length of replacement (for buffer sizing)
  - `replacement` (string): The expanded text to insert
  - `cursor_offset` (int or null, 1.0.1+): Characters to move the cursor left after typing `replacement`, from a `{{cursor}}` marker in the source template; `null` when the replacement has no marker (cursor stays at the end, matching every replacement written before this field existed)

**Stability:** 🔒 **Stable** — fields guaranteed present; new fields added after existing ones with opt-in via consumer code

---

### `wayexpand test-hotkey --json <chord> [config]`

Tests a key chord against hotkey triggers without executing actions.

**Output shape:**
```json
{
  "chord": "Ctrl+Alt+M",
  "matched": true,
  "actions": [
    {
      "description": "Insert daily standup template",
      "program": "/usr/bin/true",
      "args": ["template", "--type=standup"]
    }
  ]
}
```

**Field stability:**
- `chord` (string): Canonical representation of the key chord
- `matched` (bool): True if one or more actions match
- `actions` (array): Array of matching hotkey actions (empty if no matches)
  - `description` (string): Human-readable description of the hotkey
  - `program` (string): Executable program name (first component of command)
  - `args` (array of strings): Command arguments (does not include program name)

**Stability:** 🔒 **Stable** — guaranteed present; new fields added after existing

---

### `wayexpand preview --json <trigger> [config]`

Shows what an expansion would produce without actually expanding.

**Output shape (matched):**
```json
{
  "matched": true,
  "trigger": ";email",
  "replacement": "user@example.com",
  "cursor_offset": null
}
```

**Output shape (no match):**
```json
{
  "matched": false
}
```

Interactive form snippets are recognized but cannot be rendered by this
command. For those, JSON reports `form: true`, `previewable: false`, and a
`reason`; `trigger_recognized` is true, while `matched` is true only when the
snippet is enabled and its app filter allows the requested preview context.
`trigger` identifies the recognized form even when it is disabled or filtered
out. Forms require a verified replacement route at runtime.

**Field stability:**
- `matched` (bool): Always present
- `trigger` (string): Present only if `matched: true`
- `replacement` (string): Present only if `matched: true`
- `cursor_offset` (int or null): Present only if `matched: true`. Characters
  from the end of `replacement` where the cursor should land, for a
  template containing `{{cursor}}`; `null` if the template has no cursor
  marker.
- `form` (bool): Present for recognized interactive form snippets.
- `trigger_recognized` (bool): Present for recognized interactive form
  snippets, including disabled or app-filtered snippets.
- `previewable` (bool): Present for recognized interactive form snippets;
  currently `false` because this CLI does not collect form input.
- `reason` (string): Present for recognized interactive form snippets.

**Stability:** 🔒 **Stable** — presence of optional fields conditional on `matched`

---

### `wayexpand profile list --json [config]`

`{"schema": 1, "config": PATH, "owned": bool, "interrupted_switch": bool,
"changes": TEXT, "active": NAME|null, "profiles": [{"name", "active", "state", "detail"}],
"assignments": [{"app_id", "profile"}], "notes": [TEXT]}`. `state` is
`valid` (a switch would accept it), `invalid` or `unknown`; `detail` is the
reason or `null`. `owned` is false when the profiles directory belongs to
another library (its active profile is then `null`). `interrupted_switch`
is true while a switch's record is pending, and `notes` say what to do; read
the rows from the fields, never from the notes. `changes` says whether a
profile change (switch, create, assign, remove) would go ahead now, apart
from each profile's own `state`: `ready`; `settles_first` (a pending record
the change finishes or undoes by itself); `recover_required` (every change
refuses until `wayexpand profile recover`); `not_owner` (another
library's directory); or `unknown` (the profiles, the library or the snippet
layers changed while they were read: every `state` is then `unknown` too;
list again). It tells whether a change is blocked, not that one will succeed:
each change checks again for itself. Treat a value you do not know as blocked. The GUI
reads this form.

**Stability:** 🔒 **Stable** — fields may be added compatibly.

---

### `wayexpand group list --json [config]`

`{"schema": 1, "config": PATH, "groups": [{"name", "snippets", "enabled"}]}`.
Groups appear in first-use order, followed by switched-off groups that no
snippet uses (with `snippets: 0`). `group enable|disable|toggle NAME` edits
`settings.disabled_groups` atomically, keeping the file's formatting, and
refuses a name that is neither used nor listed.

**Stability:** 🔒 **Stable** — fields may be added compatibly.

---

### `wayexpand list --json [config]`

Lists all configured expansions and hotkeys.

**Output shape:**
```json
{
  "config": "/home/user/.config/wayexpand/expansions.toml",
  "count": 12,
  "hotkey_count": 3,
  "expansions": [
    {
      "trigger": ";email",
      "replacement": "user@example.com",
      "description": "Personal email",
      "enabled": true,
      "tags": ["contact"],
      "match_mode": "word-boundary",
      "app_filter": [],
      "command": null,
      "propagate_case": false,
      "category": "Personal"
    }
  ],
  "hotkeys": [
    {
      "chord": "Ctrl+Alt+M",
      "description": "Standup template",
      "command": {
        "program": "/usr/bin/cat",
        "args": ["/home/user/templates/standup"],
        "timeout_ms": 5000,
        "cache_ms": 0
      },
      "enabled": true
    }
  ]
}
```

**Field stability:**
- `config` (string): Path to configuration file
- `count` (int): Number of expansions
- `hotkey_count` (int): Number of hotkeys
- `expansions` (array): Full expansion configurations (see TOML schema below)
- `hotkeys` (array): Full hotkey configurations

**Note:** `expansions` and `hotkeys` contain the complete configuration objects; their schema is covered by TOML config stability guarantees.

**Stability:** 🔒 **Stable** — top-level counts and paths stable; contents follow config schema stability

---

### `wayexpand search --json <query> [config]`

Searches expansions by trigger, description, and tags.

**Output shape:**
```json
{
  "query": "email",
  "config": "/home/user/.config/wayexpand/expansions.toml",
  "count": 2,
  "expansions": [
    {
      "trigger": ";email",
      "replacement": "user@example.com",
      "description": "Personal email",
      "enabled": true,
      "tags": ["contact"],
      "match_mode": "word-boundary",
      "app_filter": [],
      "command": null,
      "propagate_case": false,
      "category": "Personal"
    }
  ]
}
```

**Field stability:**
- `query` (string): The search query (echoed back)
- `config` (string): Path to configuration file
- `count` (int): Number of matching expansions
- `expansions` (array): Matching expansion objects

**Stability:** 🔒 **Stable** — same as `list` output

---

### `wayexpand schema`

Prints the stable, machine-readable TOML configuration shape for editor and
authoring integrations. `schema_version` changes only when the top-level
contract changes; `Config` remains authoritative for defaults and validation.
`json_schema` names the published JSON Schema. Field lists come from that
schema, which tests keep identical to the fields the parser accepts.

With `--json-schema`, prints that JSON Schema (draft 2020-12) instead. It
matches `schemas/wayexpand-config.schema.json`; new fields, enum values and
descriptions may be added compatibly.

**Stability:** 🔒 **Stable** — schema version and type/field names are stable;
new fields may be added compatibly.

---

### `wayexpand ibus status --json`

Checks the IBus route link by link and reports recent engine activity. It
contains no typed text, triggers, or replacements. Exit code 0 when `ready`
is true, 1 otherwise. The IBus-route JSON object has `schema: 4`; this version
distinguishes replacement-context observations from unverified output emission
and changes `ready` to mean operationally
verified rather than merely free of hard failures.

- `ready` (bool): operational readiness is fully verified and no second
  capture route expands in the same apps. Configuration alone is not enough.
- `configuration_readiness` and `operational_readiness` (strings): each is
  `pass`, `warn`, `fail`, `unknown`, or `skip`. Unknown evidence is never
  treated as success. `operational_readiness` remains unverified until there
  is evidence from a normal text field and the target insertion has been
  independently confirmed.
- `desktop` (string): `kde-wayland`, `gnome`, `other-wayland`, `x11`, or
  `unknown`.
- `checks` (array): in order, objects with a stable `id` (`tools`, `daemon`,
  `desktop`, `component`, `manifest`, `registered`, `selected`, `consent`,
  `engine`, GNOME session/source checks, `field-input`, `surrounding-text`,
  and `target-insertion`),
  `title`, `state` (`pass`, `warn`, `fail`, `unknown`, or `skip`), `detail`,
  `problem_id` (stable diagnostic ID or null), `fix` (string or null), and
  `install_package` (object or null; additive). `install_package` is set only
  on a failed `tools` check whose fix is installing the missing `ibus`
  command on a recognized distribution: `manager` (`apt`, `dnf`, `pacman`, or
  `zypper`), `package` (`ibus`), and `command` (the exact command line).
  Consumers should act on this object rather than parse `fix`.
  Component registration failures use `WX-IBUS-001`, an unselected engine
  uses `WX-IBUS-002`, replacement refusal uses `WX-POLICY-001`, conflicting
  Plasma Wayland toolkit overrides use `WX-IBUS-TOOLKIT-001`, an unavailable KWin IBus
  Wayland bridge uses `WX-KWIN-IBUS-001`, and GNOME session/source
  failures use `WX-GNOME-SESSION-001`, `WX-GNOME-IM-001`, or
  `WX-GNOME-IM-002`. The component checks read the running
  ibus-daemon's own `IBUS_COMPONENT_PATH`, not the caller's.
  Runtime input and insertion checks use `WX-IBUS-003` when no normal-field
  input was observed, `WX-IBUS-008` when keys reached IBus but the field did
  not provide usable surrounding text for safe replacement, `WX-IBUS-005` for a recorded output failure,
  `WX-IBUS-006` for replacement actions whose target effect is unverified,
  and `WX-IBUS-007` when no insertion was observed in the current engine
  session. These distinctions are evidence states, not claims that a specific
  application received or displayed the text. `WX-IBUS-RELOAD-001` indicates
  that a configuration generation could not be handed off to the factory and
  every live context atomically; diagnostics include published/requested
  generations and stale-context counts.
- `first_failure` (string or null): the `id` of the first failed check.
- `readiness` (object): booleans for each separate condition —
  `component_installed`, `registered`, `ibus_running`, `selected`,
  `engine_running`, `text_received` (a normal field sent keys),
  `replacement_context_received` (a normal field supplied nonempty
  surrounding text), and `output_emitted_unverified` (IBus emitted replacement
  actions at least once since the engine started). This input evidence is
  independent of the client's advertised surrounding-text capability and
  does not imply that replacement succeeded or appeared in the target. It is
  aggregate across recent fields: IBus telemetry does not
  record application identity, so `text_received` cannot certify a browser or
  any other particular client.
- `activity` (object or null): the engine's published status: `live`, `pid`,
  `version`, `engines`, `totals` (`focus_ins`, `keys`, `expansions`,
  `refusals`, `output_failures`), and `recent_fields` (up to 8, newest last)
  with `content_type` (`unknown`, `normal`, `sensitive`), `terminal_purpose`
  (the field reported the terminal input purpose; absent from older engines),
  `terminal_preedit_active` (for a terminal field, whether
  `ibus_terminal_preedit` was on; `null` for other fields and from older
  engines),
  `surrounding_capability`, `surrounding_reports`, `surrounding_nonempty`,
  `keys`, `keys_without_capture`, `keys_owned_by_evdev` (keys IBus left to
  the app-scoped evdev route; absent from older engines), `expansions`,
  `refusals` (counts for
  `no_surrounding_capability`, `surrounding_text_empty`,
  `surrounding_text_unknown`, `surrounding_text_mismatch`, `policy`, and the
  additive `multiline_consent` and `preedit_unsupported`),
  `last_refusal`, and a derived `verdict` (`output-emitted-unverified`,
  `replacement-context-observed`,
  `no-content-type`, `sensitive`, `no-surrounding-text`, `text-mismatch`,
  `refused-by-policy`, `multiline-consent-required` (additive),
  `snippet-unsupported-in-preedit` (additive), `idle`,
  `handled-by-evdev-route`) with an
  `explanation`. A focused field whose keys all went to the evdev route is not
  used to judge `surrounding-text`.
- `other_route` (object): `scope` (`none`, `app-scoped`, `control-only`,
  `everywhere`, `unknown`) of a running WayExpand capture daemon, from its
  `terminal_apps_only` status field, with `state`, `detail`, and `fix`. A
  daemon that expands `everywhere` while IBus is active fails readiness,
  because snippets would expand twice.

The engine publishes the `activity` data at
`$XDG_RUNTIME_DIR/wayexpand-ibus-status.json` (mode 0600, schema 2); reload
diagnostics include an outcome (`unchanged`, `applied`, `rejected`, or
`retry-pending`), requested and effective generations, and a content-free error
identifier when the attempt fails. Readers ignore files that are not private
to the user.

**Stability:** 🧪 **Experimental** — check `id`s and `state` values are
stable; details and fixes are human-facing text.

### `wayexpand doctor --json [config]`

Diagnostic output suitable for health checks and monitoring systems.

**Output shape:**
```json
{
  "healthy": true,
  "wayland": true,
  "desktop": "KDE Plasma",
  "config": {
    "path": "/home/user/.config/wayexpand/expansions.toml",
    "valid": true,
    "error": null
  },
  "control_socket": {
    "path": "/run/user/1000/wayexpand.sock",
    "configured": true,
    "exists": true
  },
  "daemon": {
    "session_capabilities": {
      "end_to_end_certified": false,
      "capture": { "status": "active-shared", "summary": "...", "details": "...", "next_steps": ["..."] },
      "injection": { "status": "active", "summary": "...", "details": "...", "next_steps": ["..."] },
      "focus_tracking": { "status": "exact-window-tracked", "summary": "...", "details": "...", "next_steps": ["..."] },
      "window_tracker_lifecycle": { "state": "connected", "reconnect_attempts_total": 0, "disconnects_total": 0, "last_failure_reason": "none", "last_connected_unix": 1794268800, "reconnect_backoff_ms": 0 },
      "password_field_protection": { "status": "unavailable", "summary": "...", "details": "...", "next_steps": ["..."] },
      "replacement_assurance": { "status": "best-effort", "summary": "...", "details": "...", "next_steps": ["..."] }
    }
  },
  "production_readiness": {
    "status": "limited",
    "certified": false,
    "live_route": true,
    "capabilities": {
      "exclusive_capture": false,
      "sensitive_field_detection": false,
      "composition_awareness": false,
      "local_compose_tracking": false,
      "key_passthrough": false,
      "exact_window_identity": true,
      "atomic_replacement": false,
      "full_unicode": false
    },
    "blockers": [
      "exclusive keyboard capture",
      "sensitive-field detection",
      "external IME/preedit awareness",
      "key pass-through",
      "atomic replacement",
      "full Unicode injection",
      "reviewed compositor/client certification evidence"
    ]
  },
  "action_broker": {
    "required": true,
    "named_action_count": 1,
    "socket": {"path": "/run/user/1000/wayexpand-broker.sock", "exists": true, "valid": true},
    "service": {"unit": "wayexpand-action-broker.service", "active": true},
    "healthy": true
  },
  "policy": {
    "path": "/etc/wayexpand/policy.toml",
    "exists": false,
    "policy": {
      "valid": true,
      "require_absolute_commands": false,
      "require_atomic_replace": false,
      "require_exclusive_capture": false,
      "minimum_replacement_guarantee": null,
      "require_sensitive_focus": false,
      "require_composition_aware": false,
      "is_active": false
    }
  },
  "backends": [
    {
      "kind": "input-method-v2",
      "state": "Implemented",
      "detail": "probe implemented; exclusive-grab integration is opt-in"
    },
    {
      "kind": "wlroots-virtual-keyboard",
      "state": "Implemented",
      "detail": "output implemented; requires compositor protocol probe"
    }
  ],
  "protocol_probes": {
    "input_method_v2": {"status": "unavailable", "detail": "input-method-v2 manager and Wayland seat probe"},
    "wlroots_virtual_keyboard": {"status": "available", "detail": "zwp_virtual_keyboard_manager_v1 probe"},
    "kwin_window_tracker": {"status": "available", "detail": "KWin scripting D-Bus probe"},
    "compositor_ipc_window_tracker": {"status": "not_applicable", "detail": "Sway, Hyprland or niri IPC socket probe"},
    "cosmic_window_tracker": {"status": "not_applicable", "detail": "COSMIC toplevel-info and ext-foreign-toplevel-list probe"},
    "wlr_toplevel_window_tracker": {"status": "not_applicable", "detail": "wlr-foreign-toplevel-management probe"},
    "x11_window_tracker": {"status": "not_applicable", "detail": "X11 EWMH _NET_ACTIVE_WINDOW probe"}
  },
  "automatic_selection": {
    "source": "stdin",
    "backend": "libei",
    "reason": "conservative default: stdin + libei (readable evdev is available but disabled by default)",
    "ready": false
  },
  "setup_recommendation": {
    "mode": "recommended",
    "backend": "ibus",
    "label": "IBus",
    "detail": "toolkit-aware committed text",
    "ready": true
  },
  "feature_support": {
    "ime_preedit": {
      "status": "unsupported",
      "detail": "Only committed text is processed; finish IME, dead-key, or Compose composition before typing a trigger."
    },
    "app_filter": {
      "status": "kwin_or_gnome_extension",
      "detail": "Focused-window tracking is provided by the KWin bridge on KDE Plasma, by the WayExpand GNOME Shell extension, which is runtime-gated on GNOME Shell 46, 48, 50, and 51, and by compositor trackers on Sway, Hyprland, niri, labwc, Wayfire and X11; filtered snippets fail closed when tracking is unavailable, and always on COSMIC."
    }
  },
  "capture_readiness": {
    "state": "available-to-try",
    "detail": "a protocol or IBus probe succeeded; live client typing is not verified",
    "end_to_end_verified": false
  }
}
```

**Field stability:**
- `healthy` (bool): Host readiness: valid config and policy, active display session, an available automatic or recommended setup route, valid control-socket path when configured, required broker healthy, daemon output not stalled, insertion not blocked, and cleanup queue not degraded. If IBus is selected, an actionable stable IBus route problem also makes this false. An unselected optional IBus route and unverified per-field activity do not fail host health; this flag does not certify real-app insertion.
- `wayland` (bool): Wayland session detected
- `desktop` (string): Detected desktop/compositor identity used to bind certification evidence to the session actually probed (for example, `KDE Plasma`, `GNOME`, `Sway/wlroots`, or `Hyprland/wlroots`). `unknown` is not certifiable.
- `config.path` (string): Configuration file path
- `config.valid` (bool): Configuration syntax valid
- `config.error` (string|null): Error message if invalid (safe summary, not a stack trace)
- `control_socket.path` (string|null): Socket path (null if WAYEXPAND_SOCKET and XDG_RUNTIME_DIR both unset)
- `control_socket.configured` (bool): Socket path available (either env var or XDG_RUNTIME_DIR)
- `control_socket.exists` (bool): Socket file exists on filesystem
- `control_socket.valid` (bool): Existing path is a user-owned, non-group/world-accessible Unix socket
- `daemon.insertion` (object): Insertion assurance from the daemon status: `assurance`, `compatibility_mode`, `focus`, `refused_total`, `last_refusal` (null when none), and `explanation` (a plain-language description of the guarantee). A `blocked` route makes `healthy` false and adds a `production_readiness` blocker. Added with status schema 8.
- `daemon.session_capabilities` (object): Current daemon-reported status for `capture`, `injection`, `focus_tracking`, `window_tracker_lifecycle`, `password_field_protection`, and `replacement_assurance`. Capability checks have a `status`, `summary`, `details`, and actionable `next_steps`. `window_tracker_lifecycle` exposes sanitized tracker state, reconnect/disconnect counters, last failure category, last successful connection time, and retry delay; it contains no focused-app identity or window title. Capture/injection report live route state; focus and password-field reporting distinguish absent support from unavailable/unknown data. `end_to_end_certified` remains false because live protocol capabilities are not real-client certification. The report is also present when the daemon is unavailable, with checks marked unavailable or unknown. When the running daemon is the control service (it reads no keyboard; source `stdin`) beside a selected IBus route, `service_role` is `ibus-control-companion` and `capture`, `password_field_protection` and `replacement_assurance` describe the IBus engine (`ibus-engine`, `ibus-content-type`, `ibus-surrounding-text`), since that service only types quick insert and hotkey output; its keystroke route refusing to erase then does not make `healthy` false. Added in CLI 1.3.7.
- `daemon.output` (object): Output-route health from the daemon status: `health`, `uncertain_transactions_total`, `retiring_workers`, `stalled_ms`, and `recovery` (restart guidance naming the running unit when `health` is `stalled`, otherwise null). A stalled route makes `healthy` false and adds a `production_readiness` blocker.
- `production_readiness` (object): Derived safety summary for the connected daemon route. `status` is `unavailable`, `limited`, or `uncertified`; `certified` remains false until reviewed compositor/client evidence is collected. `blockers` names each missing guarantee rather than inferring readiness from daemon connectivity.
- `production_readiness.capabilities` (object): Negotiated live-route guarantees for exclusive keyboard capture, sensitive-field detection, external IME/preedit awareness, local dead-key/Compose tracking, key pass-through, exact window identity, atomic replacement, and full Unicode injection. Exclusive capture and atomic replacement are separate guarantees. External IME/preedit awareness is separate and is not implied by local composition tracking.
- `action_broker` (object): Named-action runtime dependency status; `required` is false when the configuration has no named actions, and `healthy` is required for doctor health when it is true
- `action_broker.socket` (object): Broker socket path and ownership/permission probe
- `action_broker.service.active` (bool): Whether the packaged user service is active
- `policy` (object): Organization-policy validation result from the same secure loader used by the daemon
- `policy.policy.require_absolute_commands` (bool): Whether command programs must use absolute paths; in audit mode this is reported but not enforced
- `policy.policy.require_atomic_replace` (bool): Whether startup requires a protocol-level atomic replacement capability; enforced only when `safe_mode` is true
- `policy.policy.require_exclusive_capture` (bool): Whether startup requires the input source to intercept physical keys before they reach the application; independent of atomic replacement and enforced only when `safe_mode` is true
- `policy.policy.minimum_replacement_guarantee` (string|null): Minimum replacement guarantee the selected injector must provide: `"best-effort"`, `"verified"`, or `"atomic"`; null when unset; enforced only when `safe_mode` is true
- `policy.policy.require_sensitive_focus` (bool): Whether startup requires an input source that reports password/sensitive-field focus; enforced only when `safe_mode` is true
- `policy.policy.require_composition_aware` (bool): Whether startup requires an input source that reports active external IME/preedit composition; local dead-key/Compose tracking does not satisfy it, and enforcement is active only when `safe_mode` is true
- `policy.policy.effective` (object): Effective organization-policy view. Each control exposes `configured`, `effective`, and a status (`enforced`, `audit_only`, `configured_non_enforcing`, or `not_configured`); the object also lists known unsupported controls and states when current-session capability assessment is still required
- `policy.policy.require_verified_insert_target` (bool): Whether explicit inserts must name the exact focused window (`insert --verified` or the picker); enforced only when `safe_mode` is true
- `policy.policy.disable_control_socket_mutations` (bool): Whether the daemon refuses all state-changing control-socket commands; enforced regardless of `safe_mode`
- `backends` (array): Available backends
  - `kind` (string): One of "input-method-v2", "evdev", "libei", "wlroots-virtual-keyboard", "uinput", "xtest", "clipboard", "window-tracker"
  - `state` (string): One of "Implemented", "Available", "Unavailable", "NotImplemented", "RequiresPermission", or "ActionRequired" (the `BackendState` enum in `crates/core/src/backend.rs`). `RequiresPermission` means an operating-system or portal grant is needed. `ActionRequired` means a setup/configuration step remains; it does not imply a permission grant. Consumers should use the separate fields when present.
  - `implementation` (string): One of "Implemented" or "NotImplemented".
  - `availability` (string): One of "Detected", "Unavailable", or "Unknown". An `ActionRequired` state leaves availability `Unknown` until setup is completed.
  - `permission` (string): One of "Granted", "Required", or "NotApplicable". `ActionRequired` maps to `NotApplicable`.
  - `policy_allowed` (bool|null): Whether the shared organization policy
    permits this selectable backend; null for input sources, trackers, and
    unshipped entries that are not directly governed as output backends.
  - `detail` (string): Human-readable details (e.g., reason for unavailability)
- `protocol_probes` (object): Bounded, non-interactive compositor protocol
  probes performed for this report. Each entry has a stable `status` of
  `available`, `unavailable`, or `not_applicable`, plus a human-readable
  `detail`. These report protocol availability only; they do not imply
  keyboard capture, safe sensitive-field behavior, or end-to-end certification.
- `automatic_selection` (object): The daemon's shared source/backend resolver result; `ready` is false for the conservative stdin-only fallback.
- `setup_recommendation` (object): The route Recommended mode would configure, chosen by the shared route planner from current capabilities, organization policy, and certification status (certified routes first, then input-method-v2 with libei key pass-through, then IBus). It may be an experimental route; it is never a raw-input (evdev) route.
- `route_plan` (object): The full route order from the same planner, including each route's stable `id`, `standing` (`recommended`, `available`, `requires-consent`, `blocked-by-policy`, or `unavailable`), explanation `reason`, capture and injection methods, catalog certification status, trigger precondition, output transaction type, application-result observability, and whether sensitive-field protection is certified. Trigger preconditions do not imply atomic output; accepted output does not prove that the application changed its document. Each route also contains a normalized `assessment` with independent `installed`, `supported`, `authorized`, and `connected` evidence (`yes`, `no`, `unknown`, or `requires_action`), `policy_allowed`, `certified`, `requires_user_action`, and explicit limitations. The optional `portal` assessment separates provider-candidate discovery from implementation/interface availability, authorization, direct socket configuration, EIS connection, negotiated injection, and verified injection. Desktop-name discovery is only a candidate hint. This is an additive field; availability and catalog certification are distinct claims.
- `gnome_window_tracker` (object or null): `null` outside GNOME. On GNOME: `uuid`, `installed_path` (the copy GNOME Shell loads, user copy first), `installed_matches_bundled`, `state` (`active`, `inactive`, `error`, `out-of-date`, `not-loaded`, `other`, or `shell-unavailable`), `user_extensions_enabled`, `ready`, `detail`, and `fix`. `build_identity` reports the bundled, on-disk, and live extension identities, whether on-disk metadata matches the extension JavaScript, and `runtime_state` (`current`, `logout-required`, `update-required`, `invalid-on-disk`, `unavailable`, or `not-running`). The live identity comes from the currently loaded Shell extension metadata, so replacing files cannot make an older loaded instance appear current. Additive.
- `fcitx5` (object): the optional Fcitx5 direct-commit bridge, probed without D-Bus auto-start. `state` is `unknown` (no session bus), `fcitx5-not-running`, `bridge-missing`, `available` (bridge loaded, setting off), `enabled-unused` (setting on, but the daemon's output route is not libei), or `in-use`. Also `setting_enabled`, `fcitx5_running` (boolean or null), `bridge_build_id` (string or null), `detail` and `next` (strings or null). Informational: it never makes doctor unhealthy. Additive.
- `config_watcher` (object): `state` (the daemon's `config_watcher` status value: `active`, `partial`, `polling`, `starting`, or `unknown`), `degraded` (true while `partial` or `polling`), and `detail`. Informational: it never makes doctor unhealthy, since edits still apply through the integrity poll and `wayexpand reload`. Additive.
- `ibus` (object): `installed` (bool, IBus' live registry lists the engine), `status`, and `route`, which has the same shape as `wayexpand ibus status --json` (below). Additive.
- `capture_readiness` (object): Non-invasive source/output readiness after organization-policy filtering across IBus, libei, wlroots, input-method-v2, and optional evdev. `state` is one of `available-to-try`, `authorization-required`, `permission-required`, `not-probed`, or `unavailable`; `permission-required` means inaccessible input event nodes may need an explicit active-seat permission change, not that a keyboard was confirmed. Raw capture remains opt-in and never receives permissions automatically. `end_to_end_verified` remains false until a compositor/client certification harness supplies evidence. `keyboard_access` reports raw `/dev/input` keyboard access on the selected seat: `available`, `partial` (some keyboards are readable but another confirmed keyboard is not, so typing on it never expands), `partial_unverified` (some keyboards are readable and another inaccessible input device could not be identified; it may be a keyboard that never expands), `permission_required`, `detection_incomplete`, or `none`. `raw_capture_route_selected` (boolean) is true when the running daemon captures through evdev or, with no daemon running, when `wayexpand-evdev.service` is enabled; human doctor output prints the partial-access warning only then, because IBus and input-method routes do not read `/dev/input`.
- `feature_support` (object): Product-wide integration limits, separate from backend probes. `ime_preedit.status` is `unsupported`; `app_filter.status` is `kwin_or_gnome_extension` (KWin on KDE Plasma, the WayExpand GNOME Shell extension on runtime-gated GNOME Shell 46, 48, 50, and 51; it was `kwin_only` before GNOME support; the value was kept when the Sway, Hyprland, niri, labwc, Wayfire and X11 trackers were added, which `detail` names). These are implementation-scope statements, not compositor certification.
- `capabilities` (array): Backend feature contracts, including explicit `limitations` that consumers must display rather than infer away.

The graphical diagnostics view uses the same IBus installation probe as the
CLI and labels protocol implementations as warnings until their runtime
availability is detected; an implemented backend is not displayed as a
certified or ready path. It also uses the shared secure organization-policy
loader and explicitly reports an invalid policy as a daemon-startup blocker.

**Stability:** 🔒 **Stable** — guaranteed to include `healthy`, `config`, `control_socket`, `backends`; new backend states may be added

**Usage example (systemd health check):**
```bash
#!/bin/bash
# systemd ExecStartPost health check
wayexpand doctor --json | jq -e '.healthy' >/dev/null || exit 1
```

---

### `wayexpand status --json`

Current daemon status (requires running daemon). This wraps the daemon's
plain-text control-socket status response (`response` is its first line;
every subsequent `key=value` line becomes a field, with `true`/`false`
parsed as JSON booleans and nonnegative integer values parsed as JSON numbers)
rather than a purpose-built schema. The CLI adds `client_commit`,
`client_version`, `daemon_build_matches_client`, and `daemon_build_warning`
to make build skew visible; text output prints the same warning to stderr.
Exact source-tree identity is preferred over a commit-only comparison; unknown
build identity or a status protocol mismatch is reported as unverifiable.
The optional `sandbox_security` object contains direct `/proc` and syscall
probes from the daemon process for `wayexpand doctor --security`; older daemons
omit it, and this optional additive field does not change the status schema.
The content-free `window_tracker_updates_total`, `window_context_available`,
`window_app_id_available`, `window_process_executable_available`, and
`window_process_name_available` fields
distinguish a tracker that has delivered no focus report from one that reported
a window without a desktop application ID. KWin may provide an authenticated
same-user executable identity when its desktop ID is absent. If executable
inspection is denied, an explicitly configured lower-assurance process-name
identity may be available. Executable identity is available only to exact
`process_executable_exact:/absolute/path` filters; process name identity is
available only to exact `process_name_exact:<name>` filters and can be changed
by the application. Neither satisfies ordinary app-ID filters. Status exposes
only their presence, never the path, name, ID, or window title.

`daemon_commit` identifies the source revision, and `daemon_version` identifies
the exact source-tree build. Dirty development builds include a short digest of
tracked and untracked build inputs in the version, so two binaries from the
same commit but different working-tree edits do not appear identical. New
clients prefer exact version matching; they use commit matching for older clean
daemons that do not report `daemon_version`. A dirty client cannot treat a
legacy same-commit daemon as verified. Builds without Git metadata report
`unknown`; an unknown commit never counts as a commit match.

`daemon_instance_id` changes whenever the daemon process starts. The
content-free `config_fingerprint` identifies the effective validated
configuration currently loaded. Setup uses both to ensure that a retained
first-expansion trial is accepted only by the process and configuration that
performed its test.

**Output shape:**
```json
{
  "response": "running",
  "source": "input-method",
  "backend": "input-method-v2",
  "route_id": "input-method-v2",
  "backend_mode": "unknown",
  "status_schema": 44,
  "daemon_commit": "example-commit",
  "daemon_version": "<VERSION>-dev+example-commit",
  "daemon_instance_id": "1234-1762388212345678900",
  "client_commit": "example-commit",
  "client_version": "<VERSION>-dev+example-commit",
  "daemon_build_matches_client": true,
  "daemon_build_warning": null,
  "state": "connected",
  "route_available": true,
  "matching_available": true,
  "matching_unavailable_reason": "none",
  "paused": false,
  "config": "/home/user/.config/wayexpand/expansions.toml",
  "config_state": "ok",
  "config_active_path": "/home/user/.config/wayexpand/expansions.toml",
  "config_fingerprint": "sha256:<effective-config-digest>",
  "config_generation": 1,
  "config_enabled_expansions": 12,
  "config_disabled_expansions": 0,
  "config_generate_only_expansions": 3,
  "capture_sensitive_focus": true,
  "capture_exclusive": true,
  "capture_reliable_key_state": true,
  "capture_key_passthrough": false,
  "capture_composition_aware": false,
  "capture_local_compose_aware": true,
  "capture_layout_aware": true,
  "window_tracker_connected": true,
  "window_tracker_state": "connected",
  "window_tracker_updates_total": 12,
  "window_context_available": true,
  "window_app_id_available": true,
  "window_process_executable_available": false,
  "window_tracker_reconnect_attempts_total": 0,
  "window_tracker_disconnects_total": 0,
  "window_tracker_last_failure_reason": "none",
  "window_tracker_last_connected_unix": 1794268800,
  "window_tracker_reconnect_backoff_ms": 0,
  "window_identity_exact": true,
  "inject_atomic_replace": true,
  "inject_full_unicode": true,
  "inject_cursor_reposition": false,
  "inject_key_passthrough": false,
  "inject_insertion_mode": "input-method-v2 text",
  "inject_max_text_chars": 0,
  "inject_expected_throughput_chars_per_sec": 0,
  "command_worker_threads": 0,
  "hotkey_worker_threads": 0,
  "command_queue_depth": 0,
  "command_in_flight": 0,
  "expansion_command_queue_depth": 0,
  "expansion_command_in_flight": 0,
  "hotkey_queue_depth": 0,
  "hotkey_in_flight": 0,
  "command_queue_rejected_total": 0,
  "command_timeout_total": 0,
  "command_cancelled_total": 0,
  "command_failure_total": 0,
  "action_broker": {
    "required": false,
    "named_action_count": 0,
    "socket": {"path": null, "exists": false, "valid": false},
    "service": {"unit": "wayexpand-action-broker.service", "active": false},
    "healthy": true
  },
  "injection_latency_sample_count": 0,
  "injection_latency_window_count": 0,
  "injection_latency_mean_us": 0,
  "injection_latency_p50_us": 0,
  "injection_latency_p95_us": 0,
  "injection_latency_p99_us": 0,
  "injection_latency_dropped_total": 0,
  "injection_latency_profile_dropped_total": 0,
  "injection_latency_profiles": {},
  "output_interrupt_to_backend_return_sample_count": 0,
  "output_interrupt_to_backend_return_window_count": 0,
  "output_interrupt_to_backend_return_p50_us": 0,
  "output_interrupt_to_backend_return_p95_us": 0,
  "output_interrupt_to_backend_return_p99_us": 0,
  "output_interrupt_to_backend_return_dropped_total": 0,
  "matcher_latency_sample_count": 0,
  "matcher_latency_window_count": 0,
  "matcher_latency_dropped_total": 0,
  "matcher_latency_p50_us": 0,
  "matcher_latency_p95_us": 0,
  "matcher_latency_p99_us": 0,
  "usage_flush_max_duration_us": 0,
  "usage_flushes_total": 0,
  "usage_serialized_bytes_total": 0,
  "usage_directory_sync_failures_total": 0,
  "usage_flush_failures_total": 0,
  "usage_queue_rejected_total": 0,
  "usage_worker_failures_total": 0,
  "usage_events_recorded_total": 0,
  "usage_events_persisted_total": 0,
  "usage_events_dropped_total": 0,
  "clipboard_worker_threads": 1,
  "clipboard_reads_in_flight": 0,
  "clipboard_reads_total": 0,
  "clipboard_read_failures_total": 0,
  "clipboard_deadline_misses_total": 0,
  "clipboard_read_max_duration_us": 0,
  "output_health": "ok",
  "output_uncertain_total": 0,
  "output_partial_total": 0,
  "partial_write_total": 0,
  "output_retiring_workers": 0,
  "output_stalled_ms": 0,
  "backend_shutdown_workers_active": 0,
  "backend_shutdown_workers_started_total": 0,
  "backend_shutdown_workers_acknowledged_total": 0,
  "backend_shutdown_workers_timed_out_total": 0,
  "backend_shutdown_workers_failed_total": 0,
  "insertion_assurance": "verified",
  "replacement_assurance": "verified",
  "compatibility_mode": "off",
  "focus_assurance": "protocol",
  "output_refused_total": 0,
  "output_last_refusal": "none",
  "output_unsupported_total": 0,
  "output_last_unsupported": "none",
  "recent_expansion_failures": [],
  "recent_expansion_outcomes": [],
  "suppressed_expansions_total": 0,
  "terminal_apps_only": false,
  "profile_assignments_unavailable": false,
  "capture_app_scope_state": "unrestricted",
  "raw_capture_fallback_enabled": false,
  "raw_capture_app_count": 0,
  "terminal_paste": "off",
  "terminal_paste_total": 0,
  "terminal_paste_fallbacks_total": 0,
  "terminal_paste_unread_total": 0,
  "terminal_paste_last_failure": "none",
  "input_events_total": 42,
  "output_reconnect_total": 0,
  "input_reconnect_total": 0,
  "input_connection_failures_total": 0,
  "output_connection_failures_total": 0,
  "input_overflow_total": 0,
  "evdev_quarantined_events_total": 0,
  "evdev_keyboard_access": "unknown",
  "input_method_boundary_discarded_key_presses_total": 0,
  "control_rejected_total": 0,
  "memory_rss_kib": 18432,
  "memory_high_water_kib": 20480
}
```

**Field stability:**
- `response` (string): The control socket's status line, e.g. `"running"`
- `source` (string): Active input source (`"input-method"`, `"stdin"`, `"evdev"`, ...)
- `backend` (string): Active output backend (`"input-method-v2"`, `"wlroots-virtual-keyboard"`, `"libei"`, ...)
- `route_id` (string): Canonical capture/injection route ID from the shared route catalog; `"stdin-test"` identifies the stdin harness, and `"unknown"` means the active pair has no catalog entry. Consumers should use this field instead of reconstructing route identity from `source` and `backend`.
- `backend_mode` (string): Negotiated backend capability detail. Libei reports either `"ei_text (UTF-8 insertion)"` or `"ei_keyboard keysym fallback (12ms key pacing)"`; it is `"unknown"` before a backend has negotiated a mode or for backends without submodes.
- `sandbox_security` (object, optional): Live in-process evidence for namespace IDs, seccomp/NoNewPrivs, socket address-family probes, read-only mounts, proc restrictions, W^X, personality and SUID-bit probes, resource limits, and cgroup limits. It reports effective process state, not unit-file intent. See [SECURITY](../SECURITY.md#effective-sandbox-inspection).
- `status_schema` (integer): Version of the daemon status contract. Certification requires a matching schema before treating runtime capabilities as current; missing or different values mean the daemon should be restarted/updated. Schema 11 adds canonical `route_id`; schema 12 adds usage-event recorded, persisted, and dropped counters; schema 13 adds precise `replacement_assurance`; schema 14 adds matcher-latency dropped-sample reporting; schema 15 adds aggregate and per-mode output-latency dropped-sample reporting; schema 16 adds capture_layout_state; schema 17 adds command cgroup cleanup health; schema 18 adds `output_partial_total`, distinguishing partial insertion from other outcomes whose target effect is unknown; schema 19 adds background connection-worker lifecycle counters and the daemon-context command containment self-test result; schema 20 adds effective route/matching availability, command-worker counts, suppressed-expansion totals, and input/output connection-attempt failure totals; schema 21 adds a distinct partial-write counter and confirmed per-transaction erase/insert progress; schema 22 adds active, acknowledged, timed-out, and failed backend-shutdown worker counters; schema 23 adds `matching_unavailable_reason`; schema 24 adds `replacement_not_admitted` so status reflects when the output safety guard refuses replacement; schema 26 adds `terminal_apps_only`; schema 27 adds the content-free `input_events_total` counter and opaque transaction IDs in bounded output traces; schema 28 adds the active config path/generation, successful reload times, enabled/disabled expansion counts, and sanitized reload-validation failure fields; schema 29 adds per-route connection lifecycle state, timestamps, reason categories, backoff, output-acknowledgment time, bounded diagnostic counters, and output queue latency percentiles; schema 30 adds sanitized compositor window-tracker lifecycle fields; schema 31 distinguishes keyboard-matchable expansions from enabled generate-only templates; schema 32 reports whether the app-scoped raw-capture fallback is active and its effective app-ID count without exposing the configured IDs; schema 33 reports whether the focused app is allowed by the daemon's capture scope without exposing its identity; schema 34 adds content-free evdev raw-key counts and counts keys whose translation was refused because the active layout was unavailable; schema 35 adds a distinct counter for command work cancelled because its input context became stale, separate from command failures and timeouts; schema 37 adds a content-free window identity-source category (`resource-class`, `desktop-file-name`, `resource-name`, `compositor-identity-only`, or `unavailable`) for diagnosing fail-closed app scoping without exposing identity values; schema 38 removes legacy output-acknowledgment aliases whose names implied successful insertion into the client document; schema 39 distinguishes window-context, app-ID, and process-executable availability; schema 40 makes terminal-only matching unavailable when focus is unknown or outside the configured app scope; schema 41 adds the verified insert-only route state; schema 42 reports lower-assurance process-name identity separately from app IDs and executable paths, for explicit `process_name_exact:` scoping only; schema 43 adds the sanitized `window_process_identity_state` category to explain why KWin could not resolve an exact executable identity; schema 44 adds terminal paste mode and content-free clipboard transfer counters; schema 45 adds the content-free active paste destination class so terminal tests can confirm that focus actually qualifies for terminal paste; schema 46 adds `evdev_stale_key_events_total`; schema 47 adds `terminal_paste_shortcut`; schema 49 adds `profile_assignments_unavailable`, set while no valid application profile assignment file has been read, so matching is paused in every application until it is repaired.
- `state` (string): Backend connection state (e.g. `"connected"`, `"reconnecting"`)
- `route_available` (bool): `true` only when capture is connected, evdev has a current layout snapshot when applicable, and an output route advertises replacement support. This is capability/connectivity status; a route can be available while the output safety guard refuses replacement.
- `matching_available` (bool): `true` when `route_available` is true, the output safety guard admits replacement, matching is not paused, the active configuration is healthy, and any terminal-only application scope currently authorizes the focused application.
- `matching_unavailable_reason` (string): Stable reason code for matching/output availability: `none`, `capture_disconnected`, `keyboard_layout_unavailable`, `replacement_route_unavailable`, `replacement_not_admitted`, `paused`, `configuration_unhealthy`, `organization_policy_route_incompatible`, `application_scope_unknown`, `application_scope_denied`, or `profile_assignments_unavailable` (status schema 49 and later: the application profile assignment file cannot be read, so matching is paused in every application; `matching_available` is then `false`). This distinguishes route readiness from a terminal-only route that currently refuses matching because focus identity is missing or outside the configured allowlist.
- `paused` (bool): Whether expansion matching is currently disabled
- `config` (string): Path to the active configuration file
- `config_state` (string): `"ok"`, `"loading"`, or `"reload-rejected"`. `loading` means the current requested config is being built off the input reactor; `reload-rejected` means a completed load failed and the previous valid engine was retained.
- `capture_sensitive_focus`, `capture_exclusive`, `capture_reliable_key_state`, `capture_key_passthrough`, `capture_composition_aware`, `capture_local_compose_aware`, `capture_layout_aware` (bool): Negotiated input-source guarantees. `capture_composition_aware` means awareness of external IME/preedit; it remains false for input-method-v2, whose local XKB dead-key/Compose tracking is reported separately as `capture_local_compose_aware`. Conservative false values are published while the source is disconnected or unknown. Evdev reports `capture_layout_aware=true` only while its provider has a current compositor layout snapshot; otherwise layout-dependent matching and hotkeys remain disabled.
- `capture_layout_state` (string): `tracked`, `unavailable`, or `not-applicable`; KDE evdev reports `tracked` while KWin's active group and layout/variant list agree with `kxkbrc`, or with systemd-localed keyboard properties when `kxkbrc` is absent. The provider fails closed on missing or inconsistent state. Other evdev compositors currently report `unavailable`.
- `window_tracker_connected` (bool): Whether the supervised compositor-specific window tracker is currently connected. This is reported separately from keyboard capture because application identity is provided by a distinct subsystem.
- `window_tracker_state` (string): `unavailable`, `starting`, `connected`, `reconnecting`, or `stopped` for the compositor focus tracker.
- `window_tracker_updates_total` (integer): Number of authenticated focus snapshots received during this daemon process, including snapshots with no active window.
- `window_context_available`, `window_app_id_available`, `window_process_executable_available` (bool): Whether the latest snapshot identified a window, carried a desktop application ID, or carried an authenticated process executable identity. The executable identity is usable only with an exact `process_executable_exact:/absolute/path` filter. These booleans expose neither IDs, paths, nor titles.
- `window_tracker_reconnect_attempts_total`, `window_tracker_disconnects_total` (integer): Process-lifetime retry and established-connection loss counters. These never contain focus or input content.
- `window_tracker_last_failure_reason` (string): Sanitized category: `none`, `probe_unavailable`, `connect_failed`, `tracker_disconnected`, `configuration_changed`, `compositor_unsupported`, or `supervisor_start_failed`.
- `window_tracker_last_connected_unix`, `window_tracker_reconnect_backoff_ms` (integer): Unix timestamp of the last successful connection and the current bounded retry delay in milliseconds. A zero timestamp means no connection has succeeded in this process.
- `window_tracker_identity_source` (string): Sanitized source or limitation category for the latest focus snapshot (`resource-class`, `desktop-file-name`, `resource-name`, `compositor-identity-only`, `process-executable`, `process-name`, `layer-may-own-keyboard-focus`, `toplevel-may-not-own-keyboard-focus`, or `unavailable`). The latter two mean the compositor reported an activated toplevel but cannot establish that it owns keyboard focus. This field never includes an application ID, executable path, process name, or title.
- `window_process_identity_state` (string): Sanitized process-identity lookup outcome: `not-applicable`, `not-requested`, `compositor-application-id`, `process-executable`, `process-id-unavailable`, `process-metadata-unavailable`, `different-user`, `executable-permission-denied`, `executable-link-unavailable`, `executable-invalid`, or `process-changed-during-lookup`. Combined with `window_tracker_identity_source`, this distinguishes a weak process-name fallback from the reason an exact executable identity could not be resolved. It never contains a PID, path, or process name.
- `window_identity_exact` (bool): Whether the current focus token is verified as the keyboard insertion target. A token may still be present when this is false; it can detect that the activated toplevel changed, but cannot authorize Quick Picker typing. COSMIC's `toplevel-may-not-own-keyboard-focus` and Hyprland's `layer-may-own-keyboard-focus` states are not verified targets. False means the picker is clipboard-only.
- `inject_atomic_replace`, `inject_full_unicode`, `inject_cursor_reposition`, `inject_key_passthrough` (bool): Negotiated output-injector guarantees. These do not imply corresponding capture guarantees or end-to-end certification.
- `inject_layout_checked_text` (bool): Without `inject_full_unicode`, the route checks each character against the active keyboard layout before typing and refuses one it cannot produce exactly, so it may type any character that layout reaches. When false and `inject_full_unicode` is false, the route types only ASCII. Added in 1.3.x without a schema change.
- inject_insertion_mode (string): Negotiated insertion protocol, such as ei_text or libei keysym fallback.
- inject_max_text_chars (integer): Mode-specific maximum replacement length in Unicode scalar values; 0 means no mode-specific limit is advertised.
- inject_expected_throughput_chars_per_sec (integer): Approximate sustained output rate for paced modes; 0 means no rate estimate is advertised.
- `command_queue_depth` (integer): Backward-compatible aggregate of expansion-command and hotkey work waiting for workers
- `command_worker_threads`, `hotkey_worker_threads` (integers): Process-wide shared command and hotkey worker-pool sizes, not per-input-context counts or in-flight task counts. Each IBus context retains its own bounded admission slots, cancellation generation, and completion queue.
- `command_in_flight` (integer): Backward-compatible aggregate of expansion commands and hotkeys currently executing
- `expansion_command_queue_depth` (integer): Accepted command-backed expansions waiting for the expansion worker
- `expansion_command_in_flight` (integer): Command-backed expansions currently executing
- `hotkey_queue_depth` (integer): Accepted hotkey actions waiting for the hotkey worker
- `hotkey_in_flight` (integer): Hotkey actions currently executing
- `command_queue_rejected_total` (integer): Number of command actions rejected because the bounded queue was full or unavailable
- `command_timeout_total` (integer): Number of command actions that exceeded their configured timeout
- `command_cancelled_total` (integer): Number of command actions cancelled because their input context became stale
- `command_failure_total` (integer): Number of command actions that failed for another reason, including spawn failures and non-zero exits
- `action_broker` (object): Current named-action broker dependency status, matching the doctor field
- `injection_latency_sample_count` (integer): Lifetime count of completed output-backend apply attempts, including failures
- `injection_latency_window_count` (integer): Number of most recent apply attempts used for the rolling percentile window (maximum 1,024)
- `injection_latency_mean_us` (integer): Mean synchronous backend apply duration across the rolling latency window, in microseconds
- `injection_latency_p50_us`, `injection_latency_p95_us`, `injection_latency_p99_us` (integers): Nearest-rank percentiles of synchronous backend apply duration, in microseconds
- `injection_latency_dropped_total` (integer): Output timing samples skipped because a diagnostics snapshot held the aggregate recording lock; recording is best-effort and never waits for the lock
- `injection_latency_profile_dropped_total` (integer): Per-mode output timing samples skipped because a diagnostics snapshot held the profile recording lock; recording is best-effort and never waits for the lock
- `injection_latency_profiles` (object): Non-empty rolling percentile profiles keyed by negotiated output mode (`ei_text`, `libei_keysym_fallback`, `input_method_v2`, `wlroots_virtual_keyboard`, or `other`) and replacement-size bucket (`small` ≤32, `medium` 33–256, `large` >256 Unicode scalar values). Each profile contains `sample_count`, `window_count`, and p50/p95/p99 microsecond values; empty profiles are omitted.
- `output_interrupt_to_backend_return_sample_count` (integer): Lifetime count of observed overlapping-input interruptions for which the backend transaction call returned.
- `output_interrupt_to_backend_return_window_count` (integer): Number of most recent interruption samples in the bounded percentile window (maximum 1,024).
- `output_interrupt_to_backend_return_p50_us`, `output_interrupt_to_backend_return_p95_us`, `output_interrupt_to_backend_return_p99_us` (integers): Nearest-rank percentiles from daemon observation of overlapping input until the backend transaction call returns. This is not physical key-to-paint latency or proof of what the application displayed.
- `output_interrupt_to_backend_return_dropped_total` (integer): Interruption timing samples omitted because the nonblocking diagnostics window was contended.
- `matcher_latency_sample_count` (integer): Lifetime count of matcher timing samples recorded; contended samples are reported separately
- `matcher_latency_window_count` (integer): Number of recent matcher samples used for percentiles (maximum 1,024)
- `matcher_latency_dropped_total` (integer): Matcher timing samples skipped because a diagnostics snapshot held the recording lock; measurement is best-effort and never blocks input processing
- `matcher_latency_p50_us`, `matcher_latency_p95_us`, `matcher_latency_p99_us` (integers): Nearest-rank matcher/preparation latency percentiles, excluding output injection, in microseconds
- `usage_flush_max_duration_us` (integer): Maximum usage-statistics write duration since daemon start, in microseconds
- `usage_flushes_total` (integer): Successful usage-statistics atomic replacements since daemon start
- `usage_serialized_bytes_total` (integer): Total bytes serialized for successful usage-statistics replacements since daemon start
- `usage_directory_sync_failures_total` (integer): Replacements visible after rename but not confirmed durable by a parent-directory sync
- `usage_flush_failures_total` (integer): Usage-statistics flush attempts that failed; queued events are retained for retry while the worker remains active
- `usage_worker_failures_total` (integer): Usage-statistics writer worker start failures or panics
- `usage_queue_rejected_total` (integer): Usage events dropped because bounded in-memory queue limits were exceeded or the persistence worker became unavailable
- `usage_events_recorded_total` (integer): Usage events collected by the daemon, including events already evicted from the engine's bounded buffer
- `usage_events_persisted_total` (integer): Usage events included in successful statistics-file writes since daemon start; this is a process-lifetime counter and is not reset by clearing the statistics file
- `usage_events_dropped_total` (integer): Usage events known to have been lost through engine-buffer eviction, queue rejection, worker failure, or exhausted final persistence retries. Events still in flight are not counted as persisted or dropped.
- `clipboard_worker_threads` (integer): Clipboard reader worker threads currently alive; the design uses at most one
- `clipboard_reads_in_flight` (integer): Clipboard commands currently running (zero or one)
- `clipboard_reads_total` (integer): Clipboard read attempts since daemon start
- `clipboard_read_failures_total` (integer): Clipboard read attempts that returned unavailable data
- `clipboard_deadline_misses_total` (integer): Clipboard operations that did not finish within their single 150 ms deadline
- `clipboard_read_max_duration_us` (integer): Longest completed clipboard command duration in microseconds since daemon start
- `output_health` (string): `ok`; `recovering` while a retired output worker is stopping; or `stalled` once it has outlived the 5 s base acknowledgement deadline. While any retired worker runs, the output route does not reconnect, so a late operation cannot type into the current window. `stalled` persists until the worker stops or the daemon is restarted. Added in status schema 7.
- `output_uncertain_total` (integer): Expansions and inserts since daemon start whose effect on the target text is unknown (a non-atomic backend failed mid-transaction or did not acknowledge in time). They are never retried. Added in status schema 7.
- `terminal_apps_only` (bool): The daemon was started with `--terminal-apps-only` and expands automatically only while an app in its configured allowlist is focused (fail-closed when focused-window identity is unknown). The allowlist includes `settings.terminal_apps`, plus `settings.raw_capture_apps` only when `raw_capture_fallback_enabled` is true. IBus setup clears this setting until coordinated runtime ownership is available; standalone evdev routes may still use it to enable app-scoped matching. Explicit inserts and hotkeys are not restricted. This reports scope, not proof that the application supports insertion. Added in status schema 26.
- `raw_capture_fallback_enabled` (bool): Whether the validated configuration enables app-scoped raw-capture matching. IBus setup clears it until coordinated runtime ownership is available. It does not prove that evdev is receiving events or that a target field can be safely replaced. Added in status schema 32.
- `raw_capture_app_count` (integer): Number of effective app IDs assigned to the active raw-capture fallback, or zero when disabled. The IDs themselves are not exposed. Added in status schema 32.
- `capture_app_scope_state` (string): `unrestricted`, `allowed`, `outside_allowlist`, or `unknown`. It reports whether the current focus is accepted by the daemon's application scope without exposing an app ID. `unknown` means a live focus tracker or app identity is unavailable; scoped matching fails closed in that state. Added in status schema 33.
- `terminal_paste` (string): Paste mode in effect for the focused window: `off`, `multiline`, or `always`. It is the configured `settings.terminal_paste` while one of `settings.terminal_apps` has focus on the libei or uinput route, and `off` otherwise. Added in status schema 44.
- `terminal_paste_destination` (string): Content-free class of the active paste target: `none`, `listed_terminal`, or `scoped_application`. Use it with `terminal_paste` to distinguish an enabled setting from a focused terminal that actually qualifies for the terminal paste shortcut. Added in status schema 45.
- `terminal_paste_shortcut` (string): The paste shortcut for the focused window: `ctrl_shift_v` (clipboard, listed terminal), `shift_insert` (primary selection, listed terminal, with `terminal_paste_selection = "primary"`), `ctrl_v` (clipboard, other app), or `none` when paste is not active. Added in status schema 47.
- `formatted_paste_route` (boolean): Whether the output route can paste at all, and so paste formatted (`html`) snippets: true for libei and uinput output. The wlroots virtual keyboard, the input method and IBus type or commit text only, so a formatted snippet arrives there as its plain text. Added in status schema 48.
- `formatted_paste_shortcut` (string): How a formatted snippet would be delivered in the focused window: `ctrl_v` (clipboard, with its HTML) or `none` (typed as plain text). It does not depend on `terminal_paste`, so it can be `ctrl_v` while `terminal_paste_shortcut` is `none`: formatted snippets are pasted into any identified application that is not a listed terminal. Added in status schema 48.
- `last_delivery_method` (string): How the most recent successfully delivered replacement was sent: `key_sequence` (the backend accepted the keys), `clipboard_text` or `clipboard_html` (a complete clipboard transfer followed the paste shortcut), `none` (nothing delivered yet), or `not_tracked` on a route that cannot paste. A refused or uncertain attempt does not change it; `terminal_paste_last_stage` and `terminal_paste_last_failure` describe the latest attempt. Content-free. Added in status schema 48.
- `last_delivery_shortcut` (string): The paste shortcut that replacement used: `ctrl_v`, `ctrl_shift_v`, `shift_insert`, or `none` when it was typed or not tracked. Added in status schema 48.
- `terminal_paste_total` (integer): Complete clipboard text transfers observed after a terminal paste shortcut since daemon start. Wayland does not identify the reader as the focused terminal, so this counter does not confirm target insertion. Added in status schema 44.
- `terminal_paste_fallbacks_total` (integer): Pastes that could not start (no data control, or a clipboard holding non-text data) and were typed instead. Added in status schema 44.
- `terminal_paste_unread_total` (integer): Paste keys pressed that the terminal never answered by reading the clipboard; such outcomes are uncertain. Added in status schema 44.
- `terminal_paste_last_failure` (string): Content-free failure category from the latest output transaction, or `none`. Categories distinguish trigger-erasure focus refusal, EIS device/disconnect/backlog/flush failures, cancellation, input interruption, safety-check failure, paste-key failure, and clipboard preparation refusals such as rich data, sensitive metadata, incomplete MIME lists, or an unrestorable selection. A complete clipboard transfer is a distinct acknowledged outcome, not a failure. It never contains an error string or text content. Added in status contract version 26.
- `recovery_withdrawals_unconfirmed` (integer): Cancelled snippet-recovery clipboard copies whose session has not yet confirmed ending, each counted once. This covers withdrawals on expiry, eviction, policy changes and `recovery-discard`, and copies kept on an item whose other text is still held. Each counts from the moment it is made: queued for the sweeper, while the sweeper or a discard is waiting on it, and afterwards. They are watched until they end, without being waited on again. Content-free; `wayexpand doctor --json` reports it as `daemon.recovery_withdrawals.unconfirmed`.
- `recovery_withdrawals_untracked_total` (integer): Unconfirmed withdrawals no longer watched because more than 32 were pending at once. Reported by doctor as `daemon.recovery_withdrawals.untracked_total`.
- `recovery_withdrawals_tracking` (string): `complete`, or `degraded` once any withdrawal went unwatched. When `degraded`, an `unconfirmed` count of zero does not prove every cancelled session has ended. Reported by doctor as `daemon.recovery_withdrawals.tracking`. All three added without a status schema change.
- `input_events_total` (integer): Count of text/key/backspace/delimiter events accepted by the matching engine since daemon start. It contains no key or text values and is intended for sanitized live diagnostics. Added in status schema 27.
- `evdev_raw_key_events_total` (integer): Count of raw key press, release, and repeat events processed by the evdev source since daemon start. It contains no keycodes or text and distinguishes device activity from matcher input. Added in status schema 34.
- `evdev_layout_unavailable_key_events_total` (integer): Count of evdev key events discarded because no trustworthy active keyboard layout snapshot was available. Added in status schema 34.
- `evdev_stale_key_events_total` (integer): Count of evdev key events read more than one second after the kernel stamped them (for example after the daemon was stalled or the system resumed from suspend). They update modifier state but are never matched, and a stale press or autorepeat ends the trigger being typed. Only keyboards that accept `CLOCK_BOOTTIME` timestamps are judged. Added in status schema 46.
- `suppressed_expansions_total` (integer): Matched expansions refused by policy, output safety gates, or preparation before reaching output. It does not count keys filtered before a match is produced (for example, while paused or in a sensitive field).
- `expansion_output_acknowledgements_total` (integer): Expansion output operations for which the backend returned an applied/acknowledged result. This is protocol evidence only; it does not verify that the client document changed. The misleading legacy alias `expansions_applied_total` was removed in status schema 38.
- `last_output_acknowledged_unix` (integer): Unix timestamp of the latest expansion or undo output acknowledgement. It does not mean the resulting text was verified. The misleading legacy alias `last_successful_insertion_unix` was removed in status schema 38.
- `output_partial_total` (integer): Legacy count of non-atomic transactions whose target effect may be partial. These are never retried.
- `partial_write_total` (integer): Explicit count of transactions with a potentially partial non-atomic write. This currently aliases `output_partial_total` for compatibility. Recent outcome records identify `completion="partial_write"`, set `recovery="manual_review"`, and include `progress_tracked`, `erased_units`, and `inserted_units` when a backend can count successfully flushed units. Counts are protocol progress, not proof of what the application rendered; no automatic recovery or replay is attempted. `wayexpand doctor --json` continues to report `partial_insertions_total`.
- `transaction_id` (string, in recent output trace records): Process-local correlation identifier unrelated to trigger or replacement text. It lets `wayexpand debug --live` correlate content-free transaction completion with the bounded daemon history.
- `output_retiring_workers` (integer): Retired output workers still running. Added in status schema 7.
- `output_stalled_ms` (integer): Age of the oldest retired output worker still running; `0` when there is none. Added in status schema 7.
- `backend_shutdown_workers_active`, `backend_shutdown_workers_started_total`, `backend_shutdown_workers_acknowledged_total`, `backend_shutdown_workers_timed_out_total`, and `backend_shutdown_workers_failed_total` (integers): Counts for bounded backend teardown. A timed-out worker remains joinable and counted until its thread exits; completion acknowledgement means `TextInjector::shutdown` returned, not that the backend forcibly honored cancellation. Added in status schema 22.
- `insertion_assurance` (string): What the output route promises before it erases a trigger. `verified`: the route checks the field's own text first (input-method-v2, IBus). `compatibility`: a keystroke route (libei, wlroots virtual keyboard) that erases without seeing the text, allowed by `compatibility_mode`. `blocked`: a keystroke route without that consent; typed expansions are refused. `unavailable`: no route that can replace text. Added in status schema 8.
- `replacement_assurance` (string): Precise live replacement status. `verified`: the route checks target text before deletion; `focus-tracked-best-effort`: a tracker confirms the window, but the route cannot inspect the text/cursor; `unverified`: untracked keystroke replacement was explicitly allowed; `blocked`: strict mode or a focus check refuses the operation; `unavailable`: no output route. `insertion_assurance` remains as a coarse compatibility field. Added in status schema 13.
- `compatibility_mode` (string): The configured consent, `off`, `tracked-focus`, or `untracked-focus` (see `Settings::compatibility_mode`). Added in status schema 8.
- `focus_assurance` (string): How focus is bound for output. `protocol` on verified routes; on keystroke routes, `tracker` while a window tracker confirms the exact focused window and `unconfirmed` otherwise; `none` without a route. Added in status schema 8.
- `output_refused_total` (integer): Outputs refused before their first keystroke since daemon start: no consent, a focus change after the match, or focus no tracker could confirm. Nothing was erased or inserted for them and they are never retried. Added in status schema 8.
- `output_last_refusal` (string): Reason for the most recent refusal: `compatibility-mode-off`, `focus-changed`, `focus-unconfirmed`, or `none`. Added in status schema 8.
- `output_unsupported_total` (integer): Expansions refused before typing because the output route could not type them exactly: a character outside its set (a keystroke route types only characters the active keyboard layout produces directly, or only ASCII if it cannot check the layout), more characters than it accepts, or a cursor move it cannot make. Not counted in `output_refused_total`. `wayexpand explain` names the cause for a given trigger. Added in 1.3.x without a schema change.
- `output_last_unsupported` (string): Cause of the most recent pre-insertion refusal: `unicode`, `too-long`, `cursor`, `unicode-keymap` (the active libei keymap cannot type a character), `fallback-too-slow`, `layout-mismatch`, `active-layout-unavailable`, `keyboard-state-busy`, `control-characters` (a newline or tab the typing route does not synthesize), or `none`. This diagnostic contains no snippet text or character values. Backend-specific labels added in status schema 25.
- `config_watcher` (string): `active` while a filesystem watcher reports configuration edits; `partial` while it runs but a configuration directory that exists (a symlinked library's real directory, or a fleet layer directory) could not be watched, so edits there are seen only by the integrity poll until a new watcher, tried every 30 seconds, covers it; `polling` while none could be started (for example with the inotify instance limit exhausted), so edits are seen only by the 60-second integrity poll until a new watcher, tried every 30 seconds, starts; `starting` while the watcher for a newly selected library is being installed; `unknown` before the first configuration load. Added additively without changing the status schema.
- `command_containment` (string): Selected cleanup mechanism: `cgroup` or `process-group`; `invalid` means an unrecognized `WAYEXPAND_PROCESS_CGROUP` value and command startup fails.
- `command_containment_mode` (string): Configured policy: `required-cgroup` (the default and bundled systemd mode), `process-group-compatibility` (only when `WAYEXPAND_PROCESS_CGROUP=disabled` is explicitly set), or `invalid`. Required cgroup setup fails closed for each command if the delegated cgroup is unavailable. Added additively without changing the status schema.
- `command_containment_self_test` (string): `passed` only after the daemon launches a harmless child that starts a new session and confirms cgroup cancellation/reaping from its own service context; `failed-permission-denied`, `failed-not-found`, `failed-timeout`, `failed-unsupported`, `failed-other`, `explicitly-disabled`, `invalid-policy`, or `unsupported-platform` report degraded guarantees. The Action Broker publishes the equivalent value in the `action_broker` object. `wayexpand doctor --security` requires `passed` for each command-capable service.
- `command_cleanup_pending_jobs` (integer): Bounded count of outstanding per-command cgroup cleanup jobs in the daemon.
- `command_cleanup_failed_attempts` (integer): Number of failed asynchronous cgroup cleanup attempts since daemon start.
- `command_cleanup_degraded` (boolean): `true` when cleanup reaches the backlog limit; new command-backed work is refused until stale cgroups are resolved and the daemon restarts.
- `connect_workers_active`, `connect_workers_started_total`, `connect_workers_completed_total`, `connect_workers_cancelled_total`, `connect_workers_rejected_total` (integers): Connection-attempt lifecycle counters. The daemon caps input and output portal connections at two concurrent workers; retries are refused while that cap is occupied.
- `recent_expansion_failures` (array): Up to eight content-free transaction traces from this daemon session. Each record has a timestamp, backend, `duration_us` measured from transaction preparation through backend acknowledgement, `expected_insert_units` (Unicode scalar count, including a reinserted delimiter), trigger-recognition marker, output-admission result, backend-selection marker, erase acknowledgement, insertion-attempt marker, `transaction_phases`, completion result, and `application_result`. The duration is backend acknowledgement time, not time until the target renders visible text. Blocked work without an output transaction has null duration and expected units. `transaction_phases` records the ordered lifecycle (`prepared`, optionally `validated` and `applying`, then `committed`, `failed`, or `uncertain`). An uncertain transaction is terminal and is never automatically replayed. `completion="applied"` means the output backend/protocol acknowledged its operation; it does not prove that the application changed the intended document. `application_result` is `unverified` for acknowledged output, `unknown` for partial or uncertain output, `not_applied` when an attempted operation was rejected without effect, or `not_attempted` when output was refused before an attempt. No route currently reports `verified` from this trace. Output admission does not itself claim that the focused client was verified; consult `focus_assurance` for that route-level guarantee. It never contains trigger text, replacement text, clipboard contents, or raw key events. Added additively without changing the status schema.
- `output_reconnect_total` (integer): Output routes reconnected since daemon start, after the first connection was lost. Steady growth means the route keeps dropping (portal revoked, compositor restarting). Added in 1.2.x without a schema change.
- `input_last_disconnect_reason`, `output_last_disconnect_reason` (string): Why the route last disconnected: `none`, `transport_lost`, `authorization_revoked`, `connect_failed`, `output_transaction_failed`, (input only) `input_method_unavailable`, or (output only) `route_state_stale`. `input_method_unavailable` means the compositor withdrew the input-method grab, which on wlroots compositors usually means another input method (such as Fcitx5) holds the seat; `wayexpand why` reports it as `WX-IM-TAKEN-001`. `route_state_stale` means the output route was still connected but refused three expansions in a row because its keyboard state looked stale (`layout-mismatch`, `active-layout-unavailable`, or `keyboard-state-busy`), so the daemon reconnected it once; it does so at most once a minute and never replays the refused expansions. Content refusals such as `unicode-keymap` never reconnect. Values contain no snippet text.
- `input_reconnect_total` (integer): Input sources (input-method or evdev) reconnected since daemon start. Added in 1.2.x without a schema change.
- `input_connection_failures_total`, `output_connection_failures_total` (integers): Retryable initial connection and reconnect attempts that failed. These are attempt failures; successful reconnect totals remain separately available above.
- `input_overflow_total` (integer): Times evdev input arrived faster than it could be applied and the queue (4,096 events) was dropped, resetting the matcher; always 0 for other sources. Added in 1.2.x without a schema change.
- `evdev_quarantined_events_total` (integer): Captured evdev events discarded after serialized output until 40 ms of input quiet, preventing queued input from being replayed as stale triggers. The GUI diagnostics displays the count and explains that a skipped trigger may need to be retried after output settles. This does not prevent physical input from interleaving in the target application. Additive status field; no schema change.
- `evdev_keyboard_access` (string): Raw keyboard access seen by the evdev capture loop's latest device rescan (every few seconds): `available`, `partial`, `partial_unverified`, `permission_required`, `detection_incomplete`, `none`, `unsupported`, or `unknown` on other routes and before the first rescan. A keyboard plugged in later without access turns this to `partial`, and the daemon logs `evdev_keyboard_access_partial` once per change. Additive status field; no schema change.
- `input_method_boundary_discarded_key_presses_total` (integer): Grabbed key presses discarded because a focus, sensitive-field, or keymap boundary arrived before safe delivery. The counter contains no key values and resets when the backend process restarts. A rising value indicates input-method processing is holding keys long enough for users to change context before delivery; WayExpand discards those ambiguous presses to prevent them reaching another or sensitive field. Additive status field; no schema change.
- `control_rejected_total` (integer): Control requests answered `error=busy` because all control workers were occupied. Added in 1.2.x without a schema change.
- `memory_rss_kib`, `memory_high_water_kib` (integers): The daemon's current and peak resident memory (`VmRSS`, `VmHWM`), in KiB; 0 where `/proc` is unavailable. For soak tests: a peak that keeps rising under a steady workload is a leak. Added in 1.2.x without a schema change.

These are injection-operation measurements, not end-to-end keypress-to-visible-text latency; they exclude time before a match is ready and compositor/client paint latency. The percentile window is process-local and resets on daemon restart.

**Stability:** 🔒 **Stable** — these fields are guaranteed; new fields may be
added. The queue depth is instantaneous; the three totals cover the current
daemon engine and reset after a successful configuration reload.

---

### `wayexpand sync`

`wayexpand sync [init [--remote URL]|status] [--json] [--allow-executable
--approved-revision FULL_COMMIT] [config]` synchronizes the library with Git;
see [LIBRARY_SYNC.md](LIBRARY_SYNC.md). `--json` for a sync prints
`directory`, `committed`, `pulled`, `pushed`, `newer_local_commits` (commits
made while it ran, left for the next sync), `upstream_recorded` (the branch's
upstream was saved after a push; `false` does not mean the push failed), and
`remote` (the address published to, without credentials). Failures (invalid
library, conflict, rejected merge, executable content without approval) use
the configuration exit code; `--approved-revision` without
`--allow-executable` is a usage error. **Stability:** 🧪 **Experimental**.

---

### `wayexpand metrics [--output FILE] [config]`

Prometheus text exposition format. Always present: `wayexpand_build_info`
(labels `version`, `commit`), `wayexpand_daemon_up`,
`wayexpand_daemon_build_matches`, and `wayexpand_config_valid`. When the
daemon is running: `wayexpand_daemon_route_info` (labels `route_id`,
`source`, `backend`, `state`), `wayexpand_daemon_config_ok`,
`wayexpand_daemon_output_healthy`, the flags `wayexpand_daemon_paused`,
`wayexpand_daemon_window_tracker_connected` and
`wayexpand_daemon_sensitive_field_detection`, the gauges
`wayexpand_daemon_window_tracker_info` (bounded `state` and sanitized
`last_failure_reason` labels), `wayexpand_daemon_window_tracker_last_connected_unix`,
`wayexpand_daemon_window_tracker_reconnect_backoff_milliseconds`,
`wayexpand_daemon_command_queue_depth`, `wayexpand_daemon_command_in_flight`,
`wayexpand_daemon_output_stalled_milliseconds`,
`wayexpand_daemon_output_retiring_workers`, `wayexpand_daemon_command_worker_threads`,
`wayexpand_daemon_hotkey_worker_threads`, `wayexpand_daemon_connection_workers_active`,
`wayexpand_daemon_clipboard_worker_threads`, `wayexpand_daemon_memory_rss_kibibytes`,
`wayexpand_daemon_matcher_latency_p95_microseconds` and
`wayexpand_daemon_injection_latency_p95_microseconds`, and one counter
`wayexpand_daemon_<field>` for every `*_total` field of `status --json`. When
the configuration is valid: `wayexpand_config_files_loaded`,
`wayexpand_config_expansions`, `wayexpand_config_hotkeys`, and
`wayexpand_config_policy_violations`. Exit 0 whenever the metrics were
written, including while the daemon is stopped; usage errors exit 2.
**Stability:** 🟡 **Experimental**. Counters reset when the daemon restarts.

---

### `wayexpand stats`

`wayexpand stats [--json] [--days N] [--clear] [config]` reports local usage
from `usage-stats.json` beside the configuration. JSON fields: `recording`
(bool), `file`, and `report` with `days`, `expansions`, `keystrokes_avoided`,
`top` (`{trigger, count, last_used}`), `unused_90_days` (triggers), and
`trigger_risks` (`{trigger, reason}`). **Stability:** 🧪 **Experimental**.
The file stores snippet IDs, counts, character totals, and dates only.

---

### `wayexpand explain <text>` and the `explain` control command

`wayexpand explain <text> [--json]` reports whether the text matches a
configured snippet and whether current live checks would allow expansion. With
a running daemon it sends the control line `explain <text>` (or
`explain-json <text>`); text must be 1–256 characters without control
characters. The JSON response always contains `matched`, `would_expand`,
`pending`, and a generic `suppression_reason` (`none`, `no_match`, `blocked`,
`pending`, or `unavailable`). `would_expand` is true only when typing the text
expands it; a recognized trigger that is still waiting for a space,
punctuation, or the next key reports `would_expand: false`, `pending: true`,
and `suppression_reason: "pending"`. By default it also contains `suppressed_by` (the first
blocking check's name, or null), `typed`, `snippet` (the matched trigger), and
`checks` (`{name, status, detail}`); the text form lists the same checks. The
daemon never renders the replacement for this answer, so clipboard, command,
and other dynamic values are described, not resolved.

When the administrator policy sets `disable_control_socket_mutations = true`,
the live answer is restricted to `matched`, `would_expand`, `pending`, and
`suppression_reason`, with no typed text, trigger or alias names, check
details, command paths/action IDs, or template-variable names: any same-user
process can query the socket, and a read-only deployment may not want it to
learn the library's contents.

Without a daemon, or with `--offline`, `--app ID`, or an explicit config path,
the CLI explains from the local configuration and organization policy and adds
a `daemon` check. This interactive local mode provides detailed checks; it
does not validate current focus, sensitive-field state, or output connection.
Treat its output as configuration information. **Stability:** 🧪
**Experimental** — response fields and offline check details may change. The
command exits 0 whether or not the text expands.

---

### `wayexpand why [--json]`

Answers "why didn't my last trigger expand?" from content-free state only: the
daemon's `matching_unavailable_reason`, `input_events_total`,
`matches_found_total`, `suppressed_expansions_total` and
`recent_expansion_outcomes`, and the IBus engine's per-field telemetry. Typed
text, triggers and replacements are never read or printed.

Only outcomes from the last two minutes count as "the last attempt"; an older
one means the trigger never reached that route. Window-dependent matching
reasons (`application_scope_denied`, `application_scope_unknown`) are ignored,
because the focused window while the command runs is the terminal.

The text report gives one plain-language cause and a concrete next action.
`--json` adds a top-level `diagnosis` with stable `state`, `answer`, and
`next_action` fields, plus `pattern_match` and `delivery_status`. These describe
separate stages: a recent match or submitted output is not proof that the
target application changed its text. `matcher_preview_proves_application_delivery`
and `application_delivery_verified` remain `false`; a local matcher preview
cannot certify desktop delivery. Use the GUI's real-application typing test
and confirm the visible result to establish that route's operation.
`pattern_match` reports `confirmed_recently`, `not_observed_recently`,
`no_input_observed`, `blocked`, or `unknown`; `delivery_status` reports
`submitted_unverified`, `not_submitted`, `partial_or_uncertain`, `uncertain`,
`blocked_by_policy`, `stopped_before_output`, `snippet_action_failed`,
`not_observed`, or `unknown`.

`daemon` and `ibus` are `null` when those routes are not available. `daemon`
holds `source`, `backend`, `verdict`
(`matching_off`, `no_typing_seen`, `nothing_matched`, `last_stopped`,
`last_expanded`), `matching_block` (`capture_disconnected`,
`keyboard_layout_unavailable`, `output_unavailable`, `policy_route`, `paused`,
`configuration_unhealthy`, `replacement_not_allowed`, `other`, or `null`),
`last_outcome`, `terminal_apps_only`, the counters, and `recent` (newest
first: `at_unix`, `outcome`, and the daemon's fixed `completion` label).
`outcome` is one of `expanded`, `expanded_cursor_misplaced`, `not_applied`,
`unknown`, `partial`, `blocked_by_policy`, `interrupted_by_typing`,
`snippet_action_failed` or `other`. Terminal paste routes can also report a
content-free `terminal_paste_last_failure` stage, such as trigger erasure,
focus validation, EIS device loss/disconnection/event backlog/flush failure,
input interruption, cancellation, or paste-key delivery.
When output may have started, inspect the target before continuing; WayExpand
does not automatically replay uncertain output. `ibus` describes only the
currently focused field that has received keys: `verdict` (an IBus field label
such as `no-surrounding-text`), `keys` and `expansions`. It also reports
`keys_seen_this_session`. When keys were seen earlier but no currently focused
field has supplied input, the diagnosis uses `no_current_typed_field` and asks
the user to type harmless text in the affected field; it does not reuse stale
field evidence or claim that IBus received no input. The control-only service
(stdin source) counts as no daemon route. Exit code 0 when either route is
running, 4 when neither is. **Stability:** 🧪 **Experimental**.

---

### `wayexpand insert [--verified] <trigger>` and the `insert` control command

`wayexpand insert <trigger>` asks the running daemon to type the snippet with
that configured trigger at the cursor, erasing nothing. The quick-insert picker
(`wayexpand-gui --picker`) uses the same request. On the control socket the
request is the line `insert <trigger>`; the trigger is taken verbatim (leading
and trailing spaces are significant), must be 1–128 characters, and may not
contain control characters. The daemon replies `insert scheduled` or
`invalid trigger`.

The insert itself follows the rules for typed expansion: it is refused while
paused, in a sensitive field, or when the snippet's `app_filter` does not match
the focused application (fail closed), and command-backed snippets are never
run this way. Refusals are logged by the daemon rather than reported to the
client, because the request is accepted before the focused application is
known.

The picker uses three further control lines so it never types into a window
other than the one it was opened from. In an unrestricted policy, `focus`
replies `focus_generation=<n>`, `focus_token=<hex>`, and
`focus_identity=<exact|unavailable>`: the token is derived from the backend's
ephemeral identity for the exact toplevel, and the counter increases on every
focus change. If the backend cannot provide an exact identity, the token is
empty and the picker is clipboard-only. When
`disable_control_socket_mutations` is true, the `focus` response leaves both
generation and token empty, since no insert can use them; it still reports
whether exact identity tracking is available. `require_verified_insert_target`
alone does not withhold them, because verified inserts depend on them. `insert-target
<generation> <token> <trigger>` is `insert` that the daemon refuses unless the
focused window still has that token and generation when the request is
processed.

`insert-target-tracked <generation> <token> <trigger>` is the same request
with a reported outcome; the picker uses it. The daemon replies
`insert scheduled id=<n>`, and `insert-result <n>` then answers
`insert-result id=<n> state=<state>`, where `<state>` is:

- `pending`: accepted, not yet resolved.
- `delivered`: the output backend acknowledged the text. This is not proof
  that the application's document changed; no route observes that, and
  only a user-confirmed test establishes it.
- `uncertain`: the backend could not tell whether the text, or part of it,
  arrived.
- `failed reason=<reason>`: nothing was typed. `<reason>` is `focus_changed`,
  `policy_refused`, `input_arrived`, `no_backend`, `refused` (the snippet is
  unknown, disabled or invalid), `not_applied`, or `superseded` (a newer
  insert replaced it before it ran).
- `unknown`: the daemon does not remember the id. It keeps only the 32 most
  recent tracked inserts, and forgets them when it restarts.

`insert-result` is read-only and allowed when
`disable_control_socket_mutations` is true; `insert-target-tracked` is not.
Neither reply includes snippet content.

`recovery-status`, `recovery-copy <snippet|trigger> [id]` and
`recovery-discard [id]` (used by `wayexpand recovery` and the GUI) reach the
snippets the daemon kept after refusing them or after output stopped
part-way. Each reply is one JSON object and never contains the texts.
`recovery-status` returns `items` (newest first; each has `id`, `reason`,
`snippet`, `trigger`, `age_seconds`, `expires_in_seconds`, `snippet_copy` and
`trigger_copy` (`idle`, `pending`, `unconfirmed` or `failed`, or null for a
text the item does not hold; `unconfirmed` means the copy reported no success
but its clipboard session has not been seen to stop, so a retry or discard
stops that session first, and it reads `failed` once the session has ended)
and `copy_failure` (the latest failure reason, or null)),
`window_seconds`, `max_items`, `persisted` (always `false`), `instance` (a
random token for this daemon run; item IDs start again at 1 after a restart),
`timed_eviction` (always `true`: texts are wiped when they expire even if
nothing reads the store) and `clipboard_export` (`available`, `state` and
`reason`). `state` is `available`, `temporarily-unavailable` (the
compositor did not answer; texts are kept until they expire and copies are
still attempted) or `unsupported` (no Wayland display, or no
`ext-data-control-v1`, as on GNOME; no texts are kept). `recovery-copy` returns
`result`: `copied` (the text is then removed), `pending` (the clipboard did
not confirm within 1.5 s; the text is kept, and the daemon keeps waiting:
a later confirmation removes it, a failure shows in `recovery-status`;
`operation` identifies the copy, and only the latest copy of a text may
change its state, so a slow earlier copy cannot overwrite a newer one),
`failed` with `reason` (kept), `unsupported` with `reason` (this session
cannot export to the clipboard), or `unavailable` with `error` `not-found`
or `part-unavailable`. Without an
id it copies from the newest item that has that part; `recovery-discard`
without an id discards every item. Discarding cancels and erases: a copy
of a discarded text that is still pending is withdrawn (its text is no
longer offered on the clipboard), and the reply has `discarded`,
`copies_withdrawn` (copies whose session is confirmed to have ended),
`copies_unconfirmed` (copies whose cancellation was requested but whose
session did not confirm ending within 1 s in total), `copies_already_offered`
(copies, running or ended, that may have sent their clipboard selection:
withdrawing ends WayExpand's offer but cannot erase a copy a clipboard
manager kept) and `texts_offered_earlier` (discarded items whose text any
copy may ever have offered, including copies whose tracking ended before the
discard). Cancelling is a request and never waits. A copy that had not yet
begun publishing when it was cancelled never sends a selection request; one
that had begun may still send it, and is then always counted in
`copies_already_offered`. Only `copies_withdrawn` means the copy has
stopped. A text that expires or that
organization policy no longer allows is withdrawn the same way. Only one
copy of a text runs at a time: `recovery-copy` while one is pending
returns `pending` with that copy's `operation`. `recovery-copy` and
`recovery-discard` accept a final `instance=<token>` word naming the run the
client's item list came from (the GUI sends it); when it names another run,
nothing changes and the reply is `{"result":"unavailable","error":"stale-instance"}`
for a copy, or `discarded` 0 with `error` `stale-instance` for a discard.
Without the word, the request applies to the current run as before.
`wayexpand recovery copy-*` and `discard` send it when given
`--instance TOKEN`, and exit `1` with a stale-instance message when the
daemon refuses it. With `--id` but without `--instance` they still act on the current
run, and print a warning on standard error. A malformed request returns
`{"error":"usage"}` and changes nothing. `recovery-status` is read-only;
`recovery-copy` and `recovery-discard` are refused when
`disable_control_socket_mutations` is true. `wayexpand recovery copy-*` exits
`1` unless the result is `copied`.

`wayexpand insert --verified <trigger>` is the verified-target form of the
CLI: it reads `focus` and sends `insert-target` for the window focused when
the command runs. It fails (exit `4`) when exact target details are unavailable
or withheld by policy, rather than falling back to an unverified insert. A
refusal because focus moved after the request was accepted is logged by the
daemon, not reported to the CLI; the picker reports it through
`insert-result`.

When the administrator policy sets `require_verified_insert_target` and
`safe_mode`, the daemon replies `insert refused: organization policy requires
a verified insert target (use insert --verified)` to a plain `insert` line and
queues nothing; `insert-target` (used by `insert --verified` and the picker)
is unaffected. In audit mode the plain insert proceeds and the violation is
logged.

`disable_control_socket_mutations = true` refuses insert, pause, resume, reload,
stop, and usage-stat clearing over the socket regardless of audit mode, and the
`focus` response then withholds the window token and generation. Both settings
default to `false`. The focus token is a freshness value, not an authorization
secret. Linux peer credentials validate the connecting UID; they cannot
distinguish individual applications under that UID. Managed deployments
requiring a read-only socket can keep `status`, `focus`, and `explain` while
disabling all socket mutations with this policy.

**Exit codes:** `0` when the daemon accepted the request, `2` for a missing or
malformed trigger, `4` when the daemon is unreachable or rejects the request,
or when `--verified` cannot obtain an exact focus target.

**Stability:** 🧪 **New in 1.2.x** — additive; existing control commands are
unchanged.

## TOML Configuration Schema Stability

The configuration file format (`~/.config/wayexpand/expansions.toml`) is stable within 1.x.

### Schema Guarantees

**Existing fields** (0.1.0+):
- `[[expansion]]` section with `trigger`, `replacement`, `description`, `enabled`
- `[[hotkey]]` section with `chord`, `description`, `command`
- Global `[settings]` section with `max_buffer_chars`

These fields are guaranteed present and backward-compatible. Missing fields use `#[serde(default)]` to provide sensible defaults.

**New fields** (0.2.0+):
- `ExpansionConfig::category` — optional categorization
- `ExpansionConfig::app_filter` — optional app-scoped restrictions (Vec<String>);
  bare values are exact normalized app IDs, or use `app_id_exact:`,
  `app_id_glob:`, and `title_contains:` explicitly
- `ExpansionConfig::tags` — optional searchable tags
- `ExpansionConfig::match_mode` — expansion matching mode ("immediate", "word-boundary" or "regex", default "immediate")

**New fields** (1.0.1+ and later 1.x releases):
- `ExpansionConfig::group` (string, default empty, omitted when empty) and
  `Settings::disabled_groups` (list of group names, default empty, omitted
  when empty) — snippets in a listed group keep their own `enabled` value
  but do not expand. Triggers stay unique across groups. Content packs cannot
  set `disabled_groups`. Older readers reject both keys.
- `Settings::usage_stats` (bool, default `true`, omitted when `true`) —
  record local usage statistics; see `wayexpand stats`.
- `Settings::refusal_notifications` (bool, default `true`, omitted when
  `true`) — show a desktop notification with the reason when the daemon's
  typing route refuses a snippet before typing it (`too-long`, a character the
  layout cannot type, a cursor move, an unsettled layout, or a too-slow keysym
  fallback). It never contains the trigger or text. Its "Copy snippet" action
  puts the refused text on the clipboard over `ext-data-control-v1` only when
  pressed, and only within two minutes of the refusal; nothing is pasted
  automatically. The IBus engine's own refusals are not covered.
- `Settings::template_env` and `Settings::allow_clipboard`, and
  `OrganizationPolicy::disable_template_env` / `disable_clipboard` — see
  [TEMPLATES.md](TEMPLATES.md).
- `OrganizationPolicy::require_verified_insert_target` (bool, default
  `false`, omitted from saved TOML when `false`) — refuse explicit inserts
  that do not name a verified focus target; see the `insert` section.
- `OrganizationPolicy::allow_secret_clipboard_delivery` (bool, default
  `false`, omitted from saved TOML when `false`) — explicitly allow
  secret-dependent templates to use temporary terminal clipboard delivery.
  Focus checks identify the intended window, but Wayland clipboard transfer
  does not authenticate its reader or confirm insertion; see
  [ORGANIZATION_POLICY.md](ORGANIZATION_POLICY.md).
- `OrganizationPolicy::disable_control_socket_mutations` (bool, default
  `false`, omitted from saved TOML when `false`) — deny insert, pause, resume,
  reload, stop, and usage-stat clearing over the daemon control socket. This
  access-control restriction applies in both safe and audit modes.
- `Settings::clipboard_mode` (`prefetch`, `fresh`, or `disabled`; default
  `prefetch`) — controls whether clipboard-backed templates may use a bounded
  prefetch snapshot, read at render time, or be blocked.
- `Settings::compatibility_mode` (`off`, `tracked-focus`, or
  `untracked-focus`; default `off`, omitted from saved TOML when `off`) —
  consent for keystroke routes (evdev capture with libei or wlroots output) to
  erase triggers they cannot verify. `off` refuses typed expansions on those
  routes; `tracked-focus` also requires a window tracker to confirm the exact
  focused window immediately before typing; `untracked-focus` allows erasing
  when no tracker can confirm focus. A detected focus change is refused in
  every mode. Only the primary config, the user layer, and the organization
  layer can set it; curated packs cannot. Atomic routes (input-method-v2)
  ignore it. The IBus route verifies the trigger against the client's
  surrounding text but deletes and inserts in two steps, so it also needs a
  mode other than `off`; `wayexpand setup --backend ibus` asks for it.
- `Settings::keystroke_max_chars` (integer 1–5000, default 8, omitted from
  saved TOML at the default) — the longest output payload a keystroke or
  non-atomic replacement route may send. Automatic replacement still requires
  compatibility consent and focus admission; raising the limit does not make
  output atomic or reversible. Terminal clipboard paste can carry a longer
  payload in one paste operation, but trigger deletion remains non-atomic and
  requires the same consent and focus checks. The active route limit is
  reported as `inject_max_text_chars`. Older
  readers that reject unknown fields will not load a config that sets it.
  The IBus route does not use it (see `ibus_commit_max_chars`).
- `Settings::ibus_commit_max_chars` (integer 1–65536, default 4096, omitted
  from saved TOML at the default) — the longest replacement the IBus route
  commits. IBus delivers the replacement in one `CommitText`, so this is not
  a typing-time budget; replacement still requires compatibility consent,
  surrounding-text confirmation and any organization size limit. Static,
  cached and command-produced replacements are admitted by the same check.
  Older readers that reject unknown fields will not load a config that sets
  it.
- `Settings::terminal_apps` (array of scope filters, default empty, omitted
  from saved TOML when empty) — terminal apps may use `app_id_exact:` (the
  default for a bare value), `app_id_glob:`, `process_executable_exact:`, or
  the lower-assurance `process_name_exact:`. In safe mode, weak filters such
  as globs and mutable process names are rejected unless
  `allow_weak_app_filters = true` is explicitly configured. `title_contains:`
  is always rejected, as are empty entries and more than 64 entries. A daemon started
  with `--terminal-apps-only` (or `WAYEXPAND_TERMINAL_APPS_ONLY=1`, which
  the managed systemd terminal-scope drop-in sets) expands automatically only
  while one of these apps is focused, and fails
  closed when the focused window is unknown; explicit inserts and hotkeys are
  not restricted. The daemon refuses to start with the flag and an empty
  list. Older readers that reject unknown fields will not load a config that
  sets it.
- `Settings::raw_capture_apps` (array of scope filters, default empty, omitted
  when empty) — apps explicitly assigned to a standalone raw evdev route. It
  accepts the same identity operators as `terminal_apps`; safe mode applies
  the same weak-filter restriction. Unknown focus never qualifies. Listing
  apps alone does not change routing. `wayexpand setup --backend evdev
  --evdev-apps` seeds exact identities for common browsers when the list is
  empty; an existing custom list is preserved.
- `Settings::raw_capture_fallback_enabled` (bool, default `false`, omitted
  when false) — enables the configured app scope for raw evdev. IBus setup
  currently clears this setting and disables an existing evdev companion
  because runtime ownership handoff is not yet atomic. Configure IBus alone,
  or select a standalone evdev route. evdev reads raw keyboard events globally
  and cannot detect password fields; the app list limits matching, not
  observation.
- `Settings::terminal_paste` (`"off"`, `"multiline"` or `"always"`, default
  `"off"`, omitted when off) — on the libei route, deliver replacements in
  `settings.terminal_apps` through the clipboard and Ctrl+Shift+V instead of
  typing them. When it is not `"off"` and `raw_capture_fallback_enabled` is
  true, apps in `raw_capture_apps` use Ctrl+V for replacements selected by the
  same mode; `multiline` therefore leaves ordinary short replacements on the
  direct typing route, while `always` pastes every replacement. If the
  clipboard cannot be used, only replacements within `keystroke_max_chars`
  are typed. `multiline` pastes replacements that contain a line break, exceed
  `keystroke_max_chars`, or contain characters the keyboard layout cannot
  type. The
  trigger is still erased with backspaces, and only after the clipboard holds
  the replacement. The offer carries KDE's `x-kde-passwordManagerHint=secret`
  so Klipper does not record it. WayExpand attempts to restore the prior
  selection on a best-effort basis: it checks ownership immediately before
  restoring, but the protocol has no atomic conditional restore, so a user
  copy racing that final check can still be overwritten. Paste mode needs
  `ext-data-control-v1`. It saves and restores text, HTML, file lists
  (`text/uri-list`, `x-special/gnome-copied-files`,
  `application/x-kde-cutselection`) and every offered image format, up to
  16 MiB in all, and refuses selections it cannot save completely (other
  rich representations, more than that limit, or not read in time). A selection carrying
  `x-kde-passwordManagerHint`, such as a password copied from a password
  manager, is never read or restored: paste replaces it and leaves the
  clipboard empty afterwards. It falls back to typing when
  WayExpand's temporary selection is confirmed inactive. A content
- A content pack cannot set `Settings::terminal_paste`. Older readers that
  reject unknown fields will not load a config that sets it.
- `Settings::terminal_paste_allow_clipboard_loss` (bool, default `false`,
  omitted when false) explicitly permits terminal paste to replace and later
  clear a clipboard selection whose rich or unreadable contents cannot be
  snapshotted, or that changed while it was read. Plain-text and HTML
  selections that can be read are still restored. It does not bypass incomplete MIME-list
  checks. Selections marked sensitive are cleared rather than restored
  whether or not this is set. The GUI warns that enabling it may discard existing clipboard data.
  A complete clipboard transfer during key dispatch or after the ordering
  barrier is recorded as an acknowledged, non-retryable transfer observation;
  neither phase verifies which client consumed the bytes.
- `Settings::terminal_paste_selection` (`"clipboard"` or `"primary"`,
  default `"clipboard"`, omitted when default) chooses the selection terminal
  paste uses in `terminal_apps`: the clipboard with Ctrl+Shift+V, or the
  primary selection with Shift+Insert. Other apps always use the clipboard. A
  content pack cannot set it. Older readers that reject unknown fields will
  not load a config that sets it.
- `Settings::terminal_paste_allow_multiline_typing` (bool, default `false`)
  explicitly allows synthetic Enter and Tab key delivery for terminal
  replacements containing line breaks or tabs, even when terminal paste mode
  is off. Enter may execute shell lines and Tab may invoke completion.
- `Settings::ibus_terminal_preedit` (bool, default `false`, experimental)
  lets the IBus engine expand in fields that report the terminal input
  purpose. A possible trigger is held as commit-mode preedit and then
  committed as the replacement or unchanged; nothing is deleted. Snippets
  with commands or a cursor position are refused there, and replacements with
  line breaks or tabs also need `terminal_paste_allow_multiline_typing`.
- `Settings::ibus_preedit_without_surrounding` (bool, default `false`,
  experimental) uses literal-trigger preedit in normal, non-sensitive IBus
  fields because a surrounding-text snapshot can be stale. It commits either
  the replacement or original text without raw capture or surrounding-text
  deletion. Password/PIN fields and known selections remain excluded; regex
  triggers, command-backed snippets, forms and `{{cursor}}` snippets are not
  supported in this mode, in every normal field it serves, even where the
  surrounding text would work. Regex triggers do not match; command and form
  snippets are refused as `snippet-unsupported-in-preedit`, and `{{cursor}}`
  snippets as `refused-by-policy`.
- `ExpansionConfig::output_file` (relative path string or absent, omitted
  from saved TOML and JSON when absent) — the file `wayexpand new` writes the
  snippet to. It may not be absolute or contain `..`, and command-backed
  snippets cannot set it. Older readers that reject unknown fields will not
  load a config that sets it.
- Template markers `{{{{` and `}}}}` render a literal `{{` and `}}`, and
  `{{choice:name=A|B}}` labels a choice. Before, `{{{{` was an unknown
  variable and the snippet failed validation. A literal `}}}}` in plain text
  now renders as `}}`, and an unlabelled choice whose first option contains
  `=` (`{{choice:a=b|c}}`) is now labelled `a` with options `b` and `c`.
- `wayexpand new` exits 0 after writing or printing a template, 2 (usage)
  for an unknown or ambiguous name, a missing value, an invalid `--set`, or
  an existing file without `--force`, and 3 (configuration) when the
  configuration or template is invalid. `wayexpand new --json` prints
  `{"templates": [{"trigger", "name", "output_file", "description",
  "fields", "built_in"}]}`.
- `ExpansionConfig::aliases` (list of strings, default empty, omitted from
  saved TOML and JSON when empty) — additional triggers for the same
  replacement. Older readers that reject unknown fields will not load a
  config that uses it.
- `ExpansionConfig::html` (string or absent, omitted when absent) — a
  formatted (HTML) version of a static `replacement`. Where the daemon can
  paste, apps that are not listed terminals receive it through the clipboard
  and Ctrl+V beside the plain text; elsewhere `replacement` is delivered.
  Validation rejects it with templates, commands, case propagation or a regex
  trigger (`ConfigError::InvalidHtml`). Older readers that reject unknown
  fields will not load a config that uses it.
- `ExpansionConfig::propagate_case` (bool, default `false`) — when enabled,
  typing the trigger in `UPPERCASE` or `Capitalized` form applies the same
  casing to the replacement (e.g. trigger `:sig` typed as `:SIG` yields an
  uppercased replacement). Off by default, so existing configs are
  unaffected; matching stays strictly literal unless a snippet opts in.
  It also applies to command output and to snippets that open a form,
  including the values entered there.
- `Settings::undo_chord` (string or absent, default absent) — a key chord
  (e.g. `"Ctrl+Z"`) reserved for undo after a replacement is verified in the
  target application. Backend output acknowledgment alone is not enough. The
  current IBus and daemon output paths report application results as
  unverified, so they do not create undo state and clear any older undo record.
- Template variables `{{date:FORMAT}}` (on every clock variable, with or
  without an offset), `{{uuid}}`, `{{uuid:NAME}}`, `{{random:KIND:LENGTH}}`
  and `{{random:A|B}}`. These names were unknown variables before, so no
  valid configuration changes meaning. Older readers reject snippets that use
  them.
- Template variables `date`, `time`, and `datetime` accept a relative
  offset (e.g. `{{date+3d}}`, `{{time-2h}}`); see
  [FOR_SYSADMINS.md](FOR_SYSADMINS.md) for real-world examples.
- `{{cursor}}` template marker — places the cursor at that position after
  the replacement is typed, instead of at the end. Supported on the libei
  and wlroots backends; input-method-v2 may report a cursor-position failure
  because it has no protocol-level way to move the cursor after committing
  text. A replacement that was already applied is never automatically
  retried as though it had not happened.
- `Settings::font_scale` (enum, default `"normal"`) — GUI font scaling;
  accepted values are `small`, `normal`, `large`, `extra-large`, and `huge`.
- `Settings::libei_token_persistence` (bool, default `true`) — persist the
  libei portal restoration token; set to `false` to request fresh consent.
- `Settings::fcitx5_direct_commit` (bool, default `false`) — when the libei
  route is active and a compatible Fcitx5 bridge is installed, use exact
  surrounding-text replacement and the bridge's context-bound fallback. The
  bridge is optional; unknown or transport-failed results fail closed rather
  than issuing an unverified raw erase.
- `ExpansionConfig::command` (optional, default absent) — bounded direct
  command configuration for an expansion.
- `CommandConfig::args` (array, default empty), `cache_ms` (integer, default
  `0`), `environment` (enum, default `"minimal"`), and `pass_env` (array,
  default empty) — command execution settings. `timeout_ms` defaults to
  `500` milliseconds and is bounded to `1..=5000`.

Defaults are field-specific and are part of this compatibility contract: for
example, omitted fields may default to `true`, `"normal"`, `"minimal"`,
`500`, `0`, `false`, an empty collection, or an absent optional value as
documented above. They do not all default to `null`, `false`, or empty.

**Backward compatibility guarantee:**
```toml
# Old config (0.1.0) still loads in 1.x
[[expansion]]
trigger = ":email"
replacement = "user@example.com"
```

**Forward compatibility guarantee:**
A config file written by 1.x continues to load in future minor versions (1.1, 1.2, etc.):
- New fields are added with `#[serde(default)]` or explicit default values
- Existing fields retain their meaning and type
- Fields are never removed within 1.x

**Stability:** 🔒 **Stable** — guaranteed backward and forward compatible within 1.x

---

## Breaking Changes & Major Version Bumps

To make a **breaking change** that violates the above guarantees, a new major version is required (2.0.0).

Examples of breaking changes:
- Changing the type of an existing field (e.g., `enabled: bool` → `enabled: string`)
- Removing a field or CLI command
- Changing the meaning of an exit code
- Removing fields from JSON output

Breaking changes **must**:
1. Be documented prominently in release notes
2. Be accompanied by a migration guide
3. Bump to major version (X.0.0)
4. Provide tooling or clear instructions for config migration if applicable

---

## Configuration Migration & Future Changes

**For hypothetical breaking changes in future major versions:**

1. **At-risk period:** Users of version N.x will have until version (N+1).0 to migrate
2. **Migration path:** 
   - Release notes include step-by-step migration instructions
   - An automated migration tool is provided if applicable
   - Old format continues to load if possible (with deprecation warning)
3. **Testing:** Test suite includes regression tests for old config format (like `config::tests::pre_category_config_without_new_fields_still_parses`)

---

## Dependency Stability

**Runtime dependencies:**
- Wayland protocol implementations (input-method-v2, wlroots, libei, EIS)
- systemd user services (for daemon auto-start)
- D-Bus session service (for KDE Plasma window tracking, when available)

**Build dependencies:**
- Rust 1.92+ (the workspace Minimum Supported Rust Version declared in `Cargo.toml`). Development and release CI use Rust 1.96.0 as specified in `rust-toolchain.toml`
- Standard development libraries (libwayland-dev, libxkbcommon-dev, pkg-config)

These are not guaranteed stable across 1.x (new systemd versions, wayland protocol updates), but breaking changes are flagged with upstream deprecation warnings. Distro package maintainers should test before publishing major distro updates.

**Stability:** 🟡 **Experimental** — external dependencies subject to upstream changes; WayExpand follows upstream semver

---

## What's NOT Stable

The following surfaces are **not** guaranteed stable and may change between minor versions:

- **Internal crate API** (non-public re-exports, internal modules)
- **Daemon control protocol** (socket communication format) — may be extended but not changed
- **Config reload behavior** (exact timing of propagation, error handling edge cases)
- **Performance characteristics** (matching algorithm, memory usage)
- **Error messages** (may be reworded for clarity; do not parse error text)
- **Help text** (`wayexpand help` and per-command help layout and wording)
- **Diagnostic output** (human-readable `wayexpand doctor` text output without `--json`)

---

## Testing & Validation

All stable surfaces are covered by regression tests in the test suite:

- Exit codes verified per command (see `crates/cli/src/main.rs` exit_code_for)
- JSON output shapes validated (see serde json! macros throughout CLI)
- Config backward compatibility tested (see config::tests::pre_category_config_without_new_fields_still_parses)

Configuration resource limits are maintained in
[`CONFIGURATION_LIMITS.md`](CONFIGURATION_LIMITS.md).

The machine-readable contract declarations are versioned in
`tests/contracts/`. Changes to stable JSON field names or types must update a
fixture deliberately and include a compatibility note.

Developers adding new features must maintain these stability guarantees or bump to the next major version.

---

## Questions?

For clarification on what's stable for your use case, open an issue on GitHub with your integration scenario.

`config_generation` advances only after a candidate configuration has passed validation and its engine has replaced the active matcher. A rejected reload leaves the previous generation and expansion counts active while reporting a sanitized failure. `config_active_path` therefore continues to name the source that produced the live matcher even while a different path is being loaded.

`matcher_latency_*` measures matcher processing and replacement preparation, `output_queue_latency_*` measures time from worker admission to worker start, `injection_latency_*` measures the backend transaction acknowledgement, and `output_interrupt_to_backend_return_*` measures how long an interrupted backend call takes to return after daemon observation of overlapping input. These daemon-side stages do not measure physical capture delay or when a target application paints the inserted text; those require an instrumented real-client certification harness. Percentiles are rolling-window p50/p95/p99 and dropped diagnostic samples are counted.
