#!/bin/sh
set -eu

project_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
# Config paths are intentionally owner-checked. Keep the temporary tree under
# the user's home, whose ancestry should be private/trusted; the checkout may
# be group-writable on developer machines and would correctly fail that check.
test_tmp_root=${HOME:?HOME must be set for doctor integration tests}
test_root=$(mktemp -d "$test_tmp_root/wayexpand-doctor-test.XXXXXX")
cleanup() {
    result=$?
    trap - EXIT INT TERM
    if [ "$result" -ne 0 ]; then
        printf '%s\n' "doctor integration artifacts retained at: $test_root" >&2
        for output in "$test_root"/*.out "$test_root"/*.json; do
            [ -f "$output" ] || continue
            printf '\n--- %s ---\n' "${output##*/}" >&2
            cat "$output" >&2
        done
    else
        rm -rf "$test_root"
    fi
    exit "$result"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

require_text() {
    expected=$1
    output_file=$2
    context=$3
    if ! grep -F "$expected" "$output_file" >/dev/null; then
        printf 'doctor smoke assertion failed: %s\nexpected: %s\noutput:\n' \
            "$context" "$expected" >&2
        cat "$output_file" >&2
        exit 1
    fi
}

# This test checks configuration diagnostics, not the developer or CI
# machine's installed IBus engine, systemd manager, or compositor session.
# Keep helper discovery and runtime sockets inside a private temporary home so
# a stale per-user installation cannot make `doctor --json` fail for reasons
# unrelated to the isolated config under test.
test_home="$test_root/home"
test_runtime="$test_home/runtime"
mkdir -m 0700 "$test_home" "$test_runtime"
export HOME="$test_home"
export XDG_CONFIG_HOME="$test_home/.config"
export XDG_DATA_HOME="$test_home/.local/share"
export XDG_STATE_HOME="$test_home/.local/state"
export XDG_RUNTIME_DIR="$test_runtime"
unset DBUS_SESSION_BUS_ADDRESS DISPLAY WAYLAND_DISPLAY WAYLAND_SOCKET
unset XDG_SESSION_TYPE XDG_CURRENT_DESKTOP HYPRLAND_INSTANCE_SIGNATURE
unset SWAYSOCK NIRI_SOCKET LABWC_PID MIRACLESOCK IBUS_ADDRESS WAYEXPAND_SOCKET

config_path="$test_root/expansions.toml"
printf '%s\n' \
    '[[expansion]]' \
    'trigger = ":doctor"' \
    'replacement = "ok"' >"$config_path"
chmod 0600 "$config_path"

if ! WAYEXPAND_CONFIG="$config_path" \
    "$project_dir/target/debug/wayexpand" doctor >"$test_root/valid.out" 2>&1; then
    printf '%s\n' 'doctor rejected a valid headless installation' >&2
    cat "$test_root/valid.out" >&2
    exit 1
fi
if ! grep -F 'Config validation: OK' "$test_root/valid.out" >/dev/null; then
    printf '%s\n' 'doctor did not validate the isolated configuration; output:' >&2
    cat "$test_root/valid.out" >&2
    exit 1
fi
grep -F 'Desktop route readiness: NOT EVALUATED' "$test_root/valid.out" >/dev/null
if ! WAYEXPAND_CONFIG="$config_path" \
    "$project_dir/target/debug/wayexpand" doctor --json \
    >"$test_root/headless.json" 2>"$test_root/headless.err"; then
    printf '%s\n' 'JSON doctor rejected an installation with no active graphical session' >&2
    cat "$test_root/headless.json" >&2
    exit 1
fi
python3 - "$test_root/headless.json" <<'PY'
import json
import sys

report = json.load(open(sys.argv[1], encoding="utf-8"))
assert report["installation"]["healthy"] is True, report["installation"]
assert report["graphical_session"]["state"] == "not_active", report["graphical_session"]
assert report["runtime_readiness"] == "not_evaluated_no_graphical_session", report
PY

WAYEXPAND_CONFIG="$config_path" "$project_dir/target/debug/wayexpand" doctor --json \
    >"$test_root/doctor.json" 2>"$test_root/doctor.stderr" || :
if ! jq -e '.desktop | type == "string" and length > 0' "$test_root/doctor.json" >/dev/null; then
    printf '%s\n' 'doctor --json did not return the expected desktop field; output:' >&2
    cat "$test_root/doctor.stderr" "$test_root/doctor.json" >&2
    exit 1
fi

"$project_dir/target/debug/wayexpand" set-mode :doctor word-boundary "$config_path" \
    >"$test_root/set-mode.out"
require_text 'word-boundary :doctor' "$test_root/set-mode.out" 'set-mode summary'
require_text 'match_mode = "word-boundary"' "$config_path" 'set-mode persisted the requested mode'

"$project_dir/target/debug/wayexpand" doctor "$config_path" >"$test_root/valid-positional.out" 2>&1 || :
require_text 'Config validation: OK' "$test_root/valid-positional.out" 'valid positional config'

symlink_path="$test_root/config-link.toml"
ln -s "$config_path" "$symlink_path"
"$project_dir/target/debug/wayexpand" doctor "$symlink_path" >"$test_root/valid-symlink.out" 2>&1 || :
require_text 'Config validation: OK' "$test_root/valid-symlink.out" 'safe config symlink'

control_parent="$test_root/control-parent"
mkdir "$control_parent"
chmod 0777 "$control_parent"
if WAYEXPAND_SOCKET="$control_parent/wayexpand.sock" \
    "$project_dir/target/debug/wayexpand" doctor "$config_path" \
    >"$test_root/insecure-control.out" 2>&1; then
    printf '%s\n' 'doctor accepted an insecure control-socket parent' >&2
    exit 1
fi
require_text 'Control socket warning: parent is writable' "$test_root/insecure-control.out" 'insecure control socket'

printf '%s\n' '[[expansion]]' 'trigger = ' >"$config_path"
if WAYEXPAND_CONFIG="$config_path" \
    "$project_dir/target/debug/wayexpand" doctor >"$test_root/invalid.out" 2>&1; then
    printf '%s\n' 'doctor accepted an invalid configuration' >&2
    exit 1
fi
require_text 'Config validation: FAILED' "$test_root/invalid.out" 'invalid config rejection'

printf '%s\n' \
    '[[expansion]]' \
    'trigger = "sensitive-trigger"' \
    'replacement = "one"' \
    '[[expansion]]' \
    'trigger = "sensitive-trigger"' \
    'replacement = "two"' >"$config_path"
if WAYEXPAND_CONFIG="$config_path" \
    "$project_dir/target/debug/wayexpand" doctor >"$test_root/duplicate.out" 2>&1; then
    printf '%s\n' 'doctor accepted duplicate triggers' >&2
    exit 1
fi
require_text 'Config validation: FAILED' "$test_root/duplicate.out" 'duplicate trigger rejection'
if grep -F 'sensitive-trigger' "$test_root/duplicate.out" >/dev/null; then
    printf '%s\n' 'doctor leaked trigger contents' >&2
    exit 1
fi

if WAYEXPAND_CONFIG="$config_path" \
    "$project_dir/target/debug/wayexpand" test ':trigger' >"$test_root/test-invalid.out" 2>&1; then
    printf '%s\n' 'test command accepted an invalid configuration' >&2
    exit 1
fi
require_text 'configuration invalid' "$test_root/test-invalid.out" 'test command rejects invalid config'
if grep -F 'sensitive-trigger' "$test_root/test-invalid.out" >/dev/null; then
    printf '%s\n' 'test command leaked trigger contents' >&2
    exit 1
fi

if [ "$(id -u)" -eq 0 ] && id nobody >/dev/null 2>&1; then
    untrusted_parent="$test_root/untrusted-parent"
    untrusted_config="$untrusted_parent/expansions.toml"
    mkdir "$untrusted_parent"
    cp "$config_path" "$untrusted_config"
    chmod 0755 "$untrusted_parent"
    chown "$(id -u nobody):$(id -g nobody)" "$untrusted_parent"
    if "$project_dir/target/debug/wayexpand" doctor "$untrusted_config" \
        >"$test_root/untrusted-parent.out" 2>&1; then
        printf '%s\n' 'doctor accepted an untrusted configuration parent' >&2
        exit 1
    fi
    require_text 'parent directory owner is not trusted' "$test_root/untrusted-parent.out" 'untrusted config parent'

    chmod 1777 "$untrusted_parent"
    if "$project_dir/target/debug/wayexpand" doctor "$untrusted_config" \
        >"$test_root/untrusted-sticky-parent.out" 2>&1; then
        printf '%s\n' 'doctor accepted an untrusted sticky configuration parent' >&2
        exit 1
    fi
    require_text 'parent directory owner is not trusted' "$test_root/untrusted-sticky-parent.out" 'untrusted sticky config parent'
fi

# The evdev unit is inert without its consent marker and systemd reports that
# as a successful start, so setup must refuse instead of claiming success.
setup_home="$test_root/setup-home"
mkdir -m 0700 "$setup_home"
# Give the policy layer a known route whose output policy is permissive. The
# test is specifically for the consent gate; Unknown compositor classification
# correctly has no route contract and would test route availability instead.
if HOME="$setup_home" XDG_CONFIG_HOME="$setup_home/.config" \
    XDG_CURRENT_DESKTOP=KDE \
    "$project_dir/target/debug/wayexpand" setup --backend evdev --apply \
    >"$test_root/setup-evdev.out" 2>&1; then
    printf '%s\n' 'setup enabled evdev without the consent marker' >&2
    exit 1
fi
require_text 'WX-EVDEV-CONSENT-REQUIRED' "$test_root/setup-evdev.out" 'raw-capture consent gate'
require_text 'evdev-sensitive-fields-ack' "$test_root/setup-evdev.out" 'raw-capture consent action'
if grep -F 'WX-EVDEV-DEVICE-PERMISSION-REQUIRED' "$test_root/setup-evdev.out" >/dev/null; then
    printf '%s\n' 'setup requested raw keyboard permissions before the user acknowledged global capture' >&2
    exit 1
fi
test ! -e "$setup_home/.config/wayexpand/expansions.toml"
if grep -F 'Enabled and started' "$test_root/setup-evdev.out" >/dev/null; then
    printf '%s\n' 'setup reported starting evdev without the consent marker' >&2
    exit 1
fi

# Consent must be the first blocker for an applying maximum-mode route, even
# on CI hosts where no /dev/input keyboard is readable.
if HOME="$setup_home" XDG_CONFIG_HOME="$setup_home/.config" \
    XDG_CURRENT_DESKTOP=KDE \
    "$project_dir/target/debug/wayexpand" setup --mode maximum --apply \
    >"$test_root/setup-maximum.out" 2>&1; then
    printf '%s\n' 'maximum setup proceeded without explicit raw-capture consent' >&2
    exit 1
fi
grep -F 'WX-EVDEV-CONSENT-REQUIRED' "$test_root/setup-maximum.out" >/dev/null
test ! -e "$setup_home/.config/wayexpand/expansions.toml"
if grep -E 'readable /dev/input|no readable keyboard' "$test_root/setup-maximum.out" >/dev/null; then
    printf '%s\n' 'maximum setup reported device access before consent' >&2
    exit 1
fi

printf '%s\n' 'doctor exit-status test passed'
