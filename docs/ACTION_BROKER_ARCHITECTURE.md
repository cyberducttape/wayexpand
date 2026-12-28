# Action Broker Architecture

**Version:** 1.3.8
**Status:** Named-action execution with optional per-action Landlock filesystem and direct-IP-socket restrictions; local AF_UNIX proxying remains possible
**Next:** Device policy, broader per-action syscall profiles, and operational verification

## Overview

The Action Broker separates named command execution from keyboard capture. A
snippet may reference `action = "cluster-status"`; the daemon sends only that
name over a protected Unix socket. The broker's executable, fixed arguments,
working directory, timeout, output capture, and environment allowlist remain
server-side policy. The packaged service applies global systemd restrictions,
and actions may additionally opt into child-only Landlock filesystem grants.
Network restrictions remain global to the broker service; device isolation and
per-action seccomp policy are not implemented.

The standalone binary is part of normal workspace builds and release packages. Set
`WAYEXPAND_ACTION_BROKER_SOCKET` for the daemon (or use the default socket under
`$XDG_RUNTIME_DIR`) and run the broker with a mode-0600 configuration.

The design aims to provide:
- **Daemon isolation** - Keyboard capture cannot create direct IP sockets; authorized local AF_UNIX communication remains available and may reach a proxy
- **Per-action control** - Fine-grained permissions for each action
- **Audit trail** - Optional privacy-preserving JSONL execution audit sink
- **Privilege separation** - Commands run with appropriate permissions

## Runtime architecture

The packaged 1.x broker blocks direct IP networking (`IPAddressDeny=any`) and
permits only `AF_UNIX` socket creation. The example policy therefore contains
no network-dependent command such as `kubectl`. A local Unix-socket proxy can
still relay requests for an action; these controls are not a total egress
boundary. Do not enable network-dependent actions by weakening the whole broker
service.

The daemon's bounded command worker routes named actions through this socket;
ordinary `program =` commands retain the existing restricted direct runner.
WayExpand can still insert a predefined `kubectl` or `ssh` command as text for
operator review and manual execution. The broker does not execute networked
operations. A separate operations runner with per-action egress restrictions,
trusted credential access, confirmation, and privacy-preserving audit is not
implemented; the packaged broker must not be loosened to emulate one.

An expansion references only the broker action name:

```toml
[[expansion]]
trigger = ":cluster"
replacement = ""

[expansion.command]
action = "local-report"
timeout_ms = 3000
```

The corresponding broker policy fixes what may run. For the shipped sandbox,
use a local action, for example:

```toml
[actions."local-report"]
program = "/usr/local/bin/report"
args = ["--summary"]
timeout_ms = 3000
cwd = "/home/stephan/reports"
```

## Parameterized actions from forms

Named broker actions can also receive values from a snippet form. The form
field names must match the broker parameter names, and the broker validates
them again before starting the process:

```toml
# User's expansions.toml
[[expansion]]
trigger = ":pods"
replacement = "{{choice:environment=staging|production;required}} {{field:namespace=default|required|max=63}}"

[expansion.command]
action = "list-pods"
```

```toml
# broker.toml
[actions."list-pods"]
program = "/usr/bin/kubectl"
args = ["get", "pods", "--namespace", "default", "--context", "staging"]

[actions."list-pods".parameters.namespace]
type = "text"
arg_index = 3
max_length = 63

[actions."list-pods".parameters.environment]
type = "enum"
arg_index = 5
values = ["staging", "production"]
```

`arg_index` replaces one complete, fixed argv element. The broker never parses
or interpolates submitted text as shell syntax. Enum values must match exactly;
text values have an administrator-set length limit, cannot contain control
characters, and cannot begin with `-`, so they are never read as program
options. Each field must be marked `required`, and every submitted form
field must have exactly one schema entry. Parameter values are bounded and are
not written to audit records. Parameterized actions cannot name a shell or
language interpreter as their program, including versioned names, exec
wrappers such as `env`, `xargs`, `busybox`, `sudo`, and `timeout`, and symlinks
that resolve to any of them; the broker also canonicalizes and revalidates the
program before launch.

`server_env` values are read from the broker's environment and cannot be
overridden by an IPC client. Use `client_forward_env` only for values that a
same-UID client is explicitly allowed to provide. Loader, shell and
interpreter variables are rejected unless an action opts into
`allow_dangerous_env = true`: every `LD_*` name (including `LD_AUDIT`),
exported shell functions (`BASH_FUNC_*`), `PATH`, `IFS`, `BASH_ENV`, `ENV`,
`SHELLOPTS`, `BASHOPTS`, `PS4`, `GCONV_PATH`, and the module-path, start-up and
option variables of Python, Perl, Ruby, Node.js, Lua, Tcl, Java and Git (for
example `PYTHONPATH`, `PERL5OPT`, `NODE_OPTIONS`, `JAVA_TOOL_OPTIONS` and
`GIT_CONFIG_PARAMETERS`), Git's config-file and helper-program variables
(`GIT_CONFIG_GLOBAL`, `GIT_SSH_COMMAND`, `GIT_ASKPASS`, `SSH_ASKPASS` and the
like), `GLIBC_TUNABLES`, and `OPENSSL_CONF`/`OPENSSL_ENGINES`. This is a
denylist, so it cannot name every variable some program reads; forward only
the names an action needs. Socket peer credentials identify the connecting
process, but UID equality alone does not authorize an action. Before every
execution, the broker asks the active desktop's polkit authority to authorize
that kernel-identified PID, process start time, UID, and action ID. The
packaged policy requires fresh active-session authentication and names the
action in the prompt. Execution is denied if polkit, its policy, or an
authentication agent is unavailable, if the request is dismissed, or if the
check times out. Each prompt has a 30-second deadline. Up to four distinct
peer processes may authorize concurrently, while a process may have only one
pending prompt. Failed attempts enter a per-process exponential cooldown
capped at 60 seconds; authorization is never cached. This prevents one
unanswered request from holding a global prompt lock while keeping prompt
admission bounded. This is an explicit user-consent gate, not isolation from
malware running under the same UID; a user can still approve a deceptive
request.

When a request does not capture output (`stdout_capture = false`), the
action's stdout and stderr go to `/dev/null`. Command output can contain
tokens, API responses, or infrastructure data, so it is written to the
broker's journal only when the action's policy sets `log_output = true`.

```
┌─────────────────────────────┐
│ Keyboard Capture Daemon     │
│ • No direct IP sockets      │
│ • Local AF_UNIX IPC remains │
│ • Read-only /home           │
│ • Input + Matching + Inject │
└────────────────┬────────────┘
                 │
         [Authenticated IPC]
         Unix Socket (AF_UNIX)
                 │
                 ▼
┌─────────────────────────────┐
│ Action Broker Service       │
│ • User privileges           │
│ • Per-action control        │
│ • Environment filtering     │
│ • Timeout enforcement       │
│ • Authenticated requests    │
└─────────────────────────────┘
```

## Current implementation (integrated, operator-configured)

What's implemented:
- **Protocol** (`crates/broker-protocol`)
  - `ActionRequest`: Daemon requests action execution with ID and timeout
  - `ActionResponse`: Broker returns success or error result
  - `ActionError`: Comprehensive error types (not found, blocked, timeout, etc.)

- **Configuration** (crates/action-broker/src/config.rs)
  - `ActionConfig`: Per-action definitions (program, args, timeout, env, cwd)
  - `BrokerConfig`: Full broker setup with action registry
  - Validation: Enforce absolute paths and private working directories, verify
    regular executable ownership and permissions plus trusted canonical parents,
    canonicalize paths, and apply environment restrictions at broker startup;
    package upgrades require a broker restart to revalidate targets

- **Executor** (crates/action-broker/src/executor.rs)
  - Safe command execution with policy enforcement
  - Environment variable filtering with strict mode
  - Deadline-aware delegated cgroup v2 termination (including new sessions),
    with process-group cleanup as a secondary mechanism; cgroup containment
    is required (fail-closed) by default and by the packaged unit.
    `WAYEXPAND_PROCESS_CGROUP=disabled` is the explicit compatibility opt-out
  - Bounded output capture (stdout/stderr) with exit code tracking
  - Bounded concurrent execution (16 actions per broker process)

- **Client transport** (`crates/broker-client`)
  - `BrokerClient`: Connect and send requests without pulling in the server
    or executor implementation

- **IPC server layer** (crates/action-broker/src/ipc.rs)
  - Unix domain sockets (AF_UNIX) for local-only communication
  - Line-delimited JSON for simplicity
  - `BrokerServer`: Listen and accept connections
  - Bounded client connections (64) so idle same-user clients cannot exhaust
    the broker's blocking request workers

- **Standalone service binary** (`wayexpand-action-broker`)
  - Loads a validated broker configuration
  - Binds a protected Unix socket
  - Accepts bounded, authenticated requests and executes configured actions
  - Is a tested workspace binary shipped by release installers and distro packages
  - Has an operator-managed `wayexpand-action-broker.service` unit; it is not
    enabled automatically because the broker configuration is deployment-specific

- **Execution audit sink**
  - Enable with `[broker] audit_path = "$XDG_STATE_HOME/wayexpand/action-audit.jsonl"`; the default state location is `$HOME/.local/state/wayexpand`
  - Installers create a `wayexpand-action-broker.service.d/10-state-directory.conf` drop-in for the resolved `XDG_STATE_HOME`, so custom state locations remain writable under the service sandbox
  - Writes bounded JSONL events with request ID, action ID, caller PID and
    executable when available, policy SHA-256, timing, exit/timeout status, and
    output byte count
  - Never records arguments, environment values, stdout, or stderr
  - The sink is mode `0600`; a bounded writer queue batches persistence and
    rotates the active JSONL file at 16 MiB, retaining one `.1` generation
  - Clean broker shutdown flushes accepted queued events and joins the audit
    writer before the process exits
  - On SIGINT/SIGTERM the broker stops accepting, disconnects clients that
    have not finished sending a request, gives in-flight response writes one
    second, and cancels/reaps each running action's delegated cgroup (plus its
    process group) so action descendants cannot outlive the service stop
    deadline; cancellation is recorded in the audit sink
  - Runtime health is published as mode `0600` JSON beside the broker socket;
    `wayexpand doctor` reports queue drops, write failures, and health state
  - By default, slow or unavailable storage does not block action execution;
    dropped events and writer failures are counted and reported to the service
    journal
  - Managed deployments can set `[broker] audit_required = true`. The broker
    durably records an action-starting marker before execution and its result
    afterward. Each record has a two-second bound, so strict auditing can add
    up to four seconds to a request. File creation and rotation also sync the
    parent directory. Startup fails if required directory durability is
    unavailable. If the start marker cannot be persisted, the action is not
    run. If the action succeeded but its result could not be confirmed,
    the error says the action already completed and warns against automatic
    retry; audit health becomes unhealthy.

- Captured action output is limited to 128 KiB total (64 KiB per stream). A
  successful response remains successful when a stream reaches its limit and
  reports `stdout_truncated` or `stderr_truncated`; the 1 MiB IPC frame limit
  is only a transport bound. The daemon refuses to inject a truncated stdout
  value, while truncated stderr remains diagnostic-only.

To build the standalone broker from a checkout:

```sh
  cargo build --locked -p action-broker \
  --bin wayexpand-action-broker
```

The packaged user service uses `~/.config/wayexpand/broker.toml` and
`$XDG_RUNTIME_DIR/wayexpand-broker.sock`; enable it after creating that policy.
Debian, RPM, and Arch packages install `org.wayexpand.execute-action` polkit
policy. A manual user-local install requires an administrator to install
`polkit/org.wayexpand.action.policy` in the system polkit actions directory;
without it, broker actions fail closed. Every invocation asks for fresh
active-session authentication, including actions triggered by snippets.
The packaged unit permits the broker and its child actions to create only
`AF_UNIX` sockets and uses `IPAddressDeny=any` to block direct IP traffic. A
local `AF_UNIX` service may still proxy a request to the network; these unit
settings do not guarantee total egress isolation. The unit also denies
high-risk syscall groups, uses
`ProtectSystem=strict`, and exposes only the configuration, runtime socket, and
state directory as writable. Custom service launches must reproduce these
restrictions before being used for production actions.

## Next: Enhanced Control (planned)

The following are future improvements, not prerequisites for the currently
shipped named-action path:
- **Per-action OS containment** through service-level or platform sandbox
  profiles. The broker's TOML policy is not a substitute for OS isolation.
- **Optional socket activation** without changing the current default socket
  lifecycle.
- **Upgrade diagnostics** that make policy revisions and broker restarts more
  visible to operators.

## Phase 3: Enterprise Features (v1.4+) - FUTURE

What could be added:
- Role-based action access (RBAC)
- Organization-wide action catalog
- Secret management integration
- Advanced audit trail queries
- Multi-tenant support

## Configuration examples (current broker schema and target routing)

### Current standalone broker configuration (wayexpand-broker.toml)

```toml
[broker]
# Defaults to true; set false only for an intentional PATH-based deployment.
require_absolute_paths = true
strict_env = true

# Action: Local report (direct IP sockets are restricted by the service)
[actions."local-report"]
program = "/usr/local/bin/report"
args = []
timeout_ms = 2000
cwd = "/home/user/reports"
enabled = true
```

The packaged 1.x service blocks direct IP networking with
`IPAddressDeny=any` and allows only `AF_UNIX` sockets with
`RestrictAddressFamilies=AF_UNIX`. This does not establish complete
communication isolation: an action may connect to an authorized local Unix
socket whose service or proxy has network access. Do not treat either
`IPAddressDeny` or the per-action `deny_network` filter as a no-egress
guarantee. Strict no-egress actions need a separately reviewed network
namespace or equivalent isolation, in addition to filesystem and action
authorization. The unit does not provide a per-action device allowlist. Do not configure
`kubectl`, AWS, cloud, Vault, or other network-dependent programs in this
catalog and do not weaken the whole service to make one action work. Such
actions require a future per-action OS sandbox profile and a separate review.

### Per-action filesystem sandbox

Actions may opt into a child-only Landlock filesystem profile. The default
`runtime_profile = "compatible"` grants the program, common system runtime
directories (including `/proc`), and the configured working directory
read/execute access. Every other application path is denied unless it appears
in `read_paths` or `write_paths`:

```toml
[actions."local-report".sandbox]
runtime_profile = "compatible"
read_paths = ["/home/user/reports/input"]
write_paths = ["/home/user/reports/output"]
deny_network = true
deny_devices = true
```

Writable entries must be existing directories. The policy loader canonicalizes
all entries and rejects filesystem root, special files, and relative paths.
The action is refused if Landlock is unavailable or rules cannot be enforced.
For a smaller read surface, choose `runtime_profile = "minimal"`. This omits
the common system directories, `/proc`, and implicit working-directory grant;
the executable and explicit `read_paths` remain available. List the dynamic
loader and every library or data file the application needs in `read_paths`.
This is an explicit compatibility tradeoff: an incomplete dependency list
causes the action to fail closed when it starts or accesses a missing file.
Add `/proc` to `read_paths` only for a reviewed action that needs it.
On kernels whose Landlock mediates connections to named `AF_UNIX` sockets
(Landlock ABI 9 and later), a sandboxed action can connect only to sockets
under its read paths, including the compatible profile's runtime
directories. To let it reach a session service or a local proxy, list that
socket or its directory in `read_paths`. Older kernels do not mediate these
connections.
When `deny_network` is true, a child seccomp filter rejects creation of
IPv4, IPv6, packet, and netlink sockets, and rejects `io_uring_setup`; local
`AF_UNIX` sockets remain available. The child receives no pre-opened network
socket from the broker. This setting means **direct IP socket creation is
denied**, not that all communication or indirect network egress is impossible.
An action that can reach a local proxy over `AF_UNIX` may ask that proxy to
perform network operations; the proxy's own authorization and network policy
then determine what happens. The packaged service also blocks direct IP
networking for every action but does not block such local IPC proxying.
`deny_devices` blocks access to paths outside the
Landlock allowlist (including `/dev`), `ioctl`, receipt of file descriptors via
`recvmsg`/`recvmmsg` and io_uring (whose `IORING_OP_RECVMSG` would otherwise
receive them), taking a descriptor from another process (`pidfd_getfd`,
`ptrace`, `process_vm_readv`/`process_vm_writev`, also denied by
`deny_network`, since a copied socket would bypass it), and creation of
device nodes. Blocking `recvmsg` also stops
client libraries that read through it, such as D-Bus and Wayland clients. It rejects `log_output`
because inherited broker output could be a terminal descriptor. This is a
restricted device-access profile, not a complete device namespace: descriptors
already inherited by the broker or device nodes inside explicitly granted
directories are not independently classified by device type. The packaged
service still does not use `PrivateDevices=yes`. systemd added this setting in
version 239, but a per-user manager also requires working unprivileged user
namespaces. Validate the setting by starting a transient user unit on each
supported distribution before making it mandatory; a unit-file syntax check
cannot prove the namespace can be created. Custom service launches should keep
service-level network controls and must not treat per-action Landlock as a
replacement for a device namespace. Landlock and authenticated IPC are not
boundaries against malicious same-UID software. The polkit check adds a fresh,
action-specific user-consent gate; it does not provide automatic trusted-app
identification.

### Named capability postures

Actions may optionally select a named capability posture. These profiles are
opt-in and fail validation unless the action has a minimal sandbox and direct
network socket denial:

```toml
[actions."generate-text"]
program = "/opt/wayexpand/bin/generator"
capability_profile = "text-generation"

[actions."generate-text".sandbox]
runtime_profile = "minimal"
read_paths = ["/opt/wayexpand/share/model"]
deny_network = true

[actions."local-report"]
program = "/usr/bin/report-tool"
capability_profile = "local-diagnostics"

[actions."local-report".sandbox]
runtime_profile = "minimal"
read_paths = ["/var/log/my-service"]
deny_network = true
deny_devices = true
```

`text-generation` cannot grant write paths. `local-diagnostics` requires
explicit read paths; any write paths remain individually configured. These
profiles reject inherited, broker-provided, and client-forwarded environment
values so an action cannot receive credentials through the configured
environment channels. The labels select a narrow per-action posture; they do
not claim isolation from same-UID processes or indirect Unix-socket proxying.
Network-enabled remote diagnostics and deployment profiles are not supported
by this packaged runner. They need a separately isolated execution service and
scoped credentials. Basic text expansion remains independent of these optional
profiles.

The broker socket is created only in a broker-user-owned private directory
(no group or other permissions). The broker executable also sets `umask(0077)`
before creating its Tokio runtime. Keep this requirement for manual launches
and custom socket paths; a permissive umask is not a reason to use a shared
directory.

### Daemon routing configuration

```toml
# Optional override for the daemon's broker socket.
# The packaged service uses the default under $XDG_RUNTIME_DIR.
# Set WAYEXPAND_ACTION_BROKER_SOCKET in the daemon service environment if needed.

[[expansion]]
trigger = ";kpods"
replacement = ""

[expansion.command]
action = "k8s_get_pods"

[[expansion]]
trigger = ";aws-id"
replacement = ""

[expansion.command]
action = "aws_sts_identity"
```

When the daemon encounters a named action, it connects to the configured broker
socket and sends only the action ID and request limits. The broker looks up the
ID in its own policy, executes the fixed program and arguments, and returns
bounded output. If the broker is unavailable or the action is not allowed, the
expansion fails closed; WayExpand does not fall back to direct local execution.
The packaged service is intentionally operator-enabled rather than automatic,
because its action catalog and service-level network/filesystem policy are
deployment-specific. Use the CLI `status` or `doctor` commands to distinguish a
missing broker service from an unknown or disabled action.

## Security Model

### Current daemon execution model
- The daemon's mature direct-command path can spawn configured command processes.
- Named `action` commands are sent to the standalone broker over its protected
  Unix socket; they are not executed in the daemon process.
- Expansion and organization policy are checked before dispatch.
- The daemon service sandbox supplies additional restrictions such as blocking
  direct IP sockets and read-only home/system protection. Local AF_UNIX
  services may still proxy network requests.
- Direct `program` commands remain subject to the daemon's systemd sandbox;
  named actions use the separate broker process and its action policy.

### Broker permissions and deployment boundary
- The keyboard daemon retains a minimal AF_UNIX-only socket-family permission
  set and does not spawn named action commands itself. This blocks direct IP
  socket creation but does not prevent indirect network access through a local
  AF_UNIX proxy.
- Only configured programs allowed
- Action arguments are fixed by the validated action definition; any future
  request-supplied arguments must use a separately constrained allowlisted
  model rather than being inferred from the current `args` array
- Environment variables explicitly allowlisted
- Working directory restricted
- Execution timeout enforced; policy `timeout_ms` must be between 1 and
  3,600,000 (one hour), and a request may only shorten it (a zero request
  timeout is rejected before spawning)
- No escalated privileges (runs as regular user)

### Audit Trail
- Optional: set `[broker] audit_path = "$XDG_STATE_HOME/wayexpand/action-audit.jsonl"` to enable the broker's JSONL execution audit. WayExpand resolves `$XDG_STATE_HOME` from the environment and falls back to `$HOME/.local/state`; installers create the private state directory and generate a service drop-in granting the broker access to the resolved location.
- Events contain timing, action identity, request ID, peer metadata, policy
  hash, exit/timeout status, and output size, but not arguments, environment
  values, stdout, or stderr.
- The broker publishes only audit health counters (not action contents) in its
  private runtime health file; `wayexpand doctor` surfaces nonzero drops or
  write failures.
- The sink rotates at 16 MiB. A dedicated writer batches `sync_data` calls off
  the Tokio runtime; clean shutdown flushes the accepted queue; queue drops
  and persistence failures are journaled. In default best-effort mode they do
  not block action execution. `audit_required = true` adds a bounded durability
  acknowledgment before execution and its result, waits within one two-second
  deadline per record for temporary queue pressure to clear and for the write
  to sync, and syncs directory entries on file creation and rotation. The two
  records can add up to four seconds of response latency. If capacity or persistence remains
  unavailable through that deadline, the loss counter is incremented and the
  caller receives an explicit uncertain-outcome response.

## Implementation Status

| Component | Status | Tests | Notes |
|-----------|--------|-------|-------|
| Protocol | ✅ Complete | ✅ Pass | Request/response/error types |
| Config | ✅ Complete | ✅ Pass | TOML schema with validation |
| Executor | ✅ Complete | ✅ Pass | Async execution with timeout |
| IPC (Unix socket) | ✅ Complete | ✅ Pass | JSON over AF_UNIX streams |
| Daemon integration | ✅ Named actions | ✅ Pass | Core routes actions to the standalone broker |
| Policy routing | ✅ Action policy | ✅ Pass | Broker validates the configured action catalog |
| Broker binary | ✅ Integrated standalone binary | ✅ Workspace and package builds | `wayexpand-action-broker`; operator-configured service |
| Systemd integration | ✅ User service | ✅ Verified | Operator enables the packaged broker unit |
| Audit logging | ✅ Optional JSONL sink | ✅ Pass | Privacy-preserving, bounded, mode `0600` |

## Benefits Over Current Approach

| Aspect | Direct `program` command | Named `action` through broker |
|--------|-----------------|--------------------------|
| Execution process | Daemon command worker | Separate broker service |
| Network access | Daemon service policy | Broker service policy; configure explicitly |
| Per-command control | Direct command restrictions | Fine-grained action catalog |
| Audit trail | Not available | Optional privacy-preserving execution events |
| Security boundary | Daemon sandbox | Broker policy/process boundary; same-UID trust remains |
| Availability | Subject to daemon sandbox | Fails closed when broker is unavailable |

## Getting Help

- See [CAPTURE_BACKEND_TRADEOFFS.md](CAPTURE_BACKEND_TRADEOFFS.md) for input capture options
- See [CERTIFICATION_MATRIX.md](CERTIFICATION_MATRIX.md) for tested configurations
- See [the roadmap](ROADMAP.md) for v1.3+ timeline

## References

- `crates/action-broker/` - Action Broker library
- `crates/action-broker/Cargo.toml` - Standalone broker binary manifest
- [Action Broker security architecture](ACTION_BROKER_ARCHITECTURE.md) - Current design and security status
