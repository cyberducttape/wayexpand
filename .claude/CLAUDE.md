# CLAUDE.md

> Developer-only guidance for Claude Code. This file is not product
> documentation and is intentionally excluded from the public documentation
> hierarchy.

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Commands

System deps: `libwayland-dev libxkbcommon-dev pkg-config` (Debian/Ubuntu).

**Offline builds (optional):**
For offline builds without network access, generate vendored dependencies locally:
```sh
cargo vendor vendor/ > .cargo/config.toml
```
This creates a `vendor/` directory (ignored by git). With the generated source
replacement config, builds work without network access. A normal clone uses
crates.io and does not require `vendor/`.

**Standard development:**
```sh
cargo build --locked --workspace
cargo test --locked --workspace
cargo test --locked -p wayexpand-core app_filter      # tests whose name contains "app_filter"
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings   # CI also runs this with --release
```

Cargo.lock is committed and authoritative. When adding or bumping dependencies, Cargo.lock
is updated automatically. For offline builds, re-run `cargo vendor vendor/ > .cargo/config.toml` locally.

Clippy results can be stale from the build cache; `touch` a changed crate's `src/lib.rs`/`main.rs` before trusting a clean run.

Package names differ from directory names: `crates/cli` is package `wayexpand` (binary `wayexpand`); the others are `wayexpand-core`, `wayexpand-daemon`, `wayexpand-ui`, `wayexpand-gui`, and `wayexpand-backend-*`.

`crates/e2e` (`wayexpand-e2e`) holds the headless harness helpers; run them with `scripts/test-kwin-e2e.sh` and `scripts/test-sway-e2e.sh` (CI's `kwin-e2e` and `sway-e2e` jobs run them too). Scenarios are shared in `scripts/e2e-lib.sh`. The helpers and scripts are also packaged under `libexec/wayexpand-certification/` for `wayexpand doctor --certify`. Each starts its own private compositor (and, for KWin, D-Bus) and never touches the desktop session. `scripts/test-ibus-e2e.sh` (CI's `ibus-e2e`) drives the IBus engine through a private, real ibus-daemon with `wx-e2e-ibus`; run it after any change to `crates/backend-ibus`, since its unit-test harness cannot catch protocol mismatches with real IBus. `scripts/test-hyprland-e2e.sh` runs the same scenarios in a private Hyprland nested in your Wayland session (developer-run only; Hyprland cannot run headless without a GPU); `scripts/test-cosmic-e2e.sh`, `scripts/test-niri-e2e.sh`, `scripts/test-labwc-e2e.sh` and `scripts/test-wayfire-e2e.sh` do the same with cosmic-comp, niri, labwc and Wayfire (`COSMIC_COMP=` / `NIRI=` / `LABWC=` / `WAYFIRE=` for a build that is not installed). `scripts/test-gnome-e2e.sh` (CI's `gnome-e2e`) runs the GNOME Shell extension in `gnome-extension/` and `crates/backend-gnome-window` in a private headless GNOME Shell (needs `gnome-shell` installed); the extension's JavaScript is checked by nothing else. `scripts/test-x11-e2e.sh` (CI's `x11-e2e`) runs the scenarios in a private Xvfb with a stand-in window manager (`wx-e2e-x11-focus`).

Script-level checks run in CI (`.github/workflows/ci.yml`): `scripts/test-release.sh`, `smoke-daemon.sh`, `test-doctor.sh`, `test-ui.sh`, the `test-install-*.sh` scripts, `shellcheck scripts/*.sh`, and `systemd-analyze verify` on the units in `systemd/`.

## Architecture

- `wayexpand-core` is the engine and has no backend dependencies. `ExpansionEngine::process(InputEvent)` returns `ExpansionResult`s. Matching is a reversed char trie (`matcher.rs`) over a bounded rolling buffer; `propagate_case` works by inserting case variants as extra triggers. `backend.rs` defines the `InputSource`, `TextInjector` and `WindowTracker` traits and `discover_backends()`, which is an environment-only guess (env vars, `/dev` nodes). It never talks to the compositor.
- Backends are separate crates implementing those traits: input-method-v2 (capture and output), evdev (capture only; explicit `/dev/input` authorization, with active-seat uaccess by default and the `input` group as a legacy fallback), libei and wlroots virtual-keyboard (output only), KWin scripting over D-Bus (window tracking on KDE), a bundled GNOME Shell extension in `gnome-extension/` read by `crates/backend-gnome-window` (window tracking on GNOME 45+), Sway/Hyprland/niri compositor IPC in `crates/backend-ipc-window` (window tracking there; niri's JSON protocol is implemented directly because `niri-ipc` is GPL), COSMIC's toplevel protocols in `crates/backend-cosmic-window` (bindings generated from vendored XML; cosmic-protocols on crates.io is GPL, so never depend on it), and `wlr-foreign-toplevel-management` in `crates/backend-toplevel-window` (window tracking on labwc and Wayfire; its instance IDs are per process, so it has no fresh cross-connection focus check), and `crates/backend-x11` on X11 (EWMH window tracking, XTEST output, and an XKB layout source that refuses when it disagrees with the server's key mapping; X11 is detected before any desktop name). On Sway, Hyprland, COSMIC, niri, labwc and Wayfire, which offer clients no EIS server, input-method-v2 passes unsupported keys through a virtual keyboard on its own Wayland connection instead of libei. `WindowTrackerKind` in backend-selection picks the tracker by desktop for the daemon, CLI and GUI. The shared resolver makes a conservative automatic choice when possible; explicit `--source=` / `--backend=` overrides remain available, and `wayexpand setup` selects a policy-aware compatibility mode.
- `wayexpand-daemon` runs the event loop. The control socket (`control.rs`) runs on its own thread and talks to the loop through atomics; `reload.rs` watches the config and swaps it only after the new one validates.
- `wayexpand` (CLI), `wayexpand-ui` (crossterm TUI) and `wayexpand-gui` (egui) are front ends that use the core directly. The CLI's `doctor` also runs live protocol probes from the backend crates.

## Conventions that aren't obvious from the code

- **Fail closed.** An `app_filter` snippet with no known window, or a word-boundary trigger whose preceding context was evicted, must not match. `app_filter` values are parsed into `AppFilter` operators: bare values and `app_id_exact:` match the normalized app ID exactly, `app_id_glob:` globs it, and neither ever falls back to the window title. Only an explicit `title_contains:` reads the (user-editable) title; it is weak, rejected in safe mode unless `allow_weak_app_filters` is set, and disabled by `disable_title_matching`.
- **State compatibility precisely.** Docs and `doctor` must not claim a backend works without evidence (see `docs/SUPPORT_MATRIX.md`, promotion policy).
- **CLI exit codes come from typed error categories.** `CliErrorKind` carried by `CliError` in `crates/cli/src/main.rs` assigns stable exit codes independently of human-facing error wording. Exit codes and JSON output are a documented contract in `docs/COMPATIBILITY.md`, with contract tests in the CLI's test module.
- **Errors must not leak snippet content.** Use `ConfigError::safe_summary()` in user-facing output; `scripts/test-doctor.sh` checks for leaks.
- Open work and known bugs are tracked in `docs/ROADMAP.md`.

## Packaging

- The Ubuntu PPA is built by a Launchpad recipe from a vendored source upload;
  a clean Git checkout is not sufficient because Launchpad builders do not
  have reliable crates.io access. Pushing to `origin` alone does not update it.
- `debian/rules` overrides `dh_clean` with `-X.orig`, because vendored crates' `Cargo.toml.orig` files are checksummed and dh_clean would delete them.
- Versions must match across `Cargo.toml`, `debian/changelog`, `PKGBUILD` and the RPM spec (`scripts/prepare-release.sh`, `docs/RELEASING.md`).
