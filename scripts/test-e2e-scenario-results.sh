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
    # A malformed outcome (counted as unverified by the runners) or a line
    # with no scenario name is rejected, not matched.
    printf '%s\n' first second >"$partial/results.txt.expected"
    printf '%s\n' 'pass first ok' 'PASS second ok' >"$partial/results.txt"
    if e2e_validate_results "$partial/results.txt" 0 /dev/null 2>"$partial/err"; then exit 1; fi
    grep -F 'malformed result line 2' "$partial/err" >/dev/null
    printf '%s\n' 'pass first ok' 'pass second ok' 'pass' >"$partial/results.txt"
    if e2e_validate_results "$partial/results.txt" 0 /dev/null 2>"$partial/err"; then exit 1; fi
    grep -F 'malformed result line 3' "$partial/err" >/dev/null
    # If awk fails, its empty output must not read as a clean match.
    printf '%s\n' 'pass first ok' 'pass second ok' >"$partial/results.txt"
    e2e_validate_results "$partial/results.txt" 0 /dev/null
    mkdir -p "$partial/broken-awk"
    printf '#!/bin/sh\nexit 3\n' >"$partial/broken-awk/awk"
    chmod +x "$partial/broken-awk/awk"
    if PATH="$partial/broken-awk:$PATH" e2e_validate_results "$partial/results.txt" 0 /dev/null 2>"$partial/err"; then exit 1; fi
    grep -F 'could not be checked (awk failed)' "$partial/err" >/dev/null
)
printf '%s\n' 'e2e runners reject sessions that end before every scenario reports'

# A full default run must plan every scenario the independent manifest
# requires for its suite. Removing a scenario from both the plan and the
# results (which e2e_validate_results accepts as consistent) is caught.
required="$root/required"
mkdir -p "$required"
printf '%s\n' '# suite scenario' 'demo-stdin first' 'demo-stdin second' 'other-stdin third' >"$required/manifest.txt"
(
    E2E_LIB_RESULTS_ONLY=1
    . "$project_dir/scripts/e2e-lib.sh"
    printf '%s\n' first second >"$required/results.txt.expected"
    e2e_require_scenarios "$required/results.txt" demo-stdin "$required/manifest.txt"
    # Not a full default run: nothing is required.
    printf '%s\n' first >"$required/results.txt.expected"
    e2e_require_scenarios "$required/results.txt" '' "$required/manifest.txt"
    # `second` dropped from the plan and the run alike.
    : >"$required/results.txt.complete"
    printf '%s\n' 'pass first ok' >"$required/results.txt"
    e2e_validate_results "$required/results.txt" 0 /dev/null
    if e2e_require_scenarios "$required/results.txt" demo-stdin "$required/manifest.txt" 2>"$required/err"; then exit 1; fi
    grep -F 'required scenarios were not run for suite demo-stdin: second' "$required/err" >/dev/null
    # A suite the manifest does not know cannot skip the check.
    if e2e_require_scenarios "$required/results.txt" new-suite "$required/manifest.txt" 2>"$required/err"; then exit 1; fi
    grep -F 'lists no required scenarios for suite new-suite' "$required/err" >/dev/null
    if e2e_require_scenarios "$required/results.txt" demo-stdin "$required/absent.txt" 2>"$required/err"; then exit 1; fi
    grep -F 'is missing' "$required/err" >/dev/null
    # A missing plan, or awk failing, must not read as "nothing missing".
    printf '%s\n' first second >"$required/results.txt.expected"
    e2e_require_scenarios "$required/results.txt" demo-stdin "$required/manifest.txt"
    if PATH="$partial/broken-awk:$PATH" e2e_require_scenarios "$required/results.txt" demo-stdin "$required/manifest.txt" 2>"$required/err"; then exit 1; fi
    grep -F 'could not be checked (awk failed)' "$required/err" >/dev/null
    rm "$required/results.txt.expected"
    if e2e_require_scenarios "$required/results.txt" demo-stdin "$required/manifest.txt" 2>"$required/err"; then exit 1; fi
)
# Each runner checks its suite on a full default source-build run, and the
# suites it can name are listed in the real manifest.
for runner in kwin sway labwc wayfire niri cosmic x11; do
    # shellcheck disable=SC2016 # the runner's literal text
    grep -F 'e2e_require_scenarios "$results"' "$project_dir/scripts/test-$runner-e2e.sh" >/dev/null || {
        printf 'error: test-%s-e2e.sh does not check required scenarios\n' "$runner" >&2
        exit 1
    }
done
for suite in kwin-stdin sway-stdin sway-input-method labwc-stdin labwc-input-method \
    wayfire-stdin wayfire-input-method niri-stdin niri-input-method cosmic-stdin \
    cosmic-input-method x11; do
    awk -v suite="$suite" '$1 == suite { found = 1 } END { exit !found }' \
        "$project_dir/scripts/e2e-required-scenarios.txt" || {
        printf 'error: no required scenarios listed for suite %s\n' "$suite" >&2
        exit 1
    }
done
printf '%s\n' 'full e2e runs are checked against the required-scenario manifest'

# Every scenario a session or suite names must have a function: a missing
# one only shows up as "unknown scenario" in a compositor run, which a
# local run of another compositor never exercises. The names come from a
# shell tokenizer, so continuation lines, quoted and unquoted lists, case
# arms and run_backend_conformance_suite arguments all count.
check_scenario_functions() {
    python3 -I - "$1" <<'NAMES'
import pathlib, re, shlex, sys
scripts = pathlib.Path(sys.argv[1])
lib = (scripts / "e2e-lib.sh").read_text()

def commands(text):
    """Yield each simple command's words, with heredoc bodies, comment
    lines and line continuations removed."""
    lines, delimiter = [], None
    for line in text.splitlines():
        if delimiter is not None:
            if line.strip() == delimiter:
                delimiter = None
            continue
        if line.lstrip().startswith("#"):
            continue
        heredoc = re.search(r"<<-?\s*['\"]?([A-Za-z_][A-Za-z0-9_]*)['\"]?", line)
        if heredoc:
            delimiter = heredoc.group(1)
            line = line[: heredoc.start()]
        lines.append(line)
    lexer = shlex.shlex("\n".join(lines).replace("\\\n", " "), posix=True,
                        punctuation_chars=";&|()\n")
    lexer.whitespace = " \t\r"
    lexer.commenters = ""
    words = []
    for token in lexer:
        if token and set(token) <= set(";&|()\n"):
            if words:
                yield words
            words = []
        else:
            words.append(token)
    if words:
        yield words

missing = []
named = 0
def need(path, name):
    global named
    if not name or "$" in name or name.startswith("-"):
        return
    named += 1
    function = "scenario_" + name.replace("-", "_")
    pattern = r"^" + re.escape(function) + r"\(\) \{"
    if not re.search(pattern, lib, re.M) and not re.search(pattern, path.read_text(), re.M):
        missing.append(f"{path.name}: {name}")

for path in sorted(scripts.glob("*.sh")):
    if path.name in ("test-e2e-scenario-results.sh", "test-backend-conformance-contract.sh"):
        continue
    text = path.read_text()
    if not re.search(r"run_scenarios|run_backend_conformance_suite|suite=", text):
        continue
    try:
        parsed = list(commands(text))
    except ValueError as error:
        missing.append(f"{path.name}: cannot read its scenario lists ({error})")
        continue
    for words in parsed:
        args = []
        for i, word in enumerate(words):
            if word == "run_scenarios":
                args = words[i + 1 :]
                break
            if word == "run_backend_conformance_suite":
                args = words[i + 2 :]
                break
            if word.startswith("suite="):
                args = [word[len("suite="):]]
                break
        for arg in args:
            if arg.startswith("#"):
                break
            for name in arg.split():
                need(path, name)
# Scenarios the required-scenario manifest lists for each suite. A session
# script may define its own, so any script's definition counts.
manifest = scripts / "e2e-required-scenarios.txt"
if manifest.exists():
    every_script = "\n".join(path.read_text() for path in sorted(scripts.glob("*.sh")))
    for line in manifest.read_text().splitlines():
        fields = line.split()
        if not fields or fields[0].startswith("#"):
            continue
        named += 1
        function = "scenario_" + fields[1].replace("-", "_")
        if not re.search(r"^" + re.escape(function) + r"\(\) \{", every_script, re.M):
            missing.append(f"{manifest.name}: {fields[1]}")
# Scenarios CI names on a runner's command line.
for path in sorted((scripts.parent / ".github" / "workflows").glob("*.yml")):
    for names in re.findall(r"scripts/test-[a-z0-9-]+-e2e\.sh((?: [a-z0-9-]+)+)", path.read_text()):
        for name in names.split():
            need(scripts / "e2e-lib.sh", name)
if missing or named < 100:
    print(f"{named} names found;", "scenarios without a function (or too few names found):", *missing, sep="\n  ")
    sys.exit(1)
NAMES
}
check_scenario_functions "$project_dir/scripts"
# A deleted function must be caught even when only a conformance-suite
# argument on a continuation line names it.
(
    mutated="$root/scenario-functions"
    mkdir -p "$mutated"
    cp "$project_dir"/scripts/*.sh "$mutated/"
    sed -i 's/^scenario_unicode_spare_keys_survive_restarts() {/deleted_scenario() {/' "$mutated/e2e-lib.sh"
    if grep -q '^scenario_unicode_spare_keys_survive_restarts() {' "$mutated/e2e-lib.sh"; then exit 1; fi
    if check_scenario_functions "$mutated" >"$mutated/out" 2>&1; then exit 1; fi
    grep -F 'x11-e2e-session.sh: unicode-spare-keys-survive-restarts' "$mutated/out" >/dev/null
)
printf '%s\n' 'every named e2e scenario has a function'
