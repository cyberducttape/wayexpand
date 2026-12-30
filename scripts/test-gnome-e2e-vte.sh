#!/bin/sh
# Drive the GNOME acceptance run's VTE checks (scripts/gnome-e2e-vte.sh) with
# stand-in ibus, gsettings, GNOME tracker, clock and VTE fixture, so the
# order of the checks and their failure paths are tested without GNOME:
# optional stand-in probe failures must never keep WayExpand's own terminal
# checks from running (WX-1230-01), the input sources are restored on every
# path, and every wait is bounded. scripts/test-gnome-e2e.sh runs this first.
set -eu

project_dir=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
test_root=$(mktemp -d "${TMPDIR:-/tmp}/wayexpand-gnome-vte-test.XXXXXX")
trap 'rm -rf "$test_root"' EXIT
fake_bin="$test_root/bin"
mkdir -p "$fake_bin"
initial_sources="[('xkb', 'us'), ('ibus', 'wayexpand')]"

# ibus: "list-engine" lists the stand-ins when loaded; "engine" reports the
# active engine.
cat >"$fake_bin/ibus" <<'STUB'
#!/bin/sh
case "$1" in
    list-engine) [ -e "$STATE/standins-loaded" ] && printf 'wayexpand\nwxprobe-commit\nwxprobe-keys\n' ;;
    engine) cat "$STATE/active" 2>/dev/null ;;
esac
exit 0
STUB
# gsettings: a scenario can make "get" fail, or the Nth "set" (a file
# named set-fails-N).
cat >"$fake_bin/gsettings" <<'STUB'
#!/bin/sh
case "$1" in
    get)
        [ ! -e "$STATE/get-fails" ] || { echo 'gsettings: get failed' >&2; exit 1; }
        cat "$STATE/sources"
        ;;
    set)
        n=$(($(cat "$STATE/sets" 2>/dev/null || echo 0) + 1))
        echo "$n" >"$STATE/sets"
        [ ! -e "$STATE/set-fails-$n" ] || { echo 'gsettings: set failed' >&2; exit 1; }
        printf '%s' "$4" >"$STATE/sources"
        ;;
esac
STUB
# GNOME activates a source only when the test allows it.
cat >"$fake_bin/wx-e2e-gnome-tracker" <<'STUB'
#!/bin/sh
if grep -Fx "$3" "$STATE/activatable" >/dev/null 2>&1; then
    printf '%s\n' "$3" >"$STATE/active"
    exit 0
fi
printf 'fail could not activate input source %s\n' "$3"
exit 1
STUB
# The VTE introspection check passes unless a scenario says otherwise.
# $STATE is expanded by the stub when it runs, not here.
# shellcheck disable=SC2016
printf '#!/bin/sh\n[ ! -e "$STATE/no-vte" ]\n' >"$fake_bin/python3"
# A clock that advances a second per reading, and a sleep that returns at
# once: the deadlines expire after a few attempts, not after real seconds.
cat >"$fake_bin/date" <<'STUB'
#!/bin/sh
now=$(cat "$STATE/clock" 2>/dev/null || printf 1000)
printf '%s\n' $((now + 1)) >"$STATE/clock"
printf '%s\n' "$now"
STUB
printf '#!/bin/sh\nexit 0\n' >"$fake_bin/sleep"
chmod 0755 "$fake_bin"/*

failures=0
fail() {
    printf 'FAIL %s: %s\n' "$scenario" "$1" >&2
    failures=$((failures + 1))
}

# Run the VTE checks with ROUNDS ('unset' for none), the stand-ins loaded or
# not, and the sources GNOME can activate. Results go to $STATE/results.
run_scenario() {
    scenario=$1 rounds=$2 loaded=$3
    shift 3
    STATE="$test_root/$scenario"
    export STATE
    mkdir -p "$STATE"
    printf '%s' "$initial_sources" >"$STATE/sources"
    printf 'wayexpand\n' >"$STATE/active"
    [ "$loaded" = loaded ] && : >"$STATE/standins-loaded"
    : >"$STATE/activatable"
    for fault in ${FAULTS:-}; do
        : >"$STATE/$fault"
    done
    for source in "$@"; do
        printf '%s\n' "$source" >>"$STATE/activatable"
    done
    # Run as its own top-level "sh -eu", as the session script runs: not
    # inside an if or an || list, where errexit would be ignored.
    cat >"$STATE/run.sh" <<RUNNER
set -eu
export PATH="$fake_bin:\$PATH" E2E_BIN_DIR="$fake_bin" E2E_WORK="$STATE" XDG_RUNTIME_DIR="$STATE" STATE="$STATE"
RUNNER
    if [ "$rounds" = unset ]; then
        printf 'unset E2E_VTE_PROBE_ROUNDS\n' >>"$STATE/run.sh"
    else
        printf 'export E2E_VTE_PROBE_ROUNDS=%s\n' "'$rounds'" >>"$STATE/run.sh"
    fi
    cat >>"$STATE/run.sh" <<'RUNNER'
log() { printf '%s\n' "$*"; }
# The fixture records the case and what the active engine was; a scenario
# can make it fail or leave no log.
run_vte_case() {
    printf '%s %s\n' "$1" "$(cat "$STATE/active")" >>"$STATE/cases"
    case "$1" in vte-wayexpand-*) ;; *)
        [ ! -e "$STATE/fixture-fails" ] || return 1
        [ ! -e "$STATE/no-log" ] || return 0
        ;;
    esac
    printf 'probe-result ok\n' >"$E2E_WORK/vte-probe-$1.log"
}
vte_received_exactly() { return 0; }
run_vte_preedit_off_cases() { log "ran preedit-off"; }
run_vte_restart_cases() { log "ran restart"; }
RUNNER
    printf '. "%s"\nrun_vte_probe\n' "$project_dir/scripts/gnome-e2e-vte.sh" >>"$STATE/run.sh"
    set +e
    sh "$STATE/run.sh" >"$STATE/results" 2>&1
    status=$?
    set -e
    [ "$status" -eq 0 ] || fail "the checks exited with status $status: $(tail -n 3 "$STATE/results")"
}

results_have() { grep -F -- "$1" "$STATE/results" >/dev/null; }

# WayExpand's own rounds ran, each with WayExpand active, followed by the
# preedit-off and restart checks, and the configured sources are back.
expect_wayexpand_checks() {
    expected=$1
    count=$(grep -c '^vte-wayexpand-.* wayexpand$' "$STATE/cases" 2>/dev/null || true)
    [ "${count:-0}" -eq "$expected" ] \
        || fail "expected $expected WayExpand rounds with WayExpand active, ran ${count:-0}"
    [ "$(grep -c '^pass gnome-vte-wayexpand-' "$STATE/results")" -eq "$expected" ] \
        || fail "expected $expected WayExpand pass lines"
    results_have 'ran preedit-off' || fail "the preedit-off checks did not run"
    results_have 'ran restart' || fail "the restart checks did not run"
    ! grep -q '^fail' "$STATE/results" || fail "unexpected failure: $(grep '^fail' "$STATE/results")"
    expect_sources_restored
}
expect_sources_restored() {
    [ "$(cat "$STATE/sources")" = "$initial_sources" ] \
        || fail "the input sources were not restored: $(cat "$STATE/sources")"
}

run_scenario both-standins 2 loaded wayexpand wxprobe-commit wxprobe-keys
expect_wayexpand_checks 4
[ "$(grep -c '^vte-.*-commit-[0-9] wxprobe-commit$' "$STATE/cases")" -eq 4 ] \
    || fail "the commit stand-in did not run its rounds"
[ "$(grep -c '^vte-.*-keys-[0-9] wxprobe-keys$' "$STATE/cases")" -eq 4 ] \
    || fail "the keys stand-in did not run its rounds"

run_scenario one-standin 2 loaded wayexpand wxprobe-commit
expect_wayexpand_checks 4
results_have 'probe gnome-vte-keys error: GNOME could not activate the probe engine' \
    || fail "the keys stand-in's failure was not reported as a probe"

# The case that once emptied WayExpand's rounds without a word.
run_scenario no-standin 3 loaded wayexpand
expect_wayexpand_checks 6
results_have 'probe gnome-vte-commit error' || fail "the commit stand-in's failure was not reported"
results_have 'probe gnome-vte-keys error' || fail "the keys stand-in's failure was not reported"

run_scenario standins-not-loaded 1 absent wayexpand
expect_wayexpand_checks 2
results_have 'probe gnome-vte-standin error' || fail "the missing stand-ins were not reported"

run_scenario default-rounds unset loaded wayexpand wxprobe-commit wxprobe-keys
expect_wayexpand_checks 6

# WayExpand cannot be activated again: a required failure, no WayExpand round
# reported as passed, and the sources still restored.
run_scenario wayexpand-not-reactivated 2 loaded wxprobe-commit wxprobe-keys
results_have 'fail gnome-vte-wayexpand-activate' || fail "the failed reactivation was not a failure"
! grep -q '^pass' "$STATE/results" || fail "a check passed without WayExpand active"
! grep -q '^vte-wayexpand-' "$STATE/cases" || fail "a WayExpand round ran without WayExpand active"
expect_sources_restored

# Optional stand-in failures (WX-1230B-04): each is a probe line, the
# required WayExpand checks still run, and the sources end as they began
# whenever they could be written.
FAULTS=get-fails run_scenario gsettings-get-fails 2 loaded wayexpand wxprobe-commit wxprobe-keys
expect_wayexpand_checks 4
results_have 'probe gnome-vte-standin error: the configured input sources could not be read' \
    || fail "the failed read was not reported"
grep -q ' wxprobe-' "$STATE/cases" && fail "a stand-in ran without its sources"

FAULTS=set-fails-1 run_scenario gsettings-set-fails 2 loaded wayexpand wxprobe-commit wxprobe-keys
expect_wayexpand_checks 4
results_have 'probe gnome-vte-standin error: the stand-in input sources could not be added' \
    || fail "the failed write was not reported"
grep -q ' wxprobe-' "$STATE/cases" && fail "a stand-in ran without its sources"

FAULTS=set-fails-2 run_scenario restore-fails 2 loaded wayexpand wxprobe-commit wxprobe-keys
results_have 'probe gnome-vte-standin error: the input sources could not be restored' \
    || fail "the failed restore was not reported"
[ "$(grep -c '^pass gnome-vte-wayexpand-' "$STATE/results")" -eq 4 ] \
    || fail "the WayExpand rounds did not run after a failed restore"
! grep -q '^fail' "$STATE/results" || fail "unexpected failure: $(grep '^fail' "$STATE/results")"

FAULTS=no-log run_scenario missing-probe-log 1 loaded wayexpand wxprobe-commit wxprobe-keys
expect_wayexpand_checks 2
results_have 'error: the probe terminal left no log' || fail "the missing log was not reported"

FAULTS=fixture-fails run_scenario standin-fixture-fails 1 loaded wayexpand wxprobe-commit wxprobe-keys
expect_wayexpand_checks 2
results_have 'error: the stand-in terminal case did not complete' \
    || fail "the failed stand-in case was not reported"

FAULTS=no-vte run_scenario vte-missing 2 loaded wayexpand wxprobe-commit wxprobe-keys
results_have 'probe gnome-vte skipped' || fail "the missing VTE was not reported"
[ ! -e "$STATE/cases" ] || fail "a case ran without VTE"
expect_sources_restored

for rounds in x 0 03 -1 2.5; do
    run_scenario "invalid-rounds-${rounds:-empty}" "$rounds" loaded wayexpand wxprobe-commit wxprobe-keys
    results_have 'fail gnome-vte-probe-rounds' || fail "round count '$rounds' was accepted"
    [ ! -e "$STATE/cases" ] || fail "a case ran with round count '$rounds'"
    expect_sources_restored
done

if [ "$failures" -ne 0 ]; then
    printf '%s\n' "$failures GNOME VTE check scenario(s) failed" >&2
    exit 1
fi
printf '%s\n' "GNOME VTE check scenarios passed"
