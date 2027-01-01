# Template variables

A replacement can contain `{{variable}}` markers that are filled in when the
snippet expands. Unknown variables are configuration errors, so a typo never
reaches an application. Rendering never runs a shell.

Variables have different trust levels. Built-ins are always available; the
others must be enabled explicitly and can be disabled by organization policy.

## Built-in (always available)

| Variable | Value |
| --- | --- |
| `{{date}}`, `{{time}}`, `{{datetime}}` | Current UTC date (`YYYY-MM-DD`), time (`HH:MM:SS`), or both (ISO 8601, ending in `Z`) |
| `{{local_date}}`, `{{local_time}}`, `{{local_datetime}}` | The same in the system time zone; `local_datetime` ends with the UTC offset, for example `2026-10-11T09:30:00-06:00` |
| `{{date+3d}}`, `{{time-90m}}`, `{{local_datetime+1w}}` | Any of the above with an offset in `m`, `h`, `d`, or `w`. Days and weeks are calendar days at the same clock time, also across daylight saving changes; hours and minutes are elapsed time |
| `{{datetime@America/Denver}}`, `{{time+1d@Asia/Tokyo}}` | `date`, `time` or `datetime` in a named time zone (below) |
| `{{unix_timestamp}}` | Seconds since 1970-01-01 UTC |
| `{{username}}`, `{{hostname}}` | The login name and the machine's host name |
| `{{newline}}`, `{{tab}}` | A line break or a tab |
| `{{cursor}}` | Where the cursor ends up after expansion (one per snippet) |
| `{{date:FORMAT}}`, `{{local_date+1d:FORMAT}}` | Any clock variable, with or without an offset, in your own format (below) |
| `{{uuid}}` | A new random UUID (version 4) each time |
| `{{uuid:NAME}}` | One random UUID per name, repeated wherever the name appears in the same expansion |
| `{{capture:NAME}}` | The text a named group of the snippet's regex trigger matched (see `match_mode = "regex"` in [OPERATIONS.md](OPERATIONS.md)); empty for a group that took no part |
| `{{random:KIND:LENGTH}}` | LENGTH random characters (1–256) of a KIND: `hex`, `digits`, `lower` (a–z, 0–9), `alpha`, `alnum`, or `password` |
| `{{random:A\|B\|C}}` | One of 2–32 options, picked at random |

### Date formats

A format follows the clock variable after a colon. With a format, `date`,
`time` and `datetime` all mean "now, in UTC", and the `local_` names "now, in
the system time zone". The format decides what is shown:

```toml
[[expansion]]
trigger = ":today"
replacement = "{{local_date:%A %-d %B %Y}}"         # Friday 9 October 2026

[[expansion]]
trigger = ":due"
replacement = "Due {{local_date+1w:%a %b %-d}}"      # Due Fri Oct 16

[[expansion]]
trigger = ":ts"
replacement = "{{local_datetime:%F %H:%M %:z}}"     # 2026-10-09 08:05 -06:00
```

When clocks go back, a `d` or `w` offset can land on a clock time that is
shown twice: it means the first of the two. When they go forward, it can land
on one that is skipped: it moves on by the skipped time, so 02:30 becomes
03:30. Use `{{local_datetime+24h}}` for exactly 24 hours from now.

### Time zones

Add `@` and an IANA time zone name to `date`, `time` or `datetime`, after
any offset and before any format. Daylight saving time is applied for the
moment shown, so `{{datetime+182d@America/New_York}}` shows the same clock
time as now with the UTC offset of that day:

```toml
[[expansion]]
trigger = ":utc"
replacement = "{{datetime@UTC:%F %H:%M:%S}} UTC"    # 2026-10-09 14:05:00 UTC

[[expansion]]
trigger = ":denver"
replacement = "{{datetime@America/Denver:%F %H:%M %:z}}"  # 2026-10-09 08:05 -06:00

[[expansion]]
trigger = ":tokyo-tomorrow"
replacement = "{{date+1d@Asia/Tokyo}}"
```

Zones come from the system's time zone database (`/usr/share/zoneinfo`,
the `tzdata` package), so they follow its updates. A misspelled or missing
zone is a validation error before the snippet is ever typed. `local_` names
already mean the system zone and take no `@`.

| Code | Meaning | Code | Meaning |
| --- | --- | --- | --- |
| `%Y` | Year (2026) | `%y` | Year, two digits (26) |
| `%m` | Month (10) | `%B` / `%b` | Month name (October / Oct) |
| `%d` | Day (09) | `%e` | Day, space-padded ( 9) |
| `%A` / `%a` | Weekday (Friday / Fri) | `%u` / `%w` | Weekday number, Monday=1 / Sunday=0 |
| `%H` | Hour, 24-hour (14) | `%I` | Hour, 12-hour (02) |
| `%M` | Minute | `%S` | Second |
| `%p` | AM or PM | `%j` | Day of the year (282) |
| `%F` | `%Y-%m-%d` | `%T` | `%H:%M:%S` |
| `%R` | `%H:%M` | `%D` | `%m/%d/%y` |
| `%z` / `%:z` | UTC offset (-0600 / -06:00) | `%Z` | `UTC`, or the offset for local time |
| `%s` | Unix timestamp | `%%`, `%n`, `%t` | A literal %, newline, or tab |

`%-d`, `%-m`, `%-H`, `%-I` (any number with `-`) drop the leading zero:
`%-m/%-d` is `10/9`. Names are always English, so a snippet renders the same
on every machine and, being ASCII, they type on every output route. An unknown code is a configuration error.

### Random values

Random values come from the system's cryptographic random number
generator. If it is unavailable the snippet does not expand. They are not
written to logs, but like any typed text they can end up in the
application's own history, so treat `{{random:password:20}}` as a quick
generator, not a password manager. `password` uses letters, digits and `-_.`,
without look-alikes (`l`, `I`, `O`, `0`, `1`), so it needs no escaping in URLs,
YAML values or shell commands.

```toml
[[expansion]]
trigger = ";k8sname"
replacement = "app-{{random:lower:6}}"

[[expansion]]
trigger = ";req"
replacement = "X-Request-ID: {{uuid:id}}{{newline}}# trace {{uuid:id}}"
```

## Snippet includes

`{{snippet:TRIGGER}}` inserts another snippet's text, by its trigger or an
alias. Only enabled, static snippets can be included; command-backed snippets
cannot. Includes may nest up to 8 levels; a cycle is a configuration error, as
is an included snippet containing `{{cursor}}`.

### Resource budgets

Template dependency analysis and template rendering have separate budgets.
During configuration validation, static dependency analysis is bounded to
250,000 operations for the configuration generation. If that deterministic
analysis budget is exhausted, the generation is rejected with a resource
limit error; a snippet does not become unavailable merely because it appears
later in the file. Dependency analysis has no wall-clock cutoff, so validation
does not change with CPU load.

Each render is limited to 1 MiB of output, 4,096 include visits, and 100,000
template operations. Runtime rendering and previews also have a 100 ms deadline.
Configuration validation uses the same deterministic operation/include
limits but omits the wall-clock deadline. These are safety bounds, not latency
or throughput guarantees.

```toml
[[expansion]]
trigger = ":sig"
replacement = "Best regards,{{newline}}Sam"

[[expansion]]
trigger = ":thanks"
replacement = "Thanks for the update.{{newline}}{{newline}}{{snippet::sig}}"
```

## Environment variables

`{{env:NAME}}` reads an environment variable of the expanding process, but only
names listed in `settings.template_env` can be read. Any other name is a
configuration error. An unset listed variable expands to nothing.

```toml
[settings]
template_env = ["TICKET_PREFIX"]

[[expansion]]
trigger = ":tk"
replacement = "{{env:TICKET_PREFIX}}-{{cursor}}"
```

## Clipboard

`{{clipboard}}` inserts the current clipboard text. It is off by default,
because the clipboard often holds passwords. Enable it explicitly:

```toml
[settings]
allow_clipboard = true
clipboard_mode = "fresh" # prefetch (default), fresh, or disabled

[[expansion]]
trigger = ":quote"
replacement = "> {{clipboard}}"
```

The daemon reads the clipboard directly over the `ext-data-control-v1`
protocol where the compositor offers it (KWin 6 does), and otherwise with
`wl-paste` (from wl-clipboard), with a 150 ms limit, and never logs the
contents. Each read opens its own short-lived connection and takes no
keyboard focus. (wl-clipboard 2.2.1 and older cannot use `ext-data-control-v1`
and open a small focus-taking window instead, which moves focus away from the
window being typed into.) `prefetch` starts the read as soon
as the typed text can only become such a trigger; the value is used once and
erased after two seconds if the trigger is not completed. `fresh` skips that
early read and reads at render time. `disabled` blocks the variable even when
`allow_clipboard` is enabled. Nothing watches the clipboard in the
background. If the clipboard cannot be read, the snippet does not expand.
The IBus engine does not support the clipboard variable.

## Form fields (interactive snippets)

A snippet with fields opens a small form when it is triggered, so one snippet
can produce a filled-in ticket reply, incident note, or email:

```toml
[[expansion]]
trigger = ";;assign"
replacement = """Hello {{field:name}},

Your ticket {{field:ticket=OPS-}} has been assigned to {{field:agent}}.

Current status: {{choice:Open|Waiting on customer|Resolved}}

{{cursor}}"""
```

| Marker | Form input |
| --- | --- |
| `{{field:name}}` | A text box labelled *name*. Repeating the marker reuses the value. |
| `{{field:name=default}}` | The same, prefilled. `{{prompt:name}}` is a synonym. |
| `{{choice:A\|B\|C}}` | A drop-down with 2–32 options. |
| `{{choice:name=A\|B\|C}}` | The same, labelled *name*; repeating it reuses the value. |
| `{{datefield:reported_at=today}}` | A calendar date picker; use `today` or an ISO date such as `2026-10-27` as the default. |

Add `|required` to reject blank text, and `|min=N` or `|max=N` to constrain
the character count (text fields only). For example,
`{{field:hostname|required|max=253}}`. A named choice can set a default with
`;default=VALUE`, which must be one of its options; for example,
`{{choice:severity=Low|Medium|High;default=High;required}}`.

For insert-only shell command templates, `{{shellq:NAME=DEFAULT|required|max=N}}`
collects a text field and renders it as one POSIX shell-quoted word. Repeat it
as `{{shellq:NAME}}` to reuse the entered value. Shell-quoted form values reject
terminal control characters, including newlines, carriage returns, tabs, and
escape sequences. The same `min`, `max`, and `validate` constraints available
on `{{field:...}}` markers can be applied to `{{shellq:...}}` values. Quoting
protects shell word boundaries when an operator later runs the command; it
does not make the command safe to execute or authorize execution. WayExpand
inserts the completed command for review and does not press Enter. The form
shows a live preview of the exact field-only text that will be inserted.

## Opt-in terminal context

An explicitly invoked `wayexpand context render <trigger>` can render a static
snippet with a fresh shell integration report or context supplied on the
command line. Supported values are `{{context:shell}}`,
`{{context:remote_host}}`, `{{context:environment}}`,
`{{context:project_root}}`, `{{context:kubernetes_context}}`, and
`{{context:container}}`. For a context value used as a command argument, use
`{{shellq:context:remote_host}}` (replace the key as needed); this quotes one
POSIX shell word for Bash, Zsh, or Fish. The unquoted forms are for display in
comments or prose only.

Context-dependent templates fail closed when context is missing or expired.
The normal desktop expansion engine does not guess a focused terminal's shell,
SSH target, or Kubernetes identity. `context render` accepts only static text
snippets, validates their form fields, prints a review preview, and never types,
pastes, or executes it. Multi-line output is text for review; do not paste a
whole block into an interactive shell that may execute pasted newlines. Select
individual reviewed commands and run them manually in the intended session.

Kubernetes fields support `validate=dns-label` for namespaces and container
names, `validate=kubernetes-name` for pod names, and
`validate=kubernetes-duration` for positive Go-style durations up to 30 days
(for example `15m` or `1h30m`). These checks run in the form and again when
the daemon renders submitted values.

Kubernetes inspection snippets require an explicit, validated context, so they
cannot silently inherit a different `kubectl` default. The `;klogs` workflow
asks for context, namespace, pod, container, duration, and line count. Its CLI
preview pre-fills the context from the opt-in shell integration when available;
the context remains editable and visible. For an explicit preview that does not
need shell integration, supply the context directly:

```sh
wayexpand context render ';;kube-logs' --shell bash \
  --kubernetes-context staging-west \
  --set 'field:namespace=payments' \
  --set 'field:pod=api-7f8c9d6b4f-2kq' \
  --set 'field:container=api' \
  --set 'field:since=15m' \
  --set 'field:lines=200'
```

The command prints the exact shell-quoted command and context selected. It
never invokes `kubectl`; review the target before manually running or pasting
the command. In ordinary desktop expansion, the form always asks the operator
to choose the context. The preview labels the target as unverified: a context
name is not proof that it exists in kubeconfig or points to the intended
cluster, and WayExpand does not contact Kubernetes. Infrastructure-changing
operations need a separately authorized action and explicit confirmation.

```toml
[[expansion]]
trigger = ";tlscheck"
replacement = "openssl s_client -connect {{shellq:domain=example.com|required|max=253}}:{{shellq:port=443|required|max=5}} -servername {{shellq:domain}} -verify_return_error -showcerts </dev/null 2>/dev/null | openssl x509 -noout -subject -issuer -dates -ext subjectAltName"
```

An incident-response form can collect structured details before inserting a
ready-to-share update:

```toml
[[expansion]]
trigger = ";incident"
replacement = """Incident report — {{datefield:reported_at=today|required}}
Host: {{field:hostname|required|max=253}}
Severity: {{choice:severity=Low|Medium|High|Critical;default=High;required}}
Summary: {{field:summary|required|min=10|max=2000}}
Resolution: {{field:resolution|required|min=3|max=4000}}
{{cursor}}"""
```

Required, explicitly named form fields can also feed a named Action Broker
action. Each field must have a matching administrator-defined parameter
schema; see [parameterized actions](ACTION_BROKER_ARCHITECTURE.md#parameterized-actions-from-forms).
Text is passed as a single argv value and is never interpolated into shell
syntax. The broker rejects values outside its schema.

The GUI blocks insertion until all required values and constraints are valid.
Date values are checked as real calendar dates in `YYYY-MM-DD` format.

Tab moves between fields, Enter inserts, and Escape cancels, leaving the typed
trigger in place. While the form is open, expansion is paused so typing in the
form cannot trigger other snippets. After you press Enter, the trigger is erased
and the filled text typed only if focus has returned to the exact original
toplevel window and not into a password field. A backend that cannot provide a
bounded, exact window identity refuses to open the form; it will not guess based
on app ID or title, since multiple windows can share both.

Returning to the right window does not prove the caret is still after the
trigger: a click inside that window can move it, and no capture backend can see
mouse input. Forms therefore open, and their results are applied, only on output
routes whose replacement guarantee is `verified` or `atomic` (they refuse to
erase unless the trigger is at the cursor). On `best-effort` routes such as
evdev with libei or wlroots virtual-keyboard output, form snippets are refused
and the trigger is left in place. Input-method-v2 routes are `atomic`; the
`minimum_replacement_guarantee` organization policy uses the same levels.

The form is the `wayexpand-gui --form` window; under systemd the daemon starts
it with `systemd-run --user` so it runs outside the daemon's sandbox. Form
snippets cannot run commands and cannot be included in other snippets. The IBus
route drops its surrounding-text knowledge when focus moves to the form, so
form snippets do not expand through IBus.

## Formatted (rich-text) snippets

A snippet can carry a formatted version of its text, as HTML, for email,
chat, documents and other apps that accept formatted paste:

```toml
[[expansion]]
trigger = ";sig"
replacement = "Best regards,\nSam Example"
html = "<p>Best regards,<br><b>Sam Example</b></p>"
```

Typing cannot carry formatting, so where WayExpand can paste, an app that
WayExpand can identify and that is not one of your `terminal_apps` gets the
snippet through the clipboard and Ctrl+V, with `html` and `replacement` offered together; the app picks the
one it understands. The previous clipboard is restored afterwards, under the
same rules as terminal paste. This happens whatever `terminal_paste` says.

Pasting needs both a compositor with `ext-data-control-v1` (KDE Plasma,
Sway, Hyprland, niri, COSMIC, labwc, Wayfire) and an output route that can
press the paste shortcut: libei output (KDE Plasma's usual route) or uinput
output. The input-method route that Sway, Hyprland and the other wlroots
compositors use by default, the wlroots virtual keyboard, GNOME and the IBus
engine type or commit text only, so there the plain `replacement` is typed
exactly as for any other snippet. `wayexpand status --json` shows which
applies: `formatted_paste_route` for the route, `formatted_paste_shortcut`
for the focused window, and `last_delivery_method` for the last replacement. Listed terminals,
and windows whose application is unknown, always get `replacement`. The GUI
editor shows the formatted version under the advanced options.

Both versions are fixed text: a formatted snippet cannot use `{{...}}`
templates (in either field), commands, forms, case propagation or a regex
trigger. Characters carried after the trigger (the space or punctuation that
completed it) are added to both versions.

The HTML is pasted as written; WayExpand does not check or clean it. Write
only HTML you trust, since the receiving app interprets it.

## Literal braces

Write `{{{{` for a literal `{{` and `}}}}` for a literal `}}`. This lets a
snippet contain Jinja (Ansible), Go templates (Helm, Compose) and GitHub
Actions expressions alongside its own fields:

```toml
[[expansion]]
trigger = ";;loop"
replacement = """- name: Install {{field:what=packages}}
  ansible.builtin.package:
    name: "{{{{ item }}}}"
  loop: "{{{{ {{field:what=packages}} }}}}"
"""
```

renders `name: "{{ item }}"` and `loop: "{{ packages }}"`. A single `}}` in
plain text is left as it is.

## File templates (`wayexpand new`)

Long, whitespace-sensitive files such as Dockerfiles, playbooks and
Kubernetes manifests are better written than typed: editors re-indent typed
YAML, and typing hundreds of characters is slow. `wayexpand new` fills in a
snippet's fields and writes the result to a file. It needs no running daemon
and works on every desktop and over SSH.

```sh
wayexpand new                       # list file templates
wayexpand new playbook              # ask for each field, write site.yml
wayexpand new playbook --set package=nginx --set state=latest
wayexpand new dockerfile-python -o api/Dockerfile
wayexpand new compose --stdout      # print instead of writing
wayexpand new k8s-deployment --gui  # ask in the form window
wayexpand new --show playbook       # print it as a snippet to copy
wayexpand new ansible-role --set role=web --output roles/web
```

A snippet becomes a file template by naming the file it writes:

```toml
[[expansion]]
trigger = ";;dockerfile-go"
output_file = "Dockerfile"
description = "Go service"
replacement = """FROM golang:{{field:go=1.24}} AS build
WORKDIR /src
COPY . .
RUN go build -o /out/{{field:binary}} .

FROM gcr.io/distroless/static
COPY --from=build /out/{{field:binary}} /{{field:binary}}
ENTRYPOINT ["/{{field:binary}}"]
"""
```

`wayexpand new dockerfile-go` finds it by its trigger without the
punctuation (`;;dockerfile-go`), by an exact trigger or alias, or by the file
name it writes. Typing the trigger still inserts the text as usual.

- `output_file` is relative to the current directory and may not be absolute
  or contain `..`. Missing directories are created. `-o FILE` writes
  elsewhere; `-o -` and `--stdout` print instead.
- An existing file is never replaced unless you pass `--force`. Then the new
  file replaces it in one step, keeping its permissions.
- `--set NAME=VALUE` fills a field by its label; a choice must be one of its
  options. In a terminal you are asked for the rest (Enter keeps the default).
  Without a terminal, defaults are used, and a field without one is an error.
- The built-in `ansible-role` template writes a complete role directory with
  `tasks/main.yml`, `handlers/main.yml`, `defaults/main.yml`, and
  `templates/default.conf.j2`. It stages every file beside the destination and
  publishes the directory with one rename; an existing role requires
  `--force`, which replaces the directory atomically.
- Fields, environment variables and includes work as they do when typing.
  `{{clipboard}}` is not available, and command snippets cannot be written to
  a file.

Infrastructure fields can declare a shared constraint with
`|validate=TYPE`. The constraint runs in the terminal prompt, GUI form,
`--set` handling, and final renderer. Built-in generators use DNS-label,
hostname, host-and-port, port, positive-integer, Linux-user, absolute-path,
YAML-string, Ansible host-pattern, Compose service-name, container-image,
Kubernetes resource-name, duration, systemd-executable, and single-line checks
where each value is used. These checks prevent common malformed values; they
do not replace validation by the target tool. In shell command templates,
write form values as `{{shellq:field=default|required|validate=TYPE}}` so each
value renders as one POSIX shell argument. Validation and shell quoting solve
different problems and should both be used for command arguments.

Available text-field types are `dns-label`, `hostname`, `host-port`, `port`,
`positive-integer`, `linux-user`, `ansible-role-name`, `absolute-path`,
`yaml-string`, `ansible-host-pattern`, `compose-service`, `container-image`,
`systemd-executable`, `systemd-unit`, `single-line`, and
`shell-single-quoted`, `duration`, `relative-time`, `git-revision`,
`sql-identifier`, `url`, `url-path`, and `container-name`. `duration` accepts
Go-style durations up to 30 days such as `15m` or `1h30m` (for
`docker logs --since` or `kubectl --timeout`); `relative-time` accepts
`journalctl --since` values such as `1 hour ago`. The `free_text=true` marker explicitly
documents an intentionally unrestricted text field for operational-pack lint.
`kubernetes-name` and `dns-subdomain` accept DNS subdomains. For example,
`{{field:port=443|required|max=5|validate=port}}` accepts only a decimal port
from 1 through 65535.

The optional `ops-triage` and `customer-support` packs provide standardized
operational notes and replies. In particular, `;http503` collects a selected
local or remote SSH session, expected host, service, proxy unit, and port. The
[HTTP 503 walkthrough](HTTP503_WALKTHROUGH.md) shows how to generate, validate,
preview, and approve a reusable checklist file, or copy one command for manual
review. WayExpand does not execute the diagnostic commands. See
[`PACKS.md`](PACKS.md#optional-sysadmin-and-developer-libraries) for the pack
install instructions and the included escalation, runbook, change-record,
and ticket-resolution forms.

Generate the requested artifacts with explicit values and, when the target
validator is installed, ask `--validate` to check the staged output before it
is written:

```sh
wayexpand new systemd-service --set description='API service' \
  --set command=/usr/bin/api --validate -o api.service
wayexpand new nginx-site --set 'server name=api.example.net' \
  --set upstream=127.0.0.1:8080 --validate -o api.conf
wayexpand new playbook --set hosts=webservers --set package=nginx \
  --set service=nginx --validate -o site.yml
wayexpand new compose --set service=api --set image=registry.example/api:v2 \
  --set 'host port=8080' --validate -o compose.yaml
wayexpand new k8s-deployment --set name=api \
  --set image=registry.example/api:v2 --validate -o deployment.yaml
```

The Ansible role generator writes a complete role directory, including its
tasks, handler, defaults, and Nginx template. See
[`ARTIFACT_VALIDATION.md`](ARTIFACT_VALIDATION.md) for the fixed validator
registry. Validation tools run only when `--validate` is explicitly supplied.

WayExpand ships starter templates: `dockerfile`, `dockerfile-python`,
`dockerfile-node`, `dockerfile-rust`, `compose`, `playbook`, `ansible-role`,
`inventory`, `systemd-service`, `github-actions`, `nginx-site` and
`k8s-deployment`. A snippet of yours with the same name replaces the built-in
one; `wayexpand new --show NAME` prints a built-in template to start from.

## Organization policy

In safe mode, `disable_template_env = true` and `disable_clipboard = true`
switch these variables off regardless of user settings; snippets that use them
then do not expand. `wayexpand explain <trigger>` shows which of these a
snippet uses and why it was blocked.
