# WayExpand local packs

## Optional sysadmin and developer libraries

The maintained catalog contains 21 optional packs. Each has a named maintainer,
semantic version, supported shells/platforms/tools, a risk classification, a
review record, an example output, and an automated generated-output fixture.
The fixtures are exercised by `wayexpand pack test`, run alongside
`wayexpand pack lint` in CI, and also go through strict import and snippet
validation. The catalog is local and works offline. Install only the libraries
you want.

A pack may put its snippets in a `group` (for example the pack's name), so
users can switch them off with `wayexpand group disable NAME` without
uninstalling the pack. A pack cannot switch groups off itself:
`settings.disabled_groups` from a pack layer is ignored.

## Authoring and CI checks

Run the same checks locally and in a Git hook or CI job:

```sh
wayexpand pack lint ./packs/database-operations --json
wayexpand pack test ./packs/database-operations --json
wayexpand pack diff wayexpand.database-operations ./packs/database-operations --json
```

`pack lint` checks structural and configuration validity, required maintainer,
license and attribution, compatibility, risk, review, and verification
metadata, safe fixture paths,
signatures, active organization policy admission, and operational form fields.
In command or configuration snippets, every free-text field must use a
context-appropriate `validate=...` rule or explicitly declare
`free_text=true` when arbitrary content is intentional. The JSON report lists
each failing trigger, source file, and field in `field_findings`. Use
`--require-signature --signers ./allowed_signers` to require a trusted SSH
signature in release CI.
For shell commands, validation must also keep an unquoted value to shell-safe
token characters; otherwise interpolate it with `{{shellq:...}}`. Shell
quoting protects command boundaries, while a validator checks that the value
has the intended meaning. `free_text=true` does not waive shell quoting. The
same rule applies to `{{env:NAME}}`, `{{context:FIELD}}`, and `{{clipboard}}`;
allowlisted environment and session values can be quoted with
`{{shellq:env:NAME}}` and `{{shellq:context:FIELD}}`. These forms require an
explicitly reported supported shell in session context and fail closed when
that shell is unavailable.
`pack test` imports the pack with all command and
hotkey execution disabled, renders declared test cases, and compares exact
output against files under `examples/`. A failing lint or test returns exit
code 1; malformed command usage returns 2; invalid WayExpand or policy
configuration returns 3. JSON reports include `ok`, `exit_code`, check/case
results, pack version, and the content fingerprint.

`pack diff --json` includes before/after manifests, fingerprints, candidate
signature presence, action/capability counts, and changed file contents. A
signature marked `present_unverified` is not authenticated by diff; verify it
with `pack lint --require-signature` or `pack verify` before accepting an
update. Pack signatures cover the manifest, snippets, examples, and tests.
Git commit history and the signature signer provide source provenance without
uploading snippet content to a service.

Pack search and review show the declared license and attribution. A pack must
also disclose capabilities, compatibility, operational risk, reviewer, and
signature status before installation. `pack lint` requires a license and
attribution for curated distribution. Read-only commands use a `read-only`
classification in their snippet tags; commands that can change infrastructure
must be tagged `state-changing` and explain that WayExpand inserts text only.
Installation remains explicit, command-backed snippets are subject to the
existing executable-content consent policy, and WayExpand never runs inserted
text.

| Pack | Contents |
| --- | --- |
| `linux-administration` | Bash, SSH, systemd, and journalctl templates |
| `sysadmin-diagnostics` | Insert-only TLS, service, port, HTTP, SSH, and filesystem diagnostics |
| `docker` | Docker, Podman, and Compose inspection templates |
| `kubernetes` | Explicit-context, parameterized, read-only `kubectl` inspection commands |
| `ansible` | Playbook, inventory, and role starters with syntax checks |
| `nginx` | Configuration checks, request probes, and server-block starters |
| `php-fpm` | Read-only pool, slow-log, memory-estimate, and status checks; a separately tagged restart command prepared for manual review |
| `git` | Review-first Git commands and collaborative workflow templates |
| `customer-support` | Acknowledgements, status updates, maintenance notices, ticket resolutions |
| `developer` | SQL, shell, and Markdown starters |
| `ops-triage` | Read-only first-response checks for HTTP 503, Apache, Exim, MariaDB, and cPanel/WHM, plus target-context review and structured incident documentation |
| `networking` | Linux interfaces, routes, sockets, and bounded TCP reachability checks |
| `dns-tls` | DNS record and DNSSEC queries, certificate chain and validity inspection |
| `cpanel-whm` | Read-only account inventory, virtual-host certificate status, and bounded error logs |
| `database-operations` | Read-only MySQL/MariaDB and PostgreSQL health, session, and replication queries |
| `terraform` | Formatting, validation, and plan review without apply or destroy commands |
| `ci-cd` | GitHub Actions and GitLab pipeline status inspection |
| `incident-response` | UTC incident timelines, bounded host evidence, journal review, and incident notes |
| `spanish-support` | Editable Spanish support acknowledgements, incident updates, and resolution notes |
| `arabic-support` | Editable Modern Standard Arabic support acknowledgements, incident updates, and resolution notes |
| `russian-support` | Editable Russian support acknowledgements, incident updates, and resolution notes |

The Spanish, Arabic, and Russian phrase packs are best-effort drafts reviewed
for schema, privacy, and non-execution behavior. Their wording should receive
native-speaker review before use in customer-facing communications.

Inspect the pack's maintainer, compatibility declarations, risk classification,
review record, and example fixture with:

```bash
wayexpand pack inspect ./packs/database-operations
cat packs/database-operations/examples/generated.txt
```

The compatibility tools list names expected executables or client families; it
does not guarantee their installation or a particular vendor version. Risk
labels describe the likely effect and sensitivity of the content when manually
used. All included content is inserted as text. Review its destination, active
credentials, and output before running or sharing anything.

For the complete first-run demonstration, follow the
[HTTP 503 walkthrough](HTTP503_WALKTHROUGH.md). It installs this pack, confirms
the session's support status, generates a validated checklist for an
operator-selected local or remote SSH session, reviews the file diff before
writing, and shows how to copy one selected command without running it. The
`;http503` form asks for environment, local/remote session, expected host,
service unit, reverse-proxy unit, and port. Session selection is a declaration
by the operator; WayExpand does not inspect terminal contents, SSH state, or
shell history to infer the active target. Commands run on whichever machine
the current shell controls. They read status, journal entries, listening
sockets, and a bounded localhost HTTP response, then validate Nginx
configuration without reloading it. They do not restart a service or modify
configuration. Redact credentials and customer data before sharing output.

The same pack provides `;escalation`, `;runbook`, `;change-record`,
`;apache-check`, `;exim-check`, `;mariadb-check`, `;cpanel-check`, and
`;cloud-context` forms. Cloud identity commands are explicitly chosen by the
operator and may contact the cloud provider; review output for account details
before sharing it.
The customer-support pack provides `;;ticket-resolution` in addition to
acknowledgement and status-update replies.

Install and inspect a pack locally:

```bash
wayexpand pack inspect ./packs/kubernetes
wayexpand pack install ./packs/kubernetes
wayexpand pack list
wayexpand pack path wayexpand.kubernetes-operations
wayexpand validate --fleet
wayexpand reload
```

## Add and browse a shared Git catalog

Register a Git repository as a local catalog source. HTTPS, SSH (including an
SSH agent), and absolute `file://` URLs are supported. Embedded HTTPS
credentials and custom Git transport helpers are rejected. The checkout is
shallow, branch-selected, and stored under
`${XDG_DATA_HOME:-~/.local/share}/wayexpand/libraries/`:

```bash
wayexpand library add https://example.org/team/wayexpand-packs.git --branch main \
  --approved-revision 0123456789abcdef0123456789abcdef01234567
wayexpand library list
wayexpand library search wayexpand-packs kubernetes
wayexpand library path wayexpand-packs
```

`--approved-revision` requires the full 40- or 64-character commit ID selected
during review. It pins the local checkout to that commit even if the branch
head moves. Use `wayexpand library list --json` to record the selected source
revision. Commit pinning is a reproducibility and review boundary, not a
signature: use the configured trusted pack signers and
`wayexpand pack verify` or `pack lint --require-signature` to authenticate pack
content before installation.

Library intake uses a filtered Git fetch and checks object sizes before it
checks out catalog files. Its default ceilings are 1 MiB per blob, 64 MiB for
the complete repository tree, and 128 MiB of Git pack data; Git work is also
limited to 30 CPU seconds and 60 seconds elapsed time per operation. Operators
can lower these limits with `WAYEXPAND_LIBRARY_MAX_BLOB_BYTES`,
`WAYEXPAND_LIBRARY_MAX_CHECKOUT_BYTES`, `WAYEXPAND_LIBRARY_MAX_NETWORK_BYTES`,
and `WAYEXPAND_LIBRARY_MAX_CPU_SECONDS`. These settings cannot raise the
built-in ceilings. Sources that do not honor Git's partial clone filters are
rejected.

Adding a source does not install or activate packs. Search uses the same
configured signer policy as `pack search`; inspect the candidate, review its
diff and capability disclosures, and explicitly install the selected pack.
Remove a catalog with `wayexpand library remove NAME`; installed packs are
left in place. Catalog refresh and branch update automation are not provided
yet, so manage repository revisions through your normal Git workflow and
review each changed pack before reinstalling it.

## Search a shared catalog

A catalog can be a checked-out Git repository or any local directory containing
pack directories (or a `packs/` subdirectory). Registered catalogs can be
searched together with the short form; a catalog can also be named directly:

```bash
wayexpand library add https://github.com/cyberducttape/wayexpand --name official
wayexpand pack search nginx
wayexpand pack search official kubernetes
```

The short form searches only catalogs already added with `wayexpand library
add`; it does not contact a hosted service or refresh a Git checkout. Search
works offline and reports
the pack version, publisher, review record, declared capabilities, command and
hotkey counts, and signature status against the configured signer list. It
does not install or activate results:

```bash
git clone https://example.org/team/wayexpand-packs.git ~/src/wayexpand-packs
wayexpand pack search ~/src/wayexpand-packs kubernetes
wayexpand pack search ~/src/wayexpand-packs --json
wayexpand pack inspect ~/src/wayexpand-packs/packs/kubernetes
wayexpand pack diff wayexpand.kubernetes-operations ~/src/wayexpand-packs/packs/kubernetes
wayexpand pack install ~/src/wayexpand-packs/packs/kubernetes --replace
```

An explicitly registered catalog can also be addressed without repeating its
full path. The final component is the pack's manifest ID:

```bash
wayexpand pack inspect community/wayexpand.kubernetes-operations
wayexpand pack install community/wayexpand.kubernetes-operations
wayexpand pack outdated community
wayexpand pack update community/wayexpand.kubernetes-operations
```

The shorthand resolves only within the private local checkout named
`community`. It never downloads, updates, or trusts a publisher by name. The
usual review, signature, organization policy, version, and executable-action
consent gates still apply. To contribute a collection, maintain it as a Git
catalog, run `wayexpand pack lint` and `wayexpand pack test` for each pack,
sign reviewed content when the receiving organization requires it, and publish
the repository through its normal Git hosting workflow. WayExpand does not
provide a central account-based publishing service.

Catalog search skips invalid pack directories and refuses a symlink as the
catalog root. It is a discovery aid, not a trust decision: read the diff and
permission disclosures, then install explicitly. Installation still checks
signature requirements, organization policy, version ordering, and command or
hotkey consent. The installed manifest records the selected semantic version.
Version pinning and reproducible multi-pack sync are available through
`wayexpand pack lock` and `wayexpand pack sync` (described below). Catalog
refresh and update installation are explicit operator actions; WayExpand does
not run a background updater or depend on a hosted registry.

Install copies a validated pack into
`${XDG_DATA_HOME:-~/.local/share}/wayexpand/packs/<id>`. No network or account
is used. Replacing an installed version requires `--replace`; lower versions
require the additional `--allow-downgrade` flag. The prior version is kept in
the sibling `wayexpand-pack-backups/` directory. `wayexpand pack remove <id>`
removes the active local copy. Admin policy still controls whether an
installed pack is eligible for fleet configuration.

Installed packs are ordinary editable TOML directories. To customize one,
locate it with `wayexpand pack path <id>`, edit files under `snippets/`, then
run `wayexpand validate --fleet` and `wayexpand reload`. For a durable
modification, update the source pack and its semantic version before sharing
or reinstalling it. Local changes invalidate any pack signature.

CI checks every pack in this repository with
`scripts/check-snippet-repo.sh --deny-risks packs` and runs
`scripts/test-curated-packs.py target/debug/wayexpand` to compare each declared
example with the actual rendered trigger. Run the snippet checker on your own
repository (see [SNIPPET_REPOSITORIES.md](SNIPPET_REPOSITORIES.md)); use the
fixture runner for packs that declare `[verification]`.

`pack inspect` shows the version, maintainer, compatibility, risk, review
record, signature state, capabilities, and action counts. Review, maintainer,
compatibility, and risk fields are descriptive metadata, not policy controls or
identity proof. The repository packs are unsigned. Managed deployments that
require signed packs must review and sign the selected content with their own
trusted key.

### Review and install in the GUI

Open **Review local packs…** from the GUI menu, enter a checked-out catalog
directory, and search by name, ID, publisher, or capability. The browser shows
the signer list used for verification, signer identity when verified, review
metadata, required capabilities, and executable action counts. Select a
candidate to open its full review, then inspect the content and update diff
before installing. A catalog remains local and works offline; clone or sync
the repository through your organization’s existing Git workflow.

You can also enter a checked-out pack directory directly. The review displays
the publisher and review record, signature
verification state, declared and detected capabilities, exact replacement
text, command arguments and environment forwarding, hotkeys, and an update
diff when that pack is already installed. Commands are described for review;
the review itself does not execute them. Installing any pack that contains a
command or hotkey requires a separate explicit consent checkbox, and current
organization policy and signature requirements still apply.

The GUI binds installation to a SHA-256 fingerprint of the manifest and
snippet files shown during review, plus declared example and test fixtures. The
CLI checks that fingerprint before installation and verifies the staged copy
again, so changing the source after review causes installation to fail and
asks for a new review. Review text is displayed as untrusted content. If the
GUI cannot display all of a pack or its diff within its review limits,
installation is disabled; use `wayexpand pack inspect` in a terminal to examine
it.

For an installed pack, the same review panel offers a two-step rollback to its
most recent backup. The GUI asks separately whether commands or hotkeys from
that backup may be restored. The CLI repeats signature and organization-policy
checks during rollback; it does not trust the earlier GUI review as authority.

`pack import` still produces ordinary TOML on stdout and does not install or
activate snippets. It strips commands and hotkeys. `pack install` keeps the
validated pack structure intact; it refuses command and hotkey actions unless
you explicitly pass `--allow-actions` after reviewing them.

The snippets insert command text for the user to inspect. They do not run the
commands. Defaults favor inspection, explicit namespaces/targets, and bounded
queries where the command supports them. As with any template, review field
values before using the resulting command.

WayExpand supports a deliberately small local pack format. Packs are
directories, not downloaded archives, in this first version:

```text
incident-pack/
├── wayexpand-pack.toml
├── examples/
│   └── generated.txt
├── snippets/
│   ├── operations.toml
│   └── support.toml
└── tests/
    └── cases.toml
```

`wayexpand-pack.toml` is metadata, not executable policy:

```toml
format_version = 1
id = "example-operations"
version = "1.0.0"
name = "Example Operations"
publisher = "Example Team"
description = "Common incident-response snippets"
maintainer = "Operations pack maintainers"

[review]
reviewed_by = "Operations maintainers"
reviewed_at = "2026-10-27"
summary = "Insert-only incident templates and read-only diagnostics"

[compatibility]
shells = ["bash", "zsh", "fish"]
platforms = ["linux"]
tools = ["systemctl", "journalctl"]

[risk]
level = "moderate"
summary = "Diagnostics may reveal operational details; generated commands are inserted as text for review."

[verification]
test_cases = "tests/cases.toml"
```

In a real manifest, `maintainer` is a top-level field, before `[review]`.
`compatibility` lists shells, platforms, and expected tools. `risk.level` is
`low`, `moderate`, `high`, or `critical`; its summary explains likely effects
and data sensitivity. The verification path points to test cases containing a
trigger and expected file under `examples/`. Existing external packs may omit
these descriptive fields for backwards compatibility. Repository packs must
provide them, as enforced by CI.

Each file under `snippets/` is a normal WayExpand TOML configuration. Its
expansions are merged in lexical filename order. The pack manifest and every
snippet file are strict: unknown fields and invalid configuration are errors.
Pack `version` must be semantic versioning, and `id` is restricted to safe
directory-name characters. Review metadata must contain a reviewer, a real
calendar date, and a summary. Manifest text (name, publisher, description,
review fields, capabilities, and allowed actions) cannot contain control
characters, including newlines, because it is displayed before any trust
decision.

## Espanso Hub packages

An offline copy of the [Espanso Hub](https://github.com/espanso/hub) can be
added like any other Git catalog. Its packages are then searched, inspected
and installed by name with an `espanso:` reference:

```bash
wayexpand library add https://github.com/espanso/hub --name espanso-hub
wayexpand pack search greek
wayexpand pack inspect espanso:greek-letters
wayexpand pack install espanso:greek-letters
wayexpand pack install espanso:greek-letters@0.1.0 --replace
```

Use `espanso:<library>/<package>` when more than one hub copy is registered.
Without `@<version>` the highest version available offline is used.

Hub packages are unreviewed third-party content, so they are handled
conservatively:

- Library intake checks out only each package's `_manifest.yml` and
  `package.yml`. Scripts, images and other files in the hub are never written
  to disk. A package version whose files exceed the per-blob limit is left out
  instead of failing the whole hub.
- Each package is converted with the strict Espanso importer (see
  [Migrating from Espanso](MIGRATION_FROM_ESPANSO.md)). A match is kept only
  if it converts exactly. Shell and script variables, clipboard access, and
  options without a WayExpand equivalent are left out, as is every
  definition of a trigger that the package defines more than once. `pack
  inspect` and `pack install` list what was left out, naming each match by
  its trigger only. A package with nothing convertible is refused.
- The result is an ordinary unsigned pack with the ID `espanso.<package>`,
  no review record, and an attribution naming the hub package and version.
  Installation applies the usual signature policy, organization policy,
  version ordering and fingerprint checks. Organizations that require
  signed packs therefore refuse hub packages unless they review and sign a
  converted copy themselves.
- Conversion is deterministic: converting the same package version again
  gives the same fingerprint, so `--expected-fingerprint` and pack locks work.
- `pack search` and `library search` show how each package converts: how
  many snippets are kept and left out, and the main reasons (for example
  "runs scripts or shell commands"), or why the package cannot be converted
  at all. JSON results carry this as `compatibility`. It is worked out once,
  by converting every package, when the hub copy is added (or on the first
  search of an older copy), and cached in the copy's
  `.wayexpand-hub-compatibility.json`. A different commit or WayExpand build
  recomputes it.

Hub packages do not carry a machine-readable license; check the package's
page before redistributing a converted copy.

## Inspect and import

Inspect a pack before importing it:

```bash
wayexpand pack inspect ./incident-pack
```

Import writes a validated configuration to stdout:

```bash
wayexpand pack import ./incident-pack > /tmp/incident-pack.toml
wayexpand validate /tmp/incident-pack.toml
```

The importer reports command-backed entries and removes their commands from
the generated configuration. This is intentional: importing downloaded or
shared content must not silently grant process-execution privileges. Do not
restore an imported direct executable in place. If the workflow needs an
action, have an administrator review its exact behavior and inputs, define a
named Action Broker action with the required policy, and update the snippet to
reference that action. Managed deployments can enforce this boundary with
`safe_mode = true` and `require_broker_actions = true`.

Hotkeys from packs are also disabled on import because their action is always
command-backed. Organization policy can prohibit commands globally with
`disable_commands = true`, require broker-mediated named actions with
`require_broker_actions = true` in safe mode, require absolute command paths,
and restrict pack names through `allowed_packs`.

## Manifest capabilities and versions

A manifest can declare what its snippets need, and the oldest WayExpand that
understands it:

```toml
min_wayexpand_version = "1.3.0"
capabilities = ["broker_actions", "forms"]
allowed_actions = ["ticket-lookup"]
```

`capabilities` lists any of `commands`, `broker_actions`, `clipboard`, `env`,
`forms`, and `session_context`. The `session_context` capability covers both
`{{context:...}}` and `{{shellq:context:...}}` variables. When present, a pack
that uses anything it does not declare is rejected, as is a broker action
missing from `allowed_actions`. A pack whose
`min_wayexpand_version` is newer than the running WayExpand is rejected.
`wayexpand pack inspect` shows the capabilities a pack actually uses.

## Signing packs

Packs are signed with ordinary OpenSSH keys, so an organization can reuse the
keys and `allowed_signers` files it already manages:

```bash
wayexpand pack sign ./support-team --key ~/.ssh/support_team_ed25519
wayexpand pack verify ./support-team --signers ./allowed_signers
```

The signature (`wayexpand-pack.sig`) covers the manifest and every snippet
file. Packs declaring `[verification]` also sign every file under `examples/`
and `tests/`, so changing reviewed output or fixtures invalidates the
signature. Older manifests without verification metadata retain the original
signature digest format. Signers are listed in OpenSSH `allowed_signers` format
with the `wayexpand-pack` namespace:

```text
support@example.com namespaces="wayexpand-pack" ssh-ed25519 AAAA...
```

`pack import` verifies a signature when one is present.

## Reviewing updates and rollback

Install keeps the previous validated pack in the private local backup
directory. Before replacing a pack, compare the candidate against the current
version:

```bash
wayexpand pack diff incident-response ./incident-response-2.4.0
wayexpand pack install ./incident-response-2.4.0 --replace --signers ./allowed_signers
```

The diff reports manifest changes, added/removed/changed snippet lines, and the
candidate's command, hotkey, and capability disclosures. Treat snippet text as
review-sensitive: the explicit diff command prints it to the terminal. Install
continues to enforce signature trust, version ordering, and command/hotkey
consent. To restore the most recently backed-up version:

```bash
wayexpand pack rollback incident-response --expected-fingerprint <sha256> --signers ./allowed_signers
```

The read-only `wayexpand pack rollback-review ID --json` command returns the
exact latest backup and its fingerprint for review tools. Rollback accepts
that fingerprint and refuses to restore if the latest backup changed after
review.

Rollback revalidates the backup, enforces current organization policy and
required signatures, stages the restored pack, and preserves the currently
installed version as the next backup. It then asks the daemon to reload. The
GUI shows the exact backup version, signer state, contents, and diff before
confirmation, then supplies its reviewed fingerprint to the CLI; if the
backup changes after review, rollback is refused and the user must review it
again.

## Updating from a catalog and pinning versions

`pack outdated` lists installed packs that have a newer version in a checked-out
catalog, with each candidate's signer status and any change in its command or
hotkey count. `pack update` installs the newest one through the same signature,
policy and action-consent checks as `pack install`; it never downgrades.

```bash
wayexpand pack outdated ~/src/team-packs
wayexpand pack diff incident-response ~/src/team-packs/packs/incident-response-2.4.0
wayexpand pack update ~/src/team-packs incident-response --expected-fingerprint <sha256>
```

`--expected-fingerprint` (shown by `pack outdated --json` and
`pack inspect --json`) binds the update to the exact contents you reviewed.

A lockfile records the exact version and content fingerprint of every
installed pack:

```bash
wayexpand pack lock                 # write ~/.local/share/wayexpand/packs.lock
wayexpand pack lock --check         # report drift; exits 3 when anything differs
```

Drift is a pack that is locked but missing, installed but not locked,
installed at another version, installed with different content (usually a
local edit), or invalid. Once a lockfile exists, `pack install`, `update`,
`remove`, `rollback` and `sync` keep it current; locking is opt-in, so nothing
creates one implicitly.

To give a team the same packs, commit a lockfile next to the catalog and sync
each machine to it:

```bash
wayexpand pack sync ~/src/team-packs --lock ~/src/team-packs/packs.lock
```

Sync installs, replaces or downgrades only what differs, choosing the catalog
pack whose id, version and fingerprint all match the lock. Every entry is
found, signature-checked and admitted by policy before the first one is
installed; if any entry cannot be satisfied, nothing changes. Packs that are
installed but not locked are reported and left in place. Packs with commands
or hotkeys still need `--allow-actions`.

## Managed packs (organization policy)

In safe mode, `require_signed_packs = true` accepts only packs signed by a
signer in `pack_signers_file` (default `/etc/wayexpand/pack-signers`), which
must be root-owned and not writable by others; `pack import --signers FILE`
is refused rather than trusting a signers file the user chose. This applies to `pack import`
and to the fleet pack layer: a pack directory under
`${XDG_DATA_HOME:-~/.local/share}/wayexpand/packs/` that contains a manifest is loaded from its
`snippets/` directory as managed, read-only snippets, separate from the user's
own library, and is excluded (and reported by `wayexpand fleet status`) unless
it verifies. Packs without a manifest count as unsigned. In audit mode the same
problems are reported but not enforced.

The workflow for an organization:

1. publish the pack and sign it with the team key;
2. install `/etc/wayexpand/pack-signers` and a safe-mode policy with
   `require_signed_packs = true`;
3. place the pack in the users' pack layer; WayExpand verifies the signature
   and the declared capabilities against policy before any snippet is used.

## Trust model and limits

The `publisher` field is descriptive; the signature is the identity. Commands
are still removed by `pack import`. There is no central hosted update channel;
the GUI browses local catalogs but does not fetch remote registries. Review
candidate diffs and retain the signed source pack when recording what was
approved.

Pack loading treats pack contents as hostile input. The manifest is limited to
64 KiB; each snippet file to 1 MiB; the snippets directory to 1,024 entries;
and the aggregate snippet data to 16 MiB. Pack and snippet paths must be
regular files/directories (symlinks and special files are rejected), and the
pack is read and parsed once per operation.
