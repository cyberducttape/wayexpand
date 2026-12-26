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

# --- X11 clipboard -------------------------------------------------------

# The shared clipboard scenarios seed the Wayland clipboard with wl-copy.
# Here wx-e2e-x11-clip owns the X11 CLIPBOARD selection instead, and the
# daemon reads it at render time.
x11_clipboard_case() {
    # Not `expected`: user_types (through expand_in) sets that global.
    clip_expected=$1
    shift
    clipboard_config
    start_input_method_case start_sink || return 2
    clip_pid=
    if [ "$#" -gt 0 ]; then
        "$bin/wx-e2e-x11-clip" serve "$@" >>"$case_dir/clipboard.log" 2>&1 &
        clip_pid=$!
        sleep 0.5
        kill -0 "$clip_pid" 2>/dev/null || {
            printf 'wx-e2e-x11-clip could not own the clipboard'
            return 2
        }
    fi
    result=2
    if activate e2e-a && expand_in e2e-a "" ";q"; then
        if [ "$clip_expected" = ";q" ]; then
            # Fails closed: give a read time to finish, then nothing changed.
            sleep 1.5
            sink_text_is e2e-a ";q"
        else
            wait_until 50 sink_text_is e2e-a "$clip_expected"
        fi
        result=$?
    fi
    if [ -n "$clip_pid" ]; then
        kill "$clip_pid" 2>/dev/null || true
        wait "$clip_pid" 2>/dev/null || true
    fi
    describe e2e-a
    return "$result"
}

scenario_x11_clipboard_variable() {
    x11_clipboard_case hello hello 60
}

scenario_x11_clipboard_incremental_transfer() {
    # The owner answers with the ICCCM INCR protocol in 64-byte chunks.
    x11_clipboard_case "$(printf '%0200d' 0 | tr 0 x)" '@repeat:x:200' 60 --incr 64
}

scenario_x11_clipboard_empty_fails_closed() {
    # Nothing owns CLIPBOARD on the fresh Xvfb display.
    x11_clipboard_case ";q"
}

# Owners that fail the paste: each must leave the trigger untouched.
scenario_x11_clipboard_refused_fails_closed() {
    x11_clipboard_case ";q" hello 60 --refuse
}

scenario_x11_clipboard_silent_owner_fails_closed() {
    x11_clipboard_case ";q" hello 60 --silent
}

scenario_x11_clipboard_stalled_transfer_fails_closed() {
    x11_clipboard_case ";q" '@repeat:x:200' 60 --incr 64 --stall-after 1
}

scenario_x11_clipboard_owner_exit_fails_closed() {
    x11_clipboard_case ";q" '@repeat:x:200' 60 --incr 64 --exit-after 1
}

scenario_x11_clipboard_invalid_utf8_fails_closed() {
    x11_clipboard_case ";q" '@hex:68ff69' 60
}

scenario_x11_clipboard_oversized_fails_closed() {
    # More than the 1 MiB clipboard limit, announced by INCR.
    x11_clipboard_case ";q" '@repeat:x:1100000' 60 --incr 65536
}

# --- runner -------------------------------------------------------------

trap e2e_session_exit EXIT
trap 'exit 1' INT TERM

run_backend_conformance_suite output-x11 app-filter-follows-focus unicode-spare-keys-are-reused unicode-spare-keys-survive-restarts \
    x11-clipboard-variable x11-clipboard-incremental-transfer x11-clipboard-empty-fails-closed \
    x11-clipboard-refused-fails-closed x11-clipboard-silent-owner-fails-closed \
    x11-clipboard-stalled-transfer-fails-closed x11-clipboard-owner-exit-fails-closed \
    x11-clipboard-invalid-utf8-fails-closed x11-clipboard-oversized-fails-closed
