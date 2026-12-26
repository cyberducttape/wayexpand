#!/bin/sh
# Session driver for the nested COSMIC end-to-end harness.
#
# Runs against the private nested cosmic-comp that scripts/test-cosmic-e2e.sh
# starts; never run it in a real desktop session. The scenarios live in
# scripts/e2e-lib.sh. Here the daemon uses:
#   - capture: --source=stdin (the harness feeds what the "user" typed;
#     real keyboard capture needs /dev/input and is not exercised here), or
#     with E2E_INPUT_SOURCE=input-method the production input-method-v2
#     source, whose unsupported keys pass through its own virtual keyboard,
#   - output: the production wlroots virtual-keyboard backend (or the
#     input-method protocol itself in input-method mode),
#   - focus: the production COSMIC toplevel tracker (ext-foreign-toplevel-list
#     plus COSMIC toplevel state), with compatibility_mode = "tracked-focus".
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

# Focus the window whose app_id is $1 through COSMIC toplevel management.
activate() {
    timeout 5 "$bin/wx-e2e-cosmic-activate" "$1" >>"$case_dir/activate.log" 2>&1 || return 1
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
    # Focus checks need the COSMIC tracker.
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

# No protocol tells clients which surface owns keyboard focus on COSMIC, so
# keystroke output (wlroots virtual keyboard) cannot confirm its target and
# the daemon blocks it. Typing a trigger must leave it untouched and be
# reported as a refusal, never typed blind.
cosmic_refusal_is_reported() {
    status=$(daemon_status) || return 1
    case "$status" in
        *"output_uncertain_total=0"*"output_refused_total="[1-9]*) return 0 ;;
        *) return 1 ;;
    esac
}

scenario_keystroke_route_blocked_without_focus_identity() {
    # Read by route_ready above.
    # shellcheck disable=SC2034
    e2e_expect_blocked_route=1
    write_config <<'EOF'
[[expansion]]
trigger = ";s"
replacement = "no"
EOF
    result=2
    if start_input_method_case start_sink && expand_in e2e-a "" ";s"; then
        if wait_until 30 cosmic_refusal_is_reported; then
            status=$(daemon_status)
            refusal=$(printf '%s\n' "$status" | sed -n 's/^output_last_refusal=//p')
            case "$status" in
                *"window_tracker_identity_source=toplevel-may-not-own-keyboard-focus"*"insertion_assurance=blocked"*)
                    if sink_text_is e2e-a ";s"; then
                        result=0
                    else
                        result=1
                    fi
                    ;;
                *) result=1 ;;
            esac
            printf 'refusal=%s ' "$refusal"
        else
            daemon_status >"$case_dir/status-after-refusal.txt" 2>&1 || true
            result=1
        fi
    fi
    unset e2e_expect_blocked_route
    describe e2e-a
    return "$result"
}

# --- runner -------------------------------------------------------------

# layer-shell-focus-identity is not run here: cosmic-comp keeps the window
# under a keyboard-interactive layer surface (launcher, app library, applet
# popup) "activated", and no protocol offered to ordinary clients reports
# that keyboard focus moved, so the tracker cannot fail closed there. This
# is a documented COSMIC limitation, not a pass. For the same reason the
# tracker withholds the application ID on COSMIC: app-filter-withheld-identity
# checks that a snippet scoped to the focused application stays unexpanded,
# in place of app-filter-follows-focus.
trap e2e_session_exit EXIT
trap 'exit 1' INT TERM

if [ "$e2e_input_source" = input-method ]; then
    run_backend_conformance_suite input-method app-filter-withheld-identity \
        focus-transition-stress-withheld-identity
    exit 0
fi

# Keystroke output is blocked on COSMIC (see above), so the output suite
# cannot run; check the block instead. Expansion works through the input
# method (E2E_INPUT_SOURCE=input-method).
run_scenarios keystroke-route-blocked-without-focus-identity
