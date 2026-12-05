#!/bin/sh
set -eu

# Debug environment for CI troubleshooting
if [ -n "${CI:-}" ]; then
    echo "CI environment detected. System info:"
    echo "  TMPDIR=${TMPDIR:-unset}"
    echo "  GITHUB_WORKSPACE=${GITHUB_WORKSPACE:-unset}"
    echo "  HOME=$HOME"
    echo "  PWD=$PWD"
    df -h / 2>/dev/null | head -2 || true
fi

project_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
# Ensure TMPDIR is set for mktemp; some CI runners don't set it, and mktemp
# fails silently or behaves unexpectedly without it.
: "${TMPDIR:=/tmp}"
export TMPDIR
if ! test_root=$(mktemp -d "${TMPDIR}/wayexpand-install-test.XXXXXX" 2>&1); then
    echo "error: mktemp failed: $test_root (TMPDIR=$TMPDIR)" >&2
    exit 1
fi
trap 'rm -rf "$test_root"' EXIT INT TERM
# Never reach the invoking user's real systemd manager or session bus, even
# where a test leaves systemctl unstubbed: any real `systemctl --user` then
# fails instead of stopping or disabling the developer's own services.
isolated_runtime="$test_root/runtime"
mkdir -m 0700 "$isolated_runtime"
export XDG_RUNTIME_DIR="$isolated_runtime"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$isolated_runtime/bus"
# Keep Cargo's dependency cache from the invoking environment. The test
# deliberately changes HOME to isolate user-installed files; without this,
# Cargo also looks in a fresh empty home and clean CI runners fail before the
# installer can be exercised.
cargo_home=${CARGO_HOME:-"$HOME/.cargo"}
export CARGO_HOME="$cargo_home"
# Keep rustup's managed toolchains outside the fixture homes. Each installer
# invocation intentionally changes HOME to test isolation; without a stable
# RUSTUP_HOME, rustup downloads the same pinned toolchain into every fixture
# and Cargo rebuilds the release payload for each toolchain copy.
rustup_home=${RUSTUP_HOME:-"$HOME/.rustup"}
export RUSTUP_HOME="$rustup_home"
# Reuse the target directory populated by earlier CI checks when the caller
# did not provide one. This keeps the installer test focused on installation
# behavior instead of recompiling the entire GUI dependency graph from zero.
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-"$project_dir/target"}"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"

mkdir -p "$test_root/home" "$test_root/config"
chmod 0700 "$test_root/config"

# The immutable install identity must change for any staged asset, including
# edits that do not alter Cargo's commit-stamped binary version.
payload_a="$test_root/staged payload a"
payload_b="$test_root/staged payload b"
for payload in "$payload_a" "$payload_b"; do
    mkdir -p "$payload/bin" "$payload/systemd" "$payload/desktop" "$payload/ibus"
    printf '%s\n' 'binary' >"$payload/bin/wayexpand"
    printf '%s\n' 'service' >"$payload/systemd/wayexpand.service"
    printf '%s\n' 'desktop' >"$payload/desktop/wayexpand.desktop"
    printf '%s\n' 'ibus' >"$payload/ibus/wayexpand.xml"
done
identity_a=$("$project_dir/scripts/hash-install-payload.sh" "$payload_a")
identity_a_repeat=$("$project_dir/scripts/hash-install-payload.sh" "$payload_a")
[ "$identity_a" = "$identity_a_repeat" ]
printf '%s\n' 'modified service' >"$payload_b/systemd/wayexpand.service"
identity_b=$("$project_dir/scripts/hash-install-payload.sh" "$payload_b")
[ "$identity_a" != "$identity_b" ]

# Invalid enablement options must fail before Cargo is invoked or any files
# are created under the selected home.
if HOME="$test_root/home" XDG_CONFIG_HOME="$test_root/config" \
    "$project_dir/scripts/install-user.sh" --enable >/dev/null 2>&1; then
    echo 'installer accepted --enable without --service' >&2
    exit 1
fi
[ ! -e "$test_root/home/.local" ]

# Existing directories at file destinations must be rejected before the active
# version is switched. Cover executable, service, and desktop destinations.
for collision in bin service dropin desktop; do
    collision_home="$test_root/collision-$collision"
    collision_config="$test_root/collision-config-$collision"
    collision_data="$test_root/collision-data-$collision"
    case "$collision" in
        bin) collision_target="$collision_home/.local/bin/wayexpand" ;;
        service) collision_target="$collision_config/systemd/user/wayexpand-input-method.service" ;;
        dropin) collision_target="$collision_config/systemd/user/wayexpand-input-method.service.d/10-xdg-paths.conf" ;;
        desktop) collision_target="$collision_data/applications/wayexpand.desktop" ;;
    esac
    mkdir -p "$(dirname "$collision_target")"
    mkdir "$collision_target"
    if HOME="$collision_home" XDG_CONFIG_HOME="$collision_config" XDG_DATA_HOME="$collision_data" \
        "$project_dir/scripts/install-user.sh" >"$test_root/collision-$collision.log" 2>&1; then
        printf '%s\n' "user installer accepted a directory at its $collision destination" >&2
        exit 1
    fi
    grep -F "installation target is a directory: $collision_target" "$test_root/collision-$collision.log" >/dev/null
    [ ! -e "$collision_home/.local/lib/wayexpand/current" ]
done

HOME="$test_root/home" \
XDG_CONFIG_HOME="$test_root/config" \
"$project_dir/scripts/install-user.sh"

[ -x "$test_root/home/.local/bin/wayexpand" ]
[ -x "$test_root/home/.local/bin/wayexpand-daemon" ]
[ -x "$test_root/home/.local/bin/wayexpand-action-broker" ]
[ -x "$test_root/home/.local/bin/wayexpand-ui" ]
[ -x "$test_root/home/.local/bin/wayexpand-gui" ]
[ -x "$test_root/home/.local/bin/wayexpand-ibus" ]
[ -L "$test_root/home/.local/lib/wayexpand/current" ]
[ -x "$test_root/home/.local/lib/wayexpand/current/bin/wayexpand-daemon" ]
[ ! -e "$test_root/home/.local/lib/wayexpand/current/libexec/wayexpand-certification" ]
first_build=$(readlink "$test_root/home/.local/lib/wayexpand/current")

# Fail immediately after the version pointer is switched. The installer must
# restore the old pointer, or remove it on a fresh installation, rather than
# leave an incomplete install active.
mkdir -p "$test_root/failed-home/.local"
printf '%s\n' 'not a directory' >"$test_root/failed-home/.local/bin"
if HOME="$test_root/failed-home" XDG_CONFIG_HOME="$test_root/failed-config" \
    "$project_dir/scripts/install-user.sh" >/dev/null 2>&1; then
    printf '%s\n' 'user installer unexpectedly succeeded with an invalid bin path' >&2
    exit 1
fi
[ ! -e "$test_root/failed-home/.local/lib/wayexpand/current" ]
[ ! -L "$test_root/failed-home/.local/lib/wayexpand/current" ]

# Terminate the installer with SIGTERM as soon as it reaches the first
# post-switch install command. The signal handler must enter the same rollback
# path as an ordinary nonzero exit.
signal_home="$test_root/signal-home"
signal_config="$test_root/signal-config"
signal_bin="$test_root/signal-bin"
mkdir -p "$signal_bin"
cat >"$signal_bin/install" <<'EOF'
#!/bin/sh
if [ "$1" = '-d' ] && [ "$2" = '-m' ] && [ "$4" = "$HOME/.local/bin" ]; then
    kill -TERM "$PPID"
    exit 0
fi
exec /usr/bin/install "$@"
EOF
chmod 0755 "$signal_bin/install"
if PATH="$signal_bin:$PATH" HOME="$signal_home" XDG_CONFIG_HOME="$signal_config" \
    "$project_dir/scripts/install-user.sh" >/dev/null 2>&1; then
    printf '%s\n' 'user installer unexpectedly survived SIGTERM after the version switch' >&2
    exit 1
fi
[ ! -e "$signal_home/.local/lib/wayexpand/current" ]
[ ! -L "$signal_home/.local/lib/wayexpand/current" ]

# An existing directory whose contents no longer match its digest must never
# be activated as if it were the immutable build it claims to represent.
staged_daemon="$test_root/home/.local/lib/wayexpand/$first_build/bin/wayexpand-daemon"
cp "$staged_daemon" "$test_root/wayexpand-daemon.backup"
printf '%s\n' 'tampered payload' >>"$staged_daemon"
if HOME="$test_root/home" XDG_CONFIG_HOME="$test_root/config" \
    "$project_dir/scripts/install-user.sh" >/dev/null 2>&1; then
    printf '%s\n' 'user installer accepted a modified immutable version directory' >&2
    exit 1
fi
[ "$(readlink "$test_root/home/.local/lib/wayexpand/current")" = "$first_build" ]
cp "$test_root/wayexpand-daemon.backup" "$staged_daemon"

# A second source identity with the same Cargo package version must activate
# its own staged files rather than silently reusing the first build directory.
case "$("$CARGO_TARGET_DIR/release/wayexpand" --version)" in
    *-dev+*)
        HOME="$test_root/home" \
        XDG_CONFIG_HOME="$test_root/config" \
        WAYEXPAND_BUILD_SHA=install-test-next \
        "$project_dir/scripts/install-user.sh"
        second_build=$(readlink "$test_root/home/.local/lib/wayexpand/current")
        [ "$second_build" != "$first_build" ]
        [ -x "$test_root/home/.local/lib/wayexpand/$first_build/bin/wayexpand-daemon" ]
        [ -x "$test_root/home/.local/lib/wayexpand/$second_build/bin/wayexpand-daemon" ]
        ;;
    *)
        # Exact tagged builds use a stable release identity and are expected
        # to be idempotent when installed repeatedly.
        [ -x "$test_root/home/.local/lib/wayexpand/$first_build/bin/wayexpand-daemon" ]
        ;;
esac
# IBus never reads per-user component directories; setup installs it.
[ ! -e "$test_root/home/.local/share/ibus/component/wayexpand.xml" ]
[ -f "$test_root/home/.local/lib/wayexpand/current/ibus/wayexpand.xml" ]
[ -f "$test_root/home/.local/lib/wayexpand/current/share/wayexpand/installer-components.toml" ]
[ -f "$test_root/home/.local/lib/wayexpand/current/expansions.toml" ]
[ -f "$test_root/config/wayexpand/expansions.toml" ]
[ "$(stat -c '%a' "$test_root/config/wayexpand")" = 700 ]
install_report=$(HOME="$test_root/home" XDG_CONFIG_HOME="$test_root/config" \
    PATH="$test_root/home/.local/bin:$PATH" \
    "$test_root/home/.local/bin/wayexpand" install-check --json 2>/dev/null || true)
printf '%s\n' "$install_report" | python3 -c '
import json, sys
report = json.load(sys.stdin)
checks = {check["component"]: check for check in report["checks"]}
assert report["ready"] is True, checks
assert checks["default_config_template"]["status"] == "pass", checks["default_config_template"]
assert checks["active_configuration"]["status"] == "pass", checks["active_configuration"]
assert checks["ibus_engine_executable"]["status"] == "pass", checks["ibus_engine_executable"]
assert checks["xdg_config_home"]["status"] == "pass", checks["xdg_config_home"]
'
[ -f "$test_root/home/.local/share/applications/wayexpand.desktop" ]
# The launcher and its picker action must start the installed GUI even when
# the graphical session's PATH lacks ~/.local/bin.
env PATH=/usr/bin:/bin "$project_dir/scripts/check-desktop-launcher.sh" "$test_root/home/.local/share/applications/wayexpand.desktop"
if [ ! -e /usr/bin/wayexpand-gui ] && env PATH=/usr/bin:/bin \
    "$project_dir/scripts/check-desktop-launcher.sh" "$project_dir/desktop/wayexpand.desktop" 2>/dev/null; then
    printf '%s\n' 'error: the launcher check accepted a bare wayexpand-gui without it on PATH' >&2
    exit 1
fi
[ -f "$test_root/home/.local/share/metainfo/io.github.cyberducttape.WayExpand.metainfo.xml" ]
[ -f "$test_root/home/.local/share/man/man1/wayexpand.1" ]
[ -f "$test_root/config/systemd/user/wayexpand-input-method.service" ]
[ -f "$test_root/config/systemd/user/wayexpand-evdev.service" ]
# IBus setup enables the control-only unit, so every install ships it.
[ -f "$test_root/config/systemd/user/wayexpand-control.service" ]
grep -Fx 'ExecStart=%h/.local/lib/wayexpand/current/bin/wayexpand-daemon --source=control --backend=libei' \
    "$test_root/config/systemd/user/wayexpand-control.service" >/dev/null
[ -f "$test_root/config/systemd/user/wayexpand-action-broker.service" ]
[ -f "$test_root/config/systemd/user/wayexpand-input-method.service.d/10-xdg-paths.conf" ]
[ -f "$test_root/config/systemd/user/wayexpand-evdev.service.d/10-xdg-paths.conf" ]
[ -f "$test_root/config/systemd/user/wayexpand-action-broker.service.d/10-xdg-paths.conf" ]
[ -d "$test_root/home/.local/state/wayexpand" ]
[ "$(stat -c '%a' "$test_root/home/.local/state/wayexpand")" = 700 ]
[ -f "$test_root/config/wayexpand/broker.toml" ]
[ ! -e "$test_root/config/systemd/user/wayexpand.service" ]

custom_state_home="$test_root/custom-state"
custom_data_home="$test_root/custom-data"
HOME="$test_root/home" \
XDG_CONFIG_HOME="$test_root/config" \
XDG_STATE_HOME="$custom_state_home" \
XDG_DATA_HOME="$custom_data_home" \
"$project_dir/scripts/install-user.sh"
[ -d "$custom_state_home/wayexpand" ]
[ "$(stat -c '%a' "$custom_state_home/wayexpand")" = 700 ]
[ -L "$custom_data_home/applications/wayexpand.desktop" ]
[ -f "$custom_data_home/metainfo/io.github.cyberducttape.WayExpand.metainfo.xml" ]
[ -f "$custom_data_home/man/man1/wayexpand.1" ]
[ -f "$custom_data_home/icons/hicolor/128x128/apps/wayexpand.png" ]
custom_install_report=$(HOME="$test_root/home" XDG_CONFIG_HOME="$test_root/config" \
    XDG_DATA_HOME="$custom_data_home" PATH="$test_root/home/.local/bin:$PATH" \
    "$test_root/home/.local/bin/wayexpand" install-check --json 2>/dev/null || true)
printf '%s\n' "$custom_install_report" | python3 -c '
import json, sys
report = json.load(sys.stdin)
checks = {check["component"]: check for check in report["checks"]}
assert report["ready"] is True, checks
assert checks["desktop"]["status"] == "pass", checks["desktop"]
assert checks["icon"]["status"] == "pass", checks["icon"]
assert checks["xdg_data_home"]["status"] == "pass", checks["xdg_data_home"]
assert checks["xdg_config_home"]["status"] == "pass", checks["xdg_config_home"]
'
grep -F "ReadWritePaths=%t \"$test_root/config/wayexpand\" \"$custom_state_home/wayexpand\"" \
    "$test_root/config/systemd/user/wayexpand-action-broker.service.d/10-xdg-paths.conf"
grep -F "WAYEXPAND_PORTAL_TOKEN_PATH=$test_root/config/wayexpand/libei-portal-token" \
    "$test_root/config/systemd/user/wayexpand-input-method.service.d/10-xdg-paths.conf"
grep -F -- "--config \"$test_root/config/wayexpand/broker.toml\"" \
    "$test_root/config/systemd/user/wayexpand-action-broker.service.d/10-xdg-paths.conf"

if HOME="$test_root/home" XDG_CONFIG_HOME=relative \
    "$project_dir/scripts/install-user.sh" >/dev/null 2>&1; then
    echo "installer accepted a relative XDG_CONFIG_HOME" >&2
    exit 1
fi
if HOME="$test_root/home" XDG_CONFIG_HOME=relative \
    "$project_dir/scripts/uninstall-user.sh" >/dev/null 2>&1; then
    echo "uninstaller accepted a relative XDG_CONFIG_HOME" >&2
    exit 1
fi
if HOME="$test_root/home" XDG_DATA_HOME=relative \
    "$project_dir/scripts/install-user.sh" >/dev/null 2>&1; then
    echo "installer accepted a relative XDG_DATA_HOME" >&2
    exit 1
fi
if HOME="$test_root/home" XDG_DATA_HOME=relative \
    "$project_dir/scripts/uninstall-user.sh" >/dev/null 2>&1; then
    echo "uninstaller accepted a relative XDG_DATA_HOME" >&2
    exit 1
fi

config_path="$test_root/config/wayexpand/expansions.toml"
custom_config=$(mktemp "$test_root/custom-config.XXXXXX")
printf '%s\n' \
    '[[expansion]]' \
    'trigger = ":preserve"' \
    'replacement = "custom"' >"$custom_config"
mv "$custom_config" "$config_path"
cp "$config_path" "$test_root/expected-config.toml"

HOME="$test_root/home" \
XDG_CONFIG_HOME="$test_root/config" \
"$project_dir/scripts/install-user.sh"

cmp -s "$config_path" "$test_root/expected-config.toml"

# The installer-generated service configuration remains valid for custom XDG
# roots containing spaces, and systemd specifiers in filesystem paths are escaped.
space_config_home="$test_root/config with spaces%"
space_state_home="$test_root/state with spaces%"
space_config_systemd="$test_root/config with spaces%%"
HOME="$test_root/home" XDG_CONFIG_HOME="$space_config_home" \
XDG_STATE_HOME="$space_state_home" "$project_dir/scripts/install-user.sh"
grep -F "Environment=\"XDG_CONFIG_HOME=$space_config_systemd\"" \
    "$space_config_home/systemd/user/wayexpand-evdev.service.d/10-xdg-paths.conf"
# The consent marker never follows XDG_CONFIG_HOME: the drop-in leaves the
# unit's fixed %h/.config condition alone, matching the CLI and installers.
if grep -F 'ConditionPathExists' \
    "$space_config_home/systemd/user/wayexpand-evdev.service.d/10-xdg-paths.conf"; then
    printf '%s\n' 'the evdev drop-in must not move the consent-marker condition' >&2
    exit 1
fi
grep -F 'XDG_CONFIG_HOME=' \
    "$space_config_home/systemd/user/wayexpand-control.service.d/10-xdg-paths.conf"
grep -F 'config with spaces%%/wayexpand/broker.toml' \
    "$space_config_home/systemd/user/wayexpand-action-broker.service.d/10-xdg-paths.conf"

# Enabled upgrades validate before replacing installed files. Keep a sentinel
# binary when the existing library is rejected by the preflight.
printf '%s\n' 'invalid existing library' >"$config_path"
printf '%s\n' 'installed-daemon-sentinel' >"$test_root/home/.local/bin/wayexpand-daemon"
stub_bin="$test_root/stub-bin"
mkdir -p "$stub_bin"
cat >"$stub_bin/systemctl" <<'EOF'
#!/bin/sh
exit 0
EOF
chmod 0755 "$stub_bin/systemctl"
if PATH="$stub_bin:$PATH" \
    HOME="$test_root/home" \
    XDG_CONFIG_HOME="$test_root/config" \
    "$project_dir/scripts/install-user.sh" --enable --service=wayexpand-input-method.service \
    >/dev/null 2>&1; then
    printf '%s\n' 'user installer accepted an invalid configuration during upgrade' >&2
    exit 1
fi
grep -Fx 'installed-daemon-sentinel' "$test_root/home/.local/bin/wayexpand-daemon" >/dev/null

printf '%s\n' "user installer test passed"
