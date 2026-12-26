#!/usr/bin/env bash
set -euo pipefail

project_dir=$(cd -- "$(dirname -- "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/wayexpand-e2e-results.XXXXXX")
# e2e-lib.sh assigns work when sourced; keep the root under its own name.
root=$work
trap 'rm -rf "$work"' EXIT INT TERM

export E2E_BIN=/bin/true
export E2E_WORK=$work
export E2E_RESULTS=$work/results.txt
export XDG_RUNTIME_DIR=$work
export WAYEXPAND_CONFIG=$work/config.toml
source "$project_dir/scripts/e2e-lib.sh"

scenario_expected_failure() {
    printf '%s\n' 'assertion detail'
    return 1
}

scenario_expected_unverified() {
    printf '%s\n' 'dependency detail'
    return 2
}

scenario_after_nonzero() {
    printf '%s\n' 'continued after nonzero result'
}

run_scenarios 'expected-failure expected-unverified after-nonzero'

grep -Fx 'fail expected-failure assertion detail' "$E2E_RESULTS" >/dev/null
grep -Fx 'unverified expected-unverified dependency detail' "$E2E_RESULTS" >/dev/null
grep -Fx 'pass after-nonzero continued after nonzero result' "$E2E_RESULTS" >/dev/null
printf '%s\n' 'e2e scenario results survive expected nonzero statuses'

# A runner must reject a session that dies part-way, whatever the scenarios
# it finished reported. Each case runs a real session subprocess with the
# production EXIT trap, then applies the runners' validator.
session_case() {
    case_name=$1
    ending=$2
    case_work="$root/session-$case_name"
    mkdir -p "$case_work"
    cat >"$case_work/session.sh" <<SESSION
#!/bin/sh
set -u
export E2E_BIN=/bin/true E2E_WORK="$case_work" E2E_RESULTS="$case_work/results.txt"
export XDG_RUNTIME_DIR="$case_work" WAYEXPAND_CONFIG="$case_work/config.toml"
. "$project_dir/scripts/e2e-lib.sh"
scenario_first() { printf '%s\n' 'first passed'; }
scenario_second() { $ending; }
scenario_third() { printf '%s\n' 'third passed'; }
trap e2e_session_exit EXIT
trap 'exit 1' INT TERM
run_scenarios 'first second third'
SESSION
    case_status=0
    sh "$case_work/session.sh" >"$case_work/session.out" 2>&1 || case_status=$?
    validate_status=0
    (
        E2E_LIB_RESULTS_ONLY=1
        . "$project_dir/scripts/e2e-lib.sh"
        e2e_validate_results "$case_work/results.txt" "$case_status" "$case_work/session.out" "${3:-}"
    ) 2>"$case_work/validate.err" || validate_status=$?
    printf '%s\n' "$validate_status"
}

# A failing scenario is an ordinary result, not an incomplete run.
[ "$(session_case scenario-fails 'return 1')" = 0 ]
grep -Fx 'fail second ' "$root/session-scenario-fails/results.txt" >/dev/null
# The session exits in the middle of a scenario: two passes, no third.
[ "$(session_case session-exits 'exit 1')" = 2 ]
grep -F 'the session exited with status 1' "$root/session-session-exits/validate.err" >/dev/null
grep -Fx 'pass first first passed' "$root/session-session-exits/validate.err" >/dev/null
# The session is killed by a signal (a crashed shell reports 128+n).
[ "$(session_case session-crashes 'kill -SEGV $$')" = 2 ]
# KWin's runner cannot see the session's status: the missing completion
# marker alone must reject it.
[ "$(session_case marker-missing 'exit 1' ignore-status)" = 2 ]
grep -F 'ended before it finished its scenarios' "$root/session-marker-missing/validate.err" >/dev/null
[ "$(session_case clean-ignore-status 'true' ignore-status)" = 0 ]

# A complete-looking run with a scenario result missing or duplicated is
# also rejected.
partial="$root/partial"
mkdir -p "$partial"
printf '%s\n' first second >"$partial/results.txt.expected"
: >"$partial/results.txt.complete"
printf '%s\n' 'pass first ok' >"$partial/results.txt"
(
    E2E_LIB_RESULTS_ONLY=1
    . "$project_dir/scripts/e2e-lib.sh"
    if e2e_validate_results "$partial/results.txt" 0 /dev/null 2>"$partial/err"; then exit 1; fi
    grep -F 'second (0 result(s), expected 1)' "$partial/err" >/dev/null
    printf '%s\n' 'pass first ok' 'pass second ok' 'pass second again' >"$partial/results.txt"
    if e2e_validate_results "$partial/results.txt" 0 /dev/null 2>"$partial/err"; then exit 1; fi
    grep -F 'second (2 result(s), expected 1)' "$partial/err" >/dev/null
    printf '%s\n' 'pass first ok' 'pass second ok' 'pass runner-extra ok' >"$partial/results.txt"
    e2e_validate_results "$partial/results.txt" 0 /dev/null
    # Results and a completion marker without the plan prove nothing: a
    # missing or empty plan (zero planned scenarios) is rejected.
    printf '%s\n' 'pass first ok' >"$partial/results.txt"
    : >"$partial/results.txt.expected"
    if e2e_validate_results "$partial/results.txt" 0 /dev/null 2>"$partial/err"; then exit 1; fi
    grep -F 'recorded no planned scenarios' "$partial/err" >/dev/null
    rm "$partial/results.txt.expected"
    if e2e_validate_results "$partial/results.txt" 0 /dev/null 2>"$partial/err"; then exit 1; fi
    grep -F 'recorded no planned scenarios' "$partial/err" >/dev/null
)
printf '%s\n' 'e2e runners reject sessions that end before every scenario reports'

# Every scenario a session or suite names must have a function: a missing
# one only shows up as "unknown scenario" in a compositor run, which a
# local run of another compositor never exercises.
python3 -I - "$project_dir/scripts" <<'NAMES'
import pathlib, re, sys
scripts = pathlib.Path(sys.argv[1])
lib = (scripts / "e2e-lib.sh").read_text()
missing = []
named = 0
for path in sorted(scripts.glob("*.sh")):
    if path.name in ("test-e2e-scenario-results.sh", "test-backend-conformance-contract.sh"):
        continue
    text = path.read_text()
    lists = re.findall(r'run_scenarios\s+"([^"]*)"', text)
    lists += re.findall(r'run_scenarios\s+([A-Za-z0-9-]+)\s*$', text, re.M)
    lists += re.findall(r"\bsuite='([^']*)'", text)
    for names in lists:
        for name in names.split():
            if "$" in name:
                continue
            named += 1
            function = "scenario_" + name.replace("-", "_")
            pattern = r"^" + re.escape(function) + r"\(\) \{"
            if not re.search(pattern, lib, re.M) and not re.search(pattern, text, re.M):
                missing.append(f"{path.name}: {name}")
# Scenarios CI names on a runner's command line.
for path in sorted((scripts.parent / ".github" / "workflows").glob("*.yml")):
    for names in re.findall(r"scripts/test-[a-z0-9-]+-e2e\.sh((?: [a-z0-9-]+)+)", path.read_text()):
        for name in names.split():
            if name.startswith("-"):
                continue
            named += 1
            function = "scenario_" + name.replace("-", "_")
            if not re.search(r"^" + re.escape(function) + r"\(\) \{", lib, re.M):
                missing.append(f"{path.name}: {name}")
if missing or named < 50:
    print("scenarios without a function (or too few names found):", *missing, sep="\n  ")
    sys.exit(1)
NAMES
printf '%s\n' 'every named e2e scenario has a function'
