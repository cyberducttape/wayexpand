#!/bin/sh
# Drive the GNOME acceptance run's IBus wait (scripts/gnome-e2e-ibus.sh) with a
# made-up process table. No process is started or looked at.
set -eu

project_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT HUP INT TERM

mkdir "$work/bin"
# `ibus engine` prints the case's engine, and can change the table as it runs.
cat >"$work/bin/ibus" <<'STUB'
#!/bin/sh
cat "$FIXTURE/engine"
[ ! -f "$FIXTURE/while-asked" ] || . "$FIXTURE/while-asked"
STUB
cat >"$work/bin/sleep" <<'STUB'
#!/bin/sh
[ ! -f "$FIXTURE/while-waiting" ] || . "$FIXTURE/while-waiting"
STUB
chmod 0755 "$work/bin/ibus" "$work/bin/sleep"

cat >"$work/table.sh" <<'TABLE'
# process PID NAME STATE START [ARG...]
process() {
    mkdir -p "$FIXTURE/proc/$1"
    printf '%s\n' "$2" >"$FIXTURE/proc/$1/comm"
    printf '%s (%s) %s 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 %s 0\n' \
        "$1" "$2" "$3" "$4" >"$FIXTURE/proc/$1/stat"
    process_dir=$FIXTURE/proc/$1
    : >"$process_dir/cmdline"
    # A zombie has no command line.
    [ "$3" != Z ] || return 0
    shift 4
    printf 'ibus-daemon\0' >"$process_dir/cmdline"
    for argument in "$@"; do printf '%s\0' "$argument" >>"$process_dir/cmdline"; done
}
gone() { rm -rf "$FIXTURE/proc/$1"; }
named() {
    printf 'IBUS_ADDRESS=unix:x\nIBUS_DAEMON_PID=%s\n' "$1" \
        >"$FIXTURE/config/ibus/bus/machine-unix-test"
}
TABLE
# shellcheck source=/dev/null
. "$work/table.sh"

failed=0
start_case() {
    label=$1
    FIXTURE=$(mktemp -d "$work/case.XXXXXX")
    export FIXTURE
    mkdir -p "$FIXTURE/proc" "$FIXTURE/config/ibus/bus"
    printf 'wayexpand\n' >"$FIXTURE/engine"
    process 50 Xwayland S 1000
    process 60 'my ibus-daemon' S 1 # another name
}
# expect accepted|refused TEXT: the outcome, and what the notes must contain
expect() {
    if PATH="$work/bin:$PATH" E2E_PROC_ROOT="$FIXTURE/proc" XDG_CONFIG_HOME="$FIXTURE/config" \
        E2E_IBUS_SETTLE_TRIES=3 \
        sh -euc '
            log() { printf "%s\n" "$*"; }
            display=test xwayland_pid=50
            . "$1"
            wait_for_ibus_after_xwayland' sh "$project_dir/scripts/gnome-e2e-ibus.sh" \
        >"$FIXTURE/log" 2>&1; then
        outcome=accepted
    else
        outcome=refused
    fi
    # An empty text matches any log, also an empty one.
    if [ "$outcome" != "$1" ] || { [ -n "$2" ] && ! grep -Fq -- "$2" "$FIXTURE/log"; }; then
        printf 'FAIL %s: %s, expected %s with "%s"; log:\n' "$label" "$outcome" "$1" "$2" >&2
        cat "$FIXTURE/log" >&2
        failed=1
    fi
}

start_case 'replaced by an --xim daemon'
process 101 ibus-daemon Z 900
process 102 ibus-daemon S 1001 --panel disable -r --xim
named 102
expect accepted ''

start_case 'the replacement arrives while waiting'
process 101 ibus-daemon S 900 --panel disable
named 101
cat >"$FIXTURE/while-waiting" <<'STEP'
. "${0%/bin/sleep}/table.sh"
process 101 ibus-daemon Z 900
process 102 ibus-daemon S 1001 --xim
named 102
STEP
expect accepted ''

start_case 'never replaced, one daemon'
process 101 ibus-daemon S 900 --panel disable
named 101
expect accepted 'did not replace the startup daemon 101'

start_case 'exited daemons are listed but not counted'
process 99 ibus-daemon Z 800
process 100 ibus-daemon X 850
process 101 ibus-daemon R 900
named 101
expect accepted 'ibus-daemon 99 start=800 state=Z'

start_case 'no daemon'
named 101
expect refused 'no ibus-daemon runs'

start_case 'only an exited daemon, which the address file names'
process 101 ibus-daemon Z 900
named 101
expect refused 'no ibus-daemon runs'

start_case 'the named daemon exited and another runs'
process 101 ibus-daemon Z 900
process 102 ibus-daemon S 950
named 101
expect refused 'ibus-daemon 102 runs but the address file names 101'

start_case 'the named PID now belongs to another program'
process 101 bash S 990
process 102 ibus-daemon S 950
named 101
expect refused 'ibus-daemon 102 runs but the address file names 101'

start_case 'two daemons'
process 101 ibus-daemon S 900
process 102 ibus-daemon S 1001 --xim
named 101
expect refused '2 ibus-daemons run'

start_case 'no address file'
process 101 ibus-daemon S 900
expect refused 'names no ibus-daemon'

start_case 'an --xim daemon without the engine'
process 102 ibus-daemon S 1001 --xim
named 102
printf 'xkb:us::eng\n' >"$FIXTURE/engine"
expect refused 'WayExpand is not its engine'

start_case 'a startup daemon without the engine'
process 101 ibus-daemon S 900
named 101
printf 'xkb:us::eng\n' >"$FIXTURE/engine"
expect refused 'does not serve WayExpand'

start_case 'the daemon is replaced while it is checked'
process 101 ibus-daemon S 900
named 101
cat >"$FIXTURE/while-asked" <<'STEP'
. "${0%/bin/ibus}/table.sh"
gone 101
process 102 ibus-daemon S 1200
STEP
expect refused 'changed while it was checked'

start_case 'the PID is reused while it is checked'
process 101 ibus-daemon S 900
named 101
cat >"$FIXTURE/while-asked" <<'STEP'
. "${0%/bin/ibus}/table.sh"
process 101 ibus-daemon S 1200
STEP
expect refused 'changed while it was checked'

start_case 'the --xim daemon exits during the engine query'
process 102 ibus-daemon S 1001 --xim
named 102
cat >"$FIXTURE/while-asked" <<'STEP'
. "${0%/bin/ibus}/table.sh"
gone 102
STEP
expect refused ''

start_case 'the --xim daemon becomes a zombie during the engine query'
process 102 ibus-daemon S 1001 --xim
named 102
cat >"$FIXTURE/while-asked" <<'STEP'
. "${0%/bin/ibus}/table.sh"
process 102 ibus-daemon Z 1001
STEP
expect refused 'no ibus-daemon runs'

start_case 'the --xim PID is reused during every engine query'
process 102 ibus-daemon S 1001 --xim
named 102
cat >"$FIXTURE/while-asked" <<'STEP'
. "${0%/bin/ibus}/table.sh"
echo asked >>"$FIXTURE/queries"
process 102 ibus-daemon S "$((1200 + $(wc -l <"$FIXTURE/queries")))" --xim
STEP
expect refused 'changed while it was checked'

# One change is retried: the new daemon needs its own successful query.
start_case 'the --xim PID is reused during one engine query'
process 102 ibus-daemon S 1001 --xim
named 102
cat >"$FIXTURE/while-asked" <<'STEP'
. "${0%/bin/ibus}/table.sh"
echo asked >>"$FIXTURE/queries"
process 102 ibus-daemon S 1200 --xim
STEP
expect accepted ''
queries=$(wc -l <"$FIXTURE/queries")
if [ "$queries" -ne 2 ]; then
    echo "FAIL $label: accepted after $queries engine queries, expected 2" >&2
    failed=1
fi

start_case 'the address file moves to another daemon during the engine query'
process 102 ibus-daemon S 1001 --xim
process 103 ibus-daemon S 1100 --xim
named 102
cat >"$FIXTURE/while-asked" <<'STEP'
. "${0%/bin/ibus}/table.sh"
echo asked >>"$FIXTURE/queries"
named "$((102 + $(wc -l <"$FIXTURE/queries") % 2))"
STEP
expect refused ''

start_case 'the named --xim process is not an ibus-daemon'
process 102 bash S 1001 --xim
named 102
expect refused 'no ibus-daemon runs'

start_case 'the named --xim daemon has exited'
process 102 ibus-daemon Z 1001
named 102
expect refused 'no ibus-daemon runs'

start_case 'a retiring startup daemon does not block its replacement'
process 101 ibus-daemon S 900 --panel disable
process 102 ibus-daemon S 1001 --xim
named 102
cat >"$FIXTURE/while-asked" <<'STEP'
. "${0%/bin/ibus}/table.sh"
gone 101
STEP
expect accepted ''

[ "$failed" -eq 0 ] || exit 1
printf '%s\n' 'GNOME acceptance IBus wait passed'
