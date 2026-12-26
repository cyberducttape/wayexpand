#!/usr/bin/env bash
# Nested or headless COSMIC (cosmic-comp) end-to-end tests.
#
#   scripts/test-cosmic-e2e.sh [--keep] [SCENARIO...]
#   E2E_INPUT_SOURCE=input-method scripts/test-cosmic-e2e.sh [--keep]
#   E2E_HEADLESS=1 E2E_INPUT_SOURCE=input-method scripts/test-cosmic-e2e.sh [--keep]
#
# cosmic-comp needs a DRM device or a parent compositor, so this harness
# runs a private cosmic-comp *nested* in the current Wayland session (it
# opens one window there) with its own runtime directory, home and
# configuration, then runs the scenarios in scripts/cosmic-e2e-session.sh
# against WayExpand's production daemon. Nothing touches the running
# desktop's settings, its WayExpand daemon, or the user's configuration.
# cosmic-comp has no headless backend, so E2E_HEADLESS=1 instead starts a
# private Weston on its headless backend and pixman renderer and nests
# cosmic-comp in that, rendering through Mesa's software EGL; it needs
# weston but no GPU or parent compositor.
#
# COSMIC_COMP may name a cosmic-comp binary (for example one built from
# source without installing it); set LD_LIBRARY_PATH for its libraries.
#
# What this does and does not show: output is typed into real Wayland
# windows, focus comes from the production COSMIC toplevel tracker, and with
# E2E_INPUT_SOURCE=input-method capture uses the production input-method-v2
# source with its virtual-keyboard pass-through. Keyboard input comes from a
# separate test virtual keyboard, not a physical one, and windows are
# focused through COSMIC's toplevel-management protocol.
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

cosmic_comp=${COSMIC_COMP:-$(command -v cosmic-comp || true)}
if [ -z "$cosmic_comp" ] || [ ! -x "$cosmic_comp" ]; then
    printf '%s\n' 'error: cosmic-comp is required (or set COSMIC_COMP=/path/to/cosmic-comp)' >&2
    exit 2
fi
for tool in jq mkfifo timeout; do
    command -v "$tool" >/dev/null || {
        printf 'error: %s is required\n' "$tool" >&2
        exit 2
    }
done
parent_display=${WAYLAND_DISPLAY:-}
session_mode=nested
parent_socket=
if [ "${E2E_HEADLESS:-0}" = 1 ]; then
    session_mode=headless
    weston=${WESTON:-$(command -v weston || true)}
    if [ -z "$weston" ] || [ ! -x "$weston" ]; then
        printf '%s\n' 'error: E2E_HEADLESS=1 needs weston as the headless parent (or set WESTON=/path/to/weston)' >&2
        exit 2
    fi
else
    if [ -z "$parent_display" ] || [ -z "${XDG_RUNTIME_DIR:-}" ]; then
        printf '%s\n' 'error: run this from a Wayland session; cosmic-comp runs nested in it (or set E2E_HEADLESS=1)' >&2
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
fi

cd "$project_dir"
target_dir=${CARGO_TARGET_DIR:-"$project_dir/target"}
case "$target_dir" in
    /*) ;;
    *) target_dir="$project_dir/$target_dir" ;;
esac
export CARGO_TARGET_DIR="$target_dir"
startup_seconds=${E2E_COSMIC_STARTUP_SECONDS:-60}
case "$startup_seconds" in
    '' | *[!0-9]*)
        printf '%s\n' 'error: E2E_COSMIC_STARTUP_SECONDS must be an integer' >&2
        exit 2
        ;;
esac
if [ "$startup_seconds" -lt 1 ] || [ "$startup_seconds" -gt 180 ]; then
    printf '%s\n' 'error: E2E_COSMIC_STARTUP_SECONDS must be between 1 and 180' >&2
    exit 2
fi
if [ "${E2E_SKIP_BUILD:-0}" != 1 ]; then
    cargo build --quiet --locked -p wayexpand -p wayexpand-daemon -p wayexpand-e2e \
        --manifest-path "$project_dir/Cargo.toml"
fi
bin="$target_dir/debug"
work=$(mktemp -d "$target_dir/cosmic-e2e.XXXXXX")
chmod 700 "$work"
# Wayland socket paths must fit in 108 bytes.
runtime=$(mktemp -d /tmp/wxe2e.XXXXXX)
chmod 700 "$runtime"
mkdir -m 700 "$work/home"
results="$work/results.txt"
: >"$results"

cosmic_pid=
weston_pid=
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
    if [ -n "$cosmic_pid" ]; then
        kill -TERM -- "-$cosmic_pid" 2>/dev/null || true
        sleep 0.5
        kill -KILL -- "-$cosmic_pid" 2>/dev/null || true
    fi
    reap_session_processes
    if [ -n "$cosmic_pid" ]; then
        wait "$cosmic_pid" 2>/dev/null || true
    fi
    if [ -n "$weston_pid" ]; then
        kill -TERM -- "-$weston_pid" 2>/dev/null || true
        wait "$weston_pid" 2>/dev/null || true
    fi
    rm -rf "$runtime"
    if [ "$keep" = true ]; then
        printf 'Kept %s\n' "$work"
    else
        rm -rf "$work"
    fi
}
trap cleanup EXIT

session_env=(
    PATH="$PATH"
    HOME="$work/home"
    LANG=C.UTF-8
    XDG_RUNTIME_DIR="$runtime"
    XDG_CONFIG_HOME="$work/home/.config"
    XDG_CACHE_HOME="$work/home/.cache"
    XDG_DATA_HOME="$work/home/.local/share"
    XDG_CURRENT_DESKTOP=COSMIC
    # This unmanaged test session has no delegated cgroup; select the
    # compatibility path explicitly.
    WAYEXPAND_PROCESS_CGROUP=disabled
)
if [ -n "${LD_LIBRARY_PATH:-}" ]; then
    session_env+=(LD_LIBRARY_PATH="$LD_LIBRARY_PATH")
fi
if [ "${E2E_WAYLAND_DEBUG:-0}" = 1 ]; then
    session_env+=(WAYLAND_DEBUG=client)
fi

if [ "$session_mode" = headless ]; then
    # The parent's socket is not named wayland-*, so the search for
    # cosmic-comp's own socket below cannot pick it up.
    parent_socket="$runtime/weston-parent"
    setsid env -i "${session_env[@]}" "$weston" --backend=headless --renderer=pixman \
        --socket=weston-parent --width=1280 --height=800 --idle-time=0 \
        >"$work/weston.log" 2>&1 &
    weston_pid=$!
    for _ in $(seq "$((startup_seconds * 10))"); do
        [ -S "$parent_socket" ] && break
        sleep 0.1
    done
    if [ ! -S "$parent_socket" ]; then
        printf '%s\n' 'error: the private headless Weston did not start; its log:' >&2
        tail -20 "$work/weston.log" >&2
        exit 2
    fi
fi

# The nested compositor connects to the parent through an absolute socket
# path, so its own clients get a private runtime directory.
setsid env -i "${session_env[@]}" WAYLAND_DISPLAY="$parent_socket" \
    "$cosmic_comp" >"$work/cosmic-comp.log" 2>&1 &
cosmic_pid=$!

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
    printf '%s\n' 'error: the private cosmic-comp did not start; compositor log:' >&2
    tail -20 "$work/cosmic-comp.log" >&2
    exit 2
fi

session_timeout=$((900 + ${E2E_SOAK_SECONDS:-0}))
session_status=0
env -i "${session_env[@]}" \
    WAYLAND_DISPLAY="$wayland_socket" \
    E2E_BIN="$bin" \
    E2E_WORK="$work" \
    E2E_CONFIG="$runtime/expansions.toml" \
    E2E_RESULTS="$results" \
    E2E_SCENARIOS="$*" \
    E2E_INPUT_SOURCE="${E2E_INPUT_SOURCE:-stdin}" \
    E2E_COSMIC_STARTUP_SECONDS="$startup_seconds" \
    E2E_SOAK_SECONDS="${E2E_SOAK_SECONDS:-90}" \
    E2E_FOCUS_STRESS_ROUNDS="${E2E_FOCUS_STRESS_ROUNDS:-12}" \
    E2E_FOCUS_STRESS_SEED="${E2E_FOCUS_STRESS_SEED:-}" \
    E2E_SOAK_RESTART_EVERY="${E2E_SOAK_RESTART_EVERY:-1}" \
    E2E_SOAK_MAX_RSS_GROWTH_KIB="${E2E_SOAK_MAX_RSS_GROWTH_KIB:-65536}" \
    timeout "$session_timeout" "$project_dir/scripts/cosmic-e2e-session.sh" \
    >"$work/session.out" 2>&1 || session_status=$?

if [ "$session_status" -eq 124 ] || [ "$session_status" -eq 137 ]; then
    printf '%s\n' 'error: the COSMIC session exceeded its timeout; compositor log:' >&2
    tail -20 "$work/cosmic-comp.log" >&2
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
    e2e_require_scenarios "$results" "cosmic-${E2E_INPUT_SOURCE:-stdin}" || exit 2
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
printf '\n%s passed, %s failed, %s unverified (cosmic-comp, %s, %s, focus tracked over COSMIC toplevel info)\n' \
    "$pass" "$fail" "$unverified" "$session_mode" "$capture_label"
[ "$fail" -eq 0 ] && [ "$unverified" -eq 0 ]
