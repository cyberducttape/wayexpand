# Wayland integration testing

The repository CI validates the platform-independent engine, protocol-safe
backend logic, systemd units, and daemon lifecycle. A real compositor is still
required for end-to-end keyboard behavior.

## Common preparation

Build the workspace and run the compositor-independent checks:

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo build --workspace
bash scripts/smoke-daemon.sh
bash scripts/test-e2e.sh
wayexpand doctor
```

`scripts/test-e2e.sh` starts a real daemon subprocess with a temporary Unix
control socket and configuration. It covers startup/status, rejected and
accepted reloads, pause/resume, app-filter matching across two window
contexts, and command-backed expansion execution. It uses `stdin` plus the
`none` injector so it is deterministic and does not require a compositor; the
smoke test and the real compositor procedures below remain necessary for
backend behavior.

## Headless KWin end-to-end harness

`scripts/test-kwin-e2e.sh [--keep] [--allow-unverified-unicode] [--layout LAYOUTS[:VARIANTS]] [SCENARIO...]`
runs WayExpand against a real KWin without touching the desktop: it starts a
private `kwin_wayland --virtual` with its own D-Bus session, runtime directory,
home, and configuration, and stops every process it started (including the
portal services KWin activates) when it finishes. It needs `kwin_wayland`,
`dbus-run-session`, `gdbus`, and `jq`; the `clipboard-*` scenarios also need
`wl-copy` and `wl-paste` (wl-clipboard) and report `unverified` without them.

Inside that session, compositor drivers use the shared scenarios in
`scripts/e2e-lib.sh`. The KWin, Sway, Hyprland, COSMIC, labwc, niri and
Wayfire harnesses run a common expansion/output profile; X11 runs the same
profile without Wayland clipboard cases. The Wayland compositor harnesses
also run the shared input-method profile when the protocol is available.
Route-specific layout, focus, and clipboard checks remain additional
scenarios. GNOME's IBus acceptance uses GTK/IBus-specific clients and has its
own application coverage.

The shared output profile checks replacement in an empty field, consecutive
and long expansions, delimiter handling, cursor and multiline behavior,
app-filter refusal, command completion, focus changes, target closure,
reload/restart, clipboard-template handling, and refusal without consent. The
input-method profile checks consecutive and long expansions, delimiter,
cursor, multiline, pass-through, held-key Backspace repeat, sensitive fields,
and synthetic-output suppression. Unicode is marked unverified when a route
does not claim exact Unicode insertion; that does not count as a pass.

Keep these evidence categories separate in reviews and release reports:

| Test category | What it establishes |
|---|---|
| stdin-simulated capture → production output | Output and transaction behavior after a trigger is supplied; it does not test keyboard capture or synthetic-event recursion. |
| virtual keyboard → production input-method capture → output | The real input-method protocol capture path with compositor-delivered virtual-keyboard events. |
| physical keyboard/evdev capture → production output | Real raw-capture behavior; the standard headless suite does not establish this. |
| GUI setup → user-confirmed expansion | First-time installation and route verification; not established by backend conformance alone. |
| logout/login → user-confirmed expansion | Persistent session configuration and recovery; not established by a single-session E2E run. |

The recursion-prevention scenario reports unverified in the stdin-simulated
profile because stdin cannot receive the daemon's synthetic output. The
input-method profile retains the check. Its Backspace repeat case holds one
key down and waits for compositor repeat; two separate taps are not treated as
held-key coverage.

Inside each compositor session:

- **Target windows** are `wx-e2e-sink` instances, minimal Wayland clients
  that record exactly the text KWin delivers to them, with a caret.
- **The user** is `wx-e2e-type`, which types into the focused window through
  libei.
- **The daemon** is the production `wayexpand-daemon` with the production
  libei output backend and KWin window tracker, and
  `compatibility_mode = "tracked-focus"`. Its libei connection reaches KWin's
  emulated-input server through `wx-e2e-eis-relay`, which asks KWin for it
  over D-Bus (`org.kde.KWin.EIS.RemoteDesktop.connectToEIS`) instead of the
  RemoteDesktop portal, so no consent dialog is involved.
- **Capture is simulated**: the daemon reads what the user typed from stdin.
  Real keyboard capture needs `/dev/input` or an input method and is not
  exercised. The standard E2E suite omits the capability-gated Unicode probe;
  `doctor --certify` explicitly runs it. The doctor report also requires the
  word-boundary, cursor, multiline, command completion, reload, restart,
  in-flight focus-change, target-close, and no-consent refusal scenarios to
  pass. The refusal case verifies that the typed trigger remains untouched
  when compatibility consent is off. A delayed result must leave the original
  trigger intact and must not type into the newly focused client. These checks
  remain isolated headless evidence, not a claim that physical keyboard
  capture or an active desktop has been certified.

The JSON report includes the WayExpand build version, commit, and Unix run
timestamp so an archived result can be tied to the tested binary. The report
keeps one status per check; set `WAYEXPAND_CERTIFY_HARNESS_OUTPUT=FILE` to also
save the harness's full output, which says why a scenario failed.
`scripts/test-doctor-certify.sh` does this and prints the file on failure. Its scope
and limitations are included in the report; a private headless result is not
evidence of physical keyboard capture or certification on the active desktop.

### Lifecycle soak

`E2E_SOAK_SECONDS=600 scripts/test-kwin-e2e.sh lifecycle-soak` repeats lifecycle
events against the real libei output for the given time (default 90 s; CI runs
120 s) and checks the exact text in the target window after each one:

1. a normal expansion, then an ordinary key that must arrive unchanged (a stuck
   Shift or AltGr would alter it);
2. the same after focus moves to another window;
3. after a configuration edit, which must take effect without a restart;
4. after the daemon is killed with SIGKILL and started again;
5. EIS revocation: the session stops the EIS relay, which closes the daemon's
   connection, while the daemon receives a trigger. Nothing may be typed or
   erased, the daemon must reconnect once the relay is back, and nothing stale
   may be replayed;
6. the target windows close and new ones open.

The report gives the cycle count, verified expansions, revocations, and the
daemon's resident memory. Compositor restart, suspend/resume, and device
reconnects are not covered.

`E2E_SOAK_RESTART_EVERY=N` restarts the daemon only every Nth cycle; `0`
skips step 4 entirely, so a single daemon handles every focus change, reload,
revocation and reconnect for the whole run. In that mode the soak also fails
if the daemon's resident memory grows by more than
`E2E_SOAK_MAX_RSS_GROWTH_KIB` (default 65536) after the first cycle. The
nightly scheduled CI run does this for 30 minutes under KWin:

```sh
E2E_SOAK_SECONDS=1800 E2E_SOAK_RESTART_EVERY=0 scripts/test-kwin-e2e.sh lifecycle-soak
```

A two-minute local run on KWin 6.6.7 (2026-11-19) completed 23 cycles with 92
verified expansions and 23 revocations, and the daemon's resident memory grew
by 352 KiB after the first cycle.

### Keyboard layouts

`scripts/test-kwin-e2e.sh --layout LAYOUTS[:VARIANTS]` starts the private KWin
with those XKB layouts in its `kxkbrc` and runs that layout's scenarios. KWin
applies the layout at start-up and does not reapply a changed `kxkbrc` in this
headless session, so each layout needs its own run. CI runs:

| `--layout` | Checks |
|---|---|
| `de` | QWERTZ letters, AltGr symbols (`@{}[]\|~\ €`) and `Grüße ÄÖÜ ß` are typed exactly; `^`, `` ` `` and `ê` (dead keys only) are refused with the trigger intact |
| `fr` | AZERTY letters, shifted digits and `éèàçù` are typed exactly |
| `us:altgr-intl` | `` ' " ` ~ ^ `` (also dead keys here) and AltGr accents `äéñßøå ¡¿` are typed exactly |
| `us:intl` | US International with dead keys: `` don't "say" ~^` `` and AltGr accents `äéñßøå ¡¿` are typed exactly |
| `ru` | Cyrillic, digits and punctuation are typed exactly; Latin letters are refused |
| `us,de:,` | With two layouts configured, the daemon takes the active group from KWin's layout provider, types correctly, and follows a switch to `de` while it runs |

The libei keystroke fallback types any character the active layout produces
directly and refuses the rest before erasing anything. With
several layouts configured, `wx-e2e-type` refuses like the product unless the
session passes it KWin's active group in `WX_E2E_ACTIVE_LAYOUT`.

An experimental input-method capture path is available with
`scripts/test-kwin-e2e.sh --source=input-method`. It uses the daemon's
input-method-v2 route and exercises trigger capture, replacement, and password
field suppression through a text-input-v3 test client. The KWin virtual
session used in CI does not currently advertise the input-method-v2 manager,
so these cases cannot run there and are not part of the CI gate. On that
session they are reported as unverified before daemon startup. Run them only
under a KWin session configured with a virtual keyboard that exposes
input-method-v2; passing still represents headless simulated-input evidence,
not physical keyboard certification. The input-method lane also runs
`form-returns-to-origin` (a form helper maps its own focus-taking window,
answers and closes; the rendered form must replace the trigger in the origin
window) and `form-focus-moved-fails-closed` (focus moves to another window
while the form is open; the result must be typed nowhere). Forms open only on
routes that verify the trigger at the cursor, so the libei lane cannot run
them.

| Scenario | Shows |
|---|---|
| `expansion-replaces-trigger` | The trigger is erased and the replacement typed into a real window |
| `unicode-insertion` | The isolated doctor probe checks exact accented and Japanese text when KWin offers `ei_text`; otherwise it reports `unverified` |
| `word-boundary-reinserts-delimiter` | Word-boundary triggers keep the typed delimiter |
| `cursor-placement` | `{{cursor}}` leaves the caret inside the replacement |
| `multiline-replacement` | Line breaks arrive as Return |
| `unreachable-character-is-refused` | A character the layout cannot type (`é` on the default US layout, without `ei_text`) is refused before anything is erased |
| `app-filter-follows-focus` | `app_filter` uses KWin's focused window: no expansion in B, expansion in A |
| `command-expansion-completes` | Control: a slow command snippet does replace its trigger when focus stays put |
| `focus-change-during-expansion` | Focus moving to B while the command runs: nothing is typed into B and A is not erased |
| `target-closes-during-expansion` | The target window closing mid-expansion: nothing is typed into the window that gains focus, and the daemon survives |
| `config-reload` | An edited configuration takes effect without a restart |
| `daemon-restart` | A killed daemon reconnects to libei and the tracker and expands again |
| `clipboard-variable` | `{{clipboard}}` types the private session's clipboard in place of the trigger. The daemon reads it over `ext-data-control-v1` without taking focus; wl-clipboard 2.2.1 cannot bind that protocol on KWin and maps a focus-taking window, which made the output guard refuse every clipboard expansion |
| `clipboard-empty-fails-closed` | With an empty clipboard the trigger stays and nothing is erased |
| `output-latency` | Times 20 verified small, medium, and large replacements and reports p50/p95/p99 by negotiated output mode and size; excludes capture and client paint and has no pass threshold |

Each line of the summary is `pass`, `fail`, or `unverified` (the scenario
could not set itself up). The script exits non-zero unless every selected
scenario passes. The doctor uses `--allow-unverified-unicode` because KWin may
offer only the keysym route; this permits that single capability-gated scenario
to remain unverified while all other scenarios must pass. `--keep` leaves logs
and sink states under `target/`.

The focus scenarios are known to detect the failure they guard against: with
the engine's focus-change invalidation removed, both fail, because the
command's output is typed into window B.

**Evidence boundary.** Results are evidence for libei output and KWin focus
tracking on the tested KWin version, in a headless session, with capture
simulated. They are not compositor certification and do not replace the
real-desktop procedures below.

The `output-latency` result is a backend measurement for like-for-like
comparisons on this headless KWin harness. It measures the injector transaction
only, so it is not end-to-end typing latency or a production SLO. It does not
alter the configured key pacing.

Findings from the private, default-configured KWin 6.6.6 session that this
harness surfaced:

- This headless session advertised `zwp_input_method_v1` and
  `org_kde_kwin_fake_input`, but not `zwp_input_method_v2` or
  `zwp_virtual_keyboard_v1`. This observation applies to the tested KWin
  version and session configuration only. KDE allows users to select a
  virtual keyboard, so probe the configured desktop session before concluding
  that an input-method route is unavailable; see
  [KDE's Virtual Keyboard settings](https://docs.kde.org/stable_kf6/en/kwin/kcontrol/kwinvirtualkeyboard/).
- In this headless run, the WayExpand output route was libei.
- KWin's EIS offers no `ei_text`, so libei output is limited to characters
  the current keyboard layout can type.

## Headless Sway end-to-end harness

`scripts/test-sway-e2e.sh [--keep] [SCENARIO...]` runs the same scenario
library against a private headless Sway (`WLR_BACKENDS=headless`, software
rendering, no input devices) with its own runtime directory, home and
configuration, and no D-Bus session. It needs `sway`, `swaymsg` and `jq`, plus
wl-clipboard for the `clipboard-*` scenarios. A
Sway unpacked outside the system library path (for example from
`apt-get download sway libwlroots-0.19 ...` and `dpkg-deb -x`) works when
`PATH` and `LD_LIBRARY_PATH` point at it.

Inside that session (`scripts/sway-e2e-session.sh`):

- **The daemon** uses the production wlroots virtual-keyboard output backend
  with `compatibility_mode = "untracked-focus"`: WayExpand has no Sway window
  tracker.
- **The user** is `wx-e2e-type` with `WX_E2E_TYPIST=wlroots`, typing through
  its own virtual keyboard, separate from the daemon's.
- **Capture is simulated** through stdin, as on KWin.

It runs `expansion-replaces-trigger`, `word-boundary-reinserts-delimiter`,
`cursor-placement`, `multiline-replacement`, `unreachable-character-is-refused`
(the wlroots route refuses text outside its guarantee, such as `é`, before
erasing), `command-expansion-completes`, `config-reload`, `daemon-restart`, the
two clipboard scenarios, and `app-filter-fails-closed`: without a tracker, an `app_filter` snippet does not
expand even in its own app. The KWin focus scenarios do not apply: with
untracked focus, WayExpand makes no promise when focus moves mid-expansion.

**Evidence boundary.** Results are evidence for wlroots virtual-keyboard
output on the tested Sway version, in a headless session, with capture
simulated and focus untracked. They are not compositor certification.

Findings from Sway 1.11 that this harness surfaced:

- The wlroots backend sent XKB keycodes where the protocol expects evdev
  codes, so every client decoded each key 8 positions off: BackSpace never
  erased and text came out wrong. Fixed; a unit test now decodes the wire
  codes against the uploaded keymap the way clients do.
- The KWin window tracker's reprobes on a desktop without KWin republished
  "no window", and each republish reset the matcher buffer and discarded
  pending command results. Unchanged focus no longer resets anything.
- Sway delivers none of a virtual keyboard's keys if its client disconnects
  immediately after sending them; the one-shot test typist lingers briefly.
  The daemon's keyboard lives as long as the daemon.
- Sway has no libei/EIS server, so input-method-v2 passes unsupported keys
  through a virtual keyboard on its own Wayland connection, which Sway
  exempts from the input method's grab. `E2E_INPUT_SOURCE=input-method
  scripts/test-sway-e2e.sh` runs the input-method scenarios, including
  `input-method-pass-through` (Left reaches the client, expansion still
  works).

## Nested Hyprland test

```sh
scripts/test-hyprland-e2e.sh [--keep] [SCENARIO...]
E2E_INPUT_SOURCE=input-method scripts/test-hyprland-e2e.sh [--keep]
```

Hyprland needs a DRM device to run headless, so this harness runs a private
Hyprland *nested* in your Wayland session (one window appears) with its own
runtime directory, home and configuration; nothing else in the session is
touched. It runs the same scenarios as the Sway harness, with focus from the
Hyprland IPC tracker. To use Hyprland without installing it, unpack the
distribution packages (`apt-get download hyprland` and its missing
libraries, then `dpkg-deb -x`) and point the harness at them:

```sh
HYPRLAND=/path/to/root/usr/bin/Hyprland \
LD_LIBRARY_PATH=/path/to/root/usr/lib/x86_64-linux-gnu \
    scripts/test-hyprland-e2e.sh
```

Hyprland activates an input method only when a field enables text input,
so its input-method cases start the daemon before the window, as at login.
CI does not run this harness (no GPU, no parent compositor).

## Nested or headless COSMIC test

```sh
scripts/test-cosmic-e2e.sh [--keep] [SCENARIO...]
E2E_INPUT_SOURCE=input-method scripts/test-cosmic-e2e.sh [--keep]
E2E_HEADLESS=1 E2E_INPUT_SOURCE=input-method scripts/test-cosmic-e2e.sh [--keep]
```

cosmic-comp has no headless backend. `E2E_HEADLESS=1` starts a private
Weston on its headless backend and pixman renderer, and nests cosmic-comp in
that with Mesa's software EGL, so the run needs `weston` (or `WESTON=`) but
no GPU or desktop session.

Keystroke output is blocked on COSMIC, because no protocol tells WayExpand
which surface owns keyboard focus. Simulated capture (the default) therefore
runs one scenario, `keystroke-route-blocked-without-focus-identity`. It
checks that a typed trigger is refused and left untouched. The expansion
scenarios run with `E2E_INPUT_SOURCE=input-method`.

Like Hyprland, cosmic-comp runs here *nested* in your Wayland session (one
window appears) with a private runtime directory and home. The scenarios are
the Hyprland set, with focus from the production COSMIC toplevel tracker;
the harness focuses windows through COSMIC's toplevel-management protocol
with `wx-e2e-cosmic-activate`. `layer-shell-focus-identity` is not run:
cosmic-comp keeps the window beneath a keyboard-interactive layer activated,
a documented limitation rather than a pass. To test a cosmic-comp built from
source without installing it:

```sh
COSMIC_COMP=/path/to/cosmic-comp/target/release/cosmic-comp \
    scripts/test-cosmic-e2e.sh
```

Set `LD_LIBRARY_PATH` if its libraries (for example libseat) are unpacked
rather than installed. CI does not run this harness.

## Nested niri test

```sh
scripts/test-niri-e2e.sh [--keep] [SCENARIO...]
E2E_INPUT_SOURCE=input-method scripts/test-niri-e2e.sh [--keep]
E2E_HEADLESS=1 E2E_INPUT_SOURCE=input-method scripts/test-niri-e2e.sh [--keep]
```

The same harness for niri: a private niri nested in your session, the
Hyprland scenario set (including `layer-shell-focus-identity`, which niri
passes because it reports no focused window while a layer surface has the
keyboard), focus from the production niri IPC tracker, and windows focused
with `niri msg action focus-window`. `NIRI=` names a niri built from source
(`cargo build --release --no-default-features` is enough); `niri msg` is
run from the same binary. CI does not run this harness.

`E2E_HEADLESS=1` hosts niri in a private headless Sway (which must be
installed), so no GPU or Wayland session is needed, and types into that Sway
instead of into niri. Use it for input-method capture on niri 26.04: that
release sends a virtual keyboard's keys past the input-method grab, so the
other modes report capture failures there that hardware keys do not have.
With `--layout de`, `--layout fr` or `--layout us,de:,` (before any scenario
names), niri and the typist use those XKB layouts and the run checks capture
of moved and AltGr characters, dead keys inside and outside triggers, and a
layout switch made while the daemon runs. `--layout us:altgr-intl` covers a
dead key that needs AltGr. `test-sway-e2e.sh` and `test-labwc-e2e.sh` take the
same option with `E2E_INPUT_SOURCE=input-method`.

## Xvfb X11 test

```sh
scripts/test-x11-e2e.sh [--keep] [SCENARIO...]
```

Runs the shared scenarios in a private Xvfb (`XVFB=` names the binary),
with output from the production XTEST backend, focus from the production
EWMH tracker and the layout from the production X11 layout source.
`wx-e2e-x11-focus` stands in for the window manager and `wx-e2e-x11-sink`
decodes keys as a core-protocol client does. Capture is simulated on stdin.
The clipboard scenarios run as X11 variants: `wx-e2e-x11-clip` owns the
`CLIPBOARD` selection (optionally answering with `INCR` in small chunks) and
the daemon reads it. CI runs this as `x11-e2e`.

## Nested or headless labwc test

```sh
LABWC=/path/to/labwc scripts/test-labwc-e2e.sh [--keep] [SCENARIO...]
E2E_INPUT_SOURCE=input-method scripts/test-labwc-e2e.sh [--keep]
E2E_HEADLESS=1 E2E_INPUT_SOURCE=input-method scripts/test-labwc-e2e.sh [--keep]
```

The same harness for labwc, with focus from the production
`wlr-foreign-toplevel-management` tracker and windows focused through that
protocol's `activate` request (`wx-e2e-wlr-activate`), since labwc has no
focus command. `layer-shell-focus-identity` is not run: labwc keeps the
window under a layer surface activated. A nested labwc does not export its
environment to systemd or D-Bus. `E2E_HEADLESS=1` uses wlroots' headless
backend with pixman, so a GPU and parent Wayland session are unnecessary.
CI does not run this harness.

For isolated runtime images without Rust, first build the CLI, daemon and
helpers from the source being tested:

```sh
cargo build --locked -p wayexpand -p wayexpand-daemon -p wayexpand-e2e
```

The Sway, Hyprland, COSMIC, niri, labwc and Wayfire harnesses accept
`E2E_SKIP_BUILD=1` to use that build in `CARGO_TARGET_DIR` (default:
`target`). Rebuild after source changes; skipping compilation does not
verify that existing binaries match the checkout.

## Nested or headless Wayfire test

```sh
WAYFIRE=/path/to/wayfire scripts/test-wayfire-e2e.sh [--keep] [SCENARIO...]
E2E_INPUT_SOURCE=input-method scripts/test-wayfire-e2e.sh [--keep]
E2E_HEADLESS=1 E2E_INPUT_SOURCE=input-method scripts/test-wayfire-e2e.sh [--keep]
```

`E2E_HEADLESS=1` uses wlroots' headless backend and pixman renderer, as the
labwc harness does, so no GPU or parent compositor is needed.

The labwc harness for Wayfire, with a private `wayfire.ini` that loads only
the `foreign-toplevel` plugin, turns input-method-v2 on and turns
`keep_last_toplevel_activated` off, so `layer-shell-focus-identity` runs.
`E2E_WAYFIRE_KEEP_LAST_TOPLEVEL_ACTIVATED=true` runs Wayfire's default, under
which that scenario fails. For a Wayfire that is unpacked rather than
installed, also set `WAYFIRE_PLUGIN_PATH`, `WAYFIRE_PLUGIN_XML_PATH` and
`WAYFIRE_DEFAULT_CONFIG_BACKEND` (the full path of
`libdefault-config-backend.so`). CI does not run this harness.

## Real ibus-daemon engine test

```sh
scripts/test-ibus-e2e.sh [--keep]
```

Requires `ibus` and `dbus-daemon`. It starts a private D-Bus session and a
private ibus-daemon (own `HOME`, runtime and component directories, in-memory
GSettings), so it never touches the desktop's IBus, then drives the WayExpand
engine with `wx-e2e-ibus`, a scripted client that behaves like a toolkit text
field. Scenarios: component registration and engine selection, expansion,
refocus to a field of the same type (no new `ContentType`), password fields,
a client that reports no surrounding text, and the engine's content-free
activity file. CI runs it as the `ibus-e2e` job. It verifies the IBus
protocol, not a particular desktop's input-method routing; `wayexpand ibus
status` checks that on a real session.

## Matcher performance baseline

The matcher benchmark exercises 100, 1,000, and 10,000 configured snippets
while feeding a trigger one character at a time. It also measures engine
construction for 1,000, 5,000, and 10,000 snippets using an amplified config
with aliases, case propagation, and decomposable Unicode triggers. Config
parsing and cloning are outside the construction timing; this is startup CPU
cost, not a peak-memory/RSS measurement:

```sh
cargo bench --locked -p wayexpand-core --bench matcher
```

Criterion stores detailed results under `target/criterion`. The benchmark
shape is kept in the repository so future runs can compare the same workload;
record machine-specific numbers with the toolchain and CPU when investigating
a regression rather than treating one host's latency as a universal limit. The
captured reference run is in [`docs/BENCHMARKS.md`](BENCHMARKS.md).

Record the compositor, desktop session, keyboard layout, and output of
`wayexpand doctor` for every integration run.

## Threat-oriented release gate

The automated suite is not a substitute for the following security-focused
checks. Run these before promoting a backend or publishing a release:

- race configuration reads against atomic rename and rapid saves, including an
  invalid intermediate file; the active snapshot must remain valid and must not
  be reported as the content from a different revision;
- replace configuration and portal-token paths with symlinks or untrusted
  ancestors during load/save, and verify that ownership and permission checks
  refuse the operation;
- feed malformed, truncated, oversized, and unexpected broker frames, and
  verify bounded failure without command execution;
- cancel commands and portal operations at their deadlines, then verify no
  delayed output is applied after focus changes or recovery;
- exercise same-user control-socket clients, including stale sockets and a
  saturated worker pool, and verify structured errors without input/data-plane
  degradation;
- use hostile snippet packs (invalid paths, duplicate IDs, oversized content,
  unsafe commands, and malformed metadata) and verify fail-closed import and
  activation;
- revoke portal consent and restart the compositor during an active expansion;
  the result must be reported as failed or uncertain, never silently replayed.

For every backend, record separately whether capture, sensitive-field
protection, window identity, and injection were actually exercised. A protocol
probe, matcher preview, or installed component is availability evidence only;
it is not evidence that live keyboard capture and output injection work in a
real client. Perform the final check in a temporary non-sensitive text field.

## Long-duration lifecycle soak

The daemon uses bounded blocking polls and real worker threads rather than an
async runtime. Before calling a backend production-ready, run a representative
24-hour soak; repeat for 72 hours or 7 days before a major release. During the
run, exercise configuration edits and reloads, compositor restarts,
lock/unlock, suspend/resume, keyboard disconnect/reconnect (including two
simultaneous keyboards), failing command snippets, portal-session revocation,
and hundreds of window changes.

`scripts/soak-daemon.sh` is an isolated, compositor-independent stdin workload.
It gives the daemon and CLI a private runtime, home, temp directory, and config,
and clears inherited D-Bus/display handles so it cannot load a tracker script
into the operator's live desktop. CI regression-tests that environment
allowlist. It periodically records daemon RSS, thread count, open descriptors,
and CPU percentage, and reports p50/p95 CLI round-trip latency for status and
explain requests. After warmup it enforces configured limits against peak RSS,
open descriptors, and thread-count growth (`SOAK_RSS_SLACK_KIB`,
`SOAK_FD_SLACK`, and `SOAK_THREAD_SLACK`). By default it also performs a
controlled daemon restart every six hours and records the restart count; use
`SOAK_RESTART_INTERVAL_SECONDS=0` to disable restarts or a shorter interval for
a focused regression test. This also records each stop-to-ready latency and
reports its p50/p95 values. It does
not simulate compositor, portal, keyboard, suspend, or systemd-restart
events; those must be exercised by a real-session operator or the
compositor-specific driver. Set `SOAK_REPORT_DIR` to a new directory to
preserve the CSV samples, raw latency samples, daemon log, and summary. The
script refuses to reuse an existing report directory. Each summary records the
exact Git revision and whether the worktree was clean when the soak began; CI
uploads its short-run evidence as an artifact and verifies those fields against
the checked-out commit. When a run fails or is interrupted, the script preserves
partial samples, control latencies, and the daemon log with an explicit failure
or interruption status before removing its private runtime directory.
Synthetic input is rate-limited to one pair of lines per second by default;
`SOAK_FEED_INTERVAL_SECONDS` can adjust that workload. Daemon logging is
limited to warnings during the soak so a 24-hour run does not accumulate
per-character info logs.

Record at regular intervals and after each lifecycle event:

- RSS, thread count, open file descriptors, and CPU usage;
- control-socket request latency and daemon restart time;
- expansion latency and counts of rejected, retried, or abandoned expansions;
- systemd restart count, journal warnings, and portal reconnect behavior.

The daemon logs `detached_injector_drop_started` when an injector destructor is
isolated from shutdown and `detached_injector_drop_finished` if it returns. A
missing completion event is evidence that backend or portal teardown blocked;
it must be investigated before certification. Do not include typed secrets or
replacement text in soak logs.

Output timeouts are indeterminate outcomes, not proof that no text changed.
The serialized output worker is cancelled, retired, and kept in the
`retiring_output_workers` set until it reports stopped; reconnection is refused
while any retired worker remains live. Certification must inject a backend
call that completes after its acknowledgement deadline and verify both that
the late call is observable and that no replacement injector is created before
the old worker terminates.

On the serialized route (evdev capture with libei output) each expansion,
undo, or insert is applied on the output worker as one transaction while the
reactor keeps it as pending state. Until its outcome arrives or its deadline
passes, the daemon still honors `stop` and keeps status and `explain`
current; input, focus changes, pause, reload, command completions, and inserts
wait so that what is typed, and how it is recorded for undo, keeps its order.
Certification should stop the service during a long paced insert and confirm
that it exits promptly.

### Expansion latency interpretation

The daemon publishes separate rolling percentiles for matcher/preparation
time and completed output transactions, including profiles by output mode and
replacement size. These are not full key-event-to-application-paint
measurements: evdev key-release and quiet-period waits, command completion, and
desktop rendering must be included by the real-session certification driver.
Record those stages separately for input-method-v2, libei, and evdev. The
release review target for static snippets is p50 < 30 ms, p95 < 75 ms, and
p99 < 150 ms, with command-backed and clipboard-backed snippets reported in
separate populations. Treat any unexpected text modification as a failure,
regardless of latency.

### Exact service-limit validation

The packaged capture units enforce `MemoryMax=256M`, `TasksMax=32`, and
`LimitNOFILE=64`. Validate those limits with the same isolated workload inside
a transient user service:

```sh
systemd-run --user --wait --pipe --collect \
  --property=MemoryMax=256M --property=TasksMax=32 --property=LimitNOFILE=64 \
  env SOAK_SECONDS=300 SOAK_SAMPLE_INTERVAL_SECONDS=5 \
      SOAK_RESTART_INTERVAL_SECONDS=60 scripts/soak-daemon.sh
```

During the run, saturate command workers, issue concurrent status/explain
requests, trigger reload storms, and exercise restarts. Confirm that input
processing remains bounded, overloaded control requests return structured
errors, and resource failures are visible in logs or status rather than
silently dropping expansions. Repeat on the actual packaged units when testing
a release; a transient service validates limits, not backend permissions or
compositor behavior.

## Certification evidence

Compositor-independent CI cannot certify real keyboard behavior. Release
certification must include separate runs on real, supported Wayland sessions:

| Release certification target | Required session |
| --- | --- |
| KDE path | KDE Plasma / KWin |
| GNOME path | GNOME Shell / Mutter |
| wlroots path | Sway |
| wlroots path | Hyprland |

These runs should use dedicated physical or virtual-machine test clients and
record the compositor version, Wayland protocol exposure, keyboard layout,
selected backend, and target applications. They should be performed on
self-hosted Wayland runners or by an operator before publishing a release;
Ubuntu-hosted CI is not a substitute for them. A release is not compositor
certified merely because the unit, smoke, doctor, or protocol tests pass.

The certification workflow performs a hosted preflight before it schedules any
self-hosted jobs. Configure the repository secret
`CERTIFICATION_RUNNER_TOKEN` with a fine-grained GitHub token (or GitHub App
token) that has repository **Administration: read** permission; GitHub's
default workflow token cannot list repository self-hosted runners. A runner is
eligible for a desktop only when it is online and labeled with both
`wayexpand-certification` and that desktop's ID. Compatibility runs include
the eligible desktops and skip offline ones. A production run fails preflight
if any target marked `production_certification_required` lacks an online,
correctly labeled runner, rather than leaving the release queued indefinitely.
The current matrix marks no desktop production-required, so a production run
fails closed until a route has the required real-session evidence and its
matrix declaration is reviewed. The matrix, not the list of supported labels,
defines which runners are required for a given run.

Use the evidence collector on a real compositor session:

```sh
scripts/certify-compositor.sh --compositor kde --version 6.6.2 \
  --backend ibus --layout us,de,fr,altgr,multi-layout-switching \
  --target-apps gtk4-demo,qt6-demo,browser-firefox,terminal-konsole,password-field,electron-vscode,text-editor-gedit \
  --output kde-run.md
```

Use `--format json` when a machine-readable evidence record is required:

```sh
scripts/certify-compositor.sh --format json --compositor kde \
  --version 6.6.2 --backend ibus \
  --layout us,de,fr,altgr,multi-layout-switching \
  --target-apps gtk4-demo,qt6-demo,browser-firefox,terminal-konsole,password-field,electron-vscode,text-editor-gedit \
  --results kde-results.txt --output kde-run.json
```

Pass `--cli /path/to/wayexpand` (or set `WAYEXPAND_CLI`) when certifying a
source build, so the doctor and status probes are taken from the exact binary
under test rather than whichever installation happens to be in `PATH`.

The JSON record includes the exact session metadata, live doctor/status
snapshots, and one result object for every scenario × layout × client cell. It reports
`certified: false` for missing or failed evidence; `status` distinguishes
`incomplete` from `failed`. It does not replace the CLI preflight report or
turn protocol availability into a certification.

For daemon-backed paths, preflight validates the live route together with the
doctor's Wayland, config, policy, and control-socket checks. A conservative
automatic-selection recommendation alone does not invalidate an explicitly
selected, healthy route; IBus still requires a healthy doctor report and an
installed IBus integration.

It captures the live doctor/status probes and writes every required
scenario × layout × client cell as `UNVERIFIED`; it never treats a probe as
certification. A compositor-specific
operator or self-hosted driver can provide a results file, for example:

```text
printable-press-release|us|gtk4-demo=pass
held-keys-repeat|de|qt6-demo=pass
modifier-navigation|fr|browser-firefox=pass
password-field|altgr|terminal-konsole=pass
expansion-after-committed-composition|multi-layout-switching|password-field=pass
```

Passing the script with `--results results.txt` requires an explicit `pass`
for every in-scope scenario × layout × client cell. Active IME/preedit is
recorded separately as `unsupported-by-design` in the evidence artifact and
does not count as tested or supported. The wrapper invokes the driver
separately for each cell and sets `WAYEXPAND_CERTIFICATION_LAYOUT` and
`WAYEXPAND_CERTIFICATION_TARGET_APP` to the selected profile and client. The
driver must actually select that keymap and exercise that client; echoing the
environment values is not evidence. Any `fail`, `unsupported-by-design`, or
`UNVERIFIED` cell keeps the report uncertified. Required clients include GTK,
Qt, browser, terminal, and password/PIN-field roles; required profiles are
`us`, `de`, `fr`, `altgr`, and `multi-layout-switching`; clients include GTK,
Qt, browser, terminal, password/PIN-field, Electron, and text-editor roles.

For repeatable automation, use `scripts/run-certification-driver.sh` with a
compositor-specific driver. The driver receives the scenario name as its first
argument and the exact session metadata plus selected layout and client through
`WAYEXPAND_CERTIFICATION_*` environment variables. Exit `0` for pass, `1` for an observed failure, and
`2` when the scenario cannot be verified. The wrapper runs every matrix
scenario, preserves each driver's stdout/stderr log beside the results file,
and produces the results file consumed by the evidence collector. Those logs
are reviewable evidence and must not contain typed secrets or replacement text.

Key pass-through matters most on exclusive-grab routes (input-method-v2):
any key the route swallows, duplicates, or delivers out of order is a
certification failure. These scenarios make that explicit; each passes only
when every listed key reaches its normal handler exactly once and a trigger
typed afterwards still expands:

| Scenario | Keys |
| --- | --- |
| `application-shortcuts` | Ctrl+C, Ctrl+V, Ctrl+Shift+T in the target client |
| `compositor-shortcuts` | Alt+F4, Super alone, Ctrl+Alt+F*n* VT switch where the session allows it |
| `media-keys` | volume up/down/mute and play/pause |
| `held-modifier-unsupported-key` | a held Ctrl, Alt, Shift or Super plus a key WayExpand does not handle |

Partial replacement is the most dangerous failure, so these scenarios pass
only when no text other than the trigger is ever erased and no replacement is
half-applied without being reported:

| Scenario | What happens |
| --- | --- |
| `focus-change-during-expansion` | focus moves to another window while a (paced) replacement is being typed |
| `target-closes-during-expansion` | the target application exits mid-replacement |
| `fast-typing` | the user keeps typing faster than paced output during and after an expansion |
| `caps-lock` | triggers and replacements with Caps Lock on, including mixed-case text |
| `bluetooth-keyboard-reconnect` | a Bluetooth keyboard sleeps or reconnects between and during expansions |

`ctrl-alt-super-chords`, `arrow-navigation`, `function-keys`,
`dead-key-committed-text`, and `compose-committed-text` cover the remaining
pass-through keys.

## Input-method source

In a session that advertises `zwp_input_method_manager_v2`:

```sh
wayexpand-daemon --source=input-method /path/to/expansions.toml
```

Verify each item in a normal text editor, terminal, browser, and a native
toolkit application where available:

1. ASCII expansion replaces the complete trigger.
2. UTF-8 replacement works for accented text, Arabic (including combining
   diacritics), committed Chinese/CJK text, emoji, and punctuation. Verify Arabic
   shaping and direction in the target application; this does not certify active
   IME preedit or candidate selection.
3. Backspace removes one extended grapheme cluster and selections are handled
   correctly. Pango-based (GTK) applications delete one code point per
   Backspace in Arabic, Hebrew, Indic, Thai and similar scripts; see the
   complex-script limitation in `SUPPORT_MATRIX.md`, and record what each
   tested toolkit does with a trigger such as `;कि`.
4. Return and Tab clear the pending trigger buffer.
5. Password and hidden-text fields do not capture or expand.
6. Unsupported non-text keys are not interpreted as text, clear the pending
   trigger, and do not restart the daemon. When a libei pass-through injector
   is available, WayExpand forwards supported non-text presses with modifier
   state and preserves held-key/repeat/release lifecycles. Pass-through remains
   experimental: compositor-specific fidelity, reconnect behavior, and some
   unsupported keys are not certified, and a failed pass-through operation is
   surfaced rather than silently discarded.
7. Compositor restart causes input-method recovery with bounded backoff; a
   non-retryable protocol failure still stops visibly and systemd applies its
   bounded restart policy.

Capture `systemctl --user status wayexpand-input-method.service` and relevant
user-journal output after each failure. Do not include typed secrets or
replacement contents in reports.

The daemon starts input-method capture only after it has connected a key
pass-through path, because an exclusive keyboard grab without pass-through
would swallow non-text keys. On Sway, Hyprland, COSMIC, niri, labwc and Wayfire, WayExpand uses a
same-client `zwp_virtual_keyboard_v1` for that path; those compositors exempt
the input method's own virtual keyboard from its grab. (COSMIC's EIS server
is reserved for its portal and on-screen keyboard.) Other supported
compositors use libei/EIS. A `LIBEI_SOCKET` that names an existing socket
selects the libei path even on these compositors; an empty variable,
or one naming a socket that no longer exists, does not. Raw evdev capture
follows the same rule when no `--backend` is given: the wlroots virtual
keyboard on Sway and Hyprland, libei elsewhere (COSMIC, niri, labwc and
Wayfire offer no raw evdev route yet). The headless Sway input-method lane
in CI and the nested Hyprland, COSMIC, niri, labwc and Wayfire lanes
exercise the virtual-keyboard path, but none
substitutes for physical-session and real-client certification.

Do not substitute a GNOME or KDE session for this prerequisite. The protocol
is experimental and current compositor support is not uniform; a failed probe
is a capability result, not a configuration error. For desktops that do not
expose this protocol, test the explicit libei/RemoteDesktop backend instead.

## wlroots output

In a compositor exposing `zwp_virtual_keyboard_v1`, first test the isolated
output path:

```sh
cargo run -p wayexpand-backend-wlroots --bin wlroots-type -- 'Hello 🙂'
```

Then exercise the stdin harness with `--backend=wlroots`, or run the headless
Sway harness above. This validates output only; it is not evidence of global
input capture.

## libei output

For a direct EIS endpoint:

```sh
LIBEI_SOCKET=wayland-0-eis \
  wayexpand-daemon --backend=libei /path/to/expansions.toml
```

For the portal path, omit `LIBEI_SOCKET` and explicitly select `--backend=libei`.
Record consent, device capability negotiation, UTF-8 insertion, Backspace, and
behavior after portal revocation or compositor restart.

## Evidence boundary

Passing the headless KWin harness proves libei output and KWin focus
tracking in a headless session with simulated capture; see its own evidence
boundary above. Passing the repository smoke test proves daemon lifecycle
behavior only. It does
not prove compositor protocol availability, input-method activation, keyboard
pass-through, preedit support, or desktop-wide compatibility.
