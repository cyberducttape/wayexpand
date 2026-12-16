#!/usr/bin/env bash
# Nested niri end-to-end tests.
#
#   scripts/test-niri-e2e.sh [--keep] [SCENARIO...]
#   E2E_INPUT_SOURCE=input-method scripts/test-niri-e2e.sh [--keep]
#
# niri needs a DRM device or a parent compositor, so this harness runs a
# private niri *nested* in the current Wayland session (it opens one window
# there) with its own runtime directory, home and configuration, then runs
# the scenarios in scripts/niri-e2e-session.sh against WayExpand's
# production daemon. Nothing touches the running desktop's settings, its
# WayExpand daemon, or the user's configuration. CI runners have neither a
# GPU nor a parent compositor, so this runs on developer machines only.
#
# NIRI may name a niri binary (for example one built from source without
# installing it); set LD_LIBRARY_PATH for its libraries.
#
# What this does and does not show: output is typed into real Wayland
# windows, focus comes from the production niri IPC tracker, and with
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

niri=${NIRI:-$(command -v niri || true)}
if [ -z "$niri" ] || [ ! -x "$niri" ]; then
    printf '%s\n' 'error: niri is required (or set NIRI=/path/to/niri)' >&2
    exit 2
fi
# The session script drives niri through `niri msg`.
niri_bin_dir=$(dirname -- "$niri")
for tool in jq mkfifo timeout; do
    command -v "$tool" >/dev/null || {
        printf 'error: %s is required\n' "$tool" >&2
        exit 2
    }
done
parent_display=${WAYLAND_DISPLAY:-}
if [ -z "$parent_display" ] || [ -z "${XDG_RUNTIME_DIR:-}" ]; then
    printf '%s\n' 'error: run this from a Wayland session; niri runs nested in it' >&2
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

cd "$project_dir"
target_dir=${CARGO_TARGET_DIR:-"$project_dir/target"}
case "$target_dir" in
    /*) ;;
    *) target_dir="$project_dir/$target_dir" ;;
esac
export CARGO_TARGET_DIR="$target_dir"
startup_seconds=${E2E_NIRI_STARTUP_SECONDS:-60}
case "$startup_seconds" in
    '' | *[!0-9]*)
        printf '%s\n' 'error: E2E_NIRI_STARTUP_SECONDS must be an integer' >&2
        exit 2
        ;;
esac
if [ "$startup_seconds" -lt 1 ] || [ "$startup_seconds" -gt 180 ]; then
    printf '%s\n' 'error: E2E_NIRI_STARTUP_SECONDS must be between 1 and 180' >&2
    exit 2
fi
if [ "${E2E_SKIP_BUILD:-0}" != 1 ]; then
    cargo build --quiet --locked -p wayexpand -p wayexpand-daemon -p wayexpand-e2e \
        --manifest-path "$project_dir/Cargo.toml"
fi
bin="$target_dir/debug"
work=$(mktemp -d "$target_dir/niri-e2e.XXXXXX")
chmod 700 "$work"
# Wayland socket paths must fit in 108 bytes.
runtime=$(mktemp -d /tmp/wxe2e.XXXXXX)
chmod 700 "$runtime"
mkdir -m 700 "$work/home"
results="$work/results.txt"
: >"$results"

niri_pid=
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
    if [ -n "$niri_pid" ]; then
        kill -TERM -- "-$niri_pid" 2>/dev/null || true
        sleep 0.5
        kill -KILL -- "-$niri_pid" 2>/dev/null || true
    fi
    reap_session_processes
    if [ -n "$niri_pid" ]; then
        wait "$niri_pid" 2>/dev/null || true
    fi
    rm -rf "$runtime"
    if [ "$keep" = true ]; then
        printf 'Kept %s\n' "$work"
    else
        rm -rf "$work"
    fi
}
trap cleanup EXIT

mkdir -p "$work/home/.config/niri"
cat >"$work/home/.config/niri/config.kdl" <<'EOF'
hotkey-overlay {
    skip-at-startup
}
animations {
    off
}
EOF

session_env=(
    PATH="$niri_bin_dir:$PATH"
    HOME="$work/home"
    LANG=C.UTF-8
    XDG_RUNTIME_DIR="$runtime"
    XDG_CONFIG_HOME="$work/home/.config"
    XDG_CACHE_HOME="$work/home/.cache"
    XDG_DATA_HOME="$work/home/.local/share"
    XDG_CURRENT_DESKTOP=niri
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

# The nested compositor connects to the parent through an absolute socket
# path, so its own clients get a private runtime directory.
setsid env -i "${session_env[@]}" WAYLAND_DISPLAY="$parent_socket" \
    "$niri" --config "$work/home/.config/niri/config.kdl" >"$work/niri.log" 2>&1 &
niri_pid=$!

niri_socket=''
wayland_socket=''
for _ in $(seq "$((startup_seconds * 10))"); do
    for candidate in "$runtime"/niri.*.sock; do
        [ -S "$candidate" ] && niri_socket=$candidate
    done
    for candidate in "$runtime"/wayland-*; do
        case "$candidate" in
            *.lock | *'*') ;;
            *) [ -S "$candidate" ] && wayland_socket=${candidate##*/} ;;
        esac
    done
    [ -n "$niri_socket" ] && [ -n "$wayland_socket" ] && break
    sleep 0.1
done
if [ -z "$niri_socket" ] || [ -z "$wayland_socket" ]; then
    printf '%s\n' 'error: the private niri did not start; compositor log:' >&2
    tail -20 "$work/niri.log" >&2
    exit 2
fi

session_timeout=$((900 + ${E2E_SOAK_SECONDS:-0}))
session_status=0
env -i "${session_env[@]}" \
    WAYLAND_DISPLAY="$wayland_socket" \
    NIRI_SOCKET="$niri_socket" \
    E2E_BIN="$bin" \
    E2E_WORK="$work" \
    E2E_CONFIG="$runtime/expansions.toml" \
    E2E_RESULTS="$results" \
    E2E_SCENARIOS="$*" \
    E2E_INPUT_SOURCE="${E2E_INPUT_SOURCE:-stdin}" \
    E2E_NIRI_STARTUP_SECONDS="$startup_seconds" \
    E2E_SOAK_SECONDS="${E2E_SOAK_SECONDS:-90}" \
    E2E_FOCUS_STRESS_ROUNDS="${E2E_FOCUS_STRESS_ROUNDS:-12}" \
    E2E_FOCUS_STRESS_SEED="${E2E_FOCUS_STRESS_SEED:-}" \
    E2E_SOAK_RESTART_EVERY="${E2E_SOAK_RESTART_EVERY:-1}" \
    E2E_SOAK_MAX_RSS_GROWTH_KIB="${E2E_SOAK_MAX_RSS_GROWTH_KIB:-65536}" \
    timeout "$session_timeout" "$project_dir/scripts/niri-e2e-session.sh" \
    >"$work/session.out" 2>&1 || session_status=$?

if [ "$session_status" -eq 124 ] || [ "$session_status" -eq 137 ]; then
    printf '%s\n' 'error: the niri session exceeded its timeout; compositor log:' >&2
    tail -20 "$work/niri.log" >&2
    exit 2
fi
if [ ! -s "$results" ]; then
    printf '%s\n' 'error: the session produced no results; compositor log:' >&2
    tail -20 "$work/niri.log" >&2
    exit 2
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
printf '\n%s passed, %s failed, %s unverified (niri %s, nested, %s, focus tracked over IPC)\n' \
    "$pass" "$fail" "$unverified" \
    "$("$niri" --version 2>/dev/null | awk 'NR == 1 {print $2}')" "$capture_label"
[ "$fail" -eq 0 ] && [ "$unverified" -eq 0 ]
