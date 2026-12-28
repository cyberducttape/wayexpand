#!/usr/bin/env bash
# Nested or headless Wayfire end-to-end tests.
#
#   scripts/test-wayfire-e2e.sh [--keep] [SCENARIO...]
#   E2E_INPUT_SOURCE=input-method scripts/test-wayfire-e2e.sh [--keep]
#   E2E_HEADLESS=1 E2E_INPUT_SOURCE=input-method scripts/test-wayfire-e2e.sh [--keep]
#
# By default this harness runs a private Wayfire *nested* in the current
# Wayland session (it opens one window there) with its own runtime
# directory, home and configuration, then runs the scenarios in
# scripts/wayfire-e2e-session.sh against WayExpand's production daemon.
# Nothing touches the running desktop's settings, its WayExpand daemon, or
# the user's configuration. E2E_HEADLESS=1 instead uses wlroots' headless
# backend and pixman renderer, requiring no GPU or parent compositor.
#
# WAYFIRE may name a Wayfire binary (for example one unpacked from a package
# without installing it); set LD_LIBRARY_PATH for its libraries and
# WAYFIRE_PLUGIN_PATH / WAYFIRE_PLUGIN_XML_PATH for its plugins and their
# metadata, and WAYFIRE_DEFAULT_CONFIG_BACKEND for the full path of its
# libdefault-config-backend.so. Wayfire exports nothing to systemd or D-Bus, so the run cannot
# reach the desktop session.
#
# The configuration turns on input-method-v2 (off in Wayfire by default) and
# sets workarounds/keep_last_toplevel_activated = false, the setting WayExpand
# recommends, so that a launcher with keyboard focus deactivates the window
# under it. E2E_WAYFIRE_KEEP_LAST_TOPLEVEL_ACTIVATED=true runs Wayfire's
# default instead, under which layer-shell-focus-identity is expected to fail.
#
# What this does and does not show: output is typed into real Wayland
# windows, focus comes from the production wlr-foreign-toplevel
# tracker, and with
# E2E_INPUT_SOURCE=input-method capture uses the production input-method-v2
# source with its virtual-keyboard pass-through. Keyboard input comes from a
# separate test virtual keyboard, not a physical one.
#
# --keep leaves the work directory (logs, sink states) for inspection.
# E2E_SKIP_BUILD=1 uses binaries already built in CARGO_TARGET_DIR.
# This permits runtime tests in an isolated compositor image without Rust.
set -euo pipefail

keep=false
if [ "${1:-}" = --keep ]; then
    keep=true
    shift
fi
project_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)

wayfire=${WAYFIRE:-$(command -v wayfire || true)}
if [ -z "$wayfire" ] || [ ! -x "$wayfire" ]; then
    printf '%s\n' 'error: wayfire is required (or set WAYFIRE=/path/to/wayfire)' >&2
    exit 2
fi
keep_last_activated=${E2E_WAYFIRE_KEEP_LAST_TOPLEVEL_ACTIVATED:-false}
case "$keep_last_activated" in
    true | false) ;;
    *)
        printf '%s\n' 'error: E2E_WAYFIRE_KEEP_LAST_TOPLEVEL_ACTIVATED must be true or false' >&2
        exit 2
        ;;
esac
for tool in mkfifo timeout; do
    command -v "$tool" >/dev/null || {
        printf 'error: %s is required\n' "$tool" >&2
        exit 2
    }
done
parent_display=${WAYLAND_DISPLAY:-}
compositor_env=()
session_mode=nested
if [ "${E2E_HEADLESS:-0}" = 1 ]; then
    session_mode=headless
    compositor_env=(WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1)
else
    if [ -z "$parent_display" ] || [ -z "${XDG_RUNTIME_DIR:-}" ]; then
        printf '%s\n' 'error: run this from a Wayland session; Wayfire runs nested in it (or set E2E_HEADLESS=1)' >&2
        exit 2
    fi
    case "$parent_display" in
        /*) parent_socket=$parent_display ;;
        *) parent_socket="$XDG_RUNTIME_DIR/$parent_display" ;;
    esac
    [ -S "$parent_socket" ] || {
        printf 'error: parent Wayland socket %s not found\n' "$parent_socket" >&2
        exit 2
    }
    compositor_env=(WAYLAND_DISPLAY="$parent_socket")
fi

cd "$project_dir"
target_dir=${CARGO_TARGET_DIR:-"$project_dir/target"}
case "$target_dir" in
    /*) ;;
    *) target_dir="$project_dir/$target_dir" ;;
esac
export CARGO_TARGET_DIR="$target_dir"
startup_seconds=${E2E_WAYFIRE_STARTUP_SECONDS:-60}
case "$startup_seconds" in
    '' | *[!0-9]*)
        printf '%s\n' 'error: E2E_WAYFIRE_STARTUP_SECONDS must be an integer' >&2
        exit 2
        ;;
esac
if [ "$startup_seconds" -lt 1 ] || [ "$startup_seconds" -gt 180 ]; then
    printf '%s\n' 'error: E2E_WAYFIRE_STARTUP_SECONDS must be between 1 and 180' >&2
    exit 2
fi
if [ "${E2E_SKIP_BUILD:-0}" != 1 ]; then
    cargo build --quiet --locked -p wayexpand -p wayexpand-daemon -p wayexpand-e2e \
        --manifest-path "$project_dir/Cargo.toml"
fi
bin="$target_dir/debug"
work=$(mktemp -d "$target_dir/wayfire-e2e.XXXXXX")
chmod 700 "$work"
# Wayland socket paths must fit in 108 bytes.
runtime=$(mktemp -d /tmp/wxe2e.XXXXXX)
chmod 700 "$runtime"
mkdir -m 700 "$work/home"
results="$work/results.txt"
: >"$results"

wayfire_pid=
# Stop every process of this user whose private runtime or HOME belongs to
# this run; no unrelated process can have either value.
reap_session_processes() {
    local pid attempt pids empty_checks
    for pid in $(ps -u "$(id -u)" -o pid=); do
        if process_uses_test_runtime "$pid" || process_uses_test_home "$pid"; then
            kill "$pid" 2>/dev/null || true
        fi
    done
    attempt=0
    empty_checks=0
    while [ "$attempt" -lt 20 ]; do
        attempt=$((attempt + 1))
        pids=
        for pid in $(ps -u "$(id -u)" -o pid=); do
            if process_uses_test_runtime "$pid" || process_uses_test_home "$pid"; then
                pids="$pids $pid"
            fi
        done
        if [ -z "$pids" ]; then
            empty_checks=$((empty_checks + 1))
            [ "$empty_checks" -ge 5 ] && return
        else
            empty_checks=0
        fi
        sleep 0.1
    done
    for pid in $pids; do
        kill -KILL "$pid" 2>/dev/null || true
    done
}
process_uses_test_runtime() {
    local environment
    environment=$( { tr '\0' '\n' <"/proc/$1/environ"; } 2>/dev/null ) || return 1
    printf '%s\n' "$environment" | grep -Fxq "XDG_RUNTIME_DIR=$runtime"
}
process_uses_test_home() {
    local environment
    environment=$( { tr '\0' '\n' <"/proc/$1/environ"; } 2>/dev/null ) || return 1
    printf '%s\n' "$environment" | grep -Fxq "HOME=$work/home"
}
cleanup() {
    if [ -n "$wayfire_pid" ]; then
        kill -TERM -- "-$wayfire_pid" 2>/dev/null || true
        sleep 0.5
        kill -KILL -- "-$wayfire_pid" 2>/dev/null || true
    fi
    reap_session_processes
    if [ -n "$wayfire_pid" ]; then
        wait "$wayfire_pid" 2>/dev/null || true
    fi
    rm -rf "$runtime"
    if [ "$keep" = true ]; then
        printf 'Kept %s\n' "$work"
    else
        rm -rf "$work"
    fi
}
trap cleanup EXIT

# A private wayfire.ini keeps Wayfire from reading the user's. Only the
# foreign-toplevel plugin is loaded: the tracker needs it, and nothing else
# (animations, autostart) should run.
mkdir -p "$work/home/.config"
cat >"$work/home/.config/wayfire.ini" <<EOF
[core]
plugins = foreign-toplevel
xwayland = false

[workarounds]
enable_input_method_v2 = true
keep_last_toplevel_activated = $keep_last_activated
EOF

session_env=(
    PATH="$PATH"
    HOME="$work/home"
    LANG=C.UTF-8
    XDG_RUNTIME_DIR="$runtime"
    XDG_CONFIG_HOME="$work/home/.config"
    XDG_CACHE_HOME="$work/home/.cache"
    XDG_DATA_HOME="$work/home/.local/share"
    XDG_CURRENT_DESKTOP=Wayfire:wlroots
    # This unmanaged test session has no delegated cgroup; select the
    # compatibility path explicitly.
    WAYEXPAND_PROCESS_CGROUP=disabled
)
for variable in LD_LIBRARY_PATH WAYFIRE_PLUGIN_PATH WAYFIRE_PLUGIN_XML_PATH \
    WAYFIRE_DEFAULT_CONFIG_BACKEND; do
    if [ -n "${!variable:-}" ]; then
        session_env+=("$variable=${!variable}")
    fi
done

# A nested compositor connects to the parent through an absolute socket
# path, so its own clients get a private runtime directory.
setsid env -i "${session_env[@]}" "${compositor_env[@]}" \
    "$wayfire" -c "$work/home/.config/wayfire.ini" >"$work/wayfire.log" 2>&1 &
wayfire_pid=$!

wayland_socket=''
for _ in $(seq "$((startup_seconds * 10))"); do
    for candidate in "$runtime"/wayland-*; do
        case "$candidate" in
            *.lock | *'*') ;;
            *) [ -S "$candidate" ] && wayland_socket=${candidate##*/} ;;
        esac
    done
    [ -n "$wayland_socket" ] && break
    sleep 0.1
done
if [ -z "$wayland_socket" ]; then
    printf '%s\n' 'error: the private Wayfire did not start; compositor log:' >&2
    tail -20 "$work/wayfire.log" >&2
    exit 2
fi

session_timeout=$((900 + ${E2E_SOAK_SECONDS:-0}))
session_status=0
env -i "${session_env[@]}" \
    WAYLAND_DISPLAY="$wayland_socket" \
    E2E_WAYFIRE_KEEP_LAST_TOPLEVEL_ACTIVATED="$keep_last_activated" \
    E2E_BIN="$bin" \
    E2E_WORK="$work" \
    E2E_CONFIG="$runtime/expansions.toml" \
    E2E_RESULTS="$results" \
    E2E_SCENARIOS="$*" \
    E2E_INPUT_SOURCE="${E2E_INPUT_SOURCE:-stdin}" \
    E2E_WAYFIRE_STARTUP_SECONDS="$startup_seconds" \
    E2E_SOAK_SECONDS="${E2E_SOAK_SECONDS:-90}" \
    E2E_FOCUS_STRESS_ROUNDS="${E2E_FOCUS_STRESS_ROUNDS:-12}" \
    E2E_FOCUS_STRESS_SEED="${E2E_FOCUS_STRESS_SEED:-}" \
    E2E_SOAK_RESTART_EVERY="${E2E_SOAK_RESTART_EVERY:-1}" \
    E2E_SOAK_MAX_RSS_GROWTH_KIB="${E2E_SOAK_MAX_RSS_GROWTH_KIB:-65536}" \
    timeout "$session_timeout" "$project_dir/scripts/wayfire-e2e-session.sh" \
    >"$work/session.out" 2>&1 || session_status=$?

if [ "$session_status" -eq 124 ] || [ "$session_status" -eq 137 ]; then
    printf '%s\n' 'error: the Wayfire session exceeded its timeout; compositor log:' >&2
    tail -20 "$work/wayfire.log" >&2
    exit 2
fi
# Any other nonzero status, or a missing or partial result set, means the
# session died part-way: never read the scenarios it finished as a pass.
E2E_LIB_RESULTS_ONLY=1 . "$project_dir/scripts/e2e-lib.sh"
e2e_validate_results "$results" "$session_status" "$work/session.out" || exit 2
# A full default run from a source build must also cover every scenario the
# manifest requires for this suite, independently of the plan the session
# wrote. A packaged certification run may run fewer, by installed tools.
if [ -z "${E2E_BIN:-}" ] && [ "$#" -eq 0 ] && [ -z "${layout:-}" ]; then
    e2e_require_scenarios "$results" "wayfire-${E2E_INPUT_SOURCE:-stdin}" || exit 2
fi
pass=0 fail=0 unverified=0
while read -r outcome name detail; do
    printf '%-10s %-38s %s\n' "$outcome" "$name" "$detail"
    case "$outcome" in
        pass) pass=$((pass + 1)) ;;
        fail) fail=$((fail + 1)) ;;
        *) unverified=$((unverified + 1)) ;;
    esac
done <"$results"
case "${E2E_INPUT_SOURCE:-stdin}" in
    input-method) capture_label='input-method-v2 capture' ;;
    *) capture_label='capture simulated' ;;
esac
printf '\n%s passed, %s failed, %s unverified (Wayfire %s, %s, %s, focus from wlr-foreign-toplevel)\n' \
    "$pass" "$fail" "$unverified" \
    "$("$wayfire" --version 2>/dev/null | awk 'NR == 1 {print $1}')" "$session_mode" "$capture_label"
[ "$fail" -eq 0 ] && [ "$unverified" -eq 0 ]
