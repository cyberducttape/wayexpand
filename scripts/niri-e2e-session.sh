#!/bin/sh
# Session driver for the nested niri end-to-end harness.
#
# Runs against the private nested niri that scripts/test-niri-e2e.sh
# starts; never run it in a real desktop session. The scenarios live in
# scripts/e2e-lib.sh. Here the daemon uses:
#   - capture: --source=stdin (the harness feeds what the "user" typed;
#     real keyboard capture needs /dev/input and is not exercised here), or
#     with E2E_INPUT_SOURCE=input-method the production input-method-v2
#     source, whose unsupported keys pass through its own virtual keyboard,
#   - output: the production wlroots virtual-keyboard backend (or the
#     input-method protocol itself in input-method mode),
#   - focus: the production niri IPC window tracker on this session's
#     NIRI_SOCKET, with compatibility_mode = "tracked-focus".
# The "user" types into the focused sink with wx-e2e-type through its own
# wlroots virtual keyboard, separate from the daemon's.
set -u

# shellcheck source=scripts/e2e-lib.sh
. "$(dirname -- "$0")/e2e-lib.sh"

export WX_E2E_TYPIST=wlroots
e2e_output_backend=wlroots
e2e_compatibility_mode=tracked-focus
# This private harness deliberately exercises explicitly enabled paced
# compatibility output; production defaults remain limited to 8 characters.
e2e_keystroke_max_chars=250
e2e_input_source=${E2E_INPUT_SOURCE:-stdin}
# The input method should be connected before a field enables text input,
# as at login, so start the daemon first.
# shellcheck disable=SC2034 # read by scripts/e2e-lib.sh
e2e_input_method_starts_first=1

# Focus the one window whose app_id is $1 through niri IPC.
activate() {
    window_id=$(niri msg --json windows 2>>"$case_dir/niri-msg.log" |
        jq -r --arg app "$1" '[.[] | select(.app_id == $app)] | if length == 1 then .[0].id else empty end') ||
        return 1
    [ -n "$window_id" ] || return 1
    niri msg action focus-window --id "$window_id" >>"$case_dir/niri-msg.log" 2>&1 || return 1
    wait_until 30 sink_focused "$1"
}

route_ready() {
    if [ "$e2e_input_source" = input-method ]; then
        case "$1" in
            *"source=input-method"*"backend=input-method-v2"*"state=connected"*"window_tracker_connected=true"*)
                return 0
                ;;
            *) return 1 ;;
        esac
    fi
    # Focus checks need the niri tracker.
    case "$1" in
        *"window_tracker_connected=true"*) ;;
        *) return 1 ;;
    esac
    if [ "${e2e_expect_blocked_route:-0}" = 1 ]; then
        case "$1" in
            *"source=stdin"*"backend=wlroots-virtual-keyboard"*"insertion_assurance=blocked"*)
                return 0
                ;;
            *) return 1 ;;
        esac
    fi
    case "$1" in
        *"backend=wlroots-virtual-keyboard"*) ;;
        *) return 1 ;;
    esac
    case "$1" in
        *"insertion_assurance=compatibility"*) return 0 ;;
    esac
    return 1
}

# --- runner -------------------------------------------------------------

startup_seconds=${E2E_NIRI_STARTUP_SECONDS:-60}
if ! wait_until "$((startup_seconds * 10))" niri msg version \
    >"$E2E_WORK/niri-startup.log" 2>&1; then
    printf 'unverified session niri did not answer on its IPC socket\n' >>"$results"
    tail -20 "$E2E_WORK/niri-startup.log" >&2
    if [ -f "$E2E_WORK/niri.log" ]; then
        tail -30 "$E2E_WORK/niri.log" >&2
    fi
    exit 0
fi
trap end_case EXIT
trap 'exit 1' INT TERM

if [ "$e2e_input_source" = input-method ]; then
    run_scenarios "input-method-expansion input-method-pass-through input-method-password-field input-method-pin-field layer-shell-focus-identity"
    exit 0
fi

run_scenarios "expansion-replaces-trigger word-boundary-reinserts-delimiter cursor-placement
multiline-replacement unicode-insertion app-filter-follows-focus app-filter-fails-closed
command-expansion-completes focus-change-during-expansion target-closes-during-expansion
config-reload daemon-restart clipboard-variable layer-shell-focus-identity
clipboard-empty-fails-closed keystroke-route-refuses-without-consent"
