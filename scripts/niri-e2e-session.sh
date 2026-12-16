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

# With WX_E2E_PARENT_DISPLAY (headless mode) the user types into the private
# compositor that hosts niri, which niri receives as hardware input: niri
# 26.04 does not pass virtual keyboards through the input-method grab.
if [ -n "${WX_E2E_PARENT_DISPLAY:-}" ]; then
    export WX_E2E_TYPIST=parent
else
    export WX_E2E_TYPIST=wlroots
fi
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

# compositor_layouts_are LAYOUTS: niri reports exactly these (comma separated)
# layouts, in order. It names them as xkeyboard-config describes them.
compositor_layouts_are() {
    expected_names=
    old_ifs=$IFS
    IFS=,
    for layout_name in $1; do
        case "$layout_name" in
            us) described='English (US)' ;;
            de) described=German ;;
            fr) described=French ;;
            *) IFS=$old_ifs; return 1 ;;
        esac
        expected_names="$expected_names$described;"
    done
    IFS=$old_ifs
    [ "$(niri msg --json keyboard-layouts | jq -r '[.names[] + ";"] | add')" = "$expected_names" ]
}

# Switch to the second layout, for niri and for the typist.
switch_layout() {
    niri msg action switch-layout next >>"$case_dir/niri-msg.log" 2>&1 || return 1
    wait_until 30 second_layout_is_active || return 1
    typist_layout 2
}

second_layout_is_active() {
    [ "$(niri msg --json keyboard-layouts | jq .current_idx)" = 1 ]
}

# typist_layout N: the host keyboard has the keys of the Nth layout.
typist_layout() {
    layout_variants=
    case "${E2E_LAYOUT:-us}" in
        *:*) layout_variants=${E2E_LAYOUT#*:} ;;
    esac
    layout_names=${E2E_LAYOUT:-us}
    layout_names=${layout_names%%:*}
    WX_E2E_PARENT_LAYOUT="$(printf '%s' "$layout_names" | cut -d, -f"$1"):$(printf '%s' "$layout_variants" | cut -d, -f"$1")"
    export WX_E2E_PARENT_LAYOUT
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

typist_layout 1
if [ -n "${E2E_LAYOUT:-}" ]; then
    case "$E2E_LAYOUT" in
        *,*) run_scenarios input-method-layout-switch ;;
        *) run_scenarios 'input-method-layout-capture input-method-layout-dead-key' ;;
    esac
    exit 0
fi

if [ "$e2e_input_source" = input-method ]; then
    run_backend_conformance_suite input-method app-filter-follows-focus layer-shell-focus-identity \
        focus-transition-stress
    exit 0
fi

run_backend_conformance_suite output app-filter-follows-focus layer-shell-focus-identity \
    focus-transition-stress
