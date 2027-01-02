# Organization Policy Reference

**Navigation:** [Home](../README.md) > [System Administration](FOR_SYSADMINS.md) > **Organization Policy**

---

> **Status:** Core feature is implemented in the current 1.2.x release line.

Organization policies enforce administrator-defined constraints on text expansions, protecting sensitive environments and preventing unsafe operations.

## Policy File Location

Policies are loaded from `/etc/wayexpand/policy.toml` (root-owned, strictly validated)
by the daemon, CLI diagnostics, and the IBus service. An invalid or insecure
policy is a startup/diagnostic failure rather than a silent fallback.

## Security Validation

Policy files must meet strict security requirements:
- Regular file (not symlink)
- Root ownership (`uid = 0`)
- **Write-protected:** No group or world writable bits allowed (`mode & 0o022 == 0`)
- Maximum size: 100 KB (DoS prevention)
- Parent directory `/etc/wayexpand/` also validated (root-owned, not group/world-writable)

**Readable permission modes** (all valid, read access does not compromise security):
- `0600` (rw-------): Root read/write only
- `0400` (r--------): Root read-only
- `0440` (r--r-----): Root and group-readable
- `0444` (r--r--r--): Universally readable
- Any mode `& 0o022 == 0` (no write bits for group/world)

The policy file is not secret: its security requirement is **integrity** (write-protected), not
confidentiality. Unprivileged WayExpand user services must be able to read it for enforcement.

## Policy Fields

```toml
[organization]
# Enforcement mode: true = block violations, false = warn only.
# Managed deployments should explicitly set this to true.
safe_mode = false

# Disable all command execution (expansions with commands are blocked)
disable_commands = false

# In safe mode, reject direct executables but permit named, administrator-
# configured Action Broker actions. Each action must also be defined by the
# broker; this setting alone does not authorize or sandbox an action.
require_broker_actions = false

# Disable hotkey execution (hotkeys parse but don't run)
disable_hotkeys = false

# Require command/hotkey programs to be absolute paths
require_absolute_commands = false

# Disable title-based fallback in app filtering (require app_id match only)
disable_title_matching = false

# Accept only packs signed by a trusted signer (see PACKS.md)
require_signed_packs = false
pack_signers_file = "/etc/wayexpand/pack-signers"

# Disable the {{clipboard}} and {{env:NAME}} snippet variables (see TEMPLATES.md)
disable_clipboard = false
disable_template_env = false
# Clipboard reads do not authenticate their consumer. Secret-dependent
# templates are refused for terminal clipboard delivery unless this explicit
# grant is enabled.
allow_secret_clipboard_delivery = false

# Require a backend with a protocol-level atomic replacement transaction
require_atomic_replace = false

# Require capture to intercept physical keys before they reach the application.
# This is separate from atomic replacement and rules out non-exclusive evdev.
require_exclusive_capture = false

# Minimum replacement guarantee (unset = no requirement):
#   "best-effort"  erase by key events without seeing the target's text
#   "verified"     erase only after the target's surrounding text confirms
#                  the trigger at the cursor (IBus, input-method-v2)
#   "atomic"       verified, and erase + insert are one transaction
#                  (input-method-v2); same as require_atomic_replace = true
# minimum_replacement_guarantee = "verified"

# Require the input source to report password/sensitive-field focus
require_sensitive_focus = false

# Require an input source that can observe active external IME/preedit state.
# This is separate from local dead-key and Compose tracking. No currently
# shipped source satisfies this policy requirement.
require_composition_aware = false

# Refuse explicit snippet inserts unless they name the exact focused window
# (`wayexpand insert --verified` or the quick-insert picker). Plain
# `wayexpand insert` is best-effort: it targets whatever is focused when the
# daemon types. Requires a window tracker that identifies the focused window
# exactly; where none can, every insert is refused.
require_verified_insert_target = false

# Maximum replacement text size in bytes (0 = unlimited)
max_replacement_size = 65536

# Allowed output backends (empty = all allowed). Names: "libei", "wlroots",
# "input-method-v2", "ibus". IBus is governed separately from
# input-method-v2 and must be listed explicitly to be permitted.
allowed_backends = ["libei", "input-method-v2"]

# Allowed curated packs from ~/.local/share/wayexpand/packs/.
# Empty means unrestricted: all discovered packs are allowed.
allowed_packs = ["approved-pack-1", "approved-pack-2"]

# Audit prefix for violation logging to journald
audit_prefix = "wayexpand-policy"
```

## Modes

### Safe Mode (Enforcement)
When `safe_mode = true`:
- Policy violations **prevent** expansions from executing
- Violations logged as **errors** to journald
- Suitable for locked-down production environments
- `require_atomic_replace`, `minimum_replacement_guarantee`,
  `require_exclusive_capture`, and `require_sensitive_focus` reject startup
  before capture begins when the selected source/backend cannot provide the
  guarantee. `require_exclusive_capture` independently rejects evdev; libei
  and wlroots output are `best-effort`, IBus is `verified`, and input-method-v2
  is `atomic`. `require_composition_aware` also rejects startup unless the
  input source reports active external IME/preedit visibility; local
  dead-key/Compose tracking does not satisfy it. No shipped source currently
  meets this requirement.
- Blocks: commands, hotkeys, title matching, oversized replacements, disallowed backends, unverified inserts (with `require_verified_insert_target`), and control-socket mutations (with `disable_control_socket_mutations`)
- Can require absolute command paths so `program = "git"` is rejected
- `require_broker_actions = true` rejects configured executables and permits
  only named actions resolved by the separately configured Action Broker.
  Configuration validation, runtime expansion/hotkey dispatch, and GUI preview
  enforce this rule. Audit mode reports policy intent without enforcing it.

**Enforcement is consistent across all policy paths:** All expansion checks
(core engine, daemon, CLI diagnostics) enforce the same restrictions. Violations
are never silent; they are always logged and always block execution when
safe_mode is true.

`disable_control_socket_mutations` (default `false`) is enforced in both safe
and audit modes because it controls daemon RPC access rather than
snippet-policy enforcement. It blocks insert, pause, resume, reload, stop, and
usage-stat clearing over the socket, and withholds the focus token and
generation from the `focus` diagnostic. Linux peer credentials verify the user
ID but cannot distinguish applications under the same UID; use this setting for
a managed read-only control socket. Service-manager operations remain
available to the logged-in user.

`require_verified_insert_target` (default `false`) refuses plain `wayexpand
insert` requests in safe mode. Verified inserts (`wayexpand insert --verified`
and the quick-insert picker) keep working: they read a fresh focus token and
are refused if focus moved. Target verification protects against focus races;
it does not authenticate the requesting application.

`allow_secret_clipboard_delivery` (default `false`) is an explicit grant, and
is effective only when `safe_mode = true`. It permits secret-dependent
templates to use temporary terminal clipboard delivery. A verified focus
checkpoint identifies the window WayExpand intended to target; the clipboard
protocol still does not identify the client that reads the selection, and a
complete transfer does not prove that the application inserted the text. Keep
this disabled unless that residual exposure is acceptable for the managed
environment. Audit mode does not grant secret clipboard delivery.

### Audit Mode (Logging Only)
When `safe_mode = false`:
- Policy violations **allow** expansions to proceed
- Violations logged as **warnings** to journald
- Suitable for testing policies before full enforcement
- Enables discovery of problematic snippets without breaking workflows
- `require_absolute_commands = true` warns about relative program names but permits them

**Logging is consistent across all policy paths:** All expansion checks
log the same violation details to journald with the configured audit_prefix.
Violations never silently fail or cause unexpected behavior changes between
audit and safe modes.

**Managed-deployment warning:** loading a policy file does not enable its
restrictions. With `safe_mode = false`, the policy is audit-only and command,
backend, pack, and replacement restrictions remain permissive. Treat audit
mode as a rollout/testing phase; set `safe_mode = true`, explicitly allow only
reviewed backends and signed packs, and disable commands unless they are
required for the deployment.

### Synchronized libraries are static by default

`wayexpand sync` treats the Git repository as an untrusted configuration
source. Command-backed expansions and hotkeys in the synchronized library are
rejected by default, even when the ordinary configuration syntax is valid.
This prevents repository write access from becoming executable authority.

For a personally controlled repository, an operator may explicitly approve a
reviewed remote commit:

```bash
wayexpand sync --allow-executable --approved-revision <full-40-or-64-character-commit>
```

The revision must be the exact object fetched from `origin`; a moving branch
name is not sufficient. Managed deployments should leave executable content
disabled and use administrator policy plus signed, reviewed packs for any
approved actions.

## Examples

### Example 1: Locked-Down Environment
```toml
[organization]
safe_mode = true
disable_commands = true
disable_hotkeys = true
require_absolute_commands = true
disable_title_matching = false
require_atomic_replace = true
require_exclusive_capture = true
require_sensitive_focus = true
# Uncomment only when the selected route reports external IME/preedit state.
# No currently shipped input source satisfies this requirement.
# require_composition_aware = true
require_verified_insert_target = true
disable_control_socket_mutations = true
max_replacement_size = 1024
allowed_backends = ["input-method-v2"]
# Empty is unrestricted, so list the packs explicitly when restricting use.
allowed_packs = ["approved-pack-1"]
audit_prefix = "corp-policy"
```

### Example 2: Sandboxed Local Commands (Not Networked SRE Actions)

This permits command-backed expansions only inside the daemon's existing
systemd restrictions. It does **not** enable network access, credential access,
home-directory writes, or a supported `kubectl`/cloud/Vault workflow. The broker
is the production boundary for named actions; direct executable commands remain
confined to the daemon's service sandbox.

```toml
[organization]
safe_mode = true
disable_commands = false
disable_hotkeys = false
require_absolute_commands = true
disable_title_matching = false
require_atomic_replace = true
require_exclusive_capture = true
require_sensitive_focus = true
max_replacement_size = 65536
allowed_backends = ["input-method-v2"]
allowed_packs = ["approved-local-tools"]
audit_prefix = "sre-policy"
```

### Example 3: Audit-Only (Testing)
```toml
[organization]
safe_mode = false
disable_commands = true
disable_hotkeys = false
require_absolute_commands = false
disable_title_matching = false
max_replacement_size = 65536
allowed_backends = []
# Empty means all packs are allowed; use an explicit allowlist to restrict them.
allowed_packs = []
audit_prefix = "test-policy"
```

## Deployment

### With Ansible
See [ANSIBLE_INTEGRATION.md](ANSIBLE_INTEGRATION.md) for fleet configuration.

### With Puppet
See [PUPPET_INTEGRATION.md](PUPPET_INTEGRATION.md) for fleet configuration.

### Manual Deployment

**Simple approach (recommended):** Root creates the policy file readable by all users.

```bash
# 1. Create the policy directory and file
sudo install -d -o root -g root -m 0755 /etc/wayexpand
sudo tee /etc/wayexpand/policy.toml > /dev/null << 'EOF'
[organization]
safe_mode = true
disable_commands = true
# ... other fields
EOF

# 2. Set permissions: root-owned, world-readable, write-protected
sudo chmod 0444 /etc/wayexpand/policy.toml
sudo chown root:root /etc/wayexpand/policy.toml

# 3. Verify the policy is readable by your user
wayexpand doctor --json | jq '.policy.policy'

# 4. Restart services
systemctl --user restart wayexpand-input-method.service
# or: systemctl --user restart wayexpand-evdev.service
```

**Alternative approach:** Use group-based access for restricted visibility.

If you want the policy visible only to a specific administrator group (replace
`WAYEXPAND_ADMIN_GROUP` with a group that exists on the target distribution):

```bash
# 1. Create the policy directory and file
sudo install -d -o root -g WAYEXPAND_ADMIN_GROUP -m 0750 /etc/wayexpand
sudo tee /etc/wayexpand/policy.toml > /dev/null << 'EOF'
[organization]
safe_mode = true
disable_commands = true
# ... other fields
EOF

# 2. Set group-readable permissions
sudo chmod 0440 /etc/wayexpand/policy.toml
sudo chown root:WAYEXPAND_ADMIN_GROUP /etc/wayexpand/policy.toml

# 3. Add your user to the group
sudo usermod -a -G WAYEXPAND_ADMIN_GROUP $USER

# 4. Start a new login session for group membership to take effect
# (logout/login, or: newgrp WAYEXPAND_ADMIN_GROUP)

# 5. Verify
wayexpand doctor --json | jq '.policy.policy'
```

**Key point:** The policy file does not contain secrets—it contains settings that should be enforced.
The security requirement is **write-protection** (root ownership + no group/world writable bits),
not secrecy. Unprivileged WayExpand services must read it to enforce policy.

Policy is loaded at service startup. Changing `/etc/wayexpand/policy.toml`
does not alter an already-running daemon or IBus engine until the relevant
WayExpand user service or IBus session is restarted. Invalid or insecure policy
continues to fail closed at the next startup/diagnostic check.

In safe mode with `require_signed_packs = true`, a pack is loaded only from
the directory named after its signed manifest `id` (where `wayexpand pack
install` puts it), so `allowed_packs` names refer to signed identities. A
signed pack copied under another pack's directory name is excluded.

When `require_signed_packs = true`, changes to the configured trusted signer
file are part of the active fleet revision. Removing a signer or making the
file unavailable causes signed packs to be revalidated and packs that no
longer verify to be excluded on reload. The daemon checks this revision during
its periodic integrity scan (up to 60 seconds), and IBus checks it during its
reload poll (up to 30 seconds); filesystem notifications can make either react
sooner. The policy file itself remains startup-loaded, so changing
`pack_signers_file` or other policy settings still requires restarting the
relevant service or IBus session.

## Audit Logging

Policy violations are logged to journald with the configured prefix:

```bash
# View policy violations
journalctl -g "wayexpand-policy" -f

# Example output
wayexpand-policy: command execution is disabled by organization policy
wayexpand-policy: backend 'evdev' is not in allowed list: ["input-method-v2"]
```

## Named actions through the Action Broker

For fine-grained command control, use a named Action Broker action such as
`action = "cluster-status"`. The broker owns the executable, fixed arguments,
environment allowlist, working directory, timeout, and output policy. Network
and filesystem isolation still require hardening the broker's service unit.

## See Also

- [FLEET_CONFIG.md](FLEET_CONFIG.md) - Multi-layer configuration
- [ANSIBLE_INTEGRATION.md](ANSIBLE_INTEGRATION.md) - Ansible deployment
- [PUPPET_INTEGRATION.md](PUPPET_INTEGRATION.md) - Puppet deployment
- [OPERATIONS.md](OPERATIONS.md) - Operational deployment guide
