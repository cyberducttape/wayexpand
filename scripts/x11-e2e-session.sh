#!/bin/sh
# Session driver for the headless X11 end-to-end harness.
#
# Runs against the private Xvfb that scripts/test-x11-e2e.sh starts; never
# run it in a real desktop session. The scenarios live in
# scripts/e2e-lib.sh. Here the daemon uses:
#   - capture: --source=stdin (the harness feeds what the "user" typed;
#     real keyboard capture needs /dev/input and is not exercised here),
#   - output: the production XTEST backend, with the production X11 layout
#     source,
#   - focus: the production EWMH window tracker, chosen because this is an
#     X11 session, with compatibility_mode = "tracked-focus".
# The "user" types into the focused sink with wx-e2e-type through its own
# XTEST connection, separate from the daemon's.
set -u

# shellcheck source=scripts/e2e-lib.sh
. "$(dirname -- "$0")/e2e-lib.sh"

export WX_E2E_TYPIST=xtest
e2e_output_backend=xtest
e2e_compatibility_mode=tracked-focus
# shellcheck disable=SC2034 # read by scripts/e2e-lib.sh
e2e_sink=wx-e2e-x11-sink
# This private harness deliberately exercises explicitly enabled paced
# compatibility output; production defaults remain limited to 8 characters.
# shellcheck disable=SC2034 # read by scripts/e2e-lib.sh
e2e_keystroke_max_chars=250

# Focus the one window whose WM_CLASS is $1, as a window manager does.
activate() {
    timeout 5 "$bin/wx-e2e-x11-focus" activate "$1" >>"$case_dir/activate.log" 2>&1 || return 1
    wait_until 30 sink_focused "$1"
}

route_ready() {
    case "$1" in
        *"window_tracker_connected=true"*) ;;
        *) return 1 ;;
    esac
    if [ "${e2e_expect_blocked_route:-0}" = 1 ]; then
        case "$1" in
            *"source=stdin"*"backend=xtest"*"insertion_assurance=blocked"*) return 0 ;;
            *) return 1 ;;
        esac
    fi
    case "$1" in
        *"backend=xtest"*"insertion_assurance=compatibility"*) return 0 ;;
    esac
    return 1
}

# --- runner -------------------------------------------------------------

# clipboard-variable and clipboard-empty-fails-closed are not run: the
# {clipboard} variable reads the Wayland clipboard, which an X11 session
# does not have (it fails closed there).
trap end_case EXIT
trap 'exit 1' INT TERM

run_scenarios "expansion-replaces-trigger word-boundary-reinserts-delimiter cursor-placement
multiline-replacement unicode-insertion unicode-spare-keys-are-reused app-filter-follows-focus app-filter-fails-closed
command-expansion-completes focus-change-during-expansion target-closes-during-expansion
config-reload daemon-restart keystroke-route-refuses-without-consent"
