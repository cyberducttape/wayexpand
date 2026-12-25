# WayExpand Compositor Certification Matrix

**WayExpand version scope:** 1.3.8 release line
**Matrix revision:** 2026-12-16.1
**Last Updated:** 2026-12-16
**Status:** No compositor route is production-certified

## Overview

This matrix records compatibility observations and certification evidence. A
manual test is not certification; the machine-readable artifact from
`wayexpand certify` is the single source of truth for production certification.
The latest isolated compositor results and remaining gaps are recorded in
[the 2026-12-16 audit](evidence/compositor-audit-2026-12-16.md).

> **Important:** A route is production-certified only when a reviewed machine-readable artifact has `certification_scope: production`, records real-session evidence, and the live daemon satisfies the required capability contract. Compatibility verification, manual observations, and protocol availability do not certify a production route.

Security-sensitive route claims have four separate meanings: **implemented by
WayExpand**, **advertised by the protocol**, **observed in the compositor
session**, and **certified on that compositor**. The generated tables below
keep those claims separate. An implemented content-purpose handler is not
evidence that a particular compositor delivered a reliable signal, and neither
is a certification claim.

## Quick Reference

This target summary is generated from the same machine-readable contract used
by the certification tools. Declared test paths are not per-session
availability claims, and no target is certified without reviewed evidence.

<!-- generated:desktop-certification-matrix:start -->
| Target | Desktop/session | Declared test paths | Window tracking | App filters | Sensitive fields observed | Production certification |
| --- | --- | --- | --- | --- | --- | --- |
| `kde` | KDE Plasma / KWin (wayland) | ibus, evdev+libei | KWin application tracker | Available in declared path | Not observed | **Not certified** |
| `gnome` | GNOME Shell / Mutter (wayland) | ibus, evdev+libei | WayExpand GNOME Shell extension (headless runtime gates: GNOME 46, 48, 50, 51) | Implemented; awaiting real-session evidence | Not observed | **Not certified** |
| `sway` | Sway / wlroots (wayland) | evdev+wlroots, input-method-v2 | Sway IPC window events (headless runtime gate: Sway e2e) | Implemented; awaiting real-session evidence | Not observed | **Not certified** |
| `hyprland` | Hyprland / wlroots (wayland) | evdev+wlroots, input-method-v2 | Hyprland IPC event socket (nested runtime gate: Hyprland e2e, developer-run) | Implemented; awaiting real-session evidence | Not observed | **Not certified** |
| `cosmic` | COSMIC / cosmic-comp (wayland) | input-method-v2 | COSMIC toplevel info over ext-foreign-toplevel-list (nested runtime gate: COSMIC e2e, developer-run) | Implemented; awaiting real-session evidence | Not observed | **Not certified** |
| `niri` | niri (wayland) | input-method-v2 | niri IPC event stream (nested runtime gate: niri e2e, developer-run) | Implemented; awaiting real-session evidence | Not observed | **Not certified** |
| `labwc` | labwc (wayland) | input-method-v2 | wlr-foreign-toplevel-management (nested runtime gate: labwc e2e, developer-run) | Implemented; awaiting real-session evidence | Not observed | **Not certified** |
| `wayfire` | Wayfire (wayland) | input-method-v2 | wlr-foreign-toplevel-management (nested runtime gate: Wayfire e2e, developer-run) | Implemented; awaiting real-session evidence | Not observed | **Not certified** |
<!-- generated:desktop-certification-matrix:end -->

## Release certification record — revision 2026-11-19.1

This is the published release-facing record for KDE, GNOME, Sway, and
Hyprland. Update the revision and retain its previous version in Git whenever
new desktop evidence is reviewed. A release candidate must link its exact
WayExpand commit and the raw machine-readable reports used for every result.
“Not tested” means no qualifying physical-session evidence is recorded; it
does not mean the route passed.

The release gate validates each production-required target against its linked
schema-5 report. It checks the declared backend and session, the complete
required scenario × layout × application matrix, client-version evidence,
live daemon probes, physical-session attestation, and observed sensitive-field
handling. It also requires the route catalog to declare the route supported,
atomic, verified, and certified for sensitive-field handling. Setting
`production_certification_required` alone cannot make a route pass. The
evidence file must remain inside the repository, identify a clean build of the
currently checked-out commit, and match the target contract.
Schema 5 requires a physical keyboard model, an explicit assertion that
physical input was observed, a reviewer's identity, and a reference to the
reviewed evidence. These are accountable human attestations; they do not
machine-prove hardware use. Headless Wayland session evidence is rejected.

| Desktop | Session evidence on record | Physical keyboard capture | Focused client and focus changes | Screen lock/unlock | Active layout changes | Suspend/resume | Portal revocation | Long-session soak | Release status |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| KDE Plasma / KWin | Live probe on Ubuntu 26.04.1 / Plasma 6.6.6 / KWin 6.6.7 and private headless smoke report for commit `45f430bb3c2e`; live probe found input-method-v2 unavailable, active route is evdev+libei | Not tested | Tracker identity and unload checks only; no physical typing or client focus-change matrix | Not tested | Headless `us,de` active-group limitation observed; physical switching not tested | Not tested | Not tested | No 72-hour desktop soak | **Not certified** |
| GNOME Shell / Mutter | No qualifying physical-session report recorded | Not tested | Not tested | Not tested | Not tested | Not tested | Not tested | No 72-hour desktop soak | **Not certified** |
| Sway / wlroots | Headless CI coverage only; no qualifying physical-session report recorded | Not tested | Headless coverage only; not physical-session evidence | Not tested | Not tested | Not tested | Not tested | No 72-hour desktop soak | **Not certified** |
| Hyprland / wlroots | No qualifying physical-session report recorded | Not tested | Not tested | Not tested | Not tested | Not tested | Not tested | No 72-hour desktop soak | **Not certified** |

CI unit, stress, packaging, and headless compositor results are published
separately from this record. They can find regressions and establish behavior
inside their test environment, but they do not populate physical-session
cells or certify a desktop route. A cell can be marked passed only from a
reviewed report tied to the exact WayExpand commit, compositor and version,
route, physical keyboard, focused client, and test date. Failures, unavailable
capabilities, and untested cases remain visible; they are not converted into
passes by a green CI run.

The [2026-11-21 live tracker check](evidence/kwin-tracker-live-2026-11-21.json)
passed two KWin window-tracker component tests on this KDE machine. It did not
exercise physical typing or application insertion and does not change the KDE
release status above.

The [2026-11-21 live capability probe](evidence/kde-live-capability-2026-11-21.json)
found no usable input-method-v2 interface. The active evdev+libei route reports
neither atomic replacement nor sensitive-field detection, so this session has
no production-eligible route. All 48 live certification scenarios remain
unrun.

### Narrow live KDE tracker observation — 2026-11-19

On Ubuntu 26.04.1 LTS with KDE Plasma 6.6.6, KWin 6.6.6, and a Wayland
session, the following live-session checks passed against source commit
`86883722`:

```sh
cargo test --locked -p wayexpand-backend-kwin-window \
  live_kwin_tracker_requires_trustworthy_application_identity -- --ignored
cargo test --locked -p wayexpand-backend-kwin-window \
  live_kwin_tracker_health_probe_detects_script_unload -- --ignored
```

The first check verified that KWin supplied a trustworthy identity for the
currently focused window. The second verified that the tracker detected the
test script being unloaded. Both tests briefly loaded a uniquely named KWin
script and removed it during the test. No physical keyboard input, trigger
capture, text insertion, application focus switching, layout switching,
suspend/resume, or long-session behavior was tested. This is useful live
tracker evidence only; it does not satisfy any production-certification gate
or establish that KDE text expansion works in a target application.

### GNOME IBus install and application coverage

GNOME Shell extension compatibility is also checked separately from desktop
route certification. The extension advertises only GNOME Shell 46, 48, 50, and 51,
the majors with version-pinned headless integration jobs. Each job checks the
actual Shell major and exercises IBus source registration and selection,
active-layout tracking, focus tracking, extension reload, and source persistence
across the test session restart. CI rejects metadata that advertises a Shell
major without a corresponding runtime job. These checks do not certify physical
keyboard delivery, text replacement, or a production GNOME route.

`tests/certification/gnome-ibus-matrix.json` defines the platform and client
coverage required before making GNOME IBus support claims. It explicitly
requires Fedora 45/GNOME 51 and Ubuntu 24.04/26.04, with separate GTK 3, GTK 4,
Qt, Firefox, Chromium, Electron, and terminal results for each declared
keyboard profile (`us`, `de`, `fr`, `altgr`, and active layout switching). Each
application/profile combination needs real replacement, physical input during
replacement, Unicode, password-field refusal, layout-switching, and
focus-change results; the interleaving check probes behavior but cannot prove
atomicity for IBus's separate delete-and-commit contract. Each platform also
needs source activation, multiple-layout switching, screen lock/unlock
recovery, logout/login persistence, Shell/extension restart, package upgrade,
and uninstall results. `scripts/check-gnome-acceptance-matrix.py` checks that the
plan retains every required cell and validates reviewed per-platform JSON
reports without accepting missing or unsupported cells as passes. Each
application result is a separate scenario × keyboard-profile cell and links to
reviewable evidence. Report validation rejects headless sessions and requires
a physical keyboard and reviewer identity. Every `real-trigger-replacement`
cell separately records whether WayExpand captured the trigger, removed the
original trigger, inserted the replacement occurrence count, and retained
focus in the intended field. A cell cannot pass unless those observations are
`true`, `true`, `1`, and `true`, respectively; `null` means the observation
could not be made and leaves the report incomplete. Compositor acceptance also
requires `picker-focus-return-and-clipboard-lifetime`: verify that direct mode
waits for the exact original window to regain focus, and that copy-only mode
keeps clipboard ownership while the user returns to the chosen field and
pastes. These picker checks need a live session; the private KWin driver marks
them unverified. CI runs the headless GNOME IBus
acceptance test on Ubuntu 24.04/GNOME 46, Debian 13/GNOME 48,
Ubuntu 26.04/GNOME 50, and Fedora 45/GNOME 51. GNOME 49 (Fedora 43, RHEL 10.2)
passes everything except the German and French layout cases, where its
RemoteDesktop virtual keyboard delivers US keysyms after a layout switch; it
is not declared compatible until layout tracking is confirmed on a real
GNOME 49 session. The headless test covers GTK 3 and GTK 4 text
replacement, Unicode, password-purpose pass-through, source switching between
US, German, and French layouts, and Shell restart/extension upgrade behavior.
It exercises Chromium's safe pass-through behavior. These hosted jobs validate
their stated headless scope only; they do not fill the real-session matrix.

The current application-by-layout physical-session results are published in
the [GNOME application compatibility table](GNOME_APPLICATION_COMPATIBILITY.md).
It is generated from reviewed per-platform reports; missing reports remain
`Not tested` and headless results are never promoted into those cells. After
reviewing a new report, refresh it with:

```sh
scripts/render-gnome-application-compatibility.py \
  --report REPORT.json \
  --output docs/GNOME_APPLICATION_COMPATIBILITY.md
```

Start a per-platform report while logged into the physical GNOME Wayland
session being evaluated. For example:

```sh
python3 scripts/new-gnome-acceptance-report.py \
  --platform ubuntu-24.04-gnome \
  --output evidence/ubuntu-24.04-gnome.json \
  --package-identity 'WayExpand <VERSION> release archive sha256:<CHECKSUM>' \
  --physical-keyboard 'lab keyboard asset KBD-014' \
  --reviewed-by 'Reviewer Name' \
  --confirm-physical-session
```

The command checks that the selected platform matches `/etc/os-release` and
that the session identifies as GNOME Wayland, detects or accepts the exact
Shell version and validates a pinned major, records the current commit only
when the checkout is clean, and creates the report without overwriting an
existing file. If the checkout is dirty, pass `--wayexpand-commit` with the
full commit used to build the tested package.
`--confirm-physical-session` is an operator attestation; the environment
cannot prove that a physical keyboard is connected. Override the commit or
Shell version when recording a separately built package with
`--wayexpand-commit` or `--gnome-shell-version`. The generated template starts
every application/layout/scenario and lifecycle result as `not-tested`. To
record results without editing JSON by hand, run:

```sh
python3 scripts/record-gnome-acceptance-results.py \
  --report evidence/ubuntu-24.04-gnome.json
```

The recorder walks each application/scenario/layout cell, then lifecycle
checks. Perform the displayed test in the named application first; record its
exact identity, version, input route, result, and evidence reference. For each
real trigger replacement, it also asks for the four direct observations.
Progress is saved after every cell, and rerunning resumes at the next
`not-tested` result. `q` exits safely. Run the printed
`scripts/check-gnome-acceptance-matrix.py --report …` command when finished.
The recorder does not observe the tests itself; creating or filling the report
is not a certification result until its evidence has been reviewed.

The existing
`test-gnome-e2e.sh` now runs GNOME Shell with its session-managed IBus daemon. It
checks component discovery, GNOME source registration, Shell activation, an
already-active WayExpand engine, a controlled IBus input-context replacement,
and window tracking. Its GTK 3 `Gtk.Entry` and GTK 4 `Gtk.TextView` check exact
trigger replacement and Unicode output; password-purpose `Gtk.Entry` fields
must preserve the trigger. The test verifies a live switch to German and
French keyboard sources and checks expansion after returning to WayExpand. It also opens
the field as a native Wayland client with `GTK_IM_MODULE=ibus`, activates the
window through Mutter, and types fixed ASCII test input through Mutter's
private RemoteDesktop D-Bus keyboard interface. The simple-input baseline uses
the same native Wayland path, independently of IBus. The interface is
version-specific and used only by the isolated acceptance fixture; it is not a
WayExpand production backend. This remains headless compositor-path evidence,
not physical-keyboard certification. The test verifies the resulting widget
text. Its RemoteDesktop helper injects keysyms, so the German/French cases
verify expansion after input-source changes; they do not certify physical
key-to-character mapping for those layouts.
The Qt 6 `QLineEdit` fixture uses the IBus XIM bridge and verifies exact
trigger/Unicode pass-through plus password-field preservation; it does not
claim Qt replacement support without a verified surrounding-text contract.
An xterm fixture reads test bytes in raw mode, verifies trigger and Unicode
pass-through, and exits without submitting a command. These XIM checks are
limited to the hosted XWayland session and do not certify native Wayland
terminal clients or physical keyboards. The xterm baseline separately checks
XTEST delivery in an XWayland client.
The same test opens an isolated Google Chrome profile on a local page, focuses
its textarea through Mutter, types the same harmless trigger through XTEST, and
checks the textarea value using Chrome DevTools. The tested Chrome XWayland/IBus
path did not advertise surrounding-text support: the acceptance test verifies
that WayExpand refuses the replacement and leaves the trigger intact. This is
browser fail-safe evidence, not successful browser replacement and not Firefox,
native Wayland keyboard delivery, or physical keyboard input. Do not advertise
Chrome IBus replacement as supported until the browser exposes a verified text
replacement contract or a separately certified integration is available.
The GTK portion exercises GTK's actual IBus module and target widget; the
custom protocol client separately checks trigger deletion and replacement
commit. The test checks password-field refusal and content-free telemetry, then
simulates an extension upgrade with an old Shell instance and a Shell restart.
The GTK fixture exercises Mutter's native Wayland keyboard path with synthetic
test input; it does not certify physical keyboard delivery. XTEST checks are
limited to the listed XWayland fixtures.
`test-ibus-e2e.sh` additionally exercises IBus engine focus, content-type and
telemetry cases. These headless tests do not prove physical keyboard routing,
compositor-delivered key events, persistence across an actual user logout, or
replacement in every GTK/Qt/browser/terminal application.
They must not be counted as physical-session passes in the platform matrix
below.

| Platform/session | GTK 3 | GTK 4 | Qt | Firefox | Chromium | Electron | Terminal | Unicode / layouts / password | Restart / upgrade / uninstall | Status |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Fedora 45 / GNOME 51 | Not tested | Not tested | Not tested | Not tested | Not tested | Not tested | Not tested | Not tested | Not tested | **Not certified** |
| Ubuntu 24.04 LTS GNOME | Not tested | Not tested | Not tested | Not tested | Not tested | Not tested | Not tested | Not tested | Not tested | **Not certified** |
| Ubuntu 26.04 LTS GNOME | Not tested | Not tested | Not tested | Not tested | Not tested | Not tested | Not tested | Not tested | Not tested | **Not certified** |

Report each application separately for both the US and German keyboard
layouts. An application cell must record the four observed results as `trigger
captured / original trigger removed / replacement appeared exactly once /
intended field retained focus`, using `pass`, `fail`, or `not tested` for each
result. For example, `pass / pass / fail / pass` means the trigger was
captured and removed, but the replacement did not appear exactly once. Keep
the exact desktop, application, and version in the physical-session report.
Do not infer a result for Chromium from Firefox, or for one toolkit from
another.

Each cell requires a separate result. Lifecycle coverage includes clean-user
installation, component registration, GNOME source activation, a real trigger
replacement, switching away and back, logout/login persistence, upgrade, and
uninstall while preserving the user's original desktop settings. Reports must
identify exact OS, package, GNOME Shell and application versions. Physical
desktop evidence remains required for production certification.

Automatic replacement must remain unavailable on a route until its reviewed
production report demonstrates the required target-integrity and sensitive-
field contracts. A route without those guarantees stays experimental or
refuses automatic replacement, regardless of its CI status.

The route contract separates capability availability from real-session
verification. A production route must have destination identity available and
verified, atomic replacement, observable and verified physical-input
interruption, certified sensitive-field handling, and a known recovery
outcome. A backend acknowledgement is not a known application recovery
outcome; the application must report whether the transaction was applied or
rejected. Accordingly, a production route's `application_result` must be
`observable` and `recovery_outcome_known` must be true; a successful protocol
write alone does not satisfy either requirement. `wayexpand backend list` and
`wayexpand doctor --json` report the unsatisfied integrity requirements for
each route so a missing guarantee has a concrete explanation.

<!-- generated:route-contract:start -->
| Route | Capture | Injection | Trigger precondition | Output transaction | Application result | Destination identity (available / verified) | Physical-input interruption (observable / verified) | Recovery outcome known | Focus tracking | Sensitive fields (implementation) | Protocol signal | Compositor observation | Certification | Atomic replacement | App identity | Status |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `ibus` (IBus) | ibus | ibus | surrounding_text_matches_trigger | separate_delete_and_commit | unobservable | no / not verified | no / not verified | no | unavailable | implemented | IBus content purpose | session-dependent | not certified | no | none | experimental |
| `kde-evdev-libei` (Maximum compatibility) | evdev | libei | focus_checked_with_compatibility_consent | separate_delete_and_key_events | unobservable | yes / not verified | yes / not verified | no | available | not implemented | none | unavailable | not certified | no | kwin | experimental |
| `sway-evdev-wlroots` (Evdev + wlroots) | evdev | wlroots-virtual-keyboard | focus_checked_with_compatibility_consent | separate_delete_and_key_events | unobservable | yes / not verified | yes / not verified | no | available | not implemented | none | unavailable | not certified | no | sway-ipc, hyprland-ipc | experimental |
| `input-method-v2` (Input Method v2) | input-method-v2 | input-method-v2 | surrounding_text_matches_trigger | atomic_protocol_batch | unobservable | yes / not verified | no / not verified | no | unavailable | implemented | input-method-v2 content purpose | compositor-dependent | not certified | yes | none | experimental |
| `evdev-uinput` (Evdev + uinput) | evdev | uinput | focus_checked_with_compatibility_consent | separate_delete_and_key_events | unobservable | yes / not verified | yes / not verified | no | available | not implemented | none | unavailable | not certified | no | desktop-window-tracker | experimental |
| `x11-evdev-xtest` (Evdev + XTest) | evdev | xtest | focus_checked_with_compatibility_consent | separate_delete_and_key_events | unobservable | yes / not verified | yes / not verified | no | available | not implemented | none | unavailable | not certified | no | x11-ewmh | experimental |
<!-- generated:route-contract:end -->

### Output prevention and recovery

These route properties answer different questions. Focus tracking reports the
target WayExpand currently observes; it does not bind a later synthetic key
event to that application. `atomic_replace` describes whether trigger removal
and replacement are one protocol operation. `application_result` describes
whether WayExpand can know what the client finally applied; it is currently
`unobservable` on every route.

For a split delete-and-output transaction, cancellation and physical-input
monitoring can stop later output after WayExpand observes an invalidation. They
cannot recall keys already delivered to an application. The daemon records an
uncertain or partial outcome, quarantines it, and never replays it; this is
containment, not repair or proof that the field is intact. A route is not
production-ready based on focus tracking or successful cancellation alone.
Its required destination identity, atomicity, interruption observability,
sensitive-field behavior, and recovery outcome must each be demonstrated on
the actual compositor and target applications. Missing evidence remains
unverified in the matrices below.

## Current evidence

The latest exact-head structured smoke report is
[`doctor-certify-8f6ab7cb0745.json`](evidence/doctor-certify-8f6ab7cb0745.json),
bound to clean commit `8f6ab7cb0745` on private KWin 6.6.6. It records thirteen
checks passed, five not tested, and latency measured. The route used stdin-
simulated capture and libei keysym fallback; physical capture, overlap and
hotplug during output, Unicode insertion, and suspend/resume remain untested.
Twenty injector samples per size measured p95 12.865 ms (small), 779.381 ms
(medium), and 3.130 s (large). This remains partial compatibility evidence,
not route certification.

The latest focused private KWin real-client run is preserved in
[`kwin-certification-8f6ab7cb0745.txt`](evidence/kwin-certification-8f6ab7cb0745.txt).
It tested clean commit `8f6ab7cb0745` on private headless KWin 6.6.6 with the
`us` layout across GTK TextView, Qt PlainTextEdit, Konsole, a synthetic password
field, Gedit, and Kate. Sixty-six cases passed and six combining-mark cases
were explicitly unverified; no cases failed. The run exercised output, focus
filtering, focus changes, target closure, reload, and daemon restart. Capture
was simulated over stdin. The synthetic password-field client does not prove
sensitive-field detection, and physical capture, input overlap, keyboard
hotplug, other layouts, suspend/resume, and long-running stability remain
untested. This evidence does not certify a production route.

The latest exact-head structured smoke report is
[`doctor-certify-e54af849.json`](evidence/doctor-certify-e54af849.json), bound
to clean commit `e54af8492ef4` on private KWin 6.6.6. Output, focus,
configuration reload, restart, unsupported-Unicode refusal, and the default
keystroke-route refusal passed. Twenty libei keysym-fallback injector samples
per size measured p95 12.715 ms (small), 780.415 ms (medium), and 3.126 s
(large). Capture was stdin-simulated; physical capture, overlap and hotplug
during output, Unicode insertion, password fields, and suspend/resume remain
untested. The report is partial compatibility evidence and does not certify a
route.

The latest focused private KWin real-client run is preserved in
[`kwin-real-client-fc063a4054ab.summary.json`](evidence/kwin-real-client-fc063a4054ab.summary.json)
with its raw store at
[`kwin-real-client-fc063a4054ab.txt`](evidence/kwin-real-client-fc063a4054ab.txt).
On clean source commit `fc063a4054aba7069474cc1237fdc93ea767eae1`, all 35
selected cells passed across GTK TextView, Qt PlainTextEdit, Konsole, Gedit,
and Kate: rapid multiline output, cross-window focus filtering, focus change
during a pending command, target closure, config reload, daemon restart, and
refusal of unsupported Unicode output before deleting its trigger. The run
used private headless KWin 6.6.6, kernel `7.0.0-38-generic`, the `us` layout,
stdin-simulated capture, and the production libei keysym fallback for output.
It does not test physical-input interleaving, password fields, non-US or
changing layouts, suspend/resume, or end-to-end capture-to-paint latency. The
result is partial compatibility evidence; it does not certify any route.

The latest full private KWin output/focus suite is the
[captured report](evidence/kwin-e2e-4663ff4d4bcc.txt), run on clean source
commit `4663ff4d4bcc` with kernel `7.0.0-38-generic` against KWin 6.6.6. All 15
scenarios passed, including trigger replacement, focus tracking/cancellation,
reload/restart, default refusal without compatibility consent, and 20 injector
latency samples per size. Capture was stdin-simulated; this is current-source
compatibility evidence and does not certify physical capture, passwords,
overlapping input, suspend/resume, or long-term stability. The prior report for
`5e0a434d2f10` remains in Git history.

The latest structured `doctor --certify --json` report is
[`doctor-certify-4663ff4d4bcc.json`](evidence/doctor-certify-4663ff4d4bcc.json),
bound to clean source commit `4663ff4d4bcc` and kernel `7.0.0-38-generic`.
Insertion, focus switching/cancellation, target closure, command completion,
reload, restart, and default refusal passed. The libei keysym fallback measured
20 samples per size: p95 was 12.625 ms (small), 778.493 ms (medium), and
3.126 s (large). The report marks Unicode insertion, physical keyboard capture,
overlapping input, suspend/resume, and password-field behavior not tested and
sets `certified: false`. This is partial compatibility evidence, not
production certification. The previous structured report remains in Git
history.
The latest clean-source concurrent-input failure is preserved separately in
the [negative overlap report](evidence/kwin-overlap-reproduction-ad8f169c4402.json).
It reproduces the prior corruption on commit `ad8f169c4402`, but uses simulated
stdin capture and therefore does not test the evdev interruption monitor.

The current dirty-tree overlap reproduction is also preserved in
[`kwin-overlap-reproduction-9da90fb3.json`](evidence/kwin-overlap-reproduction-9da90fb3.json).
On headless KWin 6.6.6 with stdin-simulated capture and the libei keysym
fallback, entering a second trigger during a 128-unit non-atomic replacement
left partial/corrupted text: only 26 insertion units were acknowledged and
five trigger units had been erased. The application result remained unknown;
the daemon reported one partial and uncertain output. This reproduces a
current-source integrity failure, but the working tree was dirty and no
physical keyboard was used, so it is not production certification evidence.
It must nevertheless remain a release blocker: outcome reporting cannot
restore text already delivered or prove what the application displayed.
The generated tables above are authoritative: every listed desktop and route
remains uncertified.
Historical manual observations below do not establish current compatibility. See
[CERTIFICATION.md](CERTIFICATION.md) for the evidence format and
[SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) for current route limitations.

## Historical manual observations (not certification evidence)

The following notes are retained only as historical context. They are not a
current support claim and must not be used to infer password-field protection.

**Test Date:** 2026-09-26  
**Configuration:**
- Desktop: KDE Plasma 6.6.x
- WayExpand: 1.2.0
- Capture: evdev (active-seat logind/uaccess ACL)
- Injection: libei
- Window Tracking: KWin D-Bus

**Test Results:**

| Test # | Scenario | Result | Notes |
|--------|----------|--------|-------|
| 1 | Basic expansion (`;hello` → "Hello World") | ✅ PASS | Clean insertion, no artifacts |
| 2 | Fast overlapping keys | ✅ PASS | Deduplication working correctly |
| 3 | Held key (prevent repeat expansion) | ✅ PASS | Single expansion despite held trigger |
| 4 | Password field protection | ⚠️ NOT AVAILABLE | Evdev has no password-field signal; expansions fire in all fields |
| 5 | Window-specific filtering (app_filter) | ✅ PASS | Trigger scoped correctly to Konsole |
| 6 | Multi-line replacement with newlines | ✅ PASS | All lines inserted, formatting preserved |
| 7 | Undo (Ctrl+Z) | ✅ PASS | Original trigger text restored |
| 8 | Clipboard interaction | ✅ PASS | Expansion content copyable to other apps |

**Known Limitations:**
- **Evdev capture cannot detect password fields.** Expansions fire in all input fields including passwords. Compositors using input-method-v2 for capture can provide sensitive-field signals; see [BACKENDS_SENSITIVE_FIELDS.md](BACKENDS_SENSITIVE_FIELDS.md).
- KWin D-Bus window tracking occasionally has ~100ms latency on window focus changes
- Input method selection can be finicky (workaround: use IBus explicitly)
- Evdev should use active-seat logind/uaccess ACLs; input-group membership is
  the broader legacy fallback.

**Recommendation:** Heavily manually tested, but not certified for production.
Evdev cannot provide password-field awareness; automated certification remains
pending. Users handling sensitive fields should prefer a backend with an
authoritative sensitive-field signal where available.

### GNOME / Mutter — input-method-v2 unavailable

Older WayExpand notes described GNOME as an input-method-v2 target. That
description was incorrect: the compositor does not currently advertise
`zwp_input_method_manager_v2` in the [protocol support matrix](https://wayland.app/protocols/input-method-unstable-v2), and WayExpand's live probe therefore cannot select this route. Do not use the historical GNOME 47.x setup or claims of permission-free capture as current instructions.

WayExpand's IBus engine is a separate route. It can use IBus content-purpose
signals when available and verifies surrounding text before replacement, but
replacement is non-atomic, client behavior varies, and no GNOME route is
production-certified. Without a window tracker, `app_filter`-scoped
expansions fail closed. See the generated route table and
[SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) for current status.

### ⚠️ Sway / wlroots — EXPERIMENTAL; no certified version range

The headless Sway CI job exercises wlroots virtual-keyboard output, IPC focus
tracking (including keyboard-interactive layer surfaces), and the
input-method-v2 path. This is automated runtime evidence, not physical-session
certification. The CI-installed Sway version is recorded in its job artifacts;
the project does not currently declare a supported Sway version range.

**Route limitations:**
- Sway's `GET_INPUTS` response exposes layout names and the active index but
  not the effective XKB rules, model, variant, and options. Evdev matching on
  Sway uses the compiled keymap the compositor sends over `wl_keyboard`,
  matched to each physical keyboard by layout names (see `BACKENDS.md`). This
  is unit-tested only; no headless gate drives physical evdev capture on Sway.
- input-method-v2 availability depends on the compositor build and the seat;
  probe the live route instead of assuming it is present.
- The evdev + wlroots virtual-keyboard compatibility route is non-atomic and
  does not provide sensitive-field detection. It remains an explicit,
  best-effort route, not an equivalent substitute for input-method-v2.
- `app_filter` requires `SWAYSOCK` in the WayExpand service environment and
  fails closed when the tracker cannot establish a focused normal window.
- No physical keyboard, application matrix, lock/unlock, hotplug, or
  multi-seat session has been certified.

### ⚠️ Hyprland / wlroots — EXPERIMENTAL; no certified version range

The developer-run nested E2E scenario has passed on Hyprland 0.53.3. It
exercises the production IPC focus tracker, application filtering, layer
surface focus handling, and input-method-v2 with virtual-keyboard pass-through.
It uses simulated capture input and does not certify physical keyboards or a
real multi-seat desktop session. Hyprland has no headless CI job.

Focused-window tracking reads Hyprland's event socket
(`$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket2.sock`) and
resolves focus through `j/activewindow`, with periodic reconciliation. When
the Lua REPL layer API is available, keyboard-interactive layers suppress
normal-window identity. In legacy configurations, the tracker conservatively
uses the initial `j/layers` snapshot and subsequent `openlayer`/`closelayer`
events; it does not trust a stale layer snapshot to restore identity. Hyprland
IPC still cannot prove which surface receives keyboard input, so app identity
is best-effort, not a verified insertion destination.

**Route limitations:**
- input-method-v2 availability depends on the compositor build and selected
  seat; probe the live route instead of assuming it is present.
- Hyprland evdev matching requires a complete compositor-reported keymap for
  the captured keyboard. Missing or ambiguous per-device information disables
  layout-dependent matching.
- The evdev + wlroots virtual-keyboard compatibility route is non-atomic and
  does not provide sensitive-field detection. It remains an explicit,
  best-effort route.
- `app_filter` requires `HYPRLAND_INSTANCE_SIGNATURE` in the WayExpand service
  environment and fails closed when focus cannot be established.
- No physical keyboard, application matrix, lock/unlock, hotplug, or
  multi-seat session has been certified.

### ⚠️ COSMIC / cosmic-comp — EXPERIMENTAL; no certified version range

The developer-run nested E2E scenario (`scripts/test-cosmic-e2e.sh`) has
passed on cosmic-comp built from commit c911861: the 4 input-method-v2
scenarios (expansion, key pass-through, password and PIN refusal) on
2026-12-04, and the 15 simulated-capture scenarios with wlroots
virtual-keyboard output on 2026-12-05, after app identity was withheld
(`app-filter-withheld-identity` replaces `app-filter-follows-focus`). It uses simulated keyboards and does not certify physical
keyboards, real applications or a full COSMIC session. COSMIC has no CI job.

On 2026-12-16, the Fedora 44 nested run exposed a test startup race: the
focus tracker could send its first window update after synthetic typing had
begun, resetting a trigger across Backspace. The harness now waits for the
focused-window update before typing. This is a test of the nested session,
not physical keyboard certification.

On 2026-12-18, cosmic-comp 1.12.0 (Fedora 44) nested in a private headless
Weston (`E2E_HEADLESS=1`) passed the 15 input-method-v2 scenarios. Since
keystroke output is blocked on COSMIC (below), the simulated-capture run now
checks only that a typed trigger is refused and left untouched; it passed.

Focused-window tracking binds `ext_foreign_toplevel_list_v1` for app IDs,
titles and stable identifiers, and `zcosmic_toplevel_info_v1` (version 2 or
later) for each window's state. These protocols do not identify the surface
currently receiving keyboard input. WayExpand now withholds the application
ID and title on COSMIC, so `app_filter`-scoped snippets fail closed; only the
window's opaque identifier is kept, to detect focus changes during output. This prevents
the active window beneath a launcher, app library or applet popup from
authorizing a match. It also means app-scoped snippets are unavailable on
COSMIC until the compositor provides stronger focused-surface evidence.

**Route limitations:**
- cosmic-comp keeps a window `activated` while a layer surface (launcher,
  app library, applet popup) holds keyboard focus, and offers ordinary
  clients no way to observe that focus. WayExpand conservatively refuses
  app-filtered snippets on COSMIC; unscoped snippets are not protected by
  application identity. The nested `layer-shell-focus-identity` scenario
  remains unavailable because the compositor does not expose that signal.
- input-method-v2 key pass-through uses the input method's own virtual
  keyboard, which cosmic-comp exempts from the grab. COSMIC's EIS server is
  reserved for its portal and on-screen keyboard.
- No raw evdev route: WayExpand has no COSMIC keyboard layout source.
- No physical keyboard, application matrix, lock/unlock, hotplug, or
  multi-seat session has been certified.

### ⚠️ niri — EXPERIMENTAL; no certified version range

The developer-run nested E2E scenario (`scripts/test-niri-e2e.sh`) has
passed on niri 26.04 (commit 531038d, built without default features): the
16 simulated-capture scenarios with wlroots virtual-keyboard output,
including layer-surface focus handling, and the 5 input-method-v2 scenarios
(expansion, key pass-through, password and PIN refusal, layer focus). It
uses simulated keyboards and does not certify physical keyboards, real
applications or a full niri session. niri has no CI job.

Focused-window tracking reads niri's JSON event stream on `$NIRI_SOCKET`.
niri reports no focused window while a layer-shell surface has keyboard
focus; the tracker also reports none while the overview is open, since keys
go to the overview. The check just before non-atomic output reads a fresh
event-stream snapshot containing both window and overview state. It refuses
an incomplete or ambiguous snapshot.

A nested run with Fedora 44's released niri 26.04 on 2026-12-16 first failed
every capture scenario: the input method held its keyboard grab, but the
test virtual keyboard's keys reached the client directly. The cause is the
test keyboard, not capture. niri 26.04 pins a smithay from before its
virtual-keyboard rework (2026-10-07, smithay commit 7454d68a), which writes
a virtual keyboard's keys straight to the focused client, past any grab; the
source build that passed pins a later smithay. With keys typed into a
headless Sway hosting niri (`E2E_HEADLESS=1`), so that niri receives them as
hardware input, released niri 26.04 passed all 16 input-method scenarios and
all 20 output scenarios the same day. Keys from other *virtual* keyboards
(on-screen keyboards, remote-desktop tools) still cannot trigger expansions
on niri 26.04. Capture with the German and French layouts (moved and AltGr
keys in triggers, dead-key text) and across a live us-to-de switch passed in
the same harness. Triggers containing a dead-key character (`;rêve`) match
there and in headless Sway 1.11 and labwc 0.9.6. A physical keyboard has not
been tested.

**Route limitations:**
- `app_filter` requires `NIRI_SOCKET` in the WayExpand service environment
  (`niri-session` exports it) and fails closed when focus cannot be
  established.
- The raw evdev fallback's layout source (niri IPC layout names and index
  plus the compositor's `wl_keyboard` keymap) is unit-tested only.
- No physical keyboard, application matrix, lock/unlock, hotplug, or
  multi-seat session has been certified.

### ⚠️ labwc — EXPERIMENTAL; no certified version range

The developer-run nested E2E scenario (`scripts/test-labwc-e2e.sh`) has
passed on labwc 0.9.3 (wlroots 0.19, Ubuntu package): the 15
simulated-capture scenarios with wlroots virtual-keyboard output and the 4
input-method-v2 scenarios (expansion, key pass-through, password and PIN
refusal). It uses simulated keyboards and does not certify physical
keyboards, real applications or a full labwc session. labwc has no CI job.

Focused-window tracking reads `wlr-foreign-toplevel-management`. Instance
IDs are numbered per process, so there is no fresh-connection check just
before non-atomic output; focus changes arrive through the event stream.

**Route limitations:**
- labwc keeps the window under a keyboard-interactive layer surface
  (launcher, panel menu) activated, and no client protocol reports the real
  keyboard focus, so `app_filter` cannot fail closed while one has focus.
  The `layer-shell-focus-identity` scenario fails on labwc and is not run.
- No raw evdev route: WayExpand has no labwc keyboard layout source.
- No physical keyboard, application matrix, lock/unlock, hotplug, or
  multi-seat session has been certified.

### ⚠️ Wayfire — EXPERIMENTAL; no certified version range

The developer-run nested E2E scenario (`scripts/test-wayfire-e2e.sh`) has
passed on Wayfire 0.10.0 (wlroots 0.19, Ubuntu package) with
`enable_input_method_v2 = true` and `keep_last_toplevel_activated = false`:
the 16 simulated-capture scenarios with wlroots virtual-keyboard output,
including layer-surface focus handling, and the 5 input-method-v2
scenarios (expansion, key pass-through, password and PIN refusal, layer
focus). With Wayfire's default `keep_last_toplevel_activated = true`,
`layer-shell-focus-identity` fails, as expected. On 2026-12-18 the headless
mode (`E2E_HEADLESS=1`) passed on Wayfire 0.10.1 (wlroots 0.19.2, Fedora 44):
the 20 simulated-capture scenarios and the 16 input-method-v2 scenarios. It uses simulated keyboards
and does not certify physical keyboards, real applications or a full
Wayfire session. Wayfire has no CI job.

Focused-window tracking reads `wlr-foreign-toplevel-management`, as on
labwc, with the same per-process instance IDs and no fresh-connection check
before non-atomic output.

**Route limitations:**
- input-method-v2 is off in Wayfire by default (`WX-WAYFIRE-IM-001`).
- With `keep_last_toplevel_activated` on (the default), `app_filter` cannot
  fail closed while a launcher has keyboard focus (`WX-WAYFIRE-FOCUS-001`).
- No raw evdev route: WayExpand has no Wayfire keyboard layout source.
- No physical keyboard, application matrix, lock/unlock, hotplug, or
  multi-seat session has been certified.

### ❌ Mir (miracle-wm) — no capture route

Mir's `zwp_input_method_keyboard_grab_v2` is an input event filter that
consumes every key event, including events from virtual keyboards, and Mir
offers no EIS server, so an input method there has no key pass-through. In
a nested Mir 2.25 (`miral-shell`) with input-method-v2 enabled, running
WayExpand's input method with own-virtual-keyboard pass-through (what
setup chose before Mir was detected, because miracle-wm exports
`SWAYSOCK`) left the focused application receiving no keys at all. With Mir
detected, the daemon refuses the input-method route for lack of libei
pass-through and never takes the grab. Raw evdev capture has no layout
source on Mir (miracle-wm's IPC has no `get_inputs`), and no window tracker
is selected.

### 🔬 X11 - EXPERIMENTAL (not a certification target)

An X11 session (`DISPLAY` set, no Wayland display, `XDG_SESSION_TYPE` not
`wayland`) is detected before any desktop name, so an X11 GNOME or Plasma
session never selects that desktop's Wayland routes. Two routes exist:

- **IBus** (recommended): the IBus engine, with focus from the X11 EWMH
  tracker. Not yet exercised against a real X11 session.
- **evdev + XTest** (`x11-evdev-xtest`): raw evdev capture and XTEST output,
  behind the same compatibility consent as the other raw-capture routes.

Window identity comes from `_NET_ACTIVE_WINDOW`, read as the window's
`_GTK_APPLICATION_ID`, then `_KDE_NET_WM_DESKTOP_FILE`, then the `WM_CLASS`
class. The tracker needs a window manager that lists `_NET_ACTIVE_WINDOW` in
`_NET_SUPPORTED`; without one it does not connect and app-filtered snippets
fail closed. The keyboard layout comes from `_XKB_RULES_NAMES` and the XKB
group, and is used only when the compiled keymap agrees with the server's
core key mapping; otherwise XTest output refuses.

**Evidence:** `scripts/test-x11-e2e.sh` (CI's `x11-e2e`) runs 13 of the
shared scenarios in a private Xvfb with a stand-in window manager: XTEST
output, EWMH focus and the X11 layout source are production code; capture is
simulated on stdin. No physical X11 session has been tested.

**Limitations:**
- X11 does not isolate clients: any X client can read keys and inject them,
  so the route offers none of the protections a Wayland input method has.
- `{clipboard}` reads the X11 `CLIPBOARD` selection as `UTF8_STRING`
  (including ICCCM `INCR` transfers); an empty clipboard, a refused
  conversion, invalid UTF-8 or a timeout fails closed. Tested headlessly in
  Xvfb only.
- XTest output is not atomic (`best_effort` replacement). Characters missing
  from the layout are typed through spare keycodes, which other X clients
  briefly see in the key mapping. WayExpand verifies spare mappings under a
  short server grab before each remap and restores them only while it still
  owns the mapping. Another client remapping a spare between that remap and
  the key's delivery can still change the typed symbol. A forced kill can
  bypass cleanup until the X server resets.
- X11 is outside the Wayland certification contract in
  `compositor-matrix.json` and is not a certification target.

## Testing Procedures

### Production certification gate: no eligible compositor route

There is currently no compositor/backend pair in the declared support matrix
that meets the production certification contract. KWin and Mutter do not
advertise `zwp_input_method_manager_v2`; the input-method-v2 implementation is
therefore not a valid KDE or GNOME target. The live KWin probe in the current
session also reported the manager unavailable after selecting the Plasma
virtual keyboard. The remaining declared capture routes are IBus or evdev and
do not meet the current production contract.

The release certification workflow fails before runner discovery while this
set is empty. Compatibility jobs and headless smoke reports cannot satisfy
this release gate. When a compatible compositor/backend is demonstrated in a
real session, add it to this matrix only after its protocol availability,
sensitive-field behavior, atomic replacement, key pass-through, Unicode, and
focus behavior are verified; then restore a required target and its driver.

Focus changes and partial output are security-sensitive acceptance gates, not
ordinary smoke-test cases. The evidence must show that a trigger detected in
window A cannot erase or insert into window B after focus changes, and that a
failed or interrupted non-atomic transaction retires the output route without
replaying ambiguous keystrokes. Include the daemon status counters and journal
events for output uncertainty, reconnect, and worker retirement with each
compositor report. Desktop-independent unit tests cover recovery mechanics;
they do not substitute for this real-session evidence.

## Adding Your Testing Results

To report testing results for other compositors:

1. **Open a GitHub issue** with title: `Certification Test Results: [Compositor] [Version]`
2. **Include:**
   - Exact desktop/version
   - Configuration (capture, injection, window tracking)
   - Test date
   - Results for each test (PASS/FAIL)
   - Any discovered limitations
   - Environment details (hardware, other installed software)

3. **Example:**
   ```
   **Desktop:** Sway 0.20.0
   **Date:** 2026-10-05
   **Configuration:** evdev + libei
   **Results:**
   - Test 1 (Basic): PASS
   - Test 2 (Fast keys): FAIL - occasional duplication
   - Test 3 (Held key): PASS
   ...
   **Notes:** Duplication happens ~5% of the time with fast typing
   ```

## Certification Roadmap

The active release gate is defined in [CERTIFICATION.md](CERTIFICATION.md) and
`tests/certification/compositor-matrix.json`. No desktop has reviewed evidence
yet. Promote a route only after its required real-session scenario, layout, and
client cells pass and reviewers approve the resulting artifact.

## Important Notes

### What "Certified" Does NOT Mean
- ❌ Bug-free (no software is perfect)
- ❌ Every edge case tested (we test common scenarios)
- ❌ Performance guaranteed (latency depends on system)
- ❌ Supported forever (newer versions may have issues)

### What "Certified" DOES Mean
- Reviewed real-session evidence exists for every required matrix cell.
- The live route reports every mandatory safety and injection capability.
- The evidence identifies the compositor version, route, layouts, clients, and observed results.

### Version-Specific Support

Use the generated Quick Reference table above for current desktop and route
status. This document does not maintain separate version-specific support
claims.

## Enterprise Deployment

The organization policy file controls enforcement; it does not select the
capture, injection, or window-tracking route. Those are runtime/backend
selection concerns and must be verified separately with the certification
artifact. The following is an executable policy example:

<!-- executable-toml: config -->
```toml
[organization]
safe_mode = true
require_atomic_replace = true
allowed_backends = ["libei"]
audit_prefix = "wayexpand-enterprise"
```

`allowed_backends = ["libei"]` permits only the libei injector once the
selected input source has passed its runtime checks. It does not certify KDE,
KWin tracking, password-field handling, or any client/toolkit; those claims
require a checked-in evidence artifact.

### Text-only fallback policy

If the deployment intentionally permits the input-method-v2 text-only route,
use a separate policy such as:

<!-- executable-toml: config -->
```toml
[organization]
safe_mode = true
allowed_backends = ["input-method-v2"]
require_sensitive_focus = true
audit_prefix = "wayexpand-text-only"
```

This policy still does not make the route certified. Active IME/preedit
composition remains outside the certification scope.

## Getting Help

- **KDE Plasma:** See [docs/SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) for KDE-specific setup
- **GNOME:** See [docs/SUPPORT_MATRIX.md](SUPPORT_MATRIX.md); input-method-v2 is implemented but unavailable in the currently tested Mutter protocol set
- **Sway/Hyprland:** See [docs/BACKENDS.md](BACKENDS.md) for manual configuration
- **Not certified?** Open an issue with testing results—we'd love to expand certification coverage

## See Also

- [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) — Current support status
- [CAPTURE_BACKEND_TRADEOFFS.md](CAPTURE_BACKEND_TRADEOFFS.md) — Input method guide
- [BACKENDS.md](BACKENDS.md) — Manual backend configuration
- [INTEGRATION_TESTING.md](INTEGRATION_TESTING.md) — Full test procedures
