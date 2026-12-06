#!/usr/bin/env bash
set -euo pipefail

project_dir=$(cd -- "$(dirname -- "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/wayexpand-backend-contract.XXXXXX")
trap 'rm -rf "$work"' EXIT INT TERM

export E2E_BIN=/bin/true
export E2E_WORK=$work
export E2E_RESULTS=$work/results.txt
export XDG_RUNTIME_DIR=$work
export WAYEXPAND_CONFIG=$work/config.toml
source "$project_dir/scripts/e2e-lib.sh"

# Capture profiles without starting a compositor. The actual scenarios run
# through the production adapters in the compositor-specific CI jobs.
run_scenarios() {
    printf '%s\n' "$*"
}

for profile in output output-x11 input-method; do
    selected=$(run_backend_conformance_suite "$profile")
    [ -n "$selected" ] || {
        printf 'empty conformance profile: %s\n' "$profile" >&2
        exit 1
    }
    for name in $selected; do
        function_name="scenario_$(printf '%s' "$name" | tr '-' '_')"
        declare -F "$function_name" >/dev/null || {
            printf 'profile %s references missing scenario %s\n' "$profile" "$name" >&2
            exit 1
        }
    done
done

for session in kwin sway hyprland cosmic labwc niri wayfire; do
    path="$project_dir/scripts/${session}-e2e-session.sh"
    grep -F 'run_backend_conformance_suite output' "$path" >/dev/null || {
        printf '%s does not run the shared output profile\n' "$session" >&2
        exit 1
    }
    grep -F 'run_backend_conformance_suite input-method' "$path" >/dev/null || {
        printf '%s does not run the shared input-method profile\n' "$session" >&2
        exit 1
    }
done

grep -F 'run_backend_conformance_suite output-x11' "$project_dir/scripts/x11-e2e-session.sh" >/dev/null || {
    printf '%s\n' 'X11 does not run the shared non-clipboard output profile' >&2
    exit 1
}

printf '%s\n' 'backend conformance profiles reference real scenarios and are wired into compositor sessions'
