# Production acceptance checklist

This checklist is release evidence, not a claim that every item is currently
complete. A checked item must have a code path, automated test, or preserved
artifact linked in the release notes. Desktop-session items require real
session evidence; unit tests alone do not satisfy them.

## Security

- [x] Protect the default branch with required successful CI checks, pull
      requests, resolved review conversations, and force-push/deletion
      restrictions. Verify a failing required check blocks merge. See
      [REPOSITORY_GOVERNANCE](REPOSITORY_GOVERNANCE.md). Active since
      2026-10-31; probe PR #37 with a failing required check was `BLOCKED`.
- [x] Document and enforce an acceptable backend policy. Recommended setup
      excludes evdev; organization policy can restrict allowed backends.
      See [BACKENDS](BACKENDS.md), [ORGANIZATION_POLICY](ORGANIZATION_POLICY.md),
      and `wayexpand setup`.
- [x] Require explicit acknowledgement for evdev's missing sensitive-field
      signal. See [BACKENDS_SENSITIVE_FIELDS](BACKENDS_SENSITIVE_FIELDS.md).
      The local consent marker remains per-machine, and the GUI's persistent
      route indicator uses live daemon status to distinguish verified,
      unavailable, and unknown sensitive-field signals.
- [x] Verify broker socket ownership, permissions, trusted ancestors, socket
      identity, bounded frames, peer identity, and action policy in automated
      tests. See `crates/action-broker/src/ipc.rs` and `path_security.rs`.
- [ ] Demonstrate safe behavior on unexpected focus changes in real desktop
      sessions.

## Correctness

- [x] Keep automatic replacement unavailable by default on routes without an
      atomic replacement contract. A verified-surrounding-text check alone
      does not prevent concurrent input from interleaving between erase and insertion.
      The trigger remains intact when the daemon refuses, and Quick Picker
      offers clipboard/manual paste unless the target identity is exact and
      replacement is atomic. A non-atomic route can be promoted only after it
      passes the real-session target-integrity gate below. The explicit legacy
      compatibility setting is an experimental override for typed triggers;
      it never makes Quick Picker use non-atomic output.
- [x] Keep paced keysym output bounded by a short default and preview route
      strategy. The planner recommends atomic verified replacement first,
      otherwise native text commit only under explicit compatibility consent,
      paced keystrokes only within the configured `keystroke_max_chars` limit
      (8 characters, about 100 ms, by default), and clipboard/manual paste
      when the active route cannot meet those conditions. A user can raise
      this limit after reviewing the non-atomic interruption and partial-write
      risks; the setting is an explicit tradeoff, not certification evidence.
      A configured terminal clipboard-paste route can submit a longer payload
      as one paste operation, but trigger deletion remains non-atomic and
      requires the same compatibility consent and focus checks. Longer
      replacements without that route use clipboard/manual paste. The
      throughput estimate is not certification evidence.
- [ ] Pass a compositor-specific integration matrix. See
      [CERTIFICATION_MATRIX](CERTIFICATION_MATRIX.md).
- [ ] Record zero unintended deletions, duplicate insertions, or wrong-window
      injections across the complete supported-client regression corpus.
- [ ] Pass partial-insertion fault-injection tests against every approved
      output backend.
- [ ] Pass rapid-typing, Unicode, and layout-change tests for every approved
      backend/layout combination.
- [ ] Type a second trigger during a long, non-atomic replacement on each
      candidate route using certification scenario
      `second-trigger-during-nonatomic-replacement`; verify the target text is
      not corrupted and no stale trigger is expanded after the first
      transaction. A sequential event test does not satisfy this gate.
      The daemon now attempts to cancel an in-flight non-atomic transaction
      when evdev reports new physical input, polling every 2 ms while paced
      output is active, records an uncertain outcome, and quarantines the input
      instead of replaying or continuing queued output. A delayed-event unit
      regression covers the reactor polling path, but its input source is
      simulated. The monitor treats every raw key event as activity, including
      modifiers and lock keys ignored by matcher translation.
      The evdev source also watches `/dev/input` topology with inotify. A
      device-node create, remove, move, or attribute change during pending
      non-atomic output triggers an immediate rescan, and output is
      interrupted only when the rescan adds a keyboard, because only a new
      keyboard can deliver keys the monitor has not seen. Non-keyboard nodes
      (audio jacks, HDMI audio, mice), removals, and permission updates no
      longer cut a paced replacement off partway; a keyboard node that is not
      readable yet is added, and interrupts, on its following permission
      (attribute) event. A change seen while a device batch or lost slot is
      still pending interrupts without rescanning.
      Watch invalidation, unmount, read failure, and excessive event backlog
      retire the monitor instead of leaving it silently inactive.
      Unit tests verify that a non-keyboard node does not interrupt and that
      an added keyboard does, but do not verify a real keyboard hotplug
      during output.
      A separate `modifier-during-nonatomic-replacement` certification case
      now records this requirement; the headless KWin driver marks it
      unverified because it does not exercise physical capture.
      The `keyboard-hotplug-during-nonatomic-replacement` case separately
      requires reconnecting a physical keyboard while paced output is
      active. The headless driver marks it unverified because it has no
      physical input devices; monitor unit tests do not satisfy this gate.
      This is containment only: any already delivered physical keys or
      synthetic characters may leave partial text, so the target-integrity
      gate still requires a passing real-session test or refusing automatic
      replacement on that route.
      Any unknown or partial output outcome now stops the batch and quarantines
      queued evdev input even if the interruption monitor saw no new key. A
      separate `output_partial_total` counter and GUI alert call out failures
      after insertion began; uncertain output is never replayed. These changes
      reduce stale-trigger risk but do not recover already delivered text.
      The same failure was reproduced against clean commit `afdcd03633df` in
      [this report](evidence/kwin-overlap-reproduction-afdcd0363.json): 124 of
      128 replacement characters remained, the concurrent trigger was
      interleaved, and the stale second trigger expanded. Capture was simulated
      over stdin, so this does not test the evdev interruption monitor.
      The latest clean-source reproduction on commit `6ddbfa854baa` is
      [preserved here](evidence/kwin-overlap-reproduction-6ddbfa854baa.json).
      It reproduces corruption: only 124 of 128 replacement characters
      remained, the second trigger was interleaved, and stale input expanded.
      The daemon's uncertain-output counter remained zero because capture was
      simulated over stdin while the concurrent trigger was typed through an
      independent EIS session. This does not test the physical-evdev
      interruption path. The current-source reproduction against clean commit
      `0136588a3eda` is
      [preserved here](evidence/kwin-overlap-reproduction-0136588a.json): again,
      124 of 128 replacement characters remained and the stale second trigger
      expanded. The private KWin input-method-v2 probe on the same commit
      [could not find a manager/seat](evidence/kwin-input-method-unavailable-0136588a.json),
      so its four insertion, password-field, and form scenarios were
      unverified. This does not establish that input-method-v2 is unavailable
      in other KWin configurations. The prior
      [ad8f169c4402 reproduction](evidence/kwin-overlap-reproduction-ad8f169c4402.json)
      also reproduced corruption: 124 of 128 characters remained. Earlier
      reports from
      [6d18b08c1f06](evidence/kwin-overlap-reproduction-6d18b08c1f06.json)
      and [3aac97291](evidence/kwin-overlap-reproduction-3aac97291.json)
      showed the same failure. The current serialized evdev output clears matcher
      context and discards queued events through a 40 ms quiet window; the new
      input monitor attempts to stop further output at a backend checkpoint.
      Neither mechanism can stop physical input already reaching the
      application or undo partial text. The older
      [2026-10-29 report](evidence/kwin-overlap-reproduction-0803d915.json)
      and [2026-10-28 report](evidence/kwin-overlap-reproduction-2026-10-28.json)
      also record failures.
      A rerun on 2026-11-11 against commit `9da90fb36d45` (dirty worktree)
      failed. It observed only 26 acknowledged insertion units
      out of 128, with 5 erased units, interleaved text, and
      `output_partial_total=1`. The machine-readable record is
      [here](evidence/kwin-overlap-reproduction-9da90fb3.json). Capture was
      stdin-simulated, and the scenario explicitly raised the keysym limit
      from its default of 8 to 250 characters to exercise a long replacement.
      This confirms the libei output integrity failure under the opt-in long
      output setting but does not certify or falsify physical-evdev interruption
      handling.
      Keep this gate open until the current route passes the live target-integrity
      scenario with physical capture or automatic replacement is refused on
      that route. The current-source private KWin smoke report
      [9311e1e5be3f](evidence/doctor-certify-9311e1e5be3f.json) marks this
      scenario `not-tested`; it does not close the gate.
- [ ] Verify command completion never inserts into an unintended context in a
      real focus-switch test.
- [ ] Verify fail-closed behavior in password and credential fields for each
      route that claims sensitive-field protection.

## Operations

- [x] Publish the initial dated, versioned desktop certification record for
      KDE, GNOME, Sway, and Hyprland. The current release-line snapshot is
      [CERTIFICATION_MATRIX](CERTIFICATION_MATRIX.md); all four targets remain
      uncertified.
- [ ] Complete and publish physical-session certification for each target.
      Record exact compositor and WayExpand versions, route, physical keyboard,
      focused clients, screen lock/unlock, layout changes, suspend/resume,
      portal revocation, and a 72-hour session soak. Link reviewed
      machine-readable evidence for every pass and retain failures and untested
      cases. CI and headless tests do not satisfy these desktop-session checks.
- [ ] Pass crash/restart and suspend/resume tests in real user sessions.
- [x] Verify atomic upgrade and rollback under injected installer failures,
      including SIGTERM after version switching. See
      `scripts/test-install-user.sh` and `scripts/test-install-release.sh`.
- [x] Provide machine-readable diagnostic status and bounded failure counters.
      See the status schema and `docs/INTEGRATION_TESTING.md`.
- [x] Provide signed release provenance and reproducible build instructions.
      See [RELEASING](RELEASING.md) and [DEVELOPMENT](DEVELOPMENT.md).

## Performance

- [ ] Publish p50/p95/p99 insertion latency per approved backend.
- [ ] Complete a 72-hour real-desktop soak on each approved route, including
      suspend/resume, compositor reconnect, daemon restart, and configuration
      reload.
- [ ] Demonstrate stable memory, thread count, and file descriptors during
      that soak. The isolated soak harness now enforces peak RSS, descriptor,
      and thread-count growth limits; it does not replace this desktop test.
- [x] Demonstrate bounded behavior and recovery under event-queue saturation.
      Evdev and input-method event queues reset stale input and accept fresh
      input after overflow; the serialized output queue rejects excess work
      and accepts new transactions after draining. Regression tests are
      `pending_event_overflow_resets_the_queue_and_accepts_fresh_input`,
      `protocol_event_queue_is_bounded_and_fails_closed`, and
      `full_transaction_queue_rejects_excess_work_and_recovers`.

The currently open items are intentional production gates. In particular,
evdev must not be treated as approved merely because its unit starts, and
desktop-independent soak results do not substitute for compositor evidence.

## Release regression checklist

The release regression matrix from the WX-1213 audit (2026-12-13). Each item
is classified by the strongest evidence that exercises the failure it names,
not by whether related code has tests:

- **End-to-end:** a headless or real session runs the whole scenario through
  production binaries.
- **Integration:** production components run together (for example a real
  IBus daemon, a real package install, real Launchpad data), but not the full
  user scenario.
- **Unit:** the deciding logic is tested in isolation.
- **Manual only:** a procedure exists, but nothing automated runs it.
- **Untested.**

Items marked (#364), (#365) or (#367) depend on that pull request.
Headless scenario names refer to `scripts/e2e-lib.sh` (the KWin, Sway and
X11 jobs) and `scripts/test-gnome-e2e.sh` (the GNOME IBus acceptance jobs).
Headless capture is simulated over stdin, so no headless test exercises
input from a physical keyboard.

### GNOME setup

| Scenario | Coverage | Evidence | Missing |
|---|---|---|---|
| Fresh installation without IBus dependencies | Unit | Preflight `tools` check; `ibus_package_install_for` tests in `crates/backend-ibus/src/chain.rs` | A run on a fresh account with IBus absent (manual) |
| Logout and automatic continuation | Unit | Login entry and marker tests in `crates/core/src/setup_resume.rs`; the GNOME jobs re-login GNOME Shell (`extension-after-login`), not the GUI continuation | A real logout and login on a fresh account (manual) |
| Cancel and restart setup for the same configuration | Unit | `a_delayed_launch_never_touches_a_newer_pause_of_the_same_configuration`, `a_login_launch_never_continues_a_pause_that_replaced_its_own`; the CLI re-checks the transaction under its setup lock (#364) | An end-to-end cancel and re-pause |
| Concurrent setup for two configurations | Unit | `only_one_pending_setup_holds_the_login_entry`, `continuations_are_bound_to_one_configuration` | End-to-end |
| Dangling and chained configuration symlinks | Unit | `a_configuration_keeps_its_continuation_as_files_come_and_go`, `dangling_directory_links_keep_the_identity_when_their_target_appears`, `symlink_loops_resolve_to_a_stable_path_without_hanging` (#364) | End-to-end |
| Upgrade between setup pause and resume | Unit | `a_continuation_records_the_plan_it_paused_with`: a plan from another build gets the review | A real package upgrade between pause and resume |
| Missing or unknown mandatory preflight checks | Integration | `only_complete_reports_without_unfixable_problems_skip_the_review` (unit); the GNOME jobs compare a live report from a real GNOME session with `GNOME_SETUP_CHECKS` (#364) | |

### Expansion reliability

| Scenario | Coverage | Evidence | Missing |
|---|---|---|---|
| Rapid typing during non-atomic replacement | Unit | `a_later_stdin_generation_interrupts_the_live_output_checkpoint`, `observed_physical_input_cancels_output_and_drops_queued_work`; automatic replacement is off by default on non-atomic routes | Physical certification (`fast-typing`, `second-trigger-during-nonatomic-replacement`, `modifier-during-nonatomic-replacement`); headless cells report unverified by design |
| Focus changes between two windows of the same application | Unit | `focus_witness_ignores_titles_and_detects_window_changes` (same app and title, different windows), `focus_witness_never_confirms_app_only_identity_or_a_stopped_tracker`; refusal with `focus-unconfirmed` in `crates/daemon/src/assurance.rs` | End-to-end automatic expansion across two windows of one application; real-session certification covers only the Quick Picker (`picker-same-app-title-focus-isolation`) |
| German, US and French keyboard-layout switching | End-to-end | Headless `layout_multi_layout_switch`, `layout_de_*`, `layout_fr_azerty`, `layout_us_intl_*`, `layout_change_during_unicode_expansion`; GNOME `gnome-layout-de`, `gnome-layout-fr` | Physical keyboards |
| Unicode, combining characters and multiline snippets | End-to-end | Headless `unicode_exact_or_refused`, `multiline_replacement`, `terminal_paste_multiline`; GNOME `gnome-gtk-unicode`, `gnome-gtk-gtk4-unicode` | |
| Password-field transitions | End-to-end | Headless `input_method_password_field`, `input_method_pin_field`; GNOME `gnome-gtk-password`, `gnome-gtk-gtk4-password` | |
| Terminal and browser ownership transitions | End-to-end (IBus alone) | `terminal_paste_*`, `browser_expansion_does_not_paste_stale_clipboard`, GNOME `gnome-terminal-safe-passthrough`, `gnome-browser-safe-passthrough` | The IBus/evdev handoff is not implemented (both together stay disabled); its design (`docs/IBUS_EVDEV_OWNERSHIP.md`, draft #339) is checked by the model in `crates/core/src/ownership_model.rs` (#365) |
| Daemon stall, restart and delayed input replay | End-to-end (restart); unit (stall, replay) | Headless `daemon_restart`, `lifecycle_soak`; `quiet_period_rejects_already_queued_input`, `buffered_key_activity_interrupts_before_raw_backlog_translation`; output-stall and quarantine tests in `crates/daemon/src/output_health.rs` and `pending_output.rs`; the ownership model (#365) | A stalled daemon receiving real timestamped evdev input; physical certification `daemon-restart-during-typing` |

### Packaging and recovery

| Scenario | Coverage | Evidence | Missing |
|---|---|---|---|
| Install the actual released DEB and RPM packages | Integration (built packages) | CI's `Package Install Smoke` installs the packages built from each change | Installing the published release artifacts |
| Verify the PPA package build revision | Manual only | `scripts/check-ppa-revision.py` reads the commit built into the served packages (#364); on 2026-12-14 both series served `a3db9911f260` | Running it automatically, nightly and before release (needs a workflow change) |
| Filesystems without hard-link support | Unit | No hard links are used; filesystems without `RENAME_NOREPLACE` fail closed: `the_login_entry_on_filesystems_without_no_replace_renames` (#364) | A real filesystem without either |
| Interrupted autostart file publication | Unit | Written in full to a temporary file, published by one no-replace rename (#364); `an_unmanaged_entry_written_just_before_the_commit_is_never_replaced`, `removal_never_deletes_a_file_swapped_in_after_the_check` | A crash injected mid-publication |
| Recover from an unavailable runtime | Unit | `missing_extension_and_unavailable_runtime_are_reported_independently`, `daemon_schema_gate_marks_stale_and_missing_runtime_contracts_unavailable`; the GUI reports `background_runtime_unavailable` | An end-to-end test that recovery restores expansion |
| x11rb 0.14.0 backend regression tests | End-to-end | `crates/backend-x11` builds against x11rb 0.14.0; CI's `x11-e2e` runs the shared scenarios against it on every change | A real X server session |
| Core concurrency tests | Integration | The concurrent stress lane runs each package's tests three times with eight threads; the `Text file busy` failure is fixed in #367 | |

### Profiles, forms and pause (WX-1231G)

| Scenario | Coverage | Evidence | Missing |
|---|---|---|---|
| An outside edit to the active profile's saved copy (a sync tool, a second editor) | Integration | `an_outside_edit_to_the_active_checkpoint_is_kept`: the edit is kept as `<profile>-edited-<time>` before the checkpoint replaces it (#550) | A real sync tool |
| A switch killed at each step | Integration (the real binary, aborted) | `a_switch_killed_at_any_step_never_overwrites_a_profile`, `an_ambiguous_interrupted_switch_keeps_every_copy` (#550) | Power loss on a real disk |
| A failing commit primitive during a switch | Integration (core's real commit, one primitive failing) | `a_switch_whose_commit_fails_is_told_apart_and_settled`: exchange failure, rollback after an outside edit, failed rollback, failed directory sync (#552) | A real disk returning EIO or ENOSPC |
| Profile actions offered only when they would go ahead | Integration and unit | `list_reports_whether_a_change_would_go_ahead`, `a_list_judged_across_a_change_is_unknown`, GUI `a_list_that_blocks_changes_disables_them`, `a_list_that_fails_withdraws_profile_changes` (#551) | A GUI session |
| Every form outcome raises the completion notifier and leaves no form open | Integration (a real helper process, core only) | `every_form_outcome_wakes_the_host_and_resets` (#553) | |
| A form without a result inserts nothing, and the next one is delivered once | Integration (the real completion pump on a private bus) | `a_form_without_a_result_emits_nothing_and_the_next_one_is_delivered` (#553) | A real form dialog with a real IBus context; another completion parked behind an open form, which only `a_completion_during_an_open_form_is_parked_not_polled` covers, with the form simulated |
| Pause and resume while a form is open | Unit | `a_pause_and_resume_while_a_form_is_open_revokes_it`, `a_revoked_form_never_sends_its_broker_action`, `a_routing_pause_during_a_form_excursion_keeps_the_form` | A real desktop session |

#### User-run desktop check

The headless jobs cannot stand in for a desktop. To check these scenarios
on your own desktop, without changing anything installed, note your
distribution, desktop and version, then:

1. `wayexpand version`, `wayexpand status` and `wayexpand ibus` (on GNOME
   or KDE with IBus): record the route they report.
2. Profiles, in a new scratch directory with harmless sample snippets, so
   your own library and profiles are not touched. In one terminal:

   ```sh
   check=$(mktemp -d)    # private to you; its name is new
   printf '[[expansion]]\ntrigger = ";check"\nreplacement = "ok"\n' > "$check/expansions.toml"
   chmod 600 "$check/expansions.toml"
   wayexpand profile create test-a "$check/expansions.toml"
   echo '# edited by hand' >> "$check/profiles/test-a.toml"
   wayexpand profile create test-b "$check/expansions.toml"
   wayexpand profile list "$check/expansions.toml"
   ```

   Expected: the second `create` prints a `note:` that the edited version was
   kept as profile `test-a-edited-<time>`, and the list shows it. Then remove
   the directory: `echo "$check"` should print the new directory under `/tmp`;
   if it does, run `rm -r -- "$check"`.
3. Forms: type a snippet with `{{field:...}}` in a text editor. While the
   form is open, run `wayexpand pause` and then `wayexpand resume`, then
   submit the form. Expected: nothing is inserted. Type the trigger again
   and submit: the text is inserted once, in the editor. If anything goes
   wrong in between, run `wayexpand resume`; `wayexpand status` then shows
   whether expansion is still paused.
4. Attach `wayexpand support-bundle` output with the
   result of each step: passed, failed, or not tested. It is redacted, but
   read it before you share it.
