# shellcheck shell=sh
# Which ibus-daemon serves the GNOME acceptance session after XWayland starts.
# Sourced by the session script (scripts/test-gnome-e2e.sh) and by
# scripts/test-gnome-e2e-ibus.sh, which drives it with a made-up process table.
# Needs log(), $display, $xwayland_pid and XDG_CONFIG_HOME.
# shellcheck disable=SC2154

ibus_proc=${E2E_PROC_ROOT:-/proc}

# Start time of a process in clock ticks since boot (field 22 of its stat
# file; the command name in field 2 may contain spaces).
process_start_ticks() {
    stat_line=$(cat "$ibus_proc/$1/stat" 2>/dev/null) || return 1
    printf '%s\n' "${stat_line##*) }" | awk '{ print $20 }'
}

# Every ibus-daemon in the process table, as "PID START STATE" lines. The
# start time tells a process from a later one with the same PID.
ibus_daemon_processes() {
    for ibus_entry in "$ibus_proc"/[0-9]*; do
        # Processes come and go while this runs.
        { read -r ibus_comm <"$ibus_entry/comm"; } 2>/dev/null || continue
        [ "$ibus_comm" = ibus-daemon ] || continue
        ibus_stat=$(cat "$ibus_entry/stat" 2>/dev/null) || continue
        printf '%s %s\n' "${ibus_entry##*/}" \
            "$(printf '%s\n' "${ibus_stat##*) }" | awk '{ print $20, $1 }')"
    done
}

# The ones that still run, as "PID START". One that has exited stays listed
# until its parent collects it, and in a container without an init nothing
# collects those of a Shell that has gone.
live_ibus_daemons() {
    awk 'NF && $3 != "Z" && $3 != "X" && $3 != "x" { print $1, $2 }'
}

ibus_address_pid() {
    sed -n 's/^IBUS_DAEMON_PID=//p' \
        "$XDG_CONFIG_HOME/ibus/bus/"*"-unix-$display" 2>/dev/null | head -n 1
}

daemon_runs_with_xim() {
    tr '\0' '\n' <"$ibus_proc/$1/cmdline" 2>/dev/null | grep -Fx -- --xim >/dev/null
}

wayexpand_is_ibus_engine() {
    ibus engine 2>/dev/null | grep -Fx wayexpand >/dev/null
}

# The --xim daemon the address file names, as "PID START", if it is a running
# ibus-daemon no older than XWayland.
named_xim_daemon() {
    daemon_pid=$(ibus_address_pid)
    [ -n "$daemon_pid" ] || return 1
    named_daemon=$(ibus_daemon_processes | live_ibus_daemons |
        awk -v pid="$daemon_pid" '$1 == pid')
    [ -n "$named_daemon" ] || return 1
    [ "${named_daemon#* }" -ge "$xwayland_start" ] || return 1
    daemon_runs_with_xim "$daemon_pid" || return 1
    printf '%s\n' "$named_daemon"
}

# Whether that daemon serves WayExpand. `ibus engine` can be answered by a
# daemon that exits or is replaced meanwhile, so the same process must still
# be named after it; otherwise `xim_changed` is set. Other ibus-daemons do
# not matter here: the startup daemon may still be exiting.
xim_daemon_serves() {
    xim_changed=
    xim_before=$(named_xim_daemon) || return 1
    wayexpand_is_ibus_engine || return 1
    [ "$(named_xim_daemon)" != "$xim_before" ] || return 0
    xim_changed=1
    return 1
}

# Whether GNOME kept the startup daemon and it still serves WayExpand: the
# address file names the one ibus-daemon that runs, before and after asking it
# for its engine. Otherwise `ibus_state` says what is wrong.
startup_daemon_still_serves() {
    daemon_processes=$(ibus_daemon_processes)
    live_daemons=$(printf '%s\n' "$daemon_processes" | live_ibus_daemons)
    daemon_pid=$(ibus_address_pid)
    if [ -z "$daemon_pid" ]; then
        ibus_state="the bus address file names no ibus-daemon"
        return 1
    fi
    if [ -z "$live_daemons" ]; then
        ibus_state="no ibus-daemon runs; the address file names $daemon_pid"
        return 1
    fi
    daemon_count=$(printf '%s\n' "$live_daemons" | wc -l)
    if [ "$daemon_count" -ne 1 ]; then
        ibus_state="$daemon_count ibus-daemons run and the address file names $daemon_pid: startup is incomplete"
        return 1
    fi
    if [ "${live_daemons%% *}" != "$daemon_pid" ]; then
        ibus_state="ibus-daemon ${live_daemons%% *} runs but the address file names $daemon_pid"
        return 1
    fi
    if daemon_runs_with_xim "$daemon_pid"; then
        if [ -n "$xim_changed" ]; then
            ibus_state="the --xim daemon changed while it was checked; the address file names $daemon_pid"
        else
            ibus_state="the --xim daemon $daemon_pid runs, but WayExpand is not its engine"
        fi
        return 1
    fi
    if ! wayexpand_is_ibus_engine; then
        ibus_state="the startup daemon $daemon_pid does not serve WayExpand"
        return 1
    fi
    if [ "$(ibus_daemon_processes | live_ibus_daemons)" != "$live_daemons" ] ||
        [ "$(ibus_address_pid)" != "$daemon_pid" ]; then
        ibus_state="the ibus-daemon changed while it was checked"
        return 1
    fi
    ibus_state="GNOME did not replace the startup daemon $daemon_pid with an --xim daemon; it still serves WayExpand"
}

# GNOME Shell replaces ibus-daemon when XWayland starts, which Mutter defers
# until the first X client (resolve_xwayland_connection's probe, after a
# Shell restart). A client started in between finds no IBus address and
# never reaches WayExpand. Shell's init-xserver handler starts the
# replacement as "ibus-daemon --panel disable -r --xim"; the daemon Shell
# starts with itself has no --xim. Wait for the --xim daemon, not merely one
# no older than XWayland: process start times have clock-tick granularity,
# and the startup daemon can start in the same tick or later than XWayland,
# so a GTK case could use it and the identity check then find its
# replacement, which no client has used, with no engine (WX-1227-06).
#
# If GNOME never replaces the daemon (for example when IBus runs as a systemd
# user service), the bounded wait ends with the old one still serving
# WayExpand, and only that state is accepted. The identity check after the
# GTK case independently requires the engine under the daemon the address
# file names.
wait_for_ibus_after_xwayland() {
    xwayland_start=$(process_start_ticks "$xwayland_pid") || return 1
    settle_tries=${E2E_IBUS_SETTLE_TRIES:-100}
    while [ "$settle_tries" -gt 0 ]; do
        if xim_daemon_serves; then return 0; fi
        settle_tries=$((settle_tries - 1))
        sleep 0.1
    done
    if startup_daemon_still_serves; then
        ibus_result=0
    else
        ibus_result=1
    fi
    log "note ibus-after-xwayland $ibus_state"
    [ -z "$daemon_processes" ] || printf '%s\n' "$daemon_processes" |
        while read -r ibus_pid ibus_start ibus_process_state; do
            log "note ibus-after-xwayland ibus-daemon $ibus_pid start=$ibus_start state=$ibus_process_state"
        done
    return "$ibus_result"
}
