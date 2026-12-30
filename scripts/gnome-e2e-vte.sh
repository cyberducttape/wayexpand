# shellcheck shell=sh
# VTE terminal checks of the GNOME acceptance run, sourced by its session
# script (scripts/test-gnome-e2e.sh) and by scripts/test-gnome-e2e-vte.sh,
# which drives them with stand-in commands. They use the session's log,
# run_vte_case, vte_received_exactly, run_vte_preedit_off_cases and
# run_vte_restart_cases.

# Seconds since the epoch. Retry loops run to a deadline instead of counting
# attempts, so a slow command cannot stretch a loop far past its budget.
now_seconds() { date +%s; }

# Run COMMAND... every 0.1 s until it succeeds or SECONDS have passed. The
# command must bound itself; this bounds how long it is retried.
retry_until() {
    retry_deadline=$(($(now_seconds) + $1))
    shift
    until "$@"; do
        [ "$(now_seconds)" -lt "$retry_deadline" ] || return 1
        sleep 0.1
    done
}

# Whether IBus reports ENGINE as active. An IBus that no longer answers must
# not hold the run.
# Also called through retry_until and by the session's restart helper.
# shellcheck disable=SC2329
active_ibus_engine_is() {
    timeout 5 ibus engine 2>/dev/null | grep -Fx "$1" >/dev/null
}

# Ask GNOME Shell to activate the IBus input source ENGINE; output to LOG.
# Called through retry_until.
# shellcheck disable=SC2329
activate_ibus_source() {
    timeout 15 "$E2E_BIN_DIR/wx-e2e-gnome-tracker" --activate-source ibus "$1" >"$2" 2>&1
}

# The planned VTE runs as "IM:ROUND", ROUNDS rounds, IBus module first.
vte_rounds() {
    seq "$1" | sed 's/^/ibus:/; p; s/^ibus:/wayland:/'
}

# Measure whether a generic IBus engine can replace a trigger in a VTE
# terminal, which reports no surrounding text: forwarded BackSpaces, then the
# replacement as CommitText or as forwarded keys, through GTK's IBus module
# and through GNOME's own input method (GTK's Wayland module). These stand-in
# engines are diagnostics: every outcome is a "probe" line, none fails the
# run, and none may keep the WayExpand checks after them from running. The
# configured input sources are restored on every path.
run_vte_standin_probes() {
    if ! timeout 10 ibus list-engine --name-only 2>/dev/null | grep -Fx wxprobe-commit >/dev/null; then
        log "probe gnome-vte-standin error: IBus did not load the stand-in probe engines"
        return 0
    fi
    # Every step below is checked explicitly: under the session's "set -eu"
    # an unchecked failure here would end the run before the required
    # WayExpand checks (WX-1230B-04). The private session's settings are
    # in-memory and end with it, so an interrupted run leaves nothing.
    if ! saved_sources=$(timeout 10 gsettings get org.gnome.desktop.input-sources sources 2>&1); then
        log "probe gnome-vte-standin error: the configured input sources could not be read: $saved_sources"
        return 0
    fi
    if ! standin_error=$(timeout 10 gsettings set org.gnome.desktop.input-sources sources \
        "$(printf '%s' "$saved_sources" | sed "s/]\$/, ('ibus', 'wxprobe-commit'), ('ibus', 'wxprobe-keys')]/")" 2>&1); then
        log "probe gnome-vte-standin error: the stand-in input sources could not be added: $standin_error"
        restore_input_sources "$saved_sources"
        return 0
    fi
    for probe_engine in commit keys; do
        if ! retry_until 10 activate_ibus_source "wxprobe-$probe_engine" \
            "$E2E_WORK/vte-probe-activate-$probe_engine.log"; then
            log "probe gnome-vte-$probe_engine error: GNOME could not activate the probe engine: $(tr '\n' ' ' <"$E2E_WORK/vte-probe-activate-$probe_engine.log" 2>/dev/null)"
            continue
        fi
        if ! retry_until 10 active_ibus_engine_is "wxprobe-$probe_engine"; then
            log "probe gnome-vte-$probe_engine error: IBus did not switch to the probe engine"
            continue
        fi
        for probe_run in $(vte_rounds "$1"); do
            probe_im=${probe_run%%:*}
            probe_case="vte-$probe_im-$probe_engine-${probe_run#*:}"
            probe_log="$E2E_WORK/vte-probe-$probe_case.log"
            rm -f "$XDG_RUNTIME_DIR/wxprobe-contexts.log"
            if ! run_vte_case "$probe_case" "$probe_im" "org.wayexpand.GnomeVteProbe.$probe_im$probe_engine"; then
                log "probe gnome-$probe_case error: the stand-in terminal case did not complete"
            fi
            if [ ! -f "$probe_log" ]; then
                log "probe gnome-$probe_case error: the probe terminal left no log"
                continue
            fi
            log "probe gnome-$probe_case $(grep -E '^probe-(result|error)' "$probe_log" | tail -n 1)"
            log "probe gnome-$probe_case-context $(grep -F trigger "$XDG_RUNTIME_DIR/wxprobe-contexts.log" 2>/dev/null | tail -n 1)"
            if ! grep -q '^probe-result' "$probe_log"; then
                tail -n 5 "$probe_log" | sed 's/^/  /'
            fi
        done
    done
    restore_input_sources "$saved_sources"
}

# Put the input sources back as they were read; a failure is reported, and
# the required checks that follow establish WayExpand's activation anyway.
restore_input_sources() {
    if ! restore_error=$(timeout 10 gsettings set org.gnome.desktop.input-sources sources "$1" 2>&1); then
        log "probe gnome-vte-standin error: the input sources could not be restored: $restore_error"
    fi
}

# The VTE terminal checks: the stand-in probes above, then WayExpand's own
# engine, which the run requires.
# Called by the session script.
# shellcheck disable=SC2329
run_vte_probe() {
    if ! python3 -c 'import gi; gi.require_version("Gtk", "4.0"); gi.require_version("Vte", "3.91")' \
        >/dev/null 2>&1; then
        if [ "${E2E_REQUIRE_VTE:-0}" = 1 ]; then
            log "fail gnome-vte-dependencies E2E_REQUIRE_VTE=1, but the GTK 4 VTE introspection data (gir1.2-vte-3.91 / vte291-gtk4) is not installed"
        else
            log "probe gnome-vte skipped: the GTK 4 VTE introspection data is not installed"
        fi
        return 0
    fi
    # Validated before the stand-ins run: the WayExpand checks need it
    # whatever becomes of them. It was once set only after both stand-ins
    # activated, and when neither did, the unset count silently emptied the
    # WayExpand rounds (WX-1230-01).
    probe_rounds=${E2E_VTE_PROBE_ROUNDS:-3}
    case "$probe_rounds" in
        '' | *[!0-9]* | 0*)
            log "fail gnome-vte-probe-rounds E2E_VTE_PROBE_ROUNDS must be a positive number, not '$probe_rounds'"
            return 0
            ;;
    esac
    run_vte_standin_probes "$probe_rounds"
    # Required from here on: WayExpand must be the active engine again.
    if ! retry_until 15 activate_ibus_source wayexpand "$E2E_WORK/vte-probe-restore.log"; then
        log "fail gnome-vte-wayexpand-activate GNOME could not activate WayExpand: $(tr '\n' ' ' <"$E2E_WORK/vte-probe-restore.log")"
        return 0
    fi
    if ! retry_until 10 active_ibus_engine_is wayexpand; then
        log "fail gnome-vte-wayexpand-activate IBus did not switch to WayExpand (active: $(timeout 5 ibus engine 2>&1 | head -n 1))"
        return 0
    fi
    # WayExpand's own engine with ibus_terminal_preedit: the trigger is held
    # as preedit and replaced, so the terminal receives only the replacement.
    for probe_run in $(vte_rounds "$probe_rounds"); do
        probe_im=${probe_run%%:*}
        probe_case="vte-wayexpand-$probe_im-${probe_run#*:}"
        run_vte_case "$probe_case" "$probe_im" "org.wayexpand.GnomeVteTerminal.$probe_im"
        if vte_received_exactly "$probe_case" expanded; then
            log "pass gnome-$probe_case the terminal received only the replacement"
        else
            log "fail gnome-$probe_case $(grep -E '^probe-(result|error)' "$E2E_WORK/vte-probe-$probe_case.log" | tail -n 1)"
            tail -n 5 "$E2E_WORK/vte-probe-$probe_case.log" | sed 's/^/  /'
        fi
    done
    run_vte_preedit_off_cases
    run_vte_restart_cases
}
