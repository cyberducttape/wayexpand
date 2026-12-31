# Operations Guide

**Navigation:** [Home](../README.md) > [Getting Started](GETTING_STARTED.md) > **Operations**

## Operational health and setup deadlines

`wayexpand health` reports whether the local configuration and live daemon can
currently match expansions and whether the output worker is healthy. Its
versioned JSON contract is available with `wayexpand health --json`
(`schema_version: 9`). Its `application_coverage.focused_app_scope_state`
reports `allowed`, `outside_allowlist`, `unknown`, or `unrestricted` without
exposing the focused application's identity. Exit codes are stable for monitoring: 0 operationally
ready, 1 degraded, 2 daemon unavailable, 3 invalid configuration, 4
authorization required, and 5 internal error. “Ready” reports negotiated
runtime operation only; it does not mean that a compositor/client combination
has passed production certification.
The default human-readable output shows the problem and one next action.
Use `wayexpand health --details` for backend and route-safety evidence; JSON
always includes the complete monitoring report.
An otherwise valid configuration with zero enabled expansions is reported as
`configuration_problem` with stable error ID `WX-CONFIG-002` and exit code 3.
A daemon that started without a readable application profile assignment
file (`profile_assignments_unavailable` in its status) keeps running with
matching paused in every application, and health reports
`configuration_problem` with reason `profile_assignments_unavailable`, error
ID `WX-IBUS-PROFILES-001` and exit code 3; its status also reports
`matching_available=false` with reason `profile_assignments_unavailable`.
`wayexpand profile reset-assignments` recovers. It requests the reload
itself only when it moves a file aside for the default configuration; after
a permission repair, a manual fix, or with a custom configuration, run
`wayexpand reload` against the daemon serving that configuration.
The daemon section reports loaded enabled and disabled expansion counts so an
operator can distinguish an empty library from a matcher or output failure.
When the daemon reports unhealthy configuration, health returns
`WX-CONFIG-001`; paused matching returns `WX-INPUT-001`; and a replacement
refused by the safety policy returns `WX-POLICY-001`. These findings include
subsystem-specific next steps instead of attributing every matching failure to
the output backend. When setup selected the IBus route, the IBus engine
matches and replaces, and the daemon (if any) is only its control companion,
which never captures: health is then decided by the engine's own checks and
by the pause both recorded and applied (`route.decided_by: "ibus_engine"`,
with `ibus_configuration`, `ibus_operational` and `expansion_pause_state`),
not by the companion's capture state. A failing IBus check returns
`ibus_not_ready` with `WX-IBUS-001`; more than one engine that may be
expanding (so a pause cannot be confirmed for all of them) returns
`ibus_engines_ambiguous`, also with `WX-IBUS-001`; a recorded or pending pause
returns `paused`. Schema 9 adds `route`. If the CLI and daemon status schemas differ, health returns
`WX-VERSION-001` and points to `wayexpand upgrade --check` before recommending
any restart or upgrade.
Each item in `errors` has stable `id`, `component`, `message`,
`repair_available`, and `suggested_action` fields; the key set is pinned in
`tests/contracts/cli-json-shapes.json` for monitoring clients.
The JSON now separates `readiness.operational` from
`readiness.route_safety`. Preserve `healthy` as the operational-health alias;
automation that requires a certified safe route must also require
`readiness.route_safety.ready: true`. At present that value remains false
until production certification evidence is connected to the selected route.
`readiness.route_safety.state` is `limited` when a known capability gap exists,
`unknown` when required evidence is missing, `uncertified` when reported
capabilities have no production certification, and `certified` only when the
active route has accepted certification evidence. A route can be operationally
ready while its safety state is limited or uncertified.
The JSON report also includes `route_safety`, a concise summary of the active
route's sensitive-field signal, target-identity evidence, atomic-replacement
capability, compatibility override, and certification status. Atomicity alone
does not establish target identity. For app-scoped capture, `target_identity`
is unavailable unless both exact window identity and application identity are
available; `window_identity` and `application_identity` expose those evidence
sources separately. Schema 7 adds these separate identity fields so an exact
compositor window token cannot be mistaken for an identified application.
Schema 8 adds `output_integrity`, separating partial or uncertain transaction
history from worker liveness and application-level verification.
These limitations do not change the
operational health exit code; automation that requires the independent
execution-sandbox, input-privacy, configuration-integrity, or broker gates
must inspect `wayexpand doctor --security --json` as well.
The separate `output_integrity` object reports daemon-lifetime counts of
uncertain and partial output transactions. `review_required: true` means at
least one such outcome was recorded and its application result is unknown;
inspect the affected target before assuming its text is intact. Zero counters
mean no such outcome was observed since this daemon started, not that emitted
text has been verified. Missing counters produce `state: "unknown"`. This
signal does not change operational liveness or certify application-level text
integrity.

The GUI Diagnostics window provides quick actions for opening setup, editing
configuration, running the local matcher preview, reviewing desktop-test
instructions, refreshing version/capability evidence, and restarting the
currently selected user service after confirmation. It never grants raw-input
access or portal authorization. The desktop-test instructions distinguish
one-shot evdev/libei checks from an end-to-end test of the currently selected
route; an operator must still verify output in the target application.

`wayexpand setup --check --json` reports preflight readiness separately from
integration, runtime, and real-target insertion. In schema 2,
`ready_for_setup` and `setup_preflight_state` say only whether setup can be
attempted; the older `ready` field remains an alias for `ready_for_setup`.
Neither field means that the input route is configured, receiving text, or
working in an application. Use `readiness_levels.integrated` and
`readiness_levels.operational` for those stages. The read-only preflight always
reports `readiness_levels.target_insertion.verified: false`; an operator must
run and confirm a real-application test before treating insertion as verified.
The top-level `route_available` means only that a policy-allowed route
candidate exists. The older `route_ready` field is a compatibility alias with
the same meaning; it is not operational readiness. A configured route can be
available while setup is blocked by missing integration or runtime evidence.
The top-level `next_action.command` is the first repair supported by current
evidence. Once nothing needs repair and the selected route is already running,
it is the real-application test instead (`first_run_test.command`, or
`wayexpand-gui` when no eligible snippet exists to test with), not another
`setup --apply`. `activation.command` names the backend setup will preserve, while
`activation.required` and `activation.active` are derived from live input
source/engine or daemon-route state. `activation.consent_required` and
`activation.consent_granted` distinguish a missing explicit replacement
consent from an atomic route that does not need it; unavailable evidence is
reported as `null`. These fields do not imply that application insertion was
verified. `first_run_test.command` (also exposed as `manual_command`) and
`preview_command` are populated with an actual eligible trigger when
available; they remain `null` when none exists. The text report prints these
commands too, or explains when a suitable snippet must first be created.
Use `wayexpand health --json` for live operational health and
`wayexpand debug --test` for the interactive insertion test; it chooses only a
known harmless tutorial snippet. If none is configured, create one in the GUI
or review a snippet and pass its trigger explicitly.

For the simplest first run, run `wayexpand setup`. It selects the current
route or one recommendation, displays the planned changes, and asks once
before applying them. An absent user configuration is created from the
bundled starter template, which includes a harmless greeting for the first-run
test; a present but invalid configuration is not overwritten. Use
`wayexpand setup --check` for one read-only next action. Add `--details` to
inspect the detected desktop, installation identity, PATH resolution, and
readiness evidence. Use
`wayexpand setup --apply` when you explicitly want to skip confirmation of the
plan. It preserves an existing route; add `--mode recommended` to switch to
the current recommendation. Separate permission and optional insertion-test
prompts may still appear.
Interactive setup offers a real-app test
using an enabled static snippet. The harmless tutorial snippet is preferred,
then `;;hello`, then another eligible static snippet; the sample is not
required. Setup asks you to confirm the exact replacement in a focused text
field. Command-backed and templated snippets are excluded. A connected
backend or active service is reported separately and is not a successful
insertion test. Automated `--yes` setup does
not claim an insertion was verified; it prints the command for a later
interactive test. `wayexpand install-check --json` also reports the CLI, PATH,
and running daemon installation methods and warns when PATH shadows the current
CLI.

The `wayexpand-control.service` uses the daemon's dedicated `--source=control`
mode. This mode runs the control socket and explicit output requests without
starting either the stdin test reader or a keyboard capture source. The stdin
source remains available for test harnesses and is not the control service's
runtime.

Setup subprocess deadlines depend on the operation: service-state probes have
a five-second limit, unit enable/reload operations have a twenty-second limit,
service or IBus restarts have a sixty-second limit, and other setup commands
retain a thirty-second limit. Timeout errors say whether process-group cleanup
completed; nonzero command exits remain distinct from timeouts.

## Scoped recovery and configuration restore

`wayexpand reset --integration|--services|--preferences --check` previews a
scoped recovery operation. Applying requires `--apply --yes`. Integration
reset disables installed WayExpand user services and removes remembered evdev
and portal consent; services reset only disables services; preferences reset
backs up and removes `gui-prefs.toml`. None of these operations removes the
expansion library. The GUI Diagnostics panel offers the same preview and
confirmation flow.

Use `wayexpand backup [config] [destination]` to export a private, no-overwrite
copy. Review a restore first with `wayexpand restore <backup> --check --json`;
it validates the candidate and reports added, removed, and modified triggers
plus settings/hotkey changes, and prints an apply command bound to the reviewed
configuration and backup fingerprints. Run that exact command to create a
pre-restore backup, atomically replace the active configuration only if
neither file changed since review, then request daemon reload. The
GUI Backup / Restore panel exposes the same review-before-apply workflow.

Desktop profiles are inspected with `wayexpand backend profile --current`.
Profiles link the shared route catalog to permissions, setup steps, known
limitations, verified-application records, and certification status. The live
recommendation is separately computed from capability probes and policy; a
desktop name is not proof that its listed route is available.

## Configuration profiles

Profiles are separate primary TOML libraries stored in the private
`profiles/` directory beside the selected configuration file. For example:

```bash
wayexpand profile create personal
wayexpand profile create work
wayexpand profile switch personal
wayexpand profile assign-app org.kde.konsole work
wayexpand profile list
```

Creating a profile snapshots the current configuration and activates it.
Switching saves the latest active configuration back to its profile, validates
the target together with shared `snippets.d` layers, and atomically replaces
the active primary file. Existing app filters can keep customer or application
specific snippets scoped within each profile. Profiles are local and work
offline. Exact application assignments are stored privately in
`profiles/applications.toml`; matching pauses while the selected profile is
loaded and remains paused if validation fails. See the [profile guide](PROFILES.md)
for assignment and recovery details. Snippet layers remain shared across
profiles.

---

## Configuration

## Installation

From a checkout, run:

```sh
./scripts/install-user.sh
```

This installs versioned binaries under `~/.local/lib/wayexpand/` and stable
command links under `~/.local/bin`; service units execute through the atomically
switched `current` version pointer. Enabled upgrades verify the selected
service and restore its prior version if startup fails. The installer also copies the two backend
units and the optional Action Broker unit to `~/.config/systemd/user`, installs
an XDG desktop entry under
`~/.local/share/applications`, and creates the example configuration only when the
configuration path does not already exist. It does not overwrite an existing
configuration or start a service. After installation, run `systemctl --user
daemon-reload` and use `wayexpand doctor` before enabling one backend unit.
For a reviewed, supported session, `./scripts/install-user.sh --enable
--service=wayexpand-input-method.service` performs the user-manager reload and
activation explicitly. The installer refuses `sudo` execution because it must
install into the invoking user's home and user systemd manager.
Each unit validates the active configuration in `ExecStartPre` before starting
the daemon. Logs are sent to the journal with a stable identifier, so startup
and reload failures can be queried with `journalctl --user -u
wayexpand-input-method.service`. The broker unit is not enabled by default:
enable it only after reviewing and editing `~/.config/wayexpand/broker.toml`.
The installer also creates the private `$XDG_STATE_HOME/wayexpand` directory
and a broker service drop-in granting that resolved directory write access for
the optional audit log. This keeps custom `XDG_STATE_HOME` deployments aligned
with the systemd sandbox.

The normal configuration path is:

```text
$XDG_CONFIG_HOME/wayexpand/expansions.toml
```

or, when `XDG_CONFIG_HOME` is unset:

```text
$HOME/.config/wayexpand/expansions.toml
```

Set `WAYEXPAND_CONFIG` when running under a service manager or test harness.
The daemon parses a changed file before replacing the active configuration. An
invalid file leaves the previous configuration active.

The optional settings section currently supports a bounded rolling buffer:

```toml
[settings]
max_buffer_chars = 128
```

The accepted range is 1–4096 characters.

Replacements may use safe built-in templates. They do not execute shell
commands or external programs:

```toml
[[expansion]]
trigger = ":today"
replacement = "Today is {{date}} ({{time}} UTC)."
description = "Current UTC date and time"
tags = ["date", "time"]
match_mode = "immediate"
```

`match_mode` defaults to `immediate`, preserving older configurations. Set it
to `word-boundary` when a trigger must not match inside a larger word. This
mode waits for the next character (or an explicit boundary) before inserting,
so a trigger followed by a letter cannot flash-expand and become part of a
larger word. Boundary checks are Unicode-aware and treat letters, numbers, and
`_` as word characters.

With `match_mode = "regex"` the trigger is a regular expression, matched
against the end of what was typed. Named groups become `{{capture:NAME}}`:

```toml
[[expansion]]
trigger = ':issue(?P<number>\d+)\.'
match_mode = "regex"
replacement = "https://github.com/example/project/issues/{{capture:number}}"
```

Typing `:issue42.` replaces those nine characters with the link. The rules:

- A regex trigger fires as soon as it matches. A literal trigger that
  completes on the same keystroke wins; one still waiting for a longer
  trigger or a word boundary does not hold it back.
- The pattern sees only the typing buffer (`max_buffer_chars`), which focus
  changes, cursor keys and resets clear. A match that would begin at the
  oldest retained character after older text was dropped is refused, as for
  word-boundary triggers. `^` means the start of that buffer, not of a line.
- Syntax is the Rust `regex` crate's. It has no backreferences or
  lookaround and runs in linear time, so no pattern can stall typing.
  Patterns that can match empty text, are longer than 512 bytes, or compile
  to more than 256 KiB are refused, and a library may enable at most 64.
- Regex triggers take no aliases, `propagate_case`, commands or forms.
  `app_filter` applies as usual. If more than one regex trigger that may
  fire in the focused application matches, none fires: file order is not
  kept when layers and packs merge, so it cannot break the tie.
- A template that names a group the pattern lacks, or uses `{{capture:...}}`
  in a snippet without a regex trigger, fails validation.

Available values are `{{date}}`, `{{time}}`, `{{datetime}}` (UTC),
`{{local_date}}`, `{{local_time}}`, `{{local_datetime}}` (system time zone), `{{username}}`,
`{{hostname}}`, `{{unix_timestamp}}`, `{{newline}}`, and `{{tab}}`. Unknown
variables make validation fail before a configuration reload is activated.
Template values are rendered only when an expansion matches.

### Snippet groups

Give snippets a `group` to switch them on and off together, independent of
profiles:

```toml
[[expansion]]
trigger = ";addr"
replacement = "Example Corp, 1 Main Street"
group = "work"
```

`wayexpand group list` shows each group and whether it is on.
`wayexpand group disable work`, `enable` and `toggle` edit
`settings.disabled_groups` in place and keep the file's formatting; a
running daemon picks the change up like any other edit. A switched-off
group's snippets keep their own `enabled` value, do not expand, and cannot
be included with `{{snippet:...}}`, and `wayexpand explain` names the group.
Triggers must stay unique across all groups, so switching a group on can
never make the library invalid. Packs may put their snippets in groups, but
only your own files can switch groups off.

### Generate-only scripts

Store a reusable script as a template without registering its trigger for
keyboard expansion:

```toml
[[expansion]]
trigger = ";;nginx-check"
delivery = "generate_only"
description = "Read-only Nginx diagnostics"
output_file = "nginx-check.sh"
replacement = '''#!/usr/bin/env bash
set -euo pipefail
unit="{{field:unit=nginx.service|required|max=128|validate=systemd-unit}}"
systemctl status "$unit" --no-pager
journalctl -u "$unit" -n 100 --no-pager
'''
```

`delivery = "generate_only"` excludes the trigger from the live matcher. Typing
`;;nginx-check` leaves those characters untouched. Generate the configured
file with `wayexpand new nginx-check`, or print the rendered script to stdout
with `wayexpand new nginx-check --stdout` for review or piping to a validator,
for example `wayexpand new nginx-check --stdout | shellcheck -s bash -`.
Form fields can also be provided with `--set unit=nginx.service` or filled in
interactively. Generated files use restrictive permissions and are not run by
WayExpand. Running or piping the output to an interpreter remains an explicit
operator action. The GUI snippet editor has the same Generate only option.

### Editor completion and coding agents

`wayexpand schema --json-schema` prints a JSON Schema (draft 2020-12) for
`expansions.toml`, covering every field, enum value and limit. A test keeps
it identical to what the configuration parser accepts. Taplo and Even Better
TOML pick it up from a first line such as

```toml
#:schema /usr/share/wayexpand/schemas/wayexpand-config.schema.json
```

(the Debian, RPM and Arch packages install that file; the published copy is
`schemas/wayexpand-config.schema.json` in the repository).

`wayexpand agent-skill` prints a `SKILL.md` that teaches coding agents to
create, validate, import and diagnose snippets. It tells them never to type
text into other applications, never to run snippet commands (and that
`test` and `preview` would), and to leave the service alone.
`wayexpand agent-skill --install DIR` writes it to `DIR/wayexpand/SKILL.md`
for an agent that loads skills from `DIR`. It refuses to replace an existing
file without `--force`.

### Command-backed snippets

For trusted, local system information, an expansion may run one program
without a shell:

```toml
[[expansion]]
trigger = ":kernel"
replacement = ""
description = "Running kernel release"

[expansion.command]
program = "uname"
args = ["-r"]
timeout_ms = 500
cache_ms = 60000
environment = "minimal"
pass_env = ["KUBECONFIG"]
```

Command stdout becomes the replacement after trailing newlines are removed.
`cache_ms` is optional and defaults to `0` (no caching); when set, successful
output is reused for that many milliseconds, which is useful for stable
system facts such as the kernel release.
The general expansion-engine cache is limited to 8 MiB per engine; this is not
a process-wide limit. IBus applies stricter limits: 1 MiB per input context
and 16 MiB shared across the IBus process. These are payload-accounting caps
for cached command output, not total process-memory limits.
Command processes receive a minimal environment by default (`HOME`, `USER`,
`LANG`, and a fixed `PATH` of `/usr/local/bin:/usr/bin:/bin`). The daemon's
ambient `PATH` is not inherited in this mode. Use `pass_env` for specific
additional variables; the fixed `PATH` cannot be overridden through
`pass_env`. Use `environment = "inherit"` only as an explicit trust decision because it passes
desktop-session variables and other daemon environment values to the child.
The daemon runs expansion commands and hotkey actions on a bounded background
queue, so a slow command does not block keyboard capture or control-socket
handling. Hotkey completion is logged asynchronously; a full action queue
drops the action with a warning rather than making the input loop wait. Output
is applied only while the trigger remains the newest processed input. If the
user types, changes focus, pauses, or reloads configuration first, the output
is discarded rather than risking deletion at a moved cursor. Successful
results from stale invocations are discarded before cache updates, so they do
not populate the command cache. By default, the program receives the minimal
environment described above, receives no stdin, and has stderr discarded. Only
`environment = "inherit"` passes the daemon's user environment to the child.
Output is capped at 1 MiB, arguments are bounded, and
the timeout is limited to 1–5000 milliseconds. A missing program, non-zero
exit, timeout, invalid UTF-8 result, or oversized result produces no
expansion and is never retried as shell text. Commands are deliberately not
shell snippets: pipes, redirects, and operators are passed as ordinary
arguments. Treat command-enabled configuration as executable user content and
keep the configuration ownership and mode protections enabled.

Bundled systemd daemon and broker units delegate a private cgroup v2 subtree.
Each direct command and broker action is placed into its own child cgroup
before `exec`; timeout, cancellation, normal completion, and worker teardown
kill that cgroup with `cgroup.kill`, then also clean up its process group.
This catches descendants that fork and call `setsid()`. Managed services fail
command startup closed if delegation or Linux `cgroup.kill` support is missing.
A delegated subtree is writable by the user it runs as, so a command can
deliberately move itself out of its command cgroup; the kernel cannot prevent
that for same-user processes. When the service cgroup holds only the daemon
(as under the bundled units), every command cleanup therefore also kills
processes that moved back into the service cgroup and removes cgroups the
daemon did not create there. A command that moves itself elsewhere in the
user's cgroup tree is not contained; containment guards against accidental
leaks such as background `setsid` daemons, not against hostile commands.
This requires unified cgroup v2 with `cgroup.kill` support (Linux 5.14 or newer)
and a delegated subtree. The bundled units use systemd delegation; another
launcher must provide an equivalent subtree and permissions. The bundled units
set `WAYEXPAND_PROCESS_CGROUP=required`; this is also the default when the
variable is unset. Command startup fails closed if cgroup setup fails. Set the
variable to `disabled` to explicitly select weaker process-group cleanup, which
cannot contain a descendant that creates a new session. `wayexpand doctor --json`
reports both the configured policy and cleanup mechanism. Cgroup
containment limits lifetime, not privilege:
commands remain trusted user-configured programs and rely on the surrounding
systemd sandbox for filesystem and network restrictions.

**Command-backed expansions and systemd sandbox:** Commands run under the
daemon's systemd-enforced sandbox (see `systemd/wayexpand.service` for details).
The daemon uses `ProtectHome=read-only`, `ProtectSystem=strict`, and other
restrictions that prevent commands from writing to `$HOME`, accessing the
network, or making unauthorized filesystem changes, where the host permits
the mount namespaces they need (see [SECURITY.md](../SECURITY.md)). A command that works when
typed manually may fail when triggered by WayExpand if it requires capabilities
the sandbox forbids.

Do not relax the daemon unit or use a wrapper script to bypass this boundary.
There is no supported SRE command path in the current direct-command model.
Named actions are routed through the Action Broker when configured with
`action = "..."`. The packaged 1.x broker is a local-action broker: its service
unit denies IP networking and permits only `AF_UNIX`. It provides
policy-controlled execution and bounded output for local actions, but it is not
a supported networked or credentialed workflow boundary. Do not weaken the
whole service to enable `kubectl`, cloud, Vault, or similar actions; those need
a separately reviewed per-action sandbox profile in a future release. Enable
the broker only after creating and reviewing a local-action policy:

```sh
systemctl --user daemon-reload
systemctl --user enable --now wayexpand-action-broker.service
wayexpand doctor
```

The optional audit sink uses `$XDG_STATE_HOME/wayexpand/action-audit.jsonl`,
or `~/.local/state/wayexpand/action-audit.jsonl` when `XDG_STATE_HOME` is
unset. The installer creates the directory and a matching systemd drop-in.
Audit records contain action/request identity, caller metadata, policy hash,
timing, status, timeout, and output size; they intentionally omit arguments,
environment values, and command output. `wayexpand doctor` reports broker
health, queue drops, and audit write failures. See
[`docs/ACTION_BROKER_ARCHITECTURE.md`](ACTION_BROKER_ARCHITECTURE.md).
For managed use, set `audit_required = true` under `[broker]` and configure
`audit_path`; the broker syncs an action-starting record before execution and
the result record before reporting success. Each record has a two-second
deadline, so strict mode can add up to four seconds of latency. It syncs file contents and the parent
directory when the log is created or rotated; startup fails if that durability
cannot be established. If the final audit write fails or cannot be confirmed
after a successful command, the response explicitly says the action already
completed and warns against automatic retry. Verify the action's effects
before retrying. Unconfirmed writes also make broker audit health unhealthy.
If the start record cannot be persisted, the broker refuses to execute the
action. This mode adds filesystem sync latency and should be used only when the
durability contract is required.

**GUI command previews:** when a systemd user manager is available, the
editor's **Run in service sandbox** button runs the command in a transient
user unit (`wayexpand-preview-*.service`) with the same sandbox directives as
the packaged capture units, the same minimal environment, and the command's
timeout. Its writable config and state directories follow the resolved XDG
paths installed for the daemon. A preview therefore fails where the daemon
would. Without a systemd
user manager the button reads **Run locally (advanced)** and runs the command
directly, which matches a daemon that is also running outside systemd. The
sandbox is only as strong as the host allows; see the host limitation in
[SECURITY.md](../SECURITY.md). Named actions always run through the broker.

For full details on sandbox behavior and command execution constraints, see
`SECURITY.md`'s section on command expansions.

Configuration files are capped at 16 MiB and 10,000 expansion entries to keep
reload memory and parsing cost bounded. Triggers and replacements containing
NUL characters are rejected because text-injection protocols cannot represent
them safely. The configured path must resolve to a regular file; directories,
FIFOs, and device nodes are rejected so a service reload cannot block on or
consume an unintended filesystem stream. Personal configuration files must be
mode 0600 because snippets can contain private data. Root-owned managed
configuration may be readable, such as mode 0644, but must not be writable by
group or other users. Every ancestor directory must also be owned by the current
user or root and non-group/world-writable, unless it has sticky protection (as
with a root-owned `/tmp`), to prevent path replacement during reload. The file
must be owned by the current user or root. Symlinked configuration paths are
supported, but validation and loading use the resolved target path so the
target's ancestor directories are held to the same rules.
For root-owned generic configuration, every ancestor directory must also be
root-owned; a root-owned file below a user-owned directory is rejected because
that directory's owner could replace the file entry. This rule also applies to
root-managed files placed in sticky directories such as `/tmp` (which itself
must remain root-owned).

If an existing home configuration directory is group/world-writable, tighten
it before validation:

```sh
chmod go-w ~/.config
chmod go-w ~/.config/wayexpand
wayexpand doctor
```

This check is intentional: a writable ancestor could replace a trusted config
file between validation and reload.

## Diagnostics

Print the installed component versions when collecting a bug report:

```sh
wayexpand --version
wayexpand-daemon --version
```

```sh
wayexpand doctor [config]
wayexpand check --all --json
wayexpand config show --json
wayexpand config validate --json
wayexpand config diff --json old.toml new.toml
wayexpand service status --json
wayexpand certify --json
wayexpand compatibility-report
wayexpand compatibility-report --json
wayexpand backend
wayexpand test ';;hello'
wayexpand preview ':today'
wayexpand list
wayexpand validate
wayexpand search email
wayexpand list --json
wayexpand preview ':today' --json
wayexpand set-enabled ':sig' off
wayexpand set-mode ':sig' word-boundary
wayexpand-ui
wayexpand-gui
wayexpand status
wayexpand status --json
wayexpand reload
wayexpand pause
wayexpand resume
wayexpand stop
RUST_LOG=wayexpand_daemon=info wayexpand-daemon
bash scripts/smoke-daemon.sh
bash scripts/test-doctor.sh
bash scripts/test-install-user.sh
```

`wayexpand compatibility-report --json` uses `schema_version: 4`. Its
`active_route` object describes the daemon capture route's source/backend,
capture scope, expansion scope, matching availability, sensitive-field signal,
and insertion atomicity. An evdev daemon route can restrict where the matcher
expands to configured terminals while still observing keyboard input globally;
the report shows these scopes separately. IBus and evdev are currently
mutually exclusive expansion owners because runtime handoff is not atomic.
These are
daemon-level capabilities, not proof that a target application received or
displayed text. IBus registration and engine activity are reported separately
from the active capture route because an installed or selected IBus engine can
coexist with another daemon route. The report never calls an engine activity
counter a verified insertion: `overall` remains
`not_yet_verified_end_to_end`. The field
`ibus_output_emitted_unverified_since_start` means the IBus engine submitted
replacement signals; it is not evidence that the target application applied
them. A separate, reviewed test of the target
application is required before claiming a working insertion scenario. The
IBus activation check can be `not_active_route` when IBus is running but another
capture source is selected; `not_tested` means route identity or engine state
is unknown.

`doctor` reports implementation state, configuration ownership/mode and parse
status, validates the control-socket parent and existing path permissions, and
performs non-invasive availability checks where possible, including a
writable-open check for `/dev/uinput`. A backend marked `RequiresPermission`
needs an operating-system or portal grant. `ActionRequired` means a setup step
remains but no permission grant is implied; `NotImplemented` means that
environment access alone does not make the backend selectable or usable.
`doctor` exits nonzero when
configuration, policy, output health, or required capture readiness fails. It
also fails when the currently selected IBus route has an actionable, stable
blocker such as KWin's IBus Wayland bridge being unavailable or legacy
`GTK_IM_MODULE`/`QT_IM_MODULE` overrides conflicting with the native route.
An installed but unselected IBus route remains informational.
Per-field activity that has not yet been observed is not treated as a host
failure; test the target application with `wayexpand ibus watch` or
`wayexpand debug --test`.

The stdin harness bounds each input line at 1 MiB. Oversized or invalid UTF-8
lines are discarded and logged without including their contents or stopping the
daemon.
The engine also bounds the number and total size of expansion results produced
from one text event, clearing the pending matcher state when that budget is
reached.

The daemon's `status` response includes `config_state=ok` when the active
configuration is accepted. `config_state=reload-rejected` means the daemon is
still using the last known-good configuration after an invalid, inaccessible,
or unstable edit. A `state=reconnecting` input-method status means matching is
disabled until the compositor connection is restored.

The smoke test exercises this status contract by rejecting an invalid edit,
restoring the valid file, and verifying recovery to `config_state=ok`.
Reload failures also emit a sanitized reason in the daemon log (for example,
`invalid TOML` or insecure permissions) without logging configuration paths,
triggers, or parser payloads.

The daemon exposes a user-owned `0600` Unix socket at
`$XDG_RUNTIME_DIR/wayexpand.sock` (or `WAYEXPAND_SOCKET`) for lifecycle
commands. Its immediate parent and all ancestors are validated for trusted
ownership and permissions before the path is resolved and bound. If no runtime
directory exists, the daemon continues without the socket and reports that
condition.

`wayexpand pause` disables matching and clears buffered trigger state without
stopping the daemon. `wayexpand resume` re-enables matching. The current pause
state is included in `wayexpand status`, which makes this useful as an
emergency privacy control before handling sensitive text.

The pause reaches every process that expands triggers. The daemon records it
in a small state file beside its socket (`wayexpand.sock.paused` in the same
private runtime directory) and applies it to its own capture route; the
WayExpand IBus engine, a separate process on the IBus route, watches that
file and applies it to every input field. Every pause and every resume is
its own operation with its own revision, and each process publishes the
operation it has applied, so a request is confirmed only by its own
operation: if another pause or resume is recorded before yours is confirmed,
yours is reported as superseded rather than confirmed by the other one. A
state file that is unreadable, malformed or not private to you counts as
paused.

A trigger prefix held as terminal preedit is committed unchanged before the
next key, and pending command-backed results are discarded. An edit that had
already been authorized when the pause arrived finishes whole, and the pause
is confirmed only after it has; no new expansion is authorized once the
pause is confirmed. `wayexpand pause` and `wayexpand resume` (and the GUI's
and TUI's pause controls) report success only when the daemon has applied
the operation and the running IBus engine has confirmed it, or when no
WayExpand IBus engine process runs for your user. A running engine whose
status is missing or stale, several running engines, or an engine that
predates the shared pause are reported as not confirmed, with what to do
next. Only engines that use the same runtime directory and control socket
count. `wayexpand ibus status` compares the recorded pause with the one the
engine applies: it shows `Expansion: PAUSED` only when the engine applied
the recorded pause itself, and `PAUSE REQUESTED` or `RESUME REQUESTED` while
the engine lags behind. Its `--json` form includes `expansion_paused`,
`expansion_pause_operation` and `expansion_pause_state` (`running`,
`paused`, `pause_pending`, `resume_pending`, `unknown` or `unsupported`;
`null` while the engine serving this route has published no usable status,
and `unknown` while several engines run).
The pause lasts for the login session, survives a daemon or IBus restart,
and is never cleared by an application-profile change, a configuration
reload, or a sensitive field. Resuming does not override a sensitive field
or an organization policy.

Machine-readable list, preview, and status forms are available with `--json`.
They are intended for desktop UI integrations and scripts; status values such
as `paused` and booleans are emitted as typed JSON values rather than parsed
human-readable strings.

Espanso libraries can be converted without modifying the source file:

```sh
wayexpand import espanso ~/.config/espanso > imported.toml
wayexpand validate imported.toml
```

SIGINT and SIGTERM request the same graceful shutdown path as `wayexpand stop`.
The shipped units automatically restart failures but stop trying after five
starts within 60 seconds, preventing a compositor incompatibility from causing
an unbounded restart loop.

## Services

Ordinary installers do not install the stdin harness as `wayexpand.service`.
That unit remains in the source tree only for deterministic daemon lifecycle
tests. Installers and packages ship these daemon units, of which only one runs
at a time because they share the control socket:

- `wayexpand-input-method.service` — input-method-v2 capture and output.
- `wayexpand-evdev.service` — raw evdev capture; inert without the consent
  marker at `~/.config/wayexpand/evdev-sensitive-fields-ack` (a fixed path:
  systemd checks it before any `XDG_CONFIG_HOME` applies). Setup creates the
  marker only after `--accept-raw-capture` or an equivalent GUI confirmation.
- `wayexpand-control.service` — no keyboard capture; the control socket,
  quick insert and hotkeys beside the IBus route.

Recovery advice in `wayexpand doctor` names the unit that is actually
installed and enabled, or recommends `wayexpand setup` when none is. Setup
should be the first step for a new user:

```sh
wayexpand install-check --json
wayexpand setup --check --json
wayexpand setup --apply
wayexpand ibus status
```

`install-check` reports the installed-artifact level only. `setup --check`
separates installed files, live integration (including loaded systemd units,
IBus registry/engine resolution, and PATH/CLI/daemon installation identity),
and operational runtime evidence (daemon protocol/build/config/output health
and IBus engine state). Its `default_config_template` check means a starter
template shipped with the installation is present; `active_configuration`
separately means the user's selected config exists and parses. Source and
release-archive installs include the template in the versioned payload, while
the active config remains under the user's XDG configuration directory. A
mixed user-local and distribution installation is
reported as a path-identity warning, including the resolved CLI, PATH, and
daemon executable paths. Setup preflight still does not prove insertion:
target insertion remains `not_tested` until a harmless trigger is checked in a
focused application. The check never grants raw-input access or portal consent.
`wayexpand repair
--check` reports missing user-unit links, and `wayexpand repair --apply` only
creates links for the packaged control and input-method services before
reloading the user systemd manager. It does not enable or start either service.

User-scoped content-addressed installs preserve the previous payload across an
upgrade. After installing a newer payload, run:

```sh
wayexpand upgrade --check --json
wayexpand upgrade --apply
```

The check reports whether the running CLI resolves to the active payload. If a
developer build or another installation is shadowing it, run the `wayexpand`
binary from the active payload before applying an upgrade; `--apply` refuses
when that identity cannot be verified. `--rollback` remains available from a
different CLI as a recovery path and restores only the validated saved payload.

Apply validates the active configuration, restarts the active managed daemon,
and verifies daemon build identity and status-protocol compatibility. It also
restarts an already-active Action Broker. The read-only check identifies the
process path, PID, and owning unit for each restart it can safely map; it does
not guess an unrelated active unit when the daemon's reported route has no
matching service. A failed health check restores the saved payload where
available. `wayexpand upgrade --rollback` explicitly
restores that payload. Package-manager installations should first be upgraded
or rolled back with their package manager; `upgrade --rollback` applies only
when a content-addressed per-user previous payload was saved. An IBus engine
process belongs to `ibus-daemon`, so restarting the WayExpand user service
does not reload it; the upgrade report calls out that separate operation.

`wayexpand setup` is an interactive onboarding command. It presents the
Recommended, Maximum compatibility, and Experimental modes, then selects the
safest detected path. `--yes` supports reviewed automation. It never changes
raw-input permissions or grants portal consent; those remain explicit security
decisions. The GUI's one-click setup runs this command off the UI thread and
allows up to three minutes for authentication and desktop integration to
finish; the in-progress operation can also be cancelled.
Use `wayexpand explain-backend` for protocol-level diagnostics.

For expert manual backend selection, the input-method and evdev services remain
available:

```sh
systemctl --user enable --now wayexpand-input-method.service
systemctl --user status wayexpand-input-method.service
```

The input-method source retries both startup and later retryable Wayland
transport loss with bounded backoff, and marks the engine sensitive while
disconnected. It still fails permanently on unsupported protocol behavior. A
running harness unit is never proof that desktop capture is active. Enable only
one of these units at a time because both use the same control socket and
configuration path.

The stdin harness retries transport failures while starting a selected
`wlroots` or `libei` output session, and recovers the session after it has been
established. The failed replacement is deliberately not replayed: a transport
error can occur after the compositor has already accepted some or all of the
queued text, so replaying could duplicate user data. The matcher is reset, the
status reports `state=reconnecting`, and later input is held until a new backend
session is established. Unsupported compositor protocols fail immediately;
portal authorization failures are not retried automatically, so a user denial
does not cause repeated consent prompts. Validation and other non-retryable
injection errors remain fatal.

For a manual output-path test in a compositor that exposes the wlroots virtual
keyboard protocol:

```sh
wayexpand-daemon --backend=wlroots /path/to/expansions.toml
```

This still uses stdin as its input source; it is an integration harness, not a
global keyboard service.

The input-method-v2 path is explicit and currently the only integrated global
source:

```sh
wayexpand-daemon --source=input-method /path/to/expansions.toml
```

It must be tested on the target compositor. Unsupported non-text keys are
discarded individually and clear the pending trigger; missing or invalid
surrounding text remains a visible fail-closed error rather than an unsafe
deletion. Each Wayland connection attempt has a five-second
discovery deadline; retryable startup failures are retried with bounded
backoff, while protocol failures remain fatal. It is not enabled by the
systemd unit by default.

For a direct libei/EIS session, set `LIBEI_SOCKET` and opt in explicitly:

```sh
LIBEI_SOCKET=wayland-0-eis wayexpand-daemon --backend=libei /path/to/expansions.toml
```

Relative socket paths are resolved below `XDG_RUNTIME_DIR`. If
`LIBEI_SOCKET` is unset, explicitly selecting `--backend=libei` starts an XDG
RemoteDesktop portal session and may display an authorization dialog.

### Portal Permission Persistence

When using the RemoteDesktop portal (libei without direct `LIBEI_SOCKET`), a
restoration token is stored after the first successful connection at:

```text
$XDG_CONFIG_HOME/wayexpand/libei-portal-token
```

or:

```text
$HOME/.config/wayexpand/libei-portal-token
```

The token is stored with restricted permissions (mode 0600, user-only readable).
WayExpand validates the parent chain and file ownership, refuses token
symlinks, and writes through a durable atomic replacement (`fsync` before the
rename and on the containing directory). Save or validation failures are
reported as portal connection errors rather than silently discarding the token.
On subsequent daemon starts, the stored token is passed to the portal to restore
the previous session, skipping the user consent dialog if the token is still valid.

The service units explicitly set `WAYEXPAND_PORTAL_TOKEN_PATH` to
`%h/.config/wayexpand/libei-portal-token`, so their systemd writable-path grant
remains correct even when `XDG_CONFIG_HOME` is customized. Standalone daemon
invocations may set this variable to an explicitly trusted location; the CLI
uses the same variable for portal status and reset operations.

If the token expires or the user revokes permissions, the portal will display the
authorization dialog on the next connection attempt. To manually reset permissions,
use `wayexpand portal reset`, which applies the same path and ownership checks.

## Native backend prerequisites

The direct libei backend is built from the pure-Rust protocol implementation
and requires a compositor/EIS server plus an explicitly configured
`LIBEI_SOCKET`. The portal-backed path uses the desktop's XDG RemoteDesktop
portal and requires user consent (one-time, with token persistence). Portal 
revocation or compositor restart is reported as an injector failure; the stdin 
daemon reconnects the output session with bounded backoff. Because a transport 
failure may be ambiguous after queued events were sent, the current replacement 
is not replayed. Direct EIS handshakes and device discovery have a five-second 
I/O deadline so a stale endpoint cannot hang daemon startup indefinitely.
## Monitoring and health checks

Use the machine-readable doctor command from a service check or fleet probe:

```sh
wayexpand doctor --json ~/.config/wayexpand/expansions.toml
```

The JSON document contains `healthy`, `config`, `control_socket`, `wayland`,
and `backends` fields. `daemon_resources` reports best-effort memory, task,
and open-file headroom for the WayExpand user services, alongside
`action_broker_resources`. Open-file headroom uses the busiest process in each
unit because systemd's `LimitNOFILE` applies per process. Resource failure
hints contain only known exhaustion categories, never journal text. These
fields may be unavailable when the user manager or `/proc` does not expose the
needed counters. The command exits non-zero when the configuration is invalid
or a configured runtime socket is missing. It intentionally does not run
compositor connection probes, so checks remain bounded and side-effect free.

For a running daemon, prefer the control API for liveness and operational
state:

```sh
wayexpand status --json
```

The human-readable doctor output also shows resource headroom for active
WayExpand daemon services and the optional Action Broker. These observations
help explain `EMFILE`, `EAGAIN`, and cgroup memory failures; they do not change
the services' configured limits.

The control socket is user-owned and mode `0600`; do not expose it through a
shared filesystem or proxy it over a network.
On Linux, the daemon also checks `SO_PEERCRED` and accepts requests only from
its own UID. This does not distinguish applications running under the same
user. For managed deployments that should keep applications from requesting
insertion or lifecycle changes, set
`[organization] disable_control_socket_mutations = true` in the root-managed
policy. The setting disables socket mutations regardless of expansion audit
mode; service-manager controls remain available to the logged-in user.

Each control request uses one absolute two-second deadline for Unix-socket
connection establishment, command write, and response read. This bounds the
complete client operation; the response is also limited in size. A timeout
does not establish whether a state-changing request reached the daemon, so
check the resulting state before submitting it again.

### Prometheus metrics

`wayexpand metrics` prints the daemon's health and counters in the Prometheus
text format for node_exporter's
[textfile collector](https://github.com/prometheus/node_exporter#textfile-collector).
It contains no snippet content: no triggers, replacements, commands, window
titles or paths. With `--output FILE` it replaces the file atomically, so the
collector never reads a half-written file. A stopped daemon or an invalid
configuration is reported as a value (`wayexpand_daemon_up 0`,
`wayexpand_config_valid 0`) and the command still exits 0.

The daemon and control socket belong to the logged-in user, so collect from a
user timer and point node_exporter's `--collector.textfile.directory` at a
directory that user can write:

```ini
# ~/.config/systemd/user/wayexpand-metrics.service
[Service]
Type=oneshot
ExecStart=wayexpand metrics --output %h/.local/state/wayexpand/metrics/wayexpand.prom

# ~/.config/systemd/user/wayexpand-metrics.timer
[Timer]
OnBootSec=1min
OnUnitActiveSec=1min

[Install]
WantedBy=timers.target
```

Useful alerts:

| Expression | Meaning |
|---|---|
| `wayexpand_daemon_up == 0` | The daemon is not running for this user |
| `wayexpand_daemon_build_matches == 0` | The daemon is older than the installed CLI; restart it after an upgrade |
| `wayexpand_config_valid == 0` or `wayexpand_daemon_config_ok == 0` | The configuration on disk, or the daemon's last reload, failed |
| `increase(wayexpand_daemon_output_reconnect_total[1h]) > 5` | The output backend keeps reconnecting |
| `wayexpand_daemon_output_healthy == 0` | Output is stalled or refusing replacements |
| `count by (route_id) (wayexpand_daemon_route_info)` | Which capture/output routes the fleet actually runs |

To share a diagnostic artifact with support or attach it to a fleet ticket,
generate the allowlisted report:

```sh
wayexpand support-bundle --output wayexpand-support.json
```

The version 4 JSON file is created with mode `0600` and is never overwritten.
It includes allowlisted route and protocol summaries, bounded IBus and daemon
event counters, and systemd service state, restart count, exit status, and
stable error IDs. Output acknowledgements are reported as unverified; the
report does not claim that the target application changed its text. It
deliberately excludes configuration paths, snippet
triggers and replacements, policy contents, credentials, and raw journal or
error strings. The GUI's Diagnostics panel offers **Export Support Report**,
shows the exact JSON for review, then saves it with owner-only permissions.
Review the report before sharing; desktop and backend metadata can still
identify the general workstation environment.
