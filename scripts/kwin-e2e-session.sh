#!/bin/sh
# Session driver for the headless KWin end-to-end harness.
#
# Runs inside the private session that scripts/test-kwin-e2e.sh starts
# (dbus-run-session + kwin_wayland --virtual); never run it in a real
# desktop session. The scenarios live in scripts/e2e-lib.sh. Here the
# daemon uses:
#   - capture: --source=stdin (the harness feeds what the "user" typed;
#     real keyboard capture needs /dev/input and is not exercised here),
#   - output: the production libei backend, reaching KWin's EIS through
#     wx-e2e-eis-relay instead of the RemoteDesktop portal,
#   - focus: the production KWin window tracker on the private bus, with
#     compatibility_mode = "tracked-focus".
# The "user" types into the focused sink with wx-e2e-type (also libei).
set -u

# shellcheck source=scripts/e2e-lib.sh
. "$(dirname -- "$0")/e2e-lib.sh"

export LIBEI_SOCKET="$XDG_RUNTIME_DIR/eis.sock"
export WX_E2E_TYPIST=libei
e2e_output_backend=libei
e2e_compatibility_mode=tracked-focus
# This private harness deliberately exercises explicitly enabled paced
# compatibility output; production defaults remain limited to 8 characters.
e2e_keystroke_max_chars=250
e2e_input_source=${E2E_INPUT_SOURCE:-stdin}

# Activate the window whose app_id is $1 through KWin scripting.
activate() {
    script="$case_dir/activate-$1.js"
    cat >"$script" <<EOF
// The newest match: a window that just closed can still be listed.
const target = workspace.windowList().filter((window) => window.resourceClass === "$1" || window.desktopFileName === "$1").pop();
if (target) {
    workspace.activeWindow = target;
}
EOF
    # A unique name per call, so a reload never collides with a live plugin.
    activate_seq=$((${activate_seq:-0} + 1))
    plugin="wx-e2e-activate-$$-$1-$activate_seq"
    id=$(gdbus call --session --dest org.kde.KWin --object-path /Scripting \
        --method org.kde.kwin.Scripting.loadScript "$script" "$plugin" 2>>"$case_dir/kwin-script.log" |
        sed -n 's/^(\([0-9-]*\),)$/\1/p')
    if [ -z "$id" ] || [ "$id" -lt 0 ]; then
        log "could not load activation script for $1"
        return 1
    fi
    # Scripting.start runs every loaded script that is not yet running;
    # Script.run on a reused ID can silently do nothing.
    gdbus call --session --dest org.kde.KWin --object-path /Scripting \
        --method org.kde.kwin.Scripting.start >/dev/null 2>>"$case_dir/kwin-script.log"
    gdbus call --session --dest org.kde.KWin --object-path /Scripting \
        --method org.kde.kwin.Scripting.unloadScript "$plugin" >/dev/null 2>>"$case_dir/kwin-script.log"
    wait_until 30 focused_app_is "$1" || wait_until 30 sink_focused "$1"
}

# --- keyboard layout --------------------------------------------------

# compositor_layouts_are LAYOUTS: KWin reports exactly these (comma
# separated) layouts, in order.
compositor_layouts_are() {
    reported=$(gdbus call --session --dest org.kde.keyboard --object-path /Layouts \
        --method org.kde.KeyboardLayouts.getLayoutsList 2>/dev/null |
        grep -o "('[a-z]*'" | tr -d "('" | paste -sd, -)
    [ "$reported" = "$1" ]
}

# With several layouts, tell the test typist which group KWin has active
# (see wx-e2e-type); the daemon gets it from its own KWin layout provider.
export_typist_layout() {
    case "${E2E_LAYOUT:-}" in
        *,*) ;;
        *) unset WX_E2E_ACTIVE_LAYOUT; return 0 ;;
    esac
    group=$(gdbus call --session --dest org.kde.keyboard --object-path /Layouts \
        --method org.kde.KeyboardLayouts.getLayout 2>/dev/null |
        sed -n 's/^(uint32 \([0-9]*\),)$/\1/p')
    [ -n "$group" ] || return 1
    WX_E2E_ACTIVE_LAYOUT="$group:${E2E_LAYOUT%%:*}:${E2E_LAYOUT#*:}"
    export WX_E2E_ACTIVE_LAYOUT
}
if [ -n "${E2E_LAYOUT:-}" ]; then
    export_typist_layout || log 'could not read the active KWin layout'
fi

switch_layout() {
    gdbus call --session --dest org.kde.keyboard --object-path /Layouts \
        --method org.kde.KeyboardLayouts.switchToNextLayout >>"$case_dir/layout.log" 2>&1 ||
        return 1
    sleep 0.5
    export_typist_layout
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
    if [ "${e2e_expect_blocked_route:-0}" = 1 ]; then
        case "$1" in
            *"source=stdin"*"backend=libei"*"window_tracker_connected=true"*)
                return 0
                ;;
            *) return 1 ;;
        esac
    fi
    # Output is connected once the route reports its assurance, and focus
    # checks need the KWin tracker.
    case "$1" in
        *"window_tracker_connected=true"*) ;;
        *) return 1 ;;
    esac
    case "$1" in
        *"insertion_assurance=compatibility"*) return 0 ;;
    esac
    return 1
}

# --- runner -------------------------------------------------------------

if ! wait_until 50 gdbus introspect --session --dest org.kde.KWin --object-path /Scripting >/dev/null 2>&1; then
    printf 'unverified session KWin did not appear on the private bus\n' >>"$results"
    exit 0
fi
relay_pid=
# Whatever happens, leave no process behind: KWin ends the session when
# this script exits, but background children would outlive it.
stop_everything() {
    end_case
    if [ -n "$relay_pid" ]; then
        kill "$relay_pid" 2>/dev/null || true
        wait "$relay_pid" 2>/dev/null || true
    fi
}
trap "e2e_session_exit stop_everything" EXIT
trap 'exit 1' INT TERM
start_relay() {
    rm -f "$LIBEI_SOCKET"
    "$bin/wx-e2e-eis-relay" "$LIBEI_SOCKET" >>"$work/relay.log" 2>&1 &
    relay_pid=$!
    wait_until 50 test -S "$LIBEI_SOCKET"
}

# Revoke emulated input: stopping the relay closes every EIS connection
# through it, as when the compositor or portal withdraws access.
revoke_output() {
    kill "$relay_pid" 2>/dev/null || return 1
    wait "$relay_pid" 2>/dev/null
    relay_pid=
}

restore_output() {
    start_relay
}

if ! start_relay; then
    relay_diagnostic=$(tail -5 "$work/relay.log" 2>/dev/null | tr '\n' ' ' | cut -c 1-512)
    printf 'unverified session the EIS relay did not start: %s\n' \
        "${relay_diagnostic:-no relay output}" >>"$results"
    exit 0
fi

if [ -n "${E2E_LAYOUT:-}" ]; then
    # A session started with --layout runs that layout's scenarios.
    case "$E2E_LAYOUT" in
        de) run_scenarios "layout-de-altgr-ascii layout-de-umlauts
layout-de-dead-key-only-ascii-is-refused layout-de-dead-key-letter-is-refused" ;;
        fr) run_scenarios "layout-fr-azerty" ;;
        us:altgr-intl) run_scenarios "layout-altgr-intl-dead-keys layout-altgr-intl-accents" ;;
        us:intl) run_scenarios "layout-us-intl-punctuation layout-us-intl-accents" ;;
        ru) run_scenarios "layout-ru-cyrillic layout-ru-latin-is-refused" ;;
        us,de:,) run_scenarios "layout-multi-layout-switch layout-change-during-unicode-expansion" ;;
        *) run_scenarios "expansion-replaces-trigger" ;;
    esac
elif [ "$e2e_input_source" = input-method ]; then
    run_backend_conformance_suite input-method app-filter-follows-focus \
        form-returns-to-origin form-focus-moved-fails-closed
else
    # Physical overlap remains a separate, not-yet-certified production case.
    # The headless regressions below check that the default short output limit
    # refuses before deletion, while an explicitly raised configured limit
    # can deliver a longer replacement to the test client.
run_default_suite=0
[ "$scenarios" = all ] && run_default_suite=1
run_backend_conformance_suite output app-filter-follows-focus focus-transition-stress \
    unreachable-character-is-refused output-latency \
    paced-output-over-limit-refuses-before-erasing \
    paced-output-raised-limit-applies paced-refusal-preserves-follow-up-input \
    batched-stdin-lines-are-not-quarantined browser-expansion-does-not-paste-stale-clipboard \
    keystroke-route-refuses-without-consent
if [ "$run_default_suite" -eq 1 ]; then
    # Keep the raw paste-chord check in the ordinary KWin job. The
    # password-clipboard scenario below exercises the same production path
    # after trigger deletion, but this isolated case distinguishes a broken
    # Ctrl+Shift+V chord from a clipboard ownership/lifetime failure.
    scenarios=all
    run_scenarios terminal-paste-shortcut
    # Clipboard features of the paste route, in real applications.
    scenarios=all
    run_scenarios "terminal-paste-primary-selection terminal-paste-keeps-image-clipboard
        rich-snippet-pastes-html"
fi
fi
