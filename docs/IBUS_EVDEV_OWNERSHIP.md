# IBus ↔ evdev expansion ownership (design draft)

Status: **draft for review.** Nothing here is implemented. Audit finding
WE-1209-01; it supersedes the deferred WX-010 readiness lease.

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
  within a fixed, short bound, with no user action.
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
| `session` | `XDG_SESSION_ID` plus the uid. The uid is also checked through `SO_PEERCRED` on the control socket, as today. |
| `ibus_instance` | Random 128-bit ID of this IBus engine process. |
| `daemon_instance` | The daemon's existing `daemon_instance_id`, learned from status. |
| `epoch` | `u64` counter, strictly increasing per `ibus_instance`. |
| `focus` | Tracker kind, exact window instance ID and normalized app ID (see below). |
| `config` | The keyed `config_fingerprint` plus the scope rule set that matched (terminal vs raw-capture app list). |
| `deadline_ns` | Absolute `CLOCK_MONOTONIC` time at which the lease ends. |

### Messages

These are new control-socket commands in the existing line format. The
socket already enforces same-uid peers.

- `ownership offer <lease>` (IBus → daemon). The reply is
  `granted epoch=N` or `refused reason=<code>`.
- `ownership renew epoch=N deadline_ns=T` (IBus → daemon). The reply is
  `renewed` or `refused reason=<code>`. Same lease, later deadline. Sent
  every TTL/3 while IBus still sees the same focus.
- `ownership revoke epoch=N` (IBus → daemon). The reply is
  `released epoch=N idle=true|false`. With `idle=true`, the daemon has
  stopped matching for this epoch and has no output transaction left from
  it.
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
TTL + RENEW ≈ 2 s (G3).

## State machines

### IBus engine (grantor), per focused input context

```
            focus in evdev scope, both trackers exact & equal,
            no IBus work in flight
   Owner ───────────────────────────────────────────► Offering
     ▲                                                   │ granted
     │ released idle=true                                ▼
     │ OR now ≥ deadline                              Yielded ──renew ok──► Yielded
     │                                                   │
     └──────────── Revoking ◄──── focus change, config ──┘
                                  change, renew refused,
                                  shutdown, IBus loses context
```

- **Owner:** IBus matches as it does today.
- **Offering:** IBus stops matching *before* sending the offer, and cancels
  pending async or command expansions (bumping the input generation). It
  also clears this context's matcher buffer and surrounding-text model, so
  no trigger can span the handoff. If the offer is refused, it times out,
  or the reply is unreadable, IBus waits until `deadline` (it cannot know
  whether the daemon accepted) and then returns to Owner.
- **Yielded:** IBus does not match. It renews while its own tracker still
  reports the leased focus.
- **Revoking:** IBus still does not match. It returns to Owner on
  `released idle=true` for this epoch, or once `now ≥ deadline`, whichever
  comes first. A failed revoke is never treated as released early.

When IBus re-enters Owner, it clears its buffer again, because keys typed
during the yield must not complete a trigger.

### evdev daemon (holder)

```
   NoLease ──valid offer──► Held ──own focus change / config reload /
      ▲                      │      pause / output disconnect /
      │                      │      now ≥ deadline − GUARD / revoke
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
  `now < deadline − GUARD`. A step that would cross the deadline is
  refused. If anything was already erased, the result is
  `UnknownPartialFailure`, which now offers manual recovery (PR #335).

### Validation of an offer (daemon side)

The daemon refuses with a reason code, and stays in NoLease, unless every
one of these holds:

- `v` is supported, and `session` and uid match.
- `daemon_instance` is its own (this rejects offers aimed at a daemon that
  has since restarted).
- `epoch` is greater than the last epoch seen from this `ibus_instance`
  (rejects replays).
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
  waiting until `deadline`. Because the output checkpoint stops at
  `deadline − GUARD`, nothing from that transaction can be emitted after
  IBus resumes.
- **Forms and quick insert** started from evdev bind to the lease epoch and
  are refused once it ends.

## Failure analysis

| Fault | Outcome |
|---|---|
| Offer lost, or the reply is lost | IBus waits until the deadline, then resumes. The daemon either never held the lease, or held it and stopped at `deadline − GUARD`. Never both. |
| Daemon crashes while holding | No output after the crash; IBus resumes at the deadline. |
| IBus crashes while yielded | No renewals arrive; the daemon stops at `deadline − GUARD`. Nobody matches until IBus restarts (it starts in Owner). |
| Daemon stalls past its deadline | Handled by timestamp filtering and per-check deadlines (above). |
| IBus stalls while yielded | No renewals; the daemon stops at its deadline. When IBus resumes, it acts on its own clock: it is already past the deadline, so it resumes ownership. |
| Trackers disagree during a focus change | The daemon drops the lease as soon as *its* focus changes. IBus revokes when *its* focus changes. While they disagree, nobody matches. |
| Configuration reloads in either process | The daemon drops the lease on reload. IBus revokes on a generation change and re-offers with the new fingerprint. |
| Daemon restarts | The new `daemon_instance` rejects old epochs. IBus learns the new ID from status before it offers again. |
| Clock namespace or offset | The `MAX_AHEAD` and past-deadline checks refuse every offer, and the handoff stays off. |

## Invariant check before implementation

Before writing production code, model both state machines and the channel
(loss, delay, reordering, crash, stall) in a small exhaustive simulator as
a unit test in `wayexpand-core`. The test asserts G1: no instant at which
both are matching. It should also assert G3: IBus is back to Owner within
TTL + RENEW of any fault. A TLA+ spec is optional; the simulator lives
with the code and runs in CI.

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
  - `kill -9` of the IBus engine while yielded: evdev stops by its
    deadline;
  - a config reload during a lease.
- Doctor and `why` report the ownership state and the last refusal reason.

## Diagnostics

Daemon status (additive):

- `ownership_state`: `none`, `held` or `unavailable`
- `ownership_epoch`
- `ownership_deadline_ms_remaining`
- `ownership_refusals_total`
- `ownership_last_refusal`: `focus-mismatch`, `focus-inexact`,
  `config-mismatch`, `expired`, `replayed-epoch`, `busy`, `paused`,
  `output-disconnected`, `version`, `session`
- `ownership_late_events_dropped_total`

IBus telemetry: the per-context owner (`ibus`, `offering`, `evdev`,
`revoking`), the last refusal, and `handoff_unavailable_reason` (for
example `tracker-not-exact`).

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
