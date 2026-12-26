#!/usr/bin/env bash
# Headless X11 end-to-end tests.
#
#   scripts/test-x11-e2e.sh [--keep] [SCENARIO...]
#
# Starts a private Xvfb server (XVFB may name the binary) with its own
# runtime directory and home, and runs the scenarios in
# scripts/x11-e2e-session.sh against WayExpand's production daemon. Nothing
# touches the running desktop, its WayExpand daemon, or the user's
# configuration. Xvfb needs no GPU and no parent display, so CI runs this.
#
# What this does and does not show: output is typed with the production
# XTEST backend into real X windows, focus comes from the production EWMH
# tracker, and the keyboard layout from the production X11 layout source.
# Xvfb has no window manager; wx-e2e-x11-focus stands in for one, setting
# the input focus and _NET_ACTIVE_WINDOW the way a window manager does.
# Capture is simulated on stdin, as in the other harnesses, and the user's
# typing comes from a separate XTEST client, not a physical keyboard.
#
# --keep leaves the work directory (logs, sink states) for inspection.
set -euo pipefail

keep=false
if [ "${1:-}" = --keep ]; then
    keep=true
    shift
fi
project_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)

xvfb=${XVFB:-$(command -v Xvfb || true)}
if [ -z "$xvfb" ] || [ ! -x "$xvfb" ]; then
    printf '%s\n' 'error: Xvfb is required (or set XVFB=/path/to/Xvfb)' >&2
    exit 2
fi
for tool in jq mkfifo timeout; do
    command -v "$tool" >/dev/null || {
        printf 'error: %s is required\n' "$tool" >&2
        exit 2
    }
done

cd "$project_dir"
target_dir=${CARGO_TARGET_DIR:-"$project_dir/target"}
case "$target_dir" in
    /*) ;;
    *) target_dir="$project_dir/$target_dir" ;;
esac
export CARGO_TARGET_DIR="$target_dir"
if [ -z "${E2E_BIN:-}" ]; then
    cargo build --quiet --locked -p wayexpand -p wayexpand-daemon -p wayexpand-e2e \
        --manifest-path "$project_dir/Cargo.toml"
fi
bin=${E2E_BIN:-"$target_dir/debug"}
work=$(mktemp -d "$target_dir/x11-e2e.XXXXXX")
chmod 700 "$work"
runtime=$(mktemp -d /tmp/wxe2e.XXXXXX)
chmod 700 "$runtime"
mkdir -m 700 "$work/home"
results="$work/results.txt"
: >"$results"

xvfb_pid=
wm_pid=
# Stop every process of this user whose private runtime or HOME belongs to
# this run; no unrelated process can have either value.
process_uses() {
    local environment
    environment=$( { tr '\0' '\n' <"/proc/$1/environ"; } 2>/dev/null ) || return 1
    printf '%s\n' "$environment" | grep -Fxq -e "XDG_RUNTIME_DIR=$runtime" -e "HOME=$work/home"
}
reap_session_processes() {
    local pid attempt pids
    for pid in $(ps -u "$(id -u)" -o pid=); do
        process_uses "$pid" && kill "$pid" 2>/dev/null || true
    done
    attempt=0
    while [ "$attempt" -lt 20 ]; do
        attempt=$((attempt + 1))
        pids=
        for pid in $(ps -u "$(id -u)" -o pid=); do
            process_uses "$pid" && pids="$pids $pid"
        done
        [ -z "$pids" ] && return
        sleep 0.1
    done
    for pid in $pids; do
        kill -KILL "$pid" 2>/dev/null || true
    done
}
cleanup() {
    reap_session_processes
    for pid in $wm_pid $xvfb_pid; do
        kill "$pid" 2>/dev/null || true
        wait "$pid" 2>/dev/null || true
    done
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
    XDG_SESSION_TYPE=x11
    # An X11 desktop's name must not select that desktop's Wayland routes.
    XDG_CURRENT_DESKTOP="${E2E_X11_DESKTOP:-GNOME}"
    # This unmanaged test session has no delegated cgroup; select the
    # compatibility path explicitly.
    WAYEXPAND_PROCESS_CGROUP=disabled
)
if [ -n "${LD_LIBRARY_PATH:-}" ]; then
    session_env+=(LD_LIBRARY_PATH="$LD_LIBRARY_PATH")
fi
# Restart count for unicode-spare-keys-survive-restarts.
if [ -n "${E2E_SPARE_RESTARTS:-}" ]; then
    session_env+=(E2E_SPARE_RESTARTS="$E2E_SPARE_RESTARTS")
fi

# -displayfd picks a free display number and reports it once the server
# accepts connections. No TCP listener; local clients need no cookie.
exec {display_fd}<> <(:)
env -i "${session_env[@]}" "$xvfb" -displayfd "$display_fd" -nolisten tcp \
    -screen 0 1024x768x24 >"$work/xvfb.log" 2>&1 &
xvfb_pid=$!
display=
if read -r -t 30 display <&"$display_fd"; then :; fi
exec {display_fd}<&-
case "$display" in
    '' | *[!0-9]*)
        printf '%s\n' 'error: Xvfb did not start; server log:' >&2
        tail -20 "$work/xvfb.log" >&2
        exit 2
        ;;
esac

env -i "${session_env[@]}" DISPLAY=":$display" "$bin/wx-e2e-x11-focus" wm \
    >"$work/wm.out" 2>"$work/wm.log" &
wm_pid=$!
for _ in $(seq 50); do
    grep -qx ready "$work/wm.out" 2>/dev/null && break
    sleep 0.1
done
grep -qx ready "$work/wm.out" || {
    printf '%s\n' 'error: the stand-in window manager did not start:' >&2
    cat "$work/wm.log" >&2
    exit 2
}

session_status=0
env -i "${session_env[@]}" \
    DISPLAY=":$display" \
    E2E_BIN="$bin" \
    E2E_WORK="$work" \
    E2E_CONFIG="$runtime/expansions.toml" \
    E2E_RESULTS="$results" \
    E2E_SCENARIOS="$*" \
    timeout 900 "$project_dir/scripts/x11-e2e-session.sh" \
    >"$work/session.out" 2>&1 || session_status=$?

# Spare-keycode ownership and XTEST error reporting need a second X client
# and a deliberately bad request, which the scenarios cannot express. They
# run against this private server only, and only in a source build (a
# packaged certification run has no cargo), when no scenarios are named.
if [ -z "${E2E_BIN:-}" ] && [ -z "$*" ]; then
    if env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET XDG_SESSION_TYPE=x11 DISPLAY=":$display" \
        cargo test --quiet --locked -p wayexpand-backend-x11 --lib \
        --manifest-path "$project_dir/Cargo.toml" -- --ignored --test-threads=1 xvfb_ \
        >"$work/xtest-server-checks.log" 2>&1; then
        printf 'pass xtest-server-checks %s\n' \
            "$(grep -o '[0-9]* passed' "$work/xtest-server-checks.log" | head -1)" >>"$results"
    else
        printf 'fail xtest-server-checks see %s\n' "$work/xtest-server-checks.log" >>"$results"
        keep=true
    fi
fi

if [ "$session_status" -eq 124 ] || [ "$session_status" -eq 137 ]; then
    printf '%s\n' 'error: the X11 session exceeded its timeout' >&2
    tail -20 "$work/session.out" >&2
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
    e2e_require_scenarios "$results" "x11" || exit 2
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
printf '\n%s passed, %s failed, %s unverified (Xvfb, capture simulated, XTEST output, focus from EWMH)\n' \
    "$pass" "$fail" "$unverified"
[ "$fail" -eq 0 ] && [ "$unverified" -eq 0 ]
