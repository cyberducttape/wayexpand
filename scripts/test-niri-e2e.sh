#!/usr/bin/env bash
# Nested or headless niri end-to-end tests.
#
#   scripts/test-niri-e2e.sh [--keep] [SCENARIO...]
#   E2E_INPUT_SOURCE=input-method scripts/test-niri-e2e.sh [--keep]
#   E2E_HEADLESS=1 E2E_INPUT_SOURCE=input-method scripts/test-niri-e2e.sh [--keep]
#       [--layout de|fr|us,de:,] [SCENARIO...]
#
# niri needs a DRM device or a parent compositor, so this harness runs a
# private niri *nested* in the current Wayland session (it opens one window
# there) with its own runtime directory, home and configuration, then runs
# the scenarios in scripts/niri-e2e-session.sh against WayExpand's
# production daemon. Nothing touches the running desktop's settings, its
# WayExpand daemon, or the user's configuration. E2E_HEADLESS=1 hosts niri
# in a private headless Sway instead, so it needs no GPU or Wayland session.
#
# NIRI may name a niri binary (for example one built from source without
# installing it); set LD_LIBRARY_PATH for its libraries.
#
# What this does and does not show: output is typed into real Wayland
# windows, focus comes from the production niri IPC tracker, and with
# E2E_INPUT_SOURCE=input-method capture uses the production input-method-v2
# source with its virtual-keyboard pass-through. Keyboard input comes from a
# separate test virtual keyboard, not a physical one. niri 26.04 sends a
# virtual keyboard's keys straight to the client, past the input-method grab,
# so input-method capture can only be tested there with E2E_HEADLESS=1, which
# types into the hosting Sway: niri receives those keys as hardware input.
#
# --layout LAYOUTS[:VARIANTS] starts niri with these XKB layouts and runs the
# layout capture scenarios by default; it needs E2E_HEADLESS=1 and
# E2E_INPUT_SOURCE=input-method.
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
layout=
if [ "${1:-}" = --layout ]; then
    layout=${2:?missing value for --layout}
    shift 2
    case "$layout" in
        *[!a-z0-9,:_-]*)
            printf '%s\n' 'error: --layout takes XKB names such as de or us,de:,' >&2
            exit 2
            ;;
    esac
    if [ "${E2E_HEADLESS:-0}" != 1 ] || [ "${E2E_INPUT_SOURCE:-}" != input-method ]; then
        printf '%s\n' 'error: --layout needs E2E_HEADLESS=1 and E2E_INPUT_SOURCE=input-method' >&2
        exit 2
    fi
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
session_mode=nested
parent_socket=
if [ "${E2E_HEADLESS:-0}" = 1 ]; then
    session_mode='headless in Sway'
    command -v sway >/dev/null || {
        printf '%s\n' 'error: E2E_HEADLESS=1 needs sway to host niri' >&2
        exit 2
    }
else
    parent_display=${WAYLAND_DISPLAY:-}
    if [ -z "$parent_display" ] || [ -z "${XDG_RUNTIME_DIR:-}" ]; then
        printf '%s\n' 'error: run this from a Wayland session, or set E2E_HEADLESS=1' >&2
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
sway_pid=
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
    if [ -n "$sway_pid" ]; then
        kill -TERM -- "-$sway_pid" 2>/dev/null || true
    fi
    reap_session_processes
    if [ -n "$niri_pid" ]; then
        wait "$niri_pid" 2>/dev/null || true
    fi
    if [ -n "$sway_pid" ]; then
        kill -KILL -- "-$sway_pid" 2>/dev/null || true
        wait "$sway_pid" 2>/dev/null || true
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

if [ -n "$layout" ]; then
    layout_variants=
    case "$layout" in *:*) layout_variants=${layout#*:} ;; esac
    printf 'input {\n    keyboard {\n        xkb {\n            layout "%s"\n            variant "%s"\n        }\n    }\n}\n' \
        "${layout%%:*}" "$layout_variants" >>"$work/home/.config/niri/config.kdl"
fi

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

typist_env=()
if [ "${E2E_HEADLESS:-0}" = 1 ]; then
    # Its socket lives in a subdirectory, so the search for niri's below
    # cannot pick it up. niri is its only window and so has its focus.
    mkdir -m 700 "$runtime/host"
    printf 'default_border none\n' >"$work/sway.conf"
    setsid env -i PATH="$PATH" HOME="$work/home" LANG=C.UTF-8 \
        XDG_RUNTIME_DIR="$runtime/host" \
        WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 \
        sway --config "$work/sway.conf" >"$work/sway.log" 2>&1 &
    sway_pid=$!
    for _ in $(seq "$((startup_seconds * 10))"); do
        for candidate in "$runtime"/host/wayland-*; do
            case "$candidate" in
                *.lock | *'*') ;;
                *) [ -S "$candidate" ] && parent_socket=$candidate ;;
            esac
        done
        [ -n "$parent_socket" ] && break
        sleep 0.1
    done
    if [ -z "$parent_socket" ]; then
        printf '%s\n' 'error: the private Sway host did not start; its log:' >&2
        tail -20 "$work/sway.log" >&2
        exit 2
    fi
    session_env+=(LIBGL_ALWAYS_SOFTWARE=1)
    typist_env=(WX_E2E_PARENT_DISPLAY="$parent_socket")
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
env -i "${session_env[@]}" "${typist_env[@]}" \
    WAYLAND_DISPLAY="$wayland_socket" \
    NIRI_SOCKET="$niri_socket" \
    E2E_BIN="$bin" \
    E2E_WORK="$work" \
    E2E_CONFIG="$runtime/expansions.toml" \
    E2E_RESULTS="$results" \
    E2E_SCENARIOS="$*" \
    E2E_LAYOUT="$layout" \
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
# Any other nonzero status, or a missing or partial result set, means the
# session died part-way: never read the scenarios it finished as a pass.
E2E_LIB_RESULTS_ONLY=1 . "$project_dir/scripts/e2e-lib.sh"
e2e_validate_results "$results" "$session_status" "$work/session.out" || exit 2
# A full default run from a source build must also cover every scenario the
# manifest requires for this suite, independently of the plan the session
# wrote. A packaged certification run may run fewer, by installed tools.
if [ -z "${E2E_BIN:-}" ] && [ "$#" -eq 0 ] && [ -z "${layout:-}" ]; then
    e2e_require_scenarios "$results" "niri-${E2E_INPUT_SOURCE:-stdin}" || exit 2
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
printf '\n%s passed, %s failed, %s unverified (niri %s, %s, %s%s, focus tracked over IPC)\n' \
    "$pass" "$fail" "$unverified" \
    "$("$niri" --version 2>/dev/null | awk 'NR == 1 {print $2}')" "$session_mode" "$capture_label" "${layout:+, layout $layout}"
[ "$fail" -eq 0 ] && [ "$unverified" -eq 0 ]
