# IBus ↔ evdev expansion ownership (design draft)

Status: **draft for review.** Nothing here is implemented. Audit finding
WE-1209-01; it supersedes the deferred WX-010 readiness lease.

Revision 2 (WE-1210 review): an IBus restart while evdev held a lease could
give two owners, a lost renewal reply left IBus unsure of the deadline, and
a deadline check before an output step does not fence a stalled output
worker. See "Restart, lost replies and output fencing"; the state machines,
failure table and simulator gate are updated to match.

Revision 3 (WE-1210-09): revision 2 still let lease expiry alone give
ownership back to IBus in two places, after an IBus stall ("it acts on its
own clock") and in quarantine rule 3 ("conservative expiry"). Either lets
a stalled evdev output worker finish a write after IBus resumed. Both are
removed, and the rule they broke is now stated once, as the
"Ownership recovery invariant", which every transition into Owner must
satisfy.

Revision 4 (WE-1210-22): messages are fenced. Every request and reply names
the exact daemon instance, IBus instance and epoch. IBus instances are
ordered by process identity, so a delayed message from a retired instance
can neither reclaim ownership nor cancel a newer instance's lease. A
duplicate offer gets the same answer again, and only an explicit
`never-held` refusal counts as proof that the daemon never accepted an
epoch. See "Message fencing".

Revision 5 (WE-1210-25, -27): a revoke closes its epoch for good, even
when the offer for it has not arrived yet, so a delayed offer can never
activate an epoch already released. Only one IBus engine per session may
act as grantor (and match at all while the handoff is enabled). That is
enforced by an exclusive, process-bound lock, and the order of identities
with equal start times is defined.

Revision 6 (WE-1210-29, -30): IBus instances are no longer ordered by
process start time. An older engine that becomes the only grantor after a
newer one exits could never be accepted again, and the start-time order was
in any case a stand-in for "who holds the lock now". The daemon now issues a
*grantor generation* when it accepts a `reset` from the verified current
lock holder, and fences every message by generation. The grantor lock, the
handoff socket and the daemon's identity record move into a directory per
login session, `$XDG_RUNTIME_DIR/wayexpand/sessions/<session-id>/`, named by
a session identity both sides validate. The lock file is protected against
being replaced: a holder confirms that its descriptor is still the file at
the path, and nothing ever unlinks it.

Revision 7 (WE-1211-05, -06): two holes in revision 6. A file lock cannot
be the matching authority: checking for a replaced file only at RENEW
leaves a window in which a second engine locks the replacement while the
first still matches. So the grantor lock is now an abstract Unix socket
name. Only one process can bind it, nobody can replace or unbind it, and it
is released only when its holder exits or closes it, which a grantor does
only after it has stopped matching. Holding the name is therefore true at
every instant, not just at each check. A reset nonce also did not stop a
delayed reset from re-taking the generation after the same engine
re-acquired the lock. Resets now carry a single-use challenge, issued by
the daemon to the verified holder. Issuing a new challenge invalidates
every earlier one, so a reset can never be replayed across acquisitions.

Revision 11 (WE-1217-05, still open): GNOME's key path was read from
GNOME Shell 50's own `InputMethod` (shipped inside `libshell-51.so`). The
shell creates one IBus input context for every application and forwards
each key to it from `vfunc_filter_key_event`, in event order, with the
compositor's timestamp available on the event. That makes a GNOME-only
boundary possible: the WayExpand Shell extension puts a marker into that
one ordered stream just before the first key stamped after the release.
"Candidate: shell-side boundary marker (GNOME)" lists what it rests on and
the experiments that must pass before it is accepted. Nothing is
implemented; the handoff stays off.

Revision 10 (WE-1217-05): the production state machines exist
(`wayexpand_core::ownership`, not connected), and they show a gap no
revision closed. IBus receives keys over D-Bus and the release over the
control socket, so a key the daemon matched can reach a stalled IBus engine
after the release, and IBus would match it again. "IBus event boundary"
describes the gap, what was tried, and why each candidate fails. **The
handoff cannot be enabled, even experimentally, until it is closed.** The
daemon's event floor is now exclusive.

Revision 9: the simulator now exists (`crates/core/src/ownership_model.rs`)
and found three things in revision 8's offer replies. A `never-held`
refusal closes its epoch, so checking `closed` first answered a duplicate
`closed`, not `never-held`: the remembered `never-held` verdict is now
checked first. The daemon remembers only the highest epoch's verdict, so
the "same answer" promise holds while that epoch is the highest seen (an
older duplicate gets `closed`, which IBus does not act on). And `stale` is
unreachable, because every ended epoch is closed first; it stays as a
defensive reply. Either side's challenge check alone prevents WE-1211-05;
both are kept.

Revision 8 (WX-1213-30 to -34): five gaps before implementation.
Session identity through logind fails for `systemd --user` services, which
is how the packaged daemon (and, on GNOME, IBus) runs, so the session rules
now resolve those through the user's single graphical session, and a
prototype on the real launch paths gates everything else ("Session
identity"). Checking the grantor name by connecting to it needs a defined
connection lifecycle, or verification connections could fill its backlog
("Grantor socket lifecycle"). Renewal across an ownership gap is now
specified: an expired lease is never renewed, and input from an inactive
interval never becomes eligible ("Lease intervals"). Quarantine that lasts
gets distinct user-visible reasons and an explicit recovery operation that
proves the old daemon exited ("Recovery"). The text now consistently fences
by daemon instance, grantor generation and epoch, gives each offer outcome
one reply ("Offer replies"), and drops a duplicated heading. The draft stays
a draft until a standalone simulator exists ("Prerequisites").

## Problem

On GNOME, KDE and other IBus desktops, IBus is the safe default route. It
refuses to replace text when the focused application gives it no surrounding
text, which is the usual case in terminals and in some browsers. The
app-scoped evdev route (`terminal_apps` and `raw_capture_apps`) can cover
those applications. Both processes see the same keystrokes, so at any moment
exactly one of them may match and replace, or the snippet is typed twice.

Today `EVDEV_FALLBACK_HANDOFF_ENABLED = false`
(`crates/backend-ibus/src/lib.rs`), so IBus is the only owner, and setup
refuses to enable the companion route. The handoff it disabled worked like
this:

- The IBus engine polled the daemon's `status` every 500 ms
  (`spawn_evdev_fallback_health` in `crates/backend-ibus/src/service.rs`) and
  treated a healthy answer as fresh for 1.5 s.
- Each process decided independently from its own window tracker whether
  the focused app was in the evdev scope
  (`ExpansionEngine::evdev_fallback_owns_focus`, and `terminal_apps_only` in
  `match_allowed`).

That is unsafe in four ways:

1. **Focus views diverge.** The two trackers update at different times.
   During a focus change both can believe they own the window, or neither
   can.
2. **A stalled daemon replays keys.** A daemon that was stopped or starved
   while its status was still "fresh" processes queued key events
   afterwards, possibly after IBus has resumed, so both expand (the WX-010
   finding).
3. **Configurations can differ.** Status sampling compares a fingerprint,
   but nothing ties the decision to the generation the other process is
   actually matching with at that keystroke.
4. **Nothing coordinates in-flight work.** A replacement or async command
   started under one owner can finish after ownership moved.

## Goals and non-goals

Goals:

- **G1 – at most one owner.** At most one process may match or emit
  replacement output for a given keystroke. This is the safety invariant;
  every other property gives way to it.
- **G2 – fail closed.** Any missing, late, mismatched or expired piece of
  evidence leaves *neither* process matching in the contested window, never
  both. A missed expansion is acceptable; a double or misdirected one is not.
- **G3 – bounded silence.** After a fault, IBus regains ownership by itself
  within a fixed, short bound, with no user action, provided the evdev
  daemon is either responsive or gone. A daemon that is alive but does not
  answer keeps both sides from matching until it answers or exits (G1 and
  G2 win over G3; see "Output fencing").
- **G4 – diagnosable.** Every refusal has a content-free reason in status,
  `wayexpand why` and doctor.

Non-goals:

- Making evdev safe in password fields. The evdev scope stays an explicit
  opt-in app list.
- Supporting compositors whose trackers cannot name the same window in
  both processes; see "Focus identity".
- Coordinating more than one evdev daemon per session.

## Model

- **IBus is the grantor.** It is the default owner and the only process
  that can *give* ownership away. The evdev daemon can hold ownership only
  while it has a valid lease from IBus. With no lease, the daemon matches
  nothing, even in its scoped apps.
- A **lease** names exactly one session, one focused window and one
  configuration. It ends at an absolute deadline on the host's
  `CLOCK_MONOTONIC`.
- `CLOCK_MONOTONIC` is shared by every process on the same boot, and both
  processes run in the same user session on one host, so the grantor and
  the holder compare one clock. That removes the usual lease-skew problem.
  The receiver still sanity-checks deadlines (see "Validation") to catch a
  time namespace or a wildly late delivery.

### Lease contents

| Field | Meaning |
|---|---|
| `v` | Protocol version, starting at 1. A mismatch means refused. |
| `session` | The validated login-session identity plus the uid (see "Session scope"). The uid is also checked through `SO_PEERCRED` on the control socket, as today. |
| `ibus_instance` | Not sent. The daemon derives the IBus engine's process identity `(pid, start_time)` from `SO_PEERCRED` on the connection and binds the generation to it (see "Message fencing"). It is used for liveness (pidfd) and binding, never to order instances, and never appears in a reply as an authority. |
| `generation` | The grantor generation the daemon issued to this engine process in reply to its `reset`; see "Message fencing". |
| `daemon_instance` | The daemon's existing `daemon_instance_id`, learned from status. |
| `epoch` | `u64` counter, strictly increasing per `generation`. |
| `focus` | Tracker kind, exact window instance ID and normalized app ID (see below). |
| `config` | The keyed `config_fingerprint` plus the scope rule set that matched (terminal vs raw-capture app list). |
| `deadline_ns` | Absolute `CLOCK_MONOTONIC` time at which the lease ends. |

### Messages

These are new control-socket commands in the existing line format. The
socket already enforces same-uid peers.

Every request carries `daemon=D generation=G epoch=N`, and every reply
echoes all three, so a reply can be matched to exactly one request. `D` is
the daemon's `daemon_instance` and `G` the grantor generation (see "Message
fencing"). A `reset` has no generation yet: it carries `challenge=C`, the
challenge the daemon issued to this engine for this acquisition of the
grantor name (see "Grantor generations"), and its reply echoes `C` and names
the generation issued.

- `ownership offer <lease>` (IBus → daemon). The reply is one of
  `granted deadline_ns=T`, `refused never-held reason=<code>`, `stale`,
  `closed` or `superseded`; "Offer replies" defines when each is sent and
  what IBus may conclude. A repeated offer gets the same reply as the first
  (with the deadline now in force for `granted`): offers are idempotent.
- `ownership renew deadline_ns=T` (IBus → daemon). The reply is
  `renewed` or `refused reason=<code>`. Same lease, later deadline. Sent
  every TTL/3 while IBus still sees the same focus, and never once IBus's
  own clock has passed the latest deadline it sent minus GUARD: then it
  revokes instead. See "Lease intervals" for what a late renewal can and
  cannot do.
- `ownership revoke` (IBus → daemon). The reply is `released idle=true|false`.
  With `idle=true`, the daemon has stopped matching for this epoch and has
  no output transaction left from it. Revoking an epoch that has already
  ended answers `released idle=true` again once its worker is idle:
  revokes are idempotent.
- `ownership challenge` (IBus → daemon), sent by an engine that has just
  taken the grantor name. If the sender is the verified current holder, the
  daemon answers `challenge C` with a fresh random 128-bit value, and every
  challenge it issued before is dead. Otherwise `superseded`.
- `ownership reset challenge=C` (IBus → daemon). If `C` is the live
  challenge, issued to this same process, and the sender still holds the
  name, the daemon issues a new generation (or, for a retransmission with
  the same `C`, repeats the one it issued for `C`), drops every lease of
  earlier generations, stops matching for them, and replies
  `released idle=true|false generation=G challenge=C` with the same
  meaning as for `revoke`. Anything else gets `superseded` and changes
  nothing. See "Restart quarantine" and "Message fencing".
- `ownership status`, read-only, for diagnostics.

The daemon never initiates. That keeps one direction of trust and one
connection pattern: the IBus engine is already a client of the daemon's
socket.

### Timing constants (initial proposal)

| Name | Value | Purpose |
|---|---|---|
| `TTL` | 1500 ms | Lease length from the offer. |
| `GUARD` | 150 ms | The daemon stops matching and starts no new output step after `deadline − GUARD`. |
| `RENEW` | 500 ms | Renewal period, TTL/3. |
| `MAX_AHEAD` | 2000 ms | The daemon refuses a deadline more than this far in the future. |

The longest silence after a fault, when neither process matches, is
TTL + RENEW ≈ 2 s (G3) when the daemon answers or has exited. When the
daemon is alive but does not answer, there is no bound: IBus waits for its
release or its exit (see "Ownership recovery invariant").

## State machines

### IBus engine (grantor), per focused input context

```
   (start) ─► Quarantine ── reset answered idle=true, OR no daemon
                  │          process exists / it has exited
                  ▼
            focus in evdev scope, both trackers exact & equal,
            no IBus work in flight
   Owner ───────────────────────────────────────────► Offering
     ▲                                                   │ granted
     │ released idle=true                                ▼
     │ OR daemon gone                                 Yielded ──renew ok──► Yielded
     │                                                   │
     └──────────── Revoking ◄──── focus change, config ──┘
                                  change, renew refused or
                                  unanswered, own deadline
                                  passed (e.g. after a stall),
                                  shutdown, IBus loses context
```

No arrow into Owner is labelled with a deadline or a timer. Each one
satisfies the "Ownership recovery invariant" below.

- **Quarantine:** the state every IBus engine process starts in, including
  after a crash. It does not match. See "Restart quarantine".
- **Owner:** IBus matches as it does today.
- **Offering:** IBus stops matching *before* sending the offer, and cancels
  pending async or command expansions (bumping the input generation). It
  also clears this context's matcher buffer and surrounding-text model, so
  no trigger can span the handoff. Only `refused never-held` naming this
  exact `daemon`, `generation` and `epoch` returns IBus to Owner. Any other
  outcome (timeout, unreadable reply, `stale`, `closed`, `superseded`, a
  reply naming another daemon instance, generation or epoch) leaves open
  whether the daemon holds the epoch, so IBus goes to Revoking for it.
- **Yielded:** IBus does not match. It renews while its own tracker still
  reports the leased focus.
- **Revoking:** IBus still does not match. It returns to Owner on
  `released idle=true` for this epoch, or when the daemon process is gone.
  A failed revoke is never treated as released early. The deadline alone
  is *not* enough while the daemon process is alive (see "Output
  fencing"); IBus re-sends `revoke` every RENEW until it is answered.
- **Deadlines IBus relies on** are the latest deadline it ever *sent* for
  the epoch, in an offer or a renewal, whether or not the reply arrived. A
  renewal whose reply was lost may have been applied.

When IBus re-enters Owner, it clears its buffer again, because keys typed
during the yield must not complete a trigger.

### evdev daemon (holder)

```
   NoLease ──valid offer──► Held ──own focus change / config reload /
      ▲                      │      pause / output disconnect /
      │                      │      now ≥ deadline − GUARD / revoke / reset
      └──────────────────────┘ (clear buffer, cancel in-flight output)
```

- **NoLease:** the daemon matches nothing. Captured key events still update
  modifier and XKB state, but never reach the matcher. Apart from that,
  this is exactly today's handoff-disabled behaviour.
- **Held:** the daemon matches only while all of these hold:
  - `now < deadline − GUARD`;
  - its own tracker's focus stamp is *exact* and equal to `lease.focus`;
  - its config generation is the one validated when the lease was granted.

  The moment any of these stops holding, it drops to NoLease and clears its
  buffer, without waiting for a message.
- **Output checkpoint:** before every erase or insert step, the existing
  `OutputCheckpoint` also requires a held lease with
  `now < deadline − GUARD` and the lease's epoch. A step that would cross
  the deadline is refused. If anything was already erased, the result is
  `UnknownPartialFailure`, which now offers manual recovery (PR #335).
  This check alone does not fence a worker that stalls between the check
  and the write; see "Output fencing".
- **A lease belongs to one generation.** Revision 2 said a message from a
  different instance drops the current lease. That let a delayed message
  from a retired instance cancel a newer instance's lease, so it is
  replaced by the generation rules in "Message fencing": only a `reset`
  accepted from the verified current lock holder drops leases, and
  messages of any other generation are refused without effect.

### Validation of an offer (daemon side)

The daemon refuses with a reason code, and stays in NoLease, unless every
one of these holds:

- `v` is supported, and `session` and uid match.
- `daemon_instance` is its own (this rejects offers aimed at a daemon that
  has since restarted).
- `generation` is the current one and the peer is the process it was
  issued to, and `epoch` is greater than the last epoch seen in this
  generation (rejects replays).
- `now < deadline_ns − GUARD` and `deadline_ns − now ≤ MAX_AHEAD` (catches
  stale delivery and a time namespace).
- Its own focus stamp is exact and equal to `lease.focus`, and the app is in
  its configured evdev scope.
- `config_fingerprint` matches its active configuration and
  `config_state = ok`.
- Matching and output are connected, it is not paused, and no output
  transaction is in flight.

Only after all checks pass does it clear its buffer, record the lease and
reply `granted`.

## Restart, lost replies and output fencing

### Restart quarantine

Revision 1 said that after an IBus crash "nobody matches until IBus
restarts (it starts in Owner)". That is wrong: if IBus restarts before the
daemon's lease from the old instance ends, both match. A new
`ibus_instance` does not by itself end a lease the daemon already accepted.

An IBus engine process therefore starts in **Quarantine** and leaves it
only when one of these holds:

1. **Reconciled:** while holding the grantor name it obtained a challenge
   `C`, sent `ownership reset challenge=<C>` and got `released idle=true`
   echoing `C`, with a new generation. The daemon has dropped every lease of earlier
   generations and has no output transaction from them.
2. **No daemon:** no evdev daemon process exists for this session (the
   control socket is absent or refuses connections, and no daemon pid from
   the session's runtime directory is alive).

There is no third, time-based exit. If reconciliation fails (the reply is
lost, `idle=false`, or no answer) while a daemon process exists or its
existence cannot be ruled out, IBus stays in Quarantine and re-sends
`reset` every RENEW. Revision 2 also allowed leaving after
`MAX_AHEAD + GUARD` when the daemon was "not known to be alive and
responsive"; that included a daemon alive but stalled, so it is removed.

To rule a daemon out, IBus needs positive evidence: `connect` fails with
`ENOENT` or `ECONNREFUSED` *and* the process identity recorded in the
session directory (pid plus start time; see "Session scope") no
longer names a running process. A connection that the kernel accepted into
the listen backlog already yields the listener's pid through
`SO_PEERCRED`, even if the daemon never reads it, so a stalled daemon
cannot pass for an absent one.

### Ownership recovery invariant

IBus may enter Owner (from Quarantine, Revoking or Offering) only when it
holds proof that no evdev daemon process that could hold a lease from it,
or from an earlier IBus instance, can still emit output. Exactly two
proofs count:

1. **Release:** the current daemon instance answered `released idle=true`
   for the epoch in question (from Revoking or Offering) or for this IBus
   instance's `reset` (from Quarantine). It sends that only after its
   output worker has returned from every step of the epoch.
2. **Exit:** the daemon process is gone: the pidfd taken from
   `SO_PEERCRED` became readable, or there was never a daemon process (see
   the quarantine rules).

A lease deadline, a timer, IBus's own clock, a refused or lost message and
a failed revoke are never proofs: a lease can have expired while a worker
that passed its output checkpoint is still stopped before its write. The
one exception is an offer refused with `never-held` naming this exact
daemon instance, generation and epoch: the daemon never held that epoch
and has closed it, so IBus may go straight back to Owner (it held
ownership a moment ago and no earlier epoch is outstanding, or it would be
in Revoking). `stale`, `closed`, `superseded` and any refusal without
`never-held` do not count. A duplicate offer of a `never-held` epoch is
answered `never-held` again while it is the highest epoch seen, and
`closed` once a later one was ("Offer replies"), so a retransmission can
never turn the exception into a grant.

A release counts only if it names the daemon instance IBus is talking to,
IBus's own generation, and the epoch it is waiting for (or, for `reset`,
the challenge it sent and the generation the reply issues). A release
naming anything else is ignored. The IBus process identity is never part
of this check: the daemon bound the generation to that identity when it
accepted the reset, so the generation already names it.

The simulator checks this invariant directly: every transition into Owner
must carry one of the two proofs, or that exception.

### Message fencing

**Process identity.** Each process is identified by `(pid, start_time)`,
where `start_time` is field 22 of `/proc/<pid>/stat` (clock ticks since
boot). A pid can be reused; the pair cannot within a boot. The daemon reads
the IBus engine's identity from `SO_PEERCRED` on the connection and
`/proc/<pid>/stat`, never from the message. IBus records the daemon's
identity the same way and holds a pidfd on it. A pidfd stays bound to the
process it was opened for, so its becoming readable proves that process
exited, which is the only exit evidence IBus accepts. A pid lookup alone
can name a reused pid.

Identities are **not ordered**. Revisions 4 and 5 ordered IBus instances by
start time and refused a `reset` from an older one. That breaks liveness:
engine A starts, then engine B; B takes the lock and is accepted; B exits;
A, still alive and passive, now takes the lock, but its `reset` is refused
forever as "older", so A stays in Quarantine and nobody expands. It also
answered the wrong question: what matters is who holds the grantor lock
now, not who started first. Start times now serve only to make a process
identity unambiguous.

### Session scope

`XDG_RUNTIME_DIR` belongs to the user, not to one login session: two
sessions of the same user (a second seat, a nested or remote session)
share it. Everything the handoff relies on to mean "this session" is
therefore kept per session:

- **Session identity.** See "Session identity" below. The ID must match
  `[A-Za-z0-9_-]{1,64}`, so it cannot name another directory. The daemon
  resolves the session of the peer's `SO_PEERCRED` pid by the same
  procedure and refuses a peer whose session differs from its own. With no
  validated session the handoff stays disabled and today's behaviour
  applies.
- **One directory.** The handoff socket and the daemon's identity record (pid and start time, read by IBus to rule a daemon out)
  all live in `$XDG_RUNTIME_DIR/wayexpand/sessions/<session-id>/`. Each
  level is opened with `openat(O_DIRECTORY | O_NOFOLLOW)` from the one
  above, created with mode `0700` if missing, and checked with `fstat` to
  be a directory owned by the user with no group or other access. The
  `session` field of every message is that same validated identity, and
  `daemon_instance` is only meaningful together with it.
- **Grantor name.** The grantor lock is not a file. It is the abstract
  Unix socket name `\0wayexpand/<uid>/<session-id>/ibus-grantor`, bound
  with `socket(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC)` and listened on.
  Revision 6 used `flock` on a file and checked every RENEW that the file
  had not been replaced. Between two checks, another engine could lock a
  replacement file while the first kept matching (WE-1211-06). An abstract
  name has no inode. Only one socket can bind it, no other process can
  unbind or replace it, and the kernel releases it when the holder's last
  descriptor closes, whether the holder exits or closes it. So "holds the
  name" is a kernel fact at every instant, and nothing needs re-checking.
  Abstract names are per network namespace: an engine and a daemon in
  different network namespaces cannot see each other's names, and the
  handoff stays disabled there.
- **Squatting.** Any local process can bind an abstract name, whatever its
  uid. An engine that gets `EADDRINUSE` connects to the name and reads
  `SO_PEERCRED`: a holder with another uid, or one whose logind session is
  not this session, is reported and disables the handoff (fail closed). It
  is never treated as "another engine of mine". A holder that is the same
  user in the same session is a legitimate other engine, and this engine
  stays passive.

#### Session identity

Revision 7 asked logind for the session of each process
(`sd_pid_get_session`). That fails for processes that are not in a session
scope, and the packaged daemon runs as a `systemd --user` service
(`wayexpand.service`, under `user@UID.service`), as does ibus-daemon on
GNOME (`org.freedesktop.IBus.session.GNOME.service`). The handoff would
then stay disabled on ordinary installations. `XDG_SESSION_ID` alone is not
an answer: it is inherited and easily wrong, and a user service does not
have one.

Each side resolves the session of a process (its own, or a peer's
`SO_PEERCRED` pid) like this, and both must arrive at the same ID:

1. If logind places the process in a session scope (`sd_pid_get_session`
   succeeds), that session.
2. Otherwise, if the process belongs to this user's service manager
   (`sd_pid_get_user_unit` succeeds and `sd_pid_get_owner_uid` is the
   user), the user's graphical session, but only when that is unambiguous:
   the user has exactly one session that is graphical (`Type` `wayland` or
   `x11`), local, and `active` or `online` (`sd_uid_get_sessions` and
   `sd_session_get_type`/`_state`), and it is the session logind reports
   as the user's display session (`sd_uid_get_display`). A user service
   serves every session of its user, so with two graphical sessions there
   is no single answer and the handoff stays disabled.
3. Otherwise none: the handoff stays disabled.

`XDG_SESSION_ID`, where set, is only a cross-check: a value that disagrees
with the resolved ID disables the handoff.

**Prototype first.** Before any of the ownership state machine is written,
a prototype must resolve the session identity, by the procedure above, from
the real launch paths and record the result here:

| Launch path | Expected rule | Observed (Fedora 44, GNOME 50, systemd 259) |
|---|---|---|
| Packaged daemon, `systemctl --user start wayexpand` | 2 | 2, session 2 (measured with a transient `systemd-run --user` service in `app.slice`, the same placement) |
| Daemon started from a terminal in the session | 1 | **2**, session 2: the terminal's children live in a `ptyxis-spawn-*.scope` under `user@1000.service`, not in the session scope, and `XDG_SESSION_ID` is unset |
| IBus engine under GNOME's ibus systemd unit | 2 | 2, session 2 (`org.freedesktop.IBus.session.GNOME.service`, both `ibus-daemon` and `wayexpand-ibus`) |
| IBus engine under KWin's input method (Plasma) | 1 or 2 | to measure |
| IBus engine from `ibus-daemon` started by hand / `ibus start` | 1 | 2 expected, as for any terminal child on GNOME; to confirm |
| Second graphical session of the same user (second seat, remote) | disabled | to measure |
| Nested session (`gnome-shell --nested`, private test sessions) | 1 or disabled | to measure |

First results (2026-12-14): on GNOME, rule 1 never applied, not even to a
process started from a terminal; every process resolved through rule 2 to
the one graphical session. The user also has a second logind session of
class `manager` (systemd's user-manager session, type `unspecified`); the
`wayland`/`x11` type filter in rule 2 correctly ignores it, and
`sd_uid_get_display` names the graphical session. Both sides therefore
agree on every GNOME path measured so far, and rule 2's "exactly one
graphical session" condition, not rule 1, decides whether the handoff is
available. The remaining rows need a Plasma session, a second session of
the same user, and a nested session.

The state machines are written only after the prototype shows both sides
agree on every path where the handoff is meant to work, so a
session-identity mismatch is never mistaken for a protocol bug.

#### Grantor socket lifecycle

The grantor name is verified by connecting to it: the daemon (at each
`challenge` and `reset`) and every passive engine (every RENEW) connect,
read `SO_PEERCRED` and close. Those connections need a defined lifecycle,
or they pile up in the listen backlog until no verification can connect.

- **The connection carries nothing.** The verifier needs only `connect` to
  succeed and the listener's credentials, which `SO_PEERCRED` on the
  connecting socket returns from the moment `connect` succeeds, whether or
  not the grantor has accepted it. Nothing is ever sent on it in either
  direction.
- **The grantor drains at once.** The listening socket is non-blocking and
  served by its own thread (never the matcher's), which accepts and closes
  every connection immediately, reading nothing. A busy or stalled matcher
  therefore cannot fill the backlog. The backlog is 16.
- **The verifier bounds its wait.** It connects non-blocking with a 250 ms
  timeout and closes its socket right after reading the credentials, on
  every path.
- **A full backlog fails closed.** If `connect` fails with `EAGAIN` (backlog
  full) or times out, the name is *unverifiable*: the daemon answers the
  `challenge` or `reset` with `superseded reason=grantor-unverifiable`
  (nothing changes; the engine retries at RENEW), and a passive engine
  stays passive. A same-user process that floods the name can thus deny the
  handoff, which it could anyway, but can never make an unverified holder
  pass. Repeated `grantor-unverifiable` results are reported.
- **Rate.** The daemon verifies at most once per `challenge` or `reset` it
  processes, a passive engine at most once per RENEW, so legitimate
  verification traffic stays far below the backlog.

**One grantor per session.** Rejecting an old instance's messages at the
daemon does not stop that old IBus process from matching keys by itself.
So at most one IBus engine per session may be the *grantor*, and while the
handoff is enabled only the grantor matches at all:

- A starting IBus engine binds the session's grantor name as above. The
  socket is created with `SOCK_CLOEXEC`, and the engine never forks
  without exec while holding it: a child would share the socket and keep
  the name alive (the setup-lock bug fixed in #343).
- An engine that cannot bind the name is *passive*: it matches nothing,
  sends no ownership message, and retries every RENEW. Two IBus engines
  can briefly coexist, for example while ibus-daemon restarts an engine,
  but only one of them ever matches.
- The name is lost only when its holder closes it or exits. A grantor
  closes it only after it has stopped matching and its in-flight commits
  have finished (for example when the handoff is disabled). If it binds
  the name again later, it starts over in Quarantine with a new challenge.
  So a grantor cannot lose ownership without knowing, and no check
  interval exists in which two engines could both believe they hold it.
- The grantor asks for a challenge and sends `reset` only while it holds
  the name. So by the time a new instance resets, the old one has exited
  or closed the name, and so has stopped matching.
- The daemon checks the name itself whenever it processes `challenge` or
  `reset`, not when they were sent. It connects to the name, reads
  `SO_PEERCRED`, and requires the holder to be the peer's pid with the
  expected start time. A peer it cannot verify is refused. This
  connection also gives the daemon a pidfd on the holder for exit
  evidence.

**Grantor generations.** The daemon keeps one counter, `G_cur`, starting at
0 when the daemon starts. It also keeps the single live challenge with the
process it was issued to, and the challenge that the current generation was
issued for.

- `challenge` from the verified current holder issues a fresh random
  challenge to that process and kills every earlier one, whoever it was
  issued to. Each acquisition of the name is followed by a new challenge,
  so a challenge (and a reset carrying it) belongs to exactly one
  acquisition.
- `reset challenge=C` is accepted only when `C` is the live challenge,
  issued to this same live process, and that process holds the name now.
  The daemon then sets `G_cur = G_cur + 1`, binds it to that process and
  `C`, and makes `C` the challenge of the current generation. It drops
  every lease of earlier generations, closes their epochs, and answers
  `released idle=…` with the new generation once the usual output fencing
  allows. A retransmission of that reset (same process, same `C`) is
  answered again and changes nothing.
- Every other `challenge` or `reset` is answered `superseded` and changes
  nothing: one from a process that does not hold the name now (including
  one that has exited), and a reset with a dead challenge. In particular, a
  reset delayed across a re-acquisition carries a challenge that died when
  the re-acquisition asked for its own (WE-1211-05).
- `offer`, `renew` and `revoke` are accepted only with `generation =
  G_cur`, and only on a connection whose peer is the live process that
  generation was issued to. Anything else is refused as `superseded`
  without changing state, so a retired instance cannot reclaim ownership,
  renew, or cancel the current lease.
- A daemon restart starts again from generation 0 under a new
  `daemon_instance`, with no live challenge. Every message names both, so
  generations of different daemon instances are never confused.

Both scenarios now work:

- *Older engine after a newer one exits (WE-1210-29).* A starts, then B. B
  binds the name and gets generation 1. B exits. A binds the name, gets a
  challenge and a generation, whatever the start times.
- *Delayed reset across a re-acquisition (WE-1211-05).* A gets challenge
  `C1` and sends `reset C1`, which is delayed. B binds the name and asks for
  a challenge (`C2`), which kills `C1`, and gets generation 1. B exits. A
  binds the name again, gets `C3` (killing `C2`) and generation 2 for
  `reset C3`. The delayed `reset C1` arrives: `C1` is dead, so it is
  `superseded` and generation 2 stands. If `C1` arrives before B's
  challenge, it was legitimate when processed: A held the name and `C1` was
  live. Everything after that supersedes it in order.

**Epochs.** Per generation, the daemon records the highest epoch it has seen,
whether that epoch was granted, and `closed_through`: every epoch at or
below it is closed for good.

- A `revoke` for epoch `N` sets `closed_through = max(closed_through, N)`
  *before* it answers, whether or not the offer for `N` has arrived. Its
  `released idle=true` therefore promises that `N` can never become
  active, not just that it is not active now.
- An offer is granted only if its epoch is above both the highest epoch
  seen and `closed_through`. An offer for an epoch at or below
  `closed_through` gets `closed`, never `granted`. So an offer delayed
  behind its own revoke cannot activate the epoch the revoke released.
- An offer for the highest epoch seen, still open, is answered as before:
  `granted` with the current deadline while held, `stale` once it ended.
  Any other lower epoch is `stale`.
- Only an offer the daemon examined and rejected *before* recording its
  epoch gets `refused never-held`. The daemon then records that epoch as
  seen, so it can never be granted later.
- Accepting a `reset` closes every epoch of every earlier generation.
  Their messages are refused anyway, but the closed record makes that
  independent of the message order.

IBus treats `closed` like `stale`: it is not proof that the epoch was
never held.

**Replies.** Every reply echoes `daemon`, `generation` and `epoch` (and a
`reset` reply its challenge). IBus drops a reply that does not match a request
it is still waiting for.

### Offer replies

The daemon answers every offer with exactly one of these, chosen in this
order (the first row that applies):

| Reply | When | What IBus may conclude |
|---|---|---|
| `superseded` | The offer's generation is not `G_cur`, or the peer is not the process `G_cur` was issued to. | Nothing: Revoking (the epoch may belong to a lease IBus cannot see). |
| `refused never-held reason=<code>` (repeat) | The epoch is the highest seen and was first answered `never-held`. Checked before `closed`, because that refusal closed it. | As below: Owner. |
| `closed` | The epoch is at or below `closed_through`. | Nothing: Revoking. |
| `granted deadline_ns=T` | The epoch is the highest seen, it was granted, and the lease is still held. | The daemon holds it until T − GUARD: Yielded. |
| `stale` | The epoch is the highest seen and was granted but has ended, or the epoch is lower than the highest seen and not closed. Unreachable in the model, since ending an epoch closes it; kept as a defensive reply. | Nothing: Revoking. |
| `refused never-held reason=<code>` | The epoch is above everything seen and validation (below) rejected it. The daemon records the epoch as seen, remembers the verdict, and closes it. | The epoch was never held and never will be: Owner. |

The daemon keeps the verdict of the highest epoch seen (granted or
never-held), so while that epoch is the highest seen a duplicate gets the
same answer. Once a later epoch is seen, an older duplicate gets `closed`,
which IBus, no longer waiting on that epoch, ignores. Nothing is ever
granted after `never-held`, `stale` or `closed` for the same epoch; the
simulator checks both properties.

### Lost renewal acknowledgements

The daemon applies a renewal when it receives it; the reply can still be
lost. IBus therefore treats the latest deadline it *sent* for an epoch as
the one in force, not the latest acknowledged. Leaving Revoking or
Quarantine never depends on a deadline computed from acknowledged replies
only. The daemon ignores a renewal for any epoch other than its held one,
so a delayed renewal cannot revive an ended lease.

### Lease intervals

A held epoch covers one unbroken interval of time, from the moment the
daemon granted it to the moment it stopped matching for it. Renewal may
lengthen that interval while it is unbroken; nothing can bridge a gap:

1. **An expired lease cannot be renewed.** The daemon applies a renewal
   only if, when it *processes* it, the epoch is held and
   `now < deadline − GUARD`. Otherwise it answers `refused expired`, and
   the epoch is already over.
2. **Ending is final.** When the daemon stops matching for an epoch, for
   whatever reason (deadline − GUARD reached, revoke, reset, its own focus
   or configuration change, pause, output disconnect), it sets
   `closed_through` to that epoch at the same moment. No later renewal,
   duplicate offer or retransmission can make it held again, so a renewal
   that arrives after the guard boundary cannot reactivate matching.
3. **Every lease transition clears pending matcher state.** Entering Held
   and leaving it both clear the matcher buffer, cancel pending async
   expansions and forms bound to the previous epoch, and reset the event
   floor (below). IBus does the same on entering Offering and on returning
   to Owner.
4. **Queued input from an inactive interval stays ineligible.** The daemon
   keeps an *event floor*: the `CLOCK_MONOTONIC` time at which the current
   held interval began. A key event reaches the matcher only if its kernel
   timestamp is strictly after the floor and before `deadline − GUARD`, the
   deadline in force when the event is *checked*. Events stamped while no
   epoch was held, or during an earlier epoch, are dropped however late
   they are read, and a renewal never moves the floor back.

A key stamped in the same instant as the grant may already have been
matched by IBus, so the floor itself is excluded.

IBus applies the mirror rule: it does not send a renewal after its own
clock passed the latest deadline it sent minus GUARD, and it treats any
reply to such a renewal (were one sent by a stalled IBus) as non-proof.
IBus has no mirror of rule 4, because its key events carry no timestamp;
see the next section.

### IBus event boundary (open, WE-1217-05)

Rule 4 protects the daemon from keys that arrive late. Nothing protects
IBus. Its keys travel compositor → application → ibus-daemon → engine,
while the release travels over the control socket, and nothing orders the
two paths. If the engine (or anything before it) is slow, a key the daemon
matched during the lease can still be queued for the engine when the
release arrives. The engine enters Owner and matches that key again: the
same trigger expands twice. Clearing the matcher buffer on entry does not
help when the whole trigger is still queued. The test
`ownership::simulation::a_delayed_ibus_key_can_still_be_matched_twice`
reproduces this with the production state machines, and fails once the gap
is closed.

What IBus needs is a boundary in its own key stream: a point after which
no key the daemon could have matched can still arrive. Candidates
examined:

| Candidate | Why it does not close the gap |
|---|---|
| Timestamps, like rule 4 | `ProcessKeyEvent` carries keyval, keycode and modifiers, no time. Receipt time is not press time after a stall. |
| A quiet period after the release | Measured on receipt, so a stalled engine sees no gap and then a burst of old keys. |
| A D-Bus round trip to ibus-daemon after the release | Fences only the ibus-daemon → engine leg. Keys still inside the application, or between it and ibus-daemon, arrive after the reply. |
| A round trip through the application (for example a surrounding-text request) | The application reads keys from its Wayland connection and the request from D-Bus; nothing orders the two. |
| The next focus change after the release | Focus events and keys share the engine's connection, and ibus-daemon forwards only the focused context's keys, so this looked sound. But a focus event already queued before the release (a tab switch inside the leased window, which keeps the lease) can be handled after it, and re-arms IBus just before lease keys queued behind it. It also leaves IBus idle after the common "leave the terminal" path until a second focus change. |
| The keys the daemon matched, sent with the release, aligned against what IBus receives | IBus receives a subsequence of the physical keys (compositor shortcuts never reach it), and keys pressed before the offer can arrive after it, so no start point is shared; the list is unbounded while renewals continue and is itself sensitive. |

#### Candidate: shell-side boundary marker (GNOME)

What GNOME Shell 50 does (read from the `InputMethod` class compiled into
`/usr/lib64/gnome-shell/libshell-51.so` on Fedora 45, GNOME 50):

- The shell creates **one** IBus input context
  (`this._ibus.create_input_context_async(...)`) and uses it for every
  focused text field. Applications speak text-input-v3 to Mutter; they
  never send keys to ibus-daemon.
- Mutter hands each key for a focused text field to
  `vfunc_filter_key_event(event)` **before** the application sees it, and
  the shell forwards it with `this._context.process_key_event_async(keysym,
  keycode, state, ...)`. Keys reach IBus in the order Mutter dispatches
  them, over one D-Bus connection.
- The event carries its compositor timestamp (`event.get_time_us()`,
  `CLOCK_MONOTONIC` from libinput); the shell does not pass it on to IBus.

So on GNOME the key stream into IBus has a single producer, and that
producer sees each key's time. The boundary IBus lacks can be made there:

1. The release from the daemon carries the end of the held interval `E`
   (already in the protocol for rule 4), converted from the daemon's
   evdev clock to `CLOCK_MONOTONIC` by the daemon (it can read both clocks
   at once).
2. The WayExpand Shell extension wraps the forwarding step. After a
   release, before forwarding the **first key whose timestamp is after
   `E`**, it sends a boundary marker for the epoch on the same context
   (for example a `ProcessKeyEvent` with a reserved keysym the engine
   consumes and never passes on).
3. The engine leaves Revoking only on that marker (with the release, as
   now). Every key forwarded before the marker is passed through
   unmatched.

Because Mutter dispatches keys in order and the marker goes through the
same context and connection, every key stamped up to `E` is ahead of the
marker in the engine's queue, however long the shell, ibus-daemon or the
engine stalls. No timer is involved: if the user types nothing after the
release, no marker is needed yet, and IBus matches from the first new key
on. Keys stamped inside the lease are never matched by IBus, which is G1;
a key pressed after `E` but dispatched before the marker is only passed
through, which loses at most a match, never doubles one.

What it rests on, each to be confirmed before acceptance:

- **Mutter's order.** Keys from different keyboards are merged by libinput
  and Mutter; the rule needs them dispatched in timestamp order, or the
  marker must wait for a key later than `E` from every keyboard that had
  lease keys. Check Mutter's libinput dispatch.
- **Hooking the shell.** `vfunc_filter_key_event` is a GObject virtual
  method of the shell's own instance (`Main.inputMethod`); an extension
  cannot override a vfunc on an existing instance, but it can shadow the
  context's `process_key_event_async` in JavaScript. The context is
  recreated when ibus-daemon restarts, so the wrapper must be reapplied,
  and the engine must refuse to resume while it is missing (fail closed).
  Confirm in a nested GNOME Shell (`scripts/test-gnome-e2e.sh`).
- **ibus-daemon's order.** ibus-daemon must forward one context's
  `ProcessKeyEvent` calls to the engine in the order received, and the
  WayExpand engine handles them one at a time in arrival order (it does so
  under `&mut self` today; confirm zbus dispatch does not reorder).
- **Other front ends.** KDE and wlroots desktops run IBus behind other
  front ends; this candidate covers GNOME only, which fits "start with
  explicitly selected terminals on one desktop".

Experiments, in a private nested session: stop the engine (`SIGSTOP`)
during a lease, type a trigger, release, resume, and check that IBus does
not match it; the same with gnome-shell stopped instead; two keyboards
typing across `E`; ibus-daemon restarted during a lease. The simulation
must model the marker (and a missing wrapper) and turn
`a_delayed_ibus_key_can_still_be_matched_twice` into a passing
"never matched twice" test before any rule is accepted.

Directions still open:

1. **GNOME's path.** On GNOME, the shell's own input method (a
   `ClutterInputMethod`) passes keys to ibus-daemon, not the application. The key stream
   then has a single producer that also orders focus changes, which may
   allow a sound boundary there. To be checked against Mutter and IBus
   source, and measured.
2. **Compositor timestamps.** `wl_keyboard.key` carries a millisecond
   timestamp, normally from `CLOCK_MONOTONIC`. If any IBus front end (or
   an IBus extension) can pass it to the engine, rule 4 works for IBus too.
3. **No return in the same context.** IBus never resumes matching in an
   input context that a lease covered, only in contexts created or focused
   after the release, accepting the stale-focus hole above only if it can
   be shown not to occur for a given front end.

Each needs a real-IBus experiment: stop the engine (`SIGSTOP`) during a
lease, type a trigger, release, resume, and check that the trigger is not
matched again. The randomized simulation must model delayed IBus delivery,
including focus events queued before the release, before any rule is
accepted.

These are simulator invariants: no renewal is ever applied to an ended
epoch, no epoch is held in two separate intervals, the matcher state is
empty at every transition, and no event stamped outside the held interval
of the epoch being matched ever reaches the matcher.

### Output fencing

A deadline check immediately before an output step does not guarantee the
step finishes before the deadline: the worker can be stopped (`SIGSTOP`,
swap, starvation) between the check and the `write` to uinput or libei, and
complete the write after IBus resumed. uinput and libei have no epoch or
token the kernel or compositor could check, so the write cannot be fenced
at the sink.

The fence is therefore on the IBus side:

- While the daemon process is alive, IBus leaves Revoking or Quarantine
  only on the daemon's `released idle=true` for the epoch (or for the
  reset). The daemon sends that only after its serialized output worker
  has returned from every step of the epoch, so any write that was in
  progress has happened.
- IBus watches the daemon process with a pidfd taken from the control
  connection's `SO_PEERCRED` pid. When the process exits, no write from it
  can follow, and IBus may resume at once.
- A live daemon that never answers keeps both sides from matching. That
  gives up G3 in exactly the case where G1 cannot otherwise be proven, and
  it is reported (`handoff_waiting_for_release`), never silent.

The daemon still stops on its own at `deadline − GUARD`, so a responsive
daemon answers `idle=true` promptly, and in the normal case IBus resumes as
soon as the release arrives.

### Recovery

Waiting without a bound is the safe choice, but to a user it looks like
WayExpand stopped for no reason. So every state in which neither side
matches has a distinct, content-free reason, shown in status, `wayexpand
why`, doctor and the GUI, and a lasting wait offers an explicit recovery.

| Reason | Meaning | What the user can do |
|---|---|---|
| `waiting-for-release` | The daemon is alive and answers, but its output worker has not returned (`idle=false`). Usually seconds. | Wait; after 10 s, recover. |
| `backend-unresponsive` | The daemon is alive (pidfd not readable) but has not answered `revoke`/`reset` for 5 s. | Recover. |
| `permission-failure` | The grantor name or the control socket is held by another uid or another session, or a peer failed verification. | Doctor names the offending process; no recovery restores matching while it persists. |
| `session-unresolved` | The session identity could not be resolved, or the two sides disagree. | Handoff disabled; IBus alone (today's behaviour). |
| `focus-tracking-unavailable` | The tracker cannot name windows exactly across processes. | Handoff unavailable on this desktop; IBus alone. |
| `grantor-unverifiable` | Verifying the grantor name failed (backlog full or timed out). | Retries by itself; reported if it persists. |

**Recovery operation.** `wayexpand ownership recover`, and a GUI button
shown for `waiting-for-release` after 10 s and for `backend-unresponsive`,
restore matching by producing the only proof that does not need the
daemon's cooperation, its exit:

1. Take a pidfd for the daemon identity IBus recorded (pid and start time
   from `SO_PEERCRED`), and verify the start time, so a reused pid is never
   signalled.
2. Stop it: `systemctl --user stop wayexpand.service` when it is that
   unit's main process, otherwise `pidfd_send_signal(SIGTERM)`, then
   `SIGKILL` after 3 s.
3. Wait until the pidfd becomes readable. Only that, observed by IBus
   through its own pidfd, lets IBus leave Revoking or Quarantine. The
   command reports success only when IBus reports Owner.
4. Start the daemon again if it was a unit, which then starts in NoLease
   under a new `daemon_instance`.

Nothing in the recovery resumes matching on a timer, and a daemon that
cannot be stopped (another uid, `permission-failure`) is reported, not
worked around. This also answers open question 5: there is no automatic
bound; the bound is the user's recovery, offered when the wait is long.

## Stalled-daemon replay (the WX-010 case)

A daemon that is stopped (`SIGSTOP`, swap, scheduler starvation) and then
resumes finds key events queued in its evdev file descriptors. Under this
design:

- The daemon sets `EVIOCSCLOCKID` to `CLOCK_MONOTONIC` on every captured
  device, so each kernel event carries a timestamp on the lease clock.
  Today the evdev source ignores event timestamps; this is new work.
- An event timestamped at or after `deadline − GUARD`, or before the lease
  was granted, never reaches the matcher, even if it is read while the
  lease is still held or after a renewal arrived.
- The deadline checks use the clock *at the time of each check*. A daemon
  that resumes after its deadline sees an expired lease before it does
  anything.

So keys that arrive after IBus may have resumed are never matched by evdev,
however late they are read. The fixed cost: keystrokes typed while the
daemon was stalled are lost to evdev matching, which is fail-closed.

## Focus identity

Both processes must name the *same window*, not just the same application.
Two terminals of the same app are different targets.

| Tracker | Cross-process identity | Handoff |
|---|---|---|
| KWin script | KWin `internalId` (UUID) | Allowed |
| GNOME extension | `Meta.Window` stable sequence | Allowed |
| Sway / Hyprland / niri IPC | Compositor container/window ID | Allowed |
| X11 EWMH | Window XID | Allowed |
| COSMIC | App ID withheld | Not available |
| wlr-foreign-toplevel (labwc, Wayfire) | Per-process handle IDs | Not available |

"Not available" means IBus never offers, and the status explains why. Both
sides also require `FocusStamp::exact`. Unknown or unconfirmed focus never
counts as equal.

## In-flight work

- **IBus → evdev:** IBus offers only when no commit, async expansion,
  command or open form exists for the focused context. Starting an offer
  bumps the input generation, so any late completion is discarded.
- **evdev → IBus:** `released idle=true` is sent only after the daemon's
  serialized output worker has no transaction for this epoch. If a
  transaction is running, the daemon answers `idle=false` and IBus keeps
  waiting, re-sending `revoke`, until `idle=true` or the daemon exits. The
  output checkpoint stops new steps at `deadline − GUARD`; waiting for the
  release also covers a step that was already past its checkpoint when the
  worker stalled, so nothing from that transaction can be emitted after
  IBus resumes.
- **Forms and quick insert** started from evdev bind to the lease epoch and
  are refused once it ends.

## Failure analysis

| Fault | Outcome |
|---|---|
| Offer lost, or the reply is lost | IBus goes to Revoking and re-sends `revoke` until `released idle=true` (or the daemon exits). The daemon either never held the lease, or held it and released it. Never both. |
| Renewal reply lost | IBus uses the latest deadline it sent. The daemon may or may not have extended; either way IBus waits for the release. |
| Daemon crashes while holding | No output after the crash. IBus sees the pidfd exit and resumes at once. |
| IBus crashes while yielded | No renewals arrive; the daemon stops at `deadline − GUARD`. The restarted IBus starts in Quarantine, sends `reset`, and matches only after the release or the daemon's exit. |
| IBus restarts while the old lease is still held | `reset` from the new instance drops the old lease before anything else; IBus waits for `idle=true`. |
| Output worker stalls mid-step past the deadline | IBus does not resume on the deadline while the daemon lives; it waits for `idle=true`, sent only after the worker returned. |
| Daemon stalls past its deadline | Handled by timestamp filtering and per-check deadlines (above). |
| IBus stalls while yielded | No renewals; the daemon stops matching at its deadline. When IBus resumes past the deadline it goes to Revoking, not Owner, and sends `revoke`. It matches again only after `released idle=true` or the daemon's exit. The expired deadline does not count, because the daemon's output worker may have stalled too (IBus grants, the worker stalls after its checkpoint, IBus stalls, the lease expires, IBus resumes, the worker completes its write). |
| IBus and the daemon both stall | Same as above: IBus waits in Revoking for the release, which the daemon sends only after its worker returned. |
| Trackers disagree during a focus change | The daemon drops the lease as soon as *its* focus changes. IBus revokes when *its* focus changes. While they disagree, nobody matches. |
| Configuration reloads in either process | The daemon drops the lease on reload. IBus revokes on a generation change and re-offers with the new fingerprint. |
| Daemon restarts | The old process exited (pidfd), so its lease is over. The new `daemon_instance` starts in NoLease and rejects old epochs. IBus learns the new ID from status before it offers again. |
| Clock namespace or offset | The `MAX_AHEAD` and past-deadline checks refuse every offer, and the handoff stays off. |

## Prerequisites

In this order, each before the next:

1. **Session identity prototype** ("Session identity"), with its table
   filled in from the real launch paths.
2. **A standalone ownership simulator** (below, done), in its own module with no
   dependency on the daemon or the IBus backend, passing every assertion.
   Implementing the protocol directly across the existing daemon and IBus
   backends would make failures hard to attribute; the simulator's state
   machines become the reference the production code is tested against.
3. Only then the production state machines, in shadow mode (see
   "Rollout").

Step 2 exists: `crates/core/src/ownership_model.rs` (PR #365) runs in CI.
It explores six focused scenarios exhaustively (1.7 to 3.8 million states
each in release builds: a lossy channel, daemon restarts, both sides
restarting, late key events, competing engines, engine crashes with pid
reuse) and catches six re-introduced bugs from earlier revisions. It does
not model session identity, uid or session squatting, or the grantor
socket's backlog; those are covered by step 1 and the "Grantor socket
lifecycle" rules. This document stays a draft until step 1 is done.

## Invariant check before implementation

Before writing production code, model both state machines and the channel
(loss, delay, reordering, crash, stall) in a small exhaustive simulator as
a unit test in `wayexpand-core`. A TLA+ spec is optional; the simulator
lives with the code and runs in CI.

It must model, at minimum:

- IBus crash and restart at every point of every lease, including before
  the old lease ends;
- daemon crash and restart, and a daemon stalled for any length of time,
  including between an output checkpoint and its write;
- each message (offer, renew, revoke, reset and every reply) lost, delayed
  past later messages, or delivered twice;
- an output transaction in flight at every revoke, reset and expiry;
- several IBus instances alive at once (an old one not yet exited when the
  new one starts), with the old one still sending, the grantor name
  changing hands in either start-time order, equal start times, and pid
  reuse;
- in particular: engine A gets a challenge and sends a `reset`, which is
  delayed; engine B binds the name, gets a challenge and is accepted; B
  exits; A binds the name again, gets a new challenge and resets. A's first
  reset (and each challenge request) is delivered before, between and
  after each of these steps;
- a grantor stalled at every point between a key event and its commit
  while another engine tries to take the name, a name squatted by another
  uid or another session, and two sessions of the same user;
- a `revoke` delivered before the `offer` it revokes, and the offer
  delivered afterwards, for every epoch.

It asserts in every scenario:

- G1: no instant at which both match, and no daemon write after IBus
  resumed matching;
- the ownership recovery invariant: every entry into Owner carries a
  release or an exit, or a `never-held` refusal of the epoch just offered;
- a retired IBus instance never causes a grant, a renewal or a dropped
  lease after a newer instance's `reset` was accepted;
- a duplicate offer gets the same answer as the first, including a
  repeated `never-held`, and no reply other than `never-held` for the exact
  daemon instance, generation and epoch ever sends IBus to Owner from
  Offering;
- the "Lease intervals" rules: no renewal is applied to an ended epoch, no
  epoch is held in two separate intervals, matcher state is empty at every
  lease transition, and no key event stamped outside the current held
  interval reaches the matcher;
- verification connections to the grantor name are bounded: under any
  interleaving of verifiers, a full backlog yields `grantor-unverifiable`
  and never a successful verification of a non-holder;
- the recovery operation resumes IBus only on the exit of the exact daemon
  process, never on a timer, and never signals a process whose start time
  differs (pid reuse);
- an old `reset` never invalidates the lease of a newer instance;
- a revoked epoch is never granted afterwards, even when its offer arrives
  after the revoke;
- at most one IBus instance matches at any instant (the grantor-name
  holder), and a passive instance never matches, at every step, not only
  at RENEW;
- only the verified current name holder is ever issued a challenge or a
  generation; a reset with a dead challenge never changes state, so a
  generation is never invalidated by a reset sent before it was issued;
  and messages of any other generation never change state;
- a live engine that holds the name, and whose challenge request and
  `reset` are delivered, is issued a generation and leaves Quarantine, whatever its
  start time relative to earlier engines (liveness);
- an engine stops matching before it gives up the name, and nothing from
  another session or uid is ever accepted;
- every release IBus acts on names the exact daemon instance, generation
  and epoch it was waiting for (for a reset, its challenge and the issued
  generation);
- IBus treats a daemon as exited only on pidfd evidence for that exact
  process (pid reuse is modelled);

It also asserts G3 (IBus back to Owner within the stated bound) in every
scenario where the daemon answers or has exited. The handoff is not
enabled, even experimentally, until every safety assertion above holds in
all of them.

## Testing

- Unit tests for each state machine: every refusal code, epoch replay,
  deadline arithmetic at the GUARD boundary, buffer clearing at each
  transition.
- Unit tests for evdev timestamp filtering with synthetic events on either
  side of the deadline.
- e2e, using the private ibus-daemon harness (`scripts/test-ibus-e2e.sh`)
  together with the evdev daemon in a headless KWin and Sway session:
  - an editor and a terminal, with `focus-transition-stress` adapted so a
    snippet may expand at most once and only in the focused window;
  - `kill -STOP` of the daemon during a held lease, typing, then
    `kill -CONT` after the deadline: no expansion from evdev;
  - `kill -9` of the IBus engine while yielded, then an immediate restart
    before the lease ends: the new engine stays in Quarantine until the
    reset is released, and nothing expands twice;
  - `kill -STOP` of the daemon in the middle of an output step, past the
    deadline: IBus does not resume until `kill -CONT` and the release;
  - a config reload during a lease;
  - start engine A, then B; stop A's matching by letting B take the name;
    kill B; A must take the name, be issued a generation and expand again;
  - replay a captured `reset` after the engine re-acquired the name: it
    is `superseded`, and the current generation's lease is untouched;
  - bind the grantor name from another uid (and from the same user in
    another session) before the engine starts: the handoff is reported
    disabled and nothing changes ownership;
  - two private sessions of the same user with different session IDs:
    neither's lock, socket or messages affect the other.
- Doctor and `why` report the ownership state and the last refusal reason.

## Diagnostics

Daemon status (additive):

- `ownership_state`: `none`, `held` or `unavailable`
- `ownership_epoch`
- `ownership_deadline_ms_remaining`
- `ownership_refusals_total`
- `ownership_last_refusal`: `focus-mismatch`, `focus-inexact`,
  `config-mismatch`, `expired`, `replayed-epoch`, `busy`, `paused`,
  `output-disconnected`, `version`, `session`, `superseded`, `closed`,
  `grantor-unverifiable`
- `ownership_late_events_dropped_total`

IBus telemetry: the per-context owner (`quarantine`, `ibus`, `offering`,
`evdev`, `revoking`), the last refusal, and `handoff_blocked_reason`, one
of the reasons in "Recovery" (`waiting-for-release`,
`backend-unresponsive`, `permission-failure`, `session-unresolved`,
`focus-tracking-unavailable`, `grantor-unverifiable`) with how long it has
lasted.

None of these fields contain app IDs, window titles or text.

## Rollout

1. Land the simulator and both state machines, with the constant still
   `false`. Run the state machines in shadow mode: both sides log the
   decisions they would make, and IBus stays the only owner.
2. Add the evdev timestamp filtering. It is useful on its own: it bounds
   stale-queue replay after any stall.
3. Replace the constant with the negotiated protocol behind an explicit
   setting, `ibus_evdev_handoff = "experimental"` (default `off`). Setup
   enables the companion route only with this setting, and only on
   allowed trackers.
4. Promote per compositor only with e2e evidence (SUPPORT_MATRIX promotion
   policy).

## Open questions

0. **IBus event boundary (blocker).** See "IBus event boundary". If no
   sound boundary exists for a front end, the handoff stays unavailable
   there.

1. **TTL.** Is TTL = 1.5 s acceptable? A shorter TTL gives faster recovery
   but more renewal traffic. The renewal is one control-socket round trip
   every 500 ms while a scoped app has focus.
2. **What the evdev scope covers.** Should the lease cover only
   `terminal_apps`, or `raw_capture_apps` (browsers) too? Browsers often do
   give IBus surrounding text, and handing them to evdev loses
   sensitive-field awareness.
3. **When IBus offers.** Should it offer as soon as focus enters a scoped
   app, or only after it has observed that the context provides no
   surrounding text? The second shrinks the evdev window, but adds a
   decision point.
4. **The no-lease state.** Is it acceptable that the daemon in NoLease
   ignores *all* scoped apps? This is a behaviour change for users who run
   evdev terminal-only without IBus. They need a mode where the daemon is
   the sole route and the protocol is not used, detected by `source=evdev`
   with no IBus engine configured.
5. **Waiting for a live but silent daemon.** *(Answered in revision 8 by "Recovery": no automatic bound; an explicit recovery that proves the daemon exited.)* Revision 2 keeps IBus from
   matching while the evdev daemon is alive but has not released (G1 over
   G3). Is an indefinite wait acceptable, or should a long bound (for
   example 30 s) end it with the daemon forcibly stopped by the session
   manager first? Resuming without either would reopen the stalled-writer
   case.
