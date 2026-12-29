# WayExpand Roadmap

> This is the forward-looking roadmap. Completed work is recorded in
> [CHANGELOG.md](../CHANGELOG.md); the superseded September 2026 plan remains in
> [Git history](https://github.com/cyberducttape/wayexpand/blob/f0df8d9159837b868156542b9cba0f305d5fb9f0/docs/archive/2026-09/PROFESSIONAL_ROADMAP.md). Current behavior is
> defined by the support and compatibility documents.

As of v1.3.6, the core engine, configuration format, and CLI/JSON contracts
are stable. Desktop backend support remains experimental until the
certification evidence described in [CERTIFICATION.md](CERTIFICATION.md)
and [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) is published.

## Production blockers

These are the work items that most directly determine whether WayExpand is
safe to recommend for everyday desktop use.

### 1. KDE/KWin certification

- [x] Publish the initial versioned certification record for KDE, GNOME, Sway,
      and Hyprland. CI and headless compositor results are separated from
      physical-session evidence and cannot mark a desktop production-safe. The
      current release-line record is
      [CERTIFICATION_MATRIX](CERTIFICATION_MATRIX.md), with no certified route.
- [ ] Update the certification record for every release and complete the
      physical-session matrix before promoting any desktop route.
- [ ] Run the complete end-to-end matrix on a supported KDE Plasma/KWin version.
- [ ] Cover Firefox, Chromium, Qt, GTK, Electron, terminals, Unicode, rapid
      typing, shortcuts, focus changes, layout changes, restart, suspend/resume,
      portal revocation, and device reconnect.
- [ ] Publish exact versions, backend choices, test dates, and known limitations.
- [x] Headless real-client driver for the `evdev+libei` path
      (`scripts/kwin-certification-driver.sh`): GTK, Qt, Konsole, gedit and
      Kate in private KWin sessions across all five layout profiles. Output,
      focus and daemon-lifecycle cells only; see
      [CERTIFICATION.md](CERTIFICATION.md#headless-kwin-real-client-driver).
- [ ] Capture-side cells need a live-session driver: physical keyboard
      capture, key pass-through, pending-output concurrency through the evdev
      pipeline, hardware reconnect, suspend/resume, portal revocation.
- [ ] Browser and Electron cells: the snap Firefox/Chromium cannot join a
      private compositor; drive non-snap builds or a live session.

### 2. GNOME certification

- [x] Focused-window tracking through the bundled GNOME Shell extension, with
      headless runtime gates for GNOME Shell 46, 48, 50, and 51 (CI's
      `gnome-e2e`). IBus input contexts are bound to the authenticated Shell
      tracker for exact app identity.
- [x] Live acceptance tooling: `scripts/gnome-live-certification.sh` and the
      GNOME IBus acceptance runner record real-session evidence in the
      acceptance matrix. No real-session run has been recorded yet.
- [ ] Establish the supported GNOME/Mutter capture and injection path.
- [ ] Test GTK, Electron, Firefox, Chromium, terminals, password fields, focus
      changes, and compositor/session restart.
- [ ] Document whether the result is certified, experimental, or unsupported.
- [x] Terminal expansion through IBus alone, instead of the refused
      IBus+evdev handoff: opt-in `ibus_terminal_preedit` holds a possible
      trigger as preedit in terminal-purpose fields and commits the
      replacement, so nothing is deleted (see BACKENDS.md, "IBus in
      terminals"). The `gnome-e2e` VTE cases check it through GTK's IBus
      module and GNOME's input method. The stand-in probe engine showed why
      deleting does not work there: forwarded BackSpaces were lost through
      GTK's IBus module, reordered with `CommitText` through GNOME's input
      method, and forwarded keys ignore the Shift state, so a replacement
      cannot be typed as keys either.
- [x] Held preedit is committed, not dropped, when focus moves, the client
      resets, or the user switches input source: `scripts/test-ibus-e2e.sh`
      checks each against a real ibus-daemon. Unit tests cover a config
      reload and a field turning sensitive while text is held.
- [ ] Confirm terminal preedit on other GNOME Shell versions (CI's Ubuntu
      jobs lack the VTE introspection data), in non-VTE terminals, and in a
      physical session. Not covered: ibus-daemon exiting while text is held.
- [ ] The IBus+evdev ownership handoff (draft #339) stays disabled
      (`EVDEV_FALLBACK_HANDOFF_ENABLED = false`); terminal preedit closes the
      gap it was meant to fill. Revisit only for a front end where preedit
      cannot work, after the draft's open questions are decided.

### 3. Sway and Hyprland certification

- [x] Focused-window tracking through Sway IPC and Hyprland's event socket,
      so `app_filter` works on both (layer-surface focus handled on
      Hyprland, including legacy layer events). Headless Sway E2E runs in CI;
      Hyprland E2E is nested and developer-run only.
- [x] input-method-v2 key pass-through on its own virtual keyboard (no EIS
      server on either compositor); PIN/password fields are treated as
      sensitive; evdev capture and wlroots output stay on the selected seat.
- [x] Live certification tooling: `scripts/wlroots-live-certification.sh`
      with real-application readback, including a Foot terminal client.
- [ ] Certify the applicable input-method-v2, libei, and wlroots paths on
      representative versions.
- [ ] Test text controls, terminals, Unicode, rapid input, shortcuts, focus
      changes, and reconnect behavior.
- [ ] Record compositor-specific limitations in the support matrix.

### 3a. COSMIC support

- [x] Focused-window tracking through `ext-foreign-toplevel-list-v1` and
      `zcosmic_toplevel_info_v1`, with a fresh snapshot before non-atomic
      output. Nested cosmic-comp E2E (`scripts/test-cosmic-e2e.sh`) is
      developer-run only.
- [x] input-method-v2 with key pass-through on its own virtual keyboard,
      recommended by setup.
- [x] Fail closed for COSMIC `app_filter` while focused-surface identity is
      unavailable. A stronger compositor keyboard-focus signal is still
      needed before app-scoped snippets can be enabled safely.
- [ ] Keyboard layout source for raw evdev capture (the compositor's
      `wl_keyboard` keymap, ignoring generated virtual-keyboard keymaps, plus
      the active group from `zcosmic_keyboard_layout_manager_v1`). Until
      then evdev routes are unavailable on COSMIC.
- [ ] Certify on a physical COSMIC desktop with real applications.

### 3b. niri support

- [x] Focused-window tracking over niri's IPC event stream (layer-surface
      focus and the overview fail closed). Nested niri E2E
      (`scripts/test-niri-e2e.sh`) is developer-run only;
      `E2E_HEADLESS=1` needs no GPU or Wayland session, so it could run in CI.
- [x] input-method-v2 with key pass-through on its own virtual keyboard,
      recommended by setup.
- [x] Keyboard layout source for raw evdev capture: niri's IPC layout names
      and active index, paired with the compositor's `wl_keyboard` keymap
      whose layout names match (the Sway approach). Unit-tested only.
- [ ] Run evdev capture on niri with US and German layouts and a runtime
      layout switch (nested `scripts/test-niri-e2e.sh` or a physical
      session).
- [ ] Certify on a physical niri desktop with real applications.

### 3c. labwc and Wayfire support

- [x] Focused-window tracking over `wlr-foreign-toplevel-management`
      (`crates/backend-toplevel-window`). Nested labwc E2E
      (`scripts/test-labwc-e2e.sh`) is developer-run only.
- [x] input-method-v2 with key pass-through on its own virtual keyboard,
      recommended by setup.
- [ ] Layer-surface focus: labwc keeps the window under a launcher
      activated and offers clients no keyboard-focus signal, so
      `app_filter` cannot fail closed there. Needs an upstream signal.
- [ ] Keyboard layout source for raw evdev capture (the compositor's
      `wl_keyboard` keymap, as on Sway).
- [x] Wayfire on the same tracker (nested E2E
      `scripts/test-wayfire-e2e.sh`). Its layer-focus behavior is a setting,
      `workarounds/keep_last_toplevel_activated`, which `wayexpand debug`
      checks.
- [ ] river also offers `wlr-foreign-toplevel-management`; it needs its own
      input-method and focus checks before it is selected.
- [ ] Certify on a physical labwc desktop with real applications.

### 3d. Mir (miracle-wm)

- [x] Detect Mir so it is not mistaken for Sway (miracle-wm exports
      `SWAYSOCK`), and offer no route that needs key pass-through.
- [ ] A capture route. Either Mir exempts the input method's own virtual
      keyboard from its grab (upstream change), or raw evdev capture gets a
      layout source (the compositor's `wl_keyboard` keymap; miracle-wm's
      IPC has no `get_inputs`).
- [ ] Window tracking, once a route exists: miracle-wm's Sway-compatible
      IPC or `wlr-foreign-toplevel-management`, each to be verified.

### 3e. X11

- [x] Detect X11 sessions before desktop names; EWMH window tracker,
      XTEST output with a verified XKB layout source, and an Xvfb CI gate
      (`x11-e2e`).
- [ ] Run the IBus route in a real X11 session (GNOME on Xorg, Xfce,
      Cinnamon, MATE) and record the result.
- [ ] Exercise real evdev capture with XTest output on a physical X11
      desktop.
- [x] An X11 clipboard source for `{clipboard}`: the daemon reads the
      `CLIPBOARD` selection (with `INCR`); headless Xvfb scenarios cover a
      read, an incremental transfer and an empty clipboard.

### 4. Keyboard-layout and input correctness

- [ ] Validate US, German, French, AltGr, dead keys, Compose, non-Latin
      layouts, multiple configured layouts, and runtime layout switching.
- [ ] Exercise two simultaneous keyboards, USB disconnect/reconnect, held keys,
      suspend/resume, and rapid typing.
- [ ] Treat layout or keymap mismatches as certification failures.
- [ ] libei keysym fallback: verify on KWin and other EIS servers that
      `ei_keyboard.modifiers` reports layout-group and Caps Lock changes and
      that a keymap change replaces the device. The backend now follows those
      reports, refuses multi-layout keymaps until the active layout is known,
      and reconnects when its device is paused or removed. Headless KWin
      6.6.6 never reports the active layout of a `us,de` keymap, even after
      a switch, so nothing is typed with several layouts configured (see
      SUPPORT_MATRIX.md). Confirm in a live session, then raise it with KWin
      or derive the group from another trusted source.
- [x] Headless layout regressions (`scripts/test-kwin-e2e.sh --layout`, run
      by CI): `de`, `fr`, `us(altgr-intl)`, `us(intl)`, `ru`, and a runtime `us,de`
      switch. Remaining for this item: Compose, physical keyboards, and live
      sessions. Keystroke routes type every character the active layout
      produces directly (umlauts, accents, Cyrillic). uinput also types a
      character available only through a dead key (`^`, `` ` ``, `ê` on
      German) as the dead key and one more key, when the session locale's
      Compose table gives exactly that character; it is unit-tested against
      real `de`, `fr`, `us(intl)`, `pt` and `es` keymaps, not yet in a live
      session. The libei and wlroots keysym routes still refuse such
      characters.
- [x] Multi-layout and unrepresentable-text refusals are checked during
      transaction preflight, before a non-atomic route erases the trigger;
      these failures are classified as "not applied". The fallback still
      refuses to type on KWin when EIS does not report the active group.

### 5. Certification-driven route planner

`plan_routes()` ranks every catalog route from the capability snapshot,
organization policy, and route certification status: certified routes first,
then input-method-v2 (with libei pass-through), then IBus; raw evdev routes
always require explicit consent.

- [ ] Feed local certification evidence (from `wayexpand doctor --certify`
      records) into the planner, not only the catalog status.
- [x] Add an opt-in Fcitx5 direct-commit output bridge for compatible
      installations. This is an output path only, not a capture route or
      composition-aware IME integration.
- [ ] Evaluate a native Fcitx5 input integration as a separate candidate; do
      not treat the direct-commit bridge as completion of this work.
- [x] Show the full ranked plan (standing and reason per route) in setup, the
      GUI diagnostics, and `doctor`; all three use the shared planner and keep
      catalog certification separate from runtime availability.

### 6. IME and preedit strategy

Preedit/IME composition is currently unsupported. Decide and document the
supported end state before broad adoption:

- [ ] Evaluate native text-input/IME integration for composition-aware
      expansion.
- [ ] Define an explicit Fcitx/Rime/IBus strategy. A native Fcitx5 addon and
      deeper IBus engine integration are likely cleaner than inferring
      composition state from raw key streams; scope this as a 1.5/2.0 project
      and position earlier releases explicitly for direct/committed text.
- [ ] Certify Chinese, Japanese, Korean, dead-key, and Compose workflows or
      document their supported fallback behavior.
- [ ] Keep the limitation prominent in docs/SUPPORT_MATRIX.md until evidence
      exists.
- [ ] When `wayexpand setup --backend ibus` retires a running terminal-scoped
      evdev companion, it turns on `ibus_terminal_preedit` in the same
      journaled write that clears the fallback flag, before
      `stop_global_capture`. Until the companion stops, a trigger typed in a
      terminal can be handled by both. Enable preedit in a second journaled
      write after the companion has stopped (#530 review).

### 7. Crash, restart, and lifecycle soak testing

- [ ] Run long-duration typing tests across compositor restart, daemon restart,
      portal revocation, suspend/resume, focus changes, reloads, and device
      reconnects.
- [ ] Verify no input loss, stale expansion, unsafe replacement, stuck key,
      or restart-loop behavior.
- [ ] Publish representative soak duration and results. The 1.3.7 release
      soak (`scripts/soak-daemon.sh`, 24 h) started 2026-12-03.
- [x] Headless lifecycle soak against real output
      (`scripts/test-kwin-e2e.sh lifecycle-soak`, 2 minutes in CI;
      `E2E_SOAK_SECONDS` for longer runs). Each cycle checks the exact target
      text after a normal expansion, a focus change, a reload, a daemon
      `kill -9` and restart, an EIS revocation with a trigger in flight (no
      output, no stale replay, reconnect), and window close/reopen; an
      ordinary key after each expansion detects stuck modifiers. It found and
      fixed a libei bug where a revoked EIS connection was never reconnected.
- [x] Nightly 30-minute KWin soak with one daemon throughout
      (`E2E_SOAK_RESTART_EVERY=0`), failing on more than 64 MiB of resident
      memory growth after the first cycle.
      Remaining: compositor restart, suspend/resume, device reconnects, and
      long runs on real hardware.
- [x] `scripts/soak-daemon.sh` checks memory and descriptor growth under
      typing, reloads, and control requests (3 minutes in CI). Run the 24 h /
      72 h release soak on real hardware and record the results; it does not
      yet cover compositor restart, portal revocation, or suspend/resume.

### 8. Testing gaps that need hardware or deeper tooling

- [x] An injectable keyboard-descriptor seam exercises real poll readiness,
      event delivery, disconnect removal, and matcher reset using fake streams.
- [ ] Kernel `/dev/input` discovery, physical multi-keyboard hotplug, and
      suspend/resume still need a hardware lab; fake descriptors cannot certify
      kernel or device lifecycle behavior.
- [x] The evdev poll helper's eventfd readiness and drain behavior is covered
      by a synthetic test without opening a kernel device.
- [x] The input-method poll helper's eventfd readiness and drain behavior is
      covered with synthetic descriptors, without connecting to a compositor.
- [x] Worker completion publication and reactor notification share one
      production delivery transition. Loom covers a completion consumed before
      notification, a queued completion with a pending wake, and shutdown
      releasing a worker waiting on a full bounded queue.
- [x] Broker shutdown races with blocking client-read registration in a
      repeated threaded test using real Unix sockets. Reads are canceled both
      when shutdown finds an active registration and when registration observes
      an already-shutting-down registry. PolicyKit-mediated action cancellation
      and required audit flushing remain covered separately by the ignored live
      integration test and executor tests.
- [x] An injectable input-method event-transport seam exercises readiness,
      activation, safe content-type `done`, deactivation, dispatch failure, and
      flush failure, and disconnect through `InputMethodSource`; live
      Wayland/compositor behavior remains a separate certification requirement.
- [x] Bounded exhaustive event-order model for the output integrity gate:
      physical input before/after worker completion, focus loss, uncertain
      completion, and late events after resolution all preserve quarantine.
- [x] Barrier-driven output regression changes focus after replacement text is
      submitted but before worker acknowledgment; the next queued transaction
      and buffered follow-up trigger are refused before they can modify the
      new target. This does not verify the result already submitted to the old
      target.
- [x] Loom scheduler model for cancellation racing the paced output worker's
      checkpoint/send boundary: at most one already-authorized event can
      follow observed cancellation, and the production integrity gate prevents
      continuation. It runs under the daemon's `loom-tests` feature on the
      Rust 1.92 MSRV.
- [x] Loom scheduler model for an async command completion racing with input
      context invalidation. The worker preflight and engine postflight share
      the production generation predicate; an old completion is rejected if
      input/focus/policy state advanced before drain. Separate reload-promotion
      and composed output/reload/focus/shutdown models cover the completion
      mailbox epoch boundary and the named cross-component interleaving. These
      models still do not represent the complete daemon reactor or prove
      compositor/application effects.
- [x] A shared bounded IBus command/hotkey worker pool keeps context-specific
      completion credits until drain. Loom exercises the production active-job
      admission state transition against shutdown closure; a saturated
      completion-channel regression proves one stalled context cannot park all
      shared workers or prevent another context from completing a short job.
      Throughput fairness under concurrent long-running command load still
      needs a stress benchmark.
- [x] Exhaustively test every split point of a trigger across same-window
      retitles, new window instances, changed applications, and unavailable
      identity using the real expansion engine. Cross-target text never forms
      a trigger; real compositor focus identity still needs certification.
- [x] Exercise the production reload-result admission predicate across every
      combination of active-path, requested/built file-stamp, and fleet-layer
      signature agreement. Successful and failed stale results are rejected;
      filesystem-backed reload tests separately verify that a newer snapshot
      becomes active.
- [x] Loom model for reload promotion racing with async completion publication
      and draining. It invokes the production reload-admission predicate and
      models the per-engine completion-mailbox ownership boundary. A separate
      barrier-driven process test proves the retired command cannot perform a
      delayed side effect. The model does not represent the full reactor or
      prove compositor/application effects.
- [x] Conditional configuration replacement rechecks the source revision after
      staging and syncing the temporary file. A deterministic injected external
      edit during staging is preserved and reported as a conflict. A writer
      racing after the final check still requires cooperation with the stable
      lock to be excluded.
- [x] GUI regression covers an external edit after one save completes and
      before the next GUI save: the external disk version is kept, the draft is
      retained, and the overlapping snippet edit is reported for resolution.
- [x] Broker action spawn and shutdown publication use a shared launch gate;
      a repeated barrier race proves startup either linearizes first or is
      refused. Existing process tests verify shutdown cancels and reaps a
      running action before a later side effect.
- [x] Loom scheduler model for the broker action-start/shutdown linearization
      point. It exercises the production action-start admission predicate under
      both lock orderings; the real `ActionShutdown` still has a barrier-driven
      race test because Loom does not control its standard-library mutex.
- [ ] GUI save completion versus an external file edit remains covered by
      filesystem-backed revision-conflict tests rather than a model of
      filesystem behavior. Models do not prove whole-daemon scheduler
      correctness or replace integration, stress, and fault-injection tests.
      See [state-machine invariants](STATE_MACHINE_INVARIANTS.md) for the
      current model inventory and required cross-component safety contracts.
- [ ] Form snippets and the clipboard variable need validation with real
      clients on each compositor (focus return after the form closes).
      Headless KWin and Sway now run `clipboard-variable` and
      `clipboard-empty-fails-closed`; KWin passes since the daemon reads the
      clipboard over `ext-data-control-v1` (wl-clipboard 2.2.1 took focus on
      every read). `form-returns-to-origin` and
      `form-focus-moved-fails-closed` run on the KWin input-method lane, which
      stays unverified until a session grants the daemon input-method-v2.
- [ ] Run the certification matrix in remote-desktop sessions (RDP/VNC via
      the compositor's remote-desktop portal) and nested compositor sessions,
      and record whether each route is supported there.

## Security and product gates

### Action broker

The optional action-broker design remains a security gate for networked or
credentialed command workflows. See
docs/ACTION_BROKER_ARCHITECTURE.md.

- [x] Bounded, authenticated, action-name-based IPC and daemon routing are
      implemented through the standalone broker service. Named actions fail
      closed when the broker is unavailable; direct commands remain a separate
      explicitly configured path.
- [x] Broker-side executable ownership, permission, working-directory, timeout,
      environment, output, and delegated cgroup v2 descendant cleanup are
      implemented.
- [x] The packaged broker service has an independent systemd sandbox with
      explicit no-network (`AF_UNIX` only), read-only-home, and restricted
      filesystem policy; its contract is tested in CI.
- [ ] Extend per-action isolation beyond the initial Landlock filesystem
      profiles. Packaged broker actions now run with Landlock read/write
      grants; profiles fail closed when enforcement is unavailable. An
      optional per-action seccomp rule now blocks IP/packet/netlink socket
      creation and io_uring setup while allowing AF_UNIX; a child-process
      regression verifies the filter through the ActionExecutor. The packaged
      service still denies IP networking globally. An opt-in device-access
      profile blocks ioctl, Unix-socket descriptor receipt, device-node
      creation, and rejects inherited log output; its child-process regression
      runs through ActionExecutor. This is not a private device namespace, and
      device nodes nested inside explicitly granted directories are not
      classified by type. `PrivateDevices=yes` or equivalent, broader
      action-specific syscall sets, and supported-host verification remain
      open. Same-UID software remains outside the broker IPC trust boundary;
      custom broker launches still need service-level controls for stronger
      containment.
- [x] Optional execution audit logging has bounded rotation, privacy-preserving
      records, queue and persistence-failure reporting, and tests. Operational
      deployment and lifecycle certification remain release work.
- [x] Daemon policy routing fails closed for named actions when the broker is
      unavailable; the managed service lifecycle still needs certification.

### Distribution and release evidence

- [x] Publish installable release assets. Since 1.3.6 every release carries
      x86_64 and aarch64 archives, a `.deb`, an `.rpm`, source and vendored
      source archives, checksums and build provenance. No route is
      production-certified yet, so the Release workflow skips the
      real-compositor certification job and the release notes say the build
      is not compositor-certified; once a route in
      `tests/certification/compositor-matrix.json` requires production
      certification, that job gates the release again. Launchpad
      source-package synchronization is a separate workflow and does not
      publish GitHub release assets.
- [ ] Copr: the spec and `scripts/copr-srpm.sh` build Fedora packages with a
      distinct RPM release per build, but no Copr project exists yet.
- [ ] Keep GitHub, Debian/Launchpad, RPM, Arch, and AppStream metadata
      synchronized for each release.
- [ ] Publish only artifacts that pass the vendored offline-build checks.
- [ ] Track package availability and certification status separately.
- [ ] Add release/upgrade smoke tests for supported distributions. CI's
      `package-smoke` job installs the built `.deb` on Ubuntu 26.04 (the
      build host's series; its glibc floor rules out 24.04 and Debian 13)
      and the `.rpm` on Fedora, checks shared-library resolution,
      versions, user units and example validation, reinstalls, and removes
      the package. It also upgrades from 1.3.2 packages rebuilt from that
      tag. Open: upgrade from the packages actually published with 1.3.6,
      rather than a rebuild.

## Product roadmap

Shipped in the current cycle: trigger aliases, `wayexpand explain`,
capability-aware template variables (includes, allowlisted env, opt-in
clipboard), interactive form snippets, local usage statistics and a trigger
risk analyzer, Git library sync, and signed organization packs.

Still open:

- [ ] **Next after compositor certification:** cross-desktop application
      identity so app-filtered snippets,
      Quick Picker direct insertion, and form return-to-origin work on every
      desktop. Shipped: KWin scripting on KDE Plasma and the bundled GNOME
      Shell extension on GNOME 45+ (`crates/backend-gnome-window`), and
      compositor IPC adapters for Sway and Hyprland
      (`crates/backend-ipc-window`; Sway runs in the headless CI session,
      Hyprland in the developer-run nested `scripts/test-hyprland-e2e.sh`).
      labwc uses `wlr-foreign-toplevel-management`
      (`crates/backend-toplevel-window`), as does Wayfire. Open: river on
      that tracker, and a Hyprland CI gate (Hyprland
      needs a DRM device to run headless). Missing identity must keep
      failing closed.
- [x] Publish a canonical `route_id` in daemon status (schema 11); the GUI
      resolves route contracts from that ID instead of reconstructing routes
      from `source`/`backend`.
- [x] Complete the shared immutable `ValidatedConfig` pipeline. The snapshot
      now retains the exact source config, resolved organization policy,
      normalized IDs, effective triggers, parsed app filters/form fields,
      template variable metadata, snippet library, and parsed hotkeys. The
      engine retains it and daemon reload builds the engine from the validated
      snapshot; GUI preview uses the same validator through engine creation.
      Runtime host restrictions remain a separate overlay. Validation now
      compiles every replacement once and the engine renders the compiled
      template; the compiled and streaming renderers share one variable
      parser and evaluator, with a parity test. `crates/core/tests/snapshot_consistency.rs`
      checks that the daemon's fleet merge, a saved-and-reloaded copy, and
      direct engine construction expand a layered library identically.
- [x] Named full-config profiles support CLI create/list/switch/remove,
      checkpointing on switch and daemon reload. The GUI now lists validated
      profiles and can create or switch them asynchronously, preserving its
      unsaved-edit confirmation and reloading the open library. Still open:
      hotkey switching, profile-specific snippet layers, and per-profile
      rollback history. Exact per-application assignments load asynchronously
      on focus changes and pause matching until validation succeeds.
- [ ] Broader imports (partial: static AutoKey phrase trees import with
      unsupported behavior disclosed; TextExpander, aText, and CSV remain).
- [x] Form snippets through IBus: completions are bound to the originating
      input context and require surrounding-text verification (non-atomic,
      uncertified).
- [x] A GUI form-field builder inserts validated text, dropdown, and date
      markers at the replacement editor's selection. Advanced rules can still
      be edited directly in the marker; form previews and final saves continue
      through the shared template validator.
- [ ] Richer forms. Shipped: required fields, length limits, choice defaults
      and date fields. Open: clipboard defaults, conditional fields, a date
      picker, and per-field history. Required fields now drive named broker
      actions with enum/text schemas and fixed argv slots. The snippet editor
      displays the selected action's schema and diagnoses missing/extra fields,
      dropdown values, and known length mismatches; the broker remains
      authoritative at runtime. A broker-policy editor and richer
      field-to-parameter mapping remain open.
- [ ] Signed team-pack registry: local `pack search` now discovers versioned
      packs in an offline Git checkout and discloses signer status, review
      metadata, capabilities, commands, and hotkeys. `pack diff`, staged
      `pack install`, `pack rollback`, and `pack verify` use existing signer
      policy. The GUI can review local pack contents and diffs, disclose signer
      and capability status, require action consent, and install only the
      reviewed fingerprint; rollback shows the exact backup version, signer,
      content, and diff, binds confirmation to the backup fingerprint, and asks
      separate consent before restoring commands or hotkeys. `pack
      lock`/`lock --check`, `pack outdated`,
      `pack update`, and `pack sync --lock` pin, verify, and update installed
      packs against a catalog by content fingerprint. Still open:
      organization/private registry transport, installed-pack update
      discovery/review in the GUI, and centralized pack governance. The GUI
      can search checked-out catalogs offline, disclose signer identity and
      capabilities, and send a candidate into the existing fingerprint-bound
      content and diff review.
- [ ] Repository-backed snippet libraries now support private local Git
      checkouts, branch selection, offline catalog search, and removal. Pack
      installs still use signer policy and fingerprint-bound review. Open:
      signed-commit verification, refresh/update workflow with reviewed diffs,
      rollback of source revisions, and audit history.
- [x] Parameterized broker actions validate enum and bounded text values
      against a per-action schema, replace complete fixed argv slots, and
      accept values from required named forms. Parameterized actions refuse
      shell and language-interpreter executables; no free-form interpolation.
- [ ] Extend evdev keyboard-layout providers beyond KDE/KWin and certify layout
      switching, modifiers, Unicode, and active-application policy on real desktops.
- [ ] Real external IME/preedit cooperation (see section 6).

Ideas from a comparison with SnipExpand (2026-12-18). Each is checked
against the current code; design them independently rather than porting.

- [ ] **Application tests in disposable VMs.** QEMU/KVM images (Ubuntu and
      Fedora GNOME, KDE Plasma, Hyprland, Sway, COSMIC) that install the real
      packages and check exact UTF-8 output, multiline text, cursor placement,
      undo, reloads and repeated expansions in Firefox, Chromium, an editor
      and a terminal editor. The current harnesses test protocols with test
      clients, not the applications people use. A release could require a
      passing run for its exact commit.
- [ ] **Fcitx5 bridge lifecycle.** WayExpand already talks to a Fcitx5
      direct-commit bridge (`crates/backend-libei/src/fcitx5.rs`), but the
      user must install the bridge separately, and only the libei route uses
      it. Detect Fcitx5, check that a compatible bridge is loaded, report it
      in setup, and make it usable from every output route under the same
      focus and replacement checks. This does not change GNOME's IBus limits.
      Detection and reporting are done (`wayexpand doctor`, text and JSON);
      using the bridge from the other output routes remains.
- [ ] **Persistent Unicode keymaps.** Build the virtual-keyboard keymaps for
      the library's characters when a configuration loads, instead of
      checking or uploading one during an expansion. Benchmarked on
      2026-12-19 and deferred: building a generated keymap takes under
      0.1 ms, and libxkbcommon compiles one in about 1 ms whatever its size
      (0.97 ms for 10 characters, 1.23 ms for 230), so an upload costs
      about 2 ms (compositor and client), less than one paced keystroke
      (12 ms). Revisit only if a client is shown to mishandle keymap
      changes during output.
- [ ] **Keys typed during an expansion (evdev only).** Holding back and
      replaying physical keys with `EVIOCGRAB` while text is inserted. Only
      as an explicit opt-in, with bounded queues, focus fencing, timeout
      recovery and fault-injection tests: a grab can leave a keyboard
      unresponsive, modifiers stuck, or replay keys into the wrong window.
      The input-method routes stay preferred.
- [ ] **Regex triggers with named captures** (for example
      `;ssh:(?P<host>...)` → `ssh {{capture:host}}`). `MatchMode` has only
      `Immediate` and `WordBoundary`. Keep the trie for literal triggers and
      add a separate, bounded regex path with explicit precedence, capture
      validation and refusal of ambiguous matches.
- [ ] **Snippet groups** that can be switched on and off independently of
      the active profile (`wayexpand group list/enable/disable/toggle`),
      fitting the pack catalog.
- [ ] **Coding-agent skill and editor schemas.** An installed `SKILL.md`
      that teaches agents to create, validate, import and diagnose snippets
      without injecting text or running commands, and JSON schemas for TOML
      completion in editors (beyond `wayexpand schema`).
- [x] **Espanso Hub packages** (`wayexpand pack inspect|install
      espanso:<name>`) through the existing strict Espanso importer and pack
      validation. Of the 201 packages in the hub at the time, 124 convert
      (93 without leaving anything out); the rest need scripts, shell
      commands, the clipboard or forms with dynamic variables, or exceed the
      10,000-snippet or size limits.
- [x] **Espanso Hub compatibility in search results.** Search shows kept
      and left-out counts and the main reasons, computed once per hub copy.
      Of the 192 packages a hub copy holds (9 of 201 exceed the download
      limits), 128 convert, 93 fully.
- [ ] **Time zones in date variables** (`{{date:%H:%M|tz=UTC}}`, IANA
      names). Date variables use local time only today.
- [ ] **Omarchy integration.** Diagnosis is in: when another input method
      such as Omarchy's Fcitx5 holds the seat, the daemon records
      `input_method_unavailable` and `wayexpand why` reports
      `WX-IM-TAKEN-001`, and TROUBLESHOOTING.md covers Omarchy. Still to do:
      a test on a real Omarchy install.

Keep, where SnipExpand differs: app exclusions fail closed when the focused
application is unknown (SnipExpand allows the expansion), capture stays
multi-backend rather than global evdev, and organization policy, signed
packs, the action broker and output-uncertainty recovery stay.

## Maintainability

Not release blockers; they keep 2.0 tractable.

- [ ] Continue splitting oversized modules: `core/src/engine/mod.rs`,
      `core/src/config.rs` (model, limits, validation, templates, storage,
      migration), `backend-libei/src/lib.rs` (connection, portal, token,
      keymap, text, keyboard fallback, injector), `gui/src/app/editor.rs`,
      `backend-input-method/src/lib.rs`, and `backend-ibus/src/lib.rs`.
- [ ] Move GUI strings out of the Rust `lang.rs` match tables into a
      data-driven format before adding languages. Partly done: 751 plain
      strings and 80 strings with named placeholders are in
      `crates/gui/locales/{en,de,id}.toml` with build-time key and
      placeholder checks; named placeholders may be reordered by
      translators. Strings selected by other values (for example next-step
      problems) or assembled from several parts remain in
      `crates/gui/src/lang/*.rs`.

## Maintenance principles

- Keep this file limited to incomplete work and measurable exit criteria.
- Put completed work and superseded plans in the changelog or archive.
- Update docs/SUPPORT_MATRIX.md only when reproducible evidence changes.
- Never describe an experimental backend as certified without exact test
  evidence.

## References

- docs/SUPPORT_MATRIX.md — current support status
- docs/CERTIFICATION_MATRIX.md — backend selection and compositor evidence
- docs/CERTIFICATION.md — certification procedure
- docs/INTEGRATION_TESTING.md — integration tests
- docs/COMPATIBILITY.md — stable contracts
- docs/PACKAGING.md — distribution guidance
